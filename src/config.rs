use anyhow::{bail, Context, Result};
use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub p1_api_url: String,
    pub collection_interval_secs: u64,
    pub questdb: QuestDbConfig,
    pub enable_monthly_report: bool,
    pub enable_weekly_export: bool,
    pub output_dir: PathBuf,
    pub log_file: PathBuf,
}

#[derive(Debug, Clone)]
pub struct QuestDbConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpSecurity {
    ImplicitTls,
    StartTls,
    Plain,
}

impl SmtpSecurity {
    pub fn display_label(self) -> &'static str {
        match self {
            SmtpSecurity::ImplicitTls => "SSL/TLS (implicit)",
            SmtpSecurity::StartTls => "STARTTLS",
            SmtpSecurity::Plain => "None",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EmailConfig {
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_user: String,
    pub smtp_pass: String,
    pub smtp_from: String,
    pub smtp_from_name: String,
    pub smtp_to: Vec<String>,
    pub security: SmtpSecurity,
}

impl AppConfig {
    pub fn from_env() -> Result<Self> {
        let _ = dotenvy::dotenv();

        let p1_api_url = env_or("P1_API_URL", "http://192.168.1.123/api/v1/data");
        let collection_interval_secs: u64 = env_or("COLLECTION_INTERVAL", "60")
            .parse()
            .context("COLLECTION_INTERVAL must be a positive integer")?;
        if collection_interval_secs == 0 {
            bail!("COLLECTION_INTERVAL must be greater than 0");
        }

        let questdb = QuestDbConfig::from_env()?;
        let enable_monthly_report = parse_bool(&env_or("ENABLE_MONTHLY_REPORT", "true"));
        let enable_weekly_export = parse_bool(&env_or("ENABLE_WEEKLY_EXPORT", "false"));
        let output_dir = PathBuf::from(env_or("OUTPUT_DIR", "/output"));
        let log_file = PathBuf::from(env_or("LOG_FILE", "/var/log/p1-meter-monitor.log"));

        Ok(Self {
            p1_api_url,
            collection_interval_secs,
            questdb,
            enable_monthly_report,
            enable_weekly_export,
            output_dir,
            log_file,
        })
    }
}

impl QuestDbConfig {
    pub fn from_env() -> Result<Self> {
        let _ = dotenvy::dotenv();

        let host = env_or("QUESTDB_HOST", "localhost");
        let port: u16 = env_or("QUESTDB_PORT", "8812")
            .parse()
            .context("QUESTDB_PORT must be a valid port number")?;
        let user = env_or("QUESTDB_USER", "admin");
        let password = env_or("QUESTDB_PASSWORD", "quest");
        let database = env_or("QUESTDB_DATABASE", "qdb");

        Ok(Self {
            host,
            port,
            user,
            password,
            database,
        })
    }
}

impl EmailConfig {
    pub fn from_env() -> Result<Self> {
        let _ = dotenvy::dotenv();

        let smtp_host = env::var("SMTP_HOST").context("SMTP_HOST environment variable is missing")?;
        let smtp_port: u16 = env_or("SMTP_PORT", "587")
            .parse()
            .context("SMTP_PORT must be a valid port number")?;
        let smtp_user = env::var("SMTP_USER").context("SMTP_USER environment variable is missing")?;
        let smtp_pass = env::var("SMTP_PASS").context("SMTP_PASS environment variable is missing")?;
        let smtp_from = env::var("SMTP_FROM")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| smtp_user.clone());
        let smtp_from_name = env_or("SMTP_FROM_NAME", "P1 Meter Systeem");

        let smtp_to_raw = env::var("P1_EMAIL_TO").unwrap_or_default();
        let smtp_to: Vec<String> = smtp_to_raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if smtp_to.is_empty() {
            bail!("P1_EMAIL_TO is empty or missing");
        }

        let security = match env::var("SMTP_TLS").ok().as_deref().map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("false") || v == "0" || v.eq_ignore_ascii_case("none") => {
                SmtpSecurity::Plain
            }
            Some(v) if v.eq_ignore_ascii_case("ssl") || v.eq_ignore_ascii_case("implicit") => {
                SmtpSecurity::ImplicitTls
            }
            Some(v) if v.eq_ignore_ascii_case("starttls") => SmtpSecurity::StartTls,
            _ => {
                if smtp_port == 465 {
                    SmtpSecurity::ImplicitTls
                } else {
                    SmtpSecurity::StartTls
                }
            }
        };

        Ok(Self {
            smtp_host,
            smtp_port,
            smtp_user,
            smtp_pass,
            smtp_from,
            smtp_from_name,
            smtp_to,
            security,
        })
    }
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn parse_bool(val: &str) -> bool {
    val.trim().eq_ignore_ascii_case("true") || val.trim() == "1"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_bool() {
        assert!(parse_bool("true"));
        assert!(parse_bool("TRUE"));
        assert!(parse_bool(" True "));
        assert!(parse_bool("1"));
        assert!(!parse_bool("false"));
        assert!(!parse_bool("0"));
        assert!(!parse_bool(""));
    }
}
