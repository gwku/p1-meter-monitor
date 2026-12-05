use crate::collector::P1Collector;
use crate::config::AppConfig;
use crate::reporter::P1Reporter;
use anyhow::Result;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, TimeZone, Utc};
use chrono_tz::Europe::Amsterdam;
use chrono_tz::Tz;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{self, MissedTickBehavior};
use tracing::{error, info};

const MAX_SLEEP_CHUNK: Duration = Duration::from_secs(3600);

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

pub async fn run_daemon(config: AppConfig) -> Result<()> {
    info!("{}", "=".repeat(70));
    info!("P1 Meter Monitor Starting (Rust)");
    info!("{}", "=".repeat(70));

    let mut collector = P1Collector::new(&config)?;
    collector.init_database().await;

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

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Monthly report task
    let monthly_handle = if config.enable_monthly_report {
        let cfg = config.clone();
        let mut rx = shutdown_rx.clone();
        Some(tokio::spawn(async move {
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
                // Advance past the exact trigger second before computing next month
                time::sleep(Duration::from_secs(2)).await;
            }
        }))
    } else {
        None
    };

    // Weekly CSV export task
    let weekly_handle = if config.enable_weekly_export {
        let cfg = config.clone();
        let mut rx = shutdown_rx.clone();
        Some(tokio::spawn(async move {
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
                time::sleep(Duration::from_secs(2)).await;
            }
        }))
    } else {
        None
    };

    // Collector task
    let interval_secs = config.collection_interval_secs;
    let mut collect_rx = shutdown_rx.clone();
    let collector_handle = tokio::spawn(async move {
        // Brief startup settle delay (2s vs Python's 10s for near-zero rollout gap)
        tokio::select! {
            _ = time::sleep(Duration::from_secs(2)) => {}
            _ = collect_rx.changed() => {
                if *collect_rx.borrow() {
                    return;
                }
            }
        }

        info!("Running initial data collection...");
        let _ = collector.collect().await;

        let mut ticker = time::interval(Duration::from_secs(interval_secs));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // Consume the immediate first tick since we just collected above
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

    // Wait for SIGINT or SIGTERM
    wait_for_shutdown_signal().await;
    info!("Shutting down...");
    let _ = shutdown_tx.send(true);

    let _ = collector_handle.await;
    if let Some(h) = monthly_handle {
        let _ = h.await;
    }
    if let Some(h) = weekly_handle {
        let _ = h.await;
    }

    info!("Shutdown complete.");
    Ok(())
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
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
        // 2026-12-05 is Saturday -> next Monday is 2026-12-07
        let sat = Amsterdam.with_ymd_and_hms(2026, 12, 5, 21, 50, 0).unwrap();
        assert_eq!(
            next_weekly_monday_run(sat),
            Amsterdam.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap()
        );

        // 2026-12-07 is Monday -> next Monday is 2026-12-14
        let mon = Amsterdam.with_ymd_and_hms(2026, 12, 7, 0, 0, 1).unwrap();
        assert_eq!(
            next_weekly_monday_run(mon),
            Amsterdam.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap()
        );
    }
}
