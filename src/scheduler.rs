use crate::collector::P1Collector;
use crate::config::AppConfig;
use crate::reporter::{amsterdam_midnight, amsterdam_now, P1Reporter};
use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, TimeZone, Utc};
use chrono_tz::Europe::Amsterdam;
use chrono_tz::Tz;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{self, MissedTickBehavior};
use tracing::{error, info, warn};

const MAX_SLEEP_CHUNK: Duration = Duration::from_secs(3600);
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

const MONTHLY_STATE_FILE: &str = ".last-monthly-report";
const REPORT_RETRY_MIN: Duration = Duration::from_secs(5 * 60);
const REPORT_RETRY_MAX: Duration = Duration::from_secs(60 * 60);

fn first_of_next_month(date: NaiveDate) -> NaiveDate {
    let (year, month) = if date.month() == 12 {
        (date.year() + 1, 1)
    } else {
        (date.year(), date.month() + 1)
    };
    NaiveDate::from_ymd_opt(year, month, 1).expect("valid first of month")
}

/// Remembers on disk up to which month reports have been handled, so that a failed or missed
/// report is sent later instead of being skipped.
struct MonthlyReportState {
    path: PathBuf,
    /// First day after the last reported month, e.g. 2026-12-01 once November is done.
    reported_until: NaiveDate,
}

impl MonthlyReportState {
    /// Loads the state. On first use every month before the current one counts as reported,
    /// so that an upgrade does not send old reports again.
    fn load(output_dir: &Path, today: NaiveDate) -> Self {
        let path = output_dir.join(MONTHLY_STATE_FILE);
        let stored = match fs::read_to_string(&path) {
            Ok(text) => match NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d") {
                Ok(date) => date.with_day(1),
                Err(e) => {
                    warn!("Ignoring invalid monthly report state in {:?}: {}", path, e);
                    None
                }
            },
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => {
                warn!("Cannot read monthly report state {:?}: {}", path, e);
                None
            }
        };
        if let Some(reported_until) = stored {
            return Self {
                path,
                reported_until,
            };
        }

        let state = Self {
            path,
            reported_until: today.with_day(1).expect("valid first of month"),
        };
        state.save_or_warn();
        state
    }

    /// End (exclusive) of the next month to report, which is also when that report is due.
    fn next_month_end(&self) -> NaiveDate {
        first_of_next_month(self.reported_until)
    }

    fn mark_reported(&mut self) {
        self.reported_until = self.next_month_end();
        self.save_or_warn();
    }

    fn save_or_warn(&self) {
        if let Err(e) = self.save() {
            warn!(
                "Cannot save monthly report state; after a restart a missed report may be skipped or sent twice: {:#}",
                e
            );
        }
    }

    fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("Failed to create {:?}", dir))?;
        }
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, self.reported_until.to_string())
            .with_context(|| format!("Failed to write {:?}", tmp))?;
        fs::rename(&tmp, &self.path)
            .with_context(|| format!("Failed to replace {:?}", self.path))
    }
}

/// Sends each monthly report when it is due and keeps retrying until it succeeds.
async fn run_monthly_reports(
    reporter: P1Reporter,
    mut state: MonthlyReportState,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut retry_delay = REPORT_RETRY_MIN;
    loop {
        let month_end = state.next_month_end();
        let due = amsterdam_midnight(month_end);
        if due > amsterdam_now() {
            info!("Next monthly report scheduled at {}", due);
        }
        if !sleep_until_tz(due, &mut shutdown).await {
            return;
        }

        match reporter.send_monthly_report(month_end).await {
            Ok(sent) => {
                if !sent {
                    warn!("No data for the month before {}; no report sent", month_end);
                }
                state.mark_reported();
                retry_delay = REPORT_RETRY_MIN;
            }
            Err(e) => {
                error!(
                    "Monthly report failed, retrying in {} minutes: {:#}",
                    retry_delay.as_secs() / 60,
                    e
                );
                let retry_at =
                    amsterdam_now() + ChronoDuration::seconds(retry_delay.as_secs() as i64);
                if !sleep_until_tz(retry_at, &mut shutdown).await {
                    return;
                }
                retry_delay = (retry_delay * 2).min(REPORT_RETRY_MAX);
            }
        }
    }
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
        let reporter = P1Reporter::new(config.clone())?;
        let state = MonthlyReportState::load(&config.output_dir, amsterdam_now().date_naive());
        let handle = tokio::spawn(run_monthly_reports(reporter, state, shutdown_rx.clone()));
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

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn first_use_waits_for_the_current_month_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let state = MonthlyReportState::load(dir.path(), date(2026, 12, 23));
        assert_eq!(state.next_month_end(), date(2027, 1, 1));
    }

    #[test]
    fn missed_report_is_still_due_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        MonthlyReportState::load(dir.path(), date(2026, 12, 23));

        // Down over new year: the December report is due immediately on the next start.
        let mut state = MonthlyReportState::load(dir.path(), date(2027, 1, 4));
        assert_eq!(state.next_month_end(), date(2027, 1, 1));

        state.mark_reported();
        let state = MonthlyReportState::load(dir.path(), date(2027, 1, 4));
        assert_eq!(state.next_month_end(), date(2027, 2, 1));
    }

    #[test]
    fn invalid_state_does_not_resend_old_reports() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(MONTHLY_STATE_FILE), "garbage").unwrap();
        let state = MonthlyReportState::load(dir.path(), date(2026, 12, 23));
        assert_eq!(state.next_month_end(), date(2027, 1, 1));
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
