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

#[derive(Default)]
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
    let container = match base(owner) {
        "!seq" => "Vec",
        marked => marked.strip_prefix('%')?.rsplit("::").next()?,
    };
    let arity = match (container, op) {
        ("Vec", INDEX) => 1,
        ("Option", TRY | "unwrap" | "expect") => 1,
        ("Result", TRY | "unwrap" | "expect") => 2,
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

pub struct Analysis<'a> {
    source: &'a str,
    trait_methods: HashMap<String, Option<usize>>,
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
        named_type(node, &[], 0, &|n| self.type_path(n, scope))
    }

    // Keep declaration keys independent of the receiver projection markers.
    fn impl_type(&self, node: Node, scope: &Scope) -> Option<String> {
        named_type(node, &[], 0, &|n| self.path(n, scope))
    }

    fn signature(&mut self, node: Node, scope: &Scope, owner: Option<&str>) -> Option<()> {
        let name = self.text(node.child_by_field_name("name")?);
        let key = join(owner.map(base).unwrap_or(&scope.module), name);

        let ty = node.child_by_field_name("return_type").and_then(|ty| {
            if node.named_children(&mut node.walk()).any(|n| {
                n.kind() == "function_modifiers"
                    && self.text(n).split_whitespace().any(|s| s == "async")
            }) {
                return None;
            }
            if owner.is_some() && self.text(ty).trim_start_matches('&') == "Self" {
                return Some("%this".into());
            }
            result_type(node, ty, owner.unwrap_or_default(), |n| {
                self.type_path(n, scope)
            })
        });
        self.returns.insert(key, ty);
        Some(())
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
        for part in parts {
            if !prefix.is_empty() {
                prefix.push_str("::");
            }
            prefix.push_str(part);
        }
        Some(prefix)
    }

    fn target(&self, mut node: Node, scope: &Scope, depth: usize) -> Option<String> {
        if node.kind() == "generic_function" {
            node = node.child_by_field_name("function")?;
        }
        match node.kind() {
            "identifier" if !scope.bindings.contains_key(self.text(node)) => self.path(node, scope),
            "scoped_identifier" => self.path(node, scope),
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
            "parenthesized_expression" | "reference_expression" | "try_expression" => {
                let child = value.child_by_field_name("value").or_else(|| {
                    value
                        .named_children(&mut value.walk())
                        .find(|n| !n.is_extra())
                })?;
                let owner = self.infer(child, scope, depth + 1)?;
                if value.kind() == "try_expression" {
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
            "struct_expression" => self.ty(value.child_by_field_name("name")?, scope),
            "identifier" => scope.bindings.get(self.text(value))?.clone(),
            "self" => scope.owner.clone(),
            "call_expression" if depth < MAX_STEPS => {
                let mut f = value.child_by_field_name("function")?;
                let params = explicit_args(f, |n| self.type_path(n, scope));
                if f.kind() == "generic_function" {
                    f = f.child_by_field_name("function")?;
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
                    Some(owner)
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
                        self.calls
                            .push((tokens[i - 1].start_position().row + 1, Some(target)));
                    }
                }
            }
            self.macro_calls(*group, scope, depth + 1);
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
            "block" | "closure_expression" => {
                nested = Scope {
                    module: scope.module.clone(),
                    owner: scope.owner.clone(),
                    imports: scope.imports.clone(),
                    glob: scope.glob,
                    bindings: scope.bindings.clone(),
                };
                &mut nested
            }
            "identifier"
                if node
                    .parent()
                    .is_some_and(|p| p.kind() == "closure_parameters") =>
            {
                Rc::make_mut(&mut scope.bindings).insert(self.text(node), None);
                scope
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
                    self.calls.push((name.start_position().row + 1, target));
                }
                scope
            }
            _ => scope,
        };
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
            && pat.kind() == "identifier"
        {
            let ty = match field("type") {
                Some(t) => self.ty(t, scope),
                None => field("value").and_then(|v| self.infer(v, scope, 0)),
            };
            Rc::make_mut(&mut scope.bindings).insert(self.text(pat), ty);
        }
    }

    pub fn from_root(root: Node, source: &'a str) -> Self {
        let mut result = Self {
            source,
            definitions: HashMap::new(),
            trait_methods: HashMap::new(),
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
        // Only deferred recipes need the distinction between rooted and
        // file-relative paths. Preserve the existing direct posting keys.
        for (_, call) in &mut result.calls {
            let Some(path) = call else { continue };
            if path.starts_with("!seq::") {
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
