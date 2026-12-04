//! EcoFlow power stations as they talk to their cloud broker.
//!
//! A station publishes to `/sys/<product>/<serial>/thing/property/post` (and a
//! few sibling topics). Third-generation stations (DELTA Pro 3, DELTA 3,
//! RIVER 3) send protobuf: a list of headers, each carrying `pdata` plus the
//! command it answers. `pdata` is XORed with the low byte of the header's
//! sequence number when `enc_type` is 1.

mod gen3_fields;

use std::collections::BTreeMap;

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

use crate::proto::{self, Wire};

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    F32,
    U32,
    I32,
    Str,
    /// Nested messages: not decoded.
    Skip,
}

/// Telemetry a station has reported so far, by protobuf field name. Partial
/// uploads update only the fields they carry.
#[derive(Debug, Default, Clone)]
pub struct Telemetry {
    pub fields: BTreeMap<String, Value>,
    /// Fields of known commands that are missing from our tables, as
    /// `"<cmd_func>/<cmd_id>#<field>"`, and commands we have no table for.
    pub unknown: BTreeMap<String, Value>,
}

fn table(cmd_func: u64, cmd_id: u64) -> Option<&'static [(u32, &'static str, Kind)]> {
    match (cmd_func, cmd_id) {
        (254, 21) => Some(gen3_fields::DISPLAY),
        (254, 22) => Some(gen3_fields::RUNTIME),
        _ => None,
    }
}

fn round(v: f32) -> Value {
    // f32 -> f64 widening shows noise digits (215.86 -> 215.86000061035156).
    let v = f64::from(v);
    json!((v * 100.0).round() / 100.0)
}

fn decode_value(kind: Kind, wire: &Wire) -> Option<Value> {
    match (kind, wire) {
        (Kind::F32, Wire::Fixed32(b)) => Some(round(f32::from_le_bytes(*b))),
        (Kind::U32, Wire::Varint(v)) => Some(json!(v)),
        (Kind::I32, Wire::Varint(v)) => Some(json!(*v as i64)),
        (Kind::Str, Wire::Bytes(b)) => Some(json!(String::from_utf8_lossy(b))),
        _ => None,
    }
}

fn raw_value(wire: &Wire) -> Value {
    match wire {
        Wire::Varint(v) => json!(v),
        Wire::Fixed32(b) => round(f32::from_le_bytes(*b)),
        Wire::Fixed64(b) => json!(f64::from_le_bytes(*b)),
        Wire::Bytes(b) => json!(b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
    }
}

impl Telemetry {
    /// Feeds one MQTT payload. Returns whether anything was recognised.
    pub fn ingest(&mut self, payload: &[u8]) -> Result<bool> {
        let mut known = false;
        for (num, header) in proto::fields(payload)? {
            let (1, Wire::Bytes(header)) = (num, header) else { continue };
            let mut pdata: &[u8] = &[];
            let (mut enc, mut seq, mut func, mut id) = (0, 0, 0, 0);
            for (f, v) in proto::fields(header)? {
                match (f, v) {
                    (1, Wire::Bytes(b)) => pdata = b,
                    (6, v) => enc = v.as_u64().unwrap_or(0),
                    (8, v) => func = v.as_u64().unwrap_or(0),
                    (9, v) => id = v.as_u64().unwrap_or(0),
                    (14, v) => seq = v.as_u64().unwrap_or(0),
                    _ => {}
                }
            }
            let plain: Vec<u8> = if enc == 1 { pdata.iter().map(|b| b ^ (seq as u8)).collect() } else { pdata.to_vec() };
            let Some(table) = table(func, id) else {
                let count = self.unknown.entry(format!("{func}/{id}")).or_insert(json!(0));
                *count = json!(count.as_u64().unwrap_or(0) + 1);
                continue;
            };
            known = true;
            for (field, wire) in proto::fields(&plain)? {
                match table.iter().find(|(n, _, _)| *n == field) {
                    Some((_, name, kind)) => {
                        if let Some(value) = decode_value(*kind, &wire) {
                            self.fields.insert((*name).to_owned(), value);
                        }
                    }
                    None => {
                        self.unknown.insert(format!("{func}/{id}#{field}"), raw_value(&wire));
                    }
                }
            }
        }
        Ok(known)
    }

    fn f(&self, name: &str) -> Option<f64> {
        self.fields.get(name).and_then(Value::as_f64)
    }

    pub fn summary(&self) -> Summary {
        let state = match self.f("cms_chg_dsg_state").map(|v| v as u64) {
            Some(0) => Some(ChargeState::Idle),
            Some(1) => Some(ChargeState::Discharging),
            Some(2) => Some(ChargeState::Charging),
            _ => None,
        };
        let ac_in_v = self.f("plug_in_info_ac_in_vol");
        let ac_in_w = self.f("pow_get_ac_in");
        // Mains voltage first: the DELTA Pro 3 reports plug_in_info_ac_in_flag 0
        // while running on mains, so the flag is only a last resort.
        let grid = match (ac_in_v, ac_in_w, self.f("plug_in_info_ac_in_flag")) {
            (Some(v), _, _) => Some(v > 80.0),
            (None, Some(w), _) => Some(w > 1.0),
            (None, None, Some(flag)) => Some(flag != 0.0),
            _ => None,
        };
        // Output powers are reported negative.
        let port = |name: &str| self.f(name).map(f64::abs);
        let mut ports = BTreeMap::new();
        for (key, field) in [
            ("ac_in", "pow_get_ac_in"),
            ("ac_out_hv", "pow_get_ac_hv_out"),
            ("ac_out_lv", "pow_get_ac_lv_out"),
            ("solar_hv", "pow_get_pv_h"),
            ("solar_lv", "pow_get_pv_l"),
            ("dc_12v", "pow_get_12v"),
            ("dc_24v", "pow_get_24v"),
            ("usb_a1", "pow_get_qcusb1"),
            ("usb_a2", "pow_get_qcusb2"),
            ("usb_c1", "pow_get_typec1"),
            ("usb_c2", "pow_get_typec2"),
            ("extra_battery_1", "pow_get_4p8_1"),
            ("extra_battery_2", "pow_get_4p8_2"),
        ] {
            if let Some(w) = port(field) {
                ports.insert(key, w);
            }
        }
        Summary {
            soc: self.f("cms_batt_soc").or(self.f("bms_batt_soc")),
            soh: self.f("cms_batt_soh").or(self.f("bms_batt_soh")),
            input_w: self.f("pow_in_sum_w"),
            output_w: self.f("pow_out_sum_w"),
            battery_w: self.f("pow_get_bms"),
            ac_in_v,
            grid,
            state,
            charge_remaining_min: self.f("cms_chg_rem_time").filter(|_| state == Some(ChargeState::Charging)),
            discharge_remaining_min: self.f("cms_dsg_rem_time").filter(|_| state == Some(ChargeState::Discharging)),
            charge_limit: self.f("cms_max_chg_soc"),
            discharge_limit: self.f("cms_min_dsg_soc"),
            cell_temp_min: self.f("bms_min_cell_temp"),
            cell_temp_max: self.f("bms_max_cell_temp"),
            ports,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChargeState {
    Idle,
    Charging,
    Discharging,
}

/// The fields most consumers want, normalised across models. Anything the
/// station did not report is `null`.
#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    /// State of charge, %.
    pub soc: Option<f64>,
    /// State of health, %.
    pub soh: Option<f64>,
    pub input_w: Option<f64>,
    pub output_w: Option<f64>,
    /// Power into (+) or out of (−) the battery, as the station reports it.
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

/// Model name from the serial number's prefix, where we know it.
pub fn model(serial: &str) -> Option<&'static str> {
    // Third-generation power stations, from rabits/ha-ef-ble's device table.
    const PREFIXES: &[(&str, &str)] = &[
        ("MR51", "DELTA Pro 3"),
        ("MR53", "DELTA Pro 3E"),
        ("P231", "DELTA 3"),
        ("P351", "DELTA 3 Plus"),
        ("D3N1", "DELTA 3 Max"),
        ("D3M1", "DELTA 3 Max Plus"),
        ("D751", "DELTA 3 Ultra"),
        ("D511", "DELTA 3 Ultra Plus"),
        ("PR11", "DELTA 3 1000 Air"),
        ("PR12", "DELTA 3 1000 Air"),
        ("PR21", "DELTA 3 2000 Air"),
        ("R631", "RIVER 3 Plus"),
        ("R634", "RIVER 3 Plus"),
        ("R635", "RIVER 3 Plus Wireless"),
        ("R651", "RIVER 3"),
        ("R653", "RIVER 3"),
        ("R654", "RIVER 3 UPS"),
        ("R655", "RIVER 3 UPS"),
    ];
    PREFIXES.iter().find(|(p, _)| serial.starts_with(p)).map(|(_, m)| *m)
}

/// MQTT topic filter covering everything a station publishes.
pub fn topic_filter(serial: &str) -> String {
    format!("/sys/+/{serial}/#")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }

    fn field_bytes(num: u32, b: &[u8], out: &mut Vec<u8>) {
        varint(u64::from(num) << 3 | 2, out);
        varint(b.len() as u64, out);
        out.extend_from_slice(b);
    }

    fn field_varint(num: u32, v: u64, out: &mut Vec<u8>) {
        varint(u64::from(num) << 3, out);
        varint(v, out);
    }

    fn field_f32(num: u32, v: f32, out: &mut Vec<u8>) {
        varint(u64::from(num) << 3 | 5, out);
        out.extend_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn grid_follows_voltage_not_the_flag() {
        let mut t = Telemetry::default();
        t.fields.insert("plug_in_info_ac_in_flag".into(), json!(0));
        t.fields.insert("pow_get_ac_in".into(), json!(574.0));
        assert_eq!(t.summary().grid, Some(true));
        t.fields.insert("plug_in_info_ac_in_vol".into(), json!(0.0));
        assert_eq!(t.summary().grid, Some(false));
    }

    #[test]
    fn decodes_encrypted_display_upload() {
        let mut pdata = Vec::new();
        field_f32(3, 350.0, &mut pdata); // pow_in_sum_w
        field_f32(262, 99.18, &mut pdata); // cms_batt_soc
        field_varint(282, 2, &mut pdata); // cms_chg_dsg_state = charging
        field_varint(269, 165, &mut pdata); // cms_chg_rem_time
        field_f32(55, -349.0, &mut pdata); // pow_get_ac_hv_out
        let seq = 0x0083_e56b_u64;
        let enc: Vec<u8> = pdata.iter().map(|b| b ^ seq as u8).collect();

        let mut header = Vec::new();
        field_bytes(1, &enc, &mut header);
        field_varint(6, 1, &mut header);
        field_varint(8, 254, &mut header);
        field_varint(9, 21, &mut header);
        field_varint(14, seq, &mut header);
        let mut msg = Vec::new();
        field_bytes(1, &header, &mut msg);

        let mut t = Telemetry::default();
        assert!(t.ingest(&msg).unwrap());
        let s = t.summary();
        assert_eq!(s.input_w, Some(350.0));
        assert_eq!(s.soc, Some(99.18));
        assert_eq!(s.state, Some(ChargeState::Charging));
        assert_eq!(s.charge_remaining_min, Some(165.0));
        assert_eq!(s.ports.get("ac_out_hv"), Some(&349.0));
    }
}
