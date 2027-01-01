//! Resolve quoted includes against the selected snapshot, never the checkout.
use super::{LAYERS, field};
use crate::Search;
use anyhow::Result;
use rusqlite::OptionalExtension;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Component, Path, PathBuf},
};

const MAX_PATHS: usize = 256;

fn relative(dir: &Path, path: &str) -> Option<PathBuf> {
    let mut base = dir.to_owned();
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
pub(super) struct Graph {
    files: Option<HashMap<PathBuf, i64>>,
    children: HashMap<PathBuf, Option<BTreeSet<PathBuf>>>,
    pub cutoffs: usize,
}

impl Graph {
    // Load the path directory only if a lookup needs a second hop or root
    // fallback. The files table is indexed by snapshot and blob, not path.
    fn files(&mut self, search: &Search) -> Result<&HashMap<PathBuf, i64>> {
        if self.files.is_none() {
            let mut stmt = search.db.prepare_cached(&format!(
                "{LAYERS}
                SELECT f.path,f.blob FROM layers CROSS JOIN files f
                WHERE f.snapshot=layers.id AND (layers.id=?1 OR NOT EXISTS
                (SELECT 1 FROM invalidated i WHERE i.snapshot=?1 AND i.path=f.path))"
            ))?;
            let entries = stmt.query_map([search.id], |r| {
                Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?))
            })?;
            self.files = Some(entries.collect::<rusqlite::Result<_>>()?);
        }
        Ok(self.files.as_ref().unwrap())
    }

    fn decode(
        &mut self,
        search: &Search,
        caller: &Path,
        mut data: &[u8],
    ) -> Result<Option<BTreeSet<PathBuf>>> {
        let dir = caller.parent().unwrap_or(Path::new(""));
        let mut paths = BTreeSet::new();
        let mut bytes = Vec::new();
        while !data.is_empty() {
            let prefix = usize::from(data[0]);
            anyhow::ensure!(prefix <= bytes.len(), "invalid include path prefix");
            bytes.truncate(prefix);
            data = &data[1..];
            bytes.extend_from_slice(field(&mut data)?);
            let spec = std::str::from_utf8(&bytes)?;
            let Some(mut file) = relative(dir, spec) else {
                continue;
            };
            if search.cpp_include_root
                && !self.files(search)?.contains_key(&file)
                && let Some(root) = relative(Path::new(""), spec)
            {
                file = root;
            }
            paths.insert(file);
            if paths.len() > MAX_PATHS {
                return Ok(None);
            }
        }
        Ok(Some(paths))
    }

    fn children(&mut self, search: &Search, path: &Path) -> Result<Option<&BTreeSet<PathBuf>>> {
        if !self.children.contains_key(path) {
            let resolved = if let Some(&blob) = self.files(search)?.get(path) {
                let data = search
                    .db
                    .prepare_cached("SELECT data FROM deferred WHERE symbol='Ci' AND blob=?")?
                    .query_row([blob], |row| row.get::<_, Vec<u8>>(0))
                    .optional()?
                    .unwrap_or_default();
                self.decode(search, path, &data)?
            } else {
                Some(BTreeSet::new())
            };
            self.children.insert(path.into(), resolved);
        }
        Ok(self.children[path].as_ref())
    }

    pub fn visible<'a>(
        &mut self,
        search: &Search,
        caller: &str,
        data: &[u8],
        aliases: &'a BTreeMap<PathBuf, BTreeSet<String>>,
    ) -> Result<Option<BTreeSet<&'a String>>> {
        let Some(direct) = self.decode(search, Path::new(caller), data)? else {
            self.cutoffs += 1;
            return Ok(None);
        };
        let mut found = BTreeSet::new();
        for path in &direct {
            if let Some(types) = aliases.get(path) {
                found.extend(types);
            }
        }
        if !found.is_empty() {
            return Ok(Some(found));
        }
        let mut seen = direct.clone();
        seen.insert(caller.into());
        for path in &direct {
            if path == Path::new(caller) {
                continue;
            }
            let Some(children) = self.children(search, path)? else {
                self.cutoffs += 1;
                return Ok(None);
            };
            for child in children {
                if !seen.insert(child.clone()) {
                    continue;
                }
                if seen.len() > MAX_PATHS + 1 {
                    self.cutoffs += 1;
                    return Ok(None);
                }
                if let Some(types) = aliases.get(child) {
                    found.extend(types);
                }
            }
        }
        Ok(Some(found))
    }
}
