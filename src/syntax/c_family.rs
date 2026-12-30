//! C and C++ need the surrounding declarator to distinguish prototypes from bodies.
use crate::parser::Tags;
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use tree_sitter::{Node, Parser, Query, QueryCursor, StreamingIterator};

pub(super) struct Extractor {
    parser: Parser,
    query: Query,
    cursor: QueryCursor,
}

impl Extractor {
    pub(super) fn new(cpp: bool) -> Result<Self> {
        let (language, source) = if cpp {
            (tree_sitter_cpp::LANGUAGE, [super::C, super::CPP].join("\n"))
        } else {
            (tree_sitter_c::LANGUAGE, super::C.to_owned())
        };
        let language = language.into();
        let mut parser = Parser::new();
        parser.set_language(&language)?;
        Ok(Self {
            parser,
            query: Query::new(&language, &source)?,
            cursor: QueryCursor::new(),
        })
    }

    pub(super) fn collect(&mut self, source: &[u8], id: i64, tags: &mut Tags) -> Result<()> {
        let tree = self
            .parser
            .parse(source, None)
            .context("C/C++ parse cancelled")?;
        let mut captures = self.cursor.captures(&self.query, tree.root_node(), source);
        let mut declarations = HashSet::new();
        let mut locals: HashMap<&[u8], usize> = HashMap::new();
        let mut insert = |bytes: &[u8], def: bool, row: usize| -> Result<()> {
            if !bytes.is_empty() {
                let name = std::str::from_utf8(bytes)?;
                tags.entry((name.to_owned(), def, id))
                    .or_default()
                    .push(u32::try_from(row + 1)?);
            }
            Ok(())
        };
        let mut macro_end = 0;
        while let Some((m, i)) = captures.next() {
            let cap = m.captures()[*i];
            let node = cap.node;
            let kind = self.query.capture_names()[cap.index as usize];
            if node.start_byte() < macro_end {
                continue;
            }
            match kind {
                "macro" => {
                    let rest = &source[node.end_byte()..];
                    let len = directive_len(rest);
                    macro_end = node.end_byte() + len;
                    macro_tags(&rest[..len], node.start_position().row, &mut insert)?;
                }
                "value" | "member" | "type" => {
                    let name = &source[node.byte_range()];
                    if declarations.remove(&node.start_byte())
                        || (kind == "value"
                            && locals.get(name).is_some_and(|end| node.start_byte() < *end))
                    {
                        continue;
                    }
                    insert(name, false, node.start_position().row)?;
                }
                _ => {
                    let Some(name) = declarator_name(node) else {
                        continue;
                    };
                    declarations.insert(name.start_byte());
                    let bytes = &source[name.byte_range()];
                    if matches!(kind, "definition" | "function" | "typedef") {
                        insert(bytes, true, name.start_position().row)?;
                    } else if let Some(end) = scope_end(node, kind == "parameter") {
                        let last = locals.entry(bytes).or_default();
                        *last = (*last).max(end);
                    }
                }
            }
        }
        Ok(())
    }
}

// A return type can wrap a function in several pointer/reference declarators.
fn declarator_name(mut n: Node<'_>) -> Option<Node<'_>> {
    loop {
        n = match n.kind() {
            "identifier" | "field_identifier" | "type_identifier" => return Some(n),
            "qualified_identifier" | "template_function" | "template_method" => {
                n.child_by_field_name("name")?
            }
            "reference_declarator" | "parenthesized_declarator" => n.named_child(0)?,
            _ => n.child_by_field_name("declarator")?,
        };
    }
}

fn scope_end(mut n: Node<'_>, parameter: bool) -> Option<usize> {
    while let Some(parent) = n.parent() {
        n = parent;
        match n.kind() {
            "function_definition" | "lambda_expression" => {
                return Some(n.end_byte());
            }
            "compound_statement" | "for_statement" if !parameter => return Some(n.end_byte()),
            "field_declaration" | "type_definition" | "parameter_declaration" if !parameter => {
                return None;
            }
            "declaration" if parameter => return None,
            _ => {}
        }
    }
    None
}

// Start at the grammar's #define token. Internal comments can split a
// replacement list into several preproc_arg nodes under an ERROR node.
fn directive_len(s: &[u8]) -> usize {
    let mut len = 0;
    for line in s.split_inclusive(|&b| b == b'\n') {
        len += line.len();
        if !line.ends_with(b"\\\n") && !line.ends_with(b"\\\r\n") {
            break;
        }
    }
    len
}

fn macro_tags(
    mut s: &[u8],
    mut row: usize,
    mut insert: impl FnMut(&[u8], bool, usize) -> Result<()>,
) -> Result<()> {
    let mut need_name = true;
    let mut in_params = false;
    let mut params = Vec::new();
    while let Some(&first) = s.first() {
        let mut n = 1;
        match first {
            b')' if in_params => in_params = false,
            b'/' if s.starts_with(b"/*") => {
                n = s[2..]
                    .windows(2)
                    .position(|w| w == b"*/")
                    .map_or(s.len(), |p| p + 4);
            }
            b'/' if s.starts_with(b"//") => break,
            b'"' | b'\'' => {
                while n < s.len() {
                    let c = s[n];
                    n += 1;
                    if c == first {
                        break;
                    }
                    if c == b'\\' && n < s.len() {
                        n += 1
                    }
                }
            }
            c if c.is_ascii_alphanumeric() || c == b'_' => {
                while n < s.len() && (s[n].is_ascii_alphanumeric() || s[n] == b'_') {
                    n += 1
                }
                if !c.is_ascii_digit()
                    && !(matches!(&s[..n], b"L" | b"u8" | b"u" | b"U" | b"R")
                        && matches!(s.get(n), Some(b'"' | b'\'')))
                {
                    let word = &s[..n];
                    if need_name {
                        insert(word, true, row)?;
                        need_name = false;
                        in_params = s.get(n) == Some(&b'(');
                    } else if in_params {
                        params.push(word);
                    } else if !params.contains(&word) {
                        insert(word, false, row)?;
                    }
                }
            }
            _ => {}
        }
        row += s[..n].iter().filter(|&&b| b == b'\n').count();
        s = &s[n..];
    }
    Ok(())
}
