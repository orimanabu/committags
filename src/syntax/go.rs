//! Go names are relative to the declaring package or an explicit import path.
use crate::{
    deferred::Sites,
    modules::Link,
    parser::Tags,
    type_resolution::{
        INTERNAL, MAX_STEPS, Returns, base, explicit_args, member, named_type, result_type,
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
            returns: Returns::default(),
            sites: Sites::default(),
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
        for child in root.named_children(&mut root.walk()) {
            if matches!(child.kind(), "function_declaration" | "method_declaration") {
                visitor.signature(child);
            }
        }
        visitor.walk(root, 0)?;
        visitor.sites.store('G', id, &visitor.returns, links);
        Ok(())
    }
}

struct Visitor<'a, 't> {
    returns: Returns,
    sites: Sites,
    compressed: bool,
    source: &'a [u8],
    tags: &'t mut Tags,
    id: i64,
    imports: HashMap<&'a str, &'a str>,
    // The innermost binding wins, even if its type is unknown.
    bindings: Vec<(&'a str, Option<String>)>,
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
        self.bindings
            .iter()
            .rev()
            .find(|(n, _)| *n == name)
            .map(|(_, t)| t)
    }
    fn ty(&self, n: Node) -> Option<String> {
        named_type(n, &[], 0, &|n| self.path(n))
    }
    fn signature(&mut self, n: Node) -> Option<()> {
        let name = self.text(n.child_by_field_name("name")?);
        let owner = match n.child_by_field_name("receiver") {
            Some(r) => self.ty(r.named_child(0)?.child_by_field_name("type")?)?,
            None => String::new(),
        };
        let key = if owner.is_empty() {
            name.into()
        } else {
            format!("{}.{name}", base(&owner))
        };
        let result = n.child_by_field_name("result").and_then(|mut ty| {
            if ty.kind() == "parameter_list" {
                if ty.named_child_count() != 1 {
                    return None;
                }
                let decl = ty.named_child(0)?;
                if decl
                    .children_by_field_name("name", &mut decl.walk())
                    .count()
                    > 1
                {
                    return None;
                }
                ty = decl.child_by_field_name("type")?;
            }
            result_type(n, ty, &owner, |t| self.path(t))
        });
        self.returns.insert(key, result);
        Some(())
    }
    fn path(&self, n: Node) -> Option<String> {
        match n.kind() {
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
    fn infer(&self, n: Node, depth: usize) -> Option<String> {
        let mut n = unwrapped(n);
        if n.kind() == "unary_expression" && self.text(n.child_by_field_name("operator")?) == "&" {
            n = unwrapped(n.child_by_field_name("operand")?);
        }
        match n.kind() {
            "composite_literal" => self.ty(n.child_by_field_name("type")?),
            "call_expression"
                if self.text(n.child_by_field_name("function")?) == "new"
                    && self.local("new").is_none() =>
            {
                self.ty(n.child_by_field_name("arguments")?.named_child(0)?)
            }
            "call_expression" if depth < MAX_STEPS => {
                let f = unwrapped(n.child_by_field_name("function")?);
                match f.kind() {
                    "identifier" if self.local(self.text(f)).is_none() => self.returns.call(
                        "",
                        ".",
                        self.text(f),
                        &explicit_args(n, |t| self.path(t)),
                    ),
                    "index_expression" => {
                        let name = f.child_by_field_name("operand")?;
                        if name.kind() != "identifier" || self.local(self.text(name)).is_some() {
                            return None;
                        }
                        let arg = self.ty(f.child_by_field_name("index")?)?;
                        self.returns.call("", ".", self.text(name), &[arg])
                    }
                    "selector_expression" => {
                        let owner = self.infer(f.child_by_field_name("operand")?, depth + 1)?;
                        let method = self.text(f.child_by_field_name("field")?);
                        self.returns.call(&owner, ".", method, &[])
                    }
                    _ => None,
                }
            }
            "identifier" => self.local(self.text(n))?.clone(),
            _ => None,
        }
    }
    fn target(&self, operand: Node, method: &str) -> Option<String> {
        let value = unwrapped(operand);
        let owner = match value.kind() {
            "identifier" => {
                let s = self.text(value);
                if let Some(binding) = self.local(s) {
                    binding.clone()?
                } else if let Some(path) = self.imports.get(s) {
                    return Some(format!("{path}{GO}{method}"));
                } else if s.starts_with(char::is_uppercase) {
                    s.into()
                } else {
                    return None;
                }
            }
            "selector_expression" => self.ty(value)?,
            _ => self.infer(value, 0)?,
        };
        Some(member(&owner, ".", method))
    }
    fn bind(&mut self, n: Node) {
        let field = |k| n.child_by_field_name(k);
        let ty = field("type").and_then(|t| self.ty(t));
        let values = field("right").or_else(|| field("value"));
        let names: Vec<_> = if let Some(left) = field("left") {
            left.named_children(&mut left.walk()).collect()
        } else {
            n.children_by_field_name("name", &mut n.walk()).collect()
        };
        let bindings: Vec<_> = names
            .iter()
            .enumerate()
            .filter(|(_, name)| name.kind() == "identifier")
            .map(|(i, name)| {
                let value = values
                    .filter(|v| v.named_child_count() == names.len())
                    .and_then(|v| v.named_child(i as u32));
                let inferred = if field("type").is_some() {
                    ty.clone()
                } else {
                    value.and_then(|v| self.infer(v, 0))
                };
                (self.text(*name), inferred)
            })
            .collect();
        self.bindings.extend(bindings);
    }
    fn walk(&mut self, node: Node, depth: usize) -> Result<()> {
        // Bound recursive traversal of deeply nested or malformed source.
        if depth >= 160 {
            return Ok(());
        }
        let field = |name| node.child_by_field_name(name);
        let kind = node.kind();
        let mark = self.bindings.len();
        match kind {
            "import_spec" => {
                if let Some(path) = field("path") {
                    let path = self.text(path).trim_matches(['"', '`']);
                    let alias = field("name")
                        .map(|n| self.text(n))
                        .or_else(|| path.rsplit('/').next());
                    if let Some(alias) = alias
                        && !matches!(alias, "_" | ".")
                        && !path.contains(GO)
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
                let target = self.ty(if parent.kind() == "qualified_type" {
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
                            self.target(value, s)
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
            "range_clause" if self.text(node).contains(":=") => self.bind(node),
            "block"
            | "function_declaration"
            | "method_declaration"
            | "func_literal"
            | "function_type"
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
