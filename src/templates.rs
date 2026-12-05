use crate::config::EmailConfig;
use crate::db::PeriodStats;
use crate::p1_api::P1Reading;
use chrono::{NaiveDateTime, TimeZone, Utc};
use chrono_tz::Europe::Amsterdam;
use html_escape::encode_text;

pub struct MonthlyHtmlOptions<'a> {
    pub has_csv_attachment: bool,
    pub graph_image: Option<&'a str>,
    pub yearly_graph_image: Option<&'a str>,
    pub prev_month_stats: Option<&'a PeriodStats>,
    pub report_title: &'a str,
    pub report_type: &'a str,
    pub is_monthly: bool,
}

#[derive(Debug, Clone)]
struct PrevMonthComparison {
    electricity_consumed: f64,
    electricity_consumed_diff: f64,
    electricity_consumed_diff_percent: f64,
    gas_consumed: f64,
    gas_consumed_diff: f64,
    gas_consumed_diff_percent: f64,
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
        Some(v) if v.is_finite() => {
            // Match Python's concise float formatting (strips trailing .0? Keep up to 3 decimals as meter sends)
            format!("{}", v)
        }
        _ => "N/A".to_string(),
    }
}

fn fmt_two_decimals(val: f64) -> String {
    format!("{:.2}", val)
}

fn fmt_diff_number(val: f64) -> String {
    let rounded = round_decimals(val, 2);
    if (rounded.fract()).abs() < f64::EPSILON {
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
    let period_start = format_utc_to_amsterdam_date(stats.period_start);
    let period_end = format_utc_to_amsterdam_date(stats.period_end);

    let prev_month_comparison = if opts.is_monthly {
        opts.prev_month_stats.and_then(|prev| {
            if prev.total_records > 0 && (prev.electricity_consumed > 0.0 || prev.gas_consumed > 0.0)
            {
                let elec_diff = stats.electricity_consumed - prev.electricity_consumed;
                let elec_pct = if prev.electricity_consumed > 0.0 {
                    round_decimals(elec_diff / prev.electricity_consumed * 100.0, 1)
                } else {
                    0.0
                };

                let gas_diff = stats.gas_consumed - prev.gas_consumed;
                let gas_pct = if prev.gas_consumed > 0.0 {
                    round_decimals(gas_diff / prev.gas_consumed * 100.0, 1)
                } else {
                    0.0
                };

                Some(PrevMonthComparison {
                    electricity_consumed: prev.electricity_consumed,
                    electricity_consumed_diff: round_decimals(elec_diff, 2),
                    electricity_consumed_diff_percent: elec_pct,
                    gas_consumed: prev.gas_consumed,
                    gas_consumed_diff: round_decimals(gas_diff, 2),
                    gas_consumed_diff_percent: gas_pct,
                })
            } else {
                None
            }
        })
    } else {
        None
    };

    let elec_inline_diff = match &prev_month_comparison {
        Some(cmp) if cmp.electricity_consumed > 0.0 => {
            let color = if cmp.electricity_consumed_diff > 0.0 {
                "#d32f2f"
            } else {
                "#388e3c"
            };
            format!(
                r#"<span style="color: {}; font-size: 12px; font-weight: normal;"> ({}%)</span>"#,
                color,
                fmt_percent(cmp.electricity_consumed_diff_percent)
            )
        }
        _ => String::new(),
    };

    let gas_inline_diff = match &prev_month_comparison {
        Some(cmp) if cmp.gas_consumed > 0.0 => {
            let color = if cmp.gas_consumed_diff > 0.0 {
                "#d32f2f"
            } else {
                "#388e3c"
            };
            format!(
                r#"<span style="color: {}; font-size: 12px; font-weight: normal;"> ({}%)</span>"#,
                color,
                fmt_percent(cmp.gas_consumed_diff_percent)
            )
        }
        _ => String::new(),
    };

    let comparison_row = if opts.is_monthly {
        let inner = if let Some(cmp) = &prev_month_comparison {
            let mut body = String::from(
                r#"<strong style="color: #2c5aa0;">📊 Vergelijking met vorige maand:</strong><br>"#,
            );
            if cmp.electricity_consumed_diff != 0.0 {
                let sign = if cmp.electricity_consumed_diff > 0.0 {
                    "+"
                } else {
                    ""
                };
                body.push_str(&format!(
                    "\nElektriciteit: {}{} kWh ({}{}%)<br>",
                    sign,
                    fmt_diff_number(cmp.electricity_consumed_diff),
                    sign,
                    fmt_percent(cmp.electricity_consumed_diff_percent)
                ));
            }
            if cmp.gas_consumed_diff != 0.0 {
                let sign = if cmp.gas_consumed_diff > 0.0 { "+" } else { "" };
                body.push_str(&format!(
                    "\nGas: {}{} m³ ({}{}%)",
                    sign,
                    fmt_diff_number(cmp.gas_consumed_diff),
                    sign,
                    fmt_percent(cmp.gas_consumed_diff_percent)
                ));
            }
            body
        } else {
            String::from(
                r#"<strong style="color: #856404; font-size: 14px;">⚠️ Vergelijking met vorige maand:</strong><br>
<span style="color: #856404;">Geen gegevens beschikbaar voor de vorige maand. De vergelijking wordt getoond zodra er gegevens voor twee opeenvolgende maanden beschikbaar zijn.</span>"#,
            )
        };
        format!(
            r##"
<tr><td colspan="2" bgcolor="#fff3cd" style="padding: 15px 12px; margin-top: 15px; background-color: #fff3cd; border-top: 3px solid #ffc107; border-bottom: 3px solid #ffc107; font-size: 13px;">
{}
</td></tr>"##,
            inner
        )
    } else {
        String::new()
    };

    let period_graph_section = match opts.graph_image {
        Some(b64) if !b64.is_empty() => format!(
            r#"
<div class="section">
<h2>📈 Verbruik Grafiek - Deze Periode</h2>
<div style="text-align: center; margin: 20px 0;">
<img src="data:image/png;base64,{}" alt="Verbruik Grafiek" style="max-width: 100%; height: auto; border-radius: 5px; box-shadow: 0 2px 4px rgba(0,0,0,0.1);" />
</div>
</div>"#,
            b64
        ),
        _ => String::new(),
    };

    let yearly_graph_section = match opts.yearly_graph_image {
        Some(b64) if !b64.is_empty() => format!(
            r#"
<div class="section">
<h2>📊 Maandelijks Overzicht - Dit Jaar</h2>
<div style="text-align: center; margin: 20px 0;">
<img src="data:image/png;base64,{}" alt="Jaarlijks Overzicht" style="max-width: 100%; height: auto; border-radius: 5px; box-shadow: 0 2px 4px rgba(0,0,0,0.1);" />
</div>
</div>"#,
            b64
        ),
        _ => String::new(),
    };

    let csv_notice = if opts.has_csv_attachment {
        "\n<p><strong>📎 Bijgesloten:</strong> Gedetailleerde CSV met alle metingen</p>"
    } else {
        ""
    };

    let live_import = fmt_opt_f64(live_data.and_then(|d| d.total_power_import_kwh));
    let live_import_t1 = fmt_opt_f64(live_data.and_then(|d| d.total_power_import_t1_kwh));
    let live_import_t2 = fmt_opt_f64(live_data.and_then(|d| d.total_power_import_t2_kwh));
    let live_export = fmt_opt_f64(live_data.and_then(|d| d.total_power_export_kwh));
    let live_export_t1 = fmt_opt_f64(live_data.and_then(|d| d.total_power_export_t1_kwh));
    let live_export_t2 = fmt_opt_f64(live_data.and_then(|d| d.total_power_export_t2_kwh));
    let live_gas = fmt_opt_f64(live_data.and_then(|d| d.total_gas_m3));
    let live_power = fmt_opt_f64(live_data.and_then(|d| d.active_power_w));

    format!(
        r#"<!DOCTYPE html>
<html>
<head>
<meta charset="UTF-8">
<style>
body {{ font-family: Arial, sans-serif; color: #333; background-color: #f5f5f5; margin: 0; padding: 20px; }}
.container {{ max-width: 700px; margin: 0 auto; background-color: white; padding: 30px; border-radius: 8px; box-shadow: 0 2px 4px rgba(0,0,0,0.1); }}
h1 {{ color: #2c5aa0; border-bottom: 3px solid #2c5aa0; padding-bottom: 10px; margin-top: 0; }}
h2 {{ color: #2c5aa0; margin-top: 25px; margin-bottom: 15px; font-size: 18px; }}
.period-box {{ background-color: #e8f0fe; padding: 15px; border-radius: 5px; margin: 20px 0; text-align: center; font-size: 16px; font-weight: bold; }}
table {{ width: 100%; border-collapse: collapse; margin: 15px 0; }}
td {{ padding: 8px 12px; border-bottom: 1px solid #e0e0e0; }}
td:first-child {{ font-weight: 500; width: 50%; }}
td:last-child {{ text-align: right; font-weight: bold; color: #2c5aa0; }}
.indent {{ padding-left: 30px !important; font-weight: normal; font-size: 14px; }}
.section {{ background-color: #f8f9fa; padding: 20px; border-radius: 5px; margin: 20px 0; }}
.current-readings {{ background-color: #e8f5e9; }}
.highlight {{ background-color: #fff9e6; font-weight: bold; }}
.footer {{ margin-top: 30px; padding-top: 20px; border-top: 2px solid #e0e0e0; color: #666; font-size: 12px; }}
.meter-info {{ background-color: #f0f0f0; padding: 15px; border-radius: 5px; margin: 20px 0; font-size: 13px; }}
</style>
</head>
<body>
<div class="container">
<h1>📊 P1 Meter {report_title}</h1>
<p>Beste administratie,</p>
<p>Hierbij het {report_type} van de P1 meter.</p>

<div class="period-box">
PERIODE: {period_start} t/m {period_end}
</div>

<div class="section">
<h2>⚡ Verbruik deze periode</h2>
<table>
<tr><td>Elektriciteit verbruikt</td><td>{electricity_consumed} kWh{elec_inline_diff}</td></tr>
<tr><td class="indent">Normaaltarief</td><td>{consumed_t1} kWh</td></tr>
<tr><td class="indent">Daltarief</td><td>{consumed_t2} kWh</td></tr>
<tr><td>Elektriciteit geleverd</td><td>{electricity_produced} kWh</td></tr>
<tr class="highlight"><td>Netto verbruik</td><td>{net_consumption} kWh</td></tr>
<tr><td>&nbsp;</td><td>&nbsp;</td></tr>
<tr><td>Gas verbruikt</td><td>{gas_consumed} m³{gas_inline_diff}</td></tr>
<tr><td>&nbsp;</td><td>&nbsp;</td></tr>
<tr><td>Gemiddeld vermogen</td><td>{avg_power} W</td></tr>
<tr><td>Piek vermogen</td><td>{peak_power} W</td></tr>{comparison_row}
</table>
</div>
{period_graph_section}
{yearly_graph_section}

<div class="section current-readings">
<h2>📍 Huidige meterstanden (nu op de meter)</h2>
<table>
<tr><td><strong>Elektriciteit import</strong></td><td><strong>{live_import} kWh</strong></td></tr>
<tr><td class="indent">Normaaltarief</td><td>{live_import_t1} kWh</td></tr>
<tr><td class="indent">Daltarief</td><td>{live_import_t2} kWh</td></tr>
<tr><td>&nbsp;</td><td>&nbsp;</td></tr>
<tr><td><strong>Elektriciteit export</strong></td><td><strong>{live_export} kWh</strong></td></tr>
<tr><td class="indent">Normaaltarief</td><td>{live_export_t1} kWh</td></tr>
<tr><td class="indent">Daltarief</td><td>{live_export_t2} kWh</td></tr>
<tr><td>&nbsp;</td><td>&nbsp;</td></tr>
<tr><td><strong>Gas totaal</strong></td><td><strong>{live_gas} m³</strong></td></tr>
<tr><td>&nbsp;</td><td>&nbsp;</td></tr>
<tr class="highlight"><td>Huidig vermogen</td><td>{live_power} W</td></tr>
</table>
</div>

<div class="meter-info">
<strong>Meter:</strong> {meter_model}<br>
<strong>Meter ID:</strong> {unique_id}<br>
<strong>Datapunten:</strong> {total_records} metingen
</div>
{csv_notice}

<div class="footer">
<p>Met vriendelijke groet,<br>
<strong>P1 Meter Systeem</strong></p>
<p style="font-size: 11px; color: #999;">Dit is een automatisch gegenereerd rapport.</p>
</div>

</div>
</body>
</html>"#,
        report_title = encode_text(opts.report_title),
        report_type = encode_text(opts.report_type),
        period_start = encode_text(&period_start),
        period_end = encode_text(&period_end),
        electricity_consumed = fmt_two_decimals(stats.electricity_consumed),
        elec_inline_diff = elec_inline_diff,
        consumed_t1 = fmt_two_decimals(stats.consumed_t1),
        consumed_t2 = fmt_two_decimals(stats.consumed_t2),
        electricity_produced = fmt_two_decimals(stats.electricity_produced),
        net_consumption = fmt_two_decimals(net_consumption),
        gas_consumed = fmt_two_decimals(stats.gas_consumed),
        gas_inline_diff = gas_inline_diff,
        avg_power = stats.avg_power.round() as i64,
        peak_power = stats.peak_power.round() as i64,
        comparison_row = comparison_row,
        period_graph_section = period_graph_section,
        yearly_graph_section = yearly_graph_section,
        live_import = live_import,
        live_import_t1 = live_import_t1,
        live_import_t2 = live_import_t2,
        live_export = live_export,
        live_export_t1 = live_export_t1,
        live_export_t2 = live_export_t2,
        live_gas = live_gas,
        live_power = live_power,
        meter_model = encode_text(&stats.meter_model),
        unique_id = encode_text(&stats.unique_id),
        total_records = stats.total_records,
        csv_notice = csv_notice,
    )
}

pub fn generate_test_email_html(config: &EmailConfig) -> String {
    let now = Utc::now()
        .with_timezone(&Amsterdam)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    let recipients_list = config
        .smtp_to
        .iter()
        .map(|email| format!("<li>{}</li>", encode_text(email)))
        .collect::<Vec<_>>()
        .join("\n");

    format!(
        r#"<html>
<head>
    <meta charset="UTF-8">
    <style>
        body {{ font-family: Arial, sans-serif; line-height: 1.6; color: #333; }}
        .container {{ max-width: 600px; margin: 0 auto; padding: 20px; }}
        .header {{ background: linear-gradient(135deg, #667eea 0%, #764ba2 100%);
                  color: white; padding: 30px; text-align: center; border-radius: 10px 10px 0 0; }}
        .content {{ background: #f9f9f9; padding: 30px; border-radius: 0 0 10px 10px; }}
        .success {{ background: #d4edda; color: #155724; padding: 15px;
                  border-radius: 5px; margin: 20px 0; border-left: 4px solid #28a745; }}
        .info-box {{ background: white; padding: 20px; border-radius: 5px;
                   margin: 20px 0; box-shadow: 0 2px 4px rgba(0,0,0,0.1); }}
        .info-row {{ display: flex; justify-content: space-between;
                   padding: 10px 0; border-bottom: 1px solid #eee; }}
        .info-row:last-child {{ border-bottom: none; }}
        .label {{ font-weight: bold; color: #666; }}
        .value {{ color: #333; }}
        .footer {{ text-align: center; color: #999; font-size: 12px;
                 margin-top: 30px; padding-top: 20px; border-top: 1px solid #eee; }}
        ul {{ list-style: none; padding: 0; }}
        li {{ padding: 8px 0; padding-left: 25px; position: relative; }}
        li:before {{ content: "✓"; position: absolute; left: 0;
                   color: #28a745; font-weight: bold; }}
    </style>
</head>
<body>
    <div class="container">
        <div class="header">
            <h1 style="margin: 0;">🧪 P1 Monitor Test Email</h1>
            <p style="margin: 10px 0 0 0;">SMTP Configuration Verification</p>
        </div>

        <div class="content">
            <div class="success">
                <strong>✅ Success!</strong> If you're reading this, your SMTP configuration is working correctly.
            </div>

            <div class="info-box">
                <h3 style="margin-top: 0;">Configuration Details</h3>
                <div class="info-row">
                    <span class="label">SMTP Server:</span>
                    <span class="value">{smtp_host}:{smtp_port}</span>
                </div>
                <div class="info-row">
                    <span class="label">From Address:</span>
                    <span class="value">{smtp_from}</span>
                </div>
                <div class="info-row">
                    <span class="label">Security:</span>
                    <span class="value">{security}</span>
                </div>
                <div class="info-row">
                    <span class="label">Recipients:</span>
                    <span class="value">{recipient_count}</span>
                </div>
                <div class="info-row">
                    <span class="label">Timestamp:</span>
                    <span class="value">{timestamp}</span>
                </div>
            </div>

            <h3>What's Working:</h3>
            <ul>
                <li>SMTP server connection established</li>
                <li>Authentication successful</li>
                <li>Email delivery working</li>
                <li>HTML formatting supported</li>
                <li>Multiple recipients supported ({recipient_count} configured)</li>
            </ul>

            <h3>Recipients:</h3>
            <ul>
                {recipients_list}
            </ul>

            <p style="margin-top: 30px; padding: 15px; background: #fff3cd; border-left: 4px solid #ffc107; border-radius: 5px;">
                <strong>📝 Note:</strong> This is a test email from P1 Monitor.
                Your system is ready to send automated reports!
            </p>
        </div>

        <div class="footer">
            <p>P1 Monitor - Automated Smart Meter Monitoring System</p>
            <p>Powered by QuestDB &amp; Rust</p>
        </div>
    </div>
</body>
</html>"#,
        smtp_host = encode_text(&config.smtp_host),
        smtp_port = config.smtp_port,
        smtp_from = encode_text(&config.smtp_from),
        security = config.security.display_label(),
        recipient_count = config.smtp_to.len(),
        timestamp = now,
        recipients_list = recipients_list,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn sample_stats() -> PeriodStats {
        PeriodStats {
            total_records: 42953,
            period_start: Some(
                NaiveDate::from_ymd_opt(2026, 11, 1)
                    .unwrap()
                    .and_hms_opt(0, 0, 24)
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
                report_title: "Maandoverzicht",
                report_type: "maandoverzicht",
                is_monthly: true,
            },
        );

        assert!(html.contains("P1 Meter Maandoverzicht"));
        assert!(html.contains("PERIODE: 2026-11-01 t/m 2026-11-30"));
        assert!(html.contains("632.80 kWh"));
        assert!(html.contains("620.66 kWh")); // net consumption
        assert!(html.contains("+132.8 kWh (+26.6%)"));
        assert!(html.contains("-8.25 m³ (-20.6%)"));
        assert!(html.contains("data:image/png;base64,AAAA"));
        assert!(html.contains("data:image/png;base64,BBBB"));
        assert!(html.contains("Gedetailleerde CSV"));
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
                report_title: "Maandoverzicht",
                report_type: "maandoverzicht",
                is_monthly: true,
            },
        );

        assert!(html.contains("Geen gegevens beschikbaar voor de vorige maand"));
        assert!(!html.contains("Gedetailleerde CSV"));
    }
}
