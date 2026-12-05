use crate::collector::P1Collector;
use crate::config::AppConfig;
use crate::reporter::P1Reporter;
use anyhow::Result;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, TimeZone, Utc};
use chrono_tz::Europe::Amsterdam;
use chrono_tz::Tz;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{self, MissedTickBehavior};
use tracing::{error, info, warn};

const MAX_SLEEP_CHUNK: Duration = Duration::from_secs(3600);
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Compute the next 1st-of-month at 00:00:00 Europe/Amsterdam strictly after `now`.
pub fn next_monthly_run(now: DateTime<Tz>) -> DateTime<Tz> {
    let (next_year, next_month) = if now.month() == 12 {
        (now.year() + 1, 1)
    } else {
        (now.year(), now.month() + 1)
    };
    let naive = NaiveDate::from_ymd_opt(next_year, next_month, 1)
        .expect("valid first of month")
        .and_hms_opt(0, 0, 0)
        .unwrap();
    Amsterdam
        .from_local_datetime(&naive)
        .earliest()
        .expect("valid Amsterdam midnight")
}

/// Compute the next Monday at 00:00:00 Europe/Amsterdam strictly after `now`.
pub fn next_weekly_monday_run(now: DateTime<Tz>) -> DateTime<Tz> {
    let days_from_mon = now.weekday().num_days_from_monday() as i64;
    let days_until_next_mon = if days_from_mon == 0 {
        7
    } else {
        7 - days_from_mon
    };
    let next_date = now.date_naive() + ChronoDuration::days(days_until_next_mon);
    let naive = next_date.and_hms_opt(0, 0, 0).unwrap();
    Amsterdam
        .from_local_datetime(&naive)
        .earliest()
        .expect("valid Amsterdam midnight")
}

async fn sleep_until_tz(target: DateTime<Tz>, shutdown: &mut watch::Receiver<bool>) -> bool {
    loop {
        if *shutdown.borrow() {
            return false;
        }
        let now = Utc::now();
        let remaining = target.with_timezone(&Utc) - now;
        if remaining <= ChronoDuration::zero() {
            return true;
        }
        let wait = remaining
            .to_std()
            .unwrap_or(Duration::from_secs(1))
            .min(MAX_SLEEP_CHUNK);
        tokio::select! {
            _ = time::sleep(wait) => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    return false;
                }
            }
        }
    }
}

async fn drain_or_abort(handles: Vec<(&'static str, JoinHandle<()>)>, deadline: Duration) {
    let drain = async {
        for (name, handle) in handles {
            if let Err(e) = handle.await {
                if !e.is_cancelled() {
                    warn!("Task '{}' ended with error during shutdown: {}", name, e);
                }
            }
        }
    };

    // Wait up to `deadline`; if any task is stuck on slow external I/O, Tokio drops the future
    // and exits cleanly before Kubernetes SIGKILLs the container.
    if time::timeout(deadline, drain).await.is_err() {
        warn!(
            "Shutdown drain exceeded {:?}; exiting cleanly without waiting further",
            deadline
        );
    }
}

pub async fn run_daemon(config: AppConfig) -> Result<()> {
    // Synchronously register OS signal handlers BEFORE spawning or performing any startup I/O
    // so SIGINT/SIGTERM during QuestDB initialization cannot race ahead of handler installation.
    #[cfg(unix)]
    let sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    #[cfg(unix)]
    let sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let signal_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        wait_for_registered_signals(sigterm, sigint).await;
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
        let _ = signal_tx.send(true);
    });

    info!("{}", "=".repeat(70));
    info!("P1 Meter Monitor Starting (Rust)");
    info!("{}", "=".repeat(70));

    let mut collector = P1Collector::new(&config)?;
    tokio::select! {
        _ = collector.init_database() => {}
        _ = shutdown_rx.changed() => {
            if *shutdown_rx.borrow() {
                info!("Shutdown signal received during startup. Exiting cleanly.");
                return Ok(());
            }
        }
    }

    if *shutdown_rx.borrow() {
        info!("Shutdown signal received during startup. Exiting cleanly.");
        return Ok(());
    }

    info!(
        "✓ Data collection scheduled every {}s",
        config.collection_interval_secs
    );
    if config.enable_monthly_report {
        info!("✓ Monthly report scheduled (1st of month at 00:00 Europe/Amsterdam)");
    }
    if config.enable_weekly_export {
        info!("✓ Weekly export scheduled (Mondays at 00:00 Europe/Amsterdam)");
    }

    info!("{}", "=".repeat(70));
    info!("System running. Send SIGTERM or Ctrl+C to stop.");
    info!("{}", "=".repeat(70));

    let mut tasks: Vec<(&'static str, JoinHandle<()>)> = Vec::new();

    // Monthly report task
    if config.enable_monthly_report {
        let cfg = config.clone();
        let mut rx = shutdown_rx.clone();
        let handle = tokio::spawn(async move {
            let reporter = match P1Reporter::new(cfg) {
                Ok(r) => r,
                Err(e) => {
                    error!("Failed to initialize reporter for monthly task: {:#}", e);
                    return;
                }
            };
            loop {
                let target = next_monthly_run(Utc::now().with_timezone(&Amsterdam));
                info!("Next monthly report scheduled at {}", target);
                if !sleep_until_tz(target, &mut rx).await {
                    break;
                }
                if let Err(e) = reporter.send_monthly_report().await {
                    error!("Scheduled monthly report failed: {:#}", e);
                }
                tokio::select! {
                    _ = time::sleep(Duration::from_secs(2)) => {}
                    _ = rx.changed() => {
                        if *rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });
        tasks.push(("monthly_report", handle));
    }

    // Weekly CSV export task
    if config.enable_weekly_export {
        let cfg = config.clone();
        let mut rx = shutdown_rx.clone();
        let handle = tokio::spawn(async move {
            let reporter = match P1Reporter::new(cfg) {
                Ok(r) => r,
                Err(e) => {
                    error!("Failed to initialize reporter for weekly task: {:#}", e);
                    return;
                }
            };
            loop {
                let target = next_weekly_monday_run(Utc::now().with_timezone(&Amsterdam));
                info!("Next weekly CSV export scheduled at {}", target);
                if !sleep_until_tz(target, &mut rx).await {
                    break;
                }
                if let Err(e) = reporter.export_weekly_csv().await {
                    error!("Scheduled weekly CSV export failed: {:#}", e);
                }
                tokio::select! {
                    _ = time::sleep(Duration::from_secs(2)) => {}
                    _ = rx.changed() => {
                        if *rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });
        tasks.push(("weekly_export", handle));
    }

    // Collector task
    let interval_secs = config.collection_interval_secs;
    let mut collect_rx = shutdown_rx.clone();
    let collector_handle = tokio::spawn(async move {
        tokio::select! {
            _ = time::sleep(Duration::from_secs(2)) => {}
            _ = collect_rx.changed() => {
                if *collect_rx.borrow() {
                    return;
                }
            }
        }

        if !*collect_rx.borrow() {
            info!("Running initial data collection...");
            let _ = collector.collect().await;
        }

        let mut ticker = time::interval(Duration::from_secs(interval_secs));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticker.tick().await;

        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    let _ = collector.collect().await;
                }
                _ = collect_rx.changed() => {
                    if *collect_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
    tasks.push(("collector", collector_handle));

    // Wait until signal handler sets shutdown = true
    while !*shutdown_rx.borrow() {
        if shutdown_rx.changed().await.is_err() {
            break;
        }
    }

    info!("Shutting down...");
    drain_or_abort(tasks, SHUTDOWN_DRAIN_TIMEOUT).await;
    info!("Shutdown complete.");
    Ok(())
}

#[cfg(unix)]
async fn wait_for_registered_signals(
    mut sigterm: Option<tokio::signal::unix::Signal>,
    mut sigint: Option<tokio::signal::unix::Signal>,
) {
    let term_fut = async {
        match sigterm.as_mut() {
            Some(s) => {
                s.recv().await;
            }
            None => std::future::pending::<()>().await,
        }
    };
    let int_fut = async {
        match sigint.as_mut() {
            Some(s) => {
                s.recv().await;
            }
            None => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    };

    tokio::select! {
        _ = term_fut => {}
        _ = int_fut => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monthly_schedule_rolls_over_year() {
        let dec = Amsterdam.with_ymd_and_hms(2026, 12, 5, 21, 50, 0).unwrap();
        let next = next_monthly_run(dec);
        assert_eq!(next, Amsterdam.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap());

        let exact = Amsterdam.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap();
        let next2 = next_monthly_run(exact);
        assert_eq!(
            next2,
            Amsterdam.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap()
        );
    }

    #[test]
    fn weekly_schedule_picks_next_monday() {
        let sat = Amsterdam.with_ymd_and_hms(2026, 12, 5, 21, 50, 0).unwrap();
        assert_eq!(
            next_weekly_monday_run(sat),
            Amsterdam.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap()
        );

        let mon = Amsterdam.with_ymd_and_hms(2026, 12, 7, 0, 0, 1).unwrap();
        assert_eq!(
            next_weekly_monday_run(mon),
            Amsterdam.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap()
        );
    }
}
