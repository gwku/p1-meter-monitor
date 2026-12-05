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
        let power_str = record
            .active_power_w
            .map(|v| format!("{:.0}W", v))
            .unwrap_or_else(|| "N/A".to_string());
        let import_str = record
            .total_power_import_kwh
            .map(|v| format!("{:.3} kWh", v))
            .unwrap_or_else(|| "N/A".to_string());
        let gas_str = record
            .total_gas_m3
            .map(|v| format!("{:.3} m³", v))
            .unwrap_or_else(|| "N/A".to_string());

        info!(
            "✓ Data stored | Power: {} | Import: {} | Gas: {} ({:.1}ms)",
            power_str, import_str, gas_str, elapsed_ms
        );
        Ok(())
    }
}

pub fn reading_to_record(data: &P1Reading) -> MeterRecord {
    MeterRecord {
        timestamp: Utc::now().naive_utc(),
        total_power_import_kwh: data.total_power_import_kwh.filter(|v| v.is_finite()),
        total_power_import_t1_kwh: data.total_power_import_t1_kwh.filter(|v| v.is_finite()),
        total_power_import_t2_kwh: data.total_power_import_t2_kwh.filter(|v| v.is_finite()),
        total_power_export_kwh: data.total_power_export_kwh.filter(|v| v.is_finite()),
        total_power_export_t1_kwh: data.total_power_export_t1_kwh.filter(|v| v.is_finite()),
        total_power_export_t2_kwh: data.total_power_export_t2_kwh.filter(|v| v.is_finite()),
        active_power_w: data.active_power_w.filter(|v| v.is_finite()),
        active_power_l1_w: data.active_power_l1_w.filter(|v| v.is_finite()),
        active_power_l2_w: data.active_power_l2_w.filter(|v| v.is_finite()),
        active_power_l3_w: data.active_power_l3_w.filter(|v| v.is_finite()),
        total_gas_m3: data.total_gas_m3.filter(|v| v.is_finite()),
        gas_timestamp: data.gas_timestamp,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_null_meter_fields_instead_of_zeroing() {
        let reading = P1Reading {
            active_power_w: Some(420.0),
            total_power_import_kwh: None,
            total_gas_m3: None,
            gas_timestamp: None,
            ..Default::default()
        };
        let rec = reading_to_record(&reading);
        assert_eq!(rec.active_power_w, Some(420.0));
        assert_eq!(rec.total_power_import_kwh, None);
        assert_eq!(rec.total_gas_m3, None);
        assert_eq!(rec.gas_timestamp, None);
        assert_eq!(rec.meter_model, "Unknown");
    }
}
