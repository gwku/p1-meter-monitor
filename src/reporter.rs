use crate::charts::{generate_period_graph, generate_yearly_graph};
use crate::config::AppConfig;
use crate::db::{MeterRecord, PeriodStats, QuestDbClient};
use crate::email::EmailSender;
use crate::p1_api::{P1ApiClient, P1Reading};
use crate::templates::{generate_monthly_html, generate_test_email_html, MonthlyHtmlOptions};
use anyhow::{bail, Context, Result};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Utc};
use chrono_tz::Europe::Amsterdam;
use clap::ValueEnum;
use std::fs;
use std::path::Path;
use std::time::Instant;
use tracing::{error, info, warn};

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

pub fn amsterdam_now_naive() -> NaiveDateTime {
    Utc::now().with_timezone(&Amsterdam).naive_local()
}

pub fn calculate_period(
    period: PeriodPreset,
    now: NaiveDateTime,
) -> (NaiveDateTime, NaiveDateTime, String) {
    let today = now.date().and_hms_opt(0, 0, 0).unwrap();

    match period {
        PeriodPreset::Today => (today, now, "Vandaag".to_string()),
        PeriodPreset::Yesterday => (today - Duration::days(1), today, "Gisteren".to_string()),
        PeriodPreset::Week => (
            today - Duration::days(7),
            now,
            "Afgelopen 7 dagen".to_string(),
        ),
        PeriodPreset::ThisWeek => {
            let days_since_monday = today.weekday().num_days_from_monday() as i64;
            let week_start = today - Duration::days(days_since_monday);
            (week_start, now, "Deze week".to_string())
        }
        PeriodPreset::LastWeek => {
            let days_since_monday = today.weekday().num_days_from_monday() as i64;
            let last_sunday = today - Duration::days(days_since_monday + 1);
            let last_monday = last_sunday - Duration::days(6);
            (
                last_monday,
                last_sunday + Duration::days(1),
                "Vorige week".to_string(),
            )
        }
        PeriodPreset::Month => {
            let first_of_this_month = first_of_month(today.date());
            let last_month_start = previous_month_start(first_of_this_month);
            (
                last_month_start,
                first_of_this_month,
                last_month_start.format("%B %Y").to_string(),
            )
        }
        PeriodPreset::ThisMonth => {
            let first_of_this_month = first_of_month(today.date());
            (
                first_of_this_month,
                now,
                now.format("%B %Y (tot nu)").to_string(),
            )
        }
        PeriodPreset::Year => {
            let first_of_this_year = NaiveDate::from_ymd_opt(today.year(), 1, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap();
            let last_year_start = NaiveDate::from_ymd_opt(today.year() - 1, 1, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap();
            (
                last_year_start,
                first_of_this_year,
                last_year_start.year().to_string(),
            )
        }
        PeriodPreset::ThisYear => {
            let first_of_year = NaiveDate::from_ymd_opt(today.year(), 1, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap();
            (first_of_year, now, format!("{} (tot nu)", now.year()))
        }
    }
}

pub fn first_of_month(date: NaiveDate) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(date.year(), date.month(), 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
}

pub fn previous_month_start(current_month_start: NaiveDateTime) -> NaiveDateTime {
    let prev_day = (current_month_start - Duration::days(1)).date();
    first_of_month(prev_day)
}

/// Computes the inclusive end date for display and filenames.
/// Exclusive midnight bounds (`YYYY-MM-DD 00:00:00` > `start_date`) map to the previous day,
/// while intraday timestamps (e.g. `today`, `this-month`) keep their own calendar date.
pub fn inclusive_display_end(start_date: NaiveDateTime, end_date: NaiveDateTime) -> NaiveDate {
    if end_date > start_date && end_date.time() == chrono::NaiveTime::MIN {
        (end_date - Duration::days(1)).date()
    } else {
        end_date.date()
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

pub fn format_csv_float(v: f64) -> String {
    if v.fract() == 0.0 && v.is_finite() {
        format!("{:.1}", v)
    } else {
        format!("{}", v)
    }
}

pub fn records_to_csv(rows: &[MeterRecord]) -> Result<Option<String>> {
    if rows.is_empty() {
        return Ok(None);
    }
    let mut wtr = csv::WriterBuilder::new().from_writer(Vec::with_capacity(rows.len() * 180));
    wtr.write_record([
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
    ])?;

    for r in rows {
        wtr.write_record([
            format_python_timestamp(r.timestamp),
            format_csv_float(r.total_power_import_kwh),
            format_csv_float(r.total_power_import_t1_kwh),
            format_csv_float(r.total_power_import_t2_kwh),
            format_csv_float(r.total_power_export_kwh),
            format_csv_float(r.total_power_export_t1_kwh),
            format_csv_float(r.total_power_export_t2_kwh),
            format_csv_float(r.active_power_w),
            format_csv_float(r.active_power_l1_w),
            format_csv_float(r.active_power_l2_w),
            format_csv_float(r.active_power_l3_w),
            format_csv_float(r.total_gas_m3),
            r.gas_timestamp.to_string(),
            r.meter_model.clone(),
            r.unique_id.clone(),
        ])?;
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

    pub async fn export_period_csv(
        &self,
        start_date: NaiveDateTime,
        end_date: NaiveDateTime,
    ) -> Result<Option<String>> {
        let rows = self.db.get_period_rows(start_date, end_date).await?;
        records_to_csv(&rows)
    }

    pub async fn export_weekly_csv(&self) -> Result<()> {
        let rows = self.db.get_last_7_days_rows().await?;
        if let Some(csv_content) = records_to_csv(&rows)? {
            let now = amsterdam_now_naive();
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
            fs::write(&filename, csv_content)
                .with_context(|| format!("Failed to write weekly CSV {:?}", filename))?;
            info!("✓ Weekly CSV exported: {}", filename.display());
        } else {
            warn!("No data available for weekly CSV export");
        }
        Ok(())
    }

    pub async fn build_period_report(
        &self,
        start_date: NaiveDateTime,
        end_date: NaiveDateTime,
        period_name: Option<&str>,
        include_csv: bool,
    ) -> Result<Option<GeneratedReport>> {
        let total_started = Instant::now();
        let display_end = inclusive_display_end(start_date, end_date);
        info!("{}", "=".repeat(70));
        info!(
            "Generating report: {} to {}",
            start_date.date(),
            display_end
        );
        info!("{}", "=".repeat(70));

        let mut timings = ReportTimings::default();

        let t = Instant::now();
        let stats = self.db.get_period_stats(start_date, end_date).await?;
        timings.stats_ms = t.elapsed().as_secs_f64() * 1000.0;

        if stats.total_records == 0 {
            warn!(
                "No data available for period {} to {}",
                start_date.date(),
                display_end
            );
            return Ok(None);
        }

        let is_monthly = start_date.day() == 1
            && end_date.day() == 1
            && start_date.month() != end_date.month()
            && (end_date - start_date).num_days() <= 32;

        let show_comparison =
            is_monthly || (start_date.day() == 1 && start_date.month() == end_date.month());

        let prev_month_stats = if show_comparison {
            let t = Instant::now();
            let prev_start = previous_month_start(start_date);
            let res = match self.db.get_period_stats(prev_start, start_date).await {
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

        // Fetch CSV rows once when CSV is needed and reuse them for the period graph,
        // avoiding a redundant full-period scan over QuestDB.
        let (csv_content, graph_image) = if include_csv {
            let t_csv = Instant::now();
            let rows = self.db.get_period_rows(start_date, end_date).await?;
            let csv = records_to_csv(&rows)?;
            timings.csv_export_ms = t_csv.elapsed().as_secs_f64() * 1000.0;
            timings.csv_bytes = csv.as_ref().map(|s| s.len()).unwrap_or(0);

            info!("Generating period graph...");
            let t_graph = Instant::now();
            let points: Vec<crate::db::GraphPoint> = rows
                .iter()
                .map(|r| crate::db::GraphPoint {
                    timestamp: r.timestamp,
                    active_power_w: r.active_power_w,
                    total_power_import_kwh: r.total_power_import_kwh,
                    total_power_export_kwh: r.total_power_export_kwh,
                    total_gas_m3: r.total_gas_m3,
                })
                .collect();
            drop(rows);
            let graph = match generate_period_graph(&points) {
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
            };
            timings.period_graph_ms = t_graph.elapsed().as_secs_f64() * 1000.0;
            timings.period_graph_b64_bytes = graph.as_ref().map(|s| s.len()).unwrap_or(0);
            (csv, graph)
        } else {
            info!("Generating period graph...");
            let t = Instant::now();
            let graph = match self.db.get_period_graph_data(start_date, end_date).await {
                Ok(points) => match generate_period_graph(&points) {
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
                Err(e) => {
                    warn!("Period graph query failed: {:#}", e);
                    None
                }
            };
            timings.period_graph_ms = t.elapsed().as_secs_f64() * 1000.0;
            timings.period_graph_b64_bytes = graph.as_ref().map(|s| s.len()).unwrap_or(0);
            (None, graph)
        };

        let yearly_graph_image = if is_monthly || show_comparison {
            info!("Generating yearly graph...");
            let t = Instant::now();
            let year = start_date.year();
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

        let display_name = if let Some(name) = period_name {
            if (is_monthly || show_comparison) && start_date.month() == end_date.month() {
                start_date.format("%B %Y").to_string()
            } else {
                name.to_string()
            }
        } else if start_date.month() == end_date.month()
            && start_date.day() == 1
            && (end_date - start_date).num_days() <= 32
        {
            start_date.format("%B %Y").to_string()
        } else {
            format!(
                "{} tot {}",
                start_date.format("%d-%m-%Y"),
                display_end.format("%d-%m-%Y")
            )
        };

        let report_title = if is_monthly || show_comparison {
            "Maandoverzicht"
        } else {
            "Rapport"
        };
        let report_type = if is_monthly || show_comparison {
            "maandoverzicht"
        } else {
            "rapport"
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
            start_date.format("%Y%m%d"),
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

    pub async fn send_period_report(
        &self,
        start_date: NaiveDateTime,
        end_date: NaiveDateTime,
        period_name: Option<&str>,
        include_csv: bool,
    ) -> Result<bool> {
        let sender = EmailSender::from_env()?;
        let Some(report) = self
            .build_period_report(start_date, end_date, period_name, include_csv)
            .await?
        else {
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
        let now = amsterdam_now_naive();
        let (start, end, month_name) = calculate_period(PeriodPreset::Month, now);
        self.send_period_report(start, end, Some(&month_name), true)
            .await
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

    pub async fn write_csv_to_file(
        &self,
        start_date: NaiveDateTime,
        end_date: NaiveDateTime,
        output: &Path,
    ) -> Result<()> {
        info!("Exporting CSV...");
        let Some(csv_content) = self.export_period_csv(start_date, end_date).await? else {
            bail!("No data available for the specified period");
        };
        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(output, csv_content)
            .with_context(|| format!("Failed to write CSV file {:?}", output))?;
        info!("✓ CSV exported to {}", output.display());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculates_month_boundaries_correctly() {
        let now = NaiveDate::from_ymd_opt(2026, 12, 5)
            .unwrap()
            .and_hms_opt(21, 45, 0)
            .unwrap();
        let (start, end, name) = calculate_period(PeriodPreset::Month, now);
        assert_eq!(
            start,
            NaiveDate::from_ymd_opt(2026, 11, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap()
        );
        assert_eq!(
            end,
            NaiveDate::from_ymd_opt(2026, 12, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap()
        );
        assert_eq!(name, "November 2026");

        // January -> December of previous year
        let jan = NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 5)
            .unwrap();
        let (s2, e2, n2) = calculate_period(PeriodPreset::Month, jan);
        assert_eq!(
            s2,
            NaiveDate::from_ymd_opt(2025, 12, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap()
        );
        assert_eq!(
            e2,
            NaiveDate::from_ymd_opt(2026, 1, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap()
        );
        assert_eq!(n2, "December 2025");
    }

    #[test]
    fn calculates_last_week_monday_to_monday() {
        // 2026-12-05 is Saturday (weekday 5)
        let now = NaiveDate::from_ymd_opt(2026, 12, 5)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let (start, end, name) = calculate_period(PeriodPreset::LastWeek, now);
        assert_eq!(start.date(), NaiveDate::from_ymd_opt(2026, 11, 23).unwrap());
        assert_eq!(end.date(), NaiveDate::from_ymd_opt(2026, 11, 30).unwrap());
        assert_eq!(name, "Vorige week");
    }

    #[test]
    fn inclusive_display_end_handles_midnight_and_intraday() {
        let nov_start = NaiveDate::from_ymd_opt(2026, 11, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let dec_start = NaiveDate::from_ymd_opt(2026, 12, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        assert_eq!(
            inclusive_display_end(nov_start, dec_start),
            NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()
        );

        let today_start = NaiveDate::from_ymd_opt(2026, 12, 5)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let today_now = NaiveDate::from_ymd_opt(2026, 12, 5)
            .unwrap()
            .and_hms_opt(21, 58, 0)
            .unwrap();
        assert_eq!(
            inclusive_display_end(today_start, today_now),
            NaiveDate::from_ymd_opt(2026, 12, 5).unwrap()
        );
    }

    #[test]
    fn formats_csv_matching_python_schema() {
        let rec = MeterRecord {
            timestamp: NaiveDate::from_ymd_opt(2026, 11, 22)
                .unwrap()
                .and_hms_micro_opt(23, 0, 34, 118967)
                .unwrap(),
            total_power_import_kwh: 17517.058,
            total_power_import_t1_kwh: 8100.86,
            total_power_import_t2_kwh: 9416.198,
            total_power_export_kwh: 10367.403,
            total_power_export_t1_kwh: 3206.066,
            total_power_export_t2_kwh: 7161.337,
            active_power_w: 1692.0,
            active_power_l1_w: 1699.0,
            active_power_l2_w: 0.0,
            active_power_l3_w: 0.0,
            total_gas_m3: 5543.18,
            gas_timestamp: 261123000008,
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
            "2026-11-22 23:00:34.118967,17517.058,8100.86,9416.198,10367.403,3206.066,7161.337,1692.0,1699.0,0.0,0.0,5543.18,261123000008,ISKRA 2M550E-1012,4530303433303036383838303037353137"
        );
    }
}
