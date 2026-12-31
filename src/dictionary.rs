//! Intern repeated names across deferred calls and scoped JavaScript/TypeScript sites.
//! IDs are local to a database. A blob never needs rewriting after promotion.
use crate::modules::Link;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};

const WINDOW: usize = 16 * 1024 * 1024;
const MARK: u8 = 0xff;
// Neither NUL nor ';' may appear in a reference. The marker cannot occur
// in a literal UTF-8 name. Keep line gap bytes outside this codec.
const RADIX: usize = 254;
const LIMIT: usize = RADIX * RADIX;

fn digit(n: usize) -> u8 {
    (n + 1 + usize::from(n >= b';' as usize - 1)) as u8
}

fn reference(id: usize) -> [u8; 3] {
    [MARK, digit((id - 1) / RADIX), digit((id - 1) % RADIX)]
}

fn parse_id(value: &[u8]) -> Result<Option<usize>> {
    if value.first() != Some(&MARK) {
        return Ok(None);
    }
    ensure!(
        value.len() == 3 && !value.contains(&0) && !value.contains(&b';'),
        "invalid dictionary reference"
    );
    let decode = |b: u8| usize::from(b) - 1 - usize::from(b > b';');
    Ok(Some(1 + decode(value[1]) * RADIX + decode(value[2])))
}

fn go_key(id: usize, member: &str) -> String {
    format!("G#{id}.{member}")
}

pub(super) fn alternate(db: &Connection, name: &str) -> Result<Option<String>> {
    let Some((owner, method)) = name.split_once('.') else {
        return Ok(None);
    };
    let id = lookup(db, owner)?;
    Ok(id.map(|id| go_key(id, method)))
}

fn lookup(db: &Connection, name: &str) -> Result<Option<usize>> {
    Ok(db
        .prepare_cached("SELECT id FROM scope_names WHERE name=?")?
        .query_row([name], |r| r.get(0))
        .optional()?)
}

// A BLOB key cannot collide with a literal TEXT key. Keep the suffix
// verbatim and use the fixed-width reference in place of the owner and dot.
fn site_key(id: usize, member: &str) -> Vec<u8> {
    [reference(id).as_slice(), member.as_bytes()].concat()
}

pub(crate) fn site_alternate(db: &Connection, symbol: &str) -> Result<Option<Vec<u8>>> {
    let Some((owner, member)) = symbol.split_once('.') else {
        return Ok(None);
    };
    Ok(lookup(db, owner)?.map(|id| site_key(id, member)))
}

struct Site {
    blob: i64,
    symbol: String,
    def: bool,
    source: String,
    lines: Vec<u32>,
}

#[derive(Default)]
pub(crate) struct Writer {
    sites: Vec<Site>,
    pending: Vec<(i64, String, Vec<u8>)>,
    bytes: usize,
}

impl Writer {
    pub fn store(&mut self, db: &Connection, link: Link) -> Result<()> {
        match link {
            Link::ScopeSite {
                intern: true,
                blob,
                symbol,
                def,
                source,
                lines,
            } => {
                self.bytes +=
                    std::mem::size_of::<Site>() + symbol.len() + source.len() + lines.len() * 4;
                self.sites.push(Site {
                    blob,
                    symbol,
                    def,
                    source,
                    lines,
                });
                if self.bytes >= WINDOW {
                    self.flush(db)?;
                }
                Ok(())
            }
            Link::Deferred { blob, key, data }
                if key.starts_with("r-") || key.starts_with("G+") =>
            {
                self.bytes +=
                    key.len() + data.len() + std::mem::size_of::<(i64, String, Vec<u8>)>();
                self.pending.push((blob, key, data));
                if self.bytes >= WINDOW {
                    self.flush(db)?;
                }
                Ok(())
            }
            other => other.store(db),
        }
    }

    pub fn flush(&mut self, db: &Connection) -> Result<()> {
        if self.pending.is_empty() && self.sites.is_empty() {
            return Ok(());
        }
        let mut counts = HashMap::<&str, usize>::new();
        for (_, key, data) in &self.pending {
            if let Some(name) = key.strip_prefix("G+") {
                if let Some((owner, _)) = name.split_once('.') {
                    *counts.entry(owner).or_default() += 1;
                }
                *counts
                    .entry(std::str::from_utf8(&data[..data.len() - 1])?)
                    .or_default() += 1;
            } else {
                for recipe in data.split(|&b| b == 0).step_by(2) {
                    for part in std::str::from_utf8(recipe)?.split(';') {
                        if part.len() > 3 {
                            *counts.entry(part).or_default() += 1;
                        }
                    }
                }
            }
        }
        for site in &self.sites {
            if site.source.len() > 3 {
                *counts.entry(&site.source).or_default() += 1;
            }
            if let Some((owner, _)) = site.symbol.split_once('.')
                && owner.len() > 3
            {
                *counts.entry(owner).or_default() += 1;
            }
        }
        let ids = intern(db, counts)?;
        if !self.sites.is_empty() {
            use rusqlite::types::Value;
            let mut stmt = db.prepare_cached("INSERT INTO ts_scopes VALUES(?,?,?,?,?)")?;
            for Site {
                blob,
                symbol,
                def,
                source,
                mut lines,
            } in self.sites.drain(..)
            {
                let key = symbol
                    .split_once('.')
                    .and_then(|(owner, member)| ids.get(owner).map(|&id| site_key(id, member)));
                let key = key.map(Value::Blob).unwrap_or(Value::Text(symbol));
                let source = match ids.get(&source) {
                    Some(&id) => Value::Blob(reference(id).to_vec()),
                    None => Value::Text(source),
                };
                stmt.execute(rusqlite::params![
                    key,
                    def,
                    blob,
                    source,
                    crate::lines::pack(&mut lines)
                ])?;
            }
        }
        let mut insert = db.prepare_cached("INSERT INTO deferred VALUES(?,?,?)")?;
        let mut buf = Vec::new();
        for (blob, mut key, data) in self.pending.drain(..) {
            buf.clear();
            if let Some(name) = key.strip_prefix("G+") {
                if let Some((owner, method)) = name.split_once('.')
                    && let Some(&id) = ids.get(owner)
                {
                    key = go_key(id, method);
                }
                if let Some(&id) = ids.get(std::str::from_utf8(&data[..data.len() - 1])?) {
                    buf.extend(reference(id));
                    buf.push(0);
                } else {
                    buf.extend_from_slice(&data);
                }
            } else {
                let mut fields = data.split(|&b| b == 0);
                while let (Some(recipe), Some(lines)) = (fields.next(), fields.next()) {
                    for (i, part) in std::str::from_utf8(recipe)?.split(';').enumerate() {
                        if i > 0 {
                            buf.push(b';');
                        }
                        if let Some(&id) = ids.get(part) {
                            buf.extend(reference(id));
                        } else {
                            buf.extend_from_slice(part.as_bytes());
                        }
                    }
                    buf.push(0);
                    buf.extend_from_slice(lines);
                    buf.push(0);
                }
            }
            insert.execute(rusqlite::params![key, blob, buf])?;
        }
        self.bytes = 0;
        Ok(())
    }
}

fn intern(db: &Connection, counts: HashMap<&str, usize>) -> Result<HashMap<String, usize>> {
    let mut ids = HashMap::<String, usize>::new();
    // Most deltas only mention a few names. Look those up directly
    // instead of scanning the dictionary or allocating an ID bitmap.
    let mut used = Vec::new();
    let small = counts.len() < 256;
    if small {
        let mut find = db.prepare_cached("SELECT id FROM scope_names WHERE name=?")?;
        for &name in counts.keys() {
            if let Some(id) = find.query_row([name], |r| r.get(0)).optional()? {
                ids.insert(name.to_owned(), id);
            }
        }
    } else {
        used.resize(LIMIT + 1, false);
        let mut stmt = db.prepare_cached("SELECT id,name FROM scope_names")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: usize = row.get(0)?;
            ensure!((1..=LIMIT).contains(&id), "invalid dictionary ID");
            used[id] = true;
            let name = row.get_ref(1)?.as_str()?;
            if counts.contains_key(name) {
                ids.insert(name.to_owned(), id);
            }
        }
    }
    // Account for both the table and the unique name index. Short or
    // infrequent names cost less as literals, even across many blobs.
    let mut candidates: Vec<_> = counts
        .into_iter()
        .filter_map(|(name, n)| {
            if ids.contains_key(name) {
                return None;
            }
            let saved = name.len().saturating_sub(3) * n;
            let cost = 2 * name.len() + 24;
            (saved > cost).then_some((std::cmp::Reverse(saved.saturating_sub(cost)), name))
        })
        .collect();
    candidates.sort_unstable();
    if small && !candidates.is_empty() {
        used.resize(LIMIT + 1, false);
        let mut stmt = db.prepare_cached("SELECT id FROM scope_names")?;
        for id in stmt.query_map([], |row| row.get::<_, usize>(0))? {
            used[id?] = true;
        }
    }
    let mut add = db.prepare_cached("INSERT INTO scope_names(id,name) VALUES(?,?)")?;
    for ((_, name), id) in candidates
        .into_iter()
        .zip((1..used.len()).filter(|&i| !used[i]))
    {
        add.execute(rusqlite::params![id, name])?;
        ids.insert(name.to_owned(), id);
    }
    Ok(ids)
}

#[derive(Default)]
pub(super) struct Reader(HashMap<usize, String>);
impl Reader {
    pub(crate) fn source<'a>(
        &mut self,
        db: &Connection,
        value: rusqlite::types::ValueRef<'a>,
    ) -> Result<std::borrow::Cow<'a, str>> {
        use std::borrow::Cow;
        if let rusqlite::types::ValueRef::Blob(bytes) = value {
            return Ok(Cow::Owned(self.decode(db, bytes, false)?));
        }
        Ok(Cow::Borrowed(value.as_str()?))
    }

    pub fn decode(&mut self, db: &Connection, value: &[u8], recipe: bool) -> Result<String> {
        if !value.contains(&MARK) {
            return Ok(std::str::from_utf8(value)?.into());
        }
        let mut result = String::new();
        for (i, part) in value.split(|&b| recipe && b == b';').enumerate() {
            if i > 0 {
                result.push(';');
            }
            if let Some(id) = parse_id(part)? {
                if let std::collections::hash_map::Entry::Vacant(e) = self.0.entry(id) {
                    e.insert(
                        db.prepare_cached("SELECT name FROM scope_names WHERE id=?")?
                            .query_row([id], |r| r.get(0))
                            .context("missing scope dictionary entry")?,
                    );
                }
                result.push_str(&self.0[&id]);
            } else {
                result.push_str(std::str::from_utf8(part)?);
            }
        }
        Ok(result)
    }
}

// Called after removing dead blobs. Never renumber live IDs, including IDs
// referenced only by a Go key or only by a base required by a delta.
pub(crate) fn gc(db: &Connection) -> Result<()> {
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM scope_names)", [], |r| {
        r.get::<_, bool>(0)
    })? {
        return Ok(());
    }
    let mut live = HashSet::new();
    let mut stmt = db
        .prepare("SELECT symbol,data FROM deferred WHERE substr(symbol,1,2) IN ('r-','G+','G#')")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let key = row.get_ref(0)?.as_str()?;
        if let Some(rest) = key.strip_prefix("G#") {
            live.insert(
                rest.split_once('.')
                    .context("invalid Go dictionary key")?
                    .0
                    .parse::<usize>()?,
            );
        }
        let data = row.get_ref(1)?.as_blob()?;
        for field in data.split(|&b| b == 0).step_by(2) {
            for part in field.split(|&b| key.starts_with("r-") && b == b';') {
                if let Some(id) = parse_id(part)? {
                    live.insert(id);
                }
            }
        }
    }
    let mut sites = db.prepare(
        "SELECT symbol,source FROM ts_scopes WHERE typeof(symbol)='blob' OR typeof(source)='blob'",
    )?;
    let mut rows = sites.query([])?;
    while let Some(row) = rows.next()? {
        for i in 0..2 {
            if let rusqlite::types::ValueRef::Blob(bytes) = row.get_ref(i)? {
                let prefix = bytes.get(..3).context("short scope dictionary reference")?;
                live.insert(parse_id(prefix)?.context("invalid scope dictionary reference")?);
            }
        }
    }
    let ids = db
        .prepare("SELECT id FROM scope_names")?
        .query_map([], |r| r.get::<_, usize>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut remove = db.prepare("DELETE FROM scope_names WHERE id=?")?;
    for id in ids {
        if !live.contains(&id) {
            remove.execute([id])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_are_reversible_and_delimiter_safe() {
        for id in 1..=LIMIT {
            let bytes = reference(id);
            assert_eq!(parse_id(&bytes).unwrap(), Some(id));
        }
        assert!(parse_id(&[MARK, 1]).is_err());
        assert!(parse_id(&[MARK, 1, 0]).is_err());
        assert!(parse_id(&[MARK, b';', 1]).is_err());
        assert_eq!(parse_id("名前".as_bytes()).unwrap(), None);
    }

    #[test]
    fn gc_distinguishes_references_from_line_gaps_and_reuses_holes() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        db.execute_batch(
            "INSERT INTO scope_names VALUES (1,'Receiver'),(2,'Unused'),(3,'Result'),(4,'step');",
        )?;
        db.execute(
            "INSERT INTO deferred VALUES('G#1.Build',1,?)",
            [[&reference(3)[..], &[0]].concat()],
        )?;
        // A valid three-byte gap happens to match the marker and two digits.
        let recipe = [&b";"[..], &reference(4), &[0, MARK, 129, 1, 0]].concat();
        db.execute("INSERT INTO deferred VALUES('r-run',2,?)", [recipe])?;
        gc(&db)?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM scope_names", [], |r| r
                .get::<_, usize>(0))?,
            3
        );
        assert_eq!(
            alternate(&db, "Receiver.Build")?.as_deref(),
            Some("G#1.Build")
        );
        let mut read = Reader::default();
        assert_eq!(read.decode(&db, &reference(3), false)?, "Result");
        assert_eq!(read.decode(&db, &reference(4), true)?, "step");
        assert!(read.decode(&db, &reference(2), true).is_err());
        let mut writer = Writer::default();
        for i in 0..10 {
            writer.store(
                &db,
                Link::Deferred {
                    blob: 3,
                    key: format!("G+VeryLongNewOwner.M{i}"),
                    data: vec![0],
                },
            )?;
        }
        writer.flush(&db)?;
        assert_eq!(
            alternate(&db, "VeryLongNewOwner.M1")?.as_deref(),
            Some("G#2.M1")
        );
        Ok(())
    }

    #[test]
    fn gc_tracks_site_keys_and_sources_independently() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        db.execute_batch(
            "INSERT INTO scope_names VALUES(1,'LongReceiver'),(2,'../module.js'),(3,'unused')",
        )?;
        let key = site_alternate(&db, "LongReceiver.実行")?.unwrap();
        db.execute(
            "INSERT INTO ts_scopes VALUES(?,0,1,?,1)",
            rusqlite::params![key, reference(2)],
        )?;
        gc(&db)?;
        assert_eq!(lookup(&db, "unused")?, None);
        assert_eq!(site_alternate(&db, "LongReceiver.実行")?, Some(key));
        assert_eq!(lookup(&db, "../module.js")?, Some(2));
        db.execute("DELETE FROM ts_scopes", [])?;
        gc(&db)?;
        assert_eq!(lookup(&db, "LongReceiver")?, None);
        assert_eq!(lookup(&db, "../module.js")?, None);
        Ok(())
    }

    #[test]
    fn full_dictionary_keeps_new_values_literal() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        db.execute_batch(
            "WITH RECURSIVE ids(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM ids WHERE id<64516)
            INSERT INTO scope_names SELECT id,'reserved'||id FROM ids;",
        )?;
        let mut writer = Writer::default();
        for i in 0..10 {
            writer.store(
                &db,
                Link::Deferred {
                    blob: 1,
                    key: format!("G+LongReceiverName.M{i}"),
                    data: b"LongResultName\0".to_vec(),
                },
            )?;
        }
        writer.flush(&db)?;
        assert_eq!(
            db.query_row(
                "SELECT data FROM deferred WHERE symbol='G+LongReceiverName.M0'",
                [],
                |r| r.get::<_, Vec<u8>>(0)
            )?,
            b"LongResultName\0"
        );
        Ok(())
    }
}
