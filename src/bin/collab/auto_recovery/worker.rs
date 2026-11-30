//! Non-blocking background scheduler for tunnel observation, scheduled wake triggers,
//! bounded concurrent webhook delivery, Plan B unclaimed reminders, and periodic OAuth sweeping.
use super::super::{App, Failure};
use super::engine;
use super::model::{DeliveryOutcome, DispatchTask, ScheduleDispatchTask, random_hex};
use super::schedule;
use super::webhook::PermanentDelivery;
use super::{Recovery, get, member, now, online};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;

pub(super) async fn run(app: App) {
    let Ok(r) = get(&app) else {
        return;
    };
    let rt = r.config.runtime;
    let mut timer = tokio::time::interval(Duration::from_secs(rt.tick_interval_secs));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let delivery_slots = Arc::new(Semaphore::new(rt.max_concurrent_deliveries));
    let mut last_sweep = now().unwrap_or_default();

    loop {
        timer.tick().await;
        let Ok(t) = now() else {
            continue;
        };

        if t.saturating_sub(last_sweep) >= rt.oauth_sweep_interval_secs {
            last_sweep = t;
            match r.oauth.sweep_expired().await {
                Ok(removed) if removed > 0 => {
                    tracing::info!(removed, "swept expired OAuth records");
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(?err, "periodic OAuth sweep failed");
                }
            }
        }

        let Ok(ids) = r
            .store
            .access(|s| Ok((s.nodes.keys().cloned().collect::<Vec<_>>(), false)))
            .await
        else {
            continue;
        };

        for node in ids {
            match member(&app, &node).await {
                Err(Failure::Rejected) => {
                    tracing::info!(%node, "revoking recovery for removed project member");
                    let _ = r.revoke(node).await;
                    continue;
                }
                Err(_) => continue,
                Ok(()) => {}
            }

            let up = online(&app, &node);
            let key = node.clone();
            let rec_cfg = r.config.recovery;
            let sched_cfg = r.config.schedule;
            let tick_res = r
                .store
                .access(move |s| {
                    let Some(n) = s.nodes.get_mut(&key) else {
                        return Ok(((None, Vec::new()), false));
                    };
                    let rec_out = engine::tick(n, up, t, &rec_cfg, random_hex)
                        .map_err(|_| Failure::Internal)?;
                    let sched_out = schedule::tick(n, t, &sched_cfg, random_hex)
                        .map_err(|_| Failure::Internal)?;
                    Ok((
                        (rec_out.dispatch, sched_out.dispatches),
                        rec_out.changed || sched_out.changed,
                    ))
                })
                .await;

            if let Ok((rec_task, sched_tasks)) = tick_res {
                if let Some(task) = rec_task {
                    let Ok(permit) = delivery_slots.clone().try_acquire_owned() else {
                        tracing::warn!(%node, incident_id = %task.incident_id, "webhook delivery pool saturated; will retry on next backoff");
                        continue;
                    };
                    let app_c = app.clone();
                    let r_c = Arc::clone(&r);
                    let node_c = node.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        deliver_one(app_c, r_c, node_c, task).await;
                    });
                }

                for task in sched_tasks {
                    let Ok(permit) = delivery_slots.clone().try_acquire_owned() else {
                        tracing::warn!(%node, job_id = %task.job_id, run_id = %task.run_id, "webhook delivery pool saturated; scheduled wake will retry on next backoff");
                        break;
                    };
                    let app_c = app.clone();
                    let r_c = Arc::clone(&r);
                    let node_c = node.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        deliver_schedule_one(app_c, r_c, node_c, task).await;
                    });
                }
            }
        }
    }
}

async fn deliver_one(app: App, r: Arc<Recovery>, node: String, task: DispatchTask) {
    if member(&app, &node).await.is_err() || online(&app, &node) {
        return;
    }
    let Ok(t_pre) = now() else {
        return;
    };
    let still_current = {
        let node = node.clone();
        let inc_id = task.incident_id.clone();
        let evt_id = task.event_id.clone();
        let sid = task.subscription.id.clone();
        r.store
            .access(move |s| {
                let ok = s.nodes.get(&node).is_some_and(|n| {
                    !n.paused
                        && n.subscription
                            .as_ref()
                            .is_some_and(|v| v.id == sid && v.expires > t_pre)
                        && n.incident.as_ref().is_some_and(|i| {
                            i.id == inc_id && i.active_event_id == evt_id && i.lease.is_none()
                        })
                });
                Ok((ok, false))
            })
            .await
            .unwrap_or(false)
    };
    if !still_current {
        return;
    }

    let result = r
        .webhook
        .deliver(
            &task.subscription,
            &node,
            &task.incident_id,
            &task.event_id,
            task.event_at,
        )
        .await;

    let outcome = match result {
        Ok(()) => {
            tracing::info!(
                %node,
                incident_id = %task.incident_id,
                event_id = %task.event_id,
                wave = task.wave,
                "recovery wake event acknowledged by webhook receiver"
            );
            DeliveryOutcome::Acknowledged
        }
        Err(err) if err.is::<PermanentDelivery>() => {
            tracing::warn!(
                %node,
                incident_id = %task.incident_id,
                event_id = %task.event_id,
                wave = task.wave,
                "recovery wake webhook permanently refused (410/413)"
            );
            DeliveryOutcome::PermanentRefusal
        }
        Err(err) => {
            tracing::warn!(
                %node,
                incident_id = %task.incident_id,
                event_id = %task.event_id,
                wave = task.wave,
                %err,
                "recovery wake webhook attempt failed"
            );
            DeliveryOutcome::TransientFailure
        }
    };

    let Ok(t_post) = now() else {
        return;
    };
    let cfg = r.config.recovery;
    let inc_id = task.incident_id;
    let evt_id = task.event_id;
    let _ = r
        .store
        .access(move |s| {
            let Some(n) = s.nodes.get_mut(&node) else {
                return Ok(((), false));
            };
            let changed = engine::record_delivery(n, &inc_id, &evt_id, t_post, &cfg, outcome);
            Ok(((), changed))
        })
        .await;
}

/// Deliver one scheduled wake webhook. Deliberately delivers even if the node is online.
async fn deliver_schedule_one(
    app: App,
    r: Arc<Recovery>,
    node: String,
    task: ScheduleDispatchTask,
) {
    if member(&app, &node).await.is_err() {
        return;
    }
    let Ok(t_pre) = now() else {
        return;
    };
    let still_current = {
        let node = node.clone();
        let job_id = task.job_id.clone();
        let run_id = task.run_id.clone();
        let evt_id = task.event_id.clone();
        let sid = task.subscription.id.clone();
        r.store
            .access(move |s| {
                let ok = s.nodes.get(&node).is_some_and(|n| {
                    n.schedule_subscription
                        .as_ref()
                        .is_some_and(|v| v.id == sid && v.expires > t_pre)
                        && n.schedules.get(&job_id).is_some_and(|j| {
                            !j.paused
                                && j.active_run.as_ref().is_some_and(|run| {
                                    run.run_id == run_id
                                        && run.event_id == evt_id
                                        && run.claimed_at.is_none()
                                })
                        })
                });
                Ok((ok, false))
            })
            .await
            .unwrap_or(false)
    };
    if !still_current {
        return;
    }

    let result = r
        .webhook
        .deliver_scheduled(
            &task.subscription,
            &node,
            &task.job_id,
            &task.run_id,
            &task.event_id,
            task.scheduled_at,
            task.event_at,
            task.label.as_deref(),
        )
        .await;

    let outcome = match result {
        Ok(()) => {
            tracing::info!(
                %node,
                job_id = %task.job_id,
                run_id = %task.run_id,
                event_id = %task.event_id,
                "scheduled wake event acknowledged by webhook receiver"
            );
            DeliveryOutcome::Acknowledged
        }
        Err(err) if err.is::<PermanentDelivery>() => {
            tracing::warn!(
                %node,
                job_id = %task.job_id,
                run_id = %task.run_id,
                event_id = %task.event_id,
                "scheduled wake webhook permanently refused (410/413)"
            );
            DeliveryOutcome::PermanentRefusal
        }
        Err(err) => {
            tracing::warn!(
                %node,
                job_id = %task.job_id,
                run_id = %task.run_id,
                event_id = %task.event_id,
                %err,
                "scheduled wake webhook attempt failed"
            );
            DeliveryOutcome::TransientFailure
        }
    };

    let Ok(t_post) = now() else {
        return;
    };
    let cfg = r.config.schedule;
    let job_id = task.job_id;
    let run_id = task.run_id;
    let evt_id = task.event_id;
    let _ = r
        .store
        .access(move |s| {
            let Some(n) = s.nodes.get_mut(&node) else {
                return Ok(((), false));
            };
            let changed =
                schedule::record_delivery(n, &job_id, &run_id, &evt_id, t_post, &cfg, outcome);
            Ok(((), changed))
        })
        .await;
}
