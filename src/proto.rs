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

/// Splits a message into `(field number, value)` pairs in wire order.
pub fn fields(buf: &[u8]) -> Result<Vec<(u32, Wire<'_>)>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let key = varint(buf, &mut pos)?;
        let field = u32::try_from(key >> 3)?;
        let value = match key & 7 {
            0 => Wire::Varint(varint(buf, &mut pos)?),
            1 => {
                let Some(b) = buf.get(pos..pos + 8) else { bail!("truncated fixed64") };
                pos += 8;
                Wire::Fixed64(b.try_into()?)
            }
            2 => {
                let len = usize::try_from(varint(buf, &mut pos)?)?;
                let Some(b) = buf.get(pos..pos + len) else { bail!("truncated length-delimited field") };
                pos += len;
                Wire::Bytes(b)
            }
            5 => {
                let Some(b) = buf.get(pos..pos + 4) else { bail!("truncated fixed32") };
                pos += 4;
                Wire::Fixed32(b.try_into()?)
            }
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
}
