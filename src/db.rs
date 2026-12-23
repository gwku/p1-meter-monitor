use crate::charts::{PeriodGraphAccumulator, PeriodGraphSeries};
use crate::config::QuestDbConfig;
use anyhow::{Context, Result};
use chrono::{NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Europe::Amsterdam;
use futures_util::{pin_mut, TryStreamExt};
use std::time::Duration;
use tokio::time::timeout;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Config, NoTls, Row};
use tracing::{debug, info, warn};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const STREAM_TIMEOUT: Duration = Duration::from_secs(120);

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
    pub total_power_import_kwh: Option<f64>,
    pub total_power_import_t1_kwh: Option<f64>,
    pub total_power_import_t2_kwh: Option<f64>,
    pub total_power_export_kwh: Option<f64>,
    pub total_power_export_t1_kwh: Option<f64>,
    pub total_power_export_t2_kwh: Option<f64>,
    pub active_power_w: Option<f64>,
    pub active_power_l1_w: Option<f64>,
    pub active_power_l2_w: Option<f64>,
    pub active_power_l3_w: Option<f64>,
    pub total_gas_m3: Option<f64>,
    pub gas_timestamp: Option<i64>,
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
    pub produced_t1: f64,
    pub produced_t2: f64,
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

/// Cumulative meter registers, in the order used by [`CounterValues`].
const COUNTER_COLUMNS: [&str; 7] = [
    "total_power_import_kwh",
    "total_power_import_t1_kwh",
    "total_power_import_t2_kwh",
    "total_power_export_kwh",
    "total_power_export_t1_kwh",
    "total_power_export_t2_kwh",
    "total_gas_m3",
];

type CounterValues = [Option<f64>; COUNTER_COLUMNS.len()];

const NO_BASELINE: CounterValues = [None; COUNTER_COLUMNS.len()];

/// First and last register values seen within a window, and the meter they belong to.
struct CounterSpan {
    first: CounterValues,
    last: CounterValues,
    first_meter: Option<String>,
    last_meter: Option<String>,
}

impl CounterSpan {
    /// Select list read back by [`CounterSpan::from_row`].
    fn select_list() -> String {
        let mut cols: Vec<String> = Vec::new();
        for func in ["first_not_null", "last_not_null"] {
            cols.extend(COUNTER_COLUMNS.iter().map(|c| format!("{func}({c})")));
        }
        cols.push("first_not_null(unique_id)".to_string());
        cols.push("last_not_null(unique_id)".to_string());
        cols.join(", ")
    }

    fn from_row(row: &Row, offset: usize) -> Result<Self> {
        let n = COUNTER_COLUMNS.len();
        Ok(Self {
            first: read_counters(row, offset)?,
            last: read_counters(row, offset + n)?,
            first_meter: row.try_get(offset + 2 * n)?,
            last_meter: row.try_get(offset + 2 * n + 1)?,
        })
    }

    /// Usage per register, measured from the last reading before the window (`baseline`).
    ///
    /// Counting from the baseline makes consecutive periods add up exactly: whatever the meter
    /// counted while nothing was recorded lands in the period in which readings resumed.
    /// Without a usable baseline the first reading inside the window is used.
    fn usage(&self, baseline: &CounterValues) -> [f64; COUNTER_COLUMNS.len()] {
        std::array::from_fn(|i| match (self.first[i], self.last[i]) {
            (Some(first), Some(last)) => {
                let from = baseline[i].filter(|b| *b <= first).unwrap_or(first);
                ((last - from) * 100.0).round() / 100.0
            }
            _ => 0.0,
        })
    }
}

fn read_counters(row: &Row, offset: usize) -> Result<CounterValues> {
    let mut values = NO_BASELINE;
    for (i, value) in values.iter_mut().enumerate() {
        *value = clean_opt_f64(row.try_get(offset + i)?);
    }
    Ok(values)
}

pub struct QuestDbClient {
    config: QuestDbConfig,
    client: Option<Client>,
}

fn amsterdam_midnight_utc(year: i32, month: u32, day: u32) -> Result<NaiveDateTime> {
    let naive = NaiveDate::from_ymd_opt(year, month, day)
        .context("Invalid calendar date")?
        .and_hms_opt(0, 0, 0)
        .unwrap();
    let local = Amsterdam
        .from_local_datetime(&naive)
        .earliest()
        .context("Invalid Europe/Amsterdam local datetime")?;
    Ok(local.with_timezone(&Utc).naive_utc())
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
        let res = timeout(QUERY_TIMEOUT, client.batch_execute(CREATE_TABLE_SQL)).await;
        match res {
            Ok(Ok(())) => {
                info!("✓ Database table initialized");
                Ok(())
            }
            Ok(Err(e)) => {
                self.invalidate();
                Err(e).context("Database initialization failed")
            }
            Err(_) => {
                self.invalidate();
                anyhow::bail!("Timed out initializing QuestDB table")
            }
        }
    }

    pub async fn insert_record(&mut self, rec: &MeterRecord) -> Result<()> {
        match self.execute_insert_on_current(rec).await {
            Ok(()) => Ok(()),
            Err(InsertError::UndefinedTable) => {
                warn!("Table does not exist, attempting to create...");
                self.invalidate();
                self.init_database().await?;
                match self.execute_insert_on_current(rec).await {
                    Ok(()) => Ok(()),
                    Err(err) => {
                        self.invalidate();
                        Err(err.into_anyhow())
                    }
                }
            }
            Err(err) => {
                // Never retry after an I/O or protocol failure on an in-flight INSERT
                // because QuestDB may already have committed the row. Invalidate the cached
                // client so the next scheduled poll opens a fresh connection.
                self.invalidate();
                Err(err.into_anyhow())
            }
        }
    }

    async fn execute_insert_on_current(&mut self, rec: &MeterRecord) -> Result<(), InsertError> {
        let client = self
            .ensure_connected()
            .await
            .map_err(InsertError::Other)?;

        let params: [&(dyn ToSql + Sync); 15] = [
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
        ];

        match timeout(QUERY_TIMEOUT, client.execute(INSERT_ROW_SQL, &params)).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(pg_err)) if is_undefined_table_err(&pg_err) => Err(InsertError::UndefinedTable),
            Ok(Err(pg_err)) => Err(InsertError::Other(pg_err.into())),
            Err(_) => Err(InsertError::Other(anyhow::anyhow!(
                "Timed out inserting reading into QuestDB"
            ))),
        }
    }

    pub async fn get_period_stats(
        &self,
        start_utc: NaiveDateTime,
        end_utc: NaiveDateTime,
    ) -> Result<PeriodStats> {
        let client = Self::connect_fresh(&self.config).await?;
        let sql = format!(
            "SELECT count(*), min(timestamp), max(timestamp), \
             round(avg(active_power_w), 0), round(max(active_power_w), 0), \
             last_not_null(meter_model), {} \
             FROM p1_meter_data WHERE timestamp >= $1 AND timestamp < $2",
            CounterSpan::select_list()
        );
        let row = timeout(QUERY_TIMEOUT, client.query_one(&sql, &[&start_utc, &end_utc]))
            .await
            .context("Timed out querying period stats from QuestDB")?
            .context("Failed to query period stats from QuestDB")?;

        let span = CounterSpan::from_row(&row, 6)?;
        let baseline =
            Self::counters_before(&client, start_utc, span.first_meter.as_deref()).await?;
        let [electricity_consumed, consumed_t1, consumed_t2, electricity_produced, produced_t1, produced_t2, gas_consumed] =
            span.usage(&baseline);

        Ok(PeriodStats {
            total_records: row.try_get::<_, Option<i64>>(0)?.unwrap_or(0),
            period_start: row.try_get(1)?,
            period_end: row.try_get(2)?,
            electricity_consumed,
            consumed_t1,
            consumed_t2,
            electricity_produced,
            produced_t1,
            produced_t2,
            gas_consumed,
            avg_power: finite_or_zero(row.try_get(3)?),
            peak_power: finite_or_zero(row.try_get(4)?),
            meter_model: row
                .try_get::<_, Option<String>>(5)?
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Unknown".to_string()),
            unique_id: span
                .last_meter
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Unknown".to_string()),
        })
    }

    /// Last known register values of `meter` strictly before `before_utc`.
    async fn counters_before(
        client: &Client,
        before_utc: NaiveDateTime,
        meter: Option<&str>,
    ) -> Result<CounterValues> {
        let Some(meter) = meter else {
            return Ok(NO_BASELINE);
        };
        let columns: Vec<String> = COUNTER_COLUMNS
            .iter()
            .map(|c| format!("last_not_null({c})"))
            .collect();
        let sql = format!(
            "SELECT {} FROM p1_meter_data WHERE timestamp < $1 AND unique_id = $2",
            columns.join(", ")
        );
        let row = timeout(QUERY_TIMEOUT, client.query_one(&sql, &[&before_utc, &meter]))
            .await
            .context("Timed out querying readings before the period from QuestDB")?
            .context("Failed to query readings before the period from QuestDB")?;
        read_counters(&row, 0)
    }

    pub async fn get_yearly_monthly_totals(&self, year: i32) -> Result<Vec<MonthlyTotal>> {
        let year_start_utc = amsterdam_midnight_utc(year, 1, 1)?;
        let year_end_utc = amsterdam_midnight_utc(year + 1, 1, 1)?;

        let client = Self::connect_fresh(&self.config).await?;
        let sql = format!(
            "SELECT timestamp, {} \
             FROM p1_meter_data WHERE timestamp >= $1 AND timestamp < $2 \
             SAMPLE BY 1M ALIGN TO CALENDAR TIME ZONE 'Europe/Amsterdam' \
             ORDER BY timestamp ASC",
            CounterSpan::select_list()
        );
        let query_res = timeout(
            QUERY_TIMEOUT,
            client.query(&sql, &[&year_start_utc, &year_end_utc]),
        )
        .await;

        match query_res {
            Ok(Ok(rows)) => {
                let mut totals = Vec::with_capacity(rows.len());
                // Each month starts where the previous one ended, for as long as the meter is the same.
                let mut baseline = NO_BASELINE;
                let mut baseline_meter: Option<String> = None;
                for row in &rows {
                    let span = CounterSpan::from_row(row, 1)?;
                    if totals.is_empty() {
                        baseline = Self::counters_before(
                            &client,
                            year_start_utc,
                            span.first_meter.as_deref(),
                        )
                        .await?;
                    } else if span.first_meter != baseline_meter {
                        baseline = NO_BASELINE;
                    }
                    let [electricity_consumed, consumed_t1, consumed_t2, electricity_produced, _, _, gas_consumed] =
                        span.usage(&baseline);
                    totals.push(MonthlyTotal {
                        timestamp: row.try_get(0)?,
                        electricity_consumed,
                        consumed_t1,
                        consumed_t2,
                        electricity_produced,
                        gas_consumed,
                    });
                    for (base, last) in baseline.iter_mut().zip(span.last) {
                        *base = last.or(*base);
                    }
                    baseline_meter = span.last_meter;
                }
                Ok(totals)
            }
            Ok(Err(e)) => {
                warn!("Error getting yearly monthly totals with SAMPLE BY: {}", e);
                self.get_yearly_monthly_totals_fallback(year).await
            }
            Err(_) => {
                warn!("Timed out getting yearly monthly totals with SAMPLE BY, falling back");
                self.get_yearly_monthly_totals_fallback(year).await
            }
        }
    }

    async fn get_yearly_monthly_totals_fallback(&self, year: i32) -> Result<Vec<MonthlyTotal>> {
        let mut totals = Vec::new();
        for month in 1..=12 {
            let month_start_utc = amsterdam_midnight_utc(year, month, 1)?;
            let month_end_utc = if month == 12 {
                amsterdam_midnight_utc(year + 1, 1, 1)?
            } else {
                amsterdam_midnight_utc(year, month + 1, 1)?
            };
            let stats = self.get_period_stats(month_start_utc, month_end_utc).await?;
            if stats.total_records > 0 {
                totals.push(MonthlyTotal {
                    timestamp: month_start_utc,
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

    /// Streams period graph data with O(1) memory decimation.
    pub async fn stream_period_graph_series(
        &self,
        start_utc: NaiveDateTime,
        end_utc: NaiveDateTime,
    ) -> Result<Option<PeriodGraphSeries>> {
        let client = Self::connect_fresh(&self.config).await?;
        let params: [&(dyn ToSql + Sync); 2] = [&start_utc, &end_utc];
        let stream = timeout(
            QUERY_TIMEOUT,
            client.query_raw(
                r#"
                SELECT timestamp, active_power_w, total_power_import_kwh, total_power_export_kwh
                FROM p1_meter_data
                WHERE timestamp >= $1 AND timestamp < $2
                ORDER BY timestamp ASC
                "#,
                params,
            ),
        )
        .await
        .context("Timed out starting period graph stream")?
        .context("Failed to query period graph data from QuestDB")?;

        let mut acc = PeriodGraphAccumulator::new(
            start_utc.and_utc().timestamp(),
            end_utc.and_utc().timestamp(),
        );

        timeout(STREAM_TIMEOUT, async {
            pin_mut!(stream);
            while let Some(row) = stream
                .try_next()
                .await
                .context("Error reading period graph stream row")?
            {
                let ts: NaiveDateTime = row.try_get(0)?;
                let active: Option<f64> = clean_opt_f64(row.try_get(1)?);
                let import_kwh: Option<f64> = clean_opt_f64(row.try_get(2)?);
                let export_kwh: Option<f64> = clean_opt_f64(row.try_get(3)?);
                acc.push(ts.and_utc().timestamp(), active, import_kwh, export_kwh);
            }
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("Timed out streaming period graph data from QuestDB")??;

        Ok(acc.finish())
    }

    /// Streams full period rows row-by-row to a callback without buffering all rows in memory.
    pub async fn stream_period_rows<F>(
        &self,
        start_utc: NaiveDateTime,
        end_utc: NaiveDateTime,
        mut on_row: F,
    ) -> Result<usize>
    where
        F: FnMut(MeterRecord) -> Result<()>,
    {
        let client = Self::connect_fresh(&self.config).await?;
        let sql = format!(
            "{} WHERE timestamp >= $1 AND timestamp < $2 ORDER BY timestamp ASC",
            SELECT_ALL_COLS
        );
        let params: [&(dyn ToSql + Sync); 2] = [&start_utc, &end_utc];
        let stream = timeout(QUERY_TIMEOUT, client.query_raw(&sql, params))
            .await
            .context("Timed out starting period rows stream")?
            .context("Failed to query period rows from QuestDB")?;

        let mut count = 0usize;
        timeout(STREAM_TIMEOUT, async {
            pin_mut!(stream);
            while let Some(row) = stream
                .try_next()
                .await
                .context("Error reading period row from QuestDB")?
            {
                let rec = row_to_record(&row)?;
                on_row(rec)?;
                count += 1;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("Timed out streaming period rows from QuestDB")??;

        Ok(count)
    }

    /// Streams the last 7 days of rows row-by-row for weekly CSV export.
    pub async fn stream_last_7_days_rows<F>(&self, mut on_row: F) -> Result<usize>
    where
        F: FnMut(MeterRecord) -> Result<()>,
    {
        let client = Self::connect_fresh(&self.config).await?;
        let sql = format!(
            "{} WHERE timestamp > dateadd('d', -7, now()) ORDER BY timestamp ASC",
            SELECT_ALL_COLS
        );
        let empty: [&(dyn ToSql + Sync); 0] = [];
        let stream = timeout(QUERY_TIMEOUT, client.query_raw(&sql, empty))
            .await
            .context("Timed out starting weekly rows stream")?
            .context("Failed to query weekly rows from QuestDB")?;

        let mut count = 0usize;
        timeout(STREAM_TIMEOUT, async {
            pin_mut!(stream);
            while let Some(row) = stream
                .try_next()
                .await
                .context("Error reading weekly row from QuestDB")?
            {
                let rec = row_to_record(&row)?;
                on_row(rec)?;
                count += 1;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("Timed out streaming weekly rows from QuestDB")??;

        Ok(count)
    }

    pub async fn checkpoint_create(&self) -> Result<()> {
        let client = Self::connect_fresh(&self.config).await?;
        timeout(QUERY_TIMEOUT, client.batch_execute("CHECKPOINT CREATE;"))
            .await
            .context("Timed out executing CHECKPOINT CREATE")?
            .context("CHECKPOINT CREATE failed")?;
        Ok(())
    }

    pub async fn checkpoint_release(&self) -> Result<()> {
        let client = Self::connect_fresh(&self.config).await?;
        timeout(QUERY_TIMEOUT, client.batch_execute("CHECKPOINT RELEASE;"))
            .await
            .context("Timed out executing CHECKPOINT RELEASE")?
            .context("CHECKPOINT RELEASE failed")?;
        Ok(())
    }
}

enum InsertError {
    UndefinedTable,
    Other(anyhow::Error),
}

impl InsertError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            InsertError::UndefinedTable => anyhow::anyhow!("Table p1_meter_data does not exist"),
            InsertError::Other(e) => e,
        }
    }
}

fn row_to_record(row: &Row) -> Result<MeterRecord> {
    Ok(MeterRecord {
        timestamp: row.try_get(0)?,
        total_power_import_kwh: clean_opt_f64(row.try_get(1)?),
        total_power_import_t1_kwh: clean_opt_f64(row.try_get(2)?),
        total_power_import_t2_kwh: clean_opt_f64(row.try_get(3)?),
        total_power_export_kwh: clean_opt_f64(row.try_get(4)?),
        total_power_export_t1_kwh: clean_opt_f64(row.try_get(5)?),
        total_power_export_t2_kwh: clean_opt_f64(row.try_get(6)?),
        active_power_w: clean_opt_f64(row.try_get(7)?),
        active_power_l1_w: clean_opt_f64(row.try_get(8)?),
        active_power_l2_w: clean_opt_f64(row.try_get(9)?),
        active_power_l3_w: clean_opt_f64(row.try_get(10)?),
        total_gas_m3: clean_opt_f64(row.try_get(11)?),
        gas_timestamp: row.try_get(12)?,
        meter_model: row.try_get::<_, Option<String>>(13)?.unwrap_or_default(),
        unique_id: row.try_get::<_, Option<String>>(14)?.unwrap_or_default(),
    })
}

fn clean_opt_f64(v: Option<f64>) -> Option<f64> {
    v.filter(|n| n.is_finite())
}

fn finite_or_zero(v: Option<f64>) -> f64 {
    clean_opt_f64(v).unwrap_or(0.0)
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
