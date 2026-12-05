use anyhow::{Context, Result};
use reqwest::Client;
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct P1Reading {
    #[serde(default)]
    pub total_power_import_kwh: Option<f64>,
    #[serde(default)]
    pub total_power_import_t1_kwh: Option<f64>,
    #[serde(default)]
    pub total_power_import_t2_kwh: Option<f64>,
    #[serde(default)]
    pub total_power_export_kwh: Option<f64>,
    #[serde(default)]
    pub total_power_export_t1_kwh: Option<f64>,
    #[serde(default)]
    pub total_power_export_t2_kwh: Option<f64>,
    #[serde(default)]
    pub active_power_w: Option<f64>,
    #[serde(default)]
    pub active_power_l1_w: Option<f64>,
    #[serde(default)]
    pub active_power_l2_w: Option<f64>,
    #[serde(default)]
    pub active_power_l3_w: Option<f64>,
    #[serde(default)]
    pub total_gas_m3: Option<f64>,
    #[serde(default)]
    pub gas_timestamp: Option<i64>,
    #[serde(default)]
    pub meter_model: Option<String>,
    #[serde(default)]
    pub unique_id: Option<String>,
}

#[derive(Clone)]
pub struct P1ApiClient {
    http: Client,
    api_url: String,
}

impl P1ApiClient {
    pub fn new(api_url: impl Into<String>) -> Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .context("Failed to build HTTP client")?;
        Ok(Self {
            http,
            api_url: api_url.into(),
        })
    }

    pub async fn fetch(&self) -> Result<P1Reading> {
        let resp = self
            .http
            .get(&self.api_url)
            .send()
            .await
            .with_context(|| format!("Failed to fetch from P1 API ({})", self.api_url))?
            .error_for_status()
            .with_context(|| format!("P1 API returned error status ({})", self.api_url))?;

        let reading = resp
            .json::<P1Reading>()
            .await
            .context("Failed to parse P1 API JSON response")?;
        Ok(reading)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_homewizard_json() {
        let json = r#"{
            "wifi_ssid": "Zonder draadje",
            "wifi_strength": 88,
            "smr_version": 50,
            "meter_model": "ISKRA 2M550E-1012",
            "unique_id": "4530303433303036383838303037353137",
            "active_tariff": 1,
            "total_power_import_kwh": 17832.843,
            "total_power_import_t1_kwh": 8271.858,
            "total_power_import_t2_kwh": 9560.985,
            "total_power_export_kwh": 10370.275,
            "total_power_export_t1_kwh": 3206.371,
            "total_power_export_t2_kwh": 7163.904,
            "active_power_w": 1187,
            "active_power_l1_w": 1191,
            "total_gas_m3": 5557.829,
            "gas_timestamp": 261205214459
        }"#;

        let reading: P1Reading = serde_json::from_str(json).unwrap();
        assert_eq!(reading.meter_model.as_deref(), Some("ISKRA 2M550E-1012"));
        assert_eq!(reading.active_power_w, Some(1187.0));
        assert_eq!(reading.active_power_l2_w, None);
        assert_eq!(reading.gas_timestamp, Some(261205214459));
    }

    #[test]
    fn parses_null_gas_fields() {
        let json = r#"{
            "active_power_w": -340,
            "total_gas_m3": null,
            "gas_timestamp": null
        }"#;
        let reading: P1Reading = serde_json::from_str(json).unwrap();
        assert_eq!(reading.active_power_w, Some(-340.0));
        assert_eq!(reading.total_gas_m3, None);
        assert_eq!(reading.gas_timestamp, None);
    }
}
