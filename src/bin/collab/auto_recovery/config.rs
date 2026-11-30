//! Configurable policy and runtime parameters for Advanced MCP wake & scheduling.
//!
//! Loaded optionally from `BDN_MCP_CONFIG` (JSON, strict `deny_unknown_fields`).
//! When unset, safe built-in defaults apply so existing deployments upgrade seamlessly.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs::File, io::Read, path::Path};

const MAX_CONFIG_BYTES: u64 = 64 * 1024;

pub(super) const DEFAULT_DEBOUNCE_SECS: u64 = 15;
pub(super) const DEFAULT_COOLDOWN_SECS: u64 = 600;
pub(super) const DEFAULT_BUDGET_WINDOW_SECS: u64 = 86400;
pub(super) const DEFAULT_MAX_CLAIMS_PER_WINDOW: u8 = 144;
pub(super) const DEFAULT_LEASE_TTL_SECS: u64 = 900;
pub(super) const DEFAULT_MAX_DELIVERY_ATTEMPTS: u8 = 3;
pub(super) const DEFAULT_RETRY_BASE_SECS: u64 = 30;
pub(super) const DEFAULT_FOLLOWUP_INTERVAL_SECS: u64 = 900;
pub(super) const DEFAULT_FOLLOWUP_MAX_REMINDERS: u8 = 2;
pub(super) const DEFAULT_FOLLOWUP_LIFETIME_SECS: u64 = 7200;

pub(super) const DEFAULT_SCHEDULE_MIN_INTERVAL_SECS: u64 = 300;
pub(super) const DEFAULT_SCHEDULE_MIN_ONE_SHOT_DELAY_SECS: u64 = 10;
pub(super) const DEFAULT_SCHEDULE_MAX_HORIZON_SECS: u64 = 366 * 86400;
pub(super) const DEFAULT_SCHEDULE_MAX_JOBS_PER_NODE: usize = 16;
pub(super) const DEFAULT_SCHEDULE_MAX_TRIGGERS_PER_HOUR: u16 = 12;
pub(super) const DEFAULT_SCHEDULE_MISSED_GRACE_SECS: u64 = 900;
pub(super) const DEFAULT_SCHEDULE_RUN_CLAIM_TTL_SECS: u64 = 3600;
pub(super) const DEFAULT_SCHEDULE_MAX_LABEL_BYTES: usize = 128;

pub(super) const DEFAULT_OAUTH_AUTH_CODE_TTL_SECS: u64 = 120;
pub(super) const DEFAULT_OAUTH_ACCESS_TOKEN_TTL_SECS: u64 = 3600;
pub(super) const DEFAULT_OAUTH_REFRESH_TOKEN_TTL_SECS: u64 = 30 * 86400;
pub(super) const DEFAULT_OAUTH_CIMD_CACHE_TTL_SECS: u64 = 3600;

pub(super) const DEFAULT_TICK_INTERVAL_SECS: u64 = 5;
pub(super) const DEFAULT_OAUTH_SWEEP_INTERVAL_SECS: u64 = 600;
pub(super) const DEFAULT_MAX_CONCURRENT_DELIVERIES: usize = 8;
pub(super) const DEFAULT_PAIRING_TTL_SECS: u64 = 600;
pub(super) const DEFAULT_SUB_MIN_LIFETIME_SECS: u64 = 120;
pub(super) const DEFAULT_SUB_MAX_LIFETIME_SECS: u64 = 7 * 86400;
pub(super) const DEFAULT_SUB_VERIFY_CACHE_SECS: u64 = 600;
pub(super) const DEFAULT_SUB_KEY_OVERLAP_SECS: u64 = 120;
pub(super) const DEFAULT_WEBHOOK_TIMEOUT_SECS: u64 = 6;
pub(super) const DEFAULT_REQUEST_BODY_TIMEOUT_SECS: u64 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct McpConfig {
    pub recovery: RecoveryPolicy,
    pub schedule: SchedulePolicy,
    pub oauth: OAuthPolicy,
    pub runtime: RuntimeConfig,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            recovery: RecoveryPolicy::default(),
            schedule: SchedulePolicy::default(),
            oauth: OAuthPolicy::default(),
            runtime: RuntimeConfig::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct RecoveryPolicy {
    pub debounce_secs: u64,
    pub cooldown_secs: u64,
    pub budget_window_secs: u64,
    pub max_claims_per_window: u8,
    pub lease_ttl_secs: u64,
    pub max_delivery_attempts: u8,
    pub retry_base_secs: u64,
    pub followup_interval_secs: u64,
    pub followup_max_reminders: u8,
    pub followup_lifetime_secs: u64,
}

impl Default for RecoveryPolicy {
    fn default() -> Self {
        Self {
            debounce_secs: DEFAULT_DEBOUNCE_SECS,
            cooldown_secs: DEFAULT_COOLDOWN_SECS,
            budget_window_secs: DEFAULT_BUDGET_WINDOW_SECS,
            max_claims_per_window: DEFAULT_MAX_CLAIMS_PER_WINDOW,
            lease_ttl_secs: DEFAULT_LEASE_TTL_SECS,
            max_delivery_attempts: DEFAULT_MAX_DELIVERY_ATTEMPTS,
            retry_base_secs: DEFAULT_RETRY_BASE_SECS,
            followup_interval_secs: DEFAULT_FOLLOWUP_INTERVAL_SECS,
            followup_max_reminders: DEFAULT_FOLLOWUP_MAX_REMINDERS,
            followup_lifetime_secs: DEFAULT_FOLLOWUP_LIFETIME_SECS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SchedulePolicy {
    pub min_interval_secs: u64,
    pub min_one_shot_delay_secs: u64,
    pub max_horizon_secs: u64,
    pub max_jobs_per_node: usize,
    pub max_triggers_per_hour: u16,
    pub missed_grace_secs: u64,
    pub max_delivery_attempts: u8,
    pub retry_base_secs: u64,
    pub run_claim_ttl_secs: u64,
    pub max_label_bytes: usize,
}

impl Default for SchedulePolicy {
    fn default() -> Self {
        Self {
            min_interval_secs: DEFAULT_SCHEDULE_MIN_INTERVAL_SECS,
            min_one_shot_delay_secs: DEFAULT_SCHEDULE_MIN_ONE_SHOT_DELAY_SECS,
            max_horizon_secs: DEFAULT_SCHEDULE_MAX_HORIZON_SECS,
            max_jobs_per_node: DEFAULT_SCHEDULE_MAX_JOBS_PER_NODE,
            max_triggers_per_hour: DEFAULT_SCHEDULE_MAX_TRIGGERS_PER_HOUR,
            missed_grace_secs: DEFAULT_SCHEDULE_MISSED_GRACE_SECS,
            max_delivery_attempts: DEFAULT_MAX_DELIVERY_ATTEMPTS,
            retry_base_secs: DEFAULT_RETRY_BASE_SECS,
            run_claim_ttl_secs: DEFAULT_SCHEDULE_RUN_CLAIM_TTL_SECS,
            max_label_bytes: DEFAULT_SCHEDULE_MAX_LABEL_BYTES,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct OAuthPolicy {
    pub authorization_code_ttl_secs: u64,
    pub access_token_ttl_secs: u64,
    pub refresh_token_ttl_secs: u64,
    pub cimd_cache_ttl_secs: u64,
}

impl Default for OAuthPolicy {
    fn default() -> Self {
        Self {
            authorization_code_ttl_secs: DEFAULT_OAUTH_AUTH_CODE_TTL_SECS,
            access_token_ttl_secs: DEFAULT_OAUTH_ACCESS_TOKEN_TTL_SECS,
            refresh_token_ttl_secs: DEFAULT_OAUTH_REFRESH_TOKEN_TTL_SECS,
            cimd_cache_ttl_secs: DEFAULT_OAUTH_CIMD_CACHE_TTL_SECS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct RuntimeConfig {
    pub tick_interval_secs: u64,
    pub oauth_sweep_interval_secs: u64,
    pub max_concurrent_deliveries: usize,
    pub pairing_ttl_secs: u64,
    pub sub_min_lifetime_secs: u64,
    pub sub_max_lifetime_secs: u64,
    pub sub_verify_cache_secs: u64,
    pub sub_key_overlap_secs: u64,
    pub webhook_timeout_secs: u64,
    pub request_body_timeout_secs: u64,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            tick_interval_secs: DEFAULT_TICK_INTERVAL_SECS,
            oauth_sweep_interval_secs: DEFAULT_OAUTH_SWEEP_INTERVAL_SECS,
            max_concurrent_deliveries: DEFAULT_MAX_CONCURRENT_DELIVERIES,
            pairing_ttl_secs: DEFAULT_PAIRING_TTL_SECS,
            sub_min_lifetime_secs: DEFAULT_SUB_MIN_LIFETIME_SECS,
            sub_max_lifetime_secs: DEFAULT_SUB_MAX_LIFETIME_SECS,
            sub_verify_cache_secs: DEFAULT_SUB_VERIFY_CACHE_SECS,
            sub_key_overlap_secs: DEFAULT_SUB_KEY_OVERLAP_SECS,
            webhook_timeout_secs: DEFAULT_WEBHOOK_TIMEOUT_SECS,
            request_body_timeout_secs: DEFAULT_REQUEST_BODY_TIMEOUT_SECS,
        }
    }
}

impl McpConfig {
    pub(super) fn load_from_env() -> Result<Self> {
        let Some(path) = std::env::var_os("BDN_MCP_CONFIG") else {
            return Ok(Self::default());
        };
        Self::load_from_path(Path::new(&path))
    }

    pub(super) fn load_from_path(path: &Path) -> Result<Self> {
        let file = File::open(path)
            .with_context(|| format!("cannot open BDN_MCP_CONFIG file: {}", path.display()))?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_CONFIG_BYTES,
            "BDN_MCP_CONFIG must be a regular file <= 64 KiB"
        );
        let mut raw = Vec::new();
        file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut raw)?;
        ensure!(
            raw.len() as u64 <= MAX_CONFIG_BYTES,
            "BDN_MCP_CONFIG exceeds 64 KiB"
        );
        let cfg: Self = serde_json::from_slice(&raw)
            .with_context(|| format!("invalid JSON in BDN_MCP_CONFIG: {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub(super) fn validate(&self) -> Result<()> {
        let r = &self.recovery;
        ensure!(
            (5..=3600).contains(&r.debounce_secs),
            "recovery.debounce_secs must be 5..=3600"
        );
        ensure!(
            (60..=86400).contains(&r.cooldown_secs),
            "recovery.cooldown_secs must be 60..=86400"
        );
        ensure!(
            (300..=7 * 86400).contains(&r.budget_window_secs),
            "recovery.budget_window_secs must be 300..=604800"
        );
        ensure!(
            r.max_claims_per_window >= 1,
            "recovery.max_claims_per_window must be 1..=255"
        );
        ensure!(
            (60..=7200).contains(&r.lease_ttl_secs),
            "recovery.lease_ttl_secs must be 60..=7200"
        );
        ensure!(
            (1..=10).contains(&r.max_delivery_attempts),
            "recovery.max_delivery_attempts must be 1..=10"
        );
        ensure!(
            (5..=600).contains(&r.retry_base_secs),
            "recovery.retry_base_secs must be 5..=600"
        );
        ensure!(
            r.followup_max_reminders <= 10,
            "recovery.followup_max_reminders must be <= 10"
        );
        if r.followup_max_reminders > 0 {
            ensure!(
                (60..=86400).contains(&r.followup_interval_secs),
                "recovery.followup_interval_secs must be 60..=86400"
            );
            ensure!(
                (60..=7 * 86400).contains(&r.followup_lifetime_secs),
                "recovery.followup_lifetime_secs must be 60..=604800"
            );
        }

        let s = &self.schedule;
        ensure!(
            (60..=30 * 86400).contains(&s.min_interval_secs),
            "schedule.min_interval_secs must be 60..=2592000"
        );
        ensure!(
            (1..=3600).contains(&s.min_one_shot_delay_secs),
            "schedule.min_one_shot_delay_secs must be 1..=3600"
        );
        ensure!(
            (3600..=5 * 366 * 86400).contains(&s.max_horizon_secs),
            "schedule.max_horizon_secs must be 3600..=158112000"
        );
        ensure!(
            (1..=256).contains(&s.max_jobs_per_node),
            "schedule.max_jobs_per_node must be 1..=256"
        );
        ensure!(
            (1..=120).contains(&s.max_triggers_per_hour),
            "schedule.max_triggers_per_hour must be 1..=120"
        );
        ensure!(
            (30..=86400).contains(&s.missed_grace_secs),
            "schedule.missed_grace_secs must be 30..=86400"
        );
        ensure!(
            (1..=10).contains(&s.max_delivery_attempts),
            "schedule.max_delivery_attempts must be 1..=10"
        );
        ensure!(
            (5..=600).contains(&s.retry_base_secs),
            "schedule.retry_base_secs must be 5..=600"
        );
        ensure!(
            (60..=86400).contains(&s.run_claim_ttl_secs),
            "schedule.run_claim_ttl_secs must be 60..=86400"
        );
        ensure!(
            (16..=512).contains(&s.max_label_bytes),
            "schedule.max_label_bytes must be 16..=512"
        );

        let o = &self.oauth;
        ensure!(
            (30..=600).contains(&o.authorization_code_ttl_secs),
            "oauth.authorization_code_ttl_secs must be 30..=600"
        );
        ensure!(
            (300..=86400).contains(&o.access_token_ttl_secs),
            "oauth.access_token_ttl_secs must be 300..=86400"
        );
        ensure!(
            (3600..=365 * 86400).contains(&o.refresh_token_ttl_secs),
            "oauth.refresh_token_ttl_secs must be 3600..=31536000"
        );
        ensure!(
            (60..=86400).contains(&o.cimd_cache_ttl_secs),
            "oauth.cimd_cache_ttl_secs must be 60..=86400"
        );

        let rt = &self.runtime;
        ensure!(
            (1..=60).contains(&rt.tick_interval_secs),
            "runtime.tick_interval_secs must be 1..=60"
        );
        ensure!(
            (60..=86400).contains(&rt.oauth_sweep_interval_secs),
            "runtime.oauth_sweep_interval_secs must be 60..=86400"
        );
        ensure!(
            (1..=64).contains(&rt.max_concurrent_deliveries),
            "runtime.max_concurrent_deliveries must be 1..=64"
        );
        ensure!(
            (60..=3600).contains(&rt.pairing_ttl_secs),
            "runtime.pairing_ttl_secs must be 60..=3600"
        );
        ensure!(
            (60..=86400).contains(&rt.sub_min_lifetime_secs),
            "runtime.sub_min_lifetime_secs must be 60..=86400"
        );
        ensure!(
            rt.sub_max_lifetime_secs >= rt.sub_min_lifetime_secs
                && rt.sub_max_lifetime_secs <= 30 * 86400,
            "runtime.sub_max_lifetime_secs must be >= sub_min_lifetime_secs and <= 2592000"
        );
        ensure!(
            rt.sub_verify_cache_secs <= 86400,
            "runtime.sub_verify_cache_secs must be <= 86400"
        );
        ensure!(
            rt.sub_key_overlap_secs <= 3600,
            "runtime.sub_key_overlap_secs must be <= 3600"
        );
        ensure!(
            (1..=30).contains(&rt.webhook_timeout_secs),
            "runtime.webhook_timeout_secs must be 1..=30"
        );
        ensure!(
            (1..=30).contains(&rt.request_body_timeout_secs),
            "runtime.request_body_timeout_secs must be 1..=30"
        );
        Ok(())
    }
}
