//! Runs the report queries against a real QuestDB. Start one and run:
//!
//! ```bash
//! docker run --rm -p 8812:8812 questdb/questdb:9.4.3
//! cargo test --test questdb -- --ignored
//! ```
//!
//! Each test uses its own year and meter id, because all tests share one table.

use chrono::{NaiveDate, NaiveDateTime};
use p1_meter_monitor::config::QuestDbConfig;
use p1_meter_monitor::db::{MeterRecord, QuestDbClient};
use std::time::Duration;

fn utc(y: i32, m: u32, d: u32, h: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(y, m, d)
        .unwrap()
        .and_hms_opt(h, 0, 0)
        .unwrap()
}

fn reading(timestamp: NaiveDateTime, meter: &str, import: f64) -> MeterRecord {
    MeterRecord {
        timestamp,
        total_power_import_kwh: Some(import),
        total_power_import_t1_kwh: Some(import * 0.25),
        total_power_import_t2_kwh: Some(import * 0.75),
        total_power_export_kwh: Some(import * 0.5),
        total_power_export_t1_kwh: Some(import * 0.125),
        total_power_export_t2_kwh: Some(import * 0.375),
        active_power_w: Some(500.0),
        active_power_l1_w: Some(500.0),
        active_power_l2_w: None,
        active_power_l3_w: None,
        total_gas_m3: Some(import * 0.1),
        gas_timestamp: None,
        meter_model: "TEST".to_string(),
        unique_id: meter.to_string(),
    }
}

/// Inserts the readings and waits until QuestDB has applied them (writes go through its WAL).
async fn db_with(readings: &[MeterRecord], from: NaiveDateTime, to: NaiveDateTime) -> QuestDbClient {
    let mut db = QuestDbClient::new(QuestDbConfig::from_env().unwrap());
    db.init_database().await.unwrap();
    for r in readings {
        db.insert_record(r).await.unwrap();
    }
    for _ in 0..100 {
        let stats = db.get_period_stats(from, to).await.unwrap();
        if stats.total_records >= readings.len() as i64 {
            return db;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("QuestDB did not apply the inserted readings in time");
}

#[tokio::test]
#[ignore = "needs a running QuestDB"]
async fn usage_during_an_outage_over_a_month_boundary_is_counted_once() {
    let year = (utc(2019, 12, 31, 23), utc(2020, 12, 31, 23));
    let db = db_with(
        &[
            reading(utc(2020, 1, 10, 0), "outage", 1000.0),
            reading(utc(2020, 1, 30, 0), "outage", 1100.0),
            // No readings from 30 January to 2 February, while the meter counted 20 kWh.
            reading(utc(2020, 2, 2, 0), "outage", 1120.0),
            reading(utc(2020, 2, 20, 0), "outage", 1200.0),
            // March has no readings at all.
            reading(utc(2020, 4, 5, 0), "outage", 1300.0),
        ],
        year.0,
        year.1,
    )
    .await;

    // Amsterdam month boundaries in UTC.
    let january = db.get_period_stats(year.0, utc(2020, 1, 31, 23)).await.unwrap();
    let february = db
        .get_period_stats(utc(2020, 1, 31, 23), utc(2020, 2, 29, 23))
        .await
        .unwrap();
    assert_eq!(january.electricity_consumed, 100.0);
    assert_eq!(february.electricity_consumed, 100.0);
    assert_eq!(february.consumed_t1, 25.0);
    assert_eq!(february.consumed_t2, 75.0);
    assert_eq!(february.electricity_produced, 50.0);
    assert_eq!(february.produced_t1, 12.5);
    assert_eq!(february.produced_t2, 37.5);
    assert_eq!(february.gas_consumed, 10.0);
    assert_eq!(february.unique_id, "outage");

    let months = db.get_yearly_monthly_totals(2020).await.unwrap();
    let starts: Vec<_> = months.iter().map(|m| m.timestamp).collect();
    assert_eq!(
        starts,
        [year.0, utc(2020, 1, 31, 23), utc(2020, 3, 31, 22)]
    );
    let usage: Vec<_> = months.iter().map(|m| m.electricity_consumed).collect();
    assert_eq!(usage, [100.0, 100.0, 100.0]);
}

#[tokio::test]
#[ignore = "needs a running QuestDB"]
async fn yearly_totals_start_from_the_previous_year() {
    let db = db_with(
        &[
            reading(utc(2021, 12, 20, 0), "newyear", 500.0),
            reading(utc(2022, 1, 5, 0), "newyear", 530.0),
            reading(utc(2022, 1, 25, 0), "newyear", 600.0),
        ],
        utc(2021, 12, 1, 0),
        utc(2022, 2, 1, 0),
    )
    .await;

    let months = db.get_yearly_monthly_totals(2022).await.unwrap();
    assert_eq!(months.len(), 1);
    assert_eq!(months[0].electricity_consumed, 100.0);
}

#[tokio::test]
#[ignore = "needs a running QuestDB"]
async fn a_replaced_meter_does_not_use_the_old_meter_as_baseline() {
    let db = db_with(
        &[
            reading(utc(2024, 5, 20, 0), "old-meter", 100.0),
            reading(utc(2024, 6, 5, 0), "new-meter", 5000.0),
            reading(utc(2024, 6, 25, 0), "new-meter", 5040.0),
        ],
        utc(2024, 5, 1, 0),
        utc(2024, 7, 1, 0),
    )
    .await;

    let june = db
        .get_period_stats(utc(2024, 5, 31, 22), utc(2024, 6, 30, 22))
        .await
        .unwrap();
    assert_eq!(june.electricity_consumed, 40.0);

    let months = db.get_yearly_monthly_totals(2024).await.unwrap();
    assert_eq!(months.last().unwrap().electricity_consumed, 40.0);
}

#[tokio::test]
#[ignore = "needs a running QuestDB"]
async fn an_empty_period_has_no_records() {
    let db = db_with(&[], utc(2010, 1, 1, 0), utc(2010, 2, 1, 0)).await;
    let stats = db
        .get_period_stats(utc(2010, 1, 1, 0), utc(2010, 2, 1, 0))
        .await
        .unwrap();
    assert_eq!(stats.total_records, 0);
    assert_eq!(stats.electricity_consumed, 0.0);
}
