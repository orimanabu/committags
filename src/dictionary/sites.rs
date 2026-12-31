//! Scope sites use binary owner prefixes and whole-value source references.
use super::{Counts, Ids, Record, alternate, count, parse_id, reference};
use anyhow::{Context, Result};
use rusqlite::{Connection, Statement, params, types::ValueRef};
use std::collections::HashSet;

// A BLOB key cannot collide with a literal TEXT key. Keep the suffix
// verbatim and use the fixed-width reference in place of the owner and dot.
fn site_key(buf: &mut Vec<u8>, id: usize, member: &str) {
    buf.clear();
    buf.extend(reference(id));
    buf.extend_from_slice(member.as_bytes());
}

pub(crate) fn site_alternate(db: &Connection, symbol: &str) -> Result<Option<Vec<u8>>> {
    alternate(db, symbol, |id, member| {
        let mut buf = Vec::with_capacity(3 + member.len());
        site_key(&mut buf, id, member);
        buf
    })
}

pub(super) struct Site {
    pub blob: i64,
    pub symbol: String,
    pub def: bool,
    pub source: String,
    pub lines: Vec<u32>,
}

impl Record for Site {
    const INSERT: &'static str = "INSERT INTO ts_scopes VALUES(?,?,?,?,?)";
    fn heap_bytes(&self) -> usize {
        self.symbol.len() + self.source.len() + std::mem::size_of_val(self.lines.as_slice())
    }

    fn count_names<'a>(&'a self, counts: &mut Counts<'a>) -> Result<()> {
        count(counts, &self.source);
        if let Some((owner, _)) = self.symbol.split_once('.') {
            count(counts, owner);
        }
        Ok(())
    }

    fn insert(self, stmt: &mut Statement<'_>, ids: &Ids, buf: &mut Vec<u8>) -> Result<()> {
        let Site {
            blob,
            symbol,
            def,
            source,
            mut lines,
        } = self;
        let key: &dyn rusqlite::ToSql = if let Some((owner, member)) = symbol.split_once('.')
            && let Some(&id) = ids.get(owner)
        {
            site_key(buf, id, member);
            &*buf
        } else {
            &symbol
        };
        let encoded = ids.get(&source).copied().map(reference);
        let source: &dyn rusqlite::ToSql = match &encoded {
            Some(bytes) => bytes,
            None => &source,
        };
        stmt.execute(params![
            key,
            def,
            blob,
            source,
            crate::lines::pack(&mut lines)
        ])?;

        Ok(())
    }

    fn mark_live(db: &Connection, live: &mut HashSet<usize>) -> Result<()> {
        let mut sites = db.prepare(
            "SELECT symbol,source FROM ts_scopes
             WHERE typeof(symbol)='blob' OR typeof(source)='blob'",
        )?;
        let mut rows = sites.query([])?;
        while let Some(row) = rows.next()? {
            for i in 0..2 {
                if let ValueRef::Blob(bytes) = row.get_ref(i)? {
                    let prefix = bytes.get(..3).context("short scope dictionary reference")?;
                    live.insert(parse_id(prefix)?.context("invalid scope dictionary reference")?);
                }
            }
        }

        Ok(())
    }
}
