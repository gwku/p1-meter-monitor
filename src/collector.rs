use crate::config::AppConfig;
use crate::db::{MeterRecord, QuestDbClient};
use crate::p1_api::{P1ApiClient, P1Reading};
use anyhow::Result;
use chrono::Utc;
use std::time::Instant;
use tracing::{error, info, warn};

pub struct P1Collector {
    api: P1ApiClient,
    db: QuestDbClient,
}

impl P1Collector {
    pub fn new(config: &AppConfig) -> Result<Self> {
        let api = P1ApiClient::new(config.p1_api_url.clone())?;
        let db = QuestDbClient::new(config.questdb.clone());
        Ok(Self { api, db })
    }

    pub async fn init_database(&mut self) {
        if let Err(e) = self.db.init_database().await {
            warn!("Cannot initialize database yet: {:#}", e);
        }
    }

    pub async fn collect(&mut self) -> Result<()> {
        let started = Instant::now();
        let data = match self.api.fetch().await {
            Ok(d) => d,
            Err(e) => {
                error!("✗ Failed to fetch from P1 API: {:#}", e);
                return Err(e);
            }
        };

        let record = reading_to_record(&data);

        if let Err(e) = self.db.insert_record(&record).await {
            error!("✗ Collection failed: {:#}", e);
            return Err(e);
        }

        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        info!(
            "✓ Data stored | Power: {:.0}W | Import: {:.3} kWh | Gas: {:.3} m³ ({:.1}ms)",
            record.active_power_w,
            record.total_power_import_kwh,
            record.total_gas_m3,
            elapsed_ms
        );
        Ok(())
    }
}

pub fn reading_to_record(data: &P1Reading) -> MeterRecord {
    MeterRecord {
        timestamp: Utc::now().naive_utc(),
        total_power_import_kwh: data.total_power_import_kwh.unwrap_or(0.0),
        total_power_import_t1_kwh: data.total_power_import_t1_kwh.unwrap_or(0.0),
        total_power_import_t2_kwh: data.total_power_import_t2_kwh.unwrap_or(0.0),
        total_power_export_kwh: data.total_power_export_kwh.unwrap_or(0.0),
        total_power_export_t1_kwh: data.total_power_export_t1_kwh.unwrap_or(0.0),
        total_power_export_t2_kwh: data.total_power_export_t2_kwh.unwrap_or(0.0),
        active_power_w: data.active_power_w.unwrap_or(0.0),
        active_power_l1_w: data.active_power_l1_w.unwrap_or(0.0),
        active_power_l2_w: data.active_power_l2_w.unwrap_or(0.0),
        active_power_l3_w: data.active_power_l3_w.unwrap_or(0.0),
        total_gas_m3: data.total_gas_m3.unwrap_or(0.0),
        gas_timestamp: data.gas_timestamp.unwrap_or(0),
        meter_model: data
            .meter_model
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Unknown".to_string()),
        unique_id: data
            .unique_id
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Unknown".to_string()),
    }
}
