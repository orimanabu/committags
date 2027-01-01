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
    encode_records(tags, base, opt, |mut lines, raw| {
        crate::lines::encode_gaps(&mut lines, raw)
    })
}

// Metadata blocks use the same directory, filtering and GC as line postings.
// Payloads must be nonempty and NUL-free, and keys must be sorted.
pub(crate) fn encode_records<T>(
    entries: std::collections::BTreeMap<(String, bool, i64), T>,
    base: i64,
    opt: Options,
    append: impl Fn(T, &mut Vec<u8>),
) -> Result<Vec<Block>> {
    let mut encoder = Compressor::new(opt.level)?;
    let mut blocks = Vec::new();
    let mut raw = Vec::with_capacity(opt.bytes);
    let mut hashes = Vec::new();
    let mut first = String::new();
    let mut last = String::new();
    let mut last_def = false;
    for ((symbol, def, id), value) in entries {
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
        append(value, &mut raw);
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

pub fn initialize(db: &mut Connection) -> Result<()> {
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let legacy: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('blocks') WHERE name='data')",
        [],
        |row| row.get(0),
    )?;
    if legacy {
        tx.execute_batch(
            "DROP INDEX IF EXISTS bounds; ALTER TABLE blocks RENAME TO inline_blocks;",
        )?;
    }
    tx.execute_batch(include_str!("blocks.sql"))?;
    if legacy {
        tx.execute_batch(
            "INSERT INTO payloads SELECT id,data FROM inline_blocks;
            INSERT INTO blocks SELECT id,first,last,base,filter FROM inline_blocks;
            DROP TABLE inline_blocks;",
        )?;
    }
    tx.commit()?;
    if legacy {
        // Reclaim the old inline table's pages after the atomic migration.
        db.execute_batch("VACUUM")?;
    }
    Ok(())
}

// Write compressed data immediately. Publish the much smaller directory in
// one pass so its pages stay together even when payloads span many pages.
#[derive(Default)]
pub struct Directory(Vec<(i64, String, String, i64, Vec<u8>)>);

impl Directory {
    pub fn store(&mut self, db: &Connection, blocks: Vec<Block>) -> Result<()> {
        let mut payload = db.prepare_cached("INSERT INTO payloads(data) VALUES(?)")?;
        for b in blocks {
            let id = payload.insert([b.data])?;
            self.0.push((id, b.first, b.last, b.base, b.filter));
        }
        Ok(())
    }
    pub fn publish(self, db: &Connection) -> Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        let mut stmt =
            db.prepare("INSERT INTO blocks(id,first,last,base,filter) VALUES(?,?,?,?,?)")?;
        for row in self.0 {
            stmt.execute(row)?;
        }
        Ok(())
    }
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
    target: Option<&[u8]>,
    mut f: impl FnMut(&[u8], i64, bool, &[u8], &[u8]) -> Result<()>,
) -> Result<()> {
    while !raw.is_empty() {
        let start = raw;
        let name = field(&mut raw)?;
        if target.is_some_and(|wanted| name > wanted) {
            break;
        }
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

pub fn lookup(db: &Connection, symbol: &str, defs_only: bool, jobs: usize) -> Result<()> {
    let mut insert = db.prepare("INSERT INTO matches VALUES(?,?,?)")?;
    let definition = key(symbol.as_bytes(), true);
    let reference = key(symbol.as_bytes(), false);
    let mut stmt = db.prepare("SELECT base,filter,id FROM blocks WHERE first<=?1 AND last>=?1")?;
    let mut payload = db.prepare("SELECT data FROM payloads WHERE id=?")?;
    let mut rows = stmt.query([symbol])?;
    // Limit queued payloads for common names across very long histories.
    let mut work = Vec::new();
    let mut queued = 0;
    while let Some(row) = rows.next()? {
        let bits = row.get_ref(1)?.as_blob()?;
        ensure!(!bits.is_empty(), "empty filter");
        let may_contain = |h| positions(h, bits.len()).all(|(i, m)| bits[i] & m != 0);
        if may_contain(definition) || (!defs_only && may_contain(reference)) {
            let data: Vec<u8> = payload.query_row([row.get::<_, i64>(2)?], |r| r.get(0))?;
            queued += data.len();
            work.push((row.get(0)?, data));
            if queued >= 8 * 1024 * 1024 {
                decode_batch(&mut insert, &work, symbol, defs_only, jobs)?;
                work.clear();
                queued = 0;
            }
        }
    }
    decode_batch(&mut insert, &work, symbol, defs_only, jobs)
}

type Payload = (i64, Vec<u8>);
type Hit = (i64, Vec<u8>, bool);

fn decompress(decoder: &mut Decompressor<'_>, data: &[u8], raw: &mut Vec<u8>) -> Result<()> {
    let size = zstd::zstd_safe::get_frame_content_size(data)
        .ok()
        .flatten()
        .context("invalid zstd block size")?;
    ensure!(size <= MAX_RAW as u64, "oversized block");
    raw.clear();
    raw.reserve(size as usize);
    decoder.decompress_to_buffer(data, raw)?;
    Ok(())
}

// Imported references and deferred metadata never need definition records.
// Check just the reference filter for these keys, even in mixed blocks.
pub(crate) fn lookup_refs(
    db: &Connection,
    symbols: &[String],
    mut found: impl FnMut(&str, i64, &[u8]) -> Result<()>,
) -> Result<()> {
    probe(db, symbols, false, |name, blob, _, data| {
        found(name, blob, data)
    })
}

pub(crate) fn lookup_many(
    db: &Connection,
    symbols: &[String],
    found: impl FnMut(&str, i64, bool, &[u8]) -> Result<()>,
) -> Result<()> {
    probe(db, symbols, true, found)
}

// Probe a sorted set of exact keys in one pass over the block directory.
// A block can span many owners, especially in a large inheritance hierarchy.
fn probe(
    db: &Connection,
    symbols: &[String],
    include_defs: bool,
    mut found: impl FnMut(&str, i64, bool, &[u8]) -> Result<()>,
) -> Result<()> {
    debug_assert!(symbols.is_sorted());
    let keys: Vec<_> = symbols
        .iter()
        .map(|s| {
            (
                s.as_str(),
                key(s.as_bytes(), false),
                key(s.as_bytes(), true),
            )
        })
        .collect();
    let Some((lower, upper)) = symbols.first().zip(symbols.last()) else {
        return Ok(());
    };
    let mut stmt = db.prepare_cached(
        "SELECT first,last,base,filter,id FROM blocks WHERE first<=?2 AND last>=?1",
    )?;
    let mut payload = db.prepare("SELECT data FROM payloads WHERE id=?")?;
    let mut rows = stmt.query(params![lower, upper])?;
    let mut decoder = Decompressor::new()?;
    let mut raw = Vec::new();
    while let Some(row) = rows.next()? {
        let first = row.get_ref(0)?.as_str()?;
        let last = row.get_ref(1)?.as_str()?;
        let start = keys.partition_point(|k| k.0 < first);
        let end = keys.partition_point(|k| k.0 <= last);
        if start >= end {
            continue;
        }
        let bits = row.get_ref(3)?.as_blob()?;
        ensure!(!bits.is_empty(), "empty filter");
        let may_contain = |h| positions(h, bits.len()).all(|(i, m)| bits[i] & m != 0);
        if !keys[start..end]
            .iter()
            .any(|k| may_contain(k.1) || (include_defs && may_contain(k.2)))
        {
            continue;
        }
        let mut data = payload.query([row.get::<_, i64>(4)?])?;
        let bytes = data
            .next()?
            .context("missing block payload")?
            .get_ref(0)?
            .as_blob()?;
        decompress(&mut decoder, bytes, &mut raw)?;
        let mut pos = start;
        visit(
            &raw,
            row.get(2)?,
            Some(keys[end - 1].0.as_bytes()),
            |name, id, def, gaps, _| {
                while pos < end && keys[pos].0.as_bytes() < name {
                    pos += 1;
                }
                if (include_defs || !def) && pos < end && keys[pos].0.as_bytes() == name {
                    found(keys[pos].0, id, def, gaps)?;
                }
                Ok(())
            },
        )?;
    }
    Ok(())
}

fn decode_chunk(chunk: &[Payload], symbol: &str, defs_only: bool) -> Result<Vec<Hit>> {
    let mut decoder = Decompressor::new()?;
    let mut raw = Vec::new();
    let mut found = Vec::new();
    for (base, data) in chunk {
        decompress(&mut decoder, data, &mut raw)?;
        visit(
            &raw,
            *base,
            Some(symbol.as_bytes()),
            |name, id, def, gaps, _| {
                if name == symbol.as_bytes() && (def || !defs_only) {
                    found.push((id, gaps.to_vec(), def));
                }
                Ok(())
            },
        )?;
    }
    Ok(found)
}

fn decode_batch(
    insert: &mut rusqlite::Statement<'_>,
    work: &[Payload],
    symbol: &str,
    defs_only: bool,
    jobs: usize,
) -> Result<()> {
    if work.is_empty() {
        return Ok(());
    }
    std::thread::scope(|scope| -> Result<()> {
        let chunk_size = work.len().div_ceil(jobs).max(16);
        let mut chunks = work.chunks(chunk_size);
        let first = chunks.next().unwrap_or_default();
        let handles: Vec<_> = chunks
            .map(|chunk| scope.spawn(move || decode_chunk(chunk, symbol, defs_only)))
            .collect();
        let mut store = |hits: Vec<Hit>| -> Result<()> {
            for (id, gaps, def) in hits {
                insert.execute(params![id, gaps, def])?;
            }
            Ok(())
        };
        store(decode_chunk(first, symbol, defs_only)?)?;
        for handle in handles {
            store(
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("block reader panicked"))??,
            )?;
        }
        Ok(())
    })
}

// Remove dead postings before SQLite can reuse deleted blob IDs. A block's
// original name bounds remain conservative after filtering.
pub fn gc(db: &Connection, level: i32) -> Result<()> {
    let live = db
        .prepare("SELECT id FROM live_blobs")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    if live.is_empty() {
        db.execute("DELETE FROM payloads", [])?;
        return Ok(());
    }
    let mut decoder = Decompressor::new()?;
    let mut encoder = Compressor::new(level)?;
    let mut read = db.prepare(
        "SELECT id,base,data FROM blocks JOIN payloads USING(id) WHERE id>? ORDER BY id LIMIT 1",
    )?;
    let mut cursor = 0i64;
    loop {
        let mut rows = read.query([cursor])?;
        let Some(row) = rows.next()? else { break };
        cursor = row.get(0)?;
        let base: i64 = row.get(1)?;
        let raw = decoder.decompress(row.get_ref(2)?.as_blob()?, MAX_RAW)?;
        drop(rows);
        let mut kept = Vec::new();
        visit(&raw, base, None, |_, id, _, _, record| {
            if live.contains(&id) {
                kept.extend_from_slice(record);
            }
            Ok(())
        })?;
        if kept.is_empty() {
            db.execute("DELETE FROM payloads WHERE id=?", [cursor])?;
        } else if kept.len() != raw.len() {
            db.execute(
                "UPDATE payloads SET data=? WHERE id=?",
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
        let mut directory = Directory::default();
        directory.store(&db, blocks)?;
        directory.publish(&db)?;
        let mut batch_hits = HashSet::new();
        lookup_many(
            &db,
            &["sam".into(), "same".into(), "same2".into()],
            |name, id, def, _| {
                assert_eq!(name, "same");
                assert!(batch_hits.insert((id, def)));
                Ok(())
            },
        )?;
        assert_eq!(batch_hits.len(), 256);
        let mut refs = HashSet::new();
        lookup_refs(
            &db,
            &["sam".into(), "same".into(), "same2".into()],
            |name, id, _| {
                assert_eq!(name, "same");
                assert!(refs.insert(id));
                Ok(())
            },
        )?;
        assert_eq!(refs.len(), 128);
        for defs_only in [true, false] {
            db.execute("DELETE FROM matches", [])?;
            lookup(&db, "same", defs_only, 4)?;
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
            assert!(visit(raw, 1, None, |_, _, _, _, _| Ok(())).is_err());
        }
    }
}
