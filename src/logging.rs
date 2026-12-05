use chrono::Utc;
use chrono_tz::Europe::Amsterdam;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

const MAX_LOG_FILE_BYTES: u64 = 20 * 1024 * 1024; // 20 MiB cap to avoid unbounded log growth

struct AmsterdamTimer;

impl FormatTime for AmsterdamTimer {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        let now = Utc::now().with_timezone(&Amsterdam);
        write!(w, "{}", now.format("%Y-%m-%d %H:%M:%S%.3f"))
    }
}

struct RotatingFile {
    path: PathBuf,
    file: Option<File>,
    written: u64,
}

impl RotatingFile {
    fn open(path: &Path) -> Option<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let file = OpenOptions::new().create(true).append(true).open(path).ok()?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Some(Self {
            path: path.to_path_buf(),
            file: Some(file),
            written,
        })
    }

    fn write_bytes(&mut self, buf: &[u8]) {
        if self.written + buf.len() as u64 > MAX_LOG_FILE_BYTES {
            self.file = None;
            let backup = self.path.with_extension("log.1");
            let _ = fs::rename(&self.path, &backup);
            self.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
            self.written = 0;
        }
        if let Some(ref mut f) = self.file {
            if f.write_all(buf).is_ok() {
                self.written += buf.len() as u64;
            }
        }
    }
}

#[derive(Clone)]
struct TeeMakeWriter {
    file: Option<Arc<Mutex<RotatingFile>>>,
}

struct TeeWriter {
    stdout: io::Stdout,
    file: Option<Arc<Mutex<RotatingFile>>>,
}

impl<'a> MakeWriter<'a> for TeeMakeWriter {
    type Writer = TeeWriter;

    fn make_writer(&'a self) -> Self::Writer {
        TeeWriter {
            stdout: io::stdout(),
            file: self.file.clone(),
        }
    }
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.stdout.write(buf)?;
        if let Some(ref file) = self.file {
            if let Ok(mut guard) = file.lock() {
                guard.write_bytes(&buf[..n]);
            }
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stdout.flush()?;
        if let Some(ref file) = self.file {
            if let Ok(mut guard) = file.lock() {
                if let Some(ref mut f) = guard.file {
                    let _ = f.flush();
                }
            }
        }
        Ok(())
    }
}

/// Initializes tracing to stdout and optionally to `log_file` (when `enable_file` is true).
pub fn init(log_file: Option<&Path>) {
    let file = log_file
        .and_then(RotatingFile::open)
        .map(|rf| Arc::new(Mutex::new(rf)));

    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_timer(AmsterdamTimer)
        .with_target(true)
        .with_ansi(false)
        .with_writer(TeeMakeWriter { file })
        .try_init();
}
