//! Pure, deterministic, zero-external-dep scheduled wake engine and 5-field cron matcher.
//!
//! Supports one-shot (`in` / `at`), fixed interval (`every`), and wall-clock 5-field cron
//! with fixed UTC offset (`cron` + `tz_offset`). Scheduled wakes fire regardless of whether
//! the Dot tunnel is currently online or offline, and `claim()` allows immediate idempotent
//! claiming even while the node is actively working.
use super::config::SchedulePolicy;
use super::model::{
    DeliveryOutcome, DeliveryState, Node, SCHEDULE_EVENT_NAME, ScheduleDispatchTask, ScheduleSpec,
    ScheduledJob, ScheduledRun,
};
use anyhow::{Result, bail, ensure};
use serde::Serialize;
use time::{Date, Month, OffsetDateTime, Time, UtcOffset};

const MAX_TZ_OFFSET_SECS: i32 = 14 * 3600;
const MIN_TZ_OFFSET_SECS: i32 = -12 * 3600;
const HOUR_SECS: u64 = 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScheduleError {
    InvalidJobId,
    InvalidSpec,
    InvalidLabel,
    IntervalTooShort,
    JobAlreadyExists,
    JobNotFound,
    LimitReached,
    NotPaired,
    NotFoundOrExpired,
    AlreadyClaimed,
}

impl ScheduleError {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::InvalidJobId => "invalid_job_id",
            Self::InvalidSpec => "invalid_schedule_spec",
            Self::InvalidLabel => "invalid_label",
            Self::IntervalTooShort => "interval_too_short",
            Self::JobAlreadyExists => "job_already_exists",
            Self::JobNotFound => "job_not_found",
            Self::LimitReached => "schedule_limit_reached",
            Self::NotPaired => "not_paired",
            Self::NotFoundOrExpired => "run_not_found_or_expired",
            Self::AlreadyClaimed => "already_claimed",
        }
    }
}

#[derive(Debug)]
pub(super) struct ScheduleTickOutcome {
    pub changed: bool,
    pub dispatches: Vec<ScheduleDispatchTask>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ScheduleClaimGrant {
    pub claimed: bool,
    pub node_id: String,
    pub job_id: String,
    pub run_id: String,
    pub scheduled_at: u64,
    pub triggered_at: u64,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ScheduleRunView {
    pub run_id: String,
    pub scheduled_at: u64,
    pub triggered_at: u64,
    pub delivery_state: DeliveryState,
    pub delivered_at: Option<u64>,
    pub claimed: bool,
    pub claimed_at: Option<u64>,
    pub claim_expires_at: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ScheduledJobView {
    pub job_id: String,
    pub spec: ScheduleSpec,
    pub label: Option<String>,
    pub paused: bool,
    pub created_at: u64,
    pub updated_at: u64,
    pub next_fire_at: Option<u64>,
    pub fire_count: u64,
    pub last_fired_at: Option<u64>,
    pub last_claimed_at: Option<u64>,
    pub active_run: Option<ScheduleRunView>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ScheduleListView {
    pub node_id: String,
    pub event_name: &'static str,
    pub tunnel_online: bool,
    pub paired: bool,
    pub subscription_active: bool,
    pub subscription_expires_at: Option<u64>,
    pub triggers_in_last_hour: usize,
    pub policy: SchedulePolicy,
    pub jobs: Vec<ScheduledJobView>,
}

pub(super) fn valid_job_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(super) fn sanitize_label(
    raw: Option<String>,
    max_bytes: usize,
) -> std::result::Result<Option<String>, ScheduleError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > max_bytes || trimmed.chars().any(char::is_control) {
        return Err(ScheduleError::InvalidLabel);
    }
    Ok(Some(trimmed.to_owned()))
}

/// Parse compact human duration like `5m`, `1h30m`, `90s`, `2d`, `300`.
pub(super) fn parse_duration_secs(raw: &str, max_horizon_secs: u64) -> Result<u64> {
    let s = raw.trim();
    ensure!(!s.is_empty() && s.len() <= 32, "invalid duration");
    if s.bytes().all(|b| b.is_ascii_digit()) {
        let secs: u64 = s.parse()?;
        ensure!(
            secs > 0 && secs <= max_horizon_secs,
            "duration out of range"
        );
        return Ok(secs);
    }
    let mut total: u64 = 0;
    let mut cur: u64 = 0;
    let mut has_digits = false;
    let mut has_unit = false;
    for b in s.bytes() {
        if b.is_ascii_digit() {
            has_digits = true;
            cur = cur
                .checked_mul(10)
                .and_then(|v| v.checked_add((b - b'0') as u64))
                .ok_or_else(|| anyhow::anyhow!("duration overflow"))?;
        } else {
            ensure!(has_digits, "missing number before duration unit");
            let mult = match b {
                b's' | b'S' => 1u64,
                b'm' | b'M' => 60,
                b'h' | b'H' => 3600,
                b'd' | b'D' => 86400,
                _ => bail!("unsupported duration unit"),
            };
            let part = cur
                .checked_mul(mult)
                .ok_or_else(|| anyhow::anyhow!("duration overflow"))?;
            total = total
                .checked_add(part)
                .ok_or_else(|| anyhow::anyhow!("duration overflow"))?;
            cur = 0;
            has_digits = false;
            has_unit = true;
        }
    }
    ensure!(
        has_unit && !has_digits && total > 0 && total <= max_horizon_secs,
        "invalid duration"
    );
    Ok(total)
}

/// Parse fixed timezone offset: `Z`, `UTC`, `+08:00`, `-05:00`, `+0800`, `+08`.
pub(super) fn parse_tz_offset_secs(raw: &str) -> Result<i32> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("Z") || s.eq_ignore_ascii_case("UTC") {
        return Ok(0);
    }
    let (sign, rest) = if let Some(r) = s.strip_prefix('+') {
        (1i32, r)
    } else if let Some(r) = s.strip_prefix('-') {
        (-1i32, r)
    } else {
        bail!("timezone offset must start with + or - (or Z)");
    };
    let (h_str, m_str) = if let Some((h, m)) = rest.split_once(':') {
        (h, m)
    } else if rest.len() == 4 {
        (&rest[..2], &rest[2..])
    } else if rest.len() == 2 {
        (rest, "00")
    } else {
        bail!("invalid timezone offset format");
    };
    ensure!(
        h_str.len() == 2
            && m_str.len() == 2
            && h_str.bytes().all(|b| b.is_ascii_digit())
            && m_str.bytes().all(|b| b.is_ascii_digit()),
        "invalid timezone offset digits"
    );
    let hours: i32 = h_str.parse()?;
    let mins: i32 = m_str.parse()?;
    ensure!(hours <= 14 && mins < 60, "timezone offset out of range");
    let total = sign * (hours * 3600 + mins * 60);
    ensure!(
        (MIN_TZ_OFFSET_SECS..=MAX_TZ_OFFSET_SECS).contains(&total),
        "timezone offset out of range"
    );
    Ok(total)
}

/// Strict RFC 3339 timestamp parser (`YYYY-MM-DDTHH:MM:SS[Z|+HH:MM|-HH:MM]`) without extra crate features.
pub(super) fn parse_rfc3339_unix(raw: &str) -> Result<u64> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    ensure!(bytes.len() >= 20, "invalid RFC3339 timestamp");
    ensure!(
        bytes[4] == b'-'
            && bytes[7] == b'-'
            && (bytes[10] == b'T' || bytes[10] == b't' || bytes[10] == b' ')
            && bytes[13] == b':'
            && bytes[16] == b':',
        "invalid RFC3339 separators"
    );
    let year: i32 = s[0..4].parse()?;
    let month: u8 = s[5..7].parse()?;
    let day: u8 = s[8..10].parse()?;
    let hour: u8 = s[11..13].parse()?;
    let minute: u8 = s[14..16].parse()?;
    let second: u8 = s[17..19].parse()?;

    let mut tz_idx = 19usize;
    if bytes.get(tz_idx) == Some(&b'.') {
        tz_idx += 1;
        let frac_start = tz_idx;
        while tz_idx < bytes.len() && bytes[tz_idx].is_ascii_digit() {
            tz_idx += 1;
        }
        ensure!(tz_idx > frac_start, "empty RFC3339 fractional seconds");
    }
    let tz_str = &s[tz_idx..];
    let offset_secs = parse_tz_offset_secs(tz_str)?;

    let m = Month::try_from(month)?;
    let date = Date::from_calendar_date(year, m, day)?;
    let time = Time::from_hms(hour, minute, second)?;
    let offset = UtcOffset::from_whole_seconds(offset_secs)?;
    let dt = OffsetDateTime::new_in_offset(date, time, offset);
    let unix = dt.unix_timestamp();
    ensure!(unix >= 0, "timestamp before unix epoch");
    Ok(unix as u64)
}

/// Compact bitset representation of a standard 5-field cron expression.
#[derive(Clone, Copy, Debug)]
struct CompiledCron {
    minutes: u64, // bits 0..59
    hours: u32,   // bits 0..23
    doms: u32,    // bits 1..31
    months: u16,  // bits 1..12
    dows: u8,     // bits 0..6 (0 = Sunday)
    dom_wild: bool,
    dow_wild: bool,
}

impl CompiledCron {
    fn parse(expr: &str) -> Result<Self> {
        let parts: Vec<&str> = expr.split_whitespace().collect();
        ensure!(
            parts.len() == 5,
            "cron expression must have exactly 5 fields"
        );
        let minutes = parse_cron_field(parts[0], 0, 59, false)?;
        let hours = parse_cron_field(parts[1], 0, 23, false)? as u32;
        let doms = parse_cron_field(parts[2], 1, 31, false)? as u32;
        let months = parse_cron_field(parts[3], 1, 12, false)? as u16;
        let dows = parse_cron_field(parts[4], 0, 7, true)? as u8;
        ensure!(
            minutes != 0 && hours != 0 && doms != 0 && months != 0 && dows != 0,
            "cron field matched no values"
        );
        Ok(Self {
            minutes,
            hours,
            doms,
            months,
            dows,
            dom_wild: parts[2] == "*",
            dow_wild: parts[4] == "*",
        })
    }

    fn matches_day(&self, date: Date) -> bool {
        let month_bit = 1u16 << (date.month() as u8);
        if (self.months & month_bit) == 0 {
            return false;
        }
        let dom_ok = (self.doms & (1u32 << date.day())) != 0;
        let dow_num = date.weekday().number_days_from_sunday();
        let dow_ok = (self.dows & (1u8 << dow_num)) != 0;
        if self.dom_wild && self.dow_wild {
            true
        } else if self.dom_wild {
            dow_ok
        } else if self.dow_wild {
            dom_ok
        } else {
            // Standard Vixie/POSIX cron OR semantics when both DOM and DOW are restricted.
            dom_ok || dow_ok
        }
    }

    /// Find the smallest UTC timestamp strictly greater than `after_unix` matching this cron
    /// in `tz_offset_secs` within the next 4 years (handles leap day Feb 29).
    fn next_after(&self, after_unix: u64, tz_offset_secs: i32) -> Option<u64> {
        let offset = UtcOffset::from_whole_seconds(tz_offset_secs).ok()?;
        let start_unix = ((after_unix / 60) + 1).checked_mul(60)?;
        let dt = OffsetDateTime::from_unix_timestamp(i64::try_from(start_unix).ok()?)
            .ok()?
            .to_offset(offset);

        let mut date = dt.date();
        let mut cur_hour = dt.hour();
        let mut cur_min = dt.minute();

        // Bound search to 4*366 days (~1464 iterations worst case, typically 1-7).
        for _ in 0..1465 {
            if !self.matches_day(date) {
                date = date.next_day()?;
                cur_hour = 0;
                cur_min = 0;
                continue;
            }
            for h in cur_hour..24 {
                if (self.hours & (1u32 << h)) == 0 {
                    cur_min = 0;
                    continue;
                }
                for m in cur_min..60 {
                    if (self.minutes & (1u64 << m)) != 0 {
                        let time = Time::from_hms(h, m, 0).ok()?;
                        let candidate = OffsetDateTime::new_in_offset(date, time, offset);
                        let unix = u64::try_from(candidate.unix_timestamp()).ok()?;
                        if unix > after_unix {
                            return Some(unix);
                        }
                    }
                }
                cur_min = 0;
            }
            date = date.next_day()?;
            cur_hour = 0;
            cur_min = 0;
        }
        None
    }

    /// Minimum spacing in seconds across the next several occurrences so cron cannot bypass `min_interval_secs`.
    fn min_gap_secs(&self, now: u64, tz_offset_secs: i32) -> Option<u64> {
        let mut prev = self.next_after(now, tz_offset_secs)?;
        let mut best: Option<u64> = None;
        for _ in 0..12 {
            let Some(next) = self.next_after(prev, tz_offset_secs) else {
                break;
            };
            let gap = next.saturating_sub(prev);
            best = Some(best.map_or(gap, |b| b.min(gap)));
            prev = next;
        }
        best
    }
}

fn parse_cron_field(field: &str, min: u8, max: u8, wrap_seven_to_zero: bool) -> Result<u64> {
    ensure!(!field.is_empty() && field.len() <= 64, "invalid cron field");
    let mut mask = 0u64;
    for part in field.split(',') {
        ensure!(!part.is_empty(), "empty cron list item");
        let (range_part, step) = if let Some((l, r)) = part.split_once('/') {
            let st: u8 = r.parse()?;
            ensure!(st > 0 && st <= max.max(1), "invalid cron step");
            (l, st)
        } else {
            (part, 1u8)
        };
        let (start, end) = if range_part == "*" {
            (min, if wrap_seven_to_zero { 6 } else { max })
        } else if let Some((a, b)) = range_part.split_once('-') {
            let a_v: u8 = a.parse()?;
            let b_v: u8 = b.parse()?;
            ensure!(
                a_v >= min && b_v <= max && a_v <= b_v,
                "cron range out of bounds"
            );
            (a_v, b_v)
        } else {
            let v: u8 = range_part.parse()?;
            ensure!(v >= min && v <= max, "cron value out of bounds");
            if part.contains('/') {
                (v, if wrap_seven_to_zero { 6 } else { max })
            } else {
                (v, v)
            }
        };
        let mut v = start;
        while v <= end {
            let bit = if wrap_seven_to_zero && v == 7 { 0 } else { v };
            mask |= 1u64 << bit;
            match v.checked_add(step) {
                Some(n) => v = n,
                None => break,
            }
        }
    }
    Ok(mask)
}

/// Build a validated `ScheduleSpec` from unified inputs (`in` | `at` | `every` | `cron`).
pub(super) fn build_spec(
    mode: &str,
    value: &str,
    tz_offset: Option<&str>,
    now: u64,
    cfg: &SchedulePolicy,
) -> std::result::Result<(ScheduleSpec, u64), ScheduleError> {
    match mode {
        "in" => {
            let delay = parse_duration_secs(value, cfg.max_horizon_secs)
                .map_err(|_| ScheduleError::InvalidSpec)?;
            if delay < cfg.min_one_shot_delay_secs {
                return Err(ScheduleError::InvalidSpec);
            }
            let run_at = now.saturating_add(delay);
            Ok((ScheduleSpec::Once { run_at }, run_at))
        }
        "at" => {
            let run_at = parse_rfc3339_unix(value).map_err(|_| ScheduleError::InvalidSpec)?;
            if run_at < now.saturating_add(cfg.min_one_shot_delay_secs)
                || run_at > now.saturating_add(cfg.max_horizon_secs)
            {
                return Err(ScheduleError::InvalidSpec);
            }
            Ok((ScheduleSpec::Once { run_at }, run_at))
        }
        "every" => {
            let interval_secs = parse_duration_secs(value, cfg.max_horizon_secs)
                .map_err(|_| ScheduleError::InvalidSpec)?;
            if interval_secs < cfg.min_interval_secs {
                return Err(ScheduleError::IntervalTooShort);
            }
            let next = now.saturating_add(interval_secs);
            Ok((
                ScheduleSpec::Interval {
                    interval_secs,
                    anchor_at: now,
                },
                next,
            ))
        }
        "cron" => {
            let expr = value.split_whitespace().collect::<Vec<_>>().join(" ");
            let compiled = CompiledCron::parse(&expr).map_err(|_| ScheduleError::InvalidSpec)?;
            let offset_secs = match tz_offset {
                Some(tz) if !tz.trim().is_empty() => {
                    parse_tz_offset_secs(tz).map_err(|_| ScheduleError::InvalidSpec)?
                }
                _ => 0,
            };
            if let Some(gap) = compiled.min_gap_secs(now, offset_secs)
                && gap < cfg.min_interval_secs
            {
                return Err(ScheduleError::IntervalTooShort);
            }
            let next = compiled
                .next_after(now, offset_secs)
                .ok_or(ScheduleError::InvalidSpec)?;
            Ok((
                ScheduleSpec::Cron {
                    expr,
                    tz_offset_secs: offset_secs,
                },
                next,
            ))
        }
        _ => Err(ScheduleError::InvalidSpec),
    }
}

pub(super) fn next_occurrence(spec: &ScheduleSpec, after_unix: u64) -> Option<u64> {
    match spec {
        ScheduleSpec::Once { .. } => None,
        ScheduleSpec::Interval {
            interval_secs,
            anchor_at,
        } => {
            let step = (*interval_secs).max(1);
            if after_unix < *anchor_at {
                Some(*anchor_at)
            } else {
                let elapsed = after_unix.saturating_sub(*anchor_at);
                let periods = elapsed / step + 1;
                Some(anchor_at.saturating_add(periods.saturating_mul(step)))
            }
        }
        ScheduleSpec::Cron {
            expr,
            tz_offset_secs,
        } => CompiledCron::parse(expr)
            .ok()?
            .next_after(after_unix, *tz_offset_secs),
    }
}

fn active_job_count(node: &Node) -> usize {
    node.schedules
        .values()
        .filter(|j| {
            j.next_fire_at.is_some()
                || j.active_run
                    .as_ref()
                    .is_some_and(|r| r.claimed_at.is_none())
        })
        .count()
}

/// Create or replace a scheduled wake job for an enrolled, paired (or enabled) node.
#[allow(clippy::too_many_arguments)]
pub(super) fn upsert_job(
    node: &mut Node,
    job_id: String,
    mode: &str,
    value: &str,
    tz_offset: Option<&str>,
    label: Option<String>,
    replace: bool,
    now: u64,
    cfg: &SchedulePolicy,
) -> std::result::Result<ScheduledJobView, ScheduleError> {
    if !valid_job_id(&job_id) {
        return Err(ScheduleError::InvalidJobId);
    }
    if node.binding.is_none() {
        return Err(ScheduleError::NotPaired);
    }
    let clean_label = sanitize_label(label, cfg.max_label_bytes)?;
    let (spec, next_fire_at) = build_spec(mode, value, tz_offset, now, cfg)?;

    let exists = node.schedules.contains_key(&job_id);
    if exists && !replace {
        return Err(ScheduleError::JobAlreadyExists);
    }
    if !exists && active_job_count(node) >= cfg.max_jobs_per_node {
        return Err(ScheduleError::LimitReached);
    }

    let created_at = node
        .schedules
        .get(&job_id)
        .map_or(now, |existing| existing.created_at);
    let job = ScheduledJob {
        job_id: job_id.clone(),
        spec,
        label: clean_label,
        paused: false,
        created_at,
        updated_at: now,
        next_fire_at: Some(next_fire_at),
        active_run: None,
        last_fired_at: None,
        last_claimed_at: None,
        fire_count: 0,
    };
    let view = job_view(&job);
    node.schedules.insert(job_id, job);
    Ok(view)
}

pub(super) fn delete_job(
    node: &mut Node,
    job_id: Option<&str>,
    all: bool,
) -> std::result::Result<usize, ScheduleError> {
    if all {
        let count = node.schedules.len();
        node.schedules.clear();
        return Ok(count);
    }
    let Some(id) = job_id else {
        return Err(ScheduleError::InvalidJobId);
    };
    if !valid_job_id(id) {
        return Err(ScheduleError::InvalidJobId);
    }
    if node.schedules.remove(id).is_some() {
        Ok(1)
    } else {
        Err(ScheduleError::JobNotFound)
    }
}

pub(super) fn set_job_paused(
    node: &mut Node,
    job_id: &str,
    paused: bool,
    now: u64,
) -> std::result::Result<(ScheduledJobView, bool), ScheduleError> {
    if !valid_job_id(job_id) {
        return Err(ScheduleError::InvalidJobId);
    }
    let job = node
        .schedules
        .get_mut(job_id)
        .ok_or(ScheduleError::JobNotFound)?;
    if job.paused == paused {
        return Ok((job_view(job), false));
    }
    job.paused = paused;
    job.updated_at = now;
    if !paused {
        // When resuming, ensure next_fire_at is in the future so stale pauses don't burst.
        if let Some(next) = job.next_fire_at
            && next <= now
        {
            job.next_fire_at = next_occurrence(&job.spec, now);
        }
    }
    Ok((job_view(job), true))
}

pub(super) fn list_view(
    node_id: &str,
    node: &Node,
    online: bool,
    now: u64,
    cfg: &SchedulePolicy,
) -> ScheduleListView {
    let sub = node.active_schedule_subscription(now);
    let triggers_in_last_hour = node
        .schedule_triggers
        .iter()
        .filter(|&&ts| now.saturating_sub(ts) < HOUR_SECS)
        .count();
    let jobs = node.schedules.values().map(job_view).collect();
    ScheduleListView {
        node_id: node_id.to_owned(),
        event_name: SCHEDULE_EVENT_NAME,
        tunnel_online: online,
        paired: node.binding.is_some(),
        subscription_active: sub.is_some(),
        subscription_expires_at: node.schedule_subscription.as_ref().map(|s| s.expires),
        triggers_in_last_hour,
        policy: *cfg,
        jobs,
    }
}

fn job_view(job: &ScheduledJob) -> ScheduledJobView {
    ScheduledJobView {
        job_id: job.job_id.clone(),
        spec: job.spec.clone(),
        label: job.label.clone(),
        paused: job.paused,
        created_at: job.created_at,
        updated_at: job.updated_at,
        next_fire_at: job.next_fire_at,
        fire_count: job.fire_count,
        last_fired_at: job.last_fired_at,
        last_claimed_at: job.last_claimed_at,
        active_run: job.active_run.as_ref().map(|r| ScheduleRunView {
            run_id: r.run_id.clone(),
            scheduled_at: r.scheduled_at,
            triggered_at: r.triggered_at,
            delivery_state: r.delivery_state,
            delivered_at: r.delivered_at,
            claimed: r.claimed_at.is_some(),
            claimed_at: r.claimed_at,
            claim_expires_at: r.claim_expires_at,
        }),
    }
}

/// Advance all scheduled wake jobs on one node by one tick.
/// Fires regardless of `online` status; respects pause, missed-fire grace window,
/// hourly quota, and bounded webhook delivery retries.
pub(super) fn tick<F>(
    node: &mut Node,
    now: u64,
    cfg: &SchedulePolicy,
    mut gen_id: F,
) -> Result<ScheduleTickOutcome>
where
    F: FnMut() -> Result<String>,
{
    let mut changed = false;
    let mut dispatches = Vec::new();

    // Prune rolling 1-hour trigger history.
    let before_len = node.schedule_triggers.len();
    node.schedule_triggers
        .retain(|&ts| now.saturating_sub(ts) < HOUR_SECS);
    if node.schedule_triggers.len() != before_len {
        changed = true;
    }

    let Some(sub) = node.active_schedule_subscription(now).cloned() else {
        let before_jobs = node.schedules.len();
        node.schedules.retain(|_, job| {
            job.next_fire_at.is_some()
                || job
                    .active_run
                    .as_ref()
                    .is_some_and(|r| now < r.claim_expires_at)
        });
        if node.schedules.len() != before_jobs {
            changed = true;
        }
        return Ok(ScheduleTickOutcome {
            changed,
            dispatches,
        });
    };
    if node.binding.is_none() {
        return Ok(ScheduleTickOutcome {
            changed,
            dispatches,
        });
    }

    for job in node.schedules.values_mut() {
        // Expire stale active runs once their claim TTL passes.
        if job
            .active_run
            .as_ref()
            .is_some_and(|r| now >= r.claim_expires_at)
        {
            job.active_run = None;
            changed = true;
        }

        if job.paused {
            continue;
        }

        // Check if this job is due to fire.
        if let Some(due) = job.next_fire_at
            && now >= due
        {
            if now.saturating_sub(due) > cfg.missed_grace_secs {
                // Missed by more than grace window (e.g. VPS downtime): skip stale fire and advance.
                job.next_fire_at = next_occurrence(&job.spec, now);
                changed = true;
            } else if node.schedule_triggers.len() < cfg.max_triggers_per_hour as usize {
                let run_id = format!("run_{}", gen_id()?);
                let event_id = format!("sevt_{}", gen_id()?);
                job.active_run = Some(ScheduledRun {
                    run_id,
                    scheduled_at: due,
                    triggered_at: now,
                    event_id,
                    sends: 0,
                    next_retry_at: now,
                    delivery_state: DeliveryState::Pending,
                    delivered_at: None,
                    claimed_at: None,
                    claim_expires_at: now.saturating_add(cfg.run_claim_ttl_secs),
                });
                job.last_fired_at = Some(now);
                job.fire_count = job.fire_count.saturating_add(1);
                job.next_fire_at = next_occurrence(&job.spec, due);
                node.schedule_triggers.push(now);
                changed = true;
            } else {
                // Hourly trigger quota exceeded: advance schedule so we don't spin infinitely.
                job.next_fire_at = next_occurrence(&job.spec, now);
                changed = true;
            }
        }

        // Dispatch pending webhook delivery attempts (bounded retries with exponential backoff).
        if let Some(run) = job.active_run.as_mut()
            && run.claimed_at.is_none()
            && run.delivery_state == DeliveryState::Pending
            && run.sends < cfg.max_delivery_attempts
            && run.next_retry_at <= now
        {
            run.sends += 1;
            let shift = (run.sends - 1).min(6);
            run.next_retry_at =
                now.saturating_add(cfg.retry_base_secs.saturating_mul(1u64 << shift));
            changed = true;
            dispatches.push(ScheduleDispatchTask {
                subscription: sub.clone(),
                job_id: job.job_id.clone(),
                run_id: run.run_id.clone(),
                event_id: run.event_id.clone(),
                scheduled_at: run.scheduled_at,
                event_at: now,
                label: job.label.clone(),
            });
        }
    }

    // Prune finished one-shot jobs once their claim TTL has elapsed (or skipped past missed_grace_secs).
    let before_jobs = node.schedules.len();
    node.schedules.retain(|_, job| {
        job.next_fire_at.is_some()
            || job
                .active_run
                .as_ref()
                .is_some_and(|r| now < r.claim_expires_at)
    });
    if node.schedules.len() != before_jobs {
        changed = true;
    }

    Ok(ScheduleTickOutcome {
        changed,
        dispatches,
    })
}

pub(super) fn record_delivery(
    node: &mut Node,
    job_id: &str,
    run_id: &str,
    event_id: &str,
    now: u64,
    cfg: &SchedulePolicy,
    outcome: DeliveryOutcome,
) -> bool {
    let Some(run) = node
        .schedules
        .get_mut(job_id)
        .and_then(|j| j.active_run.as_mut())
        .filter(|r| r.run_id == run_id && r.event_id == event_id)
    else {
        return false;
    };
    match outcome {
        DeliveryOutcome::Acknowledged => {
            run.delivery_state = DeliveryState::Delivered;
            if run.delivered_at.is_none() {
                run.delivered_at = Some(now);
            }
            true
        }
        DeliveryOutcome::PermanentRefusal => {
            run.delivery_state = DeliveryState::PermanentFailure;
            run.sends = cfg.max_delivery_attempts;
            true
        }
        DeliveryOutcome::TransientFailure => {
            if run.sends >= cfg.max_delivery_attempts {
                run.delivery_state = DeliveryState::Exhausted;
                true
            } else {
                false
            }
        }
    }
}

/// Atomically claim a triggered scheduled wake run (idempotent single-use claim).
/// Deliberately succeeds regardless of whether the node is currently online or working!
pub(super) fn claim(
    node_id: &str,
    node: &mut Node,
    job_id: &str,
    run_id: &str,
    now: u64,
) -> std::result::Result<ScheduleClaimGrant, ScheduleError> {
    if !valid_job_id(job_id) {
        return Err(ScheduleError::InvalidJobId);
    }
    let job = node
        .schedules
        .get_mut(job_id)
        .ok_or(ScheduleError::NotFoundOrExpired)?;
    let run = job
        .active_run
        .as_mut()
        .filter(|r| r.run_id == run_id && now < r.claim_expires_at)
        .ok_or(ScheduleError::NotFoundOrExpired)?;
    if run.claimed_at.is_some() {
        return Err(ScheduleError::AlreadyClaimed);
    }
    run.claimed_at = Some(now);
    job.last_claimed_at = Some(now);
    Ok(ScheduleClaimGrant {
        claimed: true,
        node_id: node_id.to_owned(),
        job_id: job.job_id.clone(),
        run_id: run.run_id.clone(),
        scheduled_at: run.scheduled_at,
        triggered_at: run.triggered_at,
        label: job.label.clone(),
    })
}
