//! Resolve public Rust paths without expanding globs into tag postings.
use super::{
    Link,
    chains::{ROUTES, file_path, qualify},
};
use crate::{
    Hits, Lookup, Search,
    snapshot::{LAYERS, VISIBLE},
};
use anyhow::Result;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use tree_sitter::Node;

const DEPTH: usize = 4;
const LIMIT: usize = 128;

fn join(a: &str, b: &str) -> String {
    if a.is_empty() {
        b.into()
    } else if b.is_empty() {
        a.into()
    } else {
        format!("{a}::{b}")
    }
}

fn imports(n: Node, src: &str, base: &str, out: &mut Vec<(String, String)>, depth: usize) {
    if depth > 32 || n.has_error() {
        return;
    }
    let text = |n: Node| &src[n.byte_range()];
    match n.kind() {
        "use_list" => {
            for item in n.named_children(&mut n.walk()) {
                imports(item, src, base, out, depth + 1);
            }
        }
        "scoped_use_list" => {
            if let Some(list) = n.child_by_field_name("list") {
                let path = n.child_by_field_name("path").map(text).unwrap_or("");
                imports(list, src, &join(base, path), out, depth + 1);
            }
        }
        "use_wildcard" | "identifier" | "scoped_identifier" | "use_as_clause" | "self" => {
            let raw = if n.kind() == "use_as_clause" {
                n.child_by_field_name("path").map(text).unwrap_or("")
            } else {
                text(n)
            };
            let path = if raw == "self" {
                base.into()
            } else {
                join(base, raw)
            };
            let path = path.split_whitespace().collect::<String>();
            if path.is_empty() || path.starts_with("::") {
                return;
            }
            let name = n
                .child_by_field_name("alias")
                .map(text)
                .unwrap_or_else(|| path.rsplit("::").next().unwrap());
            if name != "_" {
                out.push((name.into(), path));
            }
        }
        _ => {}
    }
}

// Keep a single compact record per blob. A leading marker distinguishes
// visibility and export metadata from file-backed mod declarations.
pub(super) fn collect(node: Node, src: &str, prefix: &str, data: &mut String) {
    if !matches!(
        node.kind(),
        "use_declaration"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "trait_item"
            | "type_item"
            | "function_item"
            | "const_item"
            | "static_item"
            | "mod_item"
    ) {
        return;
    }
    let visible = node.named_children(&mut node.walk()).any(|n| {
        n.kind() == "visibility_modifier" && matches!(&src[n.byte_range()], "pub" | "pub(crate)")
    });
    if node.kind() == "use_declaration" {
        if visible && let Some(arg) = node.child_by_field_name("argument") {
            let mut edges = Vec::new();
            imports(arg, src, "", &mut edges, 0);
            for (name, path) in edges {
                data.push_str(&format!("{prefix}{name}={path}\n"));
            }
        }
    } else if let Some(id) = node.child_by_field_name("name") {
        if visible {
            data.push('+');
        } else {
            data.push('-');
        }
        data.push_str(prefix);
        data.push_str(&src[id.byte_range()]);
        data.push('\n');
    }
}

pub(super) fn store(blob: i64, data: String, links: &mut Vec<Link>) {
    // A private declaration can shadow a glob in its module. Other files
    // only need public items. Index renamed types for short alias queries.
    let mut compact = String::new();
    let globs = data.contains("*=");
    for line in data.lines() {
        if !globs && line.starts_with('-') {
            continue;
        }
        if let Some((alias, path)) = line.split_once('=')
            && parts(alias).1 != parts(path).1
        {
            links.push(Link::Rust {
                blob,
                name: format!("@{}", parts(alias).1),
                path: String::new(),
            });
        }
        compact.push_str(line);
        compact.push('\n');
    }
    if !compact.is_empty() {
        links.push(Link::Rust {
            blob,
            name: "@".into(),
            path: compact,
        })
    }
}

#[derive(Default)]
struct Exports {
    // Absolute item -> (file, file-relative key, visibility).
    items: HashMap<String, (String, String, bool)>,
    explicit: HashMap<String, Vec<String>>,
    globs: HashMap<String, Vec<String>>,
    files: HashSet<String>,
}

fn parts(s: &str) -> (&str, &str) {
    s.rsplit_once("::").unwrap_or(("", s))
}

impl Exports {
    fn add(&mut self, file: &str, module: &str, data: &str) {
        self.files.insert(file.into());
        for line in data.lines() {
            if let Some((alias, path)) = line.split_once('=') {
                let key = join(module, alias);
                let (here, name) = parts(&key);
                let path = path.strip_suffix("::*").unwrap_or(path);
                let dest = if let Some(p) = path.strip_prefix("self::") {
                    join(here, p)
                } else if path == "crate" {
                    String::new()
                } else if path.starts_with("crate::") || path.starts_with("super::") {
                    qualify(here, path)
                } else {
                    join(here, path)
                };
                if name == "*" {
                    self.globs.entry(here.into()).or_default().push(dest);
                } else {
                    self.explicit.entry(key).or_default().push(dest);
                }
            } else if let Some(rel) = line.get(1..) {
                let key = join(module, rel);
                self.items
                    .entry(key)
                    .and_modify(|item| item.2 = false)
                    .or_insert((file.into(), rel.into(), line.starts_with('+')));
            }
        }
    }

    fn resolve(&self, key: &str, left: usize, budget: &mut usize) -> Option<String> {
        *budget = budget.checked_sub(1)?;
        if let Some(item) = self.items.get(key) {
            return item.2.then(|| key.into());
        }
        if left == 0 {
            return None;
        }
        let (module, name) = parts(key);
        // A grouped import may rename a public module itself (self as api).
        if let Some(paths) = self.explicit.get(module) {
            let [path] = paths.as_slice() else {
                return None;
            };
            if self.items.get(path).is_some_and(|item| item.2) {
                return self.resolve(&join(path, name), left - 1, budget);
            }
        }
        let mut found = None;
        let explicit = self.explicit.get(key);
        let edges = explicit.or_else(|| self.globs.get(module))?;
        for path in edges {
            let next = if explicit.is_some() {
                path.clone()
            } else {
                join(path, name)
            };
            if let Some(target) = self.resolve(&next, left - 1, budget) {
                if found.as_ref().is_some_and(|old| old != &target) {
                    return None;
                }
                found = Some(target);
            }
            if *budget == 0 {
                return None;
            }
        }
        found
    }

    fn aliases(&self, target: &str) -> HashSet<String> {
        let mut seen = HashSet::from([target.to_owned()]);
        let mut todo = vec![target.to_owned()];
        for _ in 0..DEPTH {
            let mut next = Vec::new();
            for path in todo {
                let (module, name) = parts(&path);
                let names = self
                    .explicit
                    .iter()
                    .filter_map(|(k, dst)| {
                        if dst.contains(&path) {
                            Some(k.clone())
                        } else if dst.iter().any(|d| d == module) {
                            Some(join(k, name))
                        } else {
                            None
                        }
                    })
                    .chain(
                        self.globs
                            .iter()
                            .filter(|(_, dst)| dst.iter().any(|d| d == module))
                            .map(|(k, _)| join(k, name)),
                    );
                for alias in names {
                    if seen.len() >= LIMIT {
                        return seen;
                    }
                    if !seen.contains(&alias)
                        && self.resolve(&alias, DEPTH, &mut { LIMIT }).as_deref() == Some(target)
                    {
                        seen.insert(alias.clone());
                        next.push(alias);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            todo = next;
        }
        seen
    }
}

pub(crate) fn search(search: &Search, key: &str, def: bool) -> Result<Hits> {
    let mut data = HashMap::new();
    let mut stmt = search.db.prepare_cached(&format!(
        "{LAYERS} SELECT f.path,l.path FROM layers CROSS JOIN rust_links l CROSS JOIN files f
         WHERE l.name='@' AND f.blob=l.blob AND {VISIBLE}"
    ))?;
    let mut rows = stmt.query([search.id])?;
    while let Some(row) = rows.next()? {
        data.insert(row.get::<_, String>(0)?, row.get::<_, String>(1)?);
    }
    let mut hits = vec![];
    if data.is_empty() {
        return Ok(hits);
    }
    let mut stmt = search.db.prepare_cached(ROUTES)?;
    let mut rows = stmt.query([search.id])?;
    while let Some(row) = rows.next()? {
        let dir = Path::new(row.get_ref(0)?.as_str()?).parent().unwrap();
        let mut graph = Exports::default();
        let mut pairs = std::str::from_utf8(row.get_ref(1)?.as_blob()?)?.split_terminator('\0');
        while let (Some(file), Some(module)) = (pairs.next(), pairs.next()) {
            let file = file_path(dir, file);
            let Some(file) = file.to_str() else { continue };
            if let Some(info) = data.get(file) {
                graph.add(file, module.trim_start_matches('!'), info);
            } else {
                graph.files.insert(file.into());
            }
        }
        for (item, suffix) in [(key, ""), parts(key)] {
            if item.is_empty() {
                continue;
            }
            let Some(target) = graph.resolve(item, DEPTH, &mut { LIMIT }) else {
                continue;
            };
            if def && target == item {
                continue;
            }
            let (file, relative, _) = &graph.items[&target];
            let relative = join(relative, suffix);
            let defs = search.lookup(&relative, true, Lookup::FileDefinition)?;
            if !defs.iter().any(|(f, _)| f == file) {
                continue;
            }
            if def {
                hits.extend(defs.into_iter().filter(|(f, _)| f == file));
            } else {
                let aliases = graph.aliases(&target);
                if aliases.len() < 2 {
                    continue;
                }
                for alias in aliases {
                    let path = join(&alias, suffix);
                    if !path.contains("::") {
                        continue;
                    }
                    hits.extend(
                        search
                            .lookup(&path, false, Lookup::ImportedCall)?
                            .into_iter()
                            .filter(|(f, _)| graph.files.contains(f)),
                    );
                }
                if relative.contains("::") {
                    hits.extend(
                        search
                            .lookup(&relative, false, Lookup::ImportedCall)?
                            .into_iter()
                            .filter(|(f, _)| f == file),
                    );
                }
            }
        }
    }
    Ok(hits)
}
