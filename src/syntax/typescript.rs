//! Share one JavaScript or TypeScript syntax tree between the stock tag query and lexical analysis.
use crate::type_resolution::{INTERNAL, MAX_STEPS, MAX_UNION, UNION, chain_site, union_args};
use crate::{modules::Link, parser::Tags};
use anyhow::{Context, Result};
use std::collections::HashMap;
use tree_sitter::{Node, Parser, Query, QueryCursor, StreamingIterator};

pub(super) struct Extractor {
    js: bool,
    parser: Parser,
    query: Query,
    cursor: QueryCursor,
}

impl Extractor {
    pub(super) fn new(kind: super::Language) -> Result<Self> {
        let js = kind == super::Language::Javascript;
        let language = match kind {
            super::Language::Javascript => tree_sitter_javascript::LANGUAGE,
            super::Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX,
            _ => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        }
        .into();
        let mut parser = Parser::new();
        parser.set_language(&language)?;
        let mut queries = vec![];
        if !js {
            queries.push(tree_sitter_typescript::TAGS_QUERY);
        }
        queries.push(tree_sitter_javascript::TAGS_QUERY);
        if js || kind == super::Language::Tsx {
            queries.push(super::JSX);
        }
        let query = Query::new(&language, &queries.join("\n"))?;
        Ok(Self {
            js,
            parser,
            query,
            cursor: QueryCursor::new(),
        })
    }
    pub(super) fn collect(
        &mut self,
        bytes: &[u8],
        blob: i64,
        tags: &mut Tags,
        links: &mut Vec<Link>,
    ) -> Result<()> {
        let tree = self
            .parser
            .parse(bytes, None)
            .context("JavaScript or TypeScript parse cancelled")?;
        let root = tree.root_node();
        let names = self.query.capture_names();
        let mut matches = self.cursor.matches(&self.query, root, bytes);
        while let Some(m) = matches.next() {
            let captures = m.captures();
            let Some(name) = captures.iter().find(|c| names[c.index as usize] == "name") else {
                continue;
            };
            let def = captures
                .iter()
                .any(|c| names[c.index as usize].starts_with("definition."));
            let text = std::str::from_utf8(&bytes[name.node.byte_range()])?;
            if !text.is_empty() {
                tags.entry((text.to_owned(), def, blob))
                    .or_default()
                    .push(u32::try_from(name.node.start_position().row + 1)?);
            }
        }
        let mut visitor = Visitor {
            js: self.js,
            bytes,
            parent: None,
            edges: vec![],
            bindings: vec![],
            value_imports: HashMap::new(),
            module_constants: HashMap::new(),
            owner: None,
            fields: HashMap::new(),
            static_context: false,
            sites: HashMap::new(),
        };
        visitor.walk(root, 0)?;
        for (name, target, inherits) in visitor.edges {
            links.push(Link::ScopeEdge {
                blob,
                name,
                target: target.name.into(),
                source: target.source.into(),
                inherits,
            });
        }
        for ((symbol, def, source), lines) in visitor.sites {
            links.push(Link::ScopeSite {
                intern: true,
                blob,
                symbol,
                def,
                source,
                lines,
            });
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Target<'a> {
    // Empty source means the current file. An empty name with no arguments
    // denotes a namespace import, while a slot contains only its argument.
    source: &'a str,
    name: &'a str,
    args: String,
    steps: Vec<String>,
    commonjs: bool,
}

impl<'a> Target<'a> {
    fn new(source: &'a str, name: &'a str) -> Self {
        Self {
            source,
            name,
            args: String::new(),
            steps: vec![],
            commonjs: false,
        }
    }

    // Encode local names or name|module followed by type arguments.
    // Semicolons separate operations in the stored call chain.
    fn ty(&self) -> String {
        if self.source.is_empty() {
            format!("{}{}", self.name, self.args)
        } else if self.source.contains([';', '<', '>', ',', '|']) {
            "?".into()
        } else {
            format!("{}|{}{}", self.name, self.source, self.args)
        }
    }

    fn union(members: Vec<Self>) -> Option<Self> {
        // Nullable annotations often leave just one usable receiver.
        if members.len() == 1 {
            return members.into_iter().next();
        }
        let mut target = Self::new("", UNION);
        target.args = union_args(members.into_iter().map(|t| t.ty()))?;
        Some(target)
    }

    fn step(mut self, op: String) -> Option<Self> {
        if self.steps.len() >= MAX_STEPS {
            return None;
        }
        self.steps.push(op);
        Some(self)
    }

    fn qualified(&self, member: &str) -> String {
        if self.name.is_empty() {
            member.to_owned()
        } else if member.is_empty() {
            self.name.to_owned()
        } else {
            format!("{}.{member}", self.name)
        }
    }
}

mod bindings;
mod javascript;
struct Visitor<'a> {
    js: bool,
    bytes: &'a [u8],
    bindings: Vec<(&'a str, Option<Target<'a>>)>,
    value_imports: HashMap<&'a str, usize>,
    module_constants: HashMap<&'a str, Target<'a>>,
    owner: Option<Target<'a>>,
    parent: Option<Target<'a>>,
    edges: Vec<(String, Target<'a>, bool)>,
    fields: HashMap<(bool, &'a str), Target<'a>>,
    static_context: bool,
    sites: HashMap<(String, bool, String), Vec<u32>>,
}

impl<'a> Visitor<'a> {
    fn text(&self, n: Node) -> &'a str {
        std::str::from_utf8(&self.bytes[n.byte_range()]).unwrap_or("")
    }
    fn binding(&self, name: &str) -> Option<Target<'a>> {
        self.bindings
            .iter()
            .rev()
            .find(|(s, _)| *s == name)?
            .1
            .clone()
    }
    fn record(&mut self, n: Node, target: Target<'a>, member: bool, def: bool) -> Result<()> {
        if target.name.is_empty() && !target.args.is_empty() {
            return Ok(());
        }
        // require() may expose either named exports or a default object.
        if member && target.commonjs && target.steps.is_empty() {
            self.record(n, Target::new(target.source, ""), true, def)?;
        }
        let (name, source) = if !target.steps.is_empty()
            || target.source == crate::type_resolution::JSDOC_SOURCE
            || target.name == UNION
        {
            if !member {
                return Ok(());
            }
            chain_site(self.text(n), &target.ty(), &target.steps)
        } else {
            if target.name.starts_with(['%', '@', '^', '?']) {
                return Ok(());
            }
            let key = if member {
                target.qualified(self.text(n))
            } else {
                target.name.to_owned()
            };
            (key, target.source.to_owned())
        };
        if !name.is_empty() {
            self.sites
                .entry((name, def, source))
                .or_default()
                .push(u32::try_from(n.start_position().row + 1)?);
        }
        Ok(())
    }

    // Reuse the snapshot-aware site lookup for signatures and generic bases.
    // These internal entries never appear as source locations in CLI output.
    fn metadata(&mut self, key: String, ty: String) {
        self.sites
            .entry((format!("{INTERNAL}{key}"), true, ty))
            .or_insert_with(|| vec![1]);
    }

    // An inferred instance can have the same Target as its imported class.
    // Only the original import binding denotes the imported value itself.
    fn imported_value(&self, name: &str) -> Option<Target<'a>> {
        let index = *self.value_imports.get(name)?;
        let (_, target) = self.bindings.get(index)?;
        if self.bindings[index + 1..]
            .iter()
            .any(|(local, _)| *local == name)
        {
            return None;
        }
        target.clone()
    }

    fn bind_import(&mut self, local: &'a str, target: Target<'a>, type_only: bool) {
        if !type_only {
            self.value_imports.insert(local, self.bindings.len());
        }
        self.bindings.push((local, Some(target)));
    }

    fn imports(&mut self, node: Node) {
        let Some(source) = node.child_by_field_name("source") else {
            return;
        };
        let source = self.text(source).trim_matches(['\'', '"']);
        let Some(clause) = node
            .named_children(&mut node.walk())
            .find(|n| n.kind() == "import_clause")
        else {
            return;
        };
        let type_only = |n: Node| n.children(&mut n.walk()).any(|c| c.kind() == "type");
        let statement_type_only = type_only(node);
        for item in clause.named_children(&mut clause.walk()) {
            match item.kind() {
                "identifier" => self.bind_import(
                    self.text(item),
                    Target::new(source, "default"),
                    statement_type_only,
                ),
                "namespace_import" => {
                    if let Some(alias) = item.named_child(0) {
                        self.bindings
                            .push((self.text(alias), Some(Target::new(source, ""))));
                    }
                }
                "named_imports" => {
                    for spec in item.named_children(&mut item.walk()) {
                        if let Some(name) = spec.child_by_field_name("name") {
                            let alias = spec.child_by_field_name("alias").unwrap_or(name);
                            self.bind_import(
                                self.text(alias),
                                Target::new(source, self.text(name)),
                                statement_type_only || type_only(spec),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn exports(&mut self, node: Node) {
        if let Some(decl) = node.child_by_field_name("declaration") {
            if let Some(name) = decl.child_by_field_name("name")
                && node
                    .children(&mut node.walk())
                    .any(|n| n.kind() == "default")
            {
                self.edges
                    .push(("default".into(), Target::new("", self.text(name)), false));
            }
            return;
        }
        // A separately exported class is also reachable through a default import.
        if let Some(value) = node.child_by_field_name("value")
            && value.kind() == "identifier"
            && node
                .children(&mut node.walk())
                .any(|n| n.kind() == "default")
            && let Some(target) = self.binding(self.text(value))
            && target.steps.is_empty()
            && target.name == self.text(value)
            && target.source.is_empty()
        {
            self.edges.push(("default".into(), target, false));
            return;
        }
        let source = node
            .child_by_field_name("source")
            .map(|s| self.text(s).trim_matches(['\'', '"']));
        for child in node.children(&mut node.walk()) {
            if child.kind() == "*"
                && let Some(source) = source
            {
                self.edges
                    .push(("*".into(), Target::new(source, "*"), false));
            } else if child.kind() == "export_clause" {
                for spec in child.named_children(&mut child.walk()) {
                    let Some(original) = spec.child_by_field_name("name") else {
                        continue;
                    };
                    let name = self.text(original);
                    let alias = self.text(spec.child_by_field_name("alias").unwrap_or(original));
                    let target = source
                        .map(|source| Target::new(source, name))
                        .or_else(|| self.binding(name));
                    if let Some(t) = target
                        && t.steps.is_empty()
                        && (!t.source.is_empty() || alias != t.name)
                    {
                        self.edges.push((alias.to_owned(), t, false));
                    }
                }
            }
        }
    }

    fn heritage(&mut self, node: Node, owner: &Target<'a>) {
        for clause in node.named_children(&mut node.walk()) {
            match clause.kind() {
                "class_heritage" if self.js => {
                    if let Some(parent) = clause.named_child(0).and_then(|n| self.infer(n)) {
                        self.parent = Some(parent.clone());
                        self.edges.push((owner.name.into(), parent, true));
                    }
                }
                "class_heritage" => self.heritage(clause, owner),
                "extends_clause" | "extends_type_clause" => {
                    let key = if clause.kind() == "extends_clause" {
                        "value"
                    } else {
                        "type"
                    };
                    for base in clause.children_by_field_name(key, &mut clause.walk()) {
                        if let Some(mut parent) = self.infer(base)
                            && parent.steps.is_empty()
                        {
                            if let Some(args) = clause.child_by_field_name("type_arguments") {
                                parent.args = self.type_args(args, 1);
                            }
                            if !parent.args.is_empty() {
                                self.metadata(format!("P{}", owner.name), parent.ty());
                            }
                            self.parent = Some(parent.clone());
                            self.edges.push((owner.name.to_owned(), parent, true));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn infer(&self, node: Node) -> Option<Target<'a>> {
        self.expression(node, 0)
    }

    fn type_args(&self, node: Node, depth: usize) -> String {
        let args: Vec<_> = node
            .named_children(&mut node.walk())
            .filter(|n| !n.is_extra())
            .map(|arg| {
                self.expression(arg, depth + 1)
                    .map_or_else(|| "?".to_owned(), |ty| ty.ty())
            })
            .collect();
        format!("<{}>", args.join(","))
    }

    // Method and class parameters use separate indices. A method parameter
    // shadows any class parameter of the same name.
    fn slot(&self, node: Node) -> Option<String> {
        let mut p = node.parent();
        while let Some(n) = p {
            let class = matches!(
                n.kind(),
                "class_declaration"
                    | "abstract_class_declaration"
                    | "interface_declaration"
                    | "class"
            );
            if let Some(params) = n.child_by_field_name("type_parameters") {
                for (idx, param) in params
                    .named_children(&mut params.walk())
                    .filter(|x| x.kind() == "type_parameter")
                    .enumerate()
                {
                    if param
                        .child_by_field_name("name")
                        .is_some_and(|id| self.text(id) == self.text(node))
                    {
                        return Some(format!("{}{idx}", if class { '@' } else { '^' }));
                    }
                }
            }
            if class {
                break;
            }
            p = n.parent();
        }
        None
    }

    fn expression(&self, node: Node, depth: usize) -> Option<Target<'a>> {
        if depth > 16 {
            return None;
        }
        let field = |k| node.child_by_field_name(k);
        let infer = |n| self.expression(n, depth + 1);
        let args = || {
            field("type_arguments")
                .map(|a| self.type_args(a, depth))
                .unwrap_or_default()
        };
        match node.kind() {
            "union_type" => {
                let mut members = Vec::new();
                let mut pending = vec![node];
                let mut count = 0;
                while let Some(part) = pending.pop() {
                    if part.kind() == "union_type" {
                        pending.extend(
                            part.named_children(&mut part.walk())
                                .filter(|n| !n.is_extra()),
                        );
                        if pending.len() + count > MAX_UNION {
                            return None;
                        }
                    } else {
                        count += 1;
                        if !matches!(
                            self.text(part),
                            "null"
                                | "undefined"
                                | "void"
                                | "never"
                                | "boolean"
                                | "number"
                                | "string"
                        ) {
                            members.push(infer(part)?);
                        }
                    }
                }
                Target::union(members)
            }
            "parenthesized_type" => infer(node.named_child(0)?),
            "as_expression" => infer(node.named_children(&mut node.walk()).last()?),
            "parenthesized_expression"
            | "non_null_expression"
            | "type_annotation"
            | "satisfies_expression" => infer(node.named_child(0)?),
            "await_expression" => infer(node.named_child(0)?)?.step("%await".into()),
            "subscript_expression" => infer(field("object")?)?.step("%index".into()),
            "array_type" => {
                let mut t = Target::new("", "%Array");
                t.args = format!("<{}>", infer(node.named_child(0)?)?.ty());
                Some(t)
            }
            "call_expression" => {
                let f = field("function")?;
                let (mut target, mut op) = match f.kind() {
                    "identifier" => (infer(f)?, "%call"),
                    "member_expression" => (
                        infer(f.child_by_field_name("object")?)?,
                        self.text(f.child_by_field_name("property")?),
                    ),
                    _ => return None,
                };
                if target.name.is_empty() {
                    if !target.args.is_empty() {
                        return None;
                    }
                    target.name = op;
                    op = "%call";
                }
                target.step(format!("{op}{}", args()))
            }
            "this" | "this_type" => self.owner.clone(),
            "super" => self.parent.clone(),
            "identifier" | "type_identifier" => {
                let name = self.text(node);
                if node.kind() == "type_identifier"
                    && let Some(slot) = self.slot(node)
                {
                    let mut t = Target::new("", "");
                    t.args = slot;
                    return Some(t);
                }
                if let Some((_, target)) = self.bindings.iter().rev().find(|(s, _)| *s == name) {
                    return target.clone();
                }
                if let Some(target) = self.module_constants.get(name)
                    && Self::in_class_method(node)
                {
                    return Some(target.clone());
                }
                let builtin = match name {
                    "Array" | "ReadonlyArray" => "%Array",
                    "Promise" | "PromiseLike" => "%Promise",
                    "Map" | "ReadonlyMap" => "%Map",
                    "Set" | "ReadonlySet" => "%Set",
                    _ => return None,
                };
                Some(Target::new("", builtin))
            }
            "generic_type" | "new_expression" => {
                let mut t = infer(field("name").or_else(|| field("constructor"))?)?;
                t.args = args();
                t.commonjs = false;
                Some(t)
            }
            "member_expression" | "nested_type_identifier" => {
                let object = field("object").or_else(|| field("module"))?;
                let name = self.text(field("property").or_else(|| field("name"))?);
                if object.kind() == "this" {
                    return self.fields.get(&(self.static_context, name)).cloned();
                }
                let ns = self.binding(self.text(object))?;
                ((ns.commonjs || ns.name.is_empty()) && ns.args.is_empty())
                    .then_some(Target::new(ns.source, name))
            }
            _ => None,
        }
    }

    fn signature(&mut self, node: Node, name: Node, owner: Option<&Target<'a>>) {
        let Some(ret) = node.child_by_field_name("return_type") else {
            return;
        };
        let Some(ty) = self.infer(ret) else { return };
        if !ty.steps.is_empty() {
            return;
        }
        let key = owner.map_or_else(
            || self.text(name).to_owned(),
            |t| t.qualified(self.text(name)),
        );
        let result = if ret.named_child(0).is_some_and(|n| n.kind() == "this_type") {
            "%this".into()
        } else {
            ty.ty()
        };
        self.metadata(format!("R{key}"), result);
    }

    // Contextual typing applies only to the first callback and its first
    // parameter. Resolve the producer in the selected snapshot, not here.
    fn callback_parameter(&self, function: Node, parameter: Node) -> Option<Target<'a>> {
        if !matches!(function.kind(), "arrow_function" | "function_expression") {
            return None;
        }
        if let Some(params) = function.child_by_field_name("parameters")
            && params
                .named_children(&mut params.walk())
                .find(|n| !n.is_extra())?
                != parameter
        {
            return None;
        }
        let args = function.parent()?;
        if args.kind() != "arguments"
            || args
                .named_children(&mut args.walk())
                .find(|n| !n.is_extra())?
                != function
        {
            return None;
        }
        let callee = args.parent()?.child_by_field_name("function")?;
        if callee.kind() != "member_expression" {
            return None;
        }
        let op = match self.text(callee.child_by_field_name("property")?) {
            "forEach" | "find" | "findLast" => "%arrayItem",
            "then" => "%await",
            _ => return None,
        };
        self.infer(callee.child_by_field_name("object")?)?
            .step(op.into())
    }

    fn declared(&self, node: Node) -> Option<Target<'a>> {
        self.infer(
            node.child_by_field_name("type")
                .or_else(|| node.child_by_field_name("value"))?,
        )
    }

    // Bind names before visiting bodies so later class declarations are visible.
    fn hoist(&mut self, body: Node) {
        for mut item in body.named_children(&mut body.walk()) {
            if body.kind() == "statement_block"
                && matches!(item.kind(), "lexical_declaration" | "variable_declaration")
            {
                self.shadow_outer_bindings(item);
                continue;
            }
            if item.kind() == "import_statement" {
                self.imports(item);
                continue;
            }
            if item.kind() == "export_statement" {
                let Some(decl) = item.child_by_field_name("declaration") else {
                    continue;
                };
                item = decl;
            }
            if matches!(
                item.kind(),
                "class_declaration"
                    | "abstract_class_declaration"
                    | "interface_declaration"
                    | "function_declaration"
                    | "internal_module"
                    | "module"
            ) && let Some(name) = item.child_by_field_name("name")
            {
                let name = self.text(name);
                self.bindings.push((name, Some(Target::new("", name))));
            }
        }
        if body.kind() == "program" {
            self.collect_module_constants(body);
        }
    }

    fn is_static_member(node: Node) -> bool {
        node.kind() == "class_static_block"
            || (matches!(
                node.kind(),
                "method_definition" | "field_definition" | "public_field_definition"
            ) && node
                .children(&mut node.walk())
                .any(|n| n.kind() == "static"))
    }

    fn collect_fields(&mut self, body: Node) {
        for item in body.named_children(&mut body.walk()) {
            if matches!(
                item.kind(),
                "field_definition" | "public_field_definition" | "property_signature"
            ) && let Some(name) = item
                .child_by_field_name("name")
                .or_else(|| item.child_by_field_name("property"))
                && let Some(ty) = self.declared_field(item)
            {
                self.fields
                    .insert((Self::is_static_member(item), self.text(name)), ty);
            }
            if item.kind() == "method_definition"
                && !Self::is_static_member(item)
                && item
                    .child_by_field_name("name")
                    .is_some_and(|n| self.text(n) == "constructor")
                && let Some(params) = item.child_by_field_name("parameters")
            {
                if let Some(block) = item.child_by_field_name("body") {
                    self.constructor_fields(block, params);
                }
                for p in params.named_children(&mut params.walk()) {
                    if p.children(&mut p.walk())
                        .any(|n| matches!(n.kind(), "accessibility_modifier" | "readonly"))
                        && let Some(name) = p
                            .child_by_field_name("pattern")
                            .or_else(|| p.child_by_field_name("name"))
                        && let Some(ty) = self.declared(p)
                    {
                        self.fields.insert((false, self.text(name)), ty);
                    }
                }
            }
        }
    }

    fn walk(&mut self, node: Node, depth: usize) -> Result<()> {
        if depth > 128 {
            return Ok(());
        }
        let mark = self.bindings.len();
        let kind = node.kind();
        let field = |k| node.child_by_field_name(k);
        let mut saved = None;
        let previous_static = self.static_context;
        if matches!(
            kind,
            "method_definition"
                | "class_static_block"
                | "field_definition"
                | "public_field_definition"
        ) {
            self.static_context = Self::is_static_member(node);
        }
        if self.has_independent_receiver(node) {
            saved = Some((
                self.owner.clone(),
                self.parent.clone(),
                std::mem::take(&mut self.fields),
            ));
            if matches!(
                kind,
                "function_expression"
                    | "function_declaration"
                    | "generator_function"
                    | "generator_function_declaration"
            ) {
                if self.js {
                    self.owner = self.assignment_owner(node);
                }
                self.parent = None;
            }
        }
        if self.js {
            self.javascript(node)?;
        }
        match kind {
            "program" | "statement_block" => self.hoist(node),
            "required_parameter" | "optional_parameter" => {
                if let Some(pattern) = field("pattern").filter(|n| n.kind() != "identifier") {
                    self.shadow_outer_bindings(pattern);
                }
            }
            "import_statement" => return Ok(()),
            "export_statement" => self.exports(node),
            "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "internal_module"
            | "module"
            | "class" => {
                saved = Some((
                    self.owner.take(),
                    self.parent.take(),
                    std::mem::take(&mut self.fields),
                ));
                self.owner = field("name").map(|n| Target::new("", self.text(n)));
                if let (Some(owner), Some(name)) = (self.owner.clone(), field("name")) {
                    self.heritage(node, &owner);
                    self.record(name, owner, false, true)?;
                }
                if let Some(body) = field("body") {
                    self.collect_fields(body);
                }
            }
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                if let (Some(owner), Some(name)) = (self.owner.clone(), field("name"))
                    && node
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "class_body" | "interface_body"))
                    && matches!(
                        name.kind(),
                        "property_identifier" | "private_property_identifier"
                    )
                {
                    self.signature(node, name, Some(&owner));
                    self.record(name, owner, true, true)?;
                }
            }
            "function_declaration" | "function_signature" => {
                if let Some(name) = field("name") {
                    let mut parent = node.parent();
                    if parent.is_some_and(|p| p.kind() == "export_statement") {
                        parent = parent.and_then(|p| p.parent());
                    }
                    if parent.is_some_and(|p| p.kind() == "program") {
                        self.signature(node, name, None);
                        self.record(name, Target::new("", self.text(name)), false, true)?;
                    } else if parent
                        .and_then(|p| p.parent())
                        .is_some_and(|p| matches!(p.kind(), "internal_module" | "module"))
                        && let Some(owner) = self.owner.clone()
                    {
                        self.signature(node, name, Some(&owner));
                        self.record(name, owner, true, true)?;
                    }
                }
            }
            "new_expression" | "type_annotation" => {
                if let Some(target) = self.infer(node) {
                    let site = field("constructor")
                        .or_else(|| node.named_child(0))
                        .unwrap_or(node);
                    self.record(site, target, false, false)?;
                }
            }
            "jsx_opening_element" | "jsx_self_closing_element" => {
                if let Some(name) = field("name")
                    && (name.kind() == "member_expression"
                        || (name.kind() == "identifier"
                            && !self
                                .text(name)
                                .starts_with(|c: char| c.is_ascii_lowercase())))
                    && let Some(target) = self.infer(name)
                {
                    self.record(name, target, false, false)?;
                }
            }
            "catch_clause" => {
                if let Some(param) = field("parameter") {
                    self.bindings.push((self.text(param), None));
                    self.shadow_outer_bindings(param);
                }
            }
            "call_expression" => {
                if let Some(f) = field("function") {
                    if f.kind() == "member_expression" {
                        if let Some(target) =
                            f.child_by_field_name("object").and_then(|n| self.infer(n))
                            && let Some(name) = f.child_by_field_name("property")
                        {
                            self.record(name, target, true, false)?;
                        }
                    } else if f.kind() == "identifier"
                        && let Some(target) = self.infer(f)
                    {
                        self.record(f, target, false, false)?;
                    }
                }
            }
            "for_in_statement" => {
                if let Some(left) = field("left").filter(|n| n.kind() == "identifier") {
                    let target = field("operator")
                        .filter(|op| op.kind() == "of")
                        .and_then(|_| field("right"))
                        .and_then(|value| self.infer(value))
                        .and_then(|t| t.step("%element".into()));
                    self.bindings.push((self.text(left), target));
                }
            }
            "arrow_function" => {
                if let Some(p) = field("parameter") {
                    let name = self.text(p);
                    let ty = if self.js {
                        self.js_param(node, name)
                    } else {
                        None
                    };
                    self.bindings
                        .push((name, ty.or_else(|| self.callback_parameter(node, p))));
                }
            }
            _ => {}
        }
        let mut forwarded =
            (kind == "object" && !self.fields.is_empty()).then(|| self.forwarded_fields(node));
        for child in node.named_children(&mut node.walk()) {
            if child.kind() == "identifier"
                && (matches!(kind, "arguments" | "return_statement")
                    || (kind == "arrow_function" && field("body") == Some(child))
                    || (kind == "member_expression" && field("object") == Some(child)))
                && let Some(target) = self.imported_value(self.text(child))
            {
                self.record(child, target, false, false)?;
            }
            if child.named_child_count() == 0 {
                continue;
            }
            if let Some(fields) = forwarded.as_mut()
                && child.kind() == "method_definition"
            {
                std::mem::swap(&mut self.fields, fields);
                self.walk(child, depth + 1)?;
                std::mem::swap(&mut self.fields, fields);
            } else {
                self.walk(child, depth + 1)?;
            }
        }
        if matches!(
            kind,
            "variable_declarator" | "required_parameter" | "optional_parameter"
        ) && let Some(name) = field("name").or_else(|| field("pattern"))
            && name.kind() == "identifier"
        {
            if kind == "variable_declarator"
                && field("value")
                    .is_some_and(|v| matches!(v.kind(), "call_expression" | "new_expression"))
                && let Some(decl) = node.parent()
                && decl
                    .child_by_field_name("kind")
                    .is_some_and(|k| k.kind() == "const")
                && let Some(export) = decl.parent()
                && export.kind() == "export_statement"
                && export.parent().is_some_and(|n| n.kind() == "program")
            {
                // Keep the initializer's inferred type for subsequent method calls.
                self.record(name, Target::new("", self.text(name)), false, true)?;
            }
            let function = field("value").filter(|v| {
                kind == "variable_declarator"
                    && matches!(v.kind(), "arrow_function" | "function_expression")
                    && (self.js
                        || node
                            .parent()
                            .and_then(|p| p.parent())
                            .is_some_and(|p| matches!(p.kind(), "program" | "export_statement")))
            });
            if let Some(value) = function {
                self.record(name, Target::new("", self.text(name)), false, true)?;
                if !self.js {
                    self.signature(value, name, None);
                }
            }
            let ty = if self.js {
                self.js_variable(node, name)
            } else if function.is_some() {
                Some(Target::new("", self.text(name)))
            } else if kind == "required_parameter"
                && field("type").is_none()
                && field("value").is_none()
            {
                node.parent()
                    .and_then(|p| p.parent())
                    .and_then(|f| self.callback_parameter(f, node))
            } else {
                self.declared(node)
            };
            self.bindings.push((self.text(name), ty));
        }
        self.static_context = previous_static;
        if let Some((owner, parent, fields)) = saved {
            self.parent = parent;
            self.owner = owner;
            self.fields = fields;
        }
        if matches!(
            kind,
            "statement_block"
                | "method_definition"
                | "method_signature"
                | "abstract_method_signature"
                | "function_declaration"
                | "function_signature"
                | "function_expression"
                | "function_type"
                | "arrow_function"
                | "for_statement"
                | "for_in_statement"
                | "catch_clause"
        ) {
            self.bindings.truncate(mark);
        }
        Ok(())
    }
}
