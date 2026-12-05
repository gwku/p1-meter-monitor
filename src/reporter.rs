use crate::charts::{generate_period_graph, generate_yearly_graph, PeriodGraphAccumulator};
use crate::config::AppConfig;
use crate::db::{MeterRecord, PeriodStats, QuestDbClient};
use crate::email::EmailSender;
use crate::p1_api::{P1ApiClient, P1Reading};
use crate::templates::{generate_monthly_html, generate_test_email_html, MonthlyHtmlOptions};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Europe::Amsterdam;
use chrono_tz::Tz;
use clap::ValueEnum;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::time::Instant;
use tracing::{error, info, warn};

const CSV_HEADERS: [&str; 15] = [
    "timestamp",
    "total_power_import_kwh",
    "total_power_import_t1_kwh",
    "total_power_import_t2_kwh",
    "total_power_export_kwh",
    "total_power_export_t1_kwh",
    "total_power_export_t2_kwh",
    "active_power_w",
    "active_power_l1_w",
    "active_power_l2_w",
    "active_power_l3_w",
    "total_gas_m3",
    "gas_timestamp",
    "meter_model",
    "unique_id",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PeriodPreset {
    Today,
    Yesterday,
    Week,
    #[value(name = "this-week")]
    ThisWeek,
    #[value(name = "last-week")]
    LastWeek,
    Month,
    #[value(name = "this-month")]
    ThisMonth,
    Year,
    #[value(name = "this-year")]
    ThisYear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportKind {
    Monthly,
    MonthToDate,
    Other,
}

#[derive(Debug, Clone)]
pub struct PeriodSpec {
    pub start: DateTime<Tz>,
    pub end: DateTime<Tz>,
    pub name: String,
    pub kind: ReportKind,
}

pub fn amsterdam_now() -> DateTime<Tz> {
    Utc::now().with_timezone(&Amsterdam)
}

pub fn amsterdam_midnight(date: NaiveDate) -> DateTime<Tz> {
    let naive = date.and_hms_opt(0, 0, 0).expect("valid midnight");
    Amsterdam
        .from_local_datetime(&naive)
        .earliest()
        .expect("valid Amsterdam midnight")
}

pub fn first_of_month_amsterdam(date: NaiveDate) -> DateTime<Tz> {
    let first = NaiveDate::from_ymd_opt(date.year(), date.month(), 1).expect("valid day 1");
    amsterdam_midnight(first)
}

pub fn previous_month_start_amsterdam(current_month_start: DateTime<Tz>) -> DateTime<Tz> {
    let prev_date = current_month_start.date_naive() - Duration::days(1);
    first_of_month_amsterdam(prev_date)
}

pub fn is_single_full_month(start: DateTime<Tz>, end: DateTime<Tz>) -> bool {
    if start.time() != NaiveTime::MIN || end.time() != NaiveTime::MIN {
        return false;
    }
    if start.day() != 1 || end.day() != 1 {
        return false;
    }
    let (expected_year, expected_month) = if start.month() == 12 {
        (start.year() + 1, 1)
    } else {
        (start.year(), start.month() + 1)
    };
    end.year() == expected_year && end.month() == expected_month
}

pub fn calculate_period(period: PeriodPreset, now: DateTime<Tz>) -> PeriodSpec {
    let today_date = now.date_naive();
    let today = amsterdam_midnight(today_date);

    match period {
        PeriodPreset::Today => PeriodSpec {
            start: today,
            end: now,
            name: "Vandaag".to_string(),
            kind: ReportKind::Other,
        },
        PeriodPreset::Yesterday => PeriodSpec {
            start: amsterdam_midnight(today_date - Duration::days(1)),
            end: today,
            name: "Gisteren".to_string(),
            kind: ReportKind::Other,
        },
        PeriodPreset::Week => PeriodSpec {
            start: amsterdam_midnight(today_date - Duration::days(7)),
            end: now,
            name: "Afgelopen 7 dagen".to_string(),
            kind: ReportKind::Other,
        },
        PeriodPreset::ThisWeek => {
            let days_since_monday = today_date.weekday().num_days_from_monday() as i64;
            let week_start = amsterdam_midnight(today_date - Duration::days(days_since_monday));
            PeriodSpec {
                start: week_start,
                end: now,
                name: "Deze week".to_string(),
                kind: ReportKind::Other,
            }
        }
        PeriodPreset::LastWeek => {
            let days_since_monday = today_date.weekday().num_days_from_monday() as i64;
            let last_sunday = today_date - Duration::days(days_since_monday + 1);
            let last_monday = last_sunday - Duration::days(6);
            PeriodSpec {
                start: amsterdam_midnight(last_monday),
                end: amsterdam_midnight(last_sunday + Duration::days(1)),
                name: "Vorige week".to_string(),
                kind: ReportKind::Other,
            }
        }
        PeriodPreset::Month => {
            let first_of_this_month = first_of_month_amsterdam(today_date);
            let last_month_start = previous_month_start_amsterdam(first_of_this_month);
            PeriodSpec {
                start: last_month_start,
                end: first_of_this_month,
                name: last_month_start.format("%B %Y").to_string(),
                kind: ReportKind::Monthly,
            }
        }
        PeriodPreset::ThisMonth => {
            let first_of_this_month = first_of_month_amsterdam(today_date);
            PeriodSpec {
                start: first_of_this_month,
                end: now,
                name: now.format("%B %Y (tot nu)").to_string(),
                kind: ReportKind::MonthToDate,
            }
        }
        PeriodPreset::Year => {
            let first_of_this_year =
                amsterdam_midnight(NaiveDate::from_ymd_opt(today_date.year(), 1, 1).unwrap());
            let last_year_start =
                amsterdam_midnight(NaiveDate::from_ymd_opt(today_date.year() - 1, 1, 1).unwrap());
            PeriodSpec {
                start: last_year_start,
                end: first_of_this_year,
                name: last_year_start.year().to_string(),
                kind: ReportKind::Other,
            }
        }
        PeriodPreset::ThisYear => {
            let first_of_year =
                amsterdam_midnight(NaiveDate::from_ymd_opt(today_date.year(), 1, 1).unwrap());
            PeriodSpec {
                start: first_of_year,
                end: now,
                name: format!("{} (tot nu)", now.year()),
                kind: ReportKind::Other,
            }
        }
    }
}

/// Computes the previous-month comparison window in Amsterdam time.
/// - `Monthly`: full preceding month `[prev_start, start)`.
/// - `MonthToDate`: equivalent elapsed window `[prev_start, min(prev_start + elapsed, start))`.
pub fn comparison_window(spec: &PeriodSpec) -> Option<(DateTime<Tz>, DateTime<Tz>)> {
    match spec.kind {
        ReportKind::Monthly => {
            let prev_start = previous_month_start_amsterdam(spec.start);
            Some((prev_start, spec.start))
        }
        ReportKind::MonthToDate => {
            let prev_start = previous_month_start_amsterdam(spec.start);
            let elapsed = spec.end.signed_duration_since(spec.start);
            let prev_end = (prev_start + elapsed).min(spec.start);
            Some((prev_start, prev_end))
        }
        ReportKind::Other => None,
    }
}

/// Computes the inclusive end date for display and filenames in Amsterdam time.
/// Exclusive midnight bounds (`YYYY-MM-DD 00:00:00` > `start`) map to the previous calendar day,
/// while intraday timestamps (e.g. `today`, `this-month`) keep their own calendar date.
pub fn inclusive_display_end(start: DateTime<Tz>, end: DateTime<Tz>) -> NaiveDate {
    if end > start && end.time() == NaiveTime::MIN {
        end.date_naive() - Duration::days(1)
    } else {
        end.date_naive()
    }
}

pub fn format_python_timestamp(ts: NaiveDateTime) -> String {
    let micros = ts.and_utc().timestamp_subsec_micros();
    if micros == 0 {
        ts.format("%Y-%m-%d %H:%M:%S").to_string()
    } else {
        format!("{}.{:06}", ts.format("%Y-%m-%d %H:%M:%S"), micros)
    }
}

pub fn format_csv_opt_float(v: Option<f64>) -> String {
    match v {
        Some(n) if n.is_finite() => {
            if n.fract() == 0.0 {
                format!("{:.1}", n)
            } else {
                format!("{}", n)
            }
        }
        _ => String::new(),
    }
}

pub fn format_csv_opt_i64(v: Option<i64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_default()
}

fn write_csv_record<W: Write>(wtr: &mut csv::Writer<W>, r: &MeterRecord) -> Result<()> {
    wtr.write_record([
        format_python_timestamp(r.timestamp),
        format_csv_opt_float(r.total_power_import_kwh),
        format_csv_opt_float(r.total_power_import_t1_kwh),
        format_csv_opt_float(r.total_power_import_t2_kwh),
        format_csv_opt_float(r.total_power_export_kwh),
        format_csv_opt_float(r.total_power_export_t1_kwh),
        format_csv_opt_float(r.total_power_export_t2_kwh),
        format_csv_opt_float(r.active_power_w),
        format_csv_opt_float(r.active_power_l1_w),
        format_csv_opt_float(r.active_power_l2_w),
        format_csv_opt_float(r.active_power_l3_w),
        format_csv_opt_float(r.total_gas_m3),
        format_csv_opt_i64(r.gas_timestamp),
        r.meter_model.clone(),
        r.unique_id.clone(),
    ])?;
    Ok(())
}

pub fn records_to_csv(rows: &[MeterRecord]) -> Result<Option<String>> {
    if rows.is_empty() {
        return Ok(None);
    }
    let mut wtr = csv::WriterBuilder::new().from_writer(Vec::with_capacity(rows.len() * 180));
    wtr.write_record(CSV_HEADERS)?;
    for r in rows {
        write_csv_record(&mut wtr, r)?;
    }
    let bytes = wtr.into_inner()?;
    Ok(Some(String::from_utf8(bytes)?))
}

pub struct GeneratedReport {
    pub subject: String,
    pub display_name: String,
    pub html_content: String,
    pub csv_content: Option<String>,
    pub csv_filename: String,
    pub stats: PeriodStats,
    pub timings: ReportTimings,
}

#[derive(Debug, Default, Clone)]
pub struct ReportTimings {
    pub stats_ms: f64,
    pub prev_stats_ms: f64,
    pub live_fetch_ms: f64,
    pub csv_export_ms: f64,
    pub period_graph_ms: f64,
    pub yearly_graph_ms: f64,
    pub html_render_ms: f64,
    pub total_ms: f64,
    pub csv_bytes: usize,
    pub period_graph_b64_bytes: usize,
    pub yearly_graph_b64_bytes: usize,
    pub html_bytes: usize,
}

pub struct P1Reporter {
    config: AppConfig,
    db: QuestDbClient,
    api: P1ApiClient,
}

impl P1Reporter {
    pub fn new(config: AppConfig) -> Result<Self> {
        let db = QuestDbClient::new(config.questdb.clone());
        let api = P1ApiClient::new(config.p1_api_url.clone())?;
        Ok(Self { config, db, api })
    }

    async fn get_live_data(&self) -> Option<P1Reading> {
        match self.api.fetch().await {
            Ok(reading) => Some(reading),
            Err(e) => {
                error!("Failed to fetch live data: {:#}", e);
                None
            }
        }
    }

    /// Streams weekly CSV (last 7 days) directly to disk in O(1) memory.
    pub async fn export_weekly_csv(&self) -> Result<()> {
        let now = amsterdam_now();
        fs::create_dir_all(&self.config.output_dir).with_context(|| {
            format!(
                "Failed to create output directory {:?}",
                self.config.output_dir
            )
        })?;
        let filename = self
            .config
            .output_dir
            .join(format!("p1_export_week_{}.csv", now.format("%Y%m%d")));
        let tmp_path = filename.with_extension("csv.tmp");

        let file = File::create(&tmp_path)
            .with_context(|| format!("Failed to create temporary weekly CSV {:?}", tmp_path))?;
        let mut wtr = csv::WriterBuilder::new().from_writer(BufWriter::new(file));
        let mut wrote_header = false;

        let count = self
            .db
            .stream_last_7_days_rows(|rec| {
                if !wrote_header {
                    wtr.write_record(CSV_HEADERS)?;
                    wrote_header = true;
                }
                write_csv_record(&mut wtr, &rec)
            })
            .await;

        match count {
            Ok(0) => {
                drop(wtr);
                let _ = fs::remove_file(&tmp_path);
                warn!("No data available for weekly CSV export");
                Ok(())
            }
            Ok(n) => {
                wtr.flush()?;
                drop(wtr);
                fs::rename(&tmp_path, &filename).with_context(|| {
                    format!("Failed to finalize weekly CSV {:?}", filename)
                })?;
                info!(
                    "✓ Weekly CSV exported: {} ({} rows)",
                    filename.display(),
                    n
                );
                Ok(())
            }
            Err(e) => {
                drop(wtr);
                let _ = fs::remove_file(&tmp_path);
                Err(e)
            }
        }
    }

    /// Streams period rows directly to a CSV file on disk in O(1) memory.
    pub async fn write_csv_to_file(
        &self,
        start: DateTime<Tz>,
        end: DateTime<Tz>,
        output: &Path,
    ) -> Result<()> {
        info!("Exporting CSV (streaming)...");
        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let tmp_path = output.with_extension("csv.tmp");
        let file = File::create(&tmp_path)
            .with_context(|| format!("Failed to create CSV file {:?}", tmp_path))?;
        let mut wtr = csv::WriterBuilder::new().from_writer(BufWriter::new(file));
        let mut wrote_header = false;

        let start_utc = start.with_timezone(&Utc).naive_utc();
        let end_utc = end.with_timezone(&Utc).naive_utc();

        let count = self
            .db
            .stream_period_rows(start_utc, end_utc, |rec| {
                if !wrote_header {
                    wtr.write_record(CSV_HEADERS)?;
                    wrote_header = true;
                }
                write_csv_record(&mut wtr, &rec)
            })
            .await;

        match count {
            Ok(0) => {
                drop(wtr);
                let _ = fs::remove_file(&tmp_path);
                bail!("No data available for the specified period");
            }
            Ok(n) => {
                wtr.flush()?;
                drop(wtr);
                fs::rename(&tmp_path, output)
                    .with_context(|| format!("Failed to write CSV file {:?}", output))?;
                info!("✓ CSV exported to {} ({} rows)", output.display(), n);
                Ok(())
            }
            Err(e) => {
                drop(wtr);
                let _ = fs::remove_file(&tmp_path);
                Err(e)
            }
        }
    }

    pub async fn build_period_report(
        &self,
        spec: &PeriodSpec,
        include_csv: bool,
    ) -> Result<Option<GeneratedReport>> {
        let total_started = Instant::now();
        let display_end = inclusive_display_end(spec.start, spec.end);
        let start_utc = spec.start.with_timezone(&Utc).naive_utc();
        let end_utc = spec.end.with_timezone(&Utc).naive_utc();

        info!("{}", "=".repeat(70));
        info!(
            "Generating report: {} to {}",
            spec.start.date_naive(),
            display_end
        );
        info!("{}", "=".repeat(70));

        let mut timings = ReportTimings::default();

        let t = Instant::now();
        let stats = self.db.get_period_stats(start_utc, end_utc).await?;
        timings.stats_ms = t.elapsed().as_secs_f64() * 1000.0;

        if stats.total_records == 0 {
            warn!(
                "No data available for period {} to {}",
                spec.start.date_naive(),
                display_end
            );
            return Ok(None);
        }

        let show_comparison = matches!(spec.kind, ReportKind::Monthly | ReportKind::MonthToDate);

        let prev_month_stats = if let Some((prev_start, prev_end)) = comparison_window(spec) {
            let t = Instant::now();
            let prev_start_utc = prev_start.with_timezone(&Utc).naive_utc();
            let prev_end_utc = prev_end.with_timezone(&Utc).naive_utc();
            let res = match self.db.get_period_stats(prev_start_utc, prev_end_utc).await {
                Ok(s) => Some(s),
                Err(e) => {
                    warn!("Could not get previous month stats: {:#}", e);
                    None
                }
            };
            timings.prev_stats_ms = t.elapsed().as_secs_f64() * 1000.0;
            res
        } else {
            None
        };

        let t = Instant::now();
        let live_data = self.get_live_data().await;
        timings.live_fetch_ms = t.elapsed().as_secs_f64() * 1000.0;

        // Stream rows once: feed O(1)-memory chart decimator and (when requested) CSV buffer.
        let (csv_content, graph_image) = if include_csv {
            let t_csv = Instant::now();
            let mut acc = PeriodGraphAccumulator::new(
                start_utc.and_utc().timestamp(),
                end_utc.and_utc().timestamp(),
            );
            let mut wtr = csv::WriterBuilder::new().from_writer(Vec::new());
            let mut wrote_header = false;

            let row_count = self
                .db
                .stream_period_rows(start_utc, end_utc, |rec| {
                    acc.push(
                        rec.timestamp.and_utc().timestamp(),
                        rec.active_power_w,
                        rec.total_power_import_kwh,
                        rec.total_power_export_kwh,
                    );
                    if !wrote_header {
                        wtr.write_record(CSV_HEADERS)?;
                        wrote_header = true;
                    }
                    write_csv_record(&mut wtr, &rec)
                })
                .await?;

            let csv = if row_count > 0 {
                let bytes = wtr.into_inner()?;
                Some(String::from_utf8(bytes)?)
            } else {
                None
            };
            timings.csv_export_ms = t_csv.elapsed().as_secs_f64() * 1000.0;
            timings.csv_bytes = csv.as_ref().map(|s| s.len()).unwrap_or(0);

            info!("Generating period graph...");
            let t_graph = Instant::now();
            let graph = match acc.finish() {
                Some(series) => match generate_period_graph(&series) {
                    Ok(Some(img)) => {
                        info!("✓ Period graph generated successfully");
                        Some(img)
                    }
                    Ok(None) => {
                        warn!("No period graph generated (insufficient data)");
                        None
                    }
                    Err(e) => {
                        warn!("Period graph generation failed: {:#}", e);
                        None
                    }
                },
                None => {
                    warn!("No period graph generated (insufficient data)");
                    None
                }
            };
            timings.period_graph_ms = t_graph.elapsed().as_secs_f64() * 1000.0;
            timings.period_graph_b64_bytes = graph.as_ref().map(|s| s.len()).unwrap_or(0);
            (csv, graph)
        } else {
            info!("Generating period graph...");
            let t = Instant::now();
            let graph = match self.db.stream_period_graph_series(start_utc, end_utc).await {
                Ok(Some(series)) => match generate_period_graph(&series) {
                    Ok(Some(img)) => {
                        info!("✓ Period graph generated successfully");
                        Some(img)
                    }
                    Ok(None) => {
                        warn!("No period graph generated (insufficient data)");
                        None
                    }
                    Err(e) => {
                        warn!("Period graph generation failed: {:#}", e);
                        None
                    }
                },
                Ok(None) => {
                    warn!("No period graph generated (insufficient data)");
                    None
                }
                Err(e) => {
                    warn!("Period graph query failed: {:#}", e);
                    None
                }
            };
            timings.period_graph_ms = t.elapsed().as_secs_f64() * 1000.0;
            timings.period_graph_b64_bytes = graph.as_ref().map(|s| s.len()).unwrap_or(0);
            (None, graph)
        };

        let yearly_graph_image = if show_comparison {
            info!("Generating yearly graph...");
            let t = Instant::now();
            let year = spec.start.year();
            let img = match self.db.get_yearly_monthly_totals(year).await {
                Ok(monthly) => match generate_yearly_graph(year, &monthly) {
                    Ok(Some(img)) => {
                        info!("✓ Yearly graph generated successfully");
                        Some(img)
                    }
                    Ok(None) => {
                        warn!("No yearly graph generated (insufficient data)");
                        None
                    }
                    Err(e) => {
                        warn!("Yearly graph generation failed: {:#}", e);
                        None
                    }
                },
                Err(e) => {
                    warn!("Yearly graph query failed: {:#}", e);
                    None
                }
            };
            timings.yearly_graph_ms = t.elapsed().as_secs_f64() * 1000.0;
            timings.yearly_graph_b64_bytes = img.as_ref().map(|s| s.len()).unwrap_or(0);
            img
        } else {
            None
        };

        let display_name = match spec.kind {
            ReportKind::Monthly | ReportKind::MonthToDate => spec.start.format("%B %Y").to_string(),
            ReportKind::Other => {
                if !spec.name.is_empty() {
                    spec.name.clone()
                } else {
                    format!(
                        "{} tot {}",
                        spec.start.format("%d-%m-%Y"),
                        display_end.format("%d-%m-%Y")
                    )
                }
            }
        };

        let (report_title, report_type) = if show_comparison {
            ("Maandoverzicht", "maandoverzicht")
        } else {
            ("Rapport", "rapport")
        };

        let t = Instant::now();
        let html_content = generate_monthly_html(
            &stats,
            live_data.as_ref(),
            &MonthlyHtmlOptions {
                has_csv_attachment: include_csv && csv_content.is_some(),
                graph_image: graph_image.as_deref(),
                yearly_graph_image: yearly_graph_image.as_deref(),
                prev_month_stats: prev_month_stats.as_ref(),
                report_title,
                report_type,
                is_monthly: show_comparison,
            },
        );
        timings.html_render_ms = t.elapsed().as_secs_f64() * 1000.0;
        timings.html_bytes = html_content.len();
        timings.total_ms = total_started.elapsed().as_secs_f64() * 1000.0;

        let subject = format!("P1 Meter {} - {}", report_title, display_name);
        let csv_filename = format!(
            "p1_meter_{}_{}.csv",
            spec.start.format("%Y%m%d"),
            display_end.format("%Y%m%d")
        );

        Ok(Some(GeneratedReport {
            subject,
            display_name,
            html_content,
            csv_content,
            csv_filename,
            stats,
            timings,
        }))
    }

    pub async fn send_period_report(&self, spec: &PeriodSpec, include_csv: bool) -> Result<bool> {
        let sender = EmailSender::from_env()?;
        let Some(report) = self.build_period_report(spec, include_csv).await? else {
            return Ok(false);
        };

        let attachment = if include_csv {
            report
                .csv_content
                .as_deref()
                .map(|c| (report.csv_filename.as_str(), c))
        } else {
            None
        };

        sender
            .send_email(&report.subject, &report.html_content, attachment)
            .await?;

        info!("✓ Report sent successfully for {}", report.display_name);
        Ok(true)
    }

    pub async fn send_monthly_report(&self) -> Result<bool> {
        let spec = calculate_period(PeriodPreset::Month, amsterdam_now());
        self.send_period_report(&spec, true).await
    }

    pub async fn send_test_email(&self) -> Result<()> {
        let sender = EmailSender::from_env()?;
        let cfg = &sender.config;

        info!("{}", "=".repeat(70));
        info!("SMTP Configuration Test");
        info!("{}", "=".repeat(70));
        info!("SMTP Host: {}", cfg.smtp_host);
        info!("SMTP Port: {}", cfg.smtp_port);
        info!("SMTP User: {}", cfg.smtp_user);
        info!("SMTP From: {}", cfg.smtp_from);
        info!("SMTP Security: {}", cfg.security.display_label());
        info!("Recipients: {}", cfg.smtp_to.len());
        for (i, recipient) in cfg.smtp_to.iter().enumerate() {
            info!("  {}. {}", i + 1, recipient);
        }
        info!("Sending test email...");

        let html = generate_test_email_html(cfg);
        sender
            .send_email("✅ P1 Monitor - SMTP Test Successful", &html, None)
            .await?;

        info!("{}", "=".repeat(70));
        info!("✅ TEST PASSED - Email sent successfully!");
        info!("Sent to: {}", cfg.smtp_to.join(", "));
        info!("{}", "=".repeat(70));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculates_month_boundaries_in_amsterdam_and_utc() {
        let now = Amsterdam.with_ymd_and_hms(2026, 12, 5, 21, 45, 0).unwrap();
        let spec = calculate_period(PeriodPreset::Month, now);
        assert_eq!(spec.kind, ReportKind::Monthly);
        assert_eq!(spec.name, "November 2026");
        // Nov 1 00:00 CET = Oct 31 23:00Z; Dec 1 00:00 CET = Nov 30 23:00Z
        assert_eq!(
            spec.start.with_timezone(&Utc),
            Utc.with_ymd_and_hms(2026, 10, 31, 23, 0, 0).unwrap()
        );
        assert_eq!(
            spec.end.with_timezone(&Utc),
            Utc.with_ymd_and_hms(2026, 11, 30, 23, 0, 0).unwrap()
        );

        // January -> December of previous year
        let jan = Amsterdam.with_ymd_and_hms(2026, 1, 1, 0, 0, 5).unwrap();
        let spec2 = calculate_period(PeriodPreset::Month, jan);
        assert_eq!(spec2.name, "December 2025");
        assert_eq!(
            spec2.start.with_timezone(&Utc),
            Utc.with_ymd_and_hms(2025, 11, 30, 23, 0, 0).unwrap()
        );
        assert_eq!(
            spec2.end.with_timezone(&Utc),
            Utc.with_ymd_and_hms(2025, 12, 31, 23, 0, 0).unwrap()
        );
    }

    #[test]
    fn dst_spring_forward_and_fall_back_utc_bounds() {
        // Spring forward: 2026-03-29 in Europe/Amsterdam is 23 hours long
        // 2026-03-29 00:00 CET (2026-03-28 23:00Z) -> 2026-03-30 00:00 CEST (2026-03-29 22:00Z)
        let after_spring = Amsterdam.with_ymd_and_hms(2026, 3, 30, 9, 0, 0).unwrap();
        let spring_day = calculate_period(PeriodPreset::Yesterday, after_spring);
        assert_eq!(
            spring_day.start.with_timezone(&Utc),
            Utc.with_ymd_and_hms(2026, 3, 28, 23, 0, 0).unwrap()
        );
        assert_eq!(
            spring_day.end.with_timezone(&Utc),
            Utc.with_ymd_and_hms(2026, 3, 29, 22, 0, 0).unwrap()
        );
        assert_eq!(
            (spring_day.end.with_timezone(&Utc) - spring_day.start.with_timezone(&Utc)).num_hours(),
            23
        );

        // Fall back: 2026-10-25 in Europe/Amsterdam is 25 hours long
        // 2026-10-25 00:00 CEST (2026-10-24 22:00Z) -> 2026-10-26 00:00 CET (2026-10-25 23:00Z)
        let after_fall = Amsterdam.with_ymd_and_hms(2026, 10, 26, 9, 0, 0).unwrap();
        let fall_day = calculate_period(PeriodPreset::Yesterday, after_fall);
        assert_eq!(
            fall_day.start.with_timezone(&Utc),
            Utc.with_ymd_and_hms(2026, 10, 24, 22, 0, 0).unwrap()
        );
        assert_eq!(
            fall_day.end.with_timezone(&Utc),
            Utc.with_ymd_and_hms(2026, 10, 25, 23, 0, 0).unwrap()
        );
        assert_eq!(
            (fall_day.end.with_timezone(&Utc) - fall_day.start.with_timezone(&Utc)).num_hours(),
            25
        );
    }

    #[test]
    fn year_period_is_not_treated_as_monthly_report() {
        let now = Amsterdam.with_ymd_and_hms(2026, 12, 5, 21, 0, 0).unwrap();
        let spec = calculate_period(PeriodPreset::Year, now);
        assert_eq!(spec.kind, ReportKind::Other);
        assert_eq!(spec.name, "2025");
        assert!(!is_single_full_month(spec.start, spec.end));
        assert!(comparison_window(&spec).is_none());
    }

    #[test]
    fn this_month_compares_equivalent_elapsed_window() {
        let now = Amsterdam.with_ymd_and_hms(2026, 12, 5, 12, 0, 0).unwrap();
        let spec = calculate_period(PeriodPreset::ThisMonth, now);
        assert_eq!(spec.kind, ReportKind::MonthToDate);
        let (prev_start, prev_end) = comparison_window(&spec).unwrap();
        assert_eq!(
            prev_start,
            Amsterdam.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap()
        );
        assert_eq!(
            prev_end,
            Amsterdam.with_ymd_and_hms(2026, 11, 5, 12, 0, 0).unwrap()
        );
    }

    #[test]
    fn calculates_last_week_monday_to_monday() {
        let now = Amsterdam.with_ymd_and_hms(2026, 12, 5, 12, 0, 0).unwrap();
        let spec = calculate_period(PeriodPreset::LastWeek, now);
        assert_eq!(
            spec.start.date_naive(),
            NaiveDate::from_ymd_opt(2026, 11, 23).unwrap()
        );
        assert_eq!(
            spec.end.date_naive(),
            NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()
        );
        assert_eq!(spec.name, "Vorige week");
    }

    #[test]
    fn inclusive_display_end_handles_midnight_and_intraday() {
        let nov_start = Amsterdam.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap();
        let dec_start = Amsterdam.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
        assert_eq!(
            inclusive_display_end(nov_start, dec_start),
            NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()
        );

        let today_start = Amsterdam.with_ymd_and_hms(2026, 12, 5, 0, 0, 0).unwrap();
        let today_now = Amsterdam.with_ymd_and_hms(2026, 12, 5, 21, 58, 0).unwrap();
        assert_eq!(
            inclusive_display_end(today_start, today_now),
            NaiveDate::from_ymd_opt(2026, 12, 5).unwrap()
        );
    }

    #[test]
    fn formats_csv_preserving_nulls_and_python_schema() {
        let rec = MeterRecord {
            timestamp: NaiveDate::from_ymd_opt(2026, 11, 22)
                .unwrap()
                .and_hms_micro_opt(23, 0, 34, 118967)
                .unwrap(),
            total_power_import_kwh: Some(17517.058),
            total_power_import_t1_kwh: Some(8100.86),
            total_power_import_t2_kwh: Some(9416.198),
            total_power_export_kwh: Some(10367.403),
            total_power_export_t1_kwh: Some(3206.066),
            total_power_export_t2_kwh: Some(7161.337),
            active_power_w: Some(1692.0),
            active_power_l1_w: Some(1699.0),
            active_power_l2_w: None,
            active_power_l3_w: Some(0.0),
            total_gas_m3: None,
            gas_timestamp: None,
            meter_model: "ISKRA 2M550E-1012".to_string(),
            unique_id: "4530303433303036383838303037353137".to_string(),
        };
        let csv = records_to_csv(&[rec]).unwrap().unwrap();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            "timestamp,total_power_import_kwh,total_power_import_t1_kwh,total_power_import_t2_kwh,total_power_export_kwh,total_power_export_t1_kwh,total_power_export_t2_kwh,active_power_w,active_power_l1_w,active_power_l2_w,active_power_l3_w,total_gas_m3,gas_timestamp,meter_model,unique_id"
        );
        assert_eq!(
            lines[1],
            "2026-11-22 23:00:34.118967,17517.058,8100.86,9416.198,10367.403,3206.066,7161.337,1692.0,1699.0,,0.0,,,ISKRA 2M550E-1012,4530303433303036383838303037353137"
        );
    }
}
