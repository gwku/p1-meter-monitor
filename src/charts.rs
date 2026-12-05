use crate::db::{GraphPoint, MonthlyTotal};
use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chrono::{Datelike, NaiveDateTime};
use plotters::prelude::*;
use plotters::style::register_font;
use std::sync::Once;

const FONT_REGULAR: &[u8] = include_bytes!("../assets/fonts/DejaVuSans.ttf");
const FONT_BOLD: &[u8] = include_bytes!("../assets/fonts/DejaVuSans-Bold.ttf");

static INIT_FONTS: Once = Once::new();

fn ensure_fonts_registered() {
    INIT_FONTS.call_once(|| {
        let _ = register_font("sans-serif", FontStyle::Normal, FONT_REGULAR);
        let _ = register_font("sans-serif", FontStyle::Bold, FONT_BOLD);
    });
}

fn encode_rgb_to_png_base64(width: u32, height: u32, rgb: &[u8]) -> Result<String> {
    let mut png_bytes = Vec::with_capacity((width * height / 4) as usize);
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Default);
        let mut writer = encoder
            .write_header()
            .context("Failed to write PNG header")?;
        writer
            .write_image_data(rgb)
            .context("Failed to write PNG pixel data")?;
    }
    Ok(BASE64.encode(&png_bytes))
}

/// Min-max bucket decimation preserving peaks/valleys when there are many points.
fn decimate_series(points: &[(i64, f64)], max_buckets: usize) -> Vec<(i64, f64)> {
    if points.len() <= max_buckets * 2 {
        return points.to_vec();
    }
    let chunk_size = points.len().div_ceil(max_buckets);
    let mut out = Vec::with_capacity(max_buckets * 2 + 2);
    for chunk in points.chunks(chunk_size) {
        if chunk.is_empty() {
            continue;
        }
        let mut min_idx = 0usize;
        let mut max_idx = 0usize;
        for (i, &(_, v)) in chunk.iter().enumerate() {
            if v < chunk[min_idx].1 {
                min_idx = i;
            }
            if v > chunk[max_idx].1 {
                max_idx = i;
            }
        }
        if min_idx == max_idx {
            out.push(chunk[min_idx]);
        } else if min_idx < max_idx {
            out.push(chunk[min_idx]);
            out.push(chunk[max_idx]);
        } else {
            out.push(chunk[max_idx]);
            out.push(chunk[min_idx]);
        }
    }
    out
}

fn safe_range(min_v: f64, max_v: f64, force_zero_floor: bool) -> (f64, f64) {
    let mut lo = if force_zero_floor {
        min_v.min(0.0)
    } else {
        min_v
    };
    let mut hi = max_v;
    if !lo.is_finite() {
        lo = 0.0;
    }
    if !hi.is_finite() {
        hi = 1.0;
    }
    let span = hi - lo;
    if span.abs() < 1e-6 {
        let pad = (hi.abs() * 0.1).max(1.0);
        if force_zero_floor && lo >= 0.0 {
            (0.0, hi + pad)
        } else {
            (lo - pad, hi + pad)
        }
    } else {
        let pad = span * 0.08;
        let bottom = if force_zero_floor && lo >= 0.0 {
            0.0
        } else {
            lo - pad * 0.5
        };
        (bottom, hi + pad)
    }
}

fn format_ts_dd_mm(ts_secs: i64) -> String {
    chrono::DateTime::from_timestamp(ts_secs, 0)
        .map(|dt| dt.format("%d-%m").to_string())
        .unwrap_or_default()
}

fn month_abbrev(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "?",
    }
}

pub fn generate_period_graph(points: &[GraphPoint]) -> Result<Option<String>> {
    if points.len() < 2 {
        return Ok(None);
    }
    ensure_fonts_registered();

    let width: u32 = 1000;
    let height: u32 = 800;
    let mut buf = vec![255u8; (width * height * 3) as usize];

    let x_min = points.first().unwrap().timestamp.and_utc().timestamp();
    let mut x_max = points.last().unwrap().timestamp.and_utc().timestamp();
    if x_max <= x_min {
        x_max = x_min + 60;
    }

    let power_raw: Vec<(i64, f64)> = points
        .iter()
        .map(|p| (p.timestamp.and_utc().timestamp(), p.active_power_w))
        .collect();
    let import_raw: Vec<(i64, f64)> = points
        .iter()
        .map(|p| (p.timestamp.and_utc().timestamp(), p.total_power_import_kwh))
        .collect();
    let export_raw: Vec<(i64, f64)> = points
        .iter()
        .map(|p| (p.timestamp.and_utc().timestamp(), p.total_power_export_kwh))
        .collect();

    let power_pts = decimate_series(&power_raw, 900);
    let import_pts = decimate_series(&import_raw, 900);
    let export_pts = decimate_series(&export_raw, 900);

    let (p_min, p_max) = power_pts
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &(_, v)| {
            (lo.min(v), hi.max(v))
        });
    let (p_y_lo, p_y_hi) = safe_range(p_min, p_max, true);

    let (e_min, e_max) = import_pts.iter().chain(export_pts.iter()).fold(
        (f64::INFINITY, f64::NEG_INFINITY),
        |(lo, hi), &(_, v)| (lo.min(v), hi.max(v)),
    );
    let (e_y_lo, e_y_hi) = safe_range(e_min, e_max, false);

    {
        let root = BitMapBackend::with_buffer(&mut buf, (width, height)).into_drawing_area();
        root.fill(&WHITE)?;
        let (upper, lower) = root.split_vertically(height / 2);

        let bg = RGBColor(248, 249, 250);
        let grid_color = RGBColor(210, 214, 220);
        let blue = RGBColor(44, 90, 160);
        let red = RGBColor(211, 47, 47);
        let green = RGBColor(56, 142, 60);
        let text_color = RGBColor(40, 40, 40);

        // Plot 1: Active power over time
        let mut chart1 = ChartBuilder::on(&upper)
            .caption(
                "Actief Vermogen Over Tijd",
                ("sans-serif", 20, FontStyle::Bold).into_font().color(&text_color),
            )
            .margin(16)
            .margin_bottom(12)
            .x_label_area_size(40)
            .y_label_area_size(72)
            .build_cartesian_2d(x_min..x_max, p_y_lo..p_y_hi)?;

        chart1.plotting_area().fill(&bg)?;

        chart1
            .configure_mesh()
            .x_labels(10)
            .y_labels(6)
            .x_label_formatter(&|x| format_ts_dd_mm(*x))
            .y_label_formatter(&|y| format!("{:.0}", y))
            .y_desc("Vermogen (W)")
            .axis_desc_style(("sans-serif", 14, FontStyle::Bold).into_font().color(&text_color))
            .label_style(("sans-serif", 12).into_font().color(&text_color))
            .light_line_style(TRANSPARENT)
            .bold_line_style(grid_color.mix(0.6))
            .draw()?;

        chart1.draw_series(AreaSeries::new(
            power_pts.iter().copied(),
            0.0,
            blue.mix(0.28),
        ))?;
        chart1.draw_series(LineSeries::new(
            power_pts.iter().copied(),
            blue.stroke_width(2),
        ))?;

        // Plot 2: Cumulative import / export
        let mut chart2 = ChartBuilder::on(&lower)
            .caption(
                "Cumulatieve Elektriciteit Import/Export",
                ("sans-serif", 20, FontStyle::Bold).into_font().color(&text_color),
            )
            .margin(16)
            .margin_top(12)
            .x_label_area_size(52)
            .y_label_area_size(72)
            .build_cartesian_2d(x_min..x_max, e_y_lo..e_y_hi)?;

        chart2.plotting_area().fill(&bg)?;

        chart2
            .configure_mesh()
            .x_labels(10)
            .y_labels(6)
            .x_label_formatter(&|x| format_ts_dd_mm(*x))
            .y_label_formatter(&|y| format!("{:.0}", y))
            .x_desc("Datum")
            .y_desc("Cumulatief (kWh)")
            .axis_desc_style(("sans-serif", 14, FontStyle::Bold).into_font().color(&text_color))
            .label_style(("sans-serif", 12).into_font().color(&text_color))
            .light_line_style(TRANSPARENT)
            .bold_line_style(grid_color.mix(0.6))
            .draw()?;

        chart2
            .draw_series(LineSeries::new(
                import_pts.iter().copied(),
                red.stroke_width(2),
            ))?
            .label("Import (kWh)")
            .legend(move |(x, y)| PathElement::new(vec![(x, y), (x + 18, y)], red.stroke_width(3)));

        chart2
            .draw_series(LineSeries::new(
                export_pts.iter().copied(),
                green.stroke_width(2),
            ))?
            .label("Export (kWh)")
            .legend(move |(x, y)| {
                PathElement::new(vec![(x, y), (x + 18, y)], green.stroke_width(3))
            });

        chart2
            .configure_series_labels()
            .position(SeriesLabelPosition::UpperLeft)
            .background_style(WHITE.mix(0.9))
            .border_style(RGBColor(180, 180, 180))
            .label_font(("sans-serif", 13).into_font().color(&text_color))
            .draw()?;

        root.present()?;
    }

    Ok(Some(encode_rgb_to_png_base64(width, height, &buf)?))
}

pub fn generate_yearly_graph(year: i32, monthly_data: &[MonthlyTotal]) -> Result<Option<String>> {
    if monthly_data.is_empty() {
        return Ok(None);
    }
    ensure_fonts_registered();

    let width: u32 = 1000;
    let height: u32 = 800;
    let mut buf = vec![255u8; (width * height * 3) as usize];

    let n = monthly_data.len();
    let labels: Vec<&'static str> = monthly_data
        .iter()
        .map(|m| month_abbrev(m.timestamp.month()))
        .collect();

    let elec_max = monthly_data
        .iter()
        .fold(0.0f64, |acc, m| {
            acc.max(m.electricity_consumed).max(m.electricity_produced)
        });
    let (_, elec_y_hi) = safe_range(0.0, elec_max, true);
    let elec_y_hi = (elec_y_hi * 1.12).max(10.0);

    let gas_max = monthly_data
        .iter()
        .fold(0.0f64, |acc, m| acc.max(m.gas_consumed));
    let (_, gas_y_hi) = safe_range(0.0, gas_max, true);
    let gas_y_hi = (gas_y_hi * 1.12).max(5.0);

    let x_lo = -0.5f64;
    let x_hi = (n as f64) - 0.5;

    {
        let root = BitMapBackend::with_buffer(&mut buf, (width, height)).into_drawing_area();
        root.fill(&WHITE)?;
        let (upper, lower) = root.split_vertically(height / 2);

        let bg = RGBColor(248, 249, 250);
        let grid_color = RGBColor(210, 214, 220);
        let red = RGBColor(211, 47, 47);
        let green = RGBColor(56, 142, 60);
        let orange = RGBColor(255, 152, 0);
        let text_color = RGBColor(40, 40, 40);

        // Plot 1: Monthly electricity consumption & production
        let title1 = format!("Maandelijks Elektriciteit Verbruik & Productie - {}", year);
        let mut chart1 = ChartBuilder::on(&upper)
            .caption(
                &title1,
                ("sans-serif", 20, FontStyle::Bold).into_font().color(&text_color),
            )
            .margin(16)
            .margin_bottom(12)
            .x_label_area_size(40)
            .y_label_area_size(72)
            .build_cartesian_2d(x_lo..x_hi, 0.0..elec_y_hi)?;

        chart1.plotting_area().fill(&bg)?;

        chart1
            .configure_mesh()
            .disable_x_mesh()
            .x_labels(n)
            .y_labels(6)
            .x_label_formatter(&|x| {
                let idx = x.round() as isize;
                if (x - idx as f64).abs() < 0.01 && idx >= 0 && (idx as usize) < labels.len() {
                    labels[idx as usize].to_string()
                } else {
                    String::new()
                }
            })
            .y_label_formatter(&|y| format!("{:.0}", y))
            .y_desc("Elektriciteit (kWh)")
            .axis_desc_style(("sans-serif", 14, FontStyle::Bold).into_font().color(&text_color))
            .label_style(("sans-serif", 12).into_font().color(&text_color))
            .light_line_style(TRANSPARENT)
            .bold_line_style(grid_color.mix(0.6))
            .draw()?;

        let bar_w = 0.35f64;

        // Consumed bars
        chart1
            .draw_series(monthly_data.iter().enumerate().map(|(i, m)| {
                let cx = i as f64;
                Rectangle::new(
                    [(cx - bar_w, 0.0), (cx, m.electricity_consumed.max(0.0))],
                    red.mix(0.85).filled(),
                )
            }))?
            .label("Verbruik (kWh)")
            .legend(move |(x, y)| {
                Rectangle::new([(x, y - 5), (x + 16, y + 5)], red.mix(0.85).filled())
            });

        // Produced bars
        chart1
            .draw_series(monthly_data.iter().enumerate().map(|(i, m)| {
                let cx = i as f64;
                Rectangle::new(
                    [(cx, 0.0), (cx + bar_w, m.electricity_produced.max(0.0))],
                    green.mix(0.85).filled(),
                )
            }))?
            .label("Productie (kWh)")
            .legend(move |(x, y)| {
                Rectangle::new([(x, y - 5), (x + 16, y + 5)], green.mix(0.85).filled())
            });

        // Value labels on consumption bars
        let label_font = ("sans-serif", 11).into_font().color(&text_color);
        chart1.draw_series(monthly_data.iter().enumerate().filter_map(|(i, m)| {
            if m.electricity_consumed > 0.0 {
                let cx = (i as f64) - bar_w / 2.0;
                let y = m.electricity_consumed + elec_y_hi * 0.025;
                Some(Text::new(
                    format!("{:.0}", m.electricity_consumed),
                    (cx, y),
                    label_font.clone().pos(plotters::style::text_anchor::Pos::new(
                        plotters::style::text_anchor::HPos::Center,
                        plotters::style::text_anchor::VPos::Bottom,
                    )),
                ))
            } else {
                None
            }
        }))?;

        chart1
            .configure_series_labels()
            .position(SeriesLabelPosition::UpperLeft)
            .background_style(WHITE.mix(0.9))
            .border_style(RGBColor(180, 180, 180))
            .label_font(("sans-serif", 13).into_font().color(&text_color))
            .draw()?;

        // Plot 2: Monthly gas consumption
        let title2 = format!("Maandelijks Gas Verbruik - {}", year);
        let mut chart2 = ChartBuilder::on(&lower)
            .caption(
                &title2,
                ("sans-serif", 20, FontStyle::Bold).into_font().color(&text_color),
            )
            .margin(16)
            .margin_top(12)
            .x_label_area_size(52)
            .y_label_area_size(72)
            .build_cartesian_2d(x_lo..x_hi, 0.0..gas_y_hi)?;

        chart2.plotting_area().fill(&bg)?;

        chart2
            .configure_mesh()
            .disable_x_mesh()
            .x_labels(n)
            .y_labels(6)
            .x_label_formatter(&|x| {
                let idx = x.round() as isize;
                if (x - idx as f64).abs() < 0.01 && idx >= 0 && (idx as usize) < labels.len() {
                    labels[idx as usize].to_string()
                } else {
                    String::new()
                }
            })
            .y_label_formatter(&|y| format!("{:.0}", y))
            .x_desc("Maand")
            .y_desc("Gas (m³)")
            .axis_desc_style(("sans-serif", 14, FontStyle::Bold).into_font().color(&text_color))
            .label_style(("sans-serif", 12).into_font().color(&text_color))
            .light_line_style(TRANSPARENT)
            .bold_line_style(grid_color.mix(0.6))
            .draw()?;

        let gas_half_w = 0.30f64;
        chart2.draw_series(monthly_data.iter().enumerate().map(|(i, m)| {
            let cx = i as f64;
            Rectangle::new(
                [(cx - gas_half_w, 0.0), (cx + gas_half_w, m.gas_consumed.max(0.0))],
                orange.mix(0.85).filled(),
            )
        }))?;

        chart2.draw_series(monthly_data.iter().enumerate().filter_map(|(i, m)| {
            if m.gas_consumed > 0.0 {
                let cx = i as f64;
                let y = m.gas_consumed + gas_y_hi * 0.025;
                Some(Text::new(
                    format!("{:.1}", m.gas_consumed),
                    (cx, y),
                    label_font.clone().pos(plotters::style::text_anchor::Pos::new(
                        plotters::style::text_anchor::HPos::Center,
                        plotters::style::text_anchor::VPos::Bottom,
                    )),
                ))
            } else {
                None
            }
        }))?;

        root.present()?;
    }

    Ok(Some(encode_rgb_to_png_base64(width, height, &buf)?))
}

#[allow(dead_code)]
fn _assert_timestamp_type(_: NaiveDateTime) {}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, NaiveDate};

    #[test]
    fn generates_valid_period_png() {
        let base = NaiveDate::from_ymd_opt(2026, 11, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let pts: Vec<GraphPoint> = (0..120)
            .map(|i| GraphPoint {
                timestamp: base + Duration::hours(i),
                active_power_w: 500.0 + (i as f64 * 17.0) % 1500.0,
                total_power_import_kwh: 17000.0 + i as f64 * 0.8,
                total_power_export_kwh: 10000.0 + i as f64 * 0.1,
                total_gas_m3: 5500.0 + i as f64 * 0.05,
            })
            .collect();

        let b64 = generate_period_graph(&pts).unwrap().unwrap();
        let decoded = BASE64.decode(&b64).unwrap();
        assert_eq!(&decoded[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn generates_valid_yearly_png() {
        let totals: Vec<MonthlyTotal> = (1..=11)
            .map(|m| MonthlyTotal {
                timestamp: NaiveDate::from_ymd_opt(2026, m, 1)
                    .unwrap()
                    .and_hms_opt(0, 0, 0)
                    .unwrap(),
                electricity_consumed: 400.0 + m as f64 * 20.0,
                consumed_t1: 200.0,
                consumed_t2: 200.0,
                electricity_produced: 50.0,
                gas_consumed: 25.0 + m as f64,
            })
            .collect();

        let b64 = generate_yearly_graph(2026, &totals).unwrap().unwrap();
        let decoded = BASE64.decode(&b64).unwrap();
        assert_eq!(&decoded[..8], b"\x89PNG\r\n\x1a\n");
    }
}
