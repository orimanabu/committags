//! Resolve a recipe relative to the module that owns each declaration.
//! The same blob can have different module paths in different Cargo targets.
use super::Graph;
use crate::{
    Hits, Lookup, Search, deferred,
    syntax::rust_scopes,
    type_resolution::{arguments, base, substitute},
};
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Clone)]
struct Location {
    root: usize,
    module: String,
}

// Only layout changes can affect the routes. An ordinary edit in a leaf
// reuses the base, including when the signature or its call sites change.
pub fn index_routes(
    db: &Connection,
    id: i64,
    base: Option<i64>,
    paths_changed: bool,
) -> Result<()> {
    if !paths_changed {
        let changed: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM files f JOIN rust_links l ON l.blob=f.blob WHERE f.snapshot=?1)
            OR EXISTS(SELECT 1 FROM rust_links l CROSS JOIN files f JOIN invalidated i ON i.path=f.path
                WHERE f.blob=l.blob AND f.snapshot=?2 AND i.snapshot=?1)",
            params![id, base],
            |r| r.get(0),
        )?;
        if !changed {
            return Ok(());
        }
    }
    let graph = Graph::load(db, id)?;
    let mut old = HashMap::<String, Vec<u8>>::new();
    if let Some(base) = base {
        let mut stmt = db.prepare("SELECT root,data FROM rust_routes WHERE snapshot=?")?;
        for pair in stmt.query_map([base], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (root, data) = pair?;
            old.insert(root, data);
        }
    }
    let mut insert = db.prepare("INSERT INTO rust_routes VALUES(?,?,?)")?;
    for path in &graph.roots {
        if !graph.files.contains_key(path) {
            continue;
        }
        let root = path.to_str().context("invalid Rust root")?;
        let dir = path.parent().unwrap();
        let mut todo = vec![(path.clone(), String::new())];
        let mut seen = HashSet::new();
        let mut paths = Vec::new();
        while let Some((file, module)) = todo.pop() {
            let Some(blob) = graph.files.get(&file) else {
                continue;
            };
            let repeated = graph.links.contains_key(blob) && !seen.insert(file.clone());
            if !repeated {
                graph.children(&file, module.is_empty(), |name, child| {
                    todo.push((child, qualify(&module, name)))
                });
            }
            paths.push((file, module, repeated));
        }
        paths.sort_unstable();
        let mut data = String::new();
        for (file, module, repeated) in paths {
            let relative = match file.strip_prefix(dir) {
                Ok(p) => p,
                Err(_) => {
                    data.push('/');
                    file.as_path()
                }
            };
            data.push_str(relative.to_str().context("invalid Rust path")?);
            data.push('\0');
            if repeated {
                data.push('!');
            }
            data.push_str(&module);
            data.push('\0');
        }
        if old.remove(root).as_deref() != Some(data.as_bytes()) {
            insert.execute(params![id, root, data.as_bytes()])?;
        }
    }
    for root in old.keys() {
        insert.execute(params![id, root, &[] as &[u8]])?;
    }
    Ok(())
}

const ROUTES: &str = "SELECT root,data FROM rust_routes WHERE snapshot=?1
    UNION ALL SELECT root,data FROM rust_routes b
    WHERE snapshot=(SELECT base FROM deltas WHERE snapshot=?1)
    AND NOT EXISTS (SELECT 1 FROM rust_routes d WHERE d.snapshot=?1 AND d.root=b.root)";

fn file_path(dir: &Path, relative: &str) -> PathBuf {
    match relative.strip_prefix('/') {
        Some(absolute) => PathBuf::from(absolute),
        None => dir.join(relative),
    }
}

fn locations(
    search: &Search,
    definitions: &HashSet<PathBuf>,
) -> Result<HashMap<PathBuf, Vec<Location>>> {
    let mut result = HashMap::<PathBuf, Vec<Location>>::new();
    let mut stmt = search.db.prepare_cached(ROUTES)?;
    let mut rows = stmt.query([search.id])?;
    let mut root = 0;
    while let Some(row) = rows.next()? {
        let dir = Path::new(row.get_ref(0)?.as_str()?).parent().unwrap();
        let data = std::str::from_utf8(row.get_ref(1)?.as_blob()?)?;
        // A substring hit is only a prefilter. Check exact paths afterwards.
        if data.is_empty()
            || !definitions
                .iter()
                .any(|file| data.contains(file.strip_prefix(dir).unwrap_or(file).to_str().unwrap()))
        {
            continue;
        }
        root += 1;
        let mut pairs = data.split_terminator('\0');
        while let Some(relative) = pairs.next() {
            let module = pairs.next().context("missing Rust module")?;
            result
                .entry(file_path(dir, relative))
                .or_default()
                .push(Location {
                    root,
                    module: module.trim_start_matches('!').into(),
                });
        }
    }
    Ok(result)
}

type DirectHits = (Hits, HashSet<PathBuf>);

pub(super) fn direct(
    db: &Connection,
    id: i64,
    key: &str,
    rooted: bool,
    definitions: &mut impl FnMut(&str) -> Result<Hits>,
    references: bool,
) -> Result<Option<DirectHits>> {
    let mut stmt = db.prepare_cached(ROUTES)?;
    let mut rows = stmt.query([id])?;
    let mut matches = HashMap::<&str, HashMap<String, Vec<u32>>>::new();
    let mut hits = vec![];
    let mut callers = HashSet::new();
    while let Some(row) = rows.next()? {
        let dir = Path::new(row.get_ref(0)?.as_str()?).parent().unwrap();
        let data = std::str::from_utf8(row.get_ref(1)?.as_blob()?)?;
        let mut pairs = data.split_terminator('\0');
        let mut relevant = false;
        while let Some(relative) = pairs.next() {
            let module = pairs.next().context("missing Rust module")?;
            let rest = if module.is_empty() {
                if !rooted {
                    continue;
                }
                key
            } else {
                let Some(rest) = key
                    .strip_prefix(module.trim_start_matches('!'))
                    .and_then(|s| s.strip_prefix("::"))
                else {
                    continue;
                };
                if module.starts_with('!') {
                    return Ok(None);
                }
                rest
            };
            if !matches.contains_key(rest) {
                let mut found = HashMap::<String, Vec<u32>>::new();
                for (file, lines) in definitions(rest)? {
                    found.entry(file).or_default().extend(lines);
                }
                matches.insert(rest, found);
            }
            let path = file_path(dir, relative);
            if let Some((file, lines)) = matches[rest].get_key_value(path.to_str().unwrap()) {
                relevant = true;
                hits.push((file.clone(), lines.clone()));
            }
        }
        if relevant && references {
            callers.extend(
                data.split_terminator('\0')
                    .step_by(2)
                    .map(|s| file_path(dir, s)),
            );
        }
    }
    Ok(Some((hits, callers)))
}

fn qualify(mut module: &str, mut name: &str) -> String {
    if let Some(path) = name.strip_prefix("crate::") {
        return path.into();
    }
    while let Some(path) = name.strip_prefix("super::") {
        module = module.rsplit_once("::").map_or("", |(p, _)| p);
        name = path;
    }
    if name == "!seq"
        || module.is_empty()
        || name.is_empty()
        || name.starts_with(['@', '^', '?', '%'])
    {
        name.into()
    } else {
        format!("{module}::{name}")
    }
}

fn bind(module: &str, ty: &str) -> String {
    let mut out = String::new();
    for part in ty.split_inclusive(['<', '>', ',']) {
        let name = part.trim_end_matches(['<', '>', ',']);
        out.push_str(&qualify(module, name));
        out.push_str(&part[name.len()..]);
    }
    out
}

type Signatures = HashMap<(usize, String), Option<String>>;

fn signatures(
    search: &Search,
    locations: &HashMap<PathBuf, Vec<Location>>,
    name: &str,
) -> Result<Signatures> {
    let mut results = HashMap::new();
    for row in deferred::rows(search, 'r', name, true)? {
        let Some((path, ty)) = row.source.split_once('=') else {
            continue;
        };
        for loc in locations.get(Path::new(&row.file)).into_iter().flatten() {
            let key = (loc.root, qualify(&loc.module, path));
            let value = bind(&loc.module, ty);
            let entry = results.entry(key).or_insert_with(|| Some(value.clone()));
            if entry.as_ref() != Some(&value) {
                *entry = None;
            }
        }
    }
    Ok(results)
}

pub fn references(search: &Search, key: &str, rooted: bool) -> Result<Hits> {
    let (wanted, last) = key.rsplit_once("::").unwrap();
    let sites = deferred::rows(search, 'r', last, false)?;
    if sites.is_empty() {
        return Ok(vec![]);
    }
    let mut definitions = vec![];
    let mut paths = HashSet::new();
    // Check both inline and file-backed owners against a real definition.
    let mut relative = key;
    loop {
        for (file, _) in search.lookup(relative, true, Lookup::FileDefinition)? {
            paths.insert(PathBuf::from(&file));
            definitions.push((file, relative.rsplit_once("::").unwrap().0));
        }
        let Some((_, tail)) = relative.split_once("::") else {
            break;
        };
        if !tail.contains("::") {
            break;
        }
        relative = tail;
    }
    if paths.is_empty() {
        return Ok(vec![]);
    }
    let locations = locations(search, &paths)?;
    let mut targets = HashSet::new();
    for (file, relative) in definitions {
        for loc in locations.get(Path::new(&file)).into_iter().flatten() {
            let name = qualify(&loc.module, relative);
            if name == wanted || (!rooted && !wanted.contains("::") && relative == wanted) {
                targets.insert((loc.root, name));
            }
        }
    }
    if targets.is_empty() {
        return Ok(vec![]);
    }
    let mut cache = HashMap::new();
    let mut hits = vec![];
    for site in sites {
        'location: for loc in locations.get(Path::new(&site.file)).into_iter().flatten() {
            let mut parts = site.source.split(';');
            let mut owner = bind(&loc.module, parts.next().unwrap());
            for op in parts {
                if let Some(element) = rust_scopes::project(&owner, op) {
                    owner = element;
                    continue;
                }
                if matches!(op, rust_scopes::INDEX | rust_scopes::TRY) {
                    continue 'location;
                }
                let call = if owner.is_empty() {
                    qualify(&loc.module, base(op))
                } else {
                    format!("{}::{}", base(&owner), base(op))
                };
                let leaf = call.rsplit("::").next().unwrap();
                if !cache.contains_key(leaf) {
                    cache.insert(leaf.to_owned(), signatures(search, &locations, leaf)?);
                }
                let Some(Some(template)) = cache[leaf].get(&(loc.root, call.clone())) else {
                    continue 'location;
                };
                if template == "%this" {
                    if owner.is_empty() {
                        let Some((ty, _)) = call.rsplit_once("::") else {
                            continue 'location;
                        };
                        owner = ty.into();
                    }
                } else {
                    owner = substitute(
                        template,
                        &arguments(&owner),
                        Some(&arguments(&bind(&loc.module, op))),
                    );
                }
            }
            if targets.contains(&(loc.root, base(&owner).to_owned())) {
                hits.push((site.file, site.lines));
                break;
            }
        }
    }
    Ok(hits)
}
