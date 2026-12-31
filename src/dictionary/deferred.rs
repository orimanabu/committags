//! Rust call recipes and Go result records have different delimiter rules.
use super::{Counts, Ids, Record, alternate, count, parse_id, reference};
use anyhow::{Context, Result};
use rusqlite::{Connection, Statement, params};
use std::collections::HashSet;

fn go_key(id: usize, member: &str) -> String {
    format!("G#{id}.{member}")
}

pub(crate) fn go_alternate(db: &Connection, name: &str) -> Result<Option<String>> {
    alternate(db, name, go_key)
}

pub(super) struct Deferred {
    pub blob: i64,
    pub key: String,
    pub data: Vec<u8>,
}

impl Deferred {
    pub(super) fn accepts(key: &str) -> bool {
        key.starts_with("r-") || key.starts_with("G+")
    }

    fn result(data: &[u8]) -> Result<&str> {
        Ok(std::str::from_utf8(
            data.strip_suffix(&[0]).context("unterminated Go result")?,
        )?)
    }
}

impl Record for Deferred {
    const INSERT: &'static str = "INSERT INTO deferred VALUES(?,?,?)";
    fn heap_bytes(&self) -> usize {
        self.key.len() + self.data.len()
    }

    fn count_names<'a>(&'a self, counts: &mut Counts<'a>) -> Result<()> {
        if let Some(name) = self.key.strip_prefix("G+") {
            if let Some((owner, _)) = name.split_once('.') {
                count(counts, owner);
            }
            count(counts, Self::result(&self.data)?);
        } else {
            for recipe in self.data.split(|&b| b == 0).step_by(2) {
                for part in std::str::from_utf8(recipe)?.split(';') {
                    count(counts, part);
                }
            }
        }
        Ok(())
    }

    fn insert(self, insert: &mut Statement<'_>, ids: &Ids, buf: &mut Vec<u8>) -> Result<()> {
        let Deferred {
            blob,
            mut key,
            data,
        } = self;
        buf.clear();
        if let Some(name) = key.strip_prefix("G+") {
            if let Some((owner, method)) = name.split_once('.')
                && let Some(&id) = ids.get(owner)
            {
                key = go_key(id, method);
            }
            if let Some(&id) = ids.get(Self::result(&data)?) {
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
        insert.execute(params![key, blob, buf.as_slice()])?;

        Ok(())
    }

    fn mark_live(db: &Connection, live: &mut HashSet<usize>) -> Result<()> {
        let mut stmt = db.prepare(
            "SELECT symbol,data FROM deferred WHERE substr(symbol,1,2) IN ('r-','G+','G#')",
        )?;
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

        Ok(())
    }
}
