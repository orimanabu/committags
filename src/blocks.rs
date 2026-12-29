//! Experimental posting blocks. Each block belongs to one parser batch.
use crate::parser::Tags;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use std::collections::HashSet;
use zstd::bulk::{Compressor, Decompressor};

const MAX_RAW: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy)]
pub struct Options {
    pub bytes: usize,
    pub level: i32,
}

pub struct Block {
    first: String,
    last: String,
    base: i64,
    data: Vec<u8>,
    filter: Vec<u8>,
}

// Stable double hashing for the on-disk Bloom filter. False positives are
// checked against the exact name after decompression.
fn hash(name: &[u8]) -> u64 {
    name.iter().fold(0xcbf29ce484222325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

// Distinguish definitions so a definition query can skip reference-only blocks.
fn key(name: &[u8], def: bool) -> u64 {
    hash(name) ^ if def { 0x9e3779b97f4a7c15 } else { 0 }
}

fn positions(h: u64, len: usize) -> impl Iterator<Item = (usize, u8)> {
    let step = (h >> 32) | 1;
    (0..5).map(move |i| {
        let bit = h.wrapping_add(step * i) % (len as u64 * 8);
        ((bit / 8) as usize, 1u8 << (bit % 8))
    })
}

fn filter(hashes: &mut Vec<u64>) -> Vec<u8> {
    let mut bits = vec![0; (hashes.len() * 10).div_ceil(8)];
    for h in hashes.drain(..) {
        for (i, mask) in positions(h, bits.len()) {
            bits[i] |= mask;
        }
    }
    bits
}

// Each record is name NUL, a 7-bit blob offset plus definition flag,
// positive LEB128 line gaps, then NUL. Positive canonical gaps never contain NUL.
pub fn encode(tags: Tags, base: i64, opt: Options) -> Result<Vec<Block>> {
    let mut encoder = Compressor::new(opt.level)?;
    let mut blocks = Vec::new();
    let mut raw = Vec::with_capacity(opt.bytes);
    let mut hashes = Vec::new();
    let mut first = String::new();
    let mut last = String::new();
    let mut last_def = false;
    for ((symbol, def, id), mut lines) in tags {
        ensure!(
            !symbol.is_empty() && !symbol.contains('\0'),
            "invalid tag name"
        );
        let offset = id - base;
        ensure!((0..128).contains(&offset), "invalid blob offset");
        if raw.is_empty() {
            first = symbol.clone();
        }
        if last != symbol || def != last_def {
            hashes.push(key(symbol.as_bytes(), def));
            last_def = def;
        }
        raw.extend_from_slice(symbol.as_bytes());
        raw.push(0);
        raw.push(offset as u8 | ((def as u8) << 7));
        crate::lines::encode_gaps(&mut lines, &mut raw);
        raw.push(0);
        ensure!(raw.len() <= MAX_RAW, "tag block exceeds safety limit");
        last = symbol;
        if raw.len() >= opt.bytes {
            blocks.push(Block {
                first: std::mem::take(&mut first),
                last: std::mem::take(&mut last),
                base,
                filter: filter(&mut hashes),
                data: encoder.compress(&raw)?,
            });
            raw.clear();
        }
    }
    if !raw.is_empty() {
        blocks.push(Block {
            first,
            last,
            base,
            filter: filter(&mut hashes),
            data: encoder.compress(&raw)?,
        });
    }
    Ok(blocks)
}

pub fn store(db: &Connection, blocks: Vec<Block>) -> Result<()> {
    let mut stmt =
        db.prepare_cached("INSERT INTO blocks(first,last,base,filter,data) VALUES(?,?,?,?,?)")?;
    for b in blocks {
        stmt.execute(params![b.first, b.last, b.base, b.filter, b.data])?;
    }
    Ok(())
}

fn field<'a>(raw: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = raw
        .iter()
        .position(|&v| v == 0)
        .context("unterminated block field")?;
    let (value, rest) = raw.split_at(n);
    *raw = &rest[1..];
    Ok(value)
}

fn visit(
    mut raw: &[u8],
    base: i64,
    mut f: impl FnMut(&[u8], i64, bool, &[u8], &[u8]) -> Result<()>,
) -> Result<()> {
    while !raw.is_empty() {
        let start = raw;
        let name = field(&mut raw)?;
        let (&flags, rest) = raw.split_first().context("missing blob offset")?;
        raw = rest;
        let gaps = field(&mut raw)?;
        ensure!(!name.is_empty() && !gaps.is_empty(), "empty block field");
        let id = base
            .checked_add(i64::from(flags & 127))
            .context("blob id overflow")?;
        f(
            name,
            id,
            flags >= 128,
            gaps,
            &start[..start.len() - raw.len()],
        )?;
    }
    Ok(())
}

pub fn lookup(db: &Connection, symbol: &str, defs_only: bool) -> Result<()> {
    let mut insert = db.prepare("INSERT INTO matches VALUES(?,?,?)")?;
    let definition = key(symbol.as_bytes(), true);
    let reference = key(symbol.as_bytes(), false);
    let mut stmt = db.prepare("SELECT id,base,filter FROM blocks WHERE first<=?1 AND last>=?1")?;
    let mut data = db.prepare("SELECT data FROM blocks WHERE id=?")?;
    let mut rows = stmt.query([symbol])?;
    let mut decoder = Decompressor::new()?;
    while let Some(row) = rows.next()? {
        let bits = row.get_ref(2)?.as_blob()?;
        ensure!(!bits.is_empty(), "empty filter");
        let may_contain = |h| positions(h, bits.len()).all(|(i, m)| bits[i] & m != 0);
        if !may_contain(definition) && (defs_only || !may_contain(reference)) {
            continue;
        }
        let mut payload = data.query([row.get::<_, i64>(0)?])?;
        let compressed = payload
            .next()?
            .context("missing block")?
            .get_ref(0)?
            .as_blob()?;
        let raw = decoder.decompress(compressed, MAX_RAW)?;
        visit(&raw, row.get(1)?, |name, id, def, gaps, _| {
            if name == symbol.as_bytes() && (def || !defs_only) {
                insert.execute(params![id, gaps, def])?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

// Remove dead postings before SQLite can reuse deleted blob IDs. A block's
// original name bounds remain conservative after filtering.
pub fn gc(db: &Connection, level: i32) -> Result<()> {
    let live = db
        .prepare("SELECT id FROM live_blobs")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    if live.is_empty() {
        db.execute("DELETE FROM blocks", [])?;
        return Ok(());
    }
    let mut decoder = Decompressor::new()?;
    let mut encoder = Compressor::new(level)?;
    let mut read = db.prepare("SELECT id,base,data FROM blocks WHERE id>? ORDER BY id LIMIT 1")?;
    let mut cursor = 0i64;
    loop {
        let mut rows = read.query([cursor])?;
        let Some(row) = rows.next()? else { break };
        cursor = row.get(0)?;
        let base: i64 = row.get(1)?;
        let raw = decoder.decompress(row.get_ref(2)?.as_blob()?, MAX_RAW)?;
        drop(rows);
        let mut kept = Vec::new();
        visit(&raw, base, |_, id, _, _, record| {
            if live.contains(&id) {
                kept.extend_from_slice(record);
            }
            Ok(())
        })?;
        if kept.is_empty() {
            db.execute("DELETE FROM blocks WHERE id=?", [cursor])?;
        } else if kept.len() != raw.len() {
            db.execute(
                "UPDATE blocks SET data=? WHERE id=?",
                params![encoder.compress(&kept)?, cursor],
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_boundaries_and_filters_preserve_each_posting() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("blocks.sql"))?;
        db.execute_batch("CREATE TEMP TABLE matches(blob INTEGER,line BLOB,def INTEGER)")?;
        let mut tags = Tags::new();
        for i in 0..128 {
            for def in [true, false] {
                tags.insert(
                    ("same".into(), def, 1000 + i),
                    vec![128, 1, 1, 16384, u32::MAX],
                );
            }
        }
        let blocks = encode(
            tags,
            1000,
            Options {
                bytes: 256,
                level: 3,
            },
        )?;
        assert!(blocks.len() > 1);
        store(&db, blocks)?;
        for defs_only in [true, false] {
            db.execute("DELETE FROM matches", [])?;
            lookup(&db, "same", defs_only)?;
            let mut stmt = db.prepare("SELECT blob,line,def FROM matches ORDER BY def,blob")?;
            let mut rows = stmt.query([])?;
            let mut count = 0;
            while let Some(row) = rows.next()? {
                assert_eq!(row.get::<_, i64>(0)?, 1000 + count % 128);
                assert_eq!(
                    crate::lines::unpack(row.get_ref(1)?)?,
                    [1, 128, 16384, u32::MAX]
                );
                assert_eq!(row.get::<_, bool>(2)?, defs_only || count >= 128);
                count += 1;
            }
            assert_eq!(count, if defs_only { 128 } else { 256 });
        }
        Ok(())
    }

    #[test]
    fn reject_truncated_records() {
        for raw in [
            b"foo".as_slice(),
            b"foo\0",
            b"foo\0\x80\x01",
            b"foo\0\x80\0",
        ] {
            assert!(visit(raw, 1, |_, _, _, _, _| Ok(())).is_err());
        }
    }
}
