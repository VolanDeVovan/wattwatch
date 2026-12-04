//! What the daemon serves: the JSON on the socket, in `status --json` and
//! `watch`, and (per device) on the republish topic.
//!
//! This is a contract with outside consumers (the bar widget, scripts). Field
//! names and their order are part of it; additions are fine, anything else
//! needs a new [`VERSION`].

use std::collections::BTreeMap;

use serde::Serialize;

use crate::device::Fields;

pub const VERSION: u32 = 1;

#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub version: u32,
    pub devices: Vec<DeviceSnapshot>,
}

impl Snapshot {
    pub fn new(devices: Vec<DeviceSnapshot>) -> Self {
        Self { version: VERSION, devices }
    }
}

#[derive(Debug, Serialize)]
pub struct DeviceSnapshot {
    pub name: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub serial: String,
    pub model: Option<String>,
    pub online: bool,
    /// Unix time of the last message, seconds.
    pub last_seen: Option<u64>,
    pub summary: Summary,
    pub fields: Fields,
    pub unknown: Fields,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChargeState {
    Idle,
    Charging,
    Discharging,
}

/// The fields most consumers want, normalised across models and device kinds.
/// Anything the device did not report is `null`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Summary {
    /// State of charge, %.
    pub soc: Option<f64>,
    /// State of health, %.
    pub soh: Option<f64>,
    pub input_w: Option<f64>,
    pub output_w: Option<f64>,
    /// Power into (+) or out of (−) the battery, as the device reports it.
    pub battery_w: Option<f64>,
    pub ac_in_v: Option<f64>,
    /// Whether mains is present on the AC input.
    pub grid: Option<bool>,
    pub state: Option<ChargeState>,
    /// Only while charging.
    pub charge_remaining_min: Option<f64>,
    /// Only while discharging.
    pub discharge_remaining_min: Option<f64>,
    pub charge_limit: Option<f64>,
    pub discharge_limit: Option<f64>,
    pub cell_temp_min: Option<f64>,
    pub cell_temp_max: Option<f64>,
    /// Per-port power in W, all positive.
    pub ports: BTreeMap<&'static str, f64>,
}
