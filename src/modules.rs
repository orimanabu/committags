//! Persist language metadata and resolve Rust module paths from committed files.
use crate::snapshot::{self, LAYERS, VISIBLE};
use anyhow::Result;
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use tree_sitter::Node;

pub(crate) mod exports;

pub enum Link {
    Deferred {
        blob: i64,
        key: String,
        data: Vec<u8>,
    },
    JavaContext {
        blob: i64,
        slot: usize,
        scopes: String,
    },
    JavaNested {
        blob: i64,
        owner: String,
        name: String,
        access: String,
    },
    JavaReturn {
        blob: i64,
        owner: String,
        method: String,
        result: String,
    },
    JavaChain {
        blob: i64,
        owner: String,
        factory: String,
        member: String,
        lines: Vec<u32>,
    },
    JavaParent {
        blob: i64,
        child: String,
        parent: String,
        interface: bool,
    },
    TsManifest {
        blob: i64,
        data: String,
    },
    ScopeEdge {
        blob: i64,
        name: String,
        target: String,
        source: String,
        inherits: bool,
    },
    ScopeSite {
        intern: bool,
        blob: i64,
        symbol: String,
        def: bool,
        source: String,
        lines: Vec<u32>,
    },
    Go {
        blob: i64,
        name: String,
        module: bool,
    },
    Rust {
        blob: i64,
        name: String,
        path: String,
    },
}

fn java_type(db: &Connection, name: &str) -> Result<i64> {
    if name.is_empty() {
        return Ok(0);
    }
    if db
        .prepare_cached("INSERT OR IGNORE INTO java_types(name,simple) VALUES(?,?)")?
        .execute(params![name, name.rsplit('.').next()])?
        != 0
    {
        return Ok(db.last_insert_rowid());
    }
    Ok(db
        .prepare_cached("SELECT id FROM java_types WHERE name=?")?
        .query_row([name], |r| r.get(0))?)
}

impl Link {
    pub fn store(self, db: &Connection) -> Result<()> {
        match self {
            Link::Deferred { blob, key, data } => db
                .prepare_cached("INSERT INTO deferred VALUES(?,?,?)")?
                .execute(params![key, blob, data])?,
            Link::JavaParent {
                blob,
                child,
                parent,
                interface,
            } => {
                let child = java_type(db, &child)?;
                let base = java_type(db, crate::type_resolution::base(&parent))?;
                if parent.contains('<') {
                    db.prepare_cached("INSERT OR IGNORE INTO java_bindings VALUES(?,?,?,?)")?
                        .execute(params![child, base, blob, parent])?;
                }
                db.prepare_cached("INSERT OR IGNORE INTO java_parents VALUES(?,?,?,?)")?
                    .execute(params![child, base, blob, interface])?
            }
            Link::JavaContext { blob, slot, scopes } => db
                .prepare_cached("INSERT OR IGNORE INTO java_contexts VALUES(?,?,?)")?
                .execute(params![blob, slot, scopes])?,
            Link::JavaNested {
                blob,
                owner,
                name,
                access,
            } => db
                .prepare_cached("INSERT OR IGNORE INTO java_nested VALUES(?,?,?,?)")?
                .execute(params![name, java_type(db, &owner)?, blob, access])?,
            Link::JavaReturn {
                blob,
                owner,
                method,
                result,
            } => db
                .prepare_cached("INSERT OR IGNORE INTO java_returns VALUES(?,?,?,?)")?
                .execute(params![
                    java_type(db, &owner)?,
                    method,
                    blob,
                    java_type(db, &result)?
                ])?,
            Link::JavaChain {
                blob,
                owner,
                factory,
                member,
                mut lines,
            } => db
                .prepare_cached("INSERT OR IGNORE INTO java_chains VALUES(?,?,?,?,?)")?
                .execute(params![
                    member,
                    java_type(db, &owner)?,
                    factory,
                    blob,
                    crate::lines::pack(&mut lines)
                ])?,
            Link::TsManifest { blob, data } => db
                .prepare_cached("INSERT INTO ts_manifests VALUES(?,?)")?
                .execute(params![blob, data])?,
            Link::ScopeEdge {
                blob,
                name,
                target,
                source,
                inherits,
            } => db
                .prepare_cached("INSERT OR IGNORE INTO ts_edges VALUES(?,?,?,?,?)")?
                .execute(params![target, name, blob, source, inherits])?,
            Link::ScopeSite {
                intern: _,
                blob,
                symbol,
                def,
                source,
                mut lines,
            } => db
                .prepare_cached("INSERT INTO ts_scopes VALUES(?,?,?,?,?)")?
                .execute(params![
                    symbol,
                    def,
                    blob,
                    source,
                    crate::lines::pack(&mut lines)
                ])?,
            Link::Rust { blob, name, path } => db
                .prepare_cached("INSERT OR IGNORE INTO rust_links VALUES(?,?,?)")?
                .execute(params![blob, name, path])?,
            Link::Go { blob, name, module } => db
                .prepare_cached("INSERT INTO go_names VALUES(?,?,?)")?
                .execute(params![blob, name, module])?,
        };
        Ok(())
    }
}

// A manifest stores target paths and directories relative to its package.
pub fn manifest(source: &[u8], blob: i64, links: &mut Vec<Link>) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let Ok(doc) = text.parse::<toml::Table>() else {
        return;
    };
    let Some(package) = doc.get("package") else {
        return;
    };
    let mut add = |kind: &str, path: &str| {
        links.push(Link::Rust {
            blob,
            name: kind.into(),
            path: path.into(),
        })
    };
    let auto = |key: &str| package.get(key).and_then(toml::Value::as_bool) != Some(false);
    if doc.contains_key("lib") || auto("autolib") {
        add(
            "root",
            doc.get("lib")
                .and_then(|v| v.get("path"))
                .and_then(toml::Value::as_str)
                .unwrap_or("src/lib.rs"),
        );
    }
    if auto("autobins") {
        add("root", "src/main.rs");
    }
    if auto("build") {
        add(
            "root",
            package
                .get("build")
                .and_then(toml::Value::as_str)
                .unwrap_or("build.rs"),
        );
    }
    for (kind, folder, flag) in [
        ("bin", "src/bin", "autobins"),
        ("example", "examples", "autoexamples"),
        ("test", "tests", "autotests"),
        ("bench", "benches", "autobenches"),
    ] {
        if auto(flag) {
            add("dir", folder);
        }
        if let Some(targets) = doc.get(kind).and_then(toml::Value::as_array) {
            for target in targets {
                if let Some(path) = target.get("path").and_then(toml::Value::as_str) {
                    add("root", path);
                } else if let Some(name) = target.get("name").and_then(toml::Value::as_str) {
                    add("root", &format!("{folder}/{name}.rs"));
                    add("root", &format!("{folder}/{name}/main.rs"));
                    if kind == "bin"
                        && package.get("name").and_then(toml::Value::as_str) == Some(name)
                    {
                        add("root", "src/main.rs");
                    }
                }
            }
        }
    }
}

pub fn declarations(root: Node, source: &str, blob: i64, links: &mut Vec<Link>) {
    let mut data = String::new();
    let mut todo = vec![(root, String::new())];
    while let Some((body, prefix)) = todo.pop() {
        let mut path = "";
        for node in body.named_children(&mut body.walk()) {
            exports::collect(node, source, &prefix, &mut data);
            match node.kind() {
                "attribute_item" => {
                    let attr = &source[node.byte_range()];
                    if let Some((key, value)) = attr.split_once('=')
                        && key.trim_start_matches("#[").trim() == "path"
                        && let Some(literal) = value.trim().strip_suffix(']').map(str::trim)
                        && let Some(relative) =
                            literal.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
                    {
                        path = relative;
                    }
                    continue;
                }
                "line_comment" | "block_comment" => continue,
                "mod_item" => {
                    if let Some(id) = node.child_by_field_name("name") {
                        let name = format!(
                            "{prefix}{}",
                            source[id.byte_range()].trim_start_matches("r#")
                        );
                        if let Some(inner) = node.child_by_field_name("body") {
                            todo.push((inner, format!("{name}::")));
                        } else {
                            links.push(Link::Rust {
                                blob,
                                name,
                                path: path.into(),
                            });
                        }
                    }
                }
                _ => {}
            }
            path = "";
        }
    }
    exports::store(blob, data, links);
}

#[derive(Default)]
struct Graph {
    files: HashMap<PathBuf, i64>,
    roots: HashSet<PathBuf>,
    links: HashMap<i64, HashSet<(String, String)>>,
}

impl Graph {
    fn load(db: &Connection, id: i64) -> Result<Self> {
        let mut graph = Self::default();
        let mut stmt = db.prepare(&format!(
            "{LAYERS} SELECT f.path,f.blob,l.name,l.path FROM layers
            JOIN files f ON {VISIBLE} JOIN blobs b ON b.id=f.blob
            LEFT JOIN rust_links l ON l.blob=f.blob AND l.name NOT GLOB '@*'
            WHERE b.ext IN ('rs','toml')"
        ))?;
        let mut rows = stmt.query([id])?;
        let mut dirs = HashSet::new();
        let mut packages = HashSet::new();
        while let Some(row) = rows.next()? {
            let file = PathBuf::from(row.get::<_, String>(0)?);
            let blob = row.get(1)?;
            let name: Option<String> = row.get(2)?;
            if file.ends_with("Cargo.toml") {
                let parent = file.parent().unwrap();
                packages.insert(parent.to_owned());
                if let Some(kind) = name.filter(|s| !s.is_empty())
                    && let Some(p) = snapshot::join(parent, row.get::<_, String>(3)?)
                {
                    if kind == "dir" {
                        dirs.insert(p);
                    } else {
                        graph.roots.insert(p);
                    }
                }
            } else {
                graph.files.insert(file, blob);
                if let Some(name) = name {
                    graph
                        .links
                        .entry(blob)
                        .or_default()
                        .insert((name, row.get(3)?));
                }
            }
        }
        for path in graph.files.keys() {
            let dir = path.parent().unwrap();
            if dirs.contains(dir)
                || (path.ends_with("main.rs") && dir.parent().is_some_and(|p| dirs.contains(p)))
                || ((path.ends_with("lib.rs") || path.ends_with("main.rs"))
                    && !dir.ancestors().any(|p| packages.contains(p)))
            {
                graph.roots.insert(path.clone());
            }
        }
        Ok(graph)
    }

    fn children(&self, file: &Path, root: bool, mut visit: impl FnMut(&str, PathBuf)) {
        let Some(edges) = self.files.get(file).and_then(|id| self.links.get(id)) else {
            return;
        };
        let parent = file.parent().unwrap();
        let folder = if root || file.ends_with("mod.rs") {
            parent.to_owned()
        } else {
            file.with_extension("")
        };
        for (name, attr) in edges {
            let (inline, leaf) = name.rsplit_once("::").unwrap_or(("", name));
            let base = folder.join(inline.replace("::", "/"));
            if attr.is_empty() {
                for child in [
                    base.join(format!("{leaf}.rs")),
                    base.join(leaf).join("mod.rs"),
                ] {
                    visit(name, child);
                }
            } else {
                let dir = if inline.is_empty() { parent } else { &base };
                if let Some(child) = snapshot::join(dir, attr) {
                    visit(name, child);
                }
            }
        }
    }

    // Keep the originating target even when identical files appear in several crates.
    fn candidates<'a>(
        &self,
        key: &'a str,
        rooted: bool,
    ) -> HashMap<&'a str, HashMap<PathBuf, HashSet<&Path>>> {
        let mut result = HashMap::<_, HashMap<_, HashSet<_>>>::new();
        let mut todo: Vec<_> = self
            .roots
            .iter()
            .map(|p| (p.clone(), key, p.as_path()))
            .collect();
        let mut seen = HashSet::new();
        while let Some((file, rest, origin)) = todo.pop() {
            if !self.files.contains_key(&file) || !seen.insert((file.clone(), rest, origin)) {
                continue;
            }
            let root = rest == key;
            if !root || rooted {
                result
                    .entry(rest)
                    .or_default()
                    .entry(file.clone())
                    .or_default()
                    .insert(origin);
            }
            self.children(&file, root, |name, child| {
                if let Some(next) = rest.strip_prefix(name).and_then(|s| s.strip_prefix("::")) {
                    todo.push((child, next, origin));
                }
            });
        }
        result
    }

    fn reachable(&self, roots: HashSet<&Path>) -> HashSet<PathBuf> {
        let mut files = HashSet::new();
        let mut todo: Vec<_> = roots
            .into_iter()
            .map(|root| (root.to_owned(), true))
            .collect();
        while let Some((file, root)) = todo.pop() {
            if !self.files.contains_key(&file) || (!files.insert(file.clone()) && !root) {
                continue;
            }
            self.children(&file, root, |_, child| todo.push((child, false)));
        }
        files
    }
}

pub fn resolve(
    db: &Connection,
    id: i64,
    key: &str,
    rooted: bool,
    mut definitions: impl FnMut(&str) -> Result<crate::Hits>,
    references: bool,
) -> Result<(crate::Hits, HashSet<PathBuf>)> {
    // A two-part unrooted key can only cross a file boundary through
    // a module named by its first part. Stale links merely force a full lookup.
    if !rooted
        && let Some((module, item)) = key.split_once("::")
        && !item.contains("::")
        && !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM rust_links WHERE name=?1)",
            [module],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok((Vec::new(), HashSet::new()));
    }
    if let Some(result) = chains::direct(db, id, key, rooted, &mut definitions, references)? {
        return Ok(result);
    }
    // A cycle or repeated module with children can have more than one path
    // through the same branch. Walk just the requested key in that case.
    let graph = Graph::load(db, id)?;
    let mut hits = Vec::new();
    let mut roots = HashSet::new();
    for (relative, paths) in graph.candidates(key, rooted) {
        for (file, lines) in definitions(relative)? {
            if let Some(origins) = paths.get(Path::new(&file)) {
                roots.extend(origins.iter().copied());
                hits.push((file, lines));
            }
        }
    }
    let callers = if references {
        graph.reachable(roots)
    } else {
        HashSet::new()
    };
    Ok((hits, callers))
}

mod chains;
pub use chains::{index_routes, references as chained_references};

// A fixture-only definition cannot validate unrelated production references.
// Ordinary tests can use production types and are not isolated.
pub(crate) fn fixture_root(file: &str) -> Option<&str> {
    let mut offset = 0;
    for part in file.split('/') {
        offset += part.len();
        if matches!(part, "compile-fail" | "compile_fail") {
            // Each compile-fail input is normally a standalone test crate.
            return Some(file);
        }
        if matches!(part, "fixtures" | "test_fixture" | "test_fixtures") {
            return Some(&file[..offset]);
        }
        offset += 1;
    }
    None
}

// Type aliases are file-local. Follow the owner only in the declaring blob;
// a matching name in another crate must not supply methods for this alias.
pub(crate) fn alias_hits(
    search: &crate::Search,
    key: &str,
    def: bool,
    short: bool,
) -> Result<crate::Hits> {
    let Some((owner, method)) = key.rsplit_once("::") else {
        return Ok(vec![]);
    };
    let name = owner.rsplit("::").next().unwrap();
    let mut stmt =
        search
            .db
            .prepare_cached(&format!(
        "{LAYERS} SELECT f.path,l.path FROM layers CROSS JOIN rust_links l CROSS JOIN files f
         WHERE l.name GLOB '@?*' AND l.name=?2 AND f.blob=l.blob AND {VISIBLE}"))?;
    let mut rows = stmt.query(params![search.id, format!("@={name}")])?;
    let mut targets = HashMap::<(String, String), HashSet<String>>::new();
    while let Some(row) = rows.next()? {
        let path = row.get_ref(1)?.as_str()?;
        if let Some((alias, target)) = path.split_once('=')
            && (owner == alias || (short && owner == name))
        {
            targets
                .entry((format!("{target}::{method}"), format!("{alias}::{method}")))
                .or_default()
                .insert(row.get(0)?);
        }
    }
    let mut hits = vec![];
    for ((target, alias), files) in targets {
        let definitions = search.lookup(&target, true, crate::Lookup::ImportedCall)?;
        if def {
            hits.extend(
                definitions
                    .into_iter()
                    .filter(|(file, _)| files.contains(file)),
            );
        } else {
            let live: HashSet<_> = definitions
                .into_iter()
                .map(|(f, _)| f)
                .filter(|f| files.contains(f))
                .collect();
            if !live.is_empty() {
                hits.extend(
                    search
                        .lookup(&alias, false, crate::Lookup::ImportedCall)?
                        .into_iter()
                        .filter(|(file, _)| live.contains(file)),
                );
            }
        }
    }
    Ok(hits)
}
