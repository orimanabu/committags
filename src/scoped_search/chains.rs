//! Follow annotated TypeScript and Python results in the active snapshot. Only caller
//! sites ending in the requested member need to be evaluated.
use super::{Item, Resolver};
use crate::{
    Hits, lines,
    type_resolution::{INTERNAL, arguments, base, instantiate, substitute},
};
use anyhow::Result;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

// Local names in a signature belong to the file declaring that signature.
// Replace each named type with a query-local ID before substituting arguments
// from other files. Builtins, unknowns and parameter slots have reserved names.
#[derive(Default)]
struct Names {
    ids: HashMap<Item, usize>,
    items: Vec<Item>,
}

impl Names {
    fn bind(&mut self, file: &Path, ty: &str) -> String {
        let mut result = String::new();
        for part in ty.split_inclusive(['<', '>', ',']) {
            let atom = part.trim_end_matches(['<', '>', ',']);
            if atom.is_empty() || atom.starts_with(['%', '@', '^', '?']) {
                result.push_str(atom);
            } else {
                let item = Item {
                    file: file.to_owned(),
                    name: atom.to_owned(),
                };
                let id = self.ids.entry(item.clone()).or_insert_with(|| {
                    self.items.push(item);
                    self.items.len() - 1
                });
                result.push_str(&id.to_string());
            }
            result.push_str(&part[atom.len()..]);
        }
        result
    }

    fn get(&self, ty: &str) -> Option<(usize, &Item)> {
        let id = base(ty).parse::<usize>().ok()?;
        Some((id, self.items.get(id)?))
    }
}

fn parts(atom: &str) -> (&str, &str) {
    atom.split_once('|').unwrap_or((atom, ""))
}

#[derive(Default)]
struct Chains {
    names: Names,
    sites: HashMap<String, HashMap<PathBuf, Vec<String>>>,
    steps: HashMap<(String, String), Vec<String>>,
}

impl Chains {
    fn load(&mut self, r: &mut Resolver, key: &str) -> Result<()> {
        if !self.sites.contains_key(key) {
            let mut files = HashMap::<PathBuf, Vec<String>>::new();
            let mut rows = super::site_rows(&mut r.sites, r.db, r.id, key, true)?;
            while let Some(row) = rows.next()? {
                files
                    .entry(PathBuf::from(row.get::<_, String>(0)?))
                    .or_default()
                    .push(r.reader.source(r.db, row.get_ref(1)?)?.into_owned());
            }
            self.sites.insert(key.into(), files);
        }
        Ok(())
    }

    // Never bind an ambiguous documentation-only name by iteration order.
    // Prefer a unique definition under the caller's own src/ tree so a
    // generated copy elsewhere does not mask the source declaration.
    fn jsdoc_file(
        &mut self,
        r: &mut Resolver,
        caller: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>> {
        self.load(r, name)?;
        let files = &self.sites[name];
        if files.contains_key(caller) {
            return Ok(Some(caller.to_owned()));
        }
        let root = caller
            .ancestors()
            .find(|p| p.file_name().is_some_and(|s| s == "src"));
        let mut all = files.keys().filter(|p| {
            matches!(
                p.extension().and_then(|s| s.to_str()),
                Some("js" | "jsx" | "cjs" | "mjs")
            )
        });
        if let Some(root) = root {
            let mut local = all.clone().filter(|p| p.starts_with(root));
            if let Some(first) = local.next() {
                return Ok(local.next().is_none().then(|| first.clone()));
            }
        }
        let first = all.next();
        Ok(first.filter(|_| all.next().is_none()).cloned())
    }

    fn call(&mut self, r: &mut Resolver, receiver: &str, op: &str) -> Result<Vec<String>> {
        let member = base(op);
        let mut todo = vec![receiver.to_owned()];
        let mut seen = HashSet::new();
        let mut found = HashSet::new();
        while let Some(ty) = todo.pop() {
            if seen.len() >= 64 || found.len() > 64 {
                return Ok(vec![]);
            }
            if !seen.insert(ty.clone()) {
                continue;
            }
            let Some(origin) = self.names.get(&ty).map(|(_, item)| item.clone()) else {
                continue;
            };
            let (name, source) = parts(&origin.name);
            let mut files = vec![];
            if source == crate::type_resolution::JSDOC_SOURCE {
                files.extend(self.jsdoc_file(r, &origin.file, name)?);
            } else {
                r.imports.resolves(&origin.file, source, |path| {
                    files.push(path.to_owned());
                    false
                })?;
            }
            if files.is_empty() {
                continue;
            }
            let symbol = if member == "%call" {
                name.into()
            } else {
                format!("{name}.{member}")
            };
            let key = format!("{INTERNAL}R{symbol}");
            self.load(r, &key)?;
            for file in files {
                if let Some(signatures) = self.sites[&key].get(&file) {
                    for sig in signatures {
                        if sig == "%this" {
                            found.insert(receiver.to_owned());
                            continue;
                        }
                        let template = self.names.bind(&file, sig);
                        let value = substitute(&template, &arguments(&ty), Some(&arguments(op)));
                        if value != "?" {
                            found.insert(value);
                        }
                    }
                    continue;
                }
                // Do not cross an overriding declaration without an annotation.
                self.load(r, &symbol)?;
                if self.sites[&symbol].contains_key(&file) {
                    continue;
                }
                let parent_key = format!("{INTERNAL}P{name}");
                self.load(r, &parent_key)?;
                let mut explicit = false;
                for edge in r.forward_edges(name)?.iter().filter(|e| e.file == file) {
                    explicit = true;
                    let mut target = edge.target.clone();
                    if !edge.source.is_empty() {
                        target.push('|');
                        target.push_str(&edge.source);
                    }
                    if edge.inherits {
                        if member == "%call" {
                            continue;
                        }
                        let template = self.sites[&parent_key]
                            .get(&file)
                            .and_then(|parents| parents.iter().find(|p| base(p) == target))
                            .unwrap_or(&target);
                        let bound = self.names.bind(&file, template);
                        todo.push(instantiate(&bound, &arguments(&ty)));
                    } else {
                        todo.push(format!(
                            "{}{}",
                            self.names.bind(&file, &target),
                            &ty[base(&ty).len()..]
                        ));
                    }
                }
                if !explicit
                    && name != "default"
                    && let Some(stars) = r.star_indices.get(&file)
                {
                    for &index in stars {
                        let edge = &r.stars[index];
                        let target = self.names.bind(&file, &format!("{name}|{}", edge.source));
                        todo.push(format!("{target}{}", &ty[base(&ty).len()..]));
                    }
                }
            }
        }
        Ok(found.into_iter().collect())
    }

    fn step(&mut self, r: &mut Resolver, ty: &str, op: &str) -> Result<Vec<String>> {
        if op == "%await" {
            return Ok(crate::type_resolution::await_output(ty, "%Promise")
                .into_iter()
                .collect());
        }
        let args = arguments(ty);
        let index = match (base(ty), base(op)) {
            ("%Mapping", "%values" | "%get")
            | ("%Sequence" | "%Mapping", "%index")
            | ("%Sequence" | "%Iterable", "%element")
            | ("%Array", "%index" | "%arrayItem" | "find" | "findLast" | "at" | "pop" | "shift") => {
                Some(0)
            }
            ("%Map", "get") => Some(1),
            ("%Array" | "%Set" | "%Iterator", "%element") => Some(0),
            ("%Map", "values" | "keys") => {
                let idx = usize::from(op == "values");
                return Ok(vec![format!(
                    "%Iterator<{}>",
                    args.get(idx).unwrap_or(&"?")
                )]);
            }
            ("%Set", "values") | ("%Array", "values") => {
                return Ok(vec![format!("%Iterator<{}>", args.first().unwrap_or(&"?"))]);
            }
            ("%Array", "slice" | "filter" | "reverse" | "sort") => return Ok(vec![ty.into()]),
            _ => None,
        };
        if let Some(i) = index {
            return Ok(args.get(i).map(|s| vec![s.to_string()]).unwrap_or_default());
        }
        if ty.starts_with('%') || matches!(op, "%index" | "%await" | "%element" | "%arrayItem") {
            return Ok(vec![]);
        }
        let op = if op == "%get" { "get" } else { op };
        let key = (ty.to_owned(), op.to_owned());
        if let Some(result) = self.steps.get(&key) {
            return Ok(result.clone());
        }
        let result = self.call(r, ty, op)?;
        self.steps.insert(key, result.clone());
        Ok(result)
    }
}

// Most calls have a single target. Expand explicit unions,
// including ones returned by an intermediate method.
fn expand_union(ty: String, out: &mut impl Extend<String>) {
    if base(&ty) == crate::type_resolution::UNION {
        out.extend(arguments(&ty).into_iter().map(str::to_owned));
    } else {
        out.extend(std::iter::once(ty));
    }
}

pub(super) fn references(r: &mut Resolver, targets: &HashSet<Item>, hits: &mut Hits) -> Result<()> {
    let Some(member) = r.suffix.strip_prefix('.') else {
        return Ok(());
    };
    let mut stmt = super::site_statement(r.db)?;
    let mut rows = super::site_rows(
        &mut stmt,
        r.db,
        r.id,
        &format!("{INTERNAL}C{member}"),
        false,
    )?;
    let mut chains = Chains::default();
    // IDs include the declaring file and import source. Generic arguments
    // no longer affect matching once the final receiver has been resolved.
    let mut matches = HashMap::new();
    while let Some(row) = rows.next()? {
        let caller: String = row.get(0)?;
        let file = Path::new(&caller);
        let source = r.reader.source(r.db, row.get_ref(1)?)?;
        let mut recipe = source.split(';');
        let mut types = Vec::new();
        expand_union(chains.names.bind(file, recipe.next().unwrap()), &mut types);
        for op in recipe.take(crate::type_resolution::MAX_STEPS) {
            let op = if let Some((name, args)) = op.split_once('<') {
                format!("{name}<{}", chains.names.bind(file, args))
            } else {
                op.into()
            };
            let mut next = HashSet::new();
            for ty in types {
                for result in chains.step(r, &ty, &op)? {
                    expand_union(result, &mut next);
                }
            }
            if next.len() > 64 {
                next.clear();
            }
            types = next.into_iter().collect();
            if types.is_empty() {
                break;
            }
        }
        for ty in types {
            let Some((id, _)) = chains.names.get(&ty) else {
                continue;
            };
            if crate::type_resolution::cached_match(&mut matches, id, || {
                let origin = &chains.names.items[id];
                let (name, source) = parts(&origin.name);
                if source == crate::type_resolution::JSDOC_SOURCE {
                    let name = name.to_owned();
                    let caller = origin.file.clone();
                    return Ok(chains
                        .jsdoc_file(r, &caller, &name)?
                        .is_some_and(|file| targets.contains(&Item { file, name })));
                }
                r.imports.resolves(&origin.file, source, |path| {
                    targets.contains(&Item {
                        file: path.to_owned(),
                        name: name.to_owned(),
                    })
                })
            })? {
                hits.push((caller, lines::unpack(row.get_ref(2)?)?));
                break;
            }
        }
    }
    Ok(())
}
