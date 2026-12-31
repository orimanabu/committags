//! Intern repeated names across deferred calls and scoped JavaScript/TypeScript sites.
//! IDs are local to a database. A blob never needs rewriting after promotion.
mod deferred;
mod sites;
use deferred::Deferred;
pub(crate) use deferred::go_alternate;
use sites::Site;
pub(crate) use sites::site_alternate;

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

type Ids = HashMap<String, usize>;
type Counts<'a> = HashMap<&'a str, usize>;

fn lookup(db: &Connection, name: &str) -> Result<Option<usize>> {
    Ok(db
        .prepare_cached("SELECT id FROM scope_names WHERE name=?")?
        .query_row([name], |r| r.get(0))
        .optional()?)
}

fn alternate<T>(db: &Connection, symbol: &str, encode: fn(usize, &str) -> T) -> Result<Option<T>> {
    let Some((owner, member)) = symbol.split_once('.') else {
        return Ok(None);
    };
    Ok(lookup(db, owner)?.map(|id| encode(id, member)))
}

fn count<'a>(counts: &mut Counts<'a>, name: &'a str) {
    if name.len() > 3 {
        *counts.entry(name).or_default() += 1;
    }
}

// Each storage layout owns both the encoding and the matching GC scan.
// All layouts in a window compete for IDs using the same savings estimate.
trait Record: Sized {
    const INSERT: &'static str;
    fn heap_bytes(&self) -> usize;
    fn count_names<'a>(&'a self, counts: &mut Counts<'a>) -> Result<()>;
    fn insert(
        self,
        stmt: &mut rusqlite::Statement<'_>,
        ids: &Ids,
        scratch: &mut Vec<u8>,
    ) -> Result<()>;
    fn mark_live(db: &Connection, live: &mut HashSet<usize>) -> Result<()>;
}

fn queue<R: Record>(batch: &mut Vec<R>, record: R) -> usize {
    let bytes = std::mem::size_of::<R>() + record.heap_bytes();
    batch.push(record);
    bytes
}

fn write<R: Record>(db: &Connection, batch: &mut Vec<R>, ids: &Ids) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let mut stmt = db.prepare_cached(R::INSERT)?;
    let mut scratch = Vec::new();
    for row in batch.drain(..) {
        row.insert(&mut stmt, ids, &mut scratch)?;
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Writer {
    sites: Vec<Site>,
    deferred: Vec<Deferred>,
    bytes: usize,
}

impl Writer {
    pub fn store(&mut self, db: &Connection, link: Link) -> Result<()> {
        self.bytes += match link {
            Link::ScopeSite {
                intern: true,
                blob,
                symbol,
                def,
                source,
                lines,
            } => queue(
                &mut self.sites,
                Site {
                    blob,
                    symbol,
                    def,
                    source,
                    lines,
                },
            ),
            Link::Deferred { blob, key, data } if Deferred::accepts(&key) => {
                queue(&mut self.deferred, Deferred { blob, key, data })
            }
            other => return other.store(db),
        };
        if self.bytes >= WINDOW {
            self.flush(db)?;
        }
        Ok(())
    }

    pub fn flush(&mut self, db: &Connection) -> Result<()> {
        if self.bytes == 0 {
            return Ok(());
        }
        let mut counts = Counts::new();
        for row in &self.deferred {
            row.count_names(&mut counts)?;
        }
        for row in &self.sites {
            row.count_names(&mut counts)?;
        }
        let ids = intern(db, counts)?;
        write(db, &mut self.sites, &ids)?;
        write(db, &mut self.deferred, &ids)?;
        self.bytes = 0;
        Ok(())
    }
}
fn intern(db: &Connection, counts: Counts<'_>) -> Result<Ids> {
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
pub(crate) struct Reader(HashMap<usize, String>);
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

    Deferred::mark_live(db, &mut live)?;
    Site::mark_live(db, &mut live)?;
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
mod tests;
