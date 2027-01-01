//! File-local C++ scopes. Never depend on the checkout or include search path.
use super::bindings::visible;
use anyhow::Result;
use tree_sitter::Node;

// Prefer C for ambiguous headers. Do not switch on C++ compatibility guards.
pub(super) fn header(source: &[u8]) -> bool {
    source.split(|b| *b == b'\n').any(|line| {
        let line = line.trim_ascii_start();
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
            b"using namespace ",
        ]
        .iter()
        .any(|s| line.starts_with(s))
    })
}

pub(super) fn collect(
    root: Node,
    source: &[u8],
    add: impl FnMut(&str, bool, usize) -> Result<()>,
) -> Result<()> {
    Visitor {
        source,
        add,
        locals: Vec::new(),
    }
    .walk(root, "", "", 0)
}

struct Visitor<'a, F> {
    source: &'a [u8],
    add: F,
    locals: Vec<(&'a str, Option<String>)>,
}

fn qualify(scope: &str, name: &str) -> String {
    if scope.is_empty() || name.starts_with("::") {
        name.trim_start_matches("::").to_owned()
    } else {
        format!("{scope}::{name}")
    }
}

impl<'a, F: FnMut(&str, bool, usize) -> Result<()>> Visitor<'a, F> {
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

    fn call(&mut self, f: Node, owner: &str) -> Result<()> {
        if f.kind() != "field_expression" {
            return Ok(());
        }
        let Some(obj) = f.child_by_field_name("argument") else {
            return Ok(());
        };
        let ty = match obj.kind() {
            "this" => Some(owner),
            "identifier" => visible(&self.locals, self.text(obj)).and_then(Option::as_deref),
            _ => None,
        };
        if let Some(ty) = ty.filter(|ty| !ty.is_empty())
            && let Some((name, leaf)) = f
                .child_by_field_name("field")
                .and_then(|field| self.path(field, 0))
        {
            (self.add)(&qualify(ty, &name), false, leaf.start_position().row + 1)?;
        }
        Ok(())
    }

    fn walk(&mut self, n: Node, scope: &str, owner: &str, depth: usize) -> Result<()> {
        if depth > 128 {
            return Ok(());
        }
        let mark = self.locals.len();
        let field = |k| n.child_by_field_name(k);
        let mut scope = scope;
        let mut owner = owner;
        let full;
        match n.kind() {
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
            | "function_definition"
            | "alias_declaration" => {
                let function = n.kind() == "function_definition";
                if (function || n.kind() == "alias_declaration" || field("body").is_some())
                    && let Some((name, leaf)) = field(if function { "declarator" } else { "name" })
                        .and_then(|v| self.path(v, 0))
                {
                    full = qualify(scope, &name);
                    (self.add)(&full, true, leaf.start_position().row + 1)?;
                    if function {
                        if name.contains("::") {
                            owner = full.rsplit_once("::").map_or("", |(p, _)| p);
                        }
                    } else {
                        scope = &full;
                        owner = scope;
                    }
                }
            }
            "enumerator" => {
                if let Some(name) = field("name") {
                    let key = qualify(scope, self.text(name));
                    (self.add)(&key, true, name.start_position().row + 1)?;
                }
            }
            "declaration"
            | "parameter_declaration"
            | "optional_parameter_declaration"
            | "for_range_loop" => {
                let ty = field("type")
                    .and_then(|t| self.path(t, 0))
                    .map(|(name, _)| name.trim_start_matches("::").to_owned());
                for d in n.children_by_field_name("declarator", &mut n.walk()) {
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
                    (self.add)(
                        name.trim_start_matches("::"),
                        false,
                        leaf.start_position().row + 1,
                    )?;
                }
            }
            "call_expression" => {
                if let Some(f) = field("function") {
                    self.call(f, owner)?;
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
        }
        Ok(())
    }
}
