//! Resolve file-local type slots against declarations in the active snapshot.
use super::*;
use anyhow::Context;

#[derive(Default)]
pub(super) struct Nested {
    contexts: HashMap<(i64, usize), String>,
    declarations: HashMap<String, HashMap<String, String>>,
    parents: HashMap<String, Vec<String>>,
    resolved: HashMap<(i64, String), String>,
}

impl Nested {
    fn lookup(&mut self, r: &Resolver<'_>, blob: i64, base: &str) -> Result<String> {
        let (slot, raw) = base[1..].split_once('|').context("Invalid Java scope")?;
        let name = raw.rsplit('.').next().unwrap().trim_start_matches('=');
        if !self.declarations.contains_key(name) {
            let sql = format!(
                "{LAYERS} SELECT o.name,t.access FROM layers CROSS JOIN java_nested t CROSS JOIN files f CROSS JOIN java_types o
                 WHERE t.name=?2 AND o.id=t.owner {ACTIVE}");
            let mut stmt = r.search.db.prepare_cached(&sql)?;
            let mut declarations = HashMap::new();
            for row in stmt.query_map(params![r.search.id, name], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })? {
                let (owner, access) = row?;
                declarations
                    .entry(owner)
                    .and_modify(|old: &mut String| {
                        if *old != access {
                            *old = "-".into()
                        }
                    })
                    .or_insert(access);
            }
            self.declarations.insert(name.into(), declarations);
        }
        let declarations = &self.declarations[name];
        // Most imported names have no member-type declaration anywhere
        // in this snapshot. Their full fallback needs no scope lookup.
        if declarations.is_empty()
            && let Some(path) = raw.strip_prefix('=')
        {
            return Ok(path.into());
        }
        let context = match self.contexts.entry((blob, slot.parse()?)) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let key = *e.key();
                e.insert(
                    r.search
                        .db
                        .prepare_cached("SELECT scopes FROM java_contexts WHERE blob=? AND slot=?")?
                        .query_row(params![blob, key.1], |row| row.get(0))?,
                )
            }
        };
        let mut scopes = context.split('|');
        let package = scopes.next().unwrap();
        if !declarations.is_empty() {
            for scope in scopes {
                let mut pending = vec![scope.to_owned()];
                let mut seen = HashSet::new();
                let mut hit = None;
                while let Some(owner) = pending.pop() {
                    if !seen.insert(owner.clone()) {
                        continue;
                    }
                    if seen.len() > 256 {
                        return Ok("?".into());
                    }
                    if let Some(access) = declarations.get(&owner) {
                        if hit.is_some() || (access != "+" && access != package) {
                            return Ok("?".into());
                        }
                        hit = Some(format!("{owner}.{name}"));
                        continue;
                    }
                    if !self.parents.contains_key(&owner) {
                        let parents = r
                            .edges(Direction::Parents, &owner)?
                            .into_iter()
                            .map(|(_, p, _)| p)
                            .collect();
                        self.parents.insert(owner.clone(), parents);
                    }
                    pending.extend(self.parents[&owner].iter().cloned());
                }
                if let Some(ty) = hit {
                    return Ok(ty);
                }
            }
        }
        Ok(if let Some(path) = raw.strip_prefix('=') {
            path.into()
        } else if package.is_empty() {
            raw.into()
        } else {
            format!("{package}.{raw}")
        })
    }
}

impl Resolver<'_> {
    pub(super) fn normalize(&self, blob: i64, ty: String) -> Result<String> {
        // Resolve an inherited element in the declaring blob, before the
        // array crosses a file boundary through a field or return type.
        if let Some(element) = ty.strip_prefix("[]<").and_then(|s| s.strip_suffix('>'))
            && element.starts_with('~')
        {
            return Ok(format!("[]<{}>", self.normalize(blob, element.to_owned())?));
        }
        if !ty.starts_with('~') {
            return Ok(ty);
        }
        let base = erased(&ty);
        let mut cache = self.nested.borrow_mut();
        let key = (blob, base.to_owned());
        if !cache.resolved.contains_key(&key) {
            let result = cache.lookup(self, blob, base)?;
            cache.resolved.insert(key.clone(), result);
        }
        Ok(format!("{}{}", cache.resolved[&key], &ty[base.len()..]))
    }
}
