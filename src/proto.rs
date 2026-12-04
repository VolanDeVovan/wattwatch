//! A schemaless protobuf wire reader: just enough to walk messages whose field
//! numbers we know from a table, without generated code.

use anyhow::{Result, bail};

#[derive(Debug, Clone)]
pub enum Wire<'a> {
    Varint(u64),
    Fixed64([u8; 8]),
    Bytes(&'a [u8]),
    Fixed32([u8; 4]),
}

impl Wire<'_> {
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Wire::Varint(v) => Some(*v),
            _ => None,
        }
    }
}

fn varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let Some(&byte) = buf.get(*pos) else { bail!("truncated varint") };
        *pos += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
    }
    bail!("varint longer than 10 bytes")
}

/// Takes the next `len` bytes, or fails with what was being read.
fn take<'a>(buf: &'a [u8], pos: &mut usize, len: usize, what: &str) -> Result<&'a [u8]> {
    let Some(bytes) = pos.checked_add(len).and_then(|end| buf.get(*pos..end)) else { bail!("truncated {what}") };
    *pos += len;
    Ok(bytes)
}

/// Splits a message into `(field number, value)` pairs in wire order.
pub fn fields(buf: &[u8]) -> Result<Vec<(u32, Wire<'_>)>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let key = varint(buf, &mut pos)?;
        let field = u32::try_from(key >> 3)?;
        let value = match key & 7 {
            0 => Wire::Varint(varint(buf, &mut pos)?),
            1 => Wire::Fixed64(take(buf, &mut pos, 8, "fixed64")?.try_into()?),
            2 => {
                let len = usize::try_from(varint(buf, &mut pos)?)?;
                Wire::Bytes(take(buf, &mut pos, len, "length-delimited field")?)
            }
            5 => Wire::Fixed32(take(buf, &mut pos, 4, "fixed32")?.try_into()?),
            t => bail!("unsupported wire type {t}"),
        };
        out.push((field, value));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_mixed_fields() {
        // 1: varint 150, 2: "hi", 3: fixed32 1.0f
        let buf = [0x08, 0x96, 0x01, 0x12, 0x02, b'h', b'i', 0x1d, 0x00, 0x00, 0x80, 0x3f];
        let f = fields(&buf).unwrap();
        assert!(matches!(f[0], (1, Wire::Varint(150))));
        assert!(matches!(f[1], (2, Wire::Bytes(b"hi"))));
        assert!(matches!(f[2], (3, Wire::Fixed32(b)) if f32::from_le_bytes(b) == 1.0));
    }

    #[test]
    fn rejects_truncated_and_oversized_fields() {
        // fixed32 with two bytes, a string longer than the buffer, a length that overflows usize.
        assert!(fields(&[0x1d, 0x00, 0x00]).is_err());
        assert!(fields(&[0x12, 0x05, b'h', b'i']).is_err());
        assert!(fields(&[0x12, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01, b'h']).is_err());
        assert!(fields(&[0x08]).is_err());
    }

    #[test]
    fn sign_extended_varint_is_a_negative_i64() {
        // int32 -1 is sent as ten bytes.
        let buf = [0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(fields(&buf).unwrap()[0].1.as_u64().map(|v| v as i64), Some(-1));
    }
}
