//! Resolve lexical candidates and direct quoted includes in one Git tree.
use super::{ACTIVE, LAYERS, field, records, split};
use crate::{Hits, Search, lines};
use anyhow::{Context, Result};
use rusqlite::params;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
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
    pub(super) base_cycles: usize,
    pub(super) base_cutoffs: usize,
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

    // Resolve each return type relative to its own declaration. The second
    // method must belong to the intermediate type, not an enclosing namespace.
    fn chain(&mut self, search: &Search, scope: &str, recipe: &str) -> Result<Option<String>> {
        let Some((factory, rest)) = recipe.split_once("()") else {
            return Ok(None);
        };
        let Some((ns, ret)) = self.resolve(search, 'r', scope, factory)? else {
            return Ok(None);
        };
        let Some(ty) = self.return_target(search, &ns, &ret, rest.starts_with("->"))? else {
            return Ok(None);
        };
        if rest.is_empty() || rest == "->" {
            return Ok(Some(ty));
        }
        let Some(next) = rest.strip_prefix("->").or_else(|| rest.strip_prefix('.')) else {
            return Ok(None);
        };
        let Some((method, op)) = next.split_once("()") else {
            return Ok(None);
        };
        let Some(types) = self.load(search, 'r', method)?.get(&ty) else {
            return Ok(None);
        };
        if types.len() != 1 {
            return Ok(None);
        }
        let ret = types.first().unwrap().clone();
        self.return_target(search, &ty, &ret, op == "->")
    }

    fn return_target(
        &mut self,
        search: &Search,
        scope: &str,
        ret: &str,
        arrow: bool,
    ) -> Result<Option<String>> {
        if let Some(inner) = ret.strip_prefix("->") {
            if !arrow {
                return Ok(None);
            }
            self.target(search, scope, inner)
        } else {
            self.target(search, scope, ret)
        }
    }

    fn method(
        &mut self,
        search: &Search,
        declared: &BTreeSet<String>,
        mut ty: String,
    ) -> Result<Option<String>> {
        // Bound cycles and malformed inheritance graphs.
        let mut visited = Vec::new();
        for step in 0..16 {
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
            if next == ty || visited.contains(&next) {
                self.base_cycles += 1;
                break;
            }
            if step == 15 {
                self.base_cutoffs += 1;
                break;
            }
            visited.push(ty);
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
    resolver: &mut Resolver,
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
                let ty = if receiver.contains("()") {
                    resolver.chain(search, scope, receiver)?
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
        graph: &mut super::includes::Graph,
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
            let data = row.get_ref(2)?.as_blob_or_null()?;
            let targets = if let Some(data) = data.filter(|_| !(self.macro_alias && self.unique()))
            {
                let Some(mut visible) = graph.visible(search, &path, data, &self.files)? else {
                    continue;
                };
                if visible.is_empty() && self.macro_alias {
                    visible.extend(&self.all);
                }
                visible
            } else {
                self.all.iter().collect()
            };
            if targets.len() == 1 && targets.iter().any(|target| matches_owner(wanted, target)) {
                hits.push((path, lines::unpack(row.get_ref(1)?)?));
            }
        }
        Ok(())
    }
}
