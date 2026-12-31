//! Java declarations and syntactic receiver types, independent of the checkout.
use crate::{modules::Link, parser::Tags};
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

    pub(super) fn collect(
        &mut self,
        bytes: &[u8],
        id: i64,
        tags: &mut Tags,
        links: &mut Vec<Link>,
    ) -> Result<()> {
        let Ok(source) = std::str::from_utf8(bytes) else {
            return Ok(());
        };
        let tree = self.0.parse(bytes, None).context("Java parse cancelled")?;
        let mut file = File {
            source,
            id,
            tags,
            links,
            chains: HashMap::new(),
            results: HashMap::new(),
            parameters: Vec::new(),
            superclass: String::new(),
            package: "",
            imports: HashMap::new(),
            statics: HashMap::new(),
            owner: String::new(),
            fields: HashMap::new(),
            locals: vec![],
        };
        file.walk(tree.root_node(), 0);
        for ((owner, factory, member), lines) in file.chains {
            file.links.push(Link::JavaChain {
                blob: id,
                owner,
                factory,
                member: member.into(),
                lines,
            });
        }
        for ((owner, method), result) in file.results {
            // A lone void or primitive return cannot be the receiver of a call.
            // Keep ambiguous overloads as a barrier to inherited inference.
            if result.as_deref() != Some("") {
                file.links.push(Link::JavaReturn {
                    blob: id,
                    owner,
                    method: method.into(),
                    result: result.unwrap_or_default(),
                });
            }
        }
        Ok(())
    }
}

struct File<'a> {
    source: &'a str,
    id: i64,
    tags: &'a mut Tags,
    links: &'a mut Vec<Link>,
    chains: HashMap<(String, String, &'a str), Vec<u32>>,
    results: HashMap<(String, &'a str), Option<String>>,
    parameters: Vec<(&'a str, Option<usize>)>,
    superclass: String,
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

// '#' cannot occur in a Java identifier. Only the receiver and method names
// are persisted, never argument expressions or a checkout-specific result.
const MAX_STEPS: usize = 8;
pub(crate) fn erased(ty: &str) -> &str {
    ty.split('<').next().unwrap()
}

fn container(ty: &str) -> Option<&str> {
    match ty.strip_prefix("java.util.")? {
        "List" | "ArrayList" | "LinkedList" => Some("List"),
        "Map"
        | "HashMap"
        | "LinkedHashMap"
        | "SortedMap"
        | "TreeMap"
        | "concurrent.ConcurrentMap"
        | "concurrent.ConcurrentHashMap" => Some("Map"),
        "Map.Entry" => Some("Entry"),
        "Optional" => Some("Optional"),
        "Iterator" => Some("Iterator"),
        "Set" | "Collection" => Some("Collection"),
        _ => None,
    }
}

// Split only the outer Map<K,V> comma. The key can itself be a container.
fn pair(args: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    for (i, c) in args.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => return Some((&args[..i], &args[i + 1..])),
            _ => {}
        }
    }
    None
}

pub(crate) fn library_result(ty: &str, method: &str) -> Option<String> {
    let (name, args) = ty.strip_suffix('>')?.split_once('<')?;
    let result = match (container(name)?, method) {
        ("Entry", "getKey") => pair(args)?.0,
        ("Entry", "getValue") | ("Map", "get" | "getOrDefault") => pair(args)?.1,
        ("List", "get" | "getFirst" | "getLast")
        | ("Optional", "get" | "orElse" | "orElseGet" | "orElseThrow")
        | ("Iterator", "next") => args,
        ("List" | "Collection", "iterator") => return Some(format!("java.util.Iterator<{args}>")),
        ("Map", "entrySet") => return Some(format!("java.util.Set<java.util.Map.Entry<{args}>>")),
        ("Map", "values") => return Some(format!("java.util.Collection<{}>", pair(args)?.1)),
        _ => return None,
    };
    (result != "?").then(|| result.to_owned())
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
        if let Some((ty, factory)) = owner.split_once('#') {
            self.chains
                .entry((ty.into(), factory.into(), name))
                .or_default()
                .push((node.start_position().row + 1) as u32);
            return;
        }
        let owner = erased(owner);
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
        self.type_name(node, 0)
    }

    fn type_name(&self, node: Node, depth: usize) -> String {
        let raw = erased(self.text(node)).trim();
        if raw == "var" || node.kind() == "array_type" || raw.ends_with("[]") {
            return String::new();
        }
        if let Some((_, slot)) = self.parameters.iter().rev().find(|(name, _)| *name == raw) {
            return slot.map_or_else(|| "?".into(), |i| format!("@{i}"));
        }
        let base = self.qualify(raw);
        if node.kind() != "generic_type" || depth >= MAX_STEPS {
            return base;
        }
        let Some(args) = node
            .named_children(&mut node.walk())
            .find(|c| c.kind() == "type_arguments")
        else {
            return base;
        };
        let types: Vec<_> = args
            .named_children(&mut args.walk())
            .filter(|t| !t.is_extra())
            .map(|t| match t.kind() {
                "type_identifier" | "scoped_type_identifier" | "generic_type" => {
                    self.type_name(t, depth + 1)
                }
                _ => "?".to_string(),
            })
            .collect();
        let valid = match container(&base) {
            Some("Entry" | "Map") => types.len() == 2,
            Some(_) => types.len() == 1,
            None => !types.is_empty(),
        };
        if !valid {
            return base;
        }
        format!("{base}<{}>", types.join(","))
    }

    fn call_owner(&self, node: Node, name: Node) -> String {
        if let Some(obj) = node.child_by_field_name("object") {
            return self.receiver(obj);
        }
        self.statics
            .get(self.text(name))
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.owner.clone())
    }

    fn returns(&mut self, name: Node, result: String) {
        if !self.owner.is_empty() {
            self.results
                .entry((self.owner.clone(), self.text(name)))
                .and_modify(|known| {
                    if known.as_ref() != Some(&result) {
                        *known = None;
                    }
                })
                .or_insert(Some(result));
        }
    }

    fn receiver(&self, node: Node) -> String {
        let name = self.text(node);
        match node.kind() {
            // Collect the spine iteratively to bound work on deeply nested calls.
            "method_invocation" => {
                let mut steps = vec![];
                let mut current = node;
                let mut owner = loop {
                    if steps.len() == MAX_STEPS {
                        return String::new();
                    }
                    let Some(method) = current.child_by_field_name("name") else {
                        return String::new();
                    };
                    steps.push(self.text(method));
                    match current.child_by_field_name("object") {
                        Some(obj) if obj.kind() == "method_invocation" => current = obj,
                        _ => break self.call_owner(current, method),
                    }
                };
                if owner.is_empty() || owner.matches('#').count() + steps.len() > MAX_STEPS {
                    return String::new();
                }
                for method in steps.into_iter().rev() {
                    if let Some(result) = library_result(&owner, method) {
                        owner = result;
                    } else {
                        owner.push('#');
                        owner.push_str(method);
                    }
                }
                owner
            }
            "this" => self.owner.clone(),
            "super" => self.superclass.clone(),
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

    // Class slots are positional so a renamed type variable keeps its meaning.
    // Method parameters shadow class parameters but require call-site inference.
    fn bind_parameters(&mut self, node: Node, class: bool) {
        let Some(params) = node.child_by_field_name("type_parameters") else {
            return;
        };
        for (index, param) in params
            .named_children(&mut params.walk())
            .filter(|n| n.kind() == "type_parameter")
            .enumerate()
        {
            if let Some(id) = param
                .named_children(&mut param.walk())
                .find(|n| n.kind() == "type_identifier")
            {
                self.parameters
                    .push((self.text(id), class.then_some(index)));
            }
        }
    }

    fn parents(&mut self, node: Node) {
        for clause in node.named_children(&mut node.walk()) {
            let interface = match clause.kind() {
                "superclass" => false,
                "super_interfaces" | "extends_interfaces" => true,
                _ => continue,
            };
            let Some(list) = (if interface {
                clause
                    .named_children(&mut clause.walk())
                    .find(|c| c.kind() == "type_list")
            } else {
                Some(clause)
            }) else {
                continue;
            };
            for ty in list
                .named_children(&mut list.walk())
                .filter(|n| !n.is_extra())
            {
                let parent = self.ty(ty);
                if parent.is_empty() {
                    continue;
                }
                if !interface {
                    self.superclass = parent.clone();
                }
                self.links.push(Link::JavaParent {
                    blob: self.id,
                    child: self.owner.clone(),
                    parent,
                    interface,
                });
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
        let parameter_count = self.parameters.len();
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
                    std::mem::take(&mut self.superclass),
                    std::mem::take(&mut self.parameters),
                ));
                self.bind_parameters(n, true);
                self.parents(n);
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
                    std::mem::take(&mut self.superclass),
                    std::mem::take(&mut self.parameters),
                ));
            }
            "method_declaration" | "annotation_type_element_declaration" | "enum_constant" => {
                if let Some(name) = name {
                    if n.kind() == "method_declaration" {
                        self.bind_parameters(n, false);
                        let result = field("type")
                            .filter(|t| {
                                matches!(
                                    t.kind(),
                                    "type_identifier" | "generic_type" | "scoped_type_identifier"
                                )
                            })
                            .map(|t| self.ty(t))
                            .unwrap_or_default();
                        self.returns(name, result);
                    }
                    self.member(name, &self.owner.clone(), true);
                }
            }
            "constructor_declaration" | "compact_constructor_declaration" => {
                self.bind_parameters(n, false);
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
                        self.returns(id, ty.clone());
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
                    let owner = self.call_owner(n, name);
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
        if let Some((owner, fields, superclass, parameters)) = restore {
            self.parameters = parameters;
            self.superclass = superclass;
            self.owner = owner;
            self.fields = fields;
        }
        self.parameters.truncate(parameter_count);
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
        let owner = erased(owner);
        if !owner.is_empty() {
            let name = short(owner);
            self.emit(node, &join(name, name), def);
            if owner.contains('.') {
                self.emit(node, &join(owner, name), def);
            }
        }
    }
}
