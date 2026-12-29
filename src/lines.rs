use anyhow::{Result, bail, ensure};
use rusqlite::types::{Value, ValueRef};

// Keep singletons and legacy rows as SQLite integers. Longer lists use unsigned LEB128 gaps.
pub fn pack(lines: &mut [u32]) -> Value {
    lines.sort_unstable();
    if lines[0] == lines[lines.len() - 1] {
        return Value::Integer(lines[0].into());
    }
    let mut data = Vec::with_capacity(lines.len());
    append_sorted(lines, &mut data);
    Value::Blob(data)
}

pub fn encode_gaps(lines: &mut [u32], data: &mut Vec<u8>) {
    lines.sort_unstable();
    append_sorted(lines, data);
}

fn append_sorted(lines: &[u32], data: &mut Vec<u8>) {
    let mut prev = 0;
    for &line in lines.iter() {
        let mut gap = line - prev;
        if gap == 0 {
            continue;
        }
        prev = line;
        while gap >= 128 {
            data.push((gap as u8) | 128);
            gap >>= 7;
        }
        data.push(gap as u8);
    }
}

pub fn unpack(value: ValueRef<'_>) -> Result<Vec<u32>> {
    match value {
        ValueRef::Integer(n) => Ok(vec![n.try_into()?]),
        ValueRef::Blob(data) => {
            let mut result = Vec::new();
            let (mut line, mut gap, mut shift) = (0u32, 0u32, 0);
            for &byte in data {
                ensure!(shift < 28 || byte < 16, "overflow in cached line delta");
                gap |= u32::from(byte & 127) << shift;
                if byte & 128 == 0 {
                    ensure!(
                        gap > 0 && gap <= u32::MAX - line,
                        "invalid cached line delta"
                    );
                    line += gap;
                    result.push(line);
                    gap = 0;
                    shift = 0;
                } else {
                    shift += 7
                }
            }
            ensure!(shift == 0 && !result.is_empty(), "truncated line list");
            Ok(result)
        }
        _ => bail!("invalid cached line type"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip() {
        for mut lines in [vec![1], vec![9, 9], vec![128, 1, 128, 256, 65536, u32::MAX]] {
            let packed = pack(&mut lines);
            lines.dedup();
            assert_eq!(unpack((&packed).into()).unwrap(), lines);
        }
        assert!(unpack(ValueRef::Blob(&[128])).is_err());
    }
}
