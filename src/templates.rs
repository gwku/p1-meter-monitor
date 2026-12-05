use crate::config::EmailConfig;
use crate::db::PeriodStats;
use crate::p1_api::P1Reading;
use askama::Template;
use chrono::{NaiveDateTime, TimeZone, Utc};
use chrono_tz::Europe::Amsterdam;

pub struct MonthlyHtmlOptions<'a> {
    pub has_csv_attachment: bool,
    pub graph_image: Option<&'a str>,
    pub yearly_graph_image: Option<&'a str>,
    pub prev_month_stats: Option<&'a PeriodStats>,
    /// Optional equal-duration current-period stats used for previous-month comparison
    /// (when a month-to-date window exceeds the previous month's total duration).
    pub comparison_current_stats: Option<&'a PeriodStats>,
    pub report_title: &'a str,
    pub report_type: &'a str,
    pub is_monthly: bool,
}

struct PrevMonthComparison {
    electricity_consumed_diff: f64,
    electricity_consumed_diff_str: String,
    electricity_consumed_diff_percent: Option<String>,
    gas_consumed_diff: f64,
    gas_consumed_diff_str: String,
    gas_consumed_diff_percent: Option<String>,
}

#[derive(Template)]
#[template(path = "monthly_report.html")]
struct MonthlyReportTemplate<'a> {
    report_title: &'a str,
    report_type: &'a str,
    period_start: String,
    period_end: String,
    electricity_consumed: String,
    consumed_t1: String,
    consumed_t2: String,
    electricity_produced: String,
    net_consumption: String,
    gas_consumed: String,
    avg_power: i64,
    peak_power: i64,
    is_monthly: bool,
    prev_month_comparison: Option<PrevMonthComparison>,
    graph_image: Option<&'a str>,
    yearly_graph_image: Option<&'a str>,
    live_import: String,
    live_import_t1: String,
    live_import_t2: String,
    live_export: String,
    live_export_t1: String,
    live_export_t2: String,
    live_gas: String,
    live_power: String,
    meter_model: &'a str,
    unique_id: &'a str,
    total_records: i64,
    has_csv_attachment: bool,
}

#[derive(Template)]
#[template(path = "test_email.html")]
struct TestEmailTemplate<'a> {
    smtp_host: &'a str,
    smtp_port: u16,
    smtp_from: &'a str,
    security: &'a str,
    recipients: &'a [String],
    timestamp: String,
}

fn format_utc_to_amsterdam_date(dt: Option<NaiveDateTime>) -> String {
    match dt {
        Some(naive) => {
            let utc = Utc.from_utc_datetime(&naive);
            utc.with_timezone(&Amsterdam).format("%Y-%m-%d").to_string()
        }
        None => "N/A".to_string(),
    }
}

fn round_decimals(value: f64, decimals: i32) -> f64 {
    let factor = 10f64.powi(decimals);
    (value * factor).round() / factor
}

fn fmt_opt_f64(val: Option<f64>) -> String {
    match val {
        Some(v) if v.is_finite() => format!("{}", v),
        _ => "N/A".to_string(),
    }
}

fn fmt_two_decimals(val: f64) -> String {
    format!("{:.2}", val)
}

fn fmt_diff_number(val: f64) -> String {
    let rounded = round_decimals(val, 2);
    if rounded.fract().abs() < f64::EPSILON {
        format!("{:.1}", rounded)
    } else {
        let s = format!("{:.2}", rounded);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn fmt_percent(val: f64) -> String {
    format!("{:.1}", round_decimals(val, 1))
}

pub fn generate_monthly_html(
    stats: &PeriodStats,
    live_data: Option<&P1Reading>,
    opts: &MonthlyHtmlOptions<'_>,
) -> String {
    let net_consumption = round_decimals(stats.electricity_consumed - stats.electricity_produced, 2);

    let cmp_current = opts.comparison_current_stats.unwrap_or(stats);
    let prev_month_comparison = if opts.is_monthly {
        opts.prev_month_stats.and_then(|prev| {
            if prev.total_records > 0 && (prev.electricity_consumed > 0.0 || prev.gas_consumed > 0.0)
            {
                let elec_diff = round_decimals(
                    cmp_current.electricity_consumed - prev.electricity_consumed,
                    2,
                );
                let elec_pct = if prev.electricity_consumed > 0.0 {
                    Some(fmt_percent(elec_diff / prev.electricity_consumed * 100.0))
                } else {
                    None
                };

                let gas_diff =
                    round_decimals(cmp_current.gas_consumed - prev.gas_consumed, 2);
                let gas_pct = if prev.gas_consumed > 0.0 {
                    Some(fmt_percent(gas_diff / prev.gas_consumed * 100.0))
                } else {
                    None
                };

                Some(PrevMonthComparison {
                    electricity_consumed_diff: elec_diff,
                    electricity_consumed_diff_str: fmt_diff_number(elec_diff),
                    electricity_consumed_diff_percent: elec_pct,
                    gas_consumed_diff: gas_diff,
                    gas_consumed_diff_str: fmt_diff_number(gas_diff),
                    gas_consumed_diff_percent: gas_pct,
                })
            } else {
                None
            }
        })
    } else {
        None
    };

    let tpl = MonthlyReportTemplate {
        report_title: opts.report_title,
        report_type: opts.report_type,
        period_start: format_utc_to_amsterdam_date(stats.period_start),
        period_end: format_utc_to_amsterdam_date(stats.period_end),
        electricity_consumed: fmt_two_decimals(stats.electricity_consumed),
        consumed_t1: fmt_two_decimals(stats.consumed_t1),
        consumed_t2: fmt_two_decimals(stats.consumed_t2),
        electricity_produced: fmt_two_decimals(stats.electricity_produced),
        net_consumption: fmt_two_decimals(net_consumption),
        gas_consumed: fmt_two_decimals(stats.gas_consumed),
        avg_power: stats.avg_power.round() as i64,
        peak_power: stats.peak_power.round() as i64,
        is_monthly: opts.is_monthly,
        prev_month_comparison,
        graph_image: opts.graph_image.filter(|s| !s.is_empty()),
        yearly_graph_image: opts.yearly_graph_image.filter(|s| !s.is_empty()),
        live_import: fmt_opt_f64(live_data.and_then(|d| d.total_power_import_kwh)),
        live_import_t1: fmt_opt_f64(live_data.and_then(|d| d.total_power_import_t1_kwh)),
        live_import_t2: fmt_opt_f64(live_data.and_then(|d| d.total_power_import_t2_kwh)),
        live_export: fmt_opt_f64(live_data.and_then(|d| d.total_power_export_kwh)),
        live_export_t1: fmt_opt_f64(live_data.and_then(|d| d.total_power_export_t1_kwh)),
        live_export_t2: fmt_opt_f64(live_data.and_then(|d| d.total_power_export_t2_kwh)),
        live_gas: fmt_opt_f64(live_data.and_then(|d| d.total_gas_m3)),
        live_power: fmt_opt_f64(live_data.and_then(|d| d.active_power_w)),
        meter_model: &stats.meter_model,
        unique_id: &stats.unique_id,
        total_records: stats.total_records,
        has_csv_attachment: opts.has_csv_attachment,
    };

    tpl.render().expect("in-memory askama template render")
}

pub fn generate_test_email_html(config: &EmailConfig) -> String {
    let tpl = TestEmailTemplate {
        smtp_host: &config.smtp_host,
        smtp_port: config.smtp_port,
        smtp_from: &config.smtp_from,
        security: config.security.display_label(),
        recipients: &config.smtp_to,
        timestamp: Utc::now()
            .with_timezone(&Amsterdam)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
    };

    tpl.render().expect("in-memory askama template render")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn sample_stats() -> PeriodStats {
        PeriodStats {
            total_records: 42953,
            period_start: Some(
                NaiveDate::from_ymd_opt(2026, 10, 31)
                    .unwrap()
                    .and_hms_opt(23, 0, 24)
                    .unwrap(),
            ),
            period_end: Some(
                NaiveDate::from_ymd_opt(2026, 11, 30)
                    .unwrap()
                    .and_hms_opt(22, 59, 34)
                    .unwrap(),
            ),
            electricity_consumed: 632.80,
            consumed_t1: 390.08,
            consumed_t2: 242.72,
            electricity_produced: 12.14,
            gas_consumed: 31.75,
            avg_power: 866.0,
            peak_power: 5819.0,
            meter_model: "ISKRA 2M550E-1012".to_string(),
            unique_id: "4530303433303036383838303037353137".to_string(),
        }
    }

    #[test]
    fn renders_monthly_html_with_comparison_and_timezone() {
        let stats = sample_stats();
        let mut prev = sample_stats();
        prev.electricity_consumed = 500.0;
        prev.gas_consumed = 40.0;

        let html = generate_monthly_html(
            &stats,
            None,
            &MonthlyHtmlOptions {
                has_csv_attachment: true,
                graph_image: Some("AAAA"),
                yearly_graph_image: Some("BBBB"),
                prev_month_stats: Some(&prev),
                comparison_current_stats: None,
                report_title: "Maandoverzicht",
                report_type: "maandoverzicht",
                is_monthly: true,
            },
        );

        assert!(html.contains("P1 Meter Maandoverzicht"));
        assert!(html.contains("PERIODE: 2026-11-01 t/m 2026-11-30"));
        assert!(html.contains("632.80 kWh"));
        assert!(html.contains("620.66 kWh"));
        assert!(html.contains("+132.8 kWh (+26.6%)"));
        assert!(html.contains("-8.25 m³ (-20.6%)"));
        assert!(html.contains("data:image/png;base64,AAAA"));
        assert!(html.contains("data:image/png;base64,BBBB"));
        assert!(html.contains("Gedetailleerde CSV"));
    }

    #[test]
    fn omits_percentage_when_previous_baseline_is_zero() {
        let stats = sample_stats();
        let mut prev = sample_stats();
        prev.electricity_consumed = 0.0;
        prev.gas_consumed = 20.0;

        let html = generate_monthly_html(
            &stats,
            None,
            &MonthlyHtmlOptions {
                has_csv_attachment: false,
                graph_image: None,
                yearly_graph_image: None,
                prev_month_stats: Some(&prev),
                comparison_current_stats: None,
                report_title: "Maandoverzicht",
                report_type: "maandoverzicht",
                is_monthly: true,
            },
        );

        assert!(html.contains("Elektriciteit: +632.8 kWh<br>"));
        assert!(!html.contains("+0.0%"));
        assert!(html.contains("Gas: +11.75 m³ (+58.8%)"));
    }

    #[test]
    fn renders_warning_when_no_prev_month() {
        let stats = sample_stats();
        let html = generate_monthly_html(
            &stats,
            None,
            &MonthlyHtmlOptions {
                has_csv_attachment: false,
                graph_image: None,
                yearly_graph_image: None,
                prev_month_stats: None,
                comparison_current_stats: None,
                report_title: "Maandoverzicht",
                report_type: "maandoverzicht",
                is_monthly: true,
            },
        );

        assert!(html.contains("Geen gegevens beschikbaar voor de vorige maand"));
        assert!(!html.contains("Gedetailleerde CSV"));
    }
}
