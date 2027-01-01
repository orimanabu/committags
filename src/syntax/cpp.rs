//! File-local C++ scopes. Never depend on the checkout or include search path.
use super::bindings::visible;
use crate::cpp_search::Index;
use anyhow::Result;
use tree_sitter::Node;

// Prefer C for ambiguous headers. Do not switch on C++ compatibility guards.
pub(super) fn header(source: &[u8], probe: &mut Option<tree_sitter::Parser>) -> Result<bool> {
    let mut possible = false;
    if source.split(|b| *b == b'\n').any(|line| {
        let line = line.trim_ascii_start();
        possible |= line.starts_with(b"struct ") || line.starts_with(b"typedef struct ");
        [
            b"class ".as_slice(),
            b"enum class ",
            b"enum struct ",
            b"virtual ",
            b"namespace ",
            b"namespace{",
            b"inline namespace ",
            b"template<",
            b"template <",
            b"public:",
            b"private:",
            b"protected:",
            b"using ",
        ]
        .iter()
        .any(|s| line.starts_with(s))
            || line.strip_prefix(b"typedef ").is_some_and(|rest| {
                rest.first().is_some_and(u8::is_ascii_uppercase) && rest.contains(&b'*')
            })
    }) {
        return Ok(true);
    }
    if !possible || !source.contains(&b'(') || !source.contains(&b'{') {
        return Ok(false);
    }
    let parser = probe.get_or_insert_with(tree_sitter::Parser::new);
    if parser.language().is_none() {
        parser.set_language(&tree_sitter_cpp::LANGUAGE.into())?;
    }
    Ok(parser
        .parse(source, None)
        .is_some_and(|tree| has_method(tree.root_node(), 0)))
}

// A C function pointer has a parenthesized declarator, not a method name.
fn has_method(n: Node, depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    if n.kind() == "field_declaration_list" {
        return n.named_children(&mut n.walk()).any(|child| {
            child.kind() == "function_definition"
                || (child.kind() == "field_declaration"
                    && child
                        .children_by_field_name("declarator", &mut child.walk())
                        .any(|d| {
                            d.kind() == "function_declarator"
                                && d.child_by_field_name("declarator")
                                    .is_some_and(|name| name.kind() == "field_identifier")
                        }))
        });
    }
    n.named_children(&mut n.walk())
        .any(|c| c.named_child_count() > 0 && has_method(c, depth + 1))
}

// A leading annotation before a qualified return type can make the parser
// close the class early. Preserve byte offsets for the qualified-name pass.
pub(super) fn mask_annotations(source: &[u8]) -> Option<Vec<u8>> {
    const TOKEN: &[u8] = b"ABSL_MUST_USE_RESULT";
    let mut masked = None;
    let mut offset = 0;
    for line in source.split_inclusive(|&b| b == b'\n') {
        let trimmed = line.trim_ascii_start();
        if trimmed
            .strip_prefix(TOKEN)
            .is_some_and(|tail| tail.first().is_some_and(u8::is_ascii_whitespace))
        {
            let start = offset + line.len() - trimmed.len();
            masked.get_or_insert_with(|| source.to_vec())[start..start + TOKEN.len()].fill(b' ');
        }
        offset += line.len();
    }
    masked
}

pub(super) fn collect(
    root: Node,
    source: &[u8],
    index: &mut Index,
    add: Option<impl FnMut(&str, bool, usize) -> Result<()>>,
) -> Result<()> {
    Visitor {
        source,
        index,
        aliases: vec![],
        add,
        locals: Vec::new(),
    }
    .walk(root, "", "", 0)
}

struct Visitor<'a, 'b, F> {
    index: &'b mut Index,
    aliases: Vec<(&'a str, String)>,
    source: &'a [u8],
    add: Option<F>,
    locals: Vec<(&'a str, Option<String>)>,
}

fn qualify(scope: &str, name: &str) -> String {
    if scope.is_empty() || name.starts_with("::") {
        name.trim_start_matches("::").to_owned()
    } else {
        format!("{scope}::{name}")
    }
}

impl<'a, F: FnMut(&str, bool, usize) -> Result<()>> Visitor<'a, '_, F> {
    fn text(&self, n: Node) -> &'a str {
        std::str::from_utf8(&self.source[n.byte_range()]).unwrap_or("")
    }

    // Discard template arguments but retain the terminal identifier's line.
    fn path<'t>(&self, n: Node<'t>, depth: u8) -> Option<(String, Node<'t>)> {
        if depth > 32 {
            return None;
        }
        let field = |k| n.child_by_field_name(k);
        match n.kind() {
            "identifier"
            | "namespace_identifier"
            | "type_identifier"
            | "field_identifier"
            | "destructor_name"
            | "operator_name" => Some((self.text(n).to_owned(), n)),
            "qualified_identifier" => {
                let (name, leaf) = self.path(field("name")?, depth + 1)?;
                let scope = match field("scope") {
                    Some(s) => self.path(s, depth + 1)?.0,
                    None => String::new(),
                };
                Some((format!("{scope}::{name}"), leaf))
            }
            "nested_namespace_specifier" => {
                let mut cursor = n.walk();
                let mut parts = n.named_children(&mut cursor).filter(|p| !p.is_extra());
                let (prefix, _) = self.path(parts.next()?, depth + 1)?;
                let (name, leaf) = self.path(parts.next()?, depth + 1)?;
                Some((format!("{prefix}::{name}"), leaf))
            }
            "template_type" | "template_function" | "template_method" => {
                self.path(field("name")?, depth + 1)
            }
            "reference_declarator" | "parenthesized_declarator" => {
                self.path(n.named_child(0)?, depth + 1)
            }
            "struct_specifier" | "class_specifier" => self.path(field("name")?, depth + 1),
            _ => self.path(field("declarator")?, depth + 1),
        }
    }

    fn record(&mut self, key: &str, def: bool, line: usize) -> Result<()> {
        if key.contains('\0') {
            return Ok(());
        }
        if let Some(add) = &mut self.add {
            add(key, def, line)
        } else {
            self.index.record(key, def, line)
        }
    }

    fn ty(&self, n: Node) -> Option<String> {
        let n = if n.kind() == "type_descriptor" {
            n.child_by_field_name("type")?
        } else {
            n
        };
        let (name, _) = self.path(n, 0)?;
        if name.starts_with("::") {
            return Some(name);
        }
        let name = name.as_str();
        Some(
            visible(&self.aliases, name)
                .cloned()
                .unwrap_or_else(|| name.to_owned()),
        )
    }

    fn template_arg(&self, n: Node) -> Option<String> {
        let template = n.child_by_field_name("name")?;
        self.ty(template.child_by_field_name("arguments")?.named_child(0)?)
    }

    fn binding(&self, n: Node) -> Option<String> {
        let name = self.ty(n)?;
        if matches!(name.as_str(), "std::unique_ptr" | "std::shared_ptr") {
            return Some(format!("->{}", self.template_arg(n)?));
        }
        Some(name)
    }

    fn field_type(&mut self, owner: &str, name: Node, ty: &str) {
        // The marker distinguishes pointee calls from operations on the wrapper.
        let (marker, ty) = ty.strip_prefix("->").map_or(("", ty), |inner| (">", inner));
        self.index
            .edge(&format!("{owner}.{marker}{}", self.text(name)), ty);
    }

    fn inferred(&self, n: Node) -> Option<String> {
        self.infer_step(n, 2)
    }

    fn infer_step(&self, n: Node, remaining: u8) -> Option<String> {
        if remaining == 0 {
            return None;
        }
        match n.kind() {
            "compound_literal_expression" => self.binding(n.child_by_field_name("type")?),
            "call_expression" => {
                let f = n.child_by_field_name("function")?;
                if f.kind() == "field_expression" {
                    let obj = f.child_by_field_name("argument")?;
                    let nested;
                    let ty = match obj.kind() {
                        "identifier" => visible(&self.locals, self.text(obj))?.as_deref()?,
                        "call_expression" => {
                            nested = self.infer_step(obj, remaining - 1)?;
                            nested.as_str()
                        }
                        _ => return None,
                    };
                    let (method, _) = self.path(f.child_by_field_name("field")?, 0)?;
                    let op = self.text(f.child_by_field_name("operator")?);
                    if ty.ends_with("()") {
                        // Keep the operator so a smart pointer's own methods
                        // cannot be attributed to its pointee during lookup.
                        return (!ty.contains("().") && !ty.contains("()->"))
                            .then(|| format!("{ty}{op}{method}()"));
                    }
                    let ty = if let Some(inner) = ty.strip_prefix("->") {
                        if op != "->" {
                            return None;
                        }
                        inner
                    } else {
                        ty
                    };
                    return Some(format!("{ty}::{method}()"));
                }
                let (name, _) = self.path(f, 0)?;
                if matches!(name.as_str(), "std::make_unique" | "std::make_shared") {
                    return Some(format!("->{}", self.template_arg(f)?));
                }
                if visible(&self.locals, &name).is_some() {
                    return None;
                }
                Some(format!("{name}()"))
            }
            _ => None,
        }
    }

    fn function(mut d: Node) -> bool {
        while matches!(d.kind(), "pointer_declarator" | "reference_declarator") {
            let Some(inner) = d
                .child_by_field_name("declarator")
                .or_else(|| d.named_child(0))
            else {
                return false;
            };
            d = inner;
        }
        d.kind() == "function_declarator"
    }

    fn returns(&mut self, d: Node, scope: &str, ty: Option<Node>) {
        if Self::function(d)
            && let Some(t) = ty.and_then(|t| self.binding(t))
            && let Some((name, _)) = self.path(d, 0)
        {
            self.index.relation('r', &qualify(scope, &name), &t);
        }
    }

    fn alias(&mut self, name: Node, ty: Option<&str>, scope: &str, local: bool) -> Result<()> {
        let alias = self.text(name);
        if !local {
            let qualified = qualify(scope, alias);
            self.record(&qualified, true, name.start_position().row + 1)?;
            if let Some(ty) = ty {
                self.index.edge(&qualified, ty);
            }
        }
        if let Some(ty) = ty {
            self.aliases.push((alias, ty.to_owned()));
        }
        Ok(())
    }

    // Recognize object-like type macros in the C++ arm of a compatibility header.
    fn macro_type(&mut self, n: Node) {
        let Some(parent) = n.parent() else {
            return;
        };
        if !matches!(parent.kind(), "preproc_ifdef" | "preproc_if")
            || !parent
                .child_by_field_name("name")
                .or_else(|| parent.child_by_field_name("condition"))
                .is_some_and(|v| self.text(v) == "__cplusplus")
            || self.text(parent).starts_with("#ifndef")
        {
            return;
        }
        if let (Some(name), Some(value)) = (
            n.child_by_field_name("name"),
            n.child_by_field_name("value"),
        ) {
            let ty = self.text(value).trim().strip_suffix('*').map(str::trim);
            if let Some(ty) = ty.filter(|v| {
                v.starts_with(char::is_uppercase)
                    && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            }) {
                self.index.macro_alias(self.text(name), ty);
            }
        }
    }

    fn call(&mut self, f: Node, owner: &str, scope: &str) -> Result<()> {
        if matches!(f.kind(), "identifier" | "template_function")
            && (!owner.is_empty() || !scope.is_empty())
        {
            if let Some((name, leaf)) = self.path(f, 0)
                && visible(&self.locals, &name).is_none()
            {
                self.index.candidate(
                    &name,
                    if owner.is_empty() { scope } else { owner },
                    "",
                    leaf.start_position().row + 1,
                );
            }
            return Ok(());
        }
        if f.kind() != "field_expression" {
            return Ok(());
        }
        let Some(obj) = f.child_by_field_name("argument") else {
            return Ok(());
        };
        let field;
        let arrow = f
            .child_by_field_name("operator")
            .is_some_and(|op| self.text(op) == "->");
        let marker = if arrow { ">" } else { "" };
        let ty = match obj.kind() {
            "call_expression" => {
                field = self.inferred(obj).unwrap_or_default();
                Some(field.as_str())
            }
            "this" => Some(owner),
            "identifier" => match visible(&self.locals, self.text(obj)) {
                Some(ty) => ty.as_deref(),
                None if !owner.is_empty() => {
                    field = format!(".{marker}{}", self.text(obj));
                    Some(field.as_str())
                }
                _ => None,
            },
            "field_expression"
                if !owner.is_empty()
                    && obj
                        .child_by_field_name("argument")
                        .is_some_and(|o| o.kind() == "this") =>
            {
                let Some(member) = obj.child_by_field_name("field") else {
                    return Ok(());
                };
                field = format!(".{marker}{}", self.text(member));
                Some(field.as_str())
            }
            _ => None,
        };
        if let Some(ty) = ty.filter(|ty| !ty.is_empty())
            && let Some((name, leaf)) = f
                .child_by_field_name("field")
                .and_then(|field| self.path(field, 0))
        {
            let ty = if let Some(inner) = ty.strip_prefix("->") {
                if !arrow {
                    return Ok(());
                }
                inner
            } else {
                ty
            };
            let line = leaf.start_position().row + 1;
            let scope = if owner.is_empty() { scope } else { owner };
            if ty.ends_with("()") && arrow {
                self.index.candidate(&name, scope, &format!("{ty}->"), line);
                return Ok(());
            }
            self.index.candidate(&name, scope, ty, line);
            if ty.starts_with('.') || ty.ends_with("()") {
                return Ok(());
            }
            self.record(&qualify(ty.trim_start_matches("::"), &name), false, line)?;
        }
        Ok(())
    }

    fn walk(&mut self, n: Node, scope: &str, owner: &str, depth: usize) -> Result<()> {
        if depth > 128 {
            return Ok(());
        }
        let mark = self.locals.len();
        let aliases = self.aliases.len();
        let field = |k| n.child_by_field_name(k);
        let mut scope = scope;
        let mut owner = owner;
        let full;
        match n.kind() {
            "preproc_include" => {
                if let Some(path) = field("path").filter(|p| p.kind() == "string_literal") {
                    self.index.include(self.text(path).trim_matches('"'));
                }
            }
            "preproc_def" => self.macro_type(n),
            "alias_declaration" | "type_definition" => {
                let ty = field("type").and_then(|t| self.ty(t));
                let local = n.parent().is_some_and(|p| p.kind() == "compound_statement");
                if let Some(name) = field("name") {
                    self.alias(name, ty.as_deref(), scope, local)?;
                } else {
                    for d in n.children_by_field_name("declarator", &mut n.walk()) {
                        if let Some((_, name)) = self.path(d, 0) {
                            self.alias(name, ty.as_deref(), scope, local)?;
                        }
                    }
                }
            }
            "field_declaration" if !owner.is_empty() => {
                let ty = field("type").and_then(|t| self.binding(t));
                for d in n.children_by_field_name("declarator", &mut n.walk()) {
                    if Self::function(d) {
                        // Tree-sitter can parse "T field GUARDED_BY(mu)" as
                        // an error identifier followed by a method declaration.
                        if let Some(annotation) = d.child_by_field_name("declarator")
                            && matches!(self.text(annotation), "ABSL_GUARDED_BY" | "GUARDED_BY")
                            && let Some(err) = d.prev_named_sibling().filter(|e| e.is_error())
                            && err.named_child_count() == 1
                            && let Some(name) =
                                err.named_child(0).filter(|n| n.kind() == "identifier")
                            && let Some(ty) = &ty
                        {
                            self.field_type(owner, name, ty);
                            continue;
                        }
                        self.returns(d, owner, field("type"));
                        if let Some((name, _)) = self.path(d, 0) {
                            self.index.declaration(&qualify(owner, &name), 'p');
                        }
                    } else if let Some(ty) = &ty
                        && let Some((_, name)) = self.path(d, 0)
                        && name.kind() == "field_identifier"
                        && !self.text(d).contains('(')
                    {
                        self.field_type(owner, name, ty);
                    }
                }
            }
            "namespace_definition" => {
                if let Some((name, _)) = field("name").and_then(|v| self.path(v, 0)) {
                    full = qualify(scope, &name);
                    scope = &full;
                }
            }
            "class_specifier"
            | "struct_specifier"
            | "union_specifier"
            | "enum_specifier"
            | "function_definition" => {
                let function = n.kind() == "function_definition";
                if (function || field("body").is_some())
                    && let Some((name, leaf)) = field(if function { "declarator" } else { "name" })
                        .and_then(|v| self.path(v, 0))
                {
                    full = qualify(scope, &name);
                    self.record(&full, true, leaf.start_position().row + 1)?;
                    self.index
                        .declaration(&full, if function { 'd' } else { 't' });
                    if function {
                        if let Some(d) = field("declarator") {
                            self.returns(d, scope, field("type"));
                        }
                        if name.contains("::") {
                            owner = full.rsplit_once("::").map_or("", |(p, _)| p);
                        }
                    } else {
                        if let Some(bases) = n
                            .named_children(&mut n.walk())
                            .find(|c| c.kind() == "base_class_clause")
                        {
                            let mut cursor = bases.walk();
                            let mut types = bases
                                .named_children(&mut cursor)
                                .filter(|c| !c.is_extra() && c.kind() != "access_specifier");
                            if let Some(base) = types.next().and_then(|t| self.ty(t))
                                && types.next().is_none()
                            {
                                self.index.relation('b', &full, &base);
                            }
                        }
                        scope = &full;
                        owner = scope;
                    }
                }
            }
            "enumerator" => {
                if let Some(name) = field("name") {
                    let key = qualify(scope, self.text(name));
                    self.record(&key, true, name.start_position().row + 1)?;
                }
            }
            "declaration"
            | "parameter_declaration"
            | "optional_parameter_declaration"
            | "for_range_loop" => {
                let ty = field("type").and_then(|t| self.binding(t));
                for d in n.children_by_field_name("declarator", &mut n.walk()) {
                    if Self::function(d) {
                        self.returns(d, scope, field("type"));
                        continue;
                    }
                    let ty = if field("type").is_some_and(|t| self.text(t) == "auto") {
                        d.child_by_field_name("value")
                            .and_then(|v| self.inferred(v))
                    } else {
                        ty.clone()
                    };
                    if let Some((_, leaf)) = self.path(d, 0)
                        && leaf.kind() == "identifier"
                    {
                        self.locals.push((self.text(leaf), ty.clone()));
                    }
                }
            }
            // Record the outermost path once, including type uses and enum values.
            // Qualified declarators are handled at the definition instead.
            "qualified_identifier" => {
                if let Some(parent) = n.parent()
                    && parent.kind() != "qualified_identifier"
                    && parent.child_by_field_name("declarator") != Some(n)
                    && parent.child_by_field_name("name") != Some(n)
                    && let Some((name, leaf)) = self.path(n, 0)
                {
                    let line = leaf.start_position().row + 1;
                    let scope = if owner.is_empty() { scope } else { owner };
                    if !scope.is_empty()
                        && let Some((ty, method)) = name.split_once("::")
                        && !ty.is_empty()
                        && !method.contains("::")
                        && parent.kind() == "call_expression"
                        && parent.child_by_field_name("function") == Some(n)
                    {
                        self.index.candidate(method, scope, ty, line);
                    }
                    self.record(name.trim_start_matches("::"), false, line)?;
                }
            }
            "call_expression" => {
                if let Some(f) = field("function") {
                    self.call(f, owner, scope)?;
                }
            }
            _ => {}
        }
        // Keep declared variables but discard parameters of prototypes.
        let after_declarators = self.locals.len();
        for child in n.named_children(&mut n.walk()) {
            if child.named_child_count() > 0 {
                self.walk(child, scope, owner, depth + 1)?;
            }
        }
        if matches!(
            n.kind(),
            "declaration"
                | "field_declaration"
                | "type_definition"
                | "parameter_declaration"
                | "optional_parameter_declaration"
        ) {
            self.locals.truncate(after_declarators);
        }
        if matches!(
            n.kind(),
            "compound_statement"
                | "function_definition"
                | "lambda_expression"
                | "for_statement"
                | "for_range_loop"
                | "if_statement"
                | "while_statement"
                | "switch_statement"
                | "catch_clause"
                | "class_specifier"
                | "struct_specifier"
                | "namespace_definition"
        ) {
            self.locals.truncate(mark);
            self.aliases.truncate(aliases);
        }
        Ok(())
    }
}
