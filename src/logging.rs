use chrono::Utc;
use chrono_tz::Europe::Amsterdam;
use std::fs;
use std::path::Path;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt, EnvFilter};

#[derive(Clone, Copy)]
struct AmsterdamTimer;

impl FormatTime for AmsterdamTimer {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        let now = Utc::now().with_timezone(&Amsterdam);
        write!(w, "{}", now.format("%Y-%m-%d %H:%M:%S%.3f"))
    }
}

/// Initializes tracing to stdout and optionally a daily rotating log file (7-day retention).
pub fn init(log_file: Option<&Path>) {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    let stdout_layer = fmt::layer()
        .with_timer(AmsterdamTimer)
        .with_target(true)
        .with_ansi(false);

    let file_layer = log_file.and_then(|path| {
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let prefix = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("p1-meter-monitor.log");

        if let Err(e) = fs::create_dir_all(dir) {
            eprintln!(
                "Warning: could not create log directory {:?}: {} (falling back to stdout only)",
                dir, e
            );
            return None;
        }

        match RollingFileAppender::builder()
            .rotation(Rotation::DAILY)
            .filename_prefix(prefix)
            .max_log_files(7)
            .build(dir)
        {
            Ok(appender) => Some(
                fmt::layer()
                    .with_timer(AmsterdamTimer)
                    .with_target(true)
                    .with_ansi(false)
                    .with_writer(appender),
            ),
            Err(e) => {
                eprintln!(
                    "Warning: could not initialize log file {:?}: {} (falling back to stdout only)",
                    path, e
                );
                None
            }
        }
    });

    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(stdout_layer)
        .with(file_layer)
        .try_init();
}
