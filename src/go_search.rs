//! Join file-local Go tags with package membership at the selected revision.
use crate::{Hits, Search, lines, syntax::go};
use anyhow::Result;
use rusqlite::params;
use std::collections::{HashMap, HashSet};

struct Packages {
    modules: HashMap<String, String>,
}

impl Packages {
    fn load(search: &Search) -> Result<Self> {
        let mut stmt = search.db.prepare(
            "WITH layers(id) AS (
            SELECT ?1 UNION ALL SELECT base FROM deltas WHERE snapshot=?1
        )
        SELECT f.path,g.name FROM layers CROSS JOIN go_names g CROSS JOIN files f
        WHERE g.module=1 AND f.snapshot=layers.id AND f.blob=g.blob
        AND (layers.id=?1 OR NOT EXISTS
            (SELECT 1 FROM invalidated i WHERE i.snapshot=?1 AND i.path=f.path))",
        )?;
        let modules = stmt
            .query_map([search.id], |r| {
                let path: String = r.get(0)?;
                Ok((directory(&path).to_owned(), r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self { modules })
    }

    fn import_path(&self, dir: &str) -> String {
        if let Some((_, path)) = dir.rsplit_once("/vendor/") {
            return path.into();
        }
        if let Some(path) = dir.strip_prefix("vendor/") {
            return path.into();
        }
        let mut base = dir;
        loop {
            if let Some(module) = self.modules.get(base) {
                let tail = dir[base.len()..].trim_start_matches('/');
                return if tail.is_empty() {
                    module.clone()
                } else {
                    format!("{module}/{tail}")
                };
            }
            if base.is_empty() {
                return dir.to_owned();
            }
            base = directory(base);
        }
    }
}

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

// A.B can be a package function or a method on a type in any package.
// Try both interpretations, preserving dots in the module's domain name.
pub fn search(search: &Search, symbol: &str, def: bool) -> Result<Hits> {
    let packages = Packages::load(search)?;
    let mut hits = vec![];
    let Some((prefix, last)) = symbol.rsplit_once('.') else {
        return Ok(hits);
    };
    let mut targets = vec![(Some(prefix), last)];
    if let Some((pkg, receiver)) = prefix.rsplit_once('.') {
        if !receiver.contains('/') {
            targets.push((Some(pkg), &symbol[pkg.len() + 1..]));
        }
    } else if !prefix.contains('/') {
        targets.push((None, symbol));
    }
    let mut package = search
        .db
        .prepare("SELECT name FROM go_names WHERE blob=?")?;
    let mut stmt = search.db.prepare(include_str!("search.sql"))?;
    for (qualifier, local) in targets {
        let key = go::key(local, None);
        search.db.execute("DELETE FROM matches", [])?;
        if local.contains('.') {
            search.extra(&format!("{}{key}", go::INTERFACE), true)?;
        }
        if search.compressed {
            crate::blocks::lookup(search.db, &key, true, search.jobs)?;
        }
        let mut rows = stmt.query(params![search.id, key, true, false])?;
        let mut allowed = HashSet::new();
        let mut imports = HashSet::new();
        while let Some(row) = rows.next()? {
            let file: String = row.get(0)?;
            let pkg: String = package.query_row([row.get::<_, i64>(2)?], |r| r.get(0))?;
            let dir = directory(&file);
            let path = packages.import_path(dir);
            if qualifier.is_some_and(|q| q != pkg && q != path) {
                continue;
            }
            if def {
                hits.push((file, lines::unpack(row.get_ref(1)?)?));
            } else {
                allowed.insert((dir.to_owned(), pkg));
                if !path.is_empty() {
                    imports.insert(path);
                }
            }
        }
        drop(rows);
        if allowed.is_empty() {
            continue;
        }
        chained(search, local, &allowed, &mut hits)?;
        search.db.execute("DELETE FROM matches", [])?;
        if search.compressed {
            crate::blocks::lookup(search.db, &key, false, search.jobs)?;
        }
        let mut rows = stmt.query(params![search.id, key, false, true])?;
        while let Some(row) = rows.next()? {
            let file: String = row.get(0)?;
            let pkg: String = package.query_row([row.get::<_, i64>(2)?], |r| r.get(0))?;
            if allowed.contains(&(directory(&file).to_owned(), pkg)) {
                hits.push((file, lines::unpack(row.get_ref(1)?)?));
            }
        }
        drop(rows);
        // Imported calls carry the literal import path, independent of its alias.
        search.db.execute("DELETE FROM matches", [])?;
        for path in imports {
            search.extra(&go::key(local, Some(&path)), false)?;
        }
        let mut rows = stmt.query(params![search.id, "", false, true])?;
        while let Some(row) = rows.next()? {
            hits.push((row.get(0)?, lines::unpack(row.get_ref(1)?)?));
        }
    }
    Ok(hits)
}

// Go package identity includes the directory even for unqualified searches.
// A test package in the same directory is a separate namespace.
fn chained(
    search: &Search,
    local: &str,
    allowed: &HashSet<(String, String)>,
    hits: &mut Hits,
) -> Result<()> {
    use crate::type_resolution::{arguments, base, substitute};
    let Some((wanted, last)) = local.split_once('.') else {
        return Ok(());
    };
    let mut cache = HashMap::new();
    for site in crate::deferred::rows(search, 'G', last, false)? {
        let pkg = (directory(&site.file).to_owned(), site.package);
        if !allowed.contains(&pkg) {
            continue;
        }
        let mut parts = site.source.split(';');
        let mut owner = parts.next().unwrap().to_owned();
        for op in parts {
            let key = if owner.is_empty() {
                base(op).to_owned()
            } else {
                format!("{}.{}", base(&owner), base(op))
            };
            if !cache.contains_key(&key) {
                let mut signatures = HashMap::new();
                for row in crate::deferred::rows(search, 'G', &key, true)? {
                    let signature = signatures
                        .entry((directory(&row.file).to_owned(), row.package))
                        .or_insert_with(|| Some(row.source.clone()));
                    if signature.as_ref() != Some(&row.source) {
                        *signature = None;
                    }
                }
                cache.insert(key.clone(), signatures);
            }
            let Some(Some(template)) = cache[&key].get(&pkg) else {
                owner.clear();
                break;
            };
            owner = substitute(template, &arguments(&owner), Some(&arguments(op)));
        }
        if base(&owner) == wanted {
            hits.push((site.file, site.lines));
        }
    }
    Ok(())
}
