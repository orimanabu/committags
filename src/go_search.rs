//! Join file-local Go tags with package membership at the selected revision.
use crate::{
    Hits, Search, deferred, lines,
    snapshot::{ACTIVE, LAYERS},
    syntax::go::{self, GO},
    type_resolution::{MAX_STEPS, arguments, base, substitute},
};

use anyhow::Result;
use rusqlite::params;
use std::collections::{HashMap, HashSet};

struct Packages {
    modules: HashMap<String, String>,
}

impl Packages {
    fn load(search: &Search) -> Result<Self> {
        let mut stmt = search.db.prepare(&format!(
            "{LAYERS} SELECT f.path,t.name FROM layers CROSS JOIN go_names t CROSS JOIN files f
             WHERE t.module=1 {ACTIVE}"
        ))?;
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
        if let Some((owner, method)) = local.split_once('.') {
            methods(search, &packages, qualifier, owner, method, def, &mut hits)?;
            continue;
        }
        let key = go::key(local, None);
        search.db.execute("DELETE FROM matches", [])?;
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
        let mut dot_files = HashSet::new();
        if local.starts_with(char::is_uppercase) && !imports.is_empty() {
            let mut cache = Signatures::load_dots(search)?;
            let candidates: Vec<_> = cache
                .dots
                .iter()
                .filter(|(_, list)| list.iter().any(|p| imports.contains(p)))
                .map(|(file, _)| file.clone())
                .collect();
            for file in candidates {
                let pkg = packages.import_path(directory(&file));
                if cache
                    .scope(search, &packages, &file, &pkg, local)?
                    .is_some_and(|p| imports.contains(&p))
                {
                    dot_files.insert(file);
                }
            }
        }

        search.db.execute("DELETE FROM matches", [])?;
        if search.compressed {
            crate::blocks::lookup(search.db, &key, false, search.jobs)?;
        }
        let mut rows = stmt.query(params![search.id, key, false, true])?;
        while let Some(row) = rows.next()? {
            let file: String = row.get(0)?;
            let pkg: String = package.query_row([row.get::<_, i64>(2)?], |r| r.get(0))?;
            if dot_files.contains(&file) || allowed.contains(&(directory(&file).to_owned(), pkg)) {
                hits.push((file, lines::unpack(row.get_ref(1)?)?));
            }
        }
        drop(rows);
        imported_calls(
            search,
            imports
                .into_iter()
                .map(|path| go::key(local, Some(&path)))
                .collect(),
            &mut hits,
        )?;
    }
    Ok(hits)
}

// Import keys already identify the target package. Combine them only after
// the caller has resolved package paths, embedding and shadowing.
fn imported_calls(search: &Search, mut keys: Vec<String>, hits: &mut Hits) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    search.db.execute("DELETE FROM matches", [])?;
    if search.compressed && keys.len() > 1 {
        keys.sort_unstable();
        keys.dedup();
        let mut save = search
            .db
            .prepare_cached("INSERT INTO matches VALUES(?,?,0)")?;
        crate::blocks::lookup_refs(search.db, &keys, |_, blob, line| {
            save.execute(params![blob, line])?;
            Ok(())
        })?;
    } else {
        for key in keys {
            search.extra(&key, false)?;
        }
    }
    let mut stmt = search.db.prepare_cached(include_str!("search.sql"))?;
    let mut rows = stmt.query(params![search.id, "", false, true])?;
    while let Some(row) = rows.next()? {
        hits.push((row.get(0)?, lines::unpack(row.get_ref(1)?)?));
    }
    Ok(())
}

impl Packages {
    fn scope(&self, file: &str, pkg: &str) -> String {
        let path = self.import_path(directory(file));
        if pkg.ends_with("_test") {
            format!("{path}#{pkg}")
        } else {
            path
        }
    }
}

// Qualify type arguments before substitution: a slot's actual type belongs
// to the caller, while literal names in a signature belong to its package.
fn qualify(scope: &str, ty: &str) -> String {
    let name = base(ty);
    let mut result =
        if name.contains(GO) || name.starts_with(['@', '^', '?', '!']) || name.is_empty() {
            name.to_owned()
        } else {
            format!("{scope}{GO}{name}")
        };
    if name.len() != ty.len() {
        result.push('<');
        for (i, arg) in arguments(ty).into_iter().enumerate() {
            if i > 0 {
                result.push(',');
            }
            result.push_str(&qualify(scope, arg));
        }
        result.push('>');
    }
    result
}

#[derive(Default)]
struct Members {
    direct: HashSet<String>,
    fields: HashSet<String>,
    parents: HashMap<String, HashSet<String>>,
    packages: HashMap<String, String>,
}

impl Members {
    fn load(
        search: &Search,
        paths: &Packages,
        qualifier: Option<&str>,
        owner: &str,
        last: &str,
        def: bool,
        cache: &mut Signatures,
    ) -> Result<Self> {
        let mut m = Self::default();
        for row in deferred::rows(search, 'M', last, true)? {
            let scope = paths.scope(&row.file, &row.package);
            m.packages.insert(scope.clone(), row.package);
            if let Some(name) = row.source.strip_prefix('!') {
                m.fields.insert(qualify(&scope, name));
            } else {
                m.direct.insert(qualify(&scope, &row.source));
            }
        }
        if m.direct.is_empty() {
            return Ok(m);
        }
        // A fully qualified direct method can only be promoted into types
        // embedding its receiver. Collect those candidates before following
        // parents, so a shared ancestor cannot pull in unrelated siblings.
        let direct = qualifier
            .is_some_and(|path| path.contains('/') && m.direct.contains(&qualify(path, owner)));
        if direct && def {
            return Ok(m);
        }
        let mut pending = vec![owner.to_owned()];
        if direct {
            let mut descendants = HashSet::new();
            while let Some(name) = pending.pop() {
                if descendants.insert(name.clone()) {
                    for row in deferred::rows(search, 'e', &name, true)? {
                        pending.push(row.source);
                    }
                }
            }
            pending.extend(descendants);
        }
        // All parents still participate in shadowing and ambiguity checks.
        // For promoted or unqualified queries, the declaring type is unknown
        // until resolution, so keep exploring both directions for references.
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            for row in deferred::rows(search, 'E', &name, true)? {
                let scope = paths.scope(&row.file, &row.package);
                let parent = cache.result(search, paths, &row, &scope)?;
                if parent == "?" {
                    continue;
                }
                m.packages.insert(scope.clone(), row.package);
                pending.push(row.source.rsplit(GO).next().unwrap().into());
                m.parents
                    .entry(qualify(&scope, &name))
                    .or_default()
                    .insert(parent);
            }
            if !def && !direct {
                for row in deferred::rows(search, 'e', &name, true)? {
                    pending.push(row.source);
                }
            }
        }
        Ok(m)
    }

    fn resolve(&self, owner: &str) -> Result<Option<String>> {
        nearest(owner, |name| {
            if self.fields.contains(name) {
                return Ok(Selection::Direct(None));
            }
            if self.direct.contains(name) {
                return Ok(Selection::Direct(Some(name.to_owned())));
            }
            Ok(Selection::Embedded(
                self.parents
                    .get(name)
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect(),
            ))
        })
    }
}

enum Selection {
    // Even a declaration without a usable type shadows deeper members.
    Direct(Option<String>),
    Embedded(Vec<String>),
}

// Stop at the first matching depth. Retain multiplicity when paths merge
// before the declaration, without expanding cyclic or diamond paths twice.
fn nearest(
    owner: &str,
    mut select: impl FnMut(&str) -> Result<Selection>,
) -> Result<Option<String>> {
    let mut frontier = HashMap::from([(owner.to_owned(), false)]);
    let mut seen = HashSet::new();
    for _ in 0..=MAX_STEPS {
        let mut result = None;
        let mut next = HashMap::new();
        for (ty, ambiguous) in frontier {
            if seen.contains(&ty) {
                continue;
            }
            match select(&ty)? {
                Selection::Direct(value) => {
                    if ambiguous || result.is_some() || value.is_none() {
                        return Ok(None);
                    }
                    result = value;
                }
                Selection::Embedded(parents) => {
                    for parent in parents {
                        next.entry(parent)
                            .and_modify(|v| *v = true)
                            .or_insert(ambiguous);
                    }
                }
            }
            seen.insert(ty);
        }
        if result.is_some() || next.is_empty() {
            return Ok(result);
        }
        frontier = next;
    }
    Ok(None)
}

// An explicit import on the root type or first call supplies its own
// namespace. Generic arguments can still contain caller-relative types.
fn chain_context<'a>(
    recipe: &str,
    file: &'a str,
    pkg: &'a str,
    dots: bool,
) -> Option<(&'a str, &'a str)> {
    let root = recipe
        .strip_prefix(';')
        .unwrap_or(recipe)
        .split(';')
        .next()
        .unwrap();
    if root.contains(GO) && !recipe.contains('<') {
        None
    } else {
        Some((if dots { file } else { directory(file) }, pkg))
    }
}

fn methods(
    search: &Search,
    paths: &Packages,
    qualifier: Option<&str>,
    owner: &str,
    last: &str,
    def: bool,
    hits: &mut Hits,
) -> Result<()> {
    let mut cache = Signatures::load_dots(search)?;
    let m = Members::load(search, paths, qualifier, owner, last, def, &mut cache)?;
    let mut roots = HashSet::new();
    for ty in m.direct.iter().chain(m.parents.keys()) {
        let Some((scope, name)) = ty.split_once(GO) else {
            continue;
        };
        if name == owner
            && qualifier.is_none_or(|q| q == scope || m.packages.get(scope).is_some_and(|p| q == p))
            && let Some(root) = m.resolve(ty)?
        {
            roots.insert(root);
        }
    }
    if roots.is_empty() {
        return Ok(());
    }
    let mut targets = roots.clone();
    if !def {
        for ty in m.parents.keys() {
            if m.resolve(ty)?.is_some_and(|r| roots.contains(&r)) {
                targets.insert(ty.clone());
            }
        }
        let mut sites = deferred::rows(search, 'G', last, false)?;
        let mut matches = HashMap::new();
        for site in &mut sites {
            // The target set is fixed for this query. Cache misses as well as
            // hits, but retain each site's own path and line numbers.
            let recipe = site.source.as_str();
            let context = chain_context(
                recipe,
                &site.file,
                &site.package,
                cache.dots.contains_key(&site.file),
            );
            let matched =
                crate::type_resolution::cached_match(&mut matches, (recipe, context), || {
                    let caller = paths.scope(&site.file, &site.package);
                    Ok(cache
                        .chain(search, paths, &site.file, &caller, recipe)?
                        .is_some_and(|owner| targets.contains(base(&owner))))
                })?;
            if matched {
                hits.push((site.file.clone(), std::mem::take(&mut site.lines)));
            }
        }
    }
    let mut keys = HashMap::<String, HashSet<&str>>::new();
    for ty in &targets {
        let Some((scope, name)) = ty.split_once(GO) else {
            continue;
        };
        keys.entry(format!("{name}.{last}"))
            .or_default()
            .insert(scope);
    }
    let mut stmt = search.db.prepare(include_str!("search.sql"))?;
    let mut package = search
        .db
        .prepare("SELECT name FROM go_names WHERE blob=?")?;
    let mut imports = Vec::new();
    for (local, scopes) in keys {
        let key = go::key(&local, None);
        search.db.execute("DELETE FROM matches", [])?;
        if def {
            search.extra(&format!("{}{key}", go::INTERFACE), true)?;
        }
        if search.compressed {
            crate::blocks::lookup(search.db, &key, def, search.jobs)?;
        }
        let mut rows = stmt.query(params![search.id, key, def, true])?;
        while let Some(row) = rows.next()? {
            let file: String = row.get(0)?;
            let pkg: String = package.query_row([row.get::<_, i64>(2)?], |r| r.get(0))?;
            if scopes.contains(paths.scope(&file, &pkg).as_str()) {
                hits.push((file, lines::unpack(row.get_ref(1)?)?));
            }
        }
        drop(rows);
        if !def {
            imports.extend(
                scopes
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .map(|scope| go::key(&local, Some(scope))),
            );
        }
    }
    imported_calls(search, imports, hits)
}

// Cache both positive and negative lookups for the duration of one query.
#[derive(Default)]
struct Signatures {
    pending: HashSet<(String, String)>,
    initializers: HashMap<String, HashMap<String, Vec<deferred::Row>>>,
    variables: HashMap<(String, String), Option<String>>,
    dots: HashMap<String, Vec<String>>,
    type_paths: HashMap<String, HashSet<String>>,
    values: HashMap<String, HashMap<String, Option<String>>>,
    parents: HashMap<String, HashMap<String, Vec<String>>>,
    blockers: HashMap<String, HashSet<String>>,
}

impl Signatures {
    fn load_dots(search: &Search) -> Result<Self> {
        let mut cache = Self::default();
        for row in deferred::rows(search, 'D', "", true)? {
            cache.dots.entry(row.file).or_default().push(row.source);
        }
        Ok(cache)
    }

    // Dot imports apply only in the file where the bare name occurs.
    fn scope(
        &mut self,
        search: &Search,
        paths: &Packages,
        file: &str,
        pkg: &str,
        name: &str,
    ) -> Result<Option<String>> {
        let Some(imports) = self.dots.get(file) else {
            return Ok(Some(pkg.into()));
        };
        if name.contains(GO) || !name.starts_with(char::is_uppercase) {
            return Ok(Some(pkg.into()));
        }
        if !self.type_paths.contains_key(name) {
            let key = go::key(name, None);
            search.db.execute("DELETE FROM matches", [])?;
            if search.compressed {
                crate::blocks::lookup(search.db, &key, true, search.jobs)?;
            }
            let mut stmt = search.db.prepare_cached(include_str!("search.sql"))?;
            let mut rows = stmt.query(params![search.id, key, true, false])?;
            let mut found = HashSet::new();
            while let Some(row) = rows.next()? {
                found.insert(paths.import_path(directory(row.get_ref(0)?.as_str()?)));
            }
            self.type_paths.insert(name.to_owned(), found);
        }
        let found = &self.type_paths[name];
        let mut choices = imports.iter().filter(|p| found.contains(*p));
        let Some(path) = choices.next() else {
            return Ok(Some(pkg.into()));
        };
        if choices.next().is_some() || found.contains(pkg) {
            return Ok(None);
        }
        Ok(Some(path.clone()))
    }

    fn result(
        &mut self,
        search: &Search,
        paths: &Packages,
        row: &deferred::Row,
        pkg: &str,
    ) -> Result<String> {
        let Some(scope) = self.scope(search, paths, &row.file, pkg, base(&row.source))? else {
            return Ok("?".into());
        };
        if scope == pkg {
            return Ok(qualify(pkg, &row.source));
        }
        Ok(qualify(pkg, &format!("{scope}{GO}{}", row.source)))
    }

    fn lookup(
        &mut self,
        search: &Search,
        paths: &Packages,
        scope: &str,
        key: &str,
    ) -> Result<Option<Option<String>>> {
        if !self.values.contains_key(key) {
            let mut signatures = HashMap::new();
            for row in deferred::rows(search, 'G', key, true)? {
                let pkg = paths.scope(&row.file, &row.package);
                let ty = self.result(search, paths, &row, &pkg)?;
                let entry = signatures.entry(pkg).or_insert_with(|| Some(ty.clone()));
                if entry.as_ref() != Some(&ty) {
                    *entry = None;
                }
            }
            self.values.insert(key.to_owned(), signatures);
        }
        Ok(self.values[key].get(scope).cloned())
    }

    fn member(
        &mut self,
        search: &Search,
        paths: &Packages,
        owner: &str,
        op: &str,
    ) -> Result<Option<String>> {
        nearest(owner, |ty| {
            let Some((scope, name)) = ty.split_once(GO) else {
                return Ok(Selection::Direct(None));
            };
            let key = format!("{name}.{op}");
            if let Some(value) = self.lookup(search, paths, scope, &key)? {
                return Ok(Selection::Direct(value));
            }
            if !self.parents.contains_key(name) {
                let mut edges = HashMap::<String, Vec<String>>::new();
                for row in deferred::rows(search, 'E', name, true)? {
                    let pkg = paths.scope(&row.file, &row.package);
                    let parent = self.result(search, paths, &row, &pkg)?;
                    if parent == "?" {
                        continue;
                    }
                    let parents = edges.entry(pkg).or_default();
                    if !parents.contains(&parent) {
                        parents.push(parent);
                    }
                }
                self.parents.insert(name.to_owned(), edges);
            }
            if let Some(parents) = self.parents[name].get(scope) {
                // A method with no usable return type also hides deeper methods.
                let member = op.trim_start_matches('%').split('#').next().unwrap();
                if !self.blockers.contains_key(member) {
                    let mut blockers = HashSet::new();
                    for row in deferred::rows(search, 'M', member, true)? {
                        blockers.insert(qualify(
                            &paths.scope(&row.file, &row.package),
                            row.source.trim_start_matches('!'),
                        ));
                    }
                    self.blockers.insert(member.into(), blockers);
                }
                if self.blockers[member].contains(ty) {
                    return Ok(Selection::Direct(None));
                }
                return Ok(Selection::Embedded(parents.clone()));
            }
            Ok(Selection::Embedded(vec![]))
        })
    }
    // Initializers run in the declaring file's import scope, even when only
    // the declaration changes between revisions. Bound cycles across blobs.
    fn variable(
        &mut self,
        search: &Search,
        paths: &Packages,
        scope: &str,
        name: &str,
    ) -> Result<Option<String>> {
        let id = (scope.to_owned(), name.to_owned());
        if let Some(value) = self.variables.get(&id) {
            return Ok(value.clone());
        }
        if self.pending.len() >= MAX_STEPS || !self.pending.insert(id.clone()) {
            return Ok(None);
        }
        // One name can occur in hundreds of packages (e.g. SchemeGroupVersion).
        // Read the posting list once, but evaluate only the requested package.
        if !self.initializers.contains_key(name) {
            let mut groups = HashMap::<String, Vec<deferred::Row>>::new();
            for row in deferred::rows(search, 'G', name, true)? {
                groups
                    .entry(paths.scope(&row.file, &row.package))
                    .or_default()
                    .push(row);
            }
            self.initializers.insert(name.into(), groups);
        }
        let rows = self
            .initializers
            .get_mut(name)
            .unwrap()
            .remove(scope)
            .unwrap_or_default();
        let mut result = None;
        for row in &rows {
            let value =
                if let Some(recipe) = row.source.strip_prefix(crate::type_resolution::INTERNAL) {
                    self.chain(search, paths, &row.file, scope, recipe)?
                } else {
                    Some(self.result(search, paths, row, scope)?)
                };
            if value.is_none() || result.is_some() && result != value {
                result = None;
                break;
            }
            result = value;
        }
        self.pending.remove(&id);
        if result.is_some() || self.pending.is_empty() {
            self.variables.insert(id, result.clone());
        } else if !rows.is_empty() {
            // A nested lookup can exhaust the depth budget. Retry it as a root.
            self.initializers
                .get_mut(name)
                .unwrap()
                .insert(scope.into(), rows);
        }
        Ok(result)
    }

    fn chain(
        &mut self,
        search: &Search,
        paths: &Packages,
        file: &str,
        caller: &str,
        recipe: &str,
    ) -> Result<Option<String>> {
        let mut parts = recipe.split(';');
        let root = parts.next().unwrap();
        let Some(scope) = self.scope(search, paths, file, caller, base(root))? else {
            return Ok(None);
        };
        let mut owner = if scope == caller {
            qualify(caller, root)
        } else {
            qualify(caller, &format!("{scope}{GO}{root}"))
        };
        for op in parts {
            if base(&owner) == "!fn" {
                let Some(result) = go::invoke(&owner, op) else {
                    return Ok(None);
                };
                owner = result;
                continue;
            }
            if matches!(
                op,
                go::INDEX | go::RANGE_FIRST | go::RECEIVE | go::MAP_VALUE
            ) {
                if let Some((scope, name)) = base(&owner).split_once(GO) {
                    let key = format!("{name}.{}", go::CONTAINER);
                    let Some(Some(template)) = self.lookup(search, paths, scope, &key)? else {
                        return Ok(None);
                    };
                    owner = substitute(&template, &arguments(&owner), None);
                }
                let Some(element) = go::project(&owner, op) else {
                    return Ok(None);
                };
                owner = element;
                continue;
            }
            let template = if owner.is_empty() {
                let resolved;
                let (path, name) = if let Some(pair) = base(op).split_once(GO) {
                    pair
                } else {
                    let bare = base(op)
                        .split('#')
                        .next()
                        .unwrap()
                        .trim_end_matches(go::TYPE_MARKER);
                    let Some(scope) = self.scope(search, paths, file, caller, bare)? else {
                        return Ok(None);
                    };
                    resolved = scope;
                    (resolved.as_str(), base(op))
                };
                let conversion = name.strip_suffix(go::TYPE_MARKER);
                let key = conversion.unwrap_or(name);
                if key.starts_with("!var:") {
                    self.variable(search, paths, path, key)?
                } else {
                    match self.lookup(search, paths, path, key)?.flatten() {
                        Some(ty) if ty == go::TYPE_MARKER => conversion.map(|t| qualify(path, t)),
                        result => result,
                    }
                }
            } else {
                self.member(search, paths, base(&owner), base(op))?
            };
            let Some(template) = template else {
                return Ok(None);
            };
            let params = qualify(caller, op);
            owner = substitute(&template, &arguments(&owner), Some(&arguments(&params)));
        }
        Ok(Some(owner))
    }
}
