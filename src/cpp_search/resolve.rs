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

pub(super) fn expand<'a>(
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

// Load only the names encountered while resolving this member in the
// selected tree. Conflicting declarations cannot determine a unique type.
type Relations = BTreeMap<String, BTreeSet<String>>;
#[derive(Default)]
pub(super) struct Resolver {
    names: BTreeMap<String, Relations>,
}

impl Resolver {
    fn load(&mut self, search: &Search, kind: char, name: &str) -> Result<&Relations> {
        let key = format!("C{kind}{name}");
        if !self.names.contains_key(&key) {
            let mut entries = Relations::new();
            records(search, &key, |blob, mut data| {
                let mut cache = None;
                while !data.is_empty() {
                    let scope = expand(search, blob, &mut cache, text(&mut data)?)?;
                    let ty = if kind == 't' { "" } else { text(&mut data)? };
                    entries.entry(scope.into()).or_default().insert(ty.into());
                }
                Ok(())
            })?;
            self.names.insert(key.clone(), entries);
        }
        Ok(&self.names[&key])
    }

    fn resolve(
        &mut self,
        search: &Search,
        kind: char,
        scope: &str,
        name: &str,
    ) -> Result<Option<(String, String)>> {
        let (ns, short) = split(name);
        let entries = self.load(search, kind, short)?;
        let mut prefix = if name.starts_with("::") { "" } else { scope };
        loop {
            let parent = match (prefix, ns) {
                ("", _) => ns.to_owned(),
                (_, "") => prefix.to_owned(),
                _ => format!("{prefix}::{ns}"),
            };
            if let Some(types) = entries.get(&parent) {
                return Ok((types.len() == 1).then(|| (parent, types.first().unwrap().clone())));
            }
            if prefix.is_empty() {
                return Ok(None);
            }
            prefix = split(prefix).0;
        }
    }

    pub(super) fn target(
        &mut self,
        search: &Search,
        scope: &str,
        name: &str,
    ) -> Result<Option<String>> {
        let Some((parent, _)) = self.resolve(search, 't', scope, name)? else {
            return Ok(None);
        };
        let short = split(name).1;
        Ok(Some(if parent.is_empty() {
            short.to_owned()
        } else {
            format!("{parent}::{short}")
        }))
    }

    fn method(
        &mut self,
        search: &Search,
        declared: &BTreeSet<String>,
        mut ty: String,
    ) -> Result<Option<String>> {
        // Bound cycles and malformed inheritance graphs.
        for _ in 0..16 {
            if declared.contains(&ty) {
                return Ok(Some(ty));
            }
            let (ns, short) = split(&ty);
            let Some(bases) = self.load(search, 'b', short)?.get(ns) else {
                break;
            };
            if bases.len() != 1 {
                break;
            }
            let base = bases.first().unwrap().clone();
            let Some(next) = self.target(search, ns, &base)? else {
                break;
            };
            ty = next;
        }
        Ok(None)
    }
}

pub(super) fn append_rows(search: &Search, blob: i64, rows: &str, hits: &mut Hits) -> Result<()> {
    let found = rows
        .split(',')
        .map(str::parse::<u32>)
        .collect::<Result<Vec<_>, _>>()?;
    for path in paths(search, blob)? {
        hits.push((path, found.clone()));
    }
    Ok(())
}

pub(super) fn calls(
    search: &Search,
    owner: &str,
    member: &str,
    fields: &mut Vec<(i64, String, String)>,
) -> Result<Option<Hits>> {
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
    let mut resolver = Resolver::default();
    let mut hits = vec![];
    records(search, &format!("C?{member}"), |blob, mut data| {
        let mut found = vec![];
        let mut cache = None;
        while !data.is_empty() {
            let scope = expand(search, blob, &mut cache, text(&mut data)?)?;
            let receiver = text(&mut data)?;
            let rows = text(&mut data)?;
            // Delay field matching until reverse aliases are known. This uses
            // the same member lookup for every possible field receiver.
            if receiver.starts_with('.') {
                fields.push((blob, format!("{scope}{receiver}"), rows.to_owned()));
                continue;
            }
            let target = if receiver.is_empty() {
                let mut current = scope;
                loop {
                    let method = resolver.method(search, &declared, current.into())?;
                    if method.is_some() || current.is_empty() {
                        break method;
                    }
                    current = split(current).0;
                }
            } else {
                let ty = if let Some(factory) = receiver.strip_suffix("()") {
                    if let Some((ns, ret)) = resolver.resolve(search, 'r', scope, factory)? {
                        resolver.target(search, &ns, &ret)?
                    } else {
                        None
                    }
                } else {
                    resolver.target(search, scope, receiver)?
                };
                match ty {
                    Some(ty) => resolver.method(search, &declared, ty)?,
                    None => None,
                }
            };
            let matched =
                target.is_some_and(|s| definitions.contains(&s) && matches_owner(owner, &s));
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
                let ty = if let Some(name) = ty.strip_prefix('#') {
                    targets.macro_alias = true;
                    name
                } else {
                    ty
                };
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
                let mut path_bytes = Vec::new();
                while !data.is_empty() {
                    quoted = true;
                    let prefix = usize::from(data[0]);
                    anyhow::ensure!(prefix <= path_bytes.len(), "invalid include path prefix");
                    path_bytes.truncate(prefix);
                    data = &data[1..];
                    path_bytes.extend_from_slice(field(&mut data)?);
                    let spec = std::str::from_utf8(&path_bytes)?;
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
