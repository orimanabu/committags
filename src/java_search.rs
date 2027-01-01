//! Resolve Java inheritance and method chains against the selected snapshot.
mod nested;
use crate::{
    Hits, Lookup, Search,
    scoped_search::{ACTIVE, LAYERS},
    syntax::java::library_result,
};
use anyhow::Result;
use rusqlite::params;
use std::collections::{HashMap, HashSet};

use crate::type_resolution::{arguments, base as erased, instantiate};

enum Direction {
    Parents,
    Signatures,
    Children,
    ShortChild,
    ShortParent,
}

struct Resolver<'a> {
    search: &'a Search<'a>,
    member: &'a str,
    definitions: HashMap<String, Hits>,
    nested: std::cell::RefCell<nested::Nested>,
    parents: HashMap<String, Vec<(String, bool)>>,
}

// An empty result alone cannot distinguish a missing dependency from a
// rejected overload. Only mismatches on the requested declarations count.
struct Dispatch<'a> {
    allowed: &'a HashSet<String>,
    rejected: bool,
    truncated: bool,
}

fn compatible(params: &str, args: &str) -> bool {
    let fixed = params.trim_end_matches('*');
    (args.len() == fixed.len() || (params.ends_with('*') && args.len() >= fixed.len()))
        && fixed
            .bytes()
            .zip(args.bytes())
            .all(|(p, a)| p == a || a == b'?' || p == b'?')
}

impl Resolver<'_> {
    fn edges(&self, direction: Direction, value: &str) -> Result<Vec<(String, String, bool)>> {
        let (parent, bindings) = if matches!(direction, Direction::Signatures) {
            (
                "COALESCE(b.signature,p.name)",
                "LEFT JOIN java_bindings b ON b.child=t.child AND b.parent=t.parent AND b.blob=t.blob",
            )
        } else {
            ("p.name", "")
        };
        let (side, key) = match direction {
            Direction::ShortChild => ("child", "simple"),
            Direction::ShortParent => ("parent", "simple"),
            Direction::Parents | Direction::Signatures => ("child", "name"),
            Direction::Children => ("parent", "name"),
        };
        let mut stmt = self.search.db.prepare_cached(&format!(
            "{LAYERS} SELECT c.name,{parent},t.interface FROM layers CROSS JOIN java_parents t CROSS JOIN files f
             CROSS JOIN java_types c CROSS JOIN java_types p {bindings}
             WHERE t.{side} IN (SELECT id FROM java_types WHERE {key}=?2)
               AND c.id=t.child AND p.id=t.parent {ACTIVE} ORDER BY t.interface"
        ))?;
        let rows = stmt.query_map(params![self.search.id, value], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // An unknown or conflicting overload blocks inference, including
    // fallback to a less specific inherited signature.
    fn returns(
        &self,
        owner: &str,
        method: &str,
        seen: &mut HashSet<String>,
        depth: usize,
        mut dispatch: Option<&mut Dispatch<'_>>,
    ) -> Result<HashSet<String>> {
        if depth >= 64 || seen.len() >= 256 {
            if let Some(state) = dispatch {
                state.truncated = true;
            }
            return Ok(HashSet::new());
        }
        if !seen.insert(owner.into()) {
            return Ok(HashSet::new());
        }
        let (name, shape) = method
            .split_once('!')
            .map_or((method, None), |(name, args)| (name, Some(args)));
        if dispatch.is_none()
            && let Some(result) = library_result(owner, method)
        {
            return Ok(HashSet::from([result]));
        }
        let args = arguments(owner);
        let mut stmt = self.search.db.prepare_cached(&format!(
            "{LAYERS} SELECT COALESCE(r.name,''),t.blob FROM layers CROSS JOIN java_returns t CROSS JOIN files f
             LEFT JOIN java_types r ON r.id=t.result
             WHERE t.owner=(SELECT id FROM java_types WHERE name=?2) AND t.method=?3 {ACTIVE}"
        ))?;
        let mut results = HashSet::new();
        let field = name.strip_prefix("%:").map(|field| format!("%{field}"));
        let mut rows = stmt.query(params![
            self.search.id,
            erased(owner),
            field.as_deref().unwrap_or(name)
        ])?;
        while let Some(row) = rows.next()? {
            let result = row.get_ref(0)?.as_str()?;
            let result = if let Some(ty) = result.strip_prefix('+') {
                ty
            } else if field.is_some() {
                // An instance field hides any static field of the same name.
                results.insert(String::new());
                continue;
            } else {
                result
            };
            let ty = if let Some((params, ty)) =
                result.strip_prefix('!').and_then(|s| s.split_once(':'))
            {
                if shape.is_some_and(|args| !compatible(params, args)) {
                    if let Some(state) = dispatch.as_deref_mut()
                        && state.allowed.contains(erased(owner))
                    {
                        state.rejected = true;
                    }
                    continue;
                }
                ty
            } else {
                result
            };
            results.insert(if dispatch.is_some() {
                erased(owner).to_owned()
            } else {
                let resolved = self.normalize(row.get(1)?, instantiate(ty, &args))?;
                // Only consult a direct slot bound once. Never expand recursive bounds.
                if resolved == "?" && ty.starts_with('@') && !name.starts_with('@') {
                    let bounds = self.returns(owner, ty, &mut HashSet::new(), depth + 1, None)?;
                    if bounds.len() == 1 {
                        bounds.into_iter().next().unwrap()
                    } else {
                        resolved
                    }
                } else {
                    resolved
                }
            });
        }
        drop(rows);
        drop(stmt);
        // A subclass can add an overload without hiding inherited lambda targets.
        let argument = name.starts_with("%arg:");
        if (results.is_empty() || argument) && !name.starts_with('@') && !name.starts_with("%sam:")
        {
            for (_, parent, interface) in self.edges(Direction::Signatures, erased(owner))? {
                let bound = instantiate(&parent, &args);
                results.extend(self.returns(
                    &bound,
                    method,
                    seen,
                    depth + 1,
                    dispatch.as_deref_mut(),
                )?);
                if !argument && !interface && !results.is_empty() {
                    break;
                }
            }
        }
        Ok(results)
    }

    // Resolve forwarding at query time so editing only a parent interface
    // changes the inferred type without reindexing unchanged descendants.
    fn sam_types(&self, target: &str, sam: &str) -> Result<HashSet<String>> {
        let Some((arity, _)) = sam.strip_prefix("%sam:").and_then(|s| s.split_once(':')) else {
            return Ok(HashSet::new());
        };
        let mut current = target.to_owned();
        let mut seen = HashSet::new();
        let mut defaults = HashSet::new();
        while seen.len() < 64 && seen.insert(erased(&current).to_owned()) {
            let lookup = |key: &str| self.returns(&current, key, &mut HashSet::new(), 0, None);
            let types = lookup(sam)?;
            if !types.is_empty() {
                // Conservatively reject a possible override of the same name
                // and arity, even when the erased parameter types may differ.
                if !defaults.is_empty()
                    && !defaults.is_disjoint(&lookup(&format!("%sam:name:{arity}"))?)
                {
                    return Ok(HashSet::new());
                }
                return Ok(types);
            }
            let parents = lookup("%sam:parent")?;
            if parents.len() != 1 {
                break;
            }
            defaults.extend(lookup(&format!("%sam:default:{arity}"))?);
            current = parents.into_iter().next().unwrap();
        }
        Ok(HashSet::new())
    }

    // Ignore non-functional overloads (e.g. source(String)), but never choose
    // between two indexed functional interfaces of the same lambda arity.
    fn lambda_parameter(&self, targets: HashSet<String>, sam: &str) -> Result<Option<String>> {
        let mut found = None;
        for target in targets {
            let types = self.sam_types(&target, sam)?;
            if types.is_empty() {
                continue;
            }
            if found.is_some() || types.len() != 1 {
                return Ok(None);
            }
            found = types.into_iter().next();
        }
        Ok(found)
    }

    fn resolve_chain(
        &self,
        ty: &str,
        path: &str,
        cache: &mut HashMap<(String, String), Option<String>>,
    ) -> Result<Option<String>> {
        let mut current = ty.to_owned();
        let mut steps = path.split('#').filter(|s| !s.is_empty());
        while let Some(method) = steps.next() {
            if method == "[]" {
                let Some(element) = current
                    .strip_prefix("[]<")
                    .and_then(|s| s.strip_suffix('>'))
                else {
                    return Ok(None);
                };
                current = element.to_owned();
                continue;
            }
            if let Some(result) = library_result(&current, method) {
                current = result;
                continue;
            }
            // Cache by the complete receiver: Box<A> and Box<B> can occur on one line.
            let sam = if method.starts_with("%arg:") {
                let Some(sam) = steps.next().filter(|s| s.starts_with("%sam:")) else {
                    return Ok(None);
                };
                Some(sam)
            } else {
                None
            };
            let key = (
                current.clone(),
                sam.map_or_else(|| method.to_owned(), |s| format!("{method}#{s}")),
            );
            let step = match cache.entry(key) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let results = if method.starts_with("%sam:") {
                        self.sam_types(&current, method)?
                    } else {
                        self.returns(&current, method, &mut HashSet::new(), 0, None)?
                    };
                    // Type.Member can also name a nested type. Prefer a declared field.
                    let result = if let Some(sam) = sam {
                        self.lambda_parameter(results, sam)?
                    } else if results.is_empty()
                        && let Some(nested) = method.strip_prefix("%:")
                        && nested.starts_with(char::is_uppercase)
                    {
                        Some(format!("{current}.{nested}"))
                    } else if results.len() == 1 {
                        results.into_iter().next()
                    } else {
                        None
                    };
                    e.insert(result.filter(|t| !t.is_empty() && t != "?" && !t.starts_with('@')))
                }
            };
            let Some(next) = step else { return Ok(None) };
            current.clone_from(next);
        }
        Ok(Some(erased(&current).to_owned()))
    }

    fn chains(
        &mut self,
        owner: &str,
        targets: &HashSet<String>,
        descendants: &HashSet<String>,
        allowed: &HashSet<String>,
        hits: &mut Hits,
    ) -> Result<()> {
        let mut stmt = self.search.db.prepare_cached(&format!(
            "{LAYERS} SELECT o.name,t.factory,f.path,t.line,t.blob FROM layers CROSS JOIN java_chains t CROSS JOIN files f
             CROSS JOIN java_types o WHERE t.member=?2 AND o.id=t.owner {ACTIVE}"
        ))?;
        let mut rows = stmt.query(params![self.search.id, self.member])?;
        let mut cache = HashMap::new();
        let mut dispatch = HashMap::new();
        // A direct receiver retains its simple name through nested lookup.
        fn simple(s: &str) -> &str {
            s.rsplit('.').next().unwrap()
        }
        let names: HashSet<_> = descendants
            .iter()
            .map(|s| simple(s))
            .chain([simple(owner)])
            .collect();
        let constructor = owner.rsplit('.').next() == Some(self.member);
        while let Some(row) = rows.next()? {
            let recipe = row.get_ref(1)?.as_str()?;
            if constructor || recipe == "%new" {
                if constructor
                    && recipe == "%new"
                    && self.normalize(row.get(4)?, row.get(0)?)? == owner
                {
                    hits.push((row.get(2)?, crate::lines::unpack(row.get_ref(3)?)?));
                }
                continue;
            }
            let (path, shape) = match recipe.rsplit_once('#') {
                Some((path, tail)) if tail.starts_with('!') => (path, tail),
                None if recipe.starts_with('!') => ("", recipe),
                _ => (recipe, ""),
            };
            let ty = row.get_ref(0)?.as_str()?;
            if path.is_empty()
                && ty.starts_with('~')
                && !names.contains(erased(ty).rsplit(['.', '|', '=']).next().unwrap())
            {
                continue;
            }
            let Some(result) =
                self.resolve_chain(&self.normalize(row.get(4)?, ty.into())?, path, &mut cache)?
            else {
                continue;
            };
            let exact = result == owner
                || (!owner.contains('.') && result.rsplit('.').next() == Some(owner));
            if !descendants.contains(&result) && !exact {
                continue;
            }
            let key = (result.clone(), shape.to_owned(), recipe.is_empty());
            let matched = if let Some(found) = dispatch.get(&key) {
                *found
            } else {
                let default = targets.contains(&result)
                    || (exact && (recipe.is_empty() || !self.definitions(&result)?.is_empty()));
                let mut matched = default;
                if !shape.is_empty() && descendants.contains(&result) {
                    let method = format!("{}{shape}", self.member);
                    let mut state = Dispatch {
                        allowed,
                        rejected: false,
                        truncated: false,
                    };
                    let roots =
                        self.returns(&result, &method, &mut HashSet::new(), 0, Some(&mut state))?;
                    if !roots.is_empty() {
                        matched = roots.iter().any(|r| allowed.contains(r));
                    } else if state.rejected && !state.truncated {
                        matched = false;
                    }
                }
                dispatch.insert(key, matched);
                matched
            };
            if matched {
                hits.push((row.get(2)?, crate::lines::unpack(row.get_ref(3)?)?));
            }
        }
        Ok(())
    }

    // Load direct postings before resolving overrides. Keep definitions and
    // references separate: a subclass need not declare the inherited member.
    fn batch(&mut self, owners: &HashSet<String>) -> Result<HashMap<String, Hits>> {
        let db = self.search.db;
        let mut keys: Vec<_> = owners
            .iter()
            .map(|ty| format!("{ty}.{}", self.member))
            .collect();
        keys.sort_unstable();
        db.execute_batch(
            "CREATE TEMP TABLE java_keys(symbol TEXT PRIMARY KEY, owner TEXT) WITHOUT ROWID;
            CREATE TEMP TABLE java_matches(symbol TEXT,blob INTEGER,def INTEGER,line BLOB)",
        )?;
        let mut insert = db.prepare("INSERT INTO java_keys VALUES(?,?)")?;
        for key in &keys {
            let (owner, _) = key.rsplit_once('.').unwrap();
            insert.execute([key.as_str(), owner])?;
            self.definitions.insert(owner.to_owned(), Vec::new());
            self.parents.insert(owner.to_owned(), Vec::new());
        }
        // Include parents outside the subtree and preserve class-first order.
        let mut edges = db.prepare(&format!(
            "{LAYERS} SELECT k.owner,p.name,t.interface FROM layers CROSS JOIN java_keys k
             CROSS JOIN java_types c CROSS JOIN java_parents t CROSS JOIN files f CROSS JOIN java_types p
             WHERE c.name=k.owner AND t.child=c.id AND p.id=t.parent {ACTIVE} ORDER BY t.interface"
        ))?;
        let mut rows = edges.query([self.search.id])?;
        while let Some(row) = rows.next()? {
            self.parents
                .get_mut(row.get_ref(0)?.as_str()?)
                .unwrap()
                .push((row.get(1)?, row.get(2)?));
        }
        if self.search.compressed {
            let mut save = db.prepare("INSERT INTO java_matches VALUES(?,?,?,?)")?;
            crate::blocks::lookup_many(db, &keys, |key, blob, def, line| {
                save.execute(params![key, blob, def, line])?;
                Ok(())
            })?;
        }
        let mut stmt = db.prepare(&format!(
            "{LAYERS}, postings AS MATERIALIZED (
            SELECT * FROM java_matches
            UNION ALL SELECT t.symbol,t.blob,t.def,t.line FROM java_keys k CROSS JOIN tags t WHERE t.symbol=k.symbol
            UNION ALL SELECT t.symbol,t.blob,t.def,t.line FROM tag_ranges r CROSS JOIN java_keys k
            CROSS JOIN ranged_tags t WHERE t.bucket=r.id AND t.symbol=k.symbol)
            SELECT t.symbol,f.path,t.def,t.line FROM layers CROSS JOIN postings t CROSS JOIN files f
            WHERE 1 {ACTIVE}"
        ))?;
        let mut rows = stmt.query([self.search.id])?;
        let mut refs = HashMap::<String, Hits>::new();
        while let Some(row) = rows.next()? {
            let key = row.get_ref(0)?.as_str()?;
            let (owner, _) = key.rsplit_once('.').unwrap();
            let map = if row.get::<_, bool>(2)? {
                &mut self.definitions
            } else {
                &mut refs
            };
            map.entry(owner.into())
                .or_default()
                .push((row.get(1)?, crate::lines::unpack(row.get_ref(3)?)?));
        }
        Ok(refs)
    }

    fn definitions(&mut self, owner: &str) -> Result<&Hits> {
        if !self.definitions.contains_key(owner) {
            let hits =
                self.search
                    .lookup(&format!("{owner}.{}", self.member), true, Lookup::Normal)?;
            self.definitions.insert(owner.to_owned(), hits);
        }
        Ok(&self.definitions[owner])
    }

    // A class declaration takes precedence over inherited interface methods.
    fn roots(
        &mut self,
        owner: &str,
        seen: &mut HashSet<String>,
        depth: usize,
    ) -> Result<Vec<String>> {
        if depth >= 64 || !seen.insert(owner.to_owned()) {
            return Ok(vec![]);
        }
        if !self.definitions(owner)?.is_empty() {
            return Ok(vec![owner.to_owned()]);
        }
        let mut roots = vec![];
        let parents = match self.parents.get(owner) {
            Some(parents) => parents.clone(),
            None => self
                .edges(Direction::Parents, owner)?
                .into_iter()
                .map(|(_, p, i)| (p, i))
                .collect(),
        };
        for (parent, interface) in parents {
            roots.extend(self.roots(&parent, seen, depth + 1)?);
            if !interface && !roots.is_empty() {
                break;
            }
        }
        Ok(roots)
    }
}

pub(super) fn search(search: &Search, symbol: &str, def: bool) -> Result<Hits> {
    let mut hits = search.lookup(symbol, def, Lookup::Normal)?;
    let Some((owner, member)) = symbol.rsplit_once('.') else {
        return Ok(hits);
    };
    if owner.rsplit('.').next() == Some(member) && (def || !owner.contains('.')) {
        return Ok(hits);
    }
    let mut r = Resolver {
        search,
        member,
        definitions: HashMap::new(),
        nested: Default::default(),
        parents: HashMap::new(),
    };
    if owner.rsplit('.').next() == Some(member) {
        let empty = HashSet::new();
        r.chains(owner, &empty, &empty, &empty, &mut hits)?;
        return Ok(hits);
    }
    let mut starts = HashSet::new();
    if owner.contains('.') {
        starts.insert(owner.to_owned());
    } else {
        for (child, _, _) in r.edges(Direction::ShortChild, owner)? {
            starts.insert(child);
        }
        if !def {
            for (_, parent, _) in r.edges(Direction::ShortParent, owner)? {
                starts.insert(parent);
            }
        }
    }
    // Start at the requested type, even if the definition lives above it.
    // A query for a subclass must not pick up calls on sibling classes.
    let mut pending = vec![];
    let mut allowed = HashSet::new();
    for start in starts {
        let roots = r.roots(&start, &mut HashSet::new(), 0)?;
        if roots.is_empty() {
            continue;
        }
        if def {
            for root in roots {
                hits.extend(r.definitions(&root)?.iter().cloned());
            }
        } else {
            allowed.extend(roots);
            pending.push(start);
        }
    }
    // Keep only descendants that still dispatch to the same declarations.
    let mut targets = HashSet::new();
    let mut visited = HashSet::new();
    while let Some(ty) = pending.pop() {
        if !visited.insert(ty.clone()) {
            continue;
        }
        // A child declaring a different overload may still use the parent.
        for (child, _, _) in r.edges(Direction::Children, &ty)? {
            pending.push(child);
        }
    }
    // Small hierarchies are cheaper to probe directly.
    const BATCH_THRESHOLD: usize = 32;
    let mut batch = if visited.len() >= BATCH_THRESHOLD {
        Some(r.batch(&visited)?)
    } else {
        None
    };
    for ty in &visited {
        let roots = r.roots(ty, &mut HashSet::new(), 0)?;
        if !roots.iter().any(|root| allowed.contains(root)) {
            continue;
        }
        targets.insert(ty.clone());
        if !allowed.contains(ty) {
            if let Some(refs) = batch.as_mut() {
                hits.extend(refs.remove(ty).unwrap_or_default());
                continue;
            }
            hits.extend(search.lookup(&format!("{ty}.{member}"), false, Lookup::ImportedCall)?);
        }
    }
    if !def {
        r.chains(owner, &targets, &visited, &allowed, &mut hits)?;
    }
    Ok(hits)
}
