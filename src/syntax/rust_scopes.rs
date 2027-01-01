//! File-relative Rust names. Never bind a blob to a checkout path.
use crate::type_resolution::{
    INTERNAL, MAX_STEPS, Returns, base, defer, explicit_args, named_type, project_argument,
    result_type,
};
use anyhow::Result;
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};
use tree_sitter::{Node, Parser};

#[derive(Default, Clone)]
struct Scope<'a> {
    module: String,
    owner: Option<String>,
    glob: bool,
    imports: Rc<HashMap<&'a str, String>>,
    // An unknown binding still shadows an outer binding of the same name.
    bindings: Rc<HashMap<&'a str, Option<String>>>,
}

// These operations cannot be Rust method names. Keep them in recipes
// until a cross-file signature provides a concrete receiver.
pub(crate) const INDEX: &str = "%index";
pub(crate) const TRY: &str = "%try";

pub(crate) fn project(owner: &str, op: &str) -> Option<String> {
    if op == "%await" {
        return (base(owner) == "%future")
            .then(|| project_argument(owner, 1, 0))
            .flatten();
    }
    if base(owner) == "!tuple" {
        let (arity, index) = op.strip_prefix("%tuple")?.split_once('.')?;
        return project_argument(owner, arity.parse().ok()?, index.parse().ok()?);
    }
    let container = match base(owner) {
        "!seq" => "Vec",
        marked => marked.strip_prefix('%')?.rsplit("::").next()?,
    };
    let arity = match (container, op) {
        ("Vec", INDEX) => 1,
        ("Option", "%value" | "%some" | TRY | "unwrap" | "expect") => 1,
        ("Result", "%err") => return project_argument(owner, 2, 1),
        ("Result", "%value" | "%ok" | TRY | "unwrap" | "expect") => 2,
        _ => return None,
    };
    project_argument(owner, arity, 0)
}

fn projection(owner: &str, op: &str) -> Option<String> {
    if owner.starts_with(INTERNAL) {
        defer(owner, op, &[])
    } else {
        project(owner, op)
    }
}

#[derive(Default)]
struct Aliases(HashMap<String, Option<(usize, String)>>);

impl Aliases {
    fn expand(&self, ty: String) -> Option<String> {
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
        let args = crate::type_resolution::arguments(ty);
        if let Some(alias) = self.0.get(name) {
            let (arity, template) = alias.as_ref()?;
            // A bare generic alias can name an associated function even
            // when its arguments cannot be inferred at the call site.
            if !args.is_empty() && args.len() != *arity {
                return None;
            }
            let next = crate::type_resolution::substitute(template, &args, None);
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

pub struct Analysis<'a> {
    aliases: Aliases,
    pub alias_targets: Vec<(String, String)>,
    source: &'a str,
    trait_methods: HashMap<String, Option<usize>>,
    callbacks: Returns,
    pub(crate) returns: Returns,
    pub definitions: HashMap<String, Vec<usize>>,
    pub calls: Vec<(usize, Option<String>)>,
}

fn parent_module(module: &str) -> &str {
    if module.is_empty() {
        "super"
    } else {
        module.rsplit_once("::").map_or("", |(p, _)| p)
    }
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.into()
    } else {
        format!("{prefix}::{name}")
    }
}

impl<'a> Analysis<'a> {
    fn text(&self, node: Node) -> &'a str {
        &self.source[node.byte_range()]
    }

    // Mark standard containers in type positions only. Binding an unmarked
    // Option to its module must never turn a user type into a prelude type.
    fn type_path(&self, node: Node, scope: &Scope) -> Option<String> {
        if node.kind() == "tuple_type" {
            return Some("!tuple".into());
        }
        if node.kind() == "array_type" {
            return Some("!seq".into());
        }
        let path = self.path(node, scope)?;
        if !node.parent().is_some_and(|p| {
            p.kind() == "generic_type" && p.child_by_field_name("type") == Some(node)
        }) {
            return Some(path);
        }
        let raw = self.text(node);
        let first = raw.split("::").next()?;
        let prelude = !scope.glob
            && !scope.imports.contains_key(first)
            && matches!(raw, "Vec" | "Option" | "Result");
        let standard_path = |name: &str| {
            matches!(
                name,
                "std::vec::Vec"
                    | "alloc::vec::Vec"
                    | "std::option::Option"
                    | "core::option::Option"
                    | "std::result::Result"
                    | "core::result::Result"
            )
        };
        if prelude
            || standard_path(&path)
            || (!scope.imports.contains_key(first) && standard_path(raw))
        {
            Some(format!("%{path}"))
        } else {
            Some(path)
        }
    }

    fn ty(&self, node: Node, scope: &Scope) -> Option<String> {
        self.aliases
            .expand(named_type(node, &[], 0, &|n| self.type_path(n, scope))?)
    }

    fn call_args(&self, node: Node, scope: &Scope) -> Vec<String> {
        explicit_args(node, |n| self.type_path(n, scope))
            .into_iter()
            .map(|ty| self.aliases.expand(ty).unwrap_or_else(|| "?".into()))
            .collect()
    }

    // Keep declaration keys independent of the receiver projection markers.
    fn impl_type(&self, node: Node, scope: &Scope) -> Option<String> {
        self.aliases
            .expand(named_type(node, &[], 0, &|n| self.path(n, scope))?)
    }

    // A final impl Fn*(...) argument describes the closure independently
    // of its variable names. Reuse receiver substitution for generic impls.
    fn callback_signature(&self, node: Node, scope: &Scope, owner: Option<&str>) -> Option<String> {
        let params = node.child_by_field_name("parameters")?;
        let last = params
            .named_children(&mut params.walk())
            .filter(|n| n.kind() == "parameter")
            .last()?;
        let ty = last.child_by_field_name("type")?;
        let callback = match ty.kind() {
            "abstract_type" => ty.child_by_field_name("trait")?,
            "function_type" => ty,
            _ => return None,
        };
        if callback.kind() != "function_type" {
            return None;
        }
        if let Some(tr) = callback.child_by_field_name("trait")
            && !matches!(self.text(tr), "Fn" | "FnMut" | "FnOnce")
        {
            return None;
        }
        let args = callback.child_by_field_name("parameters")?;
        let first = args
            .named_children(&mut args.walk())
            .find(|n| !n.is_extra())?;
        result_type(node, first, owner.unwrap_or_default(), |n| {
            if self.text(n) == "Self" {
                owner.map(str::to_owned)
            } else {
                self.type_path(n, scope)
            }
        })
    }

    fn signature(&mut self, node: Node, scope: &Scope, owner: Option<&str>) -> Option<()> {
        let name = self.text(node.child_by_field_name("name")?);
        let key = join(owner.map(base).unwrap_or(&scope.module), name);

        let asynchronous = node.named_children(&mut node.walk()).any(|n| {
            n.kind() == "function_modifiers"
                && self.text(n).split_whitespace().any(|s| s == "async")
        });
        let ty = node.child_by_field_name("return_type").and_then(|ty| {
            if !asynchronous && owner.is_some() && self.text(ty).trim_start_matches('&') == "Self" {
                return Some("%this".into());
            }
            result_type(node, ty, owner.unwrap_or_default(), |n| {
                if self.text(n) == "Self"
                    && let Some(owner) = owner
                {
                    let count = crate::type_resolution::arguments(owner).len();
                    return Some(if count == 0 {
                        owner.into()
                    } else {
                        format!(
                            "{}<{}>",
                            base(owner),
                            (0..count)
                                .map(|i| format!("@{i}"))
                                .collect::<Vec<_>>()
                                .join(",")
                        )
                    });
                }
                self.type_path(n, scope)
            })
        });
        let ty = ty.and_then(|ty| self.aliases.expand(ty));
        // Keep the pending value opaque until an explicit await. An unknown
        // output only needs a posting to suppress the constructor fallback.
        let ty = if asynchronous && (ty.is_some() || name == "new") {
            Some(format!("%future<{}>", ty.as_deref().unwrap_or("?")))
        } else {
            ty
        };
        if let Some(template) = self
            .callback_signature(node, scope, owner)
            .and_then(|ty| self.aliases.expand(ty))
        {
            let unique = !self.returns.declares(&key);
            self.callbacks
                .insert(key.clone(), unique.then_some(template));
        } else if self.callbacks.declares(&key) {
            self.callbacks.insert(key.clone(), None);
        }
        self.returns.insert(key, ty);
        Some(())
    }

    // Collect aliases before signatures so forward references and chains
    // are independent of source order. Do not treat associated types as aliases.
    fn collect_aliases(&mut self, node: Node, scope: &Scope, local_types: &HashSet<&str>) {
        for decl in node
            .named_children(&mut node.walk())
            .filter(|n| n.kind() == "type_item")
        {
            let (Some(name), Some(rhs)) = (
                decl.child_by_field_name("name"),
                decl.child_by_field_name("type"),
            ) else {
                continue;
            };
            let name = self.text(name);
            if local_types.contains(name)
                || scope
                    .imports
                    .get(name)
                    .is_some_and(|path| path != &join(&scope.module, name))
            {
                continue;
            }
            let mut params = vec![];
            if let Some(list) = decl.child_by_field_name("type_parameters") {
                for param in list
                    .named_children(&mut list.walk())
                    .filter(|n| n.kind() == "type_parameter")
                {
                    if let Some(id) = param
                        .child_by_field_name("name")
                        .and_then(|n| self.path(n, scope))
                    {
                        params.push(id);
                    }
                }
            }
            let slots: Vec<_> = params.iter().map(String::as_str).collect();
            let template = named_type(rhs, &slots, 0, &|n| self.type_path(n, scope));
            self.aliases
                .0
                .entry(join(&scope.module, name))
                .and_modify(|old| *old = None)
                .or_insert_with(|| template.map(|t| (slots.len(), t)));
        }
    }

    fn signatures(&mut self, node: Node, scope: &Scope) {
        let mut conversions = HashMap::new();
        let mut local_types = HashSet::new();
        let mut traits = HashSet::new();
        for item in node.named_children(&mut node.walk()) {
            let set = match item.kind() {
                "struct_item" | "enum_item" | "union_item" => &mut local_types,
                "trait_item" => &mut traits,
                _ => continue,
            };
            if let Some(id) = item.child_by_field_name("name") {
                set.insert(self.text(id));
            }
        }
        self.collect_aliases(node, scope, &local_types);
        for child in node.named_children(&mut node.walk()) {
            match child.kind() {
                "function_item" => {
                    self.signature(child, scope, None);
                }
                "impl_item" if child.child_by_field_name("trait").is_some() => {
                    // For external types require a local trait and an explicit
                    // import. Never claim foreign conversion constructors.
                    let Some(ty) = child.child_by_field_name("type") else {
                        continue;
                    };
                    let ty = ty
                        .child_by_field_name("type")
                        .filter(|_| ty.kind() == "generic_type")
                        .unwrap_or(ty);
                    if ty.kind() != "type_identifier" {
                        continue;
                    }
                    let name = self.text(ty);
                    let local = local_types.contains(name);
                    let prefix = if local {
                        join(&scope.module, name)
                    } else if child
                        .child_by_field_name("trait")
                        .is_some_and(|t| traits.contains(self.text(t)))
                        && let Some(path) = scope.imports.get(name)
                        && path.contains("::")
                    {
                        path.clone()
                    } else {
                        continue;
                    };
                    let Some(body) = child.child_by_field_name("body") else {
                        continue;
                    };
                    for method in body
                        .named_children(&mut body.walk())
                        .filter(|m| m.kind() == "function_item")
                    {
                        let Some(id) = method.child_by_field_name("name") else {
                            continue;
                        };
                        if !local
                            && !method.child_by_field_name("parameters").is_some_and(|p| {
                                p.named_children(&mut p.walk())
                                    .any(|n| n.kind() == "self_parameter")
                            })
                        {
                            continue;
                        }
                        // Several From inputs can agree on Self without identifying
                        // a unique definition. Do not override an inherent method.
                        if local && let Some(tr) = child.child_by_field_name("trait") {
                            let trait_name = self.text(tr).split('<').next().unwrap().trim();
                            let method_name = self.text(id);
                            if matches!(
                                (trait_name, method_name),
                                (
                                    "From" | "std::convert::From" | "core::convert::From",
                                    "from"
                                ) | (
                                    "Default" | "std::default::Default" | "core::default::Default",
                                    "default"
                                )
                            ) && !traits.contains(trait_name)
                            {
                                let same =
                                    method.child_by_field_name("return_type").is_some_and(|n| {
                                        matches!(self.text(n), "Self") || self.text(n) == name
                                    });
                                *conversions
                                    .entry(join(&prefix, method_name))
                                    .or_insert(true) &= same;
                            }
                        }
                        self.trait_methods
                            .entry(join(&prefix, self.text(id)))
                            .and_modify(|line| *line = None)
                            .or_insert(Some(id.start_position().row + 1));
                    }
                }
                "impl_item" => {
                    let Some(owner) = child
                        .child_by_field_name("type")
                        .and_then(|n| self.impl_type(n, scope))
                    else {
                        continue;
                    };
                    // A concrete argument in impl Box<Job> is not a parameter
                    // that can be rebound to another type at a call site.
                    if owner.contains('<') {
                        let Some(params) = child.child_by_field_name("type_parameters") else {
                            continue;
                        };
                        let names: Vec<_> = params
                            .named_children(&mut params.walk())
                            .filter(|p| p.kind() == "type_parameter")
                            .filter_map(|p| self.path(p.child_by_field_name("name")?, scope))
                            .collect();
                        if crate::type_resolution::arguments(&owner)
                            .iter()
                            .any(|arg| !names.iter().any(|n| n == arg))
                        {
                            continue;
                        }
                    }
                    let Some(body) = child.child_by_field_name("body") else {
                        continue;
                    };
                    for method in body
                        .named_children(&mut body.walk())
                        .filter(|n| n.kind() == "function_item")
                    {
                        self.signature(method, scope, Some(&owner));
                    }
                }
                _ => {}
            }
        }
        for (key, same) in conversions {
            if same && !self.returns.declares(&key) {
                self.returns.insert(key, Some("%convert".into()));
            }
        }
    }

    fn path(&self, node: Node, scope: &Scope) -> Option<String> {
        let mut current = node;
        let mut parts = vec![];
        loop {
            match current.kind() {
                "scoped_identifier" | "scoped_type_identifier" => {
                    parts.push(self.text(current.child_by_field_name("name")?));
                    current = current.child_by_field_name("path")?;
                }
                "generic_type" => current = current.child_by_field_name("type")?,
                _ => break,
            }
        }
        self.resolve_path(current, parts.into_iter().rev(), scope)
    }

    fn resolve_path(
        &self,
        current: Node,
        parts: impl Iterator<Item = &'a str>,
        scope: &Scope,
    ) -> Option<String> {
        let first = self.text(current);
        let mut prefix = match first {
            "Self" => scope.owner.clone()?,
            "self" => scope.module.clone(),
            "crate" => "crate".into(),
            "super" => parent_module(&scope.module).into(),
            _ if matches!(current.kind(), "identifier" | "type_identifier") => scope
                .imports
                .get(first)
                .cloned()
                .unwrap_or_else(|| join(&scope.module, first)),
            _ => return None,
        };
        if prefix == "?" {
            return None;
        }
        for part in parts {
            if !prefix.is_empty() {
                prefix.push_str("::");
            }
            prefix.push_str(part);
        }
        Some(prefix)
    }

    fn alias_call(&self, path: &str) -> Option<String> {
        let (owner, method) = path.rsplit_once("::")?;
        if !self.aliases.0.contains_key(owner) {
            return None;
        }
        let target = self.aliases.expand(owner.into())?;
        Some(join(base(&target), method))
    }

    fn target(&self, mut node: Node, scope: &Scope, depth: usize) -> Option<String> {
        if node.kind() == "generic_function" {
            node = node.child_by_field_name("function")?;
        }
        match node.kind() {
            "identifier" if !scope.bindings.contains_key(self.text(node)) => self.path(node, scope),
            "scoped_identifier" => {
                let path = self.path(node, scope)?;
                self.alias_call(&path).or(Some(path))
            }
            "field_expression" => {
                let receiver = node.child_by_field_name("value")?;
                let owner = match receiver.kind() {
                    "self" => scope.owner.clone()?,
                    "identifier" => scope.bindings.get(self.text(receiver))?.clone()?,
                    _ => self.infer(receiver, scope, depth)?,
                };
                Some(crate::type_resolution::member(
                    &owner,
                    "::",
                    self.text(node.child_by_field_name("field")?),
                ))
            }
            _ => None,
        }
    }

    fn infer(&self, value: Node, scope: &Scope, depth: usize) -> Option<String> {
        if depth > MAX_STEPS {
            return None;
        }
        match value.kind() {
            "parenthesized_expression"
            | "reference_expression"
            | "try_expression"
            | "await_expression" => {
                let child = value.child_by_field_name("value").or_else(|| {
                    value
                        .named_children(&mut value.walk())
                        .find(|n| !n.is_extra())
                })?;
                let owner = self.infer(child, scope, depth + 1)?;
                if value.kind() == "await_expression" {
                    projection(&owner, "%await")
                } else if value.kind() == "try_expression" {
                    projection(&owner, TRY)
                } else {
                    Some(owner)
                }
            }
            "index_expression" if !value.has_error() => {
                let mut cursor = value.walk();
                let mut children = value.named_children(&mut cursor).filter(|n| !n.is_extra());
                let receiver = children.next()?;
                let mut index = children.next()?;
                while index.kind() == "parenthesized_expression" {
                    index = index
                        .named_children(&mut index.walk())
                        .find(|n| !n.is_extra())?;
                }
                if index.kind() == "range_expression" {
                    return None;
                }
                projection(&self.infer(receiver, scope, depth + 1)?, INDEX)
            }
            "tuple_expression" => {
                let types = value
                    .named_children(&mut value.walk())
                    .filter(|n| !n.is_extra() && n.kind() != "attribute_item")
                    .map(|n| {
                        self.infer(n, scope, depth + 1)
                            .filter(|t| !t.starts_with(INTERNAL))
                            .unwrap_or_else(|| "?".into())
                    })
                    .collect::<Vec<_>>();
                let tuple = format!("!tuple<{}>", types.join(","));
                (tuple.len() <= 16384).then_some(tuple)
            }
            "struct_expression" => self.ty(value.child_by_field_name("name")?, scope),
            "identifier" => scope.bindings.get(self.text(value))?.clone(),
            "self" => scope.owner.clone(),
            "call_expression" if depth < MAX_STEPS => {
                let mut f = value.child_by_field_name("function")?;
                let params = self.call_args(f, scope);
                if f.kind() == "generic_function" {
                    f = f.child_by_field_name("function")?;
                }
                if f.kind() == "identifier"
                    && matches!(self.text(f), "Some" | "Ok" | "Err")
                    && !scope.glob
                    && !scope.imports.contains_key(self.text(f))
                    && !scope.bindings.contains_key(self.text(f))
                    && !self.returns.declares(&join(&scope.module, self.text(f)))
                {
                    let args = value.child_by_field_name("arguments")?;
                    if args.named_child_count() == 1 {
                        let inner = self.infer(args.named_child(0)?, scope, depth + 1)?;
                        if !inner.starts_with(INTERNAL) {
                            return Some(match self.text(f) {
                                "Some" => format!("%Option<{inner}>"),
                                "Ok" => format!("%Result<{inner},?>"),
                                _ => format!("%Result<?,{inner}>"),
                            });
                        }
                    }
                }
                if f.kind() == "field_expression" {
                    let owner = self.infer(f.child_by_field_name("value")?, scope, depth + 1)?;
                    let method = self.text(f.child_by_field_name("field")?);
                    if owner.starts_with('%') && matches!(method, "unwrap" | "expect") {
                        let args = value.child_by_field_name("arguments")?;
                        let count = args
                            .named_children(&mut args.walk())
                            .filter(|n| !n.is_extra())
                            .count();
                        if count != usize::from(method == "expect") {
                            return None;
                        }
                        return project(&owner, method);
                    }
                    if value.child_by_field_name("arguments")?.named_child_count() == 0
                        && !self.returns.declares(&join(base(&owner), method))
                    {
                        match (base(&owner), method) {
                            ("gpui::WeakEntity" | "gpui::Entity", "clone") => return Some(owner),
                            ("gpui::Entity", "downgrade") => {
                                return Some(format!(
                                    "gpui::WeakEntity<{}>",
                                    project_argument(&owner, 1, 0)?
                                ));
                            }
                            (_, "weak_handle")
                                if !owner.starts_with(INTERNAL)
                                    && scope.imports.values().any(|p| p == "gpui::WeakEntity") =>
                            {
                                return Some(format!("gpui::WeakEntity<{owner}>"));
                            }
                            _ => {}
                        }
                    }
                    return self.returns.call(&owner, "::", method, &params);
                }
                let key = self.target(f, scope, depth + 1)?;
                let owner = f
                    .child_by_field_name("path")
                    .and_then(|p| self.ty(p, scope))
                    .unwrap_or_default();
                if self.returns.declares(&key) {
                    self.returns.resolve(&key, &owner, &params)
                } else if key.ends_with("::new") && !owner.is_empty() {
                    defer(&owner, "new", &params)
                } else {
                    crate::type_resolution::defer("", &key, &params)
                }
            }
            _ => None,
        }
    }

    // Import paths are lexical hints, independent of the order of items.
    fn import(&self, node: Node, prefix: &str, scope: &mut Scope<'a>, depth: usize) {
        if depth >= 64 {
            return;
        }
        match node.kind() {
            "use_wildcard" => scope.glob = true,
            "use_list" => {
                for child in node.named_children(&mut node.walk()) {
                    self.import(child, prefix, scope, depth + 1);
                }
            }
            "scoped_use_list" => {
                if let Some(list) = node.child_by_field_name("list") {
                    let prefix = node
                        .child_by_field_name("path")
                        .map_or_else(|| prefix.to_owned(), |path| join(prefix, self.text(path)));
                    self.import(list, &prefix, scope, depth + 1);
                }
            }
            "identifier" | "scoped_identifier" | "use_as_clause" => {
                let path = node
                    .child_by_field_name("path")
                    .filter(|_| node.kind() == "use_as_clause")
                    .unwrap_or(node);
                let alias = node
                    .child_by_field_name("alias")
                    .or_else(|| path.child_by_field_name("name"))
                    .unwrap_or(path);
                let full = join(prefix, self.text(path));
                let full = if let Some(rest) = full.strip_prefix("self::") {
                    join(&scope.module, rest)
                } else if let Some(rest) = full.strip_prefix("super::") {
                    join(parent_module(&scope.module), rest)
                } else {
                    full
                };
                Rc::make_mut(&mut scope.imports).insert(self.text(alias), full);
            }
            _ => {}
        }
    }

    // A glob only imports names visible in the immediate parent. Explicit
    // imports and items in the child take precedence regardless of source order.
    fn parent_names(&self, module: Node, parent: &Scope<'a>) -> HashMap<&'a str, String> {
        let Some(body) = module.child_by_field_name("body") else {
            return HashMap::new();
        };
        let glob = body.named_children(&mut body.walk()).any(|n| {
            n.kind() == "use_declaration"
                && n.child_by_field_name("argument").is_some_and(|a| {
                    a.kind() == "use_wildcard"
                        && self.text(a).split_whitespace().collect::<String>() == "super::*"
                })
        });
        if !glob {
            return HashMap::new();
        }
        let mut names = (*parent.imports).clone();
        if let Some(items) = module.parent() {
            for n in items.named_children(&mut items.walk()) {
                if let Some(id) = n.child_by_field_name("name") {
                    names.insert(self.text(id), join(&parent.module, self.text(id)));
                }
            }
        }
        for n in body.named_children(&mut body.walk()) {
            if let Some(id) = n.child_by_field_name("name") {
                names.remove(self.text(id));
            }
        }
        names
    }

    // Token trees expose paths and simple factory().method() calls without
    // expanding the macro or interpreting string literals.
    fn macro_calls(&mut self, tree: Node, scope: &Scope, depth: usize) {
        if depth >= 128 {
            return;
        }
        let tokens: Vec<_> = tree
            .children(&mut tree.walk())
            .filter(|n| !n.is_extra())
            .collect();
        for (i, group) in tokens.iter().enumerate() {
            if group.kind() != "token_tree" {
                continue;
            }
            if i >= 2 && tokens[i - 1].kind() == "!" && self.text(tokens[i - 2]) == "stringify" {
                continue;
            }
            if i >= 2
                && group.child(0).is_some_and(|n| n.kind() == "(")
                && tokens[i - 1].kind() == "identifier"
                && !matches!(tokens[i - 2].kind(), "." | "::")
                && tokens.get(i + 1).is_some_and(|n| n.kind() == ".")
                && let Some(member) = tokens.get(i + 2).filter(|n| n.kind() == "identifier")
                && tokens.get(i + 3).is_some_and(|n| {
                    n.kind() == "token_tree" && n.child(0).is_some_and(|c| c.kind() == "(")
                })
                && let Some(factory) = self.target(tokens[i - 1], scope, 0)
                && let Some(owner) = self.returns.resolve(&factory, "", &[])
            {
                self.calls.push((
                    member.start_position().row + 1,
                    Some(join(base(&owner), self.text(*member))),
                ));
            }
            if i >= 3
                && group.child(0).is_some_and(|n| n.kind() == "(")
                && tokens[i - 1].kind() == "identifier"
                && tokens[i - 2].kind() == "::"
            {
                let mut first = i - 3;
                while first >= 2
                    && tokens[first - 1].kind() == "::"
                    && tokens[first].kind() == "identifier"
                {
                    first -= 2;
                }
                if first == 0 || tokens[first - 1].kind() != "::" {
                    let parts = tokens[first + 2..i]
                        .iter()
                        .step_by(2)
                        .map(|n| self.text(*n));
                    if let Some(target) = self.resolve_path(tokens[first], parts, scope) {
                        let line = tokens[i - 1].start_position().row + 1;
                        if let Some(canonical) = self.alias_call(&target) {
                            self.calls.push((line, Some(canonical)));
                        }
                        self.calls.push((line, Some(target)));
                    }
                }
            }
            self.macro_calls(*group, scope, depth + 1);
        }
    }

    // Infer only the first callback parameter of a known adapter. An
    // arbitrary closure can shadow a binding with a completely different type.
    fn callback_type(&self, closure: Node, scope: &Scope, arity: usize) -> Option<String> {
        let args = closure.parent().filter(|p| p.kind() == "arguments")?;
        let mut cursor = args.walk();
        let actual = args.named_children(&mut cursor).filter(|n| !n.is_extra());
        let count = actual.count();
        if closure.next_named_sibling().is_some() {
            return None;
        }
        let function = args.parent()?.child_by_field_name("function")?;
        if function.kind() != "field_expression" {
            let key = self.target(function, scope, 0)?;
            return self
                .callbacks
                .resolve(&key, "", &self.call_args(function, scope));
        }
        let method = self.text(function.child_by_field_name("field")?);
        let receiver = function.child_by_field_name("value")?;
        if arity == 1
            && count == 1
            && receiver.kind() == "call_expression"
            && matches!(
                method,
                "map"
                    | "filter"
                    | "filter_map"
                    | "find"
                    | "find_map"
                    | "for_each"
                    | "any"
                    | "all"
                    | "position"
                    | "inspect"
            )
        {
            let iter = receiver.child_by_field_name("function")?;
            if matches!(
                self.text(iter.child_by_field_name("field")?),
                "iter" | "iter_mut" | "into_iter"
            ) && receiver
                .child_by_field_name("arguments")?
                .named_child_count()
                == 0
            {
                let container = self.infer(iter.child_by_field_name("value")?, scope, 0)?;
                return projection(&container, INDEX);
            }
        }
        let owner = self.infer(receiver, scope, 0)?;
        let key = join(base(&owner), method);
        if self.returns.declares(&key) {
            return self.callbacks.resolve(&key, &owner, &[]);
        }
        if arity == 1 && count == 1 {
            return match method {
                "map" | "and_then" | "inspect" => projection(&owner, "%value"),
                "filter" => projection(&owner, "%some"),
                "map_err" | "inspect_err" => projection(&owner, "%err"),
                _ => None,
            };
        }

        // GPUI Context<T> passes a weak handle to spawn callbacks. Only the
        // subsequent entity update/read callback receives T itself.
        let ty = base(&owner);
        let context = ty == "gpui::Context"
            || (ty == "Context"
                && scope.glob
                && scope
                    .imports
                    .values()
                    .any(|path| path.starts_with("gpui::")));
        if context && arity == 2 && matches!((method, count), ("spawn", 1) | ("spawn_in", 2)) {
            return Some(format!(
                "gpui::WeakEntity<{}>",
                project_argument(&owner, 1, 0)?
            ));
        }
        if matches!(ty, "gpui::Entity" | "gpui::WeakEntity")
            && count == 2
            && matches!(
                (method, arity),
                ("update" | "read_with", 2) | ("update_in", 3)
            )
        {
            return project_argument(&owner, 1, 0);
        }
        None
    }

    fn closure_bindings(&self, node: Node, scope: &mut Scope<'a>) {
        let Some(params) = node.child_by_field_name("parameters") else {
            return;
        };
        let fields = params
            .children(&mut params.walk())
            .filter(|n| !n.is_extra() && (n.is_named() || n.kind() == "_"))
            .collect::<Vec<_>>();
        let mut first = self.callback_type(node, scope, fields.len());
        for (i, pat) in fields.into_iter().enumerate() {
            // Typed parameters are bound by the regular parameter visitor.
            if pat.kind() != "parameter" {
                self.bind_pattern(pat, if i == 0 { first.take() } else { None }, scope, 0);
            }
        }
    }

    // Unknown components still hide outer variables. Keep positions for
    // anonymous wildcards and do not guess the width of a rest pattern.
    fn bind_pattern(&self, pat: Node, ty: Option<String>, scope: &mut Scope<'a>, depth: usize) {
        if depth >= MAX_STEPS {
            return;
        }
        match pat.kind() {
            "identifier" => {
                Rc::make_mut(&mut scope.bindings).insert(self.text(pat), ty);
            }
            "mut_pattern" | "ref_pattern" | "reference_pattern" | "match_pattern" => {
                if let Some(inner) = pat
                    .named_children(&mut pat.walk())
                    .find(|n| !n.is_extra() && n.kind() != "mutable_specifier")
                {
                    self.bind_pattern(inner, ty, scope, depth + 1);
                }
            }
            "tuple_pattern" | "tuple_struct_pattern" => {
                let kind = pat.child_by_field_name("type");
                let fields = pat
                    .children(&mut pat.walk())
                    .filter(|n| {
                        !n.is_extra() && Some(*n) != kind && (n.is_named() || n.kind() == "_")
                    })
                    .collect::<Vec<_>>();
                let rest = fields.iter().any(|n| n.kind() == "remaining_field_pattern");
                for (i, field) in fields.iter().enumerate() {
                    let inner = ty.as_deref().and_then(|t| {
                        if rest {
                            return None;
                        }
                        if let Some(variant) = kind {
                            if fields.len() != 1 {
                                return None;
                            }
                            let op = match self.text(variant) {
                                "Some" | "Option::Some" => "%some",
                                "Ok" | "Result::Ok" => "%ok",
                                "Err" | "Result::Err" => "%err",
                                _ => return None,
                            };
                            projection(t, op)
                        } else {
                            projection(t, &format!("%tuple{}.{i}", fields.len()))
                        }
                    });
                    self.bind_pattern(*field, inner, scope, depth + 1);
                }
            }
            _ => {}
        }
    }

    fn walk(&mut self, node: Node, scope: &mut Scope<'a>, depth: usize) {
        // Bound recursion on pathological input. Simple tags use the full tree.
        if depth >= 128 || node.kind() == "macro_definition" {
            return;
        }
        if node.kind() == "token_tree" {
            if let Some(parent) = node.parent().filter(|p| p.kind() == "macro_invocation")
                && !parent
                    .child_by_field_name("macro")
                    .is_some_and(|name| self.text(name).rsplit("::").next() == Some("stringify"))
            {
                self.macro_calls(node, scope, depth);
            }
            return;
        }
        let field = |key| node.child_by_field_name(key);
        let mut nested;
        let scope = match node.kind() {
            "mod_item" => {
                let Some(name) = field("name") else { return };
                nested = Scope {
                    module: join(&scope.module, self.text(name)),
                    imports: Rc::new(self.parent_names(node, scope)),
                    ..Scope::default()
                };
                &mut nested
            }
            "impl_item" => {
                let owner = field("type")
                    .and_then(|t| self.impl_type(t, scope))
                    .map(|t| base(&t).to_owned());
                nested = Scope {
                    module: scope.module.clone(),
                    owner,
                    imports: scope.imports.clone(),
                    glob: scope.glob,
                    ..Scope::default()
                };
                &mut nested
            }
            "struct_item" | "enum_item" | "union_item" | "trait_item" | "type_item"
            | "const_item" | "static_item" | "function_item" => {
                let parent = node.parent().and_then(|p| p.parent());
                let inherent = parent.is_some_and(|p| {
                    p.kind() == "impl_item"
                        && p.child_by_field_name("trait").is_none()
                        && scope.owner.is_some()
                });
                let free = node.parent().is_some_and(|p| p.kind() == "source_file")
                    || parent.is_some_and(|p| p.kind() == "mod_item");
                if (free || inherent)
                    && let Some(name) = field("name")
                {
                    let prefix = scope.owner.as_ref().unwrap_or(&scope.module);
                    // An impl written on an alias also exposes its original
                    // spelling to callers that cannot see this file's aliases.
                    if inherent
                        && let Some(ty) = parent.and_then(|n| n.child_by_field_name("type"))
                        && let Some(original) = self.path(ty, scope)
                        && original != *prefix
                        && self.aliases.0.contains_key(&original)
                    {
                        self.definitions
                            .entry(join(&original, self.text(name)))
                            .or_default()
                            .push(name.start_position().row + 1);
                    }
                    self.definitions
                        .entry(join(prefix, self.text(name)))
                        .or_default()
                        .push(name.start_position().row + 1);
                }

                nested = Scope {
                    module: scope.module.clone(),
                    owner: scope.owner.clone(),
                    imports: scope.imports.clone(),
                    glob: scope.glob,
                    ..Scope::default()
                };
                &mut nested
            }
            "block" | "closure_expression" | "match_arm" => {
                nested = scope.clone();
                if node.kind() == "closure_expression" {
                    self.closure_bindings(node, &mut nested);
                }
                if node.kind() == "block"
                    && let Some(parent) = node.parent()
                    && matches!(parent.kind(), "if_expression" | "while_expression")
                    && let Some(cond) = parent.child_by_field_name("condition")
                    && cond.kind() == "let_condition"
                    && let Some(pat) = cond.child_by_field_name("pattern")
                {
                    let ty = cond
                        .child_by_field_name("value")
                        .and_then(|v| self.infer(v, scope, 0));
                    self.bind_pattern(pat, ty, &mut nested, 0);
                }
                if node.kind() == "block"
                    && let Some(parent) = node.parent()
                    && parent.kind() == "for_expression"
                    && let Some(pat) = parent.child_by_field_name("pattern")
                {
                    let element = parent
                        .child_by_field_name("value")
                        .and_then(|v| self.infer(v, scope, 0))
                        .and_then(|ty| projection(&ty, INDEX));
                    self.bind_pattern(pat, element, &mut nested, 0);
                }
                if node.kind() == "match_arm"
                    && let Some(pat) = field("pattern")
                {
                    let ty = node
                        .parent()
                        .and_then(|p| p.parent())
                        .and_then(|m| m.child_by_field_name("value"))
                        .and_then(|v| self.infer(v, scope, 0));
                    self.bind_pattern(pat, ty, &mut nested, 0);
                }
                &mut nested
            }
            "call_expression" => {
                if let Some(mut f) = field("function") {
                    let target = self.target(f, scope, 0);
                    if f.kind() == "generic_function" {
                        f = f.child_by_field_name("function").unwrap_or(f);
                    }
                    let name = f
                        .child_by_field_name("field")
                        .or_else(|| f.child_by_field_name("name"))
                        .unwrap_or(f);
                    // A qualified alias call is searchable by either spelling.
                    // A sibling alias of the same nominal type is not a match.
                    if !self.aliases.0.is_empty()
                        && f.kind() == "scoped_identifier"
                        && let Some(original) = self.path(f, scope)
                        && target.as_ref().is_some_and(|t| *t != original)
                    {
                        self.calls
                            .push((name.start_position().row + 1, Some(original)));
                    }
                    self.calls.push((name.start_position().row + 1, target));
                }
                scope
            }
            _ => scope,
        };
        // A method or impl parameter can shadow a module-level alias.
        if !self.aliases.0.is_empty()
            && matches!(node.kind(), "function_item" | "impl_item")
            && let Some(params) = field("type_parameters")
        {
            for param in params.named_children(&mut params.walk()) {
                if let Some(id) = param.child_by_field_name("name") {
                    let name = self.text(id);
                    if self.aliases.0.contains_key(&join(&scope.module, name)) {
                        Rc::make_mut(&mut scope.imports).insert(name, "?".into());
                    }
                }
            }
        }
        if matches!(node.kind(), "source_file" | "declaration_list" | "block") {
            for child in node.named_children(&mut node.walk()) {
                // Local items shadow prelude names even before their definition.
                if matches!(
                    child.kind(),
                    "struct_item"
                        | "enum_item"
                        | "union_item"
                        | "trait_item"
                        | "type_item"
                        | "mod_item"
                ) && let Some(id) = child.child_by_field_name("name")
                    && matches!(self.text(id), "Option" | "Result" | "Vec")
                {
                    let name = self.text(id);
                    Rc::make_mut(&mut scope.imports).insert(name, join(&scope.module, name));
                }
                if child.kind() == "use_declaration"
                    && let Some(arg) = child.child_by_field_name("argument")
                {
                    self.import(arg, "", scope, 0);
                }
            }
        }
        if node.kind() == "source_file"
            || (node.kind() == "declaration_list"
                && node.parent().is_some_and(|p| p.kind() == "mod_item"))
        {
            self.signatures(node, scope);
        }
        for child in node.named_children(&mut node.walk()) {
            if child.named_child_count() > 0 || node.kind() == "closure_parameters" {
                self.walk(child, scope, depth + 1);
            }
        }
        // A let binding becomes visible only after its initializer.
        if matches!(node.kind(), "parameter" | "let_declaration")
            && let Some(pat) = field("pattern")
        {
            let ty = match field("type") {
                Some(t) => self.ty(t, scope),
                None => field("value").and_then(|v| self.infer(v, scope, 0)),
            };
            self.bind_pattern(pat, ty, scope, 0);
        }
    }

    pub fn from_root(root: Node, source: &'a str) -> Self {
        let mut result = Self {
            source,
            definitions: HashMap::new(),
            aliases: Aliases::default(),
            alias_targets: vec![],
            trait_methods: HashMap::new(),
            callbacks: Returns::default(),
            returns: Returns::default(),
            calls: vec![],
        };
        result.walk(root, &mut Scope::default(), 0);
        // Inherent methods win independently of declaration order.
        for (key, line) in result.trait_methods.drain() {
            if let Some(line) = line {
                result.definitions.entry(key).or_insert_with(|| vec![line]);
            }
        }
        for alias in result.aliases.0.keys() {
            if let Some(target) = result.aliases.expand(alias.clone()) {
                let owner = base(&target);
                if !owner.starts_with(['%', '!', '?']) && result.definitions.contains_key(owner) {
                    result.alias_targets.push((alias.clone(), owner.into()));
                }
            }
        }
        // Only deferred recipes need the distinction between rooted and
        // file-relative paths. Preserve the existing direct posting keys.
        for (_, call) in &mut result.calls {
            let Some(path) = call else { continue };
            if path.starts_with("%future::")
                || path.starts_with("!seq::")
                || path.starts_with("!tuple::")
            {
                *call = None;
                continue;
            }
            if path.starts_with('%') {
                path.remove(0);
            }
            if let Some(normalized) = path
                .strip_prefix("crate::")
                .or_else(|| path.strip_prefix("super::"))
            {
                *path = normalized.to_owned();
            }
        }
        result
    }
}

pub fn parser() -> Result<Parser> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_rust::LANGUAGE.into())?;
    Ok(parser)
}
