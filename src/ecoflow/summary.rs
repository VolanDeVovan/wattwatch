//! What the decoded fields mean: the normalised summary of a station.

use serde_json::Value;

use crate::device::Fields;
use crate::snapshot::{ChargeState, Summary};

/// Summary port -> the field holding its power.
const PORTS: &[(&str, &str)] = &[
    ("ac_in", "pow_get_ac_in"),
    // RIVER 3 has one AC output and one solar input; the DELTA Pro 3 splits both.
    ("ac_out", "pow_get_ac_out"),
    ("ac_out_hv", "pow_get_ac_hv_out"),
    ("ac_out_lv", "pow_get_ac_lv_out"),
    ("ac_out_tt30", "pow_get_ac_lv_tt30_out"),
    ("solar", "pow_get_pv"),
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
    // The DELTA Pro 3's Power In/Out port (smart generator, home panel).
    ("power_io", "pow_get_5p8"),
];

pub fn summarise(fields: &Fields) -> Summary {
    let num = |name: &str| fields.get(name).and_then(Value::as_f64);
    let state = match num("cms_chg_dsg_state").map(|v| v as u64) {
        Some(0) => Some(ChargeState::Idle),
        Some(1) => Some(ChargeState::Discharging),
        Some(2) => Some(ChargeState::Charging),
        _ => None,
    };
    let ac_in_v = num("plug_in_info_ac_in_vol");
    // Mains voltage first: the DELTA Pro 3 reports plug_in_info_ac_in_flag 0
    // while running on mains, so the flag is only a last resort.
    let grid = match (ac_in_v, num("pow_get_ac_in"), num("plug_in_info_ac_in_flag")) {
        (Some(v), _, _) => Some(v > 80.0),
        (None, Some(w), _) => Some(w > 1.0),
        (None, None, Some(flag)) => Some(flag != 0.0),
        (None, None, None) => None,
    };
    Summary {
        soc: num("cms_batt_soc").or(num("bms_batt_soc")),
        soh: num("cms_batt_soh").or(num("bms_batt_soh")),
        input_w: num("pow_in_sum_w"),
        output_w: num("pow_out_sum_w"),
        battery_w: num("pow_get_bms"),
        ac_in_v,
        grid,
        state,
        charge_remaining_min: num("cms_chg_rem_time").filter(|_| state == Some(ChargeState::Charging)),
        discharge_remaining_min: num("cms_dsg_rem_time").filter(|_| state == Some(ChargeState::Discharging)),
        charge_limit: num("cms_max_chg_soc"),
        discharge_limit: num("cms_min_dsg_soc"),
        cell_temp_min: num("bms_min_cell_temp"),
        cell_temp_max: num("bms_max_cell_temp"),
        // Output powers are reported negative.
        ports: PORTS.iter().filter_map(|(port, field)| Some((*port, num(field)?.abs()))).collect(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn fields(pairs: &[(&str, Value)]) -> Fields {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect()
    }

    #[test]
    fn nothing_reported_is_all_null() {
        assert_eq!(summarise(&Fields::new()), Summary::default());
    }

    #[test]
    fn grid_follows_voltage_not_the_flag() {
        let mut f = fields(&[("plug_in_info_ac_in_flag", json!(0)), ("pow_get_ac_in", json!(574.0))]);
        assert_eq!(summarise(&f).grid, Some(true));
        f.insert("plug_in_info_ac_in_vol".into(), json!(0.0));
        assert_eq!(summarise(&f).grid, Some(false));
        f.insert("plug_in_info_ac_in_vol".into(), json!(231.9));
        assert_eq!(summarise(&f).grid, Some(true));
        assert_eq!(summarise(&fields(&[("plug_in_info_ac_in_flag", json!(1))])).grid, Some(true));
    }

    #[test]
    fn remaining_time_only_in_its_own_state() {
        let mut f = fields(&[("cms_chg_rem_time", json!(165)), ("cms_dsg_rem_time", json!(460))]);
        for (raw, state, charge, discharge) in [
            (0, ChargeState::Idle, None, None),
            (1, ChargeState::Discharging, None, Some(460.0)),
            (2, ChargeState::Charging, Some(165.0), None),
        ] {
            f.insert("cms_chg_dsg_state".into(), json!(raw));
            let s = summarise(&f);
            assert_eq!(s.state, Some(state));
            assert_eq!((s.charge_remaining_min, s.discharge_remaining_min), (charge, discharge));
        }
        f.insert("cms_chg_dsg_state".into(), json!(7));
        assert_eq!(summarise(&f).state, None);
    }

    #[test]
    fn battery_level_falls_back_to_the_bms() {
        let mut f = fields(&[("bms_batt_soc", json!(64.0)), ("bms_batt_soh", json!(99.0))]);
        assert_eq!((summarise(&f).soc, summarise(&f).soh), (Some(64.0), Some(99.0)));
        f.insert("cms_batt_soc".into(), json!(63.5));
        assert_eq!(summarise(&f).soc, Some(63.5));
    }

    #[test]
    fn ports_are_positive_and_only_those_reported() {
        // What a RIVER 3 Plus sends.
        let f = fields(&[
            ("pow_get_ac_in", json!(31.58)),
            ("pow_get_ac_out", json!(-29.45)),
            ("pow_get_typec1", json!(-2.14)),
            ("pow_get_12v", json!(0.0)),
        ]);
        let ports: Vec<_> = summarise(&f).ports.into_iter().collect();
        assert_eq!(ports, [("ac_in", 31.58), ("ac_out", 29.45), ("dc_12v", 0.0), ("usb_c1", 2.14)]);
    }
}
