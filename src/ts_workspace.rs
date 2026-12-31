//! Resolve bare TypeScript imports using only files in the selected Git tree.
use crate::{
    modules::Link,
    scoped_search::{ACTIVE, LAYERS, ts_candidates},
};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
};

pub fn is_manifest(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        n.ends_with(".json")
            && (n == "package.json"
                || n.starts_with("tsconfig")
                || n.ends_with(".tsconfig.json")
                || n == "base.json"
                || path.parent().is_some_and(|p| p.ends_with("tsconfig")))
    })
}

// Keep malformed or deeply nested configuration files from aborting a source index.
fn parse(text: &str) -> Option<Value> {
    if let Ok(doc) = serde_json::from_str(text) {
        return Some(doc);
    }
    use jsonc_parser::tokens::Token;
    let mut scanner = jsonc_parser::Scanner::new(text);
    let mut depth = 0usize;
    while let Some(token) = scanner.scan().ok()? {
        match token {
            Token::OpenBrace | Token::OpenBracket if depth >= 64 => return None,
            Token::OpenBrace | Token::OpenBracket => depth += 1,
            Token::CloseBrace | Token::CloseBracket => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    jsonc_parser::parse_to_serde_value(text, &Default::default()).ok()?
}

pub fn manifest(bytes: &[u8], blob: i64, links: &mut Vec<Link>) {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return;
    };
    let Some(Value::Object(mut data)) = parse(text.trim_start_matches('\u{feff}')) else {
        return;
    };
    // A blob can move between manifest paths. Retain only resolution fields.
    data.retain(|k, _| {
        matches!(
            k.as_str(),
            "name"
                | "exports"
                | "main"
                | "source"
                | "types"
                | "typings"
                | "module"
                | "extends"
                | "compilerOptions"
        )
    });
    if let Some(Value::Object(opts)) = data.get_mut("compilerOptions") {
        opts.retain(|k, _| matches!(k.as_str(), "baseUrl" | "paths"));
    }
    links.push(Link::TsManifest {
        blob,
        data: Value::Object(data).to_string(),
    });
}

fn join(base: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = base.to_owned();
    for part in Path::new(relative).components() {
        match part {
            Component::Normal(p) => path.push(p),
            Component::CurDir => {}
            Component::ParentDir if path.pop() => {}
            _ => return None,
        }
    }
    Some(path)
}

// Exact keys precede wildcards. Among matches prefer the longest literal prefix.
fn mapping<'a, 's>(rules: &'a Map<String, Value>, key: &'s str) -> Option<(&'a Value, &'s str)> {
    if let Some(value) = rules.get(key) {
        return Some((value, ""));
    }
    rules
        .iter()
        .filter_map(|(pattern, value)| {
            let (prefix, suffix) = pattern.split_once('*')?;
            let capture = key.strip_prefix(prefix)?.strip_suffix(suffix)?;
            Some((prefix.len(), suffix.len(), value, capture))
        })
        .max_by_key(|(a, b, _, _)| (*a, *b))
        .map(|(_, _, v, c)| (v, c))
}

#[derive(Default)]
struct Config {
    base: Option<PathBuf>,
    paths: Option<(PathBuf, Map<String, Value>)>,
}

fn config(
    path: &Path,
    docs: &HashMap<PathBuf, Value>,
    seen: &mut HashSet<PathBuf>,
    result: &mut Config,
) {
    if seen.len() >= 64 || !seen.insert(path.to_owned()) {
        return;
    }
    let Some(doc) = docs.get(path) else {
        return;
    };
    let dir = path.parent().unwrap_or(Path::new(""));
    let parents = &doc["extends"];
    for spec in parents
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(parents))
        .iter()
        .filter_map(Value::as_str)
    {
        if !spec.starts_with('.') {
            continue;
        }
        if let Some(mut parent) = join(dir, spec) {
            if !spec.ends_with(".json") {
                parent.as_mut_os_string().push(".json");
            }
            config(&parent, docs, seen, result);
        }
    }
    let options = &doc["compilerOptions"];
    if let Some(base) = options["baseUrl"].as_str() {
        result.base = join(dir, base);
    }
    if let Some(paths) = options["paths"].as_object() {
        result.paths = Some((dir.to_owned(), paths.clone()));
    }
}

#[derive(Default)]
pub struct Workspace {
    packages: HashMap<String, Option<(PathBuf, Value)>>,
    configs: HashMap<PathBuf, Config>,
    files: HashSet<PathBuf>,
}

impl Workspace {
    pub fn load(db: &Connection, id: i64) -> Result<Self> {
        let mut ws = Self::default();
        let mut docs = HashMap::new();
        let mut stmt = db.prepare(&format!(
            "{LAYERS} SELECT f.path,t.data FROM layers
            CROSS JOIN ts_manifests t CROSS JOIN files f WHERE 1 {ACTIVE}"
        ))?;
        let mut rows = stmt.query([id])?;
        while let Some(row) = rows.next()? {
            let path = PathBuf::from(row.get::<_, String>(0)?);
            let doc: Value = serde_json::from_str(row.get_ref(1)?.as_str()?)?;
            if path.ends_with("package.json") {
                if let Some(name) = doc["name"].as_str() {
                    // Duplicate package names have no unique workspace target.
                    ws.packages
                        .entry(name.to_owned())
                        .and_modify(|p| *p = None)
                        .or_insert(Some((path.parent().unwrap().to_owned(), doc)));
                }
            } else {
                docs.insert(path, doc);
            }
        }
        for path in docs.keys().filter(|p| p.ends_with("tsconfig.json")) {
            let mut options = Config::default();
            config(path, &docs, &mut HashSet::new(), &mut options);
            ws.configs
                .insert(path.parent().unwrap().to_owned(), options);
        }
        if ws.packages.is_empty()
            && ws
                .configs
                .values()
                .all(|c| c.base.is_none() && c.paths.is_none())
        {
            return Ok(ws);
        }
        // Choose the first existing file even if it has no matching symbol.
        let mut stmt = db.prepare(&format!(
            "{LAYERS} SELECT f.path FROM layers CROSS JOIN files f
            WHERE f.snapshot=layers.id AND (f.path GLOB '*.ts' OR f.path GLOB '*.tsx'
            OR f.path GLOB '*.mts' OR f.path GLOB '*.cts'
            OR f.path GLOB '*.js' OR f.path GLOB '*.jsx' OR f.path GLOB '*.mjs' OR f.path GLOB '*.cjs')
            AND (layers.id=?1 OR NOT EXISTS (SELECT 1 FROM invalidated i
            WHERE i.snapshot=?1 AND i.path=f.path))"
        ))?;
        let mut rows = stmt.query([id])?;
        while let Some(row) = rows.next()? {
            ws.files.insert(PathBuf::from(row.get::<_, String>(0)?));
        }
        Ok(ws)
    }

    fn file(&self, base: &Path, spec: &str) -> Option<PathBuf> {
        let mut found = None;
        ts_candidates(join(base, spec)?, |p| {
            if self.files.contains(p) {
                found = Some(p.to_owned());
                true
            } else {
                false
            }
        });
        found
    }

    fn export(&self, root: &Path, value: &Value, capture: &str) -> Option<PathBuf> {
        match value {
            Value::String(s) => {
                let path = s.replace('*', capture);
                let target = join(root, &path)?;
                if !target.starts_with(root) {
                    return None;
                }
                self.file(root, &path)
            }
            Value::Array(a) => a.iter().find_map(|v| self.export(root, v, capture)),
            Value::Object(_) => ["input", "source", "types", "import", "default", "require"]
                .iter()
                .find_map(|key| value.get(*key).and_then(|v| self.export(root, v, capture))),
            _ => None,
        }
    }

    pub fn resolve(&self, caller: &Path, spec: &str) -> Option<PathBuf> {
        if self.files.is_empty() || spec.starts_with('/') || spec.contains(':') {
            return None;
        }
        if let Some(cfg) = caller
            .ancestors()
            .skip(1)
            .find_map(|dir| self.configs.get(dir))
        {
            if let Some((dir, paths)) = &cfg.paths
                && let Some((targets, capture)) = mapping(paths, spec)
                && let Some(files) = targets.as_array()
                && let Some(file) = files.iter().filter_map(Value::as_str).find_map(|entry| {
                    self.file(
                        cfg.base.as_deref().unwrap_or(dir),
                        &entry.replace('*', capture),
                    )
                })
            {
                return Some(file);
            }
            if let Some(file) = cfg.base.as_ref().and_then(|base| self.file(base, spec)) {
                return Some(file);
            }
        }
        if spec.split('/').any(|s| matches!(s, "" | "." | "..")) {
            return None;
        }
        let boundary = spec
            .match_indices('/')
            .nth(usize::from(spec.starts_with('@')))
            .map_or(spec.len(), |(i, _)| i);
        let (name, tail) = spec.split_at(boundary);
        let (root, doc) = self.packages.get(name)?.as_ref()?;
        if let Some(exports) = doc.get("exports") {
            if let Some(rules) = exports.as_object()
                && rules.keys().any(|k| k.starts_with('.'))
            {
                let key = format!(".{tail}");
                let (value, capture) = mapping(rules, &key)?;
                return self.export(root, value, capture);
            }
            return if tail.is_empty() {
                self.export(root, exports, "")
            } else {
                None
            };
        }
        if let Some(sub) = tail.strip_prefix('/') {
            return self.file(root, sub);
        }
        ["source", "types", "typings", "module", "main"]
            .iter()
            .find_map(|k| doc.get(*k).and_then(|v| self.export(root, v, "")))
            .or_else(|| self.file(root, "index"))
    }
}
