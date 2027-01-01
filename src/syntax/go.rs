//! Go names are relative to the declaring package or an explicit import path.
use super::bindings::visible;
use crate::{
    deferred::Sites,
    modules::Link,
    parser::Tags,
    type_resolution::{
        Aliases, INTERNAL, MAX_STEPS, Returns, arguments, base, defer, explicit_args, member,
        named_type, result_type,
    },
};
use anyhow::{Context, Result};
use std::collections::HashMap;
use tree_sitter::{Node, Parser};

// Separate qualified Go postings from ordinary tags and Rust paths.
pub const GO: char = '\x1d';
// Interface declarations participate in qualified searches only.
pub const INTERFACE: char = '\x1c';

// Keep the simple name first so SQLite can serve both exact and range lookups.
pub fn key(local: &str, import: Option<&str>) -> String {
    let (owner, name) = local.rsplit_once('.').unwrap_or(("", local));
    let mut key = format!("{name}{GO}{owner}");
    if let Some(path) = import {
        key.push(GO);
        key.push_str(path);
    }
    key
}

// These operations cannot collide with Go identifiers. Unlike indexing,
// comma-ok requires a map, while channel ranges yield a single value.
pub const TYPE_MARKER: &str = "!";
pub const INDEX: &str = "!index";
pub const MAP_VALUE: &str = "!value";
pub const RANGE_FIRST: &str = "!first";
pub const RECEIVE: &str = "!recv";
pub const CONTAINER: &str = "!container";

pub fn project(ty: &str, op: &str) -> Option<String> {
    let (arity, index) = match (base(ty), op) {
        ("!chan", RECEIVE | RANGE_FIRST) | ("!seq", INDEX) => (1, 0),
        ("!map", RANGE_FIRST) => (2, 0),
        ("!map", INDEX | MAP_VALUE) => (2, 1),
        _ => return None,
    };
    crate::type_resolution::project_argument(ty, arity, index)
}

pub fn manifest(source: &[u8], blob: i64, links: &mut Vec<Link>) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    for line in text.trim_start_matches('\u{feff}').lines() {
        let mut words = line.split_whitespace();
        if words.next() == Some("module")
            && let Some(path) = words.next()
        {
            links.push(Link::Go {
                blob,
                name: path.trim_matches(['"', '`']).to_owned(),
                module: true,
            });
            break;
        }
    }
}

pub struct Extractor(Parser);
impl Extractor {
    pub fn new() -> Result<Self> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_go::LANGUAGE.into())?;
        Ok(Self(parser))
    }

    pub fn collect(
        &mut self,
        bytes: &[u8],
        id: i64,
        tags: &mut Tags,
        links: &mut Vec<Link>,
        compressed: bool,
    ) -> Result<()> {
        let tree = self.0.parse(bytes, None).context("Go parse cancelled")?;
        let root = tree.root_node();
        let mut visitor = Visitor {
            compressed,
            source: bytes,
            tags,
            id,
            imports: HashMap::new(),
            bindings: Vec::new(),
            aliases: Aliases::default(),
            returns: Returns::default(),
            sites: Sites::default(),
            members: HashMap::new(),
        };
        let package = root
            .named_children(&mut root.walk())
            .find(|n| n.kind() == "package_clause")
            .and_then(|n| {
                n.named_children(&mut n.walk())
                    .find(|p| p.kind() == "package_identifier")
            });
        links.push(Link::Go {
            blob: id,
            name: package
                .map(|pkg| visitor.text(pkg))
                .unwrap_or_default()
                .into(),
            module: false,
        });
        for child in root.named_children(&mut root.walk()) {
            if child.kind() == "import_declaration" {
                visitor.walk(child, 0)?;
            }
        }
        // Collect package aliases before signatures, including forward references.
        for decl in root
            .named_children(&mut root.walk())
            .filter(|n| n.kind() == "type_declaration")
        {
            for spec in decl
                .named_children(&mut decl.walk())
                .filter(|n| n.kind() == "type_alias")
            {
                visitor.alias(spec);
            }
        }
        let mut type_names = Vec::new();
        for child in root.named_children(&mut root.walk()) {
            if matches!(child.kind(), "function_declaration" | "method_declaration") {
                visitor.signature(child, None);
            } else if child.kind() == "type_declaration" {
                for spec in child
                    .named_children(&mut child.walk())
                    .filter(|n| n.kind() == "type_spec")
                {
                    if let Some(name) = spec.child_by_field_name("name") {
                        type_names.push(visitor.text(name));
                    }
                    visitor.structure(spec);
                }
            }
        }
        visitor.walk(root, 0)?;
        // Go types and functions share a namespace. Publish type markers only
        // after local inference so they cannot be mistaken for return types.
        for name in type_names {
            visitor
                .returns
                .insert(name.into(), Some(TYPE_MARKER.into()));
        }
        for (key, data) in visitor.members {
            links.push(Link::Deferred {
                blob: id,
                key,
                data,
            });
        }
        visitor.sites.store('G', id, &visitor.returns, links);
        Ok(())
    }
}

struct Visitor<'a, 't> {
    aliases: Aliases,
    returns: Returns,
    sites: Sites,
    members: HashMap<String, Vec<u8>>,
    compressed: bool,
    source: &'a [u8],
    tags: &'t mut Tags,
    id: i64,
    imports: HashMap<&'a str, &'a str>,
    // The innermost binding wins, even if its type is unknown.
    bindings: Vec<(&'a str, Option<String>)>,
}

// Arity prevents a multi-result declaration from matching a single-value call.
fn slot(name: &str, arity: usize, index: usize) -> String {
    if arity == 1 {
        name.into()
    } else {
        format!("{name}#{arity}:{index}")
    }
}

fn result_slots(result: Node) -> Option<Vec<Node>> {
    let mut slots = vec![];
    if result.kind() == "parameter_list" {
        for decl in result
            .named_children(&mut result.walk())
            .filter(|n| !n.is_extra())
        {
            let arity = decl
                .children_by_field_name("name", &mut decl.walk())
                .count()
                .max(1);
            slots.extend(std::iter::repeat_n(
                decl.child_by_field_name("type")?,
                arity,
            ));
        }
    } else {
        slots.push(result)
    }
    Some(slots)
}

pub const CALL: &str = "!call";

pub fn invoke(owner: &str, op: &str) -> Option<String> {
    let results = arguments(owner);
    let index = if op == CALL {
        0
    } else {
        op.split_once(':')?.1.parse::<usize>().ok()?
    };
    if op != slot(CALL, results.len(), index) {
        return None;
    }
    results
        .get(index)
        .filter(|r| **r != "?")
        .map(|r| r.to_string())
}

fn unwrapped(mut n: Node) -> Node {
    while matches!(
        n.kind(),
        "parenthesized_expression" | "parenthesized_type" | "pointer_type"
    ) {
        let Some(inner) = n.named_child(0) else { break };
        n = inner;
    }
    n
}

impl<'a> Visitor<'a, '_> {
    fn text(&self, n: Node) -> &'a str {
        std::str::from_utf8(&self.source[n.byte_range()]).unwrap_or("")
    }
    fn emit(&mut self, n: Node, def: bool, key: String) -> Result<()> {
        if !key.is_empty() && !key.contains('\0') {
            self.tags
                .entry((key, def, self.id))
                .or_default()
                .push(u32::try_from(n.start_position().row + 1)?);
        }
        Ok(())
    }
    fn tag(&mut self, node: Node, def: bool, target: Option<&str>) -> Result<()> {
        if let Some(t) = target.filter(|t| t.starts_with(INTERNAL)) {
            self.sites
                .record(t, u32::try_from(node.start_position().row + 1)?);
            return self.emit(node, def, self.text(node).into());
        }
        if self.compressed || target.is_none() {
            self.emit(node, def, self.text(node).into())?;
        }
        if let Some(target) = target {
            let (import, local) = target
                .split_once(GO)
                .map_or((None, target), |(p, l)| (Some(p), l));
            self.emit(node, def, key(local, import))?;
        }
        Ok(())
    }
    fn local(&self, name: &str) -> Option<&Option<String>> {
        visible(&self.bindings, name)
    }
    fn ty(&self, n: Node) -> Option<String> {
        self.aliases.expand(named_type(n, &[], 0, &|node| {
            let name = self.path(node)?;
            if self.aliases.contains(&name) && self.local(&name).is_some() {
                return None;
            }
            Some(name)
        })?)
    }

    fn alias(&mut self, spec: Node) -> Option<()> {
        let name = self.text(spec.child_by_field_name("name")?);
        let rhs = spec.child_by_field_name("type")?;
        let mut params = Vec::new();
        if let Some(list) = spec.child_by_field_name("type_parameters") {
            for param in list.named_children(&mut list.walk()) {
                for id in param.children_by_field_name("name", &mut param.walk()) {
                    params.push(self.text(id));
                }
            }
        }
        let template = named_type(rhs, &params, 0, &|n| self.path(n));
        self.aliases.insert(name.into(), params.len(), template);
        Some(())
    }

    fn result(&self, decl: Node, ty: Node, owner: &str) -> Option<String> {
        self.aliases
            .expand(result_type(decl, ty, owner, |t| self.path(t))?)
    }
    fn metadata(&mut self, key: String, value: &str) {
        let buf = self.members.entry(key).or_default();
        buf.extend(value.as_bytes());
        buf.push(0);
    }

    fn structure(&mut self, spec: Node) -> Option<()> {
        let name = self.text(spec.child_by_field_name("name")?);
        let ty = spec.child_by_field_name("type")?;
        let list = match ty.kind() {
            "function_type" => {
                let slots = result_slots(ty.child_by_field_name("result")?)?;
                let arity = slots.len();
                for (i, result) in slots.into_iter().enumerate() {
                    let template = self.result(spec, result, "").map(|s| s.replace('^', "@"));
                    self.returns
                        .insert(format!("{name}.{}", slot(CALL, arity, i)), template);
                }
                return Some(());
            }
            "channel_type" | "map_type" | "array_type" | "slice_type" => {
                let template = self.result(spec, ty, "")?.replace('^', "@");
                self.returns
                    .insert(format!("{name}.{CONTAINER}"), Some(template));
                return Some(());
            }
            "interface_type" => ty,
            "struct_type" => ty
                .named_children(&mut ty.walk())
                .find(|n| n.kind() == "field_declaration_list")?,
            _ => return None,
        };
        let embeds = list.named_children(&mut list.walk()).any(|item| {
            item.kind() == "field_declaration" && item.child_by_field_name("name").is_none()
        });
        for item in list.named_children(&mut list.walk()) {
            if item.kind() == "method_elem" {
                self.signature(item, Some(name));
                continue;
            }
            let field = match item.kind() {
                "field_declaration" => item.child_by_field_name("type"),
                "type_elem" if item.named_child_count() == 1 => item.named_child(0),
                _ => None,
            };
            let Some(field) = field else { continue };
            let mut fields: Vec<_> = item
                .children_by_field_name("name", &mut item.walk())
                .map(|n| self.text(n))
                .collect();
            let target = self.result(spec, field, "").map(|s| s.replace('^', "@"));
            if fields.is_empty()
                && let Some(parent) = &target
            {
                let parent = base(parent);
                self.metadata(format!("E+{name}"), parent);
                self.metadata(format!("e+{}", parent.rsplit(GO).next()?), name);
                if item.kind() == "type_elem" {
                    continue;
                }
                // An embedded alias promotes the underlying methods but
                // retains its declared name for explicit field selection.
                let spelling = self.text(field.child_by_field_name("type").unwrap_or(field));
                fields.push(if self.aliases.contains(spelling) {
                    spelling
                } else {
                    parent.rsplit(GO).next()?
                });
            }
            for field in fields {
                if embeds {
                    self.metadata(format!("M+{field}"), &format!("!{name}"));
                }
                self.returns
                    .insert(format!("{name}.%{field}"), target.clone());
            }
        }
        Some(())
    }

    fn signature(&mut self, n: Node, interface: Option<&str>) -> Option<()> {
        let name = self.text(n.child_by_field_name("name")?);
        let owner = match n.child_by_field_name("receiver") {
            Some(r) => self.ty(r.named_child(0)?.child_by_field_name("type")?)?,
            None => interface.unwrap_or_default().into(),
        };
        let key = if owner.is_empty() {
            name.to_owned()
        } else {
            self.metadata(format!("M+{name}"), base(&owner));
            format!("{}.{name}", base(&owner))
        };
        let Some(result) = n.child_by_field_name("result") else {
            self.returns.insert(key, None);
            return Some(());
        };
        let slots = result_slots(result)?;
        let arity = slots.len();
        for (index, ty) in slots.into_iter().enumerate() {
            let result = self.result(n, ty, &owner);
            self.returns.insert(slot(&key, arity, index), result);
        }
        Some(())
    }
    fn path(&self, n: Node) -> Option<String> {
        match n.kind() {
            "function_type" => {
                // Keep the result tuple, including unknown slots, for one anonymous call.
                let slots = result_slots(n.child_by_field_name("result")?)?;
                let results = slots
                    .into_iter()
                    .map(|ty| {
                        named_type(ty, &[], 0, &|t| {
                            if t.kind() == "function_type" {
                                None
                            } else {
                                self.path(t)
                            }
                        })
                        .unwrap_or_else(|| "?".into())
                    })
                    .collect::<Vec<_>>();
                Some(format!("!fn<{}>", results.join(",")))
            }
            "channel_type" => {
                let send_only = n
                    .children(&mut n.walk())
                    .filter(|c| !c.is_extra())
                    .take(2)
                    .map(|c| c.kind())
                    .eq(["chan", "<-"]);
                (!send_only).then(|| "!chan".into())
            }
            "map_type" => Some("!map".into()),
            "array_type" | "slice_type" | "implicit_length_array_type" => Some("!seq".into()),
            "type_identifier" | "identifier" => Some(self.text(n).into()),
            "qualified_type" | "selector_expression" => {
                let alias = n
                    .child_by_field_name("package")
                    .or_else(|| n.child_by_field_name("operand"))?;
                let name = n
                    .child_by_field_name("name")
                    .or_else(|| n.child_by_field_name("field"))?;
                if self.local(self.text(alias)).is_some() {
                    return None;
                }
                let path = self.imports.get(self.text(alias))?;
                Some(format!("{path}{GO}{}", self.text(name)))
            }
            _ => None,
        }
    }
    // Dot imports require the declaration snapshot even for a local call.
    fn call(&self, owner: &str, name: &str, args: &[String]) -> Option<String> {
        if self.members.contains_key("D+") {
            defer(owner, name, args)
        } else {
            self.returns.call(owner, ".", name, args)
        }
    }
    fn element(&self, owner: &str, op: &str) -> Option<String> {
        if matches!(base(owner), "!map" | "!seq" | "!chan") {
            project(owner, op)
        } else {
            defer(owner, op, &[])
        }
    }

    fn infer(&self, n: Node, depth: usize) -> Option<String> {
        self.infer_slot(n, depth, 1, 0)
    }
    fn infer_slot(&self, n: Node, depth: usize, arity: usize, index: usize) -> Option<String> {
        let n = unwrapped(n);
        match n.kind() {
            // Pointer types already use the pointee as their receiver.
            "unary_expression"
                if arity == 1
                    && depth < MAX_STEPS
                    && matches!(self.text(n.child_by_field_name("operator")?), "&" | "*") =>
            {
                self.infer(n.child_by_field_name("operand")?, depth + 1)
            }
            "type_conversion_expression" if arity == 1 => self.ty(n.child_by_field_name("type")?),
            "composite_literal" => self.ty(n.child_by_field_name("type")?),
            "call_expression"
                if arity == 1
                    && self.text(n.child_by_field_name("function")?) == "new"
                    && self.local("new").is_none() =>
            {
                self.ty(n.child_by_field_name("arguments")?.named_child(0)?)
            }
            "call_expression"
                if arity == 1
                    && self.text(n.child_by_field_name("function")?) == "make"
                    && self.local("make").is_none() =>
            {
                self.ty(n.child_by_field_name("arguments")?.named_child(0)?)
            }
            "unary_expression"
                if depth < MAX_STEPS
                    && index == 0
                    && arity <= 2
                    && self.text(n.child_by_field_name("operator")?) == "<-" =>
            {
                let owner = self.infer(n.child_by_field_name("operand")?, depth + 1)?;
                self.element(&owner, RECEIVE)
            }
            "index_expression" if depth < MAX_STEPS => {
                let op = match (arity, index) {
                    (1, 0) => INDEX,
                    (2, 0) => MAP_VALUE,
                    _ => return None,
                };
                let owner = self.infer(n.child_by_field_name("operand")?, depth + 1)?;
                self.element(&owner, op)
            }
            "slice_expression" if depth < MAX_STEPS => {
                self.infer(n.child_by_field_name("operand")?, depth + 1)
            }
            "call_expression" if depth < MAX_STEPS => {
                let f = unwrapped(n.child_by_field_name("function")?);
                // Only single-argument calls can also be named conversions.
                let package_call = |name: &str| {
                    let args = self.aliases.expand_args(explicit_args(n, |t| self.path(t)));
                    let key = slot(name, arity, index);
                    if self.returns.declares(&key) {
                        return self.call("", &key, &args);
                    }
                    let arguments = n.child_by_field_name("arguments")?;
                    if arity == 1
                        && args.is_empty()
                        && arguments
                            .named_children(&mut arguments.walk())
                            .filter(|a| !a.is_extra())
                            .count()
                            == 1
                    {
                        defer("", &format!("{key}{TYPE_MARKER}"), &[])
                    } else {
                        defer("", &key, &args)
                    }
                };
                match f.kind() {
                    "identifier" if self.local(self.text(f)).is_none() => {
                        package_call(self.text(f))
                    }
                    "identifier" | "call_expression" => {
                        let owner = self.infer(f, depth + 1)?;
                        let op = slot(CALL, arity, index);
                        if base(&owner) == "!fn" {
                            invoke(&owner, &op)
                        } else {
                            self.call(&owner, &op, &[])
                        }
                    }
                    "index_expression" => {
                        let name = f.child_by_field_name("operand")?;
                        let arg = self.ty(f.child_by_field_name("index")?)?;
                        if name.kind() == "selector_expression" {
                            return defer("", &slot(&self.path(name)?, arity, index), &[arg]);
                        }
                        if name.kind() != "identifier" || self.local(self.text(name)).is_some() {
                            return None;
                        }
                        self.call("", &slot(self.text(name), arity, index), &[arg])
                    }
                    "selector_expression" => {
                        if let Some(path) = self.path(f) {
                            return package_call(&path);
                        }
                        let method = slot(self.text(f.child_by_field_name("field")?), arity, index);
                        let owner = self.infer(f.child_by_field_name("operand")?, depth + 1)?;
                        self.call(&owner, &method, &[])
                    }
                    _ => None,
                }
            }
            "selector_expression" if depth < MAX_STEPS => {
                if let Some(path) = self.path(n) {
                    let (pkg, name) = path.split_once(GO)?;
                    return name
                        .starts_with(char::is_uppercase)
                        .then(|| defer("", &format!("{pkg}{GO}!var:{name}"), &[]))?;
                }
                let owner = self.infer(n.child_by_field_name("operand")?, depth + 1)?;
                let field = self.text(n.child_by_field_name("field")?);
                self.returns.call(&owner, ".", &format!("%{field}"), &[])
            }
            "identifier" => {
                let name = self.text(n);
                match self.local(name) {
                    Some(binding) => binding.clone(),
                    None if self.imports.contains_key(name)
                        || matches!(name, "_" | "nil" | "true" | "false") =>
                    {
                        None
                    }
                    None => defer("", &format!("!var:{name}"), &[]),
                }
            }
            _ => None,
        }
    }
    fn target(&mut self, operand: Node, method: &str, line: u32) -> Option<String> {
        let value = unwrapped(operand);
        let owner = match value.kind() {
            "identifier" => {
                let s = self.text(value);
                if let Some(binding) = self.local(s) {
                    binding.clone()?
                } else if let Some(path) = self.imports.get(s) {
                    return Some(format!("{path}{GO}{method}"));
                } else if s.starts_with(char::is_uppercase) {
                    // Exported variables and type method expressions share syntax.
                    if let Some(owner) = self.infer(value, 0) {
                        self.sites.record(&member(&owner, ".", method), line);
                    }
                    s.into()
                } else {
                    self.infer(value, 0)?
                }
            }
            "selector_expression" => {
                // pkg.Name.Method can also be a method expression on a type.
                let inferred = self.infer(value, 0)?;
                if let Some(path) = self.path(value) {
                    self.sites.record(&member(&inferred, ".", method), line);
                    path
                } else {
                    inferred
                }
            }
            _ => self.infer(value, 0)?,
        };
        // Bare receivers in dot-importing files need the snapshot to identify their package.
        if self.members.contains_key("D+")
            && owner.starts_with(char::is_uppercase)
            && !base(&owner).contains(GO)
        {
            return defer(&owner, method, &[]);
        }
        Some(member(&owner, ".", method))
    }
    fn bind(&mut self, n: Node) {
        let field = |k| n.child_by_field_name(k);
        let ty = field("type").and_then(|t| self.ty(t));
        let values = field("right").or_else(|| field("value"));
        let names: Vec<_> = if let Some(left) = field("left") {
            left.named_children(&mut left.walk())
                .filter(|n| !n.is_extra())
                .collect()
        } else {
            n.children_by_field_name("name", &mut n.walk()).collect()
        };
        let range = n.kind() == "range_clause";
        let collection = if range {
            values.and_then(|v| self.infer(v, 0))
        } else {
            None
        };
        let rhs: Vec<_> = if n.kind() == "receive_statement" {
            values.into_iter().collect()
        } else {
            values
                .map(|v| {
                    v.named_children(&mut v.walk())
                        .filter(|n| !n.is_extra())
                        .collect()
                })
                .unwrap_or_default()
        };
        let bindings: Vec<_> = names
            .iter()
            .enumerate()
            .filter(|(_, name)| name.kind() == "identifier" && self.text(**name) != "_")
            .map(|(i, name)| {
                let inferred = if range {
                    collection
                        .as_deref()
                        .and_then(|t| self.element(t, if i == 0 { RANGE_FIRST } else { INDEX }))
                } else if field("type").is_some() {
                    ty.clone()
                } else if rhs.len() == names.len() {
                    self.infer(rhs[i], 0)
                } else if let [expr] = rhs.as_slice()
                    && matches!(
                        unwrapped(*expr).kind(),
                        "call_expression" | "index_expression" | "unary_expression"
                    )
                {
                    self.infer_slot(*expr, 0, names.len(), i)
                } else {
                    None
                };
                (self.text(*name), inferred)
            })
            .collect();
        // Store package types or initializer recipes. The snapshot
        // supplies the package identity, including external test packages.
        if n.kind() == "var_spec" {
            let mut parent = n.parent();
            if parent.is_some_and(|p| p.kind() == "var_spec_list") {
                parent = parent.and_then(|p| p.parent());
            }
            if parent
                .and_then(|p| p.parent())
                .is_some_and(|p| p.kind() == "source_file")
            {
                for (name, value) in &bindings {
                    self.returns.insert(format!("!var:{name}"), value.clone());
                }
            }
        }
        self.bindings.extend(bindings);
    }
    fn walk(&mut self, node: Node, depth: usize) -> Result<()> {
        // Bound recursive traversal of deeply nested or malformed source.
        if depth >= 160 {
            return Ok(());
        }
        let field = |name| node.child_by_field_name(name);
        let kind = node.kind();
        let mut mark = self.bindings.len();
        match kind {
            "type_parameter_declaration" if !self.aliases.is_empty() => {
                for id in node.children_by_field_name("name", &mut node.walk()) {
                    let name = self.text(id);
                    if self.aliases.contains(name) {
                        self.bindings.push((name, None));
                    }
                }
            }
            "import_spec" => {
                if let Some(path) = field("path") {
                    let path = self.text(path).trim_matches(['"', '`']);
                    let alias = field("name")
                        .map(|n| self.text(n))
                        .or_else(|| path.rsplit('/').next());
                    if path.contains([GO, ';', '<', '>', ',', '@', '^', '\0']) {
                        return Ok(());
                    }
                    if alias == Some(".") {
                        self.metadata("D+".into(), path);
                    }
                    if let Some(alias) = alias
                        && !matches!(alias, "_" | ".")
                    {
                        self.imports.insert(alias, path);
                    }
                }
                return Ok(());
            }
            "method_elem" => {
                if let Some(spec) = node.parent().and_then(|n| n.parent())
                    && spec.kind() == "type_spec"
                    && let Some(owner) = spec.child_by_field_name("name")
                    && let Some(name) = field("name")
                {
                    self.emit(
                        name,
                        true,
                        format!("{INTERFACE}{}{GO}{}", self.text(name), self.text(owner)),
                    )?;
                }
            }
            "method_declaration" | "function_declaration" | "type_spec" | "type_alias" => {
                if let Some(name) = field("name") {
                    let s = self.text(name);

                    let owner = field("receiver")
                        .and_then(|r| r.named_child(0))
                        .and_then(|p| p.child_by_field_name("type"))
                        .and_then(|t| self.ty(t));
                    if let Some(owner) = owner {
                        self.tag(name, true, Some(&format!("{}.{s}", base(&owner))))?;
                    } else if node.parent().is_some_and(|p| {
                        p.kind() == "source_file"
                            || (p.kind() == "type_declaration"
                                && p.parent().is_some_and(|p| p.kind() == "source_file"))
                    }) {
                        self.tag(name, true, Some(s))?;
                    } else {
                        if matches!(kind, "type_spec" | "type_alias") && self.aliases.contains(s) {
                            // The local type outlives its own type parameters.
                            self.bindings.push((s, None));
                            mark += 1;
                        }
                        self.tag(name, true, None)?;
                    }
                }
            }
            "type_identifier" => {
                let Some(parent) = node.parent() else {
                    return Ok(());
                };
                if matches!(parent.kind(), "type_spec" | "type_alias")
                    && parent.child_by_field_name("name") == Some(node)
                {
                    return Ok(());
                }
                // Preserve the spelling of references to the alias itself.
                let target = self.path(if parent.kind() == "qualified_type" {
                    parent
                } else {
                    node
                });
                self.tag(node, false, target.as_deref())?;
                return Ok(());
            }
            "call_expression" => {
                if let Some(f) = field("function").map(unwrapped) {
                    let name = match f.kind() {
                        "identifier" => Some(f),
                        "selector_expression" => f.child_by_field_name("field"),
                        _ => None,
                    };
                    if let Some(name) = name {
                        let s = self.text(name);

                        let key = if let Some(value) = f.child_by_field_name("operand") {
                            self.target(value, s, u32::try_from(name.start_position().row + 1)?)
                        } else if self.local(s).is_none() {
                            Some(s.into())
                        } else {
                            None
                        };
                        self.tag(name, false, key.as_deref())?;
                    }
                }
            }
            _ => {}
        }
        for child in node.named_children(&mut node.walk()) {
            if child.kind() == "import_declaration" {
                continue;
            }
            if child.named_child_count() > 0 || child.kind() == "type_identifier" {
                self.walk(child, depth + 1)?;
            }
        }
        match kind {
            "parameter_declaration" | "var_spec" | "const_spec" | "short_var_declaration" => {
                self.bind(node)
            }
            "range_clause" | "receive_statement"
                if node.children(&mut node.walk()).any(|c| c.kind() == ":=") =>
            {
                self.bind(node)
            }
            "block"
            | "function_declaration"
            | "method_declaration"
            | "func_literal"
            | "function_type"
            | "type_spec"
            | "type_alias"
            | "method_elem"
            | "for_statement"
            | "if_statement"
            | "expression_switch_statement"
            | "type_switch_statement"
            | "expression_case"
            | "type_case"
            | "default_case"
            | "communication_case" => self.bindings.truncate(mark),
            _ => {}
        }
        Ok(())
    }
}
