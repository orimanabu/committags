//! Resolve TypeScript and Python imports at the paths in a single Git snapshot.
mod chains;
use crate::{Hits, dictionary, lines, ts_workspace::Workspace};
use anyhow::Result;
use rusqlite::{Connection, params};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Component, Path, PathBuf},
    rc::Rc,
};

struct Imports<'a> {
    db: &'a Connection,
    id: i64,
    workspace: Option<Workspace>,
}

impl Imports<'_> {
    fn workspace(&mut self) -> Result<&Workspace> {
        if self.workspace.is_none() {
            self.workspace = Some(Workspace::load(self.db, self.id)?);
        }
        Ok(self.workspace.as_ref().unwrap())
    }

    fn resolves(
        &mut self,
        caller: &Path,
        source: &str,
        mut contains: impl FnMut(&Path) -> bool,
    ) -> Result<bool> {
        if source.is_empty() {
            return Ok(contains(caller));
        }
        if matches!(
            caller.extension().and_then(|e| e.to_str()),
            Some("py" | "pyi")
        ) {
            let module = source.trim_start_matches('.');
            let dots = source.len() - module.len();
            let mut path = PathBuf::new();
            if dots > 0 {
                path = caller.parent().unwrap_or(Path::new("")).to_owned();
                for _ in 1..dots {
                    if !path.pop() {
                        return Ok(false);
                    }
                }
            }
            if !module.is_empty() {
                path.extend(module.split('.'));
            }
            return Ok(["py", "pyi"].iter().any(|ext| {
                (!module.is_empty() && contains(&path.with_extension(ext)))
                    || contains(&path.join(format!("__init__.{ext}")))
            }));
        }
        let directory = matches!(source.rsplit('/').next(), Some("." | ".." | ""));
        let relative =
            matches!(source, "." | "..") || source.starts_with("./") || source.starts_with("../");
        if !relative {
            return Ok(self
                .workspace()?
                .resolve(caller, source)
                .is_some_and(|p| contains(&p)));
        }
        let mut target = caller.parent().unwrap_or(Path::new("")).to_path_buf();
        for part in Path::new(source).components() {
            match part {
                Component::Normal(p) => target.push(p),
                Component::CurDir => {}
                Component::ParentDir if target.pop() => {}
                _ => return Ok(false),
            }
        }
        if directory && let Some(file) = self.workspace()?.directory(&target) {
            return Ok(contains(&file));
        }
        Ok(ts_candidates(target, contains))
    }
}

pub(crate) fn ts_candidates(target: PathBuf, mut contains: impl FnMut(&Path) -> bool) -> bool {
    if contains(&target) {
        return true;
    }
    let extensions: &[&str] = match target.extension().and_then(|e| e.to_str()) {
        Some("js" | "jsx") => &["ts", "tsx", "d.ts"],
        Some("mjs") => &["mts", "d.mts"],
        Some("cjs") => &["cts", "d.cts"],
        _ => {
            let base = target.to_string_lossy();
            return ["ts", "tsx", "d.ts", "mts", "cts", "js", "jsx", "mjs", "cjs"]
                .iter()
                .any(|ext| {
                    contains(Path::new(&format!("{base}.{ext}")))
                        || contains(&target.join(format!("index.{ext}")))
                });
        }
    };
    extensions
        .iter()
        .any(|ext| contains(&target.with_extension(ext)))
}

pub fn file_symbol(symbol: &str) -> Option<(&str, &str)> {
    symbol.split_once('#').filter(|(path, _)| {
        [
            ".js", ".mjs", ".jsx", ".cjs", ".ts", ".tsx", ".mts", ".cts", ".py", ".pyi",
        ]
        .iter()
        .any(|ext| path.ends_with(ext))
    })
}

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
struct Item {
    file: PathBuf,
    name: String,
}

#[derive(Clone)]
struct Edge {
    file: PathBuf,
    source: String,
    name: String,
    target: String,
    inherits: bool,
}

// Apply the same snapshot and invalidation rules to definitions, calls and edges.
pub(crate) const LAYERS: &str = "WITH layers(id) AS (
    SELECT ?1 UNION ALL SELECT base FROM deltas WHERE snapshot=?1
)";
pub(crate) const ACTIVE: &str = " AND f.snapshot=layers.id AND f.blob=t.blob
    AND (layers.id=?1 OR NOT EXISTS (
        SELECT 1 FROM invalidated i WHERE i.snapshot=?1 AND i.path=f.path))";

struct Resolver<'a> {
    imports: Imports<'a>,
    db: &'a Connection,
    id: i64,
    suffix: &'a str,
    sites: rusqlite::CachedStatement<'a>,
    reader: dictionary::Reader,
    stars: Rc<[Edge]>,
    star_indices: HashMap<PathBuf, Vec<usize>>,
    barrels: HashMap<PathBuf, Vec<usize>>,
    forward: HashMap<String, Rc<[Edge]>>,
    default_indices: HashMap<PathBuf, Vec<usize>>,
    definitions: HashMap<Item, Vec<u32>>,
    loaded: HashSet<String>,
    visited: HashSet<(Item, String, String)>,
}

impl Resolver<'_> {
    fn edges(&self, key: &str, reverse: bool) -> Result<Vec<Edge>> {
        let column = if reverse { "target" } else { "name" };
        let mut stmt = self.db.prepare_cached(&format!(
            "{LAYERS} SELECT f.path,t.source,t.name,t.target,t.inherits
             FROM layers CROSS JOIN ts_edges t CROSS JOIN files f
             WHERE t.{column}=?2 {ACTIVE}"
        ))?;
        let rows = stmt.query_map(params![self.id, key], |row| {
            Ok(Edge {
                file: PathBuf::from(row.get::<_, String>(0)?),
                source: row.get(1)?,
                name: row.get(2)?,
                target: row.get(3)?,
                inherits: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // Many wildcard paths revisit the same name. Cache only snapshot
    // data, since the set of visited paths varies between traversals.
    fn forward_edges(&mut self, name: &str) -> Result<Rc<[Edge]>> {
        if let Some(edges) = self.forward.get(name) {
            return Ok(Rc::clone(edges));
        }
        let edges: Rc<[Edge]> = self.edges(name, false)?.into();
        // Every default export shares a name, even across unrelated modules.
        if name == "default" {
            for (i, edge) in edges.iter().enumerate() {
                self.default_indices
                    .entry(edge.file.clone())
                    .or_default()
                    .push(i);
            }
        }
        self.forward.insert(name.into(), Rc::clone(&edges));
        Ok(edges)
    }

    fn inherited(&self) -> bool {
        !self.suffix.is_empty() && !self.suffix.starts_with(".#") && self.suffix != ".constructor"
    }

    fn load(&mut self, name: &str) -> Result<()> {
        if self.loaded.insert(name.to_owned()) {
            let key = format!("{name}{}", self.suffix);
            let mut rows = site_rows(&mut self.sites, self.db, self.id, &key, true)?;
            while let Some(row) = rows.next()? {
                let item = Item {
                    file: PathBuf::from(row.get::<_, String>(0)?),
                    name: name.into(),
                };
                self.definitions
                    .entry(item)
                    .or_default()
                    .extend(lines::unpack(row.get_ref(2)?)?);
            }
        }
        Ok(())
    }

    // Resolve a public alias or inherited method to its declaring file.
    fn roots(
        &mut self,
        name: &str,
        file: Option<&Path>,
        from: Option<&Edge>,
        depth: usize,
    ) -> Result<HashSet<Item>> {
        let mut found = HashSet::new();
        if depth > 64 {
            return Ok(found);
        }
        self.load(name)?;
        // Expand the import once per edge, not once for every candidate barrel.
        let paths = if let Some(edge) = from {
            let mut paths = HashSet::new();
            self.imports.resolves(&edge.file, &edge.source, |p| {
                paths.insert(p.to_owned());
                false
            })?;
            Some(paths)
        } else {
            None
        };
        let matches = |path: &Path| {
            file.is_none_or(|f| f == path) && paths.as_ref().is_none_or(|set| set.contains(path))
        };
        for item in self.definitions.keys() {
            if item.name == name && matches(&item.file) {
                found.insert(item.clone());
            }
        }
        let mut explicit = HashSet::new();
        let forward = self.forward_edges(name)?;
        let candidates = || {
            file.into_iter()
                .chain(paths.iter().flatten().map(PathBuf::as_path))
        };
        let restricted = file.is_some() || from.is_some();
        let mut selected = Vec::new();
        let all = if name == "default" && restricted {
            for path in candidates() {
                if let Some(group) = self.default_indices.get(path) {
                    selected.extend_from_slice(group);
                }
            }
            selected.sort_unstable();
            selected.dedup();
            &[][..]
        } else {
            forward.as_ref()
        };
        for edge in all.iter().chain(selected.into_iter().map(|i| &forward[i])) {
            // An unrestricted lookup already includes every file with this name.
            if file.is_none() && from.is_none() && edge.target == name {
                continue;
            }
            if !matches(&edge.file) || (edge.inherits && !self.inherited()) {
                continue;
            }
            explicit.insert(edge.file.clone());
            let here = Item {
                file: edge.file.clone(),
                name: name.into(),
            };
            if self.definitions.contains_key(&here)
                || !self
                    .visited
                    .insert((here, edge.source.clone(), edge.target.clone()))
            {
                continue;
            }
            found.extend(self.roots(&edge.target, None, Some(edge), depth + 1)?);
        }
        if name != "default"
            && restricted
            && candidates().any(|p| self.star_indices.contains_key(p))
        {
            // Only the candidate modules can contribute wildcard exports.
            // Keep the original edge order for cycle and ambiguity checks.
            let mut indices = Vec::new();
            if self.barrels.is_empty() {
                // Forward lookups have no reverse path index yet.
                for path in candidates() {
                    if !explicit.contains(path)
                        && let Some(group) = self.star_indices.get(path)
                    {
                        indices.extend_from_slice(group);
                    }
                }
            } else {
                // A wildcard can only lead to a declaration, an explicit
                // edge for this name, or another wildcard. Include every
                // such path so competing exports still cause ambiguity.
                let candidates = self
                    .definitions
                    .keys()
                    .filter(|i| i.name == name)
                    .map(|i| &i.file)
                    .chain(forward.iter().map(|e| &e.file))
                    .chain(self.star_indices.keys());
                for path in candidates {
                    if let Some(group) = self.barrels.get(path) {
                        indices.extend(group.iter().copied().filter(|&i| {
                            let path = &self.stars[i].file;
                            matches(path) && !explicit.contains(path)
                        }));
                    }
                }
            }
            indices.sort_unstable();
            indices.dedup();
            let stars = Rc::clone(&self.stars);
            let mut via_star = HashSet::new();
            for index in indices {
                let edge = &stars[index];
                let here = Item {
                    file: edge.file.clone(),
                    name: name.into(),
                };
                if self.definitions.contains_key(&here)
                    || !self
                        .visited
                        .insert((here, edge.source.clone(), name.into()))
                {
                    continue;
                }
                via_star.extend(self.roots(name, None, Some(edge), depth + 1)?);
            }
            if via_star.len() == 1 {
                found.extend(via_star);
            }
        }
        Ok(found)
    }

    fn references(&mut self, roots: HashSet<Item>) -> Result<Hits> {
        let mut hits = Vec::new();
        // Expand wildcard paths once, even when a base class has thousands of descendants.
        for (index, edge) in self.stars.iter().enumerate() {
            self.imports.resolves(&edge.file, &edge.source, |path| {
                self.barrels.entry(path.to_owned()).or_default().push(index);
                false
            })?;
        }
        let mut pending: BTreeMap<String, HashSet<PathBuf>> = BTreeMap::new();
        let mut seen = HashSet::new();
        for root in roots {
            seen.insert(root.clone());
            pending.entry(root.name).or_default().insert(root.file);
        }
        while let Some((name, files)) = pending.pop_first() {
            let key = format!("{name}{}", self.suffix);
            let mut rows = site_rows(&mut self.sites, self.db, self.id, &key, false)?;
            while let Some(row) = rows.next()? {
                let caller: String = row.get(0)?;
                if self.imports.resolves(
                    Path::new(&caller),
                    &self.reader.source(self.db, row.get_ref(1)?)?,
                    |p| files.contains(p),
                )? {
                    hits.push((caller, lines::unpack(row.get_ref(2)?)?));
                }
            }
            drop(rows);
            let mut next = Vec::new();
            for edge in self.edges(&name, true)? {
                if (!edge.inherits || self.inherited())
                    && self
                        .imports
                        .resolves(&edge.file, &edge.source, |p| files.contains(p))?
                {
                    next.push((
                        Item {
                            file: edge.file,
                            name: edge.name,
                        },
                        false,
                    ));
                }
            }
            if name != "default" {
                for path in &files {
                    for &index in self.barrels.get(path).into_iter().flatten() {
                        next.push((
                            Item {
                                file: self.stars[index].file.clone(),
                                name: name.clone(),
                            },
                            true,
                        ));
                    }
                }
            }
            for (item, star) in next {
                if seen.contains(&item) {
                    continue;
                }
                self.load(&item.name)?;
                if self.definitions.contains_key(&item) {
                    continue;
                }
                if star {
                    self.visited.clear();
                    let targets = self.roots(&item.name, Some(&item.file), None, 0)?;
                    if targets.is_empty() || !targets.iter().any(|t| seen.contains(t)) {
                        continue;
                    }
                }
                if seen.insert(item.clone()) {
                    pending.entry(item.name).or_default().insert(item.file);
                }
            }
        }
        chains::references(self, &seen, &mut hits)?;
        Ok(hits)
    }
}

fn site_statement(db: &Connection) -> Result<rusqlite::CachedStatement<'_>> {
    db.prepare_cached(&format!(
        "{LAYERS} SELECT f.path,t.source,t.line FROM layers CROSS JOIN ts_scopes t CROSS JOIN files f
        WHERE t.symbol IN (?2,?4) AND t.def=?3 {ACTIVE}"
    )).map_err(Into::into)
}

// Older blobs keep literal keys even when a later snapshot interns the owner.
fn site_rows<'s>(
    stmt: &'s mut rusqlite::Statement<'_>,
    db: &Connection,
    id: i64,
    key: &str,
    def: bool,
) -> Result<rusqlite::Rows<'s>> {
    Ok(stmt.query(params![id, key, def, dictionary::site_alternate(db, key)?])?)
}

pub fn search(db: &Connection, id: i64, symbol: &str, def: bool) -> Result<Hits> {
    let (file, symbol) =
        file_symbol(symbol).map_or((None, symbol), |(p, s)| (Some(Path::new(p)), s));
    let (name, suffix) = symbol.split_at(symbol.find('.').unwrap_or(symbol.len()));
    let sites = site_statement(db)?;
    let mut resolver = Resolver {
        imports: Imports {
            db,
            id,
            workspace: None,
        },
        db,
        id,
        suffix,
        sites,
        reader: dictionary::Reader::default(),
        stars: Rc::default(),
        star_indices: HashMap::new(),
        barrels: HashMap::new(),
        forward: HashMap::new(),
        default_indices: HashMap::new(),
        definitions: HashMap::new(),
        loaded: HashSet::new(),
        visited: HashSet::new(),
    };
    resolver.stars = resolver.edges("*", true)?.into();
    for (index, edge) in resolver.stars.iter().enumerate() {
        resolver
            .star_indices
            .entry(edge.file.clone())
            .or_default()
            .push(index);
    }
    let roots = resolver.roots(name, file, None, 0)?;
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    if def {
        Ok(roots
            .into_iter()
            .map(|item| {
                (
                    item.file.to_string_lossy().into_owned(),
                    resolver.definitions.remove(&item).unwrap(),
                )
            })
            .collect())
    } else {
        resolver.references(roots)
    }
}
