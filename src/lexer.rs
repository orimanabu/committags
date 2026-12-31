//! Approximate references without building a syntax tree.
use crate::parser::Tags;
use anyhow::Result;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Language {
    C,
    Rust,
    Go,
    Js,
    Python,
}

impl Language {
    pub fn from_ext(ext: &str) -> Option<Self> {
        Some(match ext {
            "c" | "C" | "h" | "H" | "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "cp"
            | "hp" | "h++" | "inl" | "CPP" | "CXX" => Self::C,
            "rs" => Self::Rust,
            "go" => Self::Go,
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Self::Js,
            "py" | "pyx" | "pyi" => Self::Python,
            _ => return None,
        })
    }

    pub fn references(self, source: &[u8], id: i64, tags: &mut Tags) -> Result<()> {
        if source.contains(&0) {
            return Ok(());
        }
        // Borrow names while scanning. A future commit may add a definition
        // for a name that is currently unresolved, so keep those uses too.
        let mut uses: HashMap<&str, Vec<u32>> = HashMap::new();
        let mut pos = 0;
        let mut line = 1u32;
        let mut start = 0;
        while pos < source.len() {
            let s = &source[pos..];
            let n = match s[0] {
                b'\n' => {
                    line += 1;
                    start = pos + 1;
                    1
                }
                b'r' | b'b'
                    if self == Self::Rust
                        && let Some(len) = rust_raw(s) =>
                {
                    len
                }
                b'#' if self == Self::Python => line_end(s, false),
                b'/' if self != Self::Python && s.starts_with(b"//") => {
                    line_end(s, self == Self::C)
                }
                b'/' if self != Self::Python && s.starts_with(b"/*") => {
                    block_end(s, self == Self::Rust)
                }
                b'<' if self == Self::C
                    && source[start..pos]
                        .trim_ascii()
                        .strip_prefix(b"#")
                        .is_some_and(|p| p.trim_ascii() == b"include") =>
                {
                    s.iter()
                        .position(|c| matches!(c, b'>' | b'\n'))
                        .unwrap_or(s.len())
                }
                b'\''
                    if self == Self::Rust
                        && s.get(1).is_some_and(|b| ident(*b))
                        && s.get(2) != Some(&b'\'') =>
                {
                    1
                }
                b'\'' | b'"' => {
                    let width = if self == Self::Python && s.starts_with(&[s[0]; 3]) {
                        3
                    } else {
                        1
                    };
                    quoted(s, width, true, width == 3 || self == Self::Rust)
                }
                b'`' if matches!(self, Self::Js | Self::Go) => quoted(s, 1, self == Self::Js, true),
                b if ident(b) || (b == b'$' && self == Self::Js) => {
                    let mut end = 1;
                    while end < s.len() && (ident(s[end]) || (s[end] == b'$' && self == Self::Js)) {
                        end += 1;
                    }
                    if !b.is_ascii_digit() && !self.keyword(&s[..end]) {
                        let name = std::str::from_utf8(&s[..end])?;
                        uses.entry(name).or_default().push(line);
                    }
                    pos += end;
                    continue;
                }
                _ => 1,
            };
            if n > 1 {
                for (i, &b) in s[..n].iter().enumerate() {
                    if b == b'\n' {
                        line += 1;
                        start = pos + i + 1;
                    }
                }
            }
            pos += n;
        }
        for (name, mut lines) in uses {
            let mut key = (name.to_owned(), true, id);
            if let Some(defs) = tags.get_mut(&key) {
                // Ctags supplies lines, not columns. Subtract one occurrence
                // per definition so a same-line recursive call survives.
                defs.sort_unstable();
                let mut defs = defs.iter().copied().peekable();
                lines.retain(|row| {
                    while defs.peek().is_some_and(|d| d < row) {
                        defs.next();
                    }
                    defs.next_if_eq(row).is_none()
                });
            }
            if !lines.is_empty() {
                lines.dedup();
                key.1 = false;
                tags.insert(key, lines);
            }
        }
        Ok(())
    }

    fn keyword(self, word: &[u8]) -> bool {
        match self {
            Self::C => matches!(
                word,
                b"int"
                    | b"char"
                    | b"void"
                    | b"long"
                    | b"unsigned"
                    | b"short"
                    | b"struct"
                    | b"enum"
                    | b"union"
                    | b"const"
                    | b"static"
                    | b"extern"
                    | b"inline"
                    | b"typedef"
                    | b"sizeof"
                    | b"volatile"
                    | b"switch"
                    | b"case"
                    | b"goto"
                    | b"break"
                    | b"continue"
                    | b"else"
                    | b"if"
                    | b"for"
                    | b"return"
                    | b"while"
            ),
            Self::Go => matches!(
                word,
                b"func" | b"package" | b"var" | b"return" | b"if" | b"for"
            ),
            Self::Rust => matches!(
                word,
                b"fn" | b"pub" | b"let" | b"mut" | b"impl" | b"return" | b"if" | b"for"
            ),
            Self::Js => matches!(
                word,
                b"function" | b"const" | b"let" | b"var" | b"return" | b"if" | b"for"
            ),
            Self::Python => matches!(word, b"def" | b"class" | b"return" | b"if" | b"for"),
        }
    }
}

fn ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn line_end(s: &[u8], splice: bool) -> usize {
    s.iter()
        .enumerate()
        .find(|&(i, &b)| {
            b == b'\n' && !(splice && (s[..i].ends_with(b"\\") || s[..i].ends_with(b"\\\r")))
        })
        .map_or(s.len(), |(i, _)| i)
}

fn block_end(s: &[u8], nested: bool) -> usize {
    let mut depth = 1;
    let mut i = 2;
    while i + 1 < s.len() {
        if s[i..].starts_with(b"*/") {
            depth -= 1;
            if depth == 0 {
                return i + 2;
            }
            i += 2;
        } else if nested && s[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    s.len()
}

fn quoted(s: &[u8], width: usize, escape: bool, multiline: bool) -> usize {
    let mut i = width;
    while i < s.len() {
        if escape && s[i] == b'\\' {
            i += if s[i..].starts_with(b"\\\r\n") { 3 } else { 2 };
        } else if s[i..].starts_with(&s[..width]) {
            return i + width;
        } else if !multiline && s[i] == b'\n' {
            break;
        } else {
            i += 1;
        }
    }
    i.min(s.len())
}

fn rust_raw(s: &[u8]) -> Option<usize> {
    let prefix = usize::from(s.starts_with(b"br")) + 1;
    if s[prefix - 1] != b'r' {
        return None;
    }
    let hashes = s[prefix..].iter().take_while(|&&b| b == b'#').count();
    let quote = prefix + hashes;
    if s.get(quote) != Some(&b'"') {
        return None;
    }
    let end =
        (quote + 1..s.len()).find(|&i| s[i] == b'"' && s[i + 1..].starts_with(&s[prefix..quote]));
    Some(end.map_or(s.len(), |i| i + 1 + hashes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(language: Language, source: &str, expected: &[u32]) {
        let mut tags = Tags::new();
        language
            .references(source.as_bytes(), 1, &mut tags)
            .unwrap();
        assert_eq!(tags[&("target".into(), false, 1)], expected);
    }

    #[test]
    fn comments_strings_and_line_numbers() {
        check(
            Language::C,
            concat!(
                "#include <target.h>\n",
                "// target \\\n target\n",
                "/* target\n target */ target(); target();\n",
                "char *s = \"escaped \\\" target\";\n",
                "#define CALL target()\n",
            ),
            &[5, 7],
        );
        check(
            Language::Rust,
            "/* /* target */ target */ r##\" \"target\" \"##;\n lib::target();",
            &[2],
        );
        check(Language::Go, "`target\ntarget`\ntarget()", &[3]);
        check(
            Language::Js,
            "// target\n 'target'; `target`; target()",
            &[2],
        );
        check(
            Language::Python,
            "# target\n'''target\ntarget'''\ntarget()",
            &[4],
        );
    }

    #[test]
    fn recursive_calls_survive_definition_subtraction() {
        let mut tags = Tags::new();
        tags.insert(("target".into(), true, 1), vec![2, 1]);
        Language::C
            .references(b"void target();\nvoid target(){ target(); }", 1, &mut tags)
            .unwrap();
        assert_eq!(tags[&("target".into(), false, 1)], [2]);
    }
}
