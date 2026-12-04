//! The third-generation wire format: a protobuf list of headers, each carrying
//! `pdata` plus the command it answers. `pdata` is XORed with the low byte of
//! the header's sequence number when `enc_type` is 1, and is itself a protobuf
//! message whose layout depends on the command.

use std::borrow::Cow;

use anyhow::Result;
use serde_json::{Value, json};

use super::gen3_fields;
use crate::device::Telemetry;
use crate::proto::{self, Wire};

/// How a field in the tables is encoded.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    F32,
    U32,
    I32,
    Str,
    /// Nested messages: not decoded.
    Skip,
}

/// Field number -> name -> encoding, for one command.
type Table = &'static [(u32, &'static str, Kind)];

fn table(cmd_func: u64, cmd_id: u64) -> Option<Table> {
    match (cmd_func, cmd_id) {
        (254, 21) => Some(gen3_fields::DISPLAY),
        (254, 22) => Some(gen3_fields::RUNTIME),
        _ => None,
    }
}

/// One entry of an upload, with only the fields we read.
#[derive(Debug, Default)]
struct Header<'a> {
    pdata: &'a [u8],
    enc_type: u64,
    cmd_func: u64,
    cmd_id: u64,
    seq: u64,
}

impl<'a> Header<'a> {
    fn parse(buf: &'a [u8]) -> Result<Self> {
        let mut header = Self::default();
        for (field, value) in proto::fields(buf)? {
            match (field, value) {
                (1, Wire::Bytes(b)) => header.pdata = b,
                (6, v) => header.enc_type = v.as_u64().unwrap_or(0),
                (8, v) => header.cmd_func = v.as_u64().unwrap_or(0),
                (9, v) => header.cmd_id = v.as_u64().unwrap_or(0),
                (14, v) => header.seq = v.as_u64().unwrap_or(0),
                _ => {}
            }
        }
        Ok(header)
    }

    /// `pdata` in the clear.
    fn payload(&self) -> Cow<'a, [u8]> {
        if self.enc_type == 1 {
            let key = self.seq as u8;
            Cow::Owned(self.pdata.iter().map(|b| b ^ key).collect())
        } else {
            Cow::Borrowed(self.pdata)
        }
    }
}

fn round(v: f32) -> Value {
    // f32 -> f64 widening shows noise digits (215.86 -> 215.86000061035156).
    let v = f64::from(v);
    json!((v * 100.0).round() / 100.0)
}

/// A field we have a name for; `None` when it is not encoded as the table says.
fn decode_value(kind: Kind, wire: &Wire) -> Option<Value> {
    match (kind, wire) {
        (Kind::F32, Wire::Fixed32(b)) => Some(round(f32::from_le_bytes(*b))),
        (Kind::U32, Wire::Varint(v)) => Some(json!(v)),
        (Kind::I32, Wire::Varint(v)) => Some(json!(*v as i64)),
        (Kind::Str, Wire::Bytes(b)) => Some(json!(String::from_utf8_lossy(b))),
        _ => None,
    }
}

/// A field we have no name for, as well as its wire type lets us show it.
fn raw_value(wire: &Wire) -> Value {
    match wire {
        Wire::Varint(v) => json!(v),
        Wire::Fixed32(b) => round(f32::from_le_bytes(*b)),
        Wire::Fixed64(b) => json!(f64::from_le_bytes(*b)),
        Wire::Bytes(b) => json!(b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
    }
}

/// Feeds one MQTT payload into `telemetry`.
///
/// Named fields land in `fields`. `unknown` gets the fields of known commands
/// that are missing from our tables, as `"<cmd_func>/<cmd_id>#<field>"`, and
/// a count of uploads per command we have no table for, as
/// `"<cmd_func>/<cmd_id>"`.
pub fn ingest(payload: &[u8], telemetry: &mut Telemetry) -> Result<()> {
    for (field, value) in proto::fields(payload)? {
        let (1, Wire::Bytes(header)) = (field, value) else { continue };
        let header = Header::parse(header)?;
        let (func, id) = (header.cmd_func, header.cmd_id);
        let Some(table) = table(func, id) else {
            let count = telemetry.unknown.entry(format!("{func}/{id}")).or_insert(json!(0));
            *count = json!(count.as_u64().unwrap_or(0) + 1);
            continue;
        };
        for (field, wire) in proto::fields(&header.payload())? {
            match table.iter().find(|(number, _, _)| *number == field) {
                Some((_, name, kind)) => {
                    if let Some(value) = decode_value(*kind, &wire) {
                        telemetry.fields.insert((*name).to_owned(), value);
                    }
                }
                None => {
                    telemetry.unknown.insert(format!("{func}/{id}#{field}"), raw_value(&wire));
                }
            }
        }
    }
    Ok(())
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

    /// One header of an upload; `seq` is also the XOR key when `encrypted`.
    fn header(func: u64, id: u64, seq: u64, encrypted: bool, pdata: &[u8]) -> Vec<u8> {
        let pdata: Vec<u8> = if encrypted { pdata.iter().map(|b| b ^ seq as u8).collect() } else { pdata.to_vec() };
        let mut header = Vec::new();
        field_bytes(1, &pdata, &mut header);
        field_varint(6, u64::from(encrypted), &mut header);
        field_varint(8, func, &mut header);
        field_varint(9, id, &mut header);
        field_varint(14, seq, &mut header);
        let mut msg = Vec::new();
        field_bytes(1, &header, &mut msg);
        msg
    }

    fn display_pdata() -> Vec<u8> {
        let mut pdata = Vec::new();
        field_f32(3, 350.0, &mut pdata); // pow_in_sum_w
        field_f32(262, 99.18, &mut pdata); // cms_batt_soc
        field_varint(282, 2, &mut pdata); // cms_chg_dsg_state
        field_f32(55, -349.0, &mut pdata); // pow_get_ac_hv_out
        pdata
    }

    #[test]
    fn decodes_encrypted_and_plain_uploads_alike() {
        for encrypted in [true, false] {
            let mut t = Telemetry::default();
            ingest(&header(254, 21, 0x0083_e56b, encrypted, &display_pdata()), &mut t).unwrap();
            assert_eq!(t.fields["pow_in_sum_w"], json!(350.0));
            assert_eq!(t.fields["cms_batt_soc"], json!(99.18));
            assert_eq!(t.fields["cms_chg_dsg_state"], json!(2));
            assert_eq!(t.fields["pow_get_ac_hv_out"], json!(-349.0));
            assert!(t.unknown.is_empty());
        }
    }

    #[test]
    fn partial_uploads_keep_earlier_fields() {
        let mut t = Telemetry::default();
        ingest(&header(254, 21, 7, true, &display_pdata()), &mut t).unwrap();
        let mut pdata = Vec::new();
        field_f32(3, 12.0, &mut pdata);
        // Two headers in one payload.
        let mut msg = header(254, 21, 8, true, &pdata);
        let mut runtime = Vec::new();
        field_f32(67, 230.5, &mut runtime); // plug_in_info_ac_out_vol
        msg.extend(header(254, 22, 9, true, &runtime));
        ingest(&msg, &mut t).unwrap();
        assert_eq!(t.fields["pow_in_sum_w"], json!(12.0));
        assert_eq!(t.fields["cms_batt_soc"], json!(99.18));
        assert_eq!(t.fields["plug_in_info_ac_out_vol"], json!(230.5));
    }

    #[test]
    fn keeps_what_it_cannot_name() {
        let mut pdata = Vec::new();
        field_varint(9999, 42, &mut pdata);
        field_f32(9998, 1.5, &mut pdata);
        field_bytes(9997, &[0x0a, 0xff], &mut pdata);
        let mut t = Telemetry::default();
        ingest(&header(254, 21, 1, true, &pdata), &mut t).unwrap();
        // A command without a table is only counted.
        ingest(&header(32, 2, 1, true, &pdata), &mut t).unwrap();
        ingest(&header(32, 2, 2, true, &pdata), &mut t).unwrap();
        assert!(t.fields.is_empty());
        assert_eq!(t.unknown["254/21#9999"], json!(42));
        assert_eq!(t.unknown["254/21#9998"], json!(1.5));
        assert_eq!(t.unknown["254/21#9997"], json!("0aff"));
        assert_eq!(t.unknown["32/2"], json!(2));
        assert_eq!(t.unknown.len(), 4);
    }

    #[test]
    fn ignores_a_field_encoded_unlike_the_table() {
        let mut pdata = Vec::new();
        field_varint(3, 350, &mut pdata); // pow_in_sum_w is a float
        let mut t = Telemetry::default();
        ingest(&header(254, 21, 1, false, &pdata), &mut t).unwrap();
        assert!(t.fields.is_empty() && t.unknown.is_empty());
    }

    #[test]
    fn rejects_garbage() {
        let mut t = Telemetry::default();
        assert!(ingest(&[0x0a, 0x05, 0x01], &mut t).is_err());
        assert!(ingest(b"{\"not\":\"protobuf\"}", &mut t).is_err());
    }

    #[test]
    fn rounds_floats_to_two_places() {
        assert_eq!(round(215.86), json!(215.86));
        assert_eq!(round(0.004), json!(0.0));
    }
}
