//! C and C++ need the surrounding declarator to distinguish prototypes from bodies.
use crate::parser::Tags;
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use tree_sitter::{Node, Parser, Query, QueryCursor, StreamingIterator};

pub(super) struct Extractor {
    cpp: bool,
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
            cpp,
            parser,
            query: Query::new(&language, &source)?,
            cursor: QueryCursor::new(),
        })
    }

    pub(super) fn collect(
        &mut self,
        source: &[u8],
        header: bool,
        id: i64,
        tags: &mut Tags,
        compressed: bool,
        links: &mut Vec<crate::modules::Link>,
    ) -> Result<()> {
        let mut local = Tags::new();
        let mut index = crate::cpp_search::Index::new(compressed);
        let compact = self.cpp && !compressed;
        let mut insert = |bytes: &[u8], def: bool, row: usize| -> Result<()> {
            if !bytes.is_empty() {
                let name = std::str::from_utf8(bytes)?;
                (if compact { &mut local } else { &mut *tags })
                    .entry((name.to_owned(), def, id))
                    .or_default()
                    .push(u32::try_from(row + 1)?);
            }
            Ok(())
        };
        if source.len() >= 64 * 1024
            && let Some(macros) = numeric_macros(source)
        {
            for (name, def, row) in macros {
                insert(name, def, row)?;
            }
            tags.extend(local);
            return Ok(());
        }
        let tree = self
            .parser
            .parse(source, None)
            .context("C/C++ parse cancelled")?;
        let mut captures = self.cursor.captures(&self.query, tree.root_node(), source);
        let mut declarations = HashSet::new();
        let mut locals: HashMap<&[u8], usize> = HashMap::new();
        let mut macro_end = 0;
        while let Some((m, i)) = captures.next() {
            let cap = m.captures()[*i];
            let node = cap.node;
            let kind = self.query.capture_names()[cap.index as usize];
            if node.start_byte() < macro_end {
                continue;
            }
            match kind {
                "quoted_include" => {
                    // A forwarding header may have no C++ syntax of its own.
                    if header
                        && !self.cpp
                        && let Ok(path) = std::str::from_utf8(&source[node.byte_range()])
                    {
                        index.include(path.trim_matches('"'));
                    }
                }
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
        if self.cpp {
            let tree = if tree.root_node().has_error()
                && let Some(masked) = super::cpp::mask_annotations(source)
            {
                self.parser.parse(&masked, None).unwrap_or(tree)
            } else {
                tree
            };

            index.simple(local, tags);
            super::cpp::collect(
                tree.root_node(),
                source,
                &mut index,
                compressed.then(|| super::qualified_tags(tags, super::Language::Cpp, id, true)),
            )?;
        }
        if self.cpp || header {
            index.store(id, links);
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

// Recognize only complete lists of numeric object macros, optionally wrapped
// in one include guard. Validate the whole file before emitting any tags.
fn numeric_macros(source: &[u8]) -> Option<Vec<(&[u8], bool, usize)>> {
    let mut tags = Vec::new();
    let mut guard = None;
    let mut closed = false;
    let mut comment = false;
    for (row, line) in source.split(|&b| b == b'\n').enumerate() {
        if line.contains(&b'\\') {
            return None;
        }
        let line = line.trim_ascii();
        if comment {
            if let Some(end) = line.windows(2).position(|w| w == b"*/") {
                if end + 2 != line.len() {
                    return None;
                }
                comment = false;
            }
            continue;
        }
        if line.is_empty() || line.starts_with(b"//") {
            continue;
        }
        if line == b"/*" && tags.is_empty() {
            comment = true;
            continue;
        }
        if closed {
            return None;
        }
        if line == b"#endif" && guard.is_some() && tags.len() >= 2 {
            closed = true;
            continue;
        }
        let mut parts = line
            .split(u8::is_ascii_whitespace)
            .filter(|s| !s.is_empty());
        let directive = parts.next()?;
        let name = parts.next()?;
        if name[0].is_ascii_digit() || !name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            return None;
        }
        match directive {
            b"#ifndef" if tags.is_empty() => {
                guard = Some(name);
                tags.push((name, false, row));
            }
            b"#define" => {
                if guard.is_some() && tags.len() == 1 {
                    if guard != Some(name) {
                        return None;
                    }
                } else {
                    let value = parts.next()?;
                    if !value[0].is_ascii_digit() || !value.iter().all(u8::is_ascii_alphanumeric) {
                        return None;
                    }
                }
                tags.push((name, true, row));
            }
            _ => return None,
        }
        if parts.next().is_some() {
            return None;
        }
    }
    (!comment && guard.is_some() == closed && !tags.is_empty()).then_some(tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_headers_match_tree_sitter() -> Result<()> {
        for cpp in [false, true] {
            let mut extractor = Extractor::new(cpp)?;
            for source in [
                "#define FIRST 1\n#define SECOND 0xffUL\n",
                "/*\nLicense\n*/\n#ifndef REG_H\n#define REG_H\n// addresses\n#define REG_0 0x0L\n#endif\n",
                "#define NUMBER 123",
            ] {
                let source = source.as_bytes();
                let mut expected = Tags::new();
                extractor.collect(source, false, 1, &mut expected, false, &mut Vec::new())?;
                let mut actual = Tags::new();
                for (name, def, row) in numeric_macros(source).unwrap() {
                    actual
                        .entry((std::str::from_utf8(name)?.to_owned(), def, 1))
                        .or_default()
                        .push(row as u32 + 1);
                }
                assert_eq!(actual, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn large_headers_keep_line_numbers_and_fall_back_without_partial_tags() -> Result<()> {
        let mut extractor = Extractor::new(false)?;
        let mut source = "// padding\n".repeat(7000);
        source.push_str("#define FIRST 0x10UL\n");
        let mut tags = Tags::new();
        extractor.collect(
            source.as_bytes(),
            false,
            1,
            &mut tags,
            false,
            &mut Vec::new(),
        )?;
        assert_eq!(tags[&("FIRST".into(), true, 1)], [7001]);

        source.push_str("#define SECOND FIRST\n");
        extractor.collect(
            source.as_bytes(),
            false,
            2,
            &mut tags,
            false,
            &mut Vec::new(),
        )?;
        assert_eq!(tags[&("FIRST".into(), true, 2)], [7001]);
        assert_eq!(tags[&("FIRST".into(), false, 2)], [7002]);
        assert_eq!(tags[&("SECOND".into(), true, 2)], [7002]);
        Ok(())
    }

    #[test]
    fn complex_headers_fall_back() {
        for suffix in [
            "#define ALIAS FIRST\n",
            "#define CALL(x) x\n",
            "#define FLAG 1 /* comment */\n",
            "int variable;\n",
            "#if FLAG\n#define VALUE 1\n#endif\n",
            "// continued\\\n#define HIDDEN 1\n",
            "#define MULTI 1\\\n+2\n",
            "#ifndef NAME\n",
        ] {
            assert!(numeric_macros(format!("#define FIRST 1\n{suffix}").as_bytes()).is_none());
        }
    }
}
