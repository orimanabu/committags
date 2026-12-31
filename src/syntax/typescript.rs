//! Share one TypeScript syntax tree between the stock tag query and lexical analysis.
use crate::{modules::Link, parser::Tags};
use anyhow::{Context, Result};
use std::collections::HashMap;
use tree_sitter::{Node, Parser, Query, QueryCursor, StreamingIterator};

pub(super) struct Extractor {
    parser: Parser,
    query: Query,
    cursor: QueryCursor,
}

impl Extractor {
    pub(super) fn new(tsx: bool) -> Result<Self> {
        let language = if tsx {
            tree_sitter_typescript::LANGUAGE_TSX
        } else {
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT
        }
        .into();
        let mut parser = Parser::new();
        parser.set_language(&language)?;
        let mut queries = vec![
            tree_sitter_typescript::TAGS_QUERY,
            tree_sitter_javascript::TAGS_QUERY,
        ];
        if tsx {
            queries.push(super::JSX);
        }
        let query = Query::new(&language, &queries.join("\n"))?;
        Ok(Self {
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
            .context("TypeScript parse cancelled")?;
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
            bytes,
            parent: None,
            edges: vec![],
            bindings: vec![],
            owner: None,
            fields: HashMap::new(),
            sites: HashMap::new(),
        };
        visitor.walk(root, 0)?;
        for (name, target, inherits) in visitor.edges {
            if target.source.is_empty()
                || target.source.starts_with("./")
                || target.source.starts_with("../")
            {
                links.push(Link::TypeScriptEdge {
                    blob,
                    name,
                    target: target.name.into(),
                    source: target.source.into(),
                    inherits,
                });
            }
        }
        for ((symbol, def, source), lines) in visitor.sites {
            links.push(Link::TypeScript {
                blob,
                symbol,
                def,
                source: source.into(),
                lines,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Target<'a> {
    // Empty source means the current file. Empty name means a namespace import.
    source: &'a str,
    name: &'a str,
    // A deferred result of a function (empty string) or a named method.
    call: Option<&'a str>,
}

impl<'a> Target<'a> {
    fn new(source: &'a str, name: &'a str) -> Self {
        Self {
            source,
            name,
            call: None,
        }
    }

    fn qualified(self, member: &str) -> String {
        if self.name.is_empty() {
            member.to_owned()
        } else if member.is_empty() {
            self.name.to_owned()
        } else {
            format!("{}.{member}", self.name)
        }
    }
}

struct Visitor<'a> {
    bytes: &'a [u8],
    bindings: Vec<(&'a str, Option<Target<'a>>)>,
    owner: Option<Target<'a>>,
    parent: Option<Target<'a>>,
    edges: Vec<(String, Target<'a>, bool)>,
    fields: HashMap<&'a str, Target<'a>>,
    sites: HashMap<(String, bool, &'a str), Vec<u32>>,
}

impl<'a> Visitor<'a> {
    fn text(&self, n: Node) -> &'a str {
        std::str::from_utf8(&self.bytes[n.byte_range()]).unwrap_or("")
    }
    fn binding(&self, name: &str) -> Option<Target<'a>> {
        self.bindings.iter().rev().find(|(s, _)| *s == name)?.1
    }
    fn record(&mut self, n: Node, target: Target<'a>, member: bool, def: bool) -> Result<()> {
        if !target.source.is_empty()
            && !target.source.starts_with("./")
            && !target.source.starts_with("../")
        {
            return Ok(());
        }
        let name = if let Some(call) = target.call {
            if !member {
                return Ok(());
            }
            format!("{}().{}", target.qualified(call), self.text(n))
        } else if member {
            target.qualified(self.text(n))
        } else {
            target.name.to_owned()
        };
        if !name.is_empty() {
            self.sites
                .entry((name, def, target.source))
                .or_default()
                .push(u32::try_from(n.start_position().row + 1)?);
        }
        Ok(())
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
        for item in clause.named_children(&mut clause.walk()) {
            match item.kind() {
                "identifier" => self
                    .bindings
                    .push((self.text(item), Some(Target::new(source, "default")))),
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
                            self.bindings.push((
                                self.text(alias),
                                Some(Target::new(source, self.text(name))),
                            ));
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
                        && t.call.is_none()
                        && (!t.source.is_empty() || alias != t.name)
                    {
                        self.edges.push((alias.to_owned(), t, false));
                    }
                }
            }
        }
    }

    fn heritage(&mut self, node: Node, owner: Target<'a>) {
        for clause in node.named_children(&mut node.walk()) {
            match clause.kind() {
                "class_heritage" => self.heritage(clause, owner),
                "extends_clause" | "extends_type_clause" => {
                    let key = if clause.kind() == "extends_clause" {
                        "value"
                    } else {
                        "type"
                    };
                    for base in clause.children_by_field_name(key, &mut clause.walk()) {
                        if let Some(parent) = self.infer(base)
                            && parent.call.is_none()
                        {
                            self.parent = Some(parent);
                            self.edges.push((owner.name.to_owned(), parent, true));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn infer(&self, node: Node) -> Option<Target<'a>> {
        self.expression(node, true)
    }

    fn expression(&self, mut node: Node, allow_call: bool) -> Option<Target<'a>> {
        loop {
            let field = |s| node.child_by_field_name(s);
            node = match node.kind() {
                "as_expression" => node.named_children(&mut node.walk()).last()?,
                "satisfies_expression" => node.named_child(0)?,
                "call_expression" if allow_call => {
                    let f = field("function")?;
                    let (receiver, method) = match f.kind() {
                        "identifier" => (f, ""),
                        "member_expression" => (
                            f.child_by_field_name("object")?,
                            self.text(f.child_by_field_name("property")?),
                        ),
                        _ => return None,
                    };
                    let mut target = self.expression(receiver, false)?;
                    if target.call.is_some() {
                        return None;
                    }
                    target.call = Some(method);
                    return Some(target);
                }
                "this" | "this_type" => return self.owner,
                "super" => return self.parent,
                "identifier" | "type_identifier" => return self.binding(self.text(node)),
                "parenthesized_expression" | "non_null_expression" | "type_annotation" => {
                    node.named_child(0)?
                }
                "generic_type" => field("name")?,
                "new_expression" => field("constructor")?,
                "member_expression" | "nested_type_identifier" => {
                    let object = field("object").or_else(|| field("module"))?;
                    let name = self.text(field("property").or_else(|| field("name"))?);
                    if object.kind() == "this" {
                        return self.fields.get(name).copied();
                    }
                    let ns = self.binding(self.text(object))?;
                    return ns.name.is_empty().then_some(Target::new(ns.source, name));
                }
                _ => return None,
            }
        }
    }
    // Store the signature in the declaring blob. A caller may outlive a change
    // to the return type, so resolve the result only in the selected snapshot.
    fn signature(&mut self, node: Node, name: Node, owner: Option<Target<'a>>) {
        if let Some(ty) = node
            .child_by_field_name("return_type")
            .and_then(|n| self.infer(n))
            && ty.call.is_none()
            && !ty.name.is_empty()
        {
            let key = owner.map_or_else(
                || self.text(name).to_owned(),
                |t| t.qualified(self.text(name)),
            );
            self.edges.push((format!("{key}()"), ty, false));
        }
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
    }

    fn collect_fields(&mut self, body: Node) {
        for item in body.named_children(&mut body.walk()) {
            if matches!(
                item.kind(),
                "public_field_definition" | "property_signature"
            ) && let Some(name) = item.child_by_field_name("name")
                && let Some(ty) = self.declared(item)
            {
                self.fields.insert(self.text(name), ty);
            }
            if item.kind() == "method_definition"
                && item
                    .child_by_field_name("name")
                    .is_some_and(|n| self.text(n) == "constructor")
                && let Some(params) = item.child_by_field_name("parameters")
            {
                for p in params.named_children(&mut params.walk()) {
                    if p.children(&mut p.walk())
                        .any(|n| matches!(n.kind(), "accessibility_modifier" | "readonly"))
                        && let Some(name) = p
                            .child_by_field_name("pattern")
                            .or_else(|| p.child_by_field_name("name"))
                        && let Some(ty) = self.declared(p)
                    {
                        self.fields.insert(self.text(name), ty);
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
        match kind {
            "program" | "statement_block" => self.hoist(node),
            "import_statement" => return Ok(()),
            "export_statement" => self.exports(node),
            "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "internal_module"
            | "module"
            | "class" => {
                saved = Some((
                    self.owner,
                    self.parent.take(),
                    std::mem::take(&mut self.fields),
                ));
                self.owner = field("name").map(|n| Target::new("", self.text(n)));
                if let (Some(owner), Some(name)) = (self.owner, field("name")) {
                    self.heritage(node, owner);
                    self.record(name, owner, false, true)?;
                }
                if let Some(body) = field("body") {
                    self.collect_fields(body);
                }
            }
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                if let (Some(owner), Some(name)) = (self.owner, field("name"))
                    && node
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "class_body" | "interface_body"))
                    && matches!(
                        name.kind(),
                        "property_identifier" | "private_property_identifier"
                    )
                {
                    self.signature(node, name, Some(owner));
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
                        && let Some(owner) = self.owner
                    {
                        self.signature(node, name, Some(owner));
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
            "catch_clause" => {
                if let Some(param) = field("parameter") {
                    self.bindings.push((self.text(param), None));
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
            "arrow_function" => {
                if let Some(p) = field("parameter") {
                    self.bindings.push((self.text(p), None));
                }
            }
            _ => {}
        }
        for child in node.named_children(&mut node.walk()) {
            if child.named_child_count() > 0 {
                self.walk(child, depth + 1)?;
            }
        }
        if matches!(
            kind,
            "variable_declarator" | "required_parameter" | "optional_parameter"
        ) && let Some(name) = field("name").or_else(|| field("pattern"))
            && name.kind() == "identifier"
        {
            self.bindings.push((self.text(name), self.declared(node)));
        }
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
