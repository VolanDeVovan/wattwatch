//! A configured device, whatever its kind: the state every kind shares, plus
//! a [`Driver`] for what differs.
//!
//! Adding a kind: a variant in [`config::DeviceKind`], a module with a
//! `Driver`, and an arm in [`driver`].

use std::collections::BTreeMap;

use anyhow::Result;
use serde_json::Value;

use crate::config::{self, DeviceKind};
use crate::ecoflow;
use crate::snapshot::{DeviceSnapshot, Summary};

/// Values by name, in a stable order.
pub type Fields = BTreeMap<String, Value>;

/// What a device has reported so far. Devices send partial updates, so this
/// accumulates: an update replaces only the fields it carries.
#[derive(Debug, Default, Clone)]
pub struct Telemetry {
    /// Everything the driver could name.
    pub fields: Fields,
    /// What it could not; the keys are the driver's own.
    pub unknown: Fields,
}

/// What the daemon needs to know about a kind of device.
pub trait Driver {
    /// The config's `type`, repeated in snapshots.
    fn kind(&self) -> &'static str;
    /// Identifies the physical device; saved state is keyed by it.
    fn serial(&self) -> &str;
    fn model(&self) -> Option<&str>;
    /// MQTT topic filter covering everything the device publishes.
    fn topic_filter(&self) -> &str;
    /// Decodes one MQTT payload into `telemetry`.
    fn ingest(&self, payload: &[u8], telemetry: &mut Telemetry) -> Result<()>;
    /// The normalised view of `fields`; interpretation belongs here, not in `ingest`.
    fn summary(&self, fields: &Fields) -> Summary;
}

fn driver(kind: &DeviceKind) -> Box<dyn Driver> {
    match kind {
        DeviceKind::Ecoflow { serial, model } => Box::new(ecoflow::Station::new(serial, model.as_deref())),
    }
}

pub struct Device {
    name: String,
    label: String,
    driver: Box<dyn Driver>,
    pub telemetry: Telemetry,
    /// Unix time of the last message, seconds.
    pub last_seen: Option<u64>,
}

impl Device {
    pub fn from_config(config: &config::Device) -> Self {
        Self {
            name: config.name.clone(),
            label: config.label.clone().unwrap_or_else(|| config.name.clone()),
            driver: driver(&config.kind),
            telemetry: Telemetry::default(),
            last_seen: None,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn serial(&self) -> &str {
        self.driver.serial()
    }

    pub fn topic_filter(&self) -> &str {
        self.driver.topic_filter()
    }

    /// Feeds one MQTT payload received at `now`. A payload that does not
    /// decode does not count as a sign of life.
    pub fn ingest(&mut self, payload: &[u8], now: u64) -> Result<()> {
        self.driver.ingest(payload, &mut self.telemetry)?;
        self.last_seen = Some(now);
        Ok(())
    }

    /// The device as of `now`; it is offline once silent for more than
    /// `stale_after` seconds.
    pub fn snapshot(&self, now: u64, stale_after: u64) -> DeviceSnapshot {
        DeviceSnapshot {
            name: self.name.clone(),
            label: self.label.clone(),
            kind: self.driver.kind(),
            serial: self.driver.serial().to_owned(),
            model: self.driver.model().map(str::to_owned),
            online: self.last_seen.is_some_and(|t| now.saturating_sub(t) <= stale_after),
            last_seen: self.last_seen,
            summary: self.driver.summary(&self.telemetry.fields),
            fields: self.telemetry.fields.clone(),
            unknown: self.telemetry.unknown.clone(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;

    use super::*;

    pub(crate) fn ecoflow(name: &str, label: Option<&str>, serial: &str) -> Device {
        Device::from_config(&config::Device {
            name: name.into(),
            label: label.map(str::to_owned),
            kind: DeviceKind::Ecoflow { serial: serial.into(), model: None },
        })
    }

    /// The snapshot is a contract with the bar widget: names, order and
    /// number formatting must not move.
    #[test]
    fn snapshot_json_is_stable() {
        let mut d = ecoflow("pc", Some("PC"), "MR51ZES5PG860000");
        for (name, value) in [
            ("cms_batt_soc", json!(98.9)),
            ("cms_batt_soh", json!(100.0)),
            ("pow_in_sum_w", json!(296.0)),
            ("pow_out_sum_w", json!(297.0)),
            ("pow_get_bms", json!(-19.0)),
            ("plug_in_info_ac_in_vol", json!(219.27)),
            ("cms_chg_dsg_state", json!(1)),
            ("cms_chg_rem_time", json!(5939)),
            ("cms_dsg_rem_time", json!(460)),
            ("cms_max_chg_soc", json!(100)),
            ("cms_min_dsg_soc", json!(20)),
            ("bms_min_cell_temp", json!(27)),
            ("bms_max_cell_temp", json!(29)),
            ("pow_get_ac_in", json!(296.0)),
            ("pow_get_ac_hv_out", json!(-297.0)),
        ] {
            d.telemetry.fields.insert(name.into(), value);
        }
        d.telemetry.unknown.insert("32/2".into(), json!(14));
        d.last_seen = Some(1_796_400_000);

        let expected = concat!(
            r#"{"name":"pc","label":"PC","type":"ecoflow","serial":"MR51ZES5PG860000","model":"DELTA Pro 3","#,
            r#""online":true,"last_seen":1796400000,"#,
            r#""summary":{"soc":98.9,"soh":100.0,"input_w":296.0,"output_w":297.0,"battery_w":-19.0,"ac_in_v":219.27,"#,
            r#""grid":true,"state":"discharging","charge_remaining_min":null,"discharge_remaining_min":460.0,"#,
            r#""charge_limit":100.0,"discharge_limit":20.0,"cell_temp_min":27.0,"cell_temp_max":29.0,"#,
            r#""ports":{"ac_in":296.0,"ac_out_hv":297.0}},"#,
            r#""fields":{"bms_max_cell_temp":29,"bms_min_cell_temp":27,"cms_batt_soc":98.9,"cms_batt_soh":100.0,"#,
            r#""cms_chg_dsg_state":1,"cms_chg_rem_time":5939,"cms_dsg_rem_time":460,"cms_max_chg_soc":100,"#,
            r#""cms_min_dsg_soc":20,"plug_in_info_ac_in_vol":219.27,"pow_get_ac_hv_out":-297.0,"pow_get_ac_in":296.0,"#,
            r#""pow_get_bms":-19.0,"pow_in_sum_w":296.0,"pow_out_sum_w":297.0},"#,
            r#""unknown":{"32/2":14}}"#,
        );
        assert_eq!(serde_json::to_string(&d.snapshot(1_796_400_010, 60)).unwrap(), expected);
    }

    #[test]
    fn a_device_that_never_spoke_is_offline_and_empty() {
        let d = ecoflow("shed", None, "ZZZZ");
        let expected = concat!(
            r#"{"name":"shed","label":"shed","type":"ecoflow","serial":"ZZZZ","model":null,"online":false,"last_seen":null,"#,
            r#""summary":{"soc":null,"soh":null,"input_w":null,"output_w":null,"battery_w":null,"ac_in_v":null,"grid":null,"#,
            r#""state":null,"charge_remaining_min":null,"discharge_remaining_min":null,"charge_limit":null,"#,
            r#""discharge_limit":null,"cell_temp_min":null,"cell_temp_max":null,"ports":{}},"fields":{},"unknown":{}}"#,
        );
        assert_eq!(serde_json::to_string(&d.snapshot(100, 60)).unwrap(), expected);
    }

    #[test]
    fn goes_offline_once_silent_for_longer_than_allowed() {
        let mut d = ecoflow("pc", None, "MR51");
        d.last_seen = Some(1000);
        assert!(d.snapshot(1060, 60).online);
        assert!(!d.snapshot(1061, 60).online);
        // A clock that stepped back does not take the device offline.
        assert!(d.snapshot(900, 60).online);
    }

    #[test]
    fn only_a_decodable_payload_is_a_sign_of_life() {
        let mut d = ecoflow("pc", None, "MR51");
        assert!(d.ingest(&[0x0a, 0x05, 0x01], 1000).is_err());
        assert_eq!(d.last_seen, None);
        // Decodable, though nothing in it is recognised.
        d.ingest(&[], 1000).unwrap();
        assert_eq!(d.last_seen, Some(1000));
    }
}
