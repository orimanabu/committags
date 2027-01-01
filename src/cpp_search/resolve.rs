//! Resolve lexical candidates and direct quoted includes in one Git tree.
use super::{ACTIVE, LAYERS, field, records, split};
use crate::{Hits, Search, lines};
use anyhow::{Context, Result};
use rusqlite::params;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

fn text<'a>(data: &mut &'a [u8]) -> Result<&'a str> {
    Ok(std::str::from_utf8(field(data)?)?)
}

fn expand<'a>(
    search: &Search,
    blob: i64,
    cache: &'a mut Option<Vec<u8>>,
    name: &'a str,
) -> Result<&'a str> {
    let Some(offset) = name.strip_prefix('@') else {
        return Ok(name);
    };
    if cache.is_none() {
        *cache = Some(
            search
                .db
                .prepare_cached("SELECT data FROM deferred WHERE symbol='Cs' AND blob=?")?
                .query_row([blob], |row| row.get(0))?,
        );
    }
    let mut data = cache
        .as_deref()
        .unwrap()
        .get(offset.parse::<usize>()?..)
        .context("invalid C++ scope offset")?;
    text(&mut data)
}

fn matches_owner(query: &str, owner: &str) -> bool {
    query == owner || (!query.contains("::") && split(owner).1 == query)
}

fn enclosing(mut scope: &str, mut test: impl FnMut(&str) -> bool) -> Option<&str> {
    loop {
        if test(scope) {
            return Some(scope);
        }
        if scope.is_empty() {
            return None;
        }
        scope = split(scope).0;
    }
}

pub(super) fn calls(search: &Search, owner: &str, member: &str) -> Result<Option<Hits>> {
    let mut declared = BTreeSet::new();
    let mut definitions = BTreeSet::new();
    records(search, &format!("C#{member}"), |blob, mut data| {
        let mut cache = None;
        while !data.is_empty() {
            let entry = text(&mut data)?;
            if let Some(name) = entry.strip_prefix('d') {
                let name = expand(search, blob, &mut cache, name)?;
                definitions.insert(name.to_owned());
                declared.insert(name.to_owned());
            } else if let Some(name) = entry.strip_prefix('p') {
                let name = expand(search, blob, &mut cache, name)?;
                declared.insert(name.to_owned());
            }
        }
        Ok(())
    })?;
    if !definitions.iter().any(|s| matches_owner(owner, s)) {
        return Ok(None);
    }
    let (ns, short) = split(owner);
    let mut scopes = BTreeSet::new();
    if !ns.is_empty() {
        records(search, &format!("Ct{short}"), |_, mut data| {
            while !data.is_empty() {
                scopes.insert(text(&mut data)?.to_owned());
            }
            Ok(())
        })?;
    }
    let mut hits = vec![];
    records(search, &format!("C?{member}"), |blob, mut data| {
        let mut found = vec![];
        let mut cache = None;
        while !data.is_empty() {
            let scope = expand(search, blob, &mut cache, text(&mut data)?)?;
            let receiver = text(&mut data)?;
            let rows = text(&mut data)?;
            let matched = if receiver.is_empty() {
                enclosing(scope, |s| declared.contains(s))
                    .is_some_and(|s| definitions.contains(s) && matches_owner(owner, s))
            } else {
                receiver == short
                    && !ns.is_empty()
                    && definitions.contains(owner)
                    && enclosing(scope, |s| scopes.contains(s)) == Some(ns)
            };
            if matched {
                for line in rows.split(',') {
                    found.push(line.parse::<u32>()?);
                }
            }
        }
        if !found.is_empty() {
            for path in paths(search, blob)? {
                hits.push((path, found.clone()));
            }
        }
        Ok(())
    })?;
    Ok(Some(hits))
}

fn paths(search: &Search, blob: i64) -> Result<Vec<String>> {
    let mut stmt = search.db.prepare_cached(&format!(
        "{LAYERS}, t(blob) AS (VALUES(?2))
         SELECT f.path FROM layers CROSS JOIN t CROSS JOIN files f WHERE 1 {ACTIVE}"
    ))?;
    Ok(stmt
        .query_map(params![search.id, blob], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn relative(caller: &str, path: &str) -> Option<PathBuf> {
    let mut base = Path::new(caller).parent()?.to_owned();
    for part in Path::new(path).components() {
        match part {
            Component::CurDir => {}
            Component::Normal(name) => base.push(name),
            Component::ParentDir if base.pop() => {}
            _ => return None,
        }
    }
    Some(base)
}

#[derive(Default)]
pub(super) struct Targets {
    files: BTreeMap<PathBuf, BTreeSet<String>>,
    all: BTreeSet<String>,
    macro_alias: bool,
}
impl Targets {
    pub fn load(search: &Search, alias: &str) -> Result<Self> {
        let mut targets = Self::default();
        records(search, &format!("C={alias}"), |id, mut data| {
            let files = paths(search, id)?;
            while !data.is_empty() {
                let ty = text(&mut data)?;
                targets.all.insert(ty.to_owned());
                for path in &files {
                    targets
                        .files
                        .entry(path.into())
                        .or_default()
                        .insert(ty.to_owned());
                }
            }
            Ok(())
        })?;
        records(search, &format!("Cm{alias}"), |_, _| {
            targets.macro_alias = true;
            Ok(())
        })?;
        Ok(targets)
    }

    pub fn unique(&self) -> bool {
        self.all.len() == 1
    }

    pub fn append(
        &self,
        search: &Search,
        alias: &str,
        member: &str,
        wanted: &str,
        hits: &mut Hits,
    ) -> Result<()> {
        search.db.execute("DELETE FROM matches", [])?;
        if search.compressed {
            search.extra(&format!("{alias}::{member}"), false)?;
        } else {
            super::postings(search, Some(alias), member, false, true)?;
        }
        // Identical blobs can include different files at different paths.
        let mut includes = search.db.prepare_cached(&format!(
            "{LAYERS} SELECT f.path,t.line,i.data FROM layers CROSS JOIN matches t
             CROSS JOIN files f LEFT JOIN deferred i ON i.blob=t.blob AND i.symbol='Ci'
             WHERE t.def=0 {ACTIVE}"
        ))?;
        let mut rows = includes.query([search.id])?;
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            let mut targets = BTreeSet::new();
            let mut quoted = false;
            if let Some(mut data) = row.get_ref(2)?.as_blob_or_null()? {
                while !data.is_empty() {
                    quoted = true;
                    let spec = text(&mut data)?;
                    if let Some(file) = relative(&path, spec)
                        && let Some(types) = self.files.get(&file)
                    {
                        targets.extend(types.iter());
                    }
                }
            }
            if targets.is_empty() && (!quoted || self.macro_alias) {
                targets.extend(&self.all);
            }
            if targets.len() == 1 && targets.iter().any(|target| matches_owner(wanted, target)) {
                hits.push((path, lines::unpack(row.get_ref(1)?)?));
            }
        }
        Ok(())
    }
}
