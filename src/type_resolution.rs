//! Shared chain encoding, type arguments and file-local return resolution.

// Keep the cache local to one query with a fixed snapshot and target set.
pub(crate) fn cached_match<K: Eq + std::hash::Hash>(
    cache: &mut std::collections::HashMap<K, bool>,
    key: K,
    resolve: impl FnOnce() -> anyhow::Result<bool>,
) -> anyhow::Result<bool> {
    use std::collections::hash_map::Entry;
    Ok(match cache.entry(key) {
        Entry::Occupied(entry) => *entry.get(),
        Entry::Vacant(entry) => *entry.insert(resolve()?),
    })
}

// Reserved ts_scopes keys keep deferred operations separate from ordinary
// TypeScript and Python sites. Source paths remain relative to their own blob.
pub(crate) const INTERNAL: char = '\x1b';
// A JSDoc name with no lexical binding is resolved in the selected tree.
pub(crate) const JSDOC_SOURCE: &str = "\x1bJ";
pub(crate) const MAX_STEPS: usize = 8;
pub(crate) const UNION: &str = "%Union";
pub(crate) const MAX_UNION: usize = 8;

// Preserve each alternative's declaring module. Collapse nested unions but
// never truncate an oversized set, which would favor the first declaration.
pub(crate) fn union_args(types: impl IntoIterator<Item = String>) -> Option<String> {
    let mut members = Vec::new();
    for ty in types {
        if base(&ty) == UNION {
            members.extend(arguments(&ty).into_iter().map(str::to_owned));
        } else {
            members.push(ty);
        }
        if members.len() > MAX_UNION {
            return None;
        }
    }
    members.sort_unstable();
    members.dedup();
    (!members.is_empty()).then(|| format!("<{}>", members.join(",")))
}

pub(crate) fn chain_site(member: &str, root: &str, steps: &[impl AsRef<str>]) -> (String, String) {
    let mut recipe = root.to_owned();
    for step in steps {
        recipe.push(';');
        recipe.push_str(step.as_ref());
    }
    (format!("{INTERNAL}C{member}"), recipe)
}

// Type names contain type identifiers and nested argument lists.
// Split only at top-level commas, so Map<K,V> occupies one argument slot.
pub(crate) fn arguments(owner: &str) -> Vec<&str> {
    let Some((_, args)) = owner.strip_suffix('>').and_then(|s| s.split_once('<')) else {
        return vec![];
    };
    split_arguments(args)
}

// Language frontends choose the wrapper and decide when an await is legal.
pub(crate) fn await_output(ty: &str, wrapper: &str) -> Option<String> {
    (base(ty) == wrapper)
        .then(|| project_argument(ty, 1, 0))
        .flatten()
}

// Keys are qualified by the frontend. Bound both recursion and fan-out
// because a generic alias can duplicate its arguments at every step.
#[derive(Default)]
pub(crate) struct Aliases(std::collections::HashMap<String, Option<(usize, String)>>);

impl Aliases {
    pub(crate) fn insert(&mut self, name: String, arity: usize, template: Option<String>) {
        self.0
            .entry(name)
            .and_modify(|old| *old = None)
            .or_insert_with(|| template.map(|t| (arity, t)));
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(crate) fn names(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    pub(crate) fn expand_args(&self, mut args: Vec<String>) -> Vec<String> {
        if !self.is_empty() {
            for arg in &mut args {
                *arg = self
                    .expand(std::mem::take(arg))
                    .unwrap_or_else(|| "?".into());
            }
        }
        args
    }

    pub(crate) fn expand(&self, ty: String) -> Option<String> {
        if self.0.is_empty() {
            return Some(ty);
        }
        self.expand_inner(&ty, 0, &mut 128)
    }

    fn expand_inner(&self, ty: &str, depth: usize, budget: &mut usize) -> Option<String> {
        *budget = budget.checked_sub(1)?;
        if depth > MAX_STEPS || ty.len() > 16384 {
            return None;
        }
        let name = base(ty);
        let args = arguments(ty);
        if let Some(alias) = self.0.get(name) {
            let (arity, template) = alias.as_ref()?;
            // A bare generic alias can name an associated function even
            // when its arguments cannot be inferred at the call site.
            if !args.is_empty() && args.len() != *arity {
                return None;
            }
            let next = substitute(template, &args, None);
            if next == "?" {
                return None;
            }
            return self.expand_inner(&next, depth + 1, budget);
        }
        if args.is_empty() {
            return Some(ty.into());
        }
        let mut out = format!("{name}<");
        for (i, arg) in args.into_iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            out.push_str(&self.expand_inner(arg, depth + 1, budget)?);
            if out.len() >= 16384 {
                return None;
            }
        }
        out.push('>');
        Some(out)
    }
}

// Select a known element only when the container has the expected shape.
// Nested type arguments keep their own commas and substitution slots.
pub(crate) fn project_argument(ty: &str, arity: usize, index: usize) -> Option<String> {
    let args = arguments(ty);
    if args.len() != arity {
        return None;
    }
    let value = *args.get(index)?;
    (!matches!(value, "" | "?")).then(|| value.to_owned())
}

pub(crate) fn split_arguments(args: &str) -> Vec<&str> {
    let mut depth = 0usize;
    args.split(|c| match c {
        '<' | '[' | '(' => {
            depth += 1;
            false
        }
        '>' | ']' | ')' => {
            depth = depth.saturating_sub(1);
            false
        }
        ',' => depth == 0,
        _ => false,
    })
    .collect()
}

// A substitution is simultaneous: a slot inside an actual argument belongs to
// its caller, never to the declaration being instantiated here.
pub(crate) fn instantiate(template: &str, args: &[&str]) -> String {
    substitute(template, args, None)
}

// Class and method slots live in separate scopes. Substitute them in a single
// pass so unresolved arguments from a caller cannot capture another slot.
pub(crate) fn substitute(template: &str, args: &[&str], method_args: Option<&[&str]>) -> String {
    if !template.contains('@') && (method_args.is_none() || !template.contains('^')) {
        return template.to_owned();
    }
    let mut out = String::new();
    let mut rest = template;
    while let Some(index) = rest.find(|c| c == '@' || (c == '^' && method_args.is_some())) {
        let (prefix, slot) = rest.split_at(index);
        let values = if slot.starts_with('^') {
            method_args.unwrap_or_default()
        } else {
            args
        };
        let tail = &slot[1..];
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        let arg = tail[..digits]
            .parse::<usize>()
            .ok()
            .and_then(|i| values.get(i))
            .copied()
            .unwrap_or("?");
        // Bound expansion for recursive declarations such as A<T> extends A<Pair<T,T>>.
        if out.len() + prefix.len() + arg.len() > 16384 {
            return "?".into();
        }
        out.push_str(prefix);
        out.push_str(arg);
        rest = &tail[digits..];
    }
    out.push_str(rest);
    out
}

// A file-local declaration pass lets Go and Rust resolve forward calls without
// encoding a checkout path in a blob. Conflicting signatures stay unknown.
#[derive(Default)]
pub(crate) struct Returns(std::collections::HashMap<String, Option<String>>);

impl Returns {
    pub fn insert(&mut self, name: String, result: Option<String>) {
        self.0
            .entry(name)
            .and_modify(|old| {
                if *old != result {
                    *old = None;
                }
            })
            .or_insert(result);
    }

    pub fn resolve(&self, name: &str, owner: &str, params: &[String]) -> Option<String> {
        let template = self.0.get(name)?.as_ref()?;
        if matches!(template.as_str(), "%this" | "%convert") {
            return Some(owner.into());
        }
        let params: Vec<_> = params.iter().map(String::as_str).collect();
        let ty = substitute(template, &arguments(owner), Some(&params));
        (!ty.starts_with('?')).then_some(ty)
    }

    pub fn declares(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
}

pub(crate) fn base(ty: &str) -> &str {
    ty.split_once('<').map_or(ty, |(name, _)| name)
}

// Both grammars expose generic_type with type and type_arguments fields.
// Language-specific path resolution is applied to each named type separately.
pub(crate) fn named_type(
    mut node: tree_sitter::Node,
    slots: &[&str],
    depth: usize,
    resolve: &impl Fn(tree_sitter::Node) -> Option<String>,
) -> Option<String> {
    if depth >= MAX_STEPS {
        return None;
    }
    while matches!(
        node.kind(),
        "reference_type" | "pointer_type" | "parenthesized_type" | "type_elem"
    ) {
        node = if let Some(inner) = node.child_by_field_name("type") {
            inner
        } else if node.named_child_count() == 1 {
            node.named_child(0)?
        } else {
            return None;
        };
    }
    if node.kind() != "generic_type" {
        let name = resolve(node)?;
        // Language resolvers opt in to structural collection types. Recurse
        // with the same substitution slots as for ordinary type arguments.
        let component = |field: &str| {
            node.child_by_field_name(field)
                .and_then(|child| named_type(child, slots, depth + 1, resolve))
                .unwrap_or_else(|| "?".into())
        };
        match name.as_str() {
            "!tuple" => {
                let elements = node
                    .named_children(&mut node.walk())
                    .filter(|n| !n.is_extra())
                    .map(|child| {
                        named_type(child, slots, depth + 1, resolve).unwrap_or_else(|| "?".into())
                    })
                    .collect::<Vec<_>>();
                return Some(format!("!tuple<{}>", elements.join(",")));
            }
            "!chan" => return Some(format!("!chan<{}>", component("value"))),
            "!seq" => return Some(format!("!seq<{}>", component("element"))),
            "!map" => return Some(format!("!map<{},{}>", component("key"), component("value"))),
            _ => {}
        }
        return Some(
            slots
                .iter()
                .position(|s| *s == name)
                .map_or(name, |i| format!("@{i}")),
        );
    }
    let name = resolve(node.child_by_field_name("type")?)?;
    let args = node.child_by_field_name("type_arguments")?;
    let values = args
        .named_children(&mut args.walk())
        .filter(|n| !n.is_extra() && n.kind() != "lifetime")
        .map(|n| named_type(n, slots, depth + 1, resolve).unwrap_or_else(|| "?".into()))
        .collect::<Vec<_>>();
    Some(format!("{name}<{}>", values.join(",")))
}

// Explicit function parameters have their own scope, separate from the receiver.
pub(crate) fn result_type(
    decl: tree_sitter::Node,
    ty: tree_sitter::Node,
    owner: &str,
    resolve: impl Fn(tree_sitter::Node) -> Option<String>,
) -> Option<String> {
    let mut params = vec![];
    if let Some(list) = decl.child_by_field_name("type_parameters") {
        for param in list.named_children(&mut list.walk()) {
            if matches!(
                param.kind(),
                "type_parameter" | "type_parameter_declaration"
            ) {
                for name in param.children_by_field_name("name", &mut param.walk()) {
                    params.push(resolve(name)?);
                }
            }
        }
    }
    named_type(ty, &arguments(owner), 0, &|n| {
        let name = resolve(n)?;
        Some(
            params
                .iter()
                .position(|v| *v == name)
                .map_or(name, |i| format!("^{i}")),
        )
    })
}

pub(crate) fn explicit_args(
    call: tree_sitter::Node,
    resolve: impl Fn(tree_sitter::Node) -> Option<String>,
) -> Vec<String> {
    let Some(list) = call.child_by_field_name("type_arguments") else {
        return vec![];
    };
    list.named_children(&mut list.walk())
        .filter(|n| !n.is_extra() && n.kind() != "lifetime")
        .map(|n| named_type(n, &[], 0, &resolve).unwrap_or_else(|| "?".into()))
        .collect()
}

// The marker is never a source identifier. Keep an unresolved receiver as a
// bounded sequence of calls, including calls made through local variables.
pub(crate) fn defer(owner: &str, call: &str, params: &[String]) -> Option<String> {
    let mut path = if owner.starts_with(INTERNAL) {
        if owner.matches(';').count() >= MAX_STEPS {
            return None;
        }
        owner.to_owned()
    } else {
        format!("{INTERNAL}{owner}")
    };
    path.push(';');
    path.push_str(call);
    if !params.is_empty() {
        path.push('<');
        path.push_str(&params.join(","));
        path.push('>');
    }
    (path.len() <= 16384).then_some(path)
}

pub(crate) fn member(owner: &str, separator: &str, name: &str) -> String {
    if owner.starts_with(INTERNAL) {
        format!("{owner};{name}")
    } else {
        format!("{}{separator}{name}", base(owner))
    }
}

impl Returns {
    pub fn templates(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .filter_map(|(key, val)| Some((key.as_str(), val.as_deref()?)))
    }

    pub fn call(
        &self,
        owner: &str,
        separator: &str,
        name: &str,
        params: &[String],
    ) -> Option<String> {
        let key = if owner.is_empty() {
            name.to_owned()
        } else {
            member(owner, separator, name)
        };
        if self.declares(&key) {
            self.resolve(&key, owner, params)
        } else {
            defer(owner, name, params)
        }
    }
}

#[cfg(test)]
mod projection_tests {
    use super::{Aliases, await_output, project_argument};

    #[test]
    fn await_projects_one_known_layer_of_the_requested_wrapper() {
        for wrapper in ["%future", "%Promise"] {
            let inner = format!("{wrapper}<Item>");
            assert_eq!(
                await_output(&format!("{wrapper}<{inner}>"), wrapper),
                Some(inner)
            );
            assert_eq!(await_output(&format!("{wrapper}<?>"), wrapper), None);
            assert_eq!(await_output(&format!("{wrapper}<A,B>"), wrapper), None);
        }
        assert_eq!(await_output("%Promise<T>", "%future"), None);
    }

    #[test]
    fn alias_templates_reject_conflicts_cycles_and_wrong_arity() {
        let mut aliases = Aliases::default();
        aliases.insert("Swap".into(), 2, Some("Pair<@1,@0>".into()));
        assert_eq!(
            aliases.expand("Swap<A,B>".into()).as_deref(),
            Some("Pair<B,A>")
        );
        assert_eq!(aliases.expand("Swap<A>".into()), None);
        aliases.insert("Swap".into(), 2, Some("Pair<@0,@1>".into()));
        assert_eq!(aliases.expand("Swap<A,B>".into()), None);
        aliases.insert("Loop".into(), 1, Some("Loop<Vec<@0>>".into()));
        assert_eq!(aliases.expand("Loop<A>".into()), None);
    }

    #[test]
    fn select_only_known_arguments_at_the_expected_arity() {
        let ty = "Map<Key,Pair<A,B>>";
        assert_eq!(project_argument(ty, 2, 1).as_deref(), Some("Pair<A,B>"));
        assert_eq!(project_argument(ty, 1, 0), None);
        assert_eq!(project_argument(ty, 2, 2), None);
        assert_eq!(
            project_argument("Result<@0,?>", 2, 0).as_deref(),
            Some("@0")
        );
        assert_eq!(project_argument("Result<@0,?>", 2, 1), None);
        assert_eq!(project_argument("Vec<>", 1, 0), None);
    }
}
