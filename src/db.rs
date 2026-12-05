use crate::config::QuestDbConfig;
use anyhow::{Context, Result};
use chrono::{NaiveDate, NaiveDateTime};
use std::time::Duration;
use tokio::time::timeout;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, Config, NoTls};
use tracing::{debug, info, warn};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const CREATE_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS p1_meter_data (
    timestamp TIMESTAMP,
    total_power_import_kwh DOUBLE,
    total_power_import_t1_kwh DOUBLE,
    total_power_import_t2_kwh DOUBLE,
    total_power_export_kwh DOUBLE,
    total_power_export_t1_kwh DOUBLE,
    total_power_export_t2_kwh DOUBLE,
    active_power_w DOUBLE,
    active_power_l1_w DOUBLE,
    active_power_l2_w DOUBLE,
    active_power_l3_w DOUBLE,
    total_gas_m3 DOUBLE,
    gas_timestamp LONG,
    meter_model SYMBOL,
    unique_id SYMBOL
) timestamp(timestamp) PARTITION BY DAY WAL;
"#;

const INSERT_ROW_SQL: &str = r#"
INSERT INTO p1_meter_data (
    timestamp,
    total_power_import_kwh,
    total_power_import_t1_kwh,
    total_power_import_t2_kwh,
    total_power_export_kwh,
    total_power_export_t1_kwh,
    total_power_export_t2_kwh,
    active_power_w,
    active_power_l1_w,
    active_power_l2_w,
    active_power_l3_w,
    total_gas_m3,
    gas_timestamp,
    meter_model,
    unique_id
) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
"#;

const SELECT_ALL_COLS: &str = r#"
SELECT
    timestamp,
    total_power_import_kwh,
    total_power_import_t1_kwh,
    total_power_import_t2_kwh,
    total_power_export_kwh,
    total_power_export_t1_kwh,
    total_power_export_t2_kwh,
    active_power_w,
    active_power_l1_w,
    active_power_l2_w,
    active_power_l3_w,
    total_gas_m3,
    gas_timestamp,
    meter_model,
    unique_id
FROM p1_meter_data
"#;

#[derive(Debug, Clone)]
pub struct MeterRecord {
    pub timestamp: NaiveDateTime,
    pub total_power_import_kwh: f64,
    pub total_power_import_t1_kwh: f64,
    pub total_power_import_t2_kwh: f64,
    pub total_power_export_kwh: f64,
    pub total_power_export_t1_kwh: f64,
    pub total_power_export_t2_kwh: f64,
    pub active_power_w: f64,
    pub active_power_l1_w: f64,
    pub active_power_l2_w: f64,
    pub active_power_l3_w: f64,
    pub total_gas_m3: f64,
    pub gas_timestamp: i64,
    pub meter_model: String,
    pub unique_id: String,
}

#[derive(Debug, Clone)]
pub struct PeriodStats {
    pub total_records: i64,
    pub period_start: Option<NaiveDateTime>,
    pub period_end: Option<NaiveDateTime>,
    pub electricity_consumed: f64,
    pub consumed_t1: f64,
    pub consumed_t2: f64,
    pub electricity_produced: f64,
    pub gas_consumed: f64,
    pub avg_power: f64,
    pub peak_power: f64,
    pub meter_model: String,
    pub unique_id: String,
}

#[derive(Debug, Clone)]
pub struct MonthlyTotal {
    pub timestamp: NaiveDateTime,
    pub electricity_consumed: f64,
    pub consumed_t1: f64,
    pub consumed_t2: f64,
    pub electricity_produced: f64,
    pub gas_consumed: f64,
}

#[derive(Debug, Clone)]
pub struct GraphPoint {
    pub timestamp: NaiveDateTime,
    pub active_power_w: f64,
    pub total_power_import_kwh: f64,
    pub total_power_export_kwh: f64,
    pub total_gas_m3: f64,
}

pub struct QuestDbClient {
    config: QuestDbConfig,
    client: Option<Client>,
}

impl QuestDbClient {
    pub fn new(config: QuestDbConfig) -> Self {
        Self {
            config,
            client: None,
        }
    }

    pub async fn connect_fresh(config: &QuestDbConfig) -> Result<Client> {
        let mut pg = Config::new();
        pg.host(&config.host)
            .port(config.port)
            .user(&config.user)
            .password(&config.password)
            .dbname(&config.database)
            .connect_timeout(CONNECT_TIMEOUT);

        let (client, connection) = timeout(CONNECT_TIMEOUT, pg.connect(NoTls))
            .await
            .with_context(|| {
                format!(
                    "Timed out connecting to QuestDB at {}:{}",
                    config.host, config.port
                )
            })?
            .with_context(|| {
                format!(
                    "Database connection failed ({}:{})",
                    config.host, config.port
                )
            })?;

        tokio::spawn(async move {
            if let Err(e) = connection.await {
                debug!("QuestDB connection task closed: {}", e);
            }
        });

        Ok(client)
    }

    async fn ensure_connected(&mut self) -> Result<&Client> {
        let needs_reconnect = match &self.client {
            Some(c) => c.is_closed(),
            None => true,
        };
        if needs_reconnect {
            let client = Self::connect_fresh(&self.config).await?;
            self.client = Some(client);
        }
        Ok(self.client.as_ref().expect("just connected"))
    }

    fn invalidate(&mut self) {
        self.client = None;
    }

    pub async fn init_database(&mut self) -> Result<()> {
        let client = self.ensure_connected().await?;
        client
            .batch_execute(CREATE_TABLE_SQL)
            .await
            .context("Database initialization failed")?;
        info!("✓ Database table initialized");
        Ok(())
    }

    pub async fn insert_record(&mut self, rec: &MeterRecord) -> Result<()> {
        match self.try_insert_once(rec).await {
            Ok(()) => Ok(()),
            Err(err) if is_undefined_table_err(&err) => {
                warn!("Table does not exist, attempting to create...");
                self.invalidate();
                self.init_database().await?;
                self.try_insert_once(rec).await.map_err(Into::into)
            }
            Err(first_err) => {
                // Reconnect once in case QuestDB closed an idle connection or restarted
                debug!("Insert failed ({}), reconnecting and retrying once", first_err);
                self.invalidate();
                match self.try_insert_once(rec).await {
                    Ok(()) => Ok(()),
                    Err(err) if is_undefined_table_err(&err) => {
                        warn!("Table does not exist, attempting to create...");
                        self.invalidate();
                        self.init_database().await?;
                        self.try_insert_once(rec).await.map_err(Into::into)
                    }
                    Err(err) => Err(err.into()),
                }
            }
        }
    }

    async fn try_insert_once(&mut self, rec: &MeterRecord) -> Result<(), tokio_postgres::Error> {
        let client = match self.ensure_connected().await {
            Ok(c) => c,
            Err(_) => {
                // Surface connection errors via direct connect so caller gets tokio_postgres::Error or anyhow
                let client = {
                    let mut pg = Config::new();
                    pg.host(&self.config.host)
                        .port(self.config.port)
                        .user(&self.config.user)
                        .password(&self.config.password)
                        .dbname(&self.config.database)
                        .connect_timeout(CONNECT_TIMEOUT);
                    let (c, conn) = pg.connect(NoTls).await?;
                    tokio::spawn(async move {
                        let _ = conn.await;
                    });
                    c
                };
                self.client = Some(client);
                self.client.as_ref().expect("just connected")
            }
        };

        client
            .execute(
                INSERT_ROW_SQL,
                &[
                    &rec.timestamp,
                    &rec.total_power_import_kwh,
                    &rec.total_power_import_t1_kwh,
                    &rec.total_power_import_t2_kwh,
                    &rec.total_power_export_kwh,
                    &rec.total_power_export_t1_kwh,
                    &rec.total_power_export_t2_kwh,
                    &rec.active_power_w,
                    &rec.active_power_l1_w,
                    &rec.active_power_l2_w,
                    &rec.active_power_l3_w,
                    &rec.total_gas_m3,
                    &rec.gas_timestamp,
                    &rec.meter_model,
                    &rec.unique_id,
                ],
            )
            .await?;
        Ok(())
    }

    pub async fn get_period_stats(
        &self,
        start_date: NaiveDateTime,
        end_date: NaiveDateTime,
    ) -> Result<PeriodStats> {
        let client = Self::connect_fresh(&self.config).await?;
        let row = client
            .query_one(
                r#"
                SELECT
                    count(*) AS total_records,
                    min(timestamp) AS period_start,
                    max(timestamp) AS period_end,
                    round(last(total_power_import_kwh) - first(total_power_import_kwh), 2) AS electricity_consumed,
                    round(last(total_power_import_t1_kwh) - first(total_power_import_t1_kwh), 2) AS consumed_t1,
                    round(last(total_power_import_t2_kwh) - first(total_power_import_t2_kwh), 2) AS consumed_t2,
                    round(last(total_power_export_kwh) - first(total_power_export_kwh), 2) AS electricity_produced,
                    round(last(total_gas_m3) - first(total_gas_m3), 2) AS gas_consumed,
                    round(avg(active_power_w), 0) AS avg_power,
                    round(max(active_power_w), 0) AS peak_power,
                    last(meter_model) AS meter_model,
                    last(unique_id) AS unique_id
                FROM p1_meter_data
                WHERE timestamp >= $1 AND timestamp < $2
                "#,
                &[&start_date, &end_date],
            )
            .await
            .context("Failed to query period stats from QuestDB")?;

        Ok(PeriodStats {
            total_records: row.get::<_, Option<i64>>(0).unwrap_or(0),
            period_start: row.get(1),
            period_end: row.get(2),
            electricity_consumed: finite_or_zero(row.get(3)),
            consumed_t1: finite_or_zero(row.get(4)),
            consumed_t2: finite_or_zero(row.get(5)),
            electricity_produced: finite_or_zero(row.get(6)),
            gas_consumed: finite_or_zero(row.get(7)),
            avg_power: finite_or_zero(row.get(8)),
            peak_power: finite_or_zero(row.get(9)),
            meter_model: row
                .get::<_, Option<String>>(10)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Unknown".to_string()),
            unique_id: row
                .get::<_, Option<String>>(11)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Unknown".to_string()),
        })
    }

    pub async fn get_yearly_monthly_totals(&self, year: i32) -> Result<Vec<MonthlyTotal>> {
        let year_start = NaiveDate::from_ymd_opt(year, 1, 1)
            .context("Invalid year")?
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let year_end = NaiveDate::from_ymd_opt(year + 1, 1, 1)
            .context("Invalid next year")?
            .and_hms_opt(0, 0, 0)
            .unwrap();

        let client = Self::connect_fresh(&self.config).await?;
        let query_res = client
            .query(
                r#"
                SELECT
                    timestamp,
                    round(last(total_power_import_kwh) - first(total_power_import_kwh), 2) AS electricity_consumed,
                    round(last(total_power_import_t1_kwh) - first(total_power_import_t1_kwh), 2) AS consumed_t1,
                    round(last(total_power_import_t2_kwh) - first(total_power_import_t2_kwh), 2) AS consumed_t2,
                    round(last(total_power_export_kwh) - first(total_power_export_kwh), 2) AS electricity_produced,
                    round(last(total_gas_m3) - first(total_gas_m3), 2) AS gas_consumed
                FROM p1_meter_data
                WHERE timestamp >= $1 AND timestamp < $2
                SAMPLE BY 1M
                ORDER BY timestamp ASC
                "#,
                &[&year_start, &year_end],
            )
            .await;

        match query_res {
            Ok(rows) => {
                let mut totals = Vec::with_capacity(rows.len());
                for row in rows {
                    totals.push(MonthlyTotal {
                        timestamp: row.get(0),
                        electricity_consumed: finite_or_zero(row.get(1)),
                        consumed_t1: finite_or_zero(row.get(2)),
                        consumed_t2: finite_or_zero(row.get(3)),
                        electricity_produced: finite_or_zero(row.get(4)),
                        gas_consumed: finite_or_zero(row.get(5)),
                    });
                }
                Ok(totals)
            }
            Err(e) => {
                warn!("Error getting yearly monthly totals with SAMPLE BY: {}", e);
                self.get_yearly_monthly_totals_fallback(year).await
            }
        }
    }

    async fn get_yearly_monthly_totals_fallback(&self, year: i32) -> Result<Vec<MonthlyTotal>> {
        let mut totals = Vec::new();
        for month in 1..=12 {
            let month_start = NaiveDate::from_ymd_opt(year, month, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap();
            let month_end = if month == 12 {
                NaiveDate::from_ymd_opt(year + 1, 1, 1)
                    .unwrap()
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
            } else {
                NaiveDate::from_ymd_opt(year, month + 1, 1)
                    .unwrap()
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
            };
            let stats = self.get_period_stats(month_start, month_end).await?;
            if stats.total_records > 0 {
                totals.push(MonthlyTotal {
                    timestamp: month_start,
                    electricity_consumed: stats.electricity_consumed,
                    consumed_t1: stats.consumed_t1,
                    consumed_t2: stats.consumed_t2,
                    electricity_produced: stats.electricity_produced,
                    gas_consumed: stats.gas_consumed,
                });
            }
        }
        Ok(totals)
    }

    pub async fn get_period_graph_data(
        &self,
        start_date: NaiveDateTime,
        end_date: NaiveDateTime,
    ) -> Result<Vec<GraphPoint>> {
        let client = Self::connect_fresh(&self.config).await?;
        let rows = client
            .query(
                r#"
                SELECT timestamp, active_power_w, total_power_import_kwh, total_power_export_kwh, total_gas_m3
                FROM p1_meter_data
                WHERE timestamp >= $1 AND timestamp < $2
                ORDER BY timestamp ASC
                "#,
                &[&start_date, &end_date],
            )
            .await
            .context("Failed to fetch period graph data from QuestDB")?;

        let mut points = Vec::with_capacity(rows.len());
        for row in rows {
            points.push(GraphPoint {
                timestamp: row.get(0),
                active_power_w: finite_or_zero(row.get(1)),
                total_power_import_kwh: finite_or_zero(row.get(2)),
                total_power_export_kwh: finite_or_zero(row.get(3)),
                total_gas_m3: finite_or_zero(row.get(4)),
            });
        }
        Ok(points)
    }

    pub async fn get_period_rows(
        &self,
        start_date: NaiveDateTime,
        end_date: NaiveDateTime,
    ) -> Result<Vec<MeterRecord>> {
        let client = Self::connect_fresh(&self.config).await?;
        let sql = format!(
            "{} WHERE timestamp >= $1 AND timestamp < $2 ORDER BY timestamp ASC",
            SELECT_ALL_COLS
        );
        let rows = client
            .query(&sql, &[&start_date, &end_date])
            .await
            .context("Failed to query period rows for CSV export")?;

        Ok(rows.into_iter().map(row_to_record).collect())
    }

    pub async fn get_last_7_days_rows(&self) -> Result<Vec<MeterRecord>> {
        let client = Self::connect_fresh(&self.config).await?;
        let sql = format!(
            "{} WHERE timestamp > dateadd('d', -7, now()) ORDER BY timestamp ASC",
            SELECT_ALL_COLS
        );
        let rows = client
            .query(&sql, &[])
            .await
            .context("Failed to query weekly rows for CSV export")?;

        Ok(rows.into_iter().map(row_to_record).collect())
    }

    pub async fn checkpoint_create(&self) -> Result<()> {
        let client = Self::connect_fresh(&self.config).await?;
        client
            .batch_execute("CHECKPOINT CREATE;")
            .await
            .context("CHECKPOINT CREATE failed")?;
        Ok(())
    }

    pub async fn checkpoint_release(&self) -> Result<()> {
        let client = Self::connect_fresh(&self.config).await?;
        client
            .batch_execute("CHECKPOINT RELEASE;")
            .await
            .context("CHECKPOINT RELEASE failed")?;
        Ok(())
    }
}

fn row_to_record(row: tokio_postgres::Row) -> MeterRecord {
    MeterRecord {
        timestamp: row.get(0),
        total_power_import_kwh: finite_or_zero(row.get(1)),
        total_power_import_t1_kwh: finite_or_zero(row.get(2)),
        total_power_import_t2_kwh: finite_or_zero(row.get(3)),
        total_power_export_kwh: finite_or_zero(row.get(4)),
        total_power_export_t1_kwh: finite_or_zero(row.get(5)),
        total_power_export_t2_kwh: finite_or_zero(row.get(6)),
        active_power_w: finite_or_zero(row.get(7)),
        active_power_l1_w: finite_or_zero(row.get(8)),
        active_power_l2_w: finite_or_zero(row.get(9)),
        active_power_l3_w: finite_or_zero(row.get(10)),
        total_gas_m3: finite_or_zero(row.get(11)),
        gas_timestamp: row.get::<_, Option<i64>>(12).unwrap_or(0),
        meter_model: row.get::<_, Option<String>>(13).unwrap_or_default(),
        unique_id: row.get::<_, Option<String>>(14).unwrap_or_default(),
    }
}

fn finite_or_zero(v: Option<f64>) -> f64 {
    match v {
        Some(n) if n.is_finite() => n,
        _ => 0.0,
    }
}

fn is_undefined_table_err(err: &tokio_postgres::Error) -> bool {
    if let Some(db_err) = err.as_db_error() {
        if *db_err.code() == SqlState::UNDEFINED_TABLE {
            return true;
        }
        let msg = db_err.message().to_ascii_lowercase();
        if msg.contains("table does not exist") || msg.contains("does not exist") {
            return true;
        }
    }
    false
}
