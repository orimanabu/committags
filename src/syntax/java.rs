//! Java declarations and syntactic receiver types, independent of the checkout.
use crate::parser::Tags;
use anyhow::{Context, Result};
use std::collections::HashMap;
use tree_sitter::{Node, Parser};

pub(super) struct Extractor(Parser);

impl Extractor {
    pub(super) fn new() -> Result<Self> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_java::LANGUAGE.into())?;
        Ok(Self(parser))
    }

    pub(super) fn collect(&mut self, bytes: &[u8], id: i64, tags: &mut Tags) -> Result<()> {
        let Ok(source) = std::str::from_utf8(bytes) else {
            return Ok(());
        };
        let tree = self.0.parse(bytes, None).context("Java parse cancelled")?;
        let mut file = File {
            source,
            id,
            tags,
            package: "",
            imports: HashMap::new(),
            statics: HashMap::new(),
            owner: String::new(),
            fields: HashMap::new(),
            locals: vec![],
        };
        file.walk(tree.root_node(), 0);
        Ok(())
    }
}

struct File<'a> {
    source: &'a str,
    id: i64,
    tags: &'a mut Tags,
    package: &'a str,
    imports: HashMap<&'a str, &'a str>,
    statics: HashMap<&'a str, &'a str>,
    owner: String,
    fields: HashMap<&'a str, String>,
    locals: Vec<(&'a str, String)>,
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}.{name}")
    }
}

fn short(path: &str) -> &str {
    path.rsplit('.').next().unwrap()
}

impl<'a> File<'a> {
    fn text(&self, node: Node) -> &'a str {
        &self.source[node.byte_range()]
    }

    fn emit(&mut self, node: Node, key: &str, def: bool) {
        if !key.is_empty() {
            self.tags
                .entry((key.to_owned(), def, self.id))
                .or_default()
                .push((node.start_position().row + 1) as u32);
        }
    }

    fn member(&mut self, node: Node, owner: &str, def: bool) {
        let name = self.text(node);
        self.emit(node, name, def);
        if !owner.is_empty() {
            self.emit(node, &join(short(owner), name), def);
            if owner.contains('.') {
                self.emit(node, &join(owner, name), def);
            }
        }
    }

    fn qualify(&self, name: &str) -> String {
        let first = name.split('.').next().unwrap();
        if let Some(path) = self.imports.get(first) {
            format!("{path}{}", &name[first.len()..])
        } else if first == short(&self.owner) {
            format!("{}{}", self.owner, &name[first.len()..])
        } else if first.chars().next().is_some_and(char::is_uppercase) {
            join(self.package, name)
        } else {
            name.to_owned()
        }
    }

    fn ty(&self, node: Node) -> String {
        let raw = self.text(node).split('<').next().unwrap().trim();
        if raw == "var" || raw.ends_with("[]") {
            return String::new();
        }
        self.qualify(raw)
    }

    fn receiver(&self, node: Node) -> String {
        let name = self.text(node);
        match node.kind() {
            "this" => self.owner.clone(),
            "object_creation_expression" => node
                .child_by_field_name("type")
                .map(|t| self.ty(t))
                .unwrap_or_default(),
            "identifier" => {
                if let Some((_, ty)) = self.locals.iter().rev().find(|(n, _)| *n == name) {
                    return ty.clone();
                }
                if let Some(ty) = self.fields.get(name) {
                    return ty.clone();
                }
                if name.starts_with(char::is_uppercase) {
                    return self.qualify(name);
                }
                String::new()
            }
            "field_access" if name.starts_with("this.") => {
                self.fields.get(&name[5..]).cloned().unwrap_or_default()
            }
            "field_access"
                if short(name).starts_with(char::is_uppercase)
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '$')) =>
            {
                self.qualify(name)
            }
            "generic_type" | "type_identifier" | "scoped_type_identifier" => self.ty(node),
            _ => String::new(),
        }
    }

    // Fields are visible throughout the class, even before their declaration.
    fn collect_fields(&mut self, body: Node) {
        for decl in body.named_children(&mut body.walk()) {
            if !matches!(decl.kind(), "field_declaration" | "constant_declaration") {
                continue;
            }
            let Some(ty) = decl.child_by_field_name("type") else {
                continue;
            };
            for var in decl.children_by_field_name("declarator", &mut decl.walk()) {
                if let Some(id) = var.child_by_field_name("name") {
                    self.fields.insert(self.text(id), self.ty(ty));
                }
            }
        }
    }

    fn walk(&mut self, n: Node, depth: usize) {
        if depth >= 128 {
            return;
        }
        let field = |s| n.child_by_field_name(s);
        let name = field("name");
        let saved = self.locals.len();
        let mut restore = None;
        match n.kind() {
            "package_declaration" | "import_declaration" => {
                if let Some(path) = n
                    .named_children(&mut n.walk())
                    .find(|c| matches!(c.kind(), "identifier" | "scoped_identifier"))
                {
                    let text = self.text(path);
                    if n.kind() == "package_declaration" {
                        self.package = text;
                    } else if !n
                        .named_children(&mut n.walk())
                        .any(|c| c.kind() == "asterisk")
                    {
                        if n.children(&mut n.walk()).any(|c| c.kind() == "static") {
                            if let Some((owner, method)) = text.rsplit_once('.') {
                                self.statics.insert(method, owner);
                            }
                        } else {
                            self.imports.insert(short(text), text);
                        }
                    }
                }
                return;
            }
            "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
            | "annotation_type_declaration" => {
                let Some(name) = name else { return };
                let path = join(
                    if self.owner.is_empty() {
                        self.package
                    } else {
                        &self.owner
                    },
                    self.text(name),
                );
                self.emit(name, self.text(name), true);
                if path.contains('.') {
                    self.emit(name, &path, true);
                }
                if !self.owner.is_empty() {
                    self.emit(name, &join(short(&self.owner), self.text(name)), true);
                }
                restore = Some((
                    std::mem::replace(&mut self.owner, path),
                    std::mem::take(&mut self.fields),
                ));
                if let Some(body) = field("body") {
                    self.collect_fields(body);
                }
            }
            "class_body"
                if n.parent().is_some_and(|p| {
                    matches!(p.kind(), "object_creation_expression" | "enum_constant")
                }) =>
            {
                // Anonymous implementations must not add methods to the enclosing type.
                restore = Some((
                    std::mem::take(&mut self.owner),
                    std::mem::take(&mut self.fields),
                ));
            }
            "method_declaration" | "annotation_type_element_declaration" | "enum_constant" => {
                if let Some(name) = name {
                    self.member(name, &self.owner.clone(), true);
                }
            }
            "constructor_declaration" | "compact_constructor_declaration" => {
                if let Some(name) = name {
                    self.constructor(name, &self.owner.clone(), true);
                }
            }
            "variable_declarator" => {
                if let (Some(parent), Some(id)) = (n.parent(), name) {
                    if matches!(parent.kind(), "field_declaration" | "constant_declaration") {
                        self.member(id, &self.owner.clone(), true);
                    } else if let Some(t) = parent.child_by_field_name("type") {
                        let ty = if self.text(t) == "var" {
                            field("value").map(|v| self.receiver(v)).unwrap_or_default()
                        } else {
                            self.ty(t)
                        };
                        self.locals.push((self.text(id), ty));
                    }
                }
            }
            "formal_parameter"
            | "enhanced_for_statement"
            | "resource"
            | "catch_formal_parameter" => {
                if let Some(id) = name {
                    let ty = field("type").map(|t| self.ty(t)).unwrap_or_default();
                    if n.parent()
                        .and_then(|p| p.parent())
                        .is_some_and(|p| p.kind() == "record_declaration")
                    {
                        self.fields.insert(self.text(id), ty);
                        self.member(id, &self.owner.clone(), true);
                    } else {
                        self.locals.push((self.text(id), ty));
                    }
                }
            }
            "lambda_expression" => {
                if let Some(params) = field("parameters") {
                    if params.kind() == "identifier" {
                        self.locals.push((self.text(params), String::new()));
                    }
                    if params.kind() == "inferred_parameters" {
                        for id in params.named_children(&mut params.walk()) {
                            self.locals.push((self.text(id), String::new()));
                        }
                    }
                }
            }
            "method_invocation" => {
                if let Some(name) = name {
                    let owner = field("object")
                        .map(|o| self.receiver(o))
                        .unwrap_or_else(|| {
                            self.statics
                                .get(self.text(name))
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| self.owner.clone())
                        });
                    self.member(name, &owner, false);
                }
            }
            "method_reference" => {
                if let (Some(obj), Some(method)) =
                    (n.named_child(0), n.children(&mut n.walk()).last())
                {
                    let owner = self.receiver(obj);
                    match method.kind() {
                        "identifier" => self.member(method, &owner, false),
                        "new" => self.constructor(obj, &owner, false),
                        _ => {}
                    }
                }
            }
            "field_access" => {
                if let (Some(obj), Some(id)) = (field("object"), field("field")) {
                    self.member(id, &self.receiver(obj), false);
                }
            }
            "object_creation_expression" => {
                if let Some(t) = field("type") {
                    self.constructor(t, &self.ty(t), false);
                }
            }
            "scoped_type_identifier" => {
                // The last component belongs to this path, even when a different
                // type with the same simple name is imported in the file.
                if let Some(id) = n.named_children(&mut n.walk()).last() {
                    self.emit(id, self.text(id), false);
                    self.emit(id, &self.qualify(self.text(n)), false);
                }
                return;
            }
            "type_identifier" | "marker_annotation" | "annotation" => {
                let id = name.unwrap_or(n);
                let raw = self.text(id);
                let path = self.qualify(raw);
                self.emit(id, short(raw), false);
                if path.contains('.') {
                    self.emit(id, &path, false);
                }
            }
            "identifier" => {
                let key = self.text(n);
                if let Some(parent) = n.parent()
                    && parent.child_by_field_name("name") != Some(n)
                    && parent.child_by_field_name("field") != Some(n)
                    && !self.locals.iter().any(|(id, _)| *id == key)
                {
                    if self.fields.contains_key(key) {
                        self.member(n, &self.owner.clone(), false);
                    } else if let Some(owner) = self.statics.get(key) {
                        self.member(n, owner, false);
                    } else if key.starts_with(char::is_uppercase) {
                        self.emit(n, key, false);
                        self.emit(n, &self.qualify(key), false);
                    }
                }
                return;
            }
            _ => {}
        }
        for child in n.named_children(&mut n.walk()) {
            self.walk(child, depth + 1);
        }
        if let Some((owner, fields)) = restore {
            self.owner = owner;
            self.fields = fields;
        }
        if matches!(
            n.kind(),
            "block"
                | "constructor_body"
                | "method_declaration"
                | "constructor_declaration"
                | "lambda_expression"
                | "for_statement"
                | "enhanced_for_statement"
                | "catch_clause"
                | "try_with_resources_statement"
        ) {
            self.locals.truncate(saved);
        }
    }

    fn constructor(&mut self, node: Node, owner: &str, def: bool) {
        if !owner.is_empty() {
            let name = short(owner);
            self.emit(node, &join(name, name), def);
            if owner.contains('.') {
                self.emit(node, &join(owner, name), def);
            }
        }
    }
}
