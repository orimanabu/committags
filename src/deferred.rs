//! Blob-local signatures and unresolved calls shared by Go and Rust.
use crate::dictionary;
use crate::{
    Search, lines,
    modules::Link,
    scoped_search::{ACTIVE, LAYERS},
    type_resolution::{INTERNAL, Returns},
};
use anyhow::{Context, Result};
use rusqlite::params;
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct Sites(BTreeMap<(String, String), Vec<u32>>);
impl Sites {
    pub fn record(&mut self, target: &str, line: u32) {
        if let Some((recipe, name)) = target
            .strip_prefix(INTERNAL)
            .and_then(|s| s.rsplit_once(';'))
        {
            self.0
                .entry((name.into(), recipe.into()))
                .or_default()
                .push(line);
        }
    }
    pub fn store(self, lang: char, blob: i64, returns: &Returns, links: &mut Vec<Link>) {
        // Group records by lookup key within the blob. Identifiers and positive
        // line gaps never contain NUL. No synthetic line is needed for a signature.
        let mut groups = BTreeMap::<String, Vec<u8>>::new();
        for (name, template) in returns.templates() {
            // Predeclared scalar types cannot provide indexed receiver methods.
            if lang == 'G'
                && matches!(
                    template,
                    "bool"
                        | "byte"
                        | "complex64"
                        | "complex128"
                        | "error"
                        | "float32"
                        | "float64"
                        | "int"
                        | "int8"
                        | "int16"
                        | "int32"
                        | "int64"
                        | "rune"
                        | "string"
                        | "uint"
                        | "uint8"
                        | "uint16"
                        | "uint32"
                        | "uint64"
                        | "uintptr"
                        | "any"
                )
            {
                continue;
            }
            let (owner, leaf) = if lang == 'r' {
                name.rsplit_once("::").unwrap_or(("", name))
            } else {
                ("", name)
            };
            let data = groups.entry(format!("{lang}+{leaf}")).or_default();
            if lang == 'r' {
                data.extend_from_slice(owner.as_bytes());
                data.push(0);
            }
            let value = if lang == 'G'
                && name
                    .split_once('.')
                    .is_some_and(|(recv, _)| recv == template)
            {
                ""
            } else {
                template
            };
            data.extend_from_slice(value.as_bytes());
            data.push(0);
        }
        for ((name, source), mut lines) in self.0 {
            let data = groups.entry(format!("{lang}-{name}")).or_default();
            data.extend_from_slice(source.as_bytes());
            data.push(0);
            lines::encode_gaps(&mut lines, data);
            data.push(0);
        }
        for (key, data) in groups {
            links.push(Link::Deferred { blob, key, data });
        }
    }
}

pub(crate) struct Row {
    pub file: String,
    pub package: String,
    pub source: String,
    pub lines: Vec<u32>,
}
pub(crate) fn rows(search: &Search, lang: char, name: &str, def: bool) -> Result<Vec<Row>> {
    let mut stmt = search.db.prepare_cached(&format!(
        "{LAYERS}
        SELECT f.path,g.name,t.data FROM layers CROSS JOIN deferred t CROSS JOIN files f
        LEFT JOIN go_names g ON g.blob=t.blob
        WHERE t.symbol IN (?2,?3) {ACTIVE}"
    ))?;
    let kind = if def { '+' } else { '-' };
    let other = if lang == 'G' && def {
        dictionary::go_alternate(search.db, name)?
    } else {
        None
    };
    let mut reader = dictionary::Reader::default();
    let mut rows = stmt.query(params![search.id, format!("{lang}{kind}{name}"), other])?;
    let mut out = vec![];
    while let Some(row) = rows.next()? {
        let mut data = row.get_ref(2)?.as_blob()?;
        while !data.is_empty() {
            let mut field = || -> Result<&[u8]> {
                let n = data
                    .iter()
                    .position(|&b| b == 0)
                    .context("truncated deferred record")?;
                let value = &data[..n];
                data = &data[n + 1..];
                Ok(value)
            };
            let first = field()?;
            let source = match (lang, def) {
                ('r', true) => {
                    let first = std::str::from_utf8(first)?;
                    let result = std::str::from_utf8(field()?)?;
                    if first.is_empty() {
                        format!("{name}={result}")
                    } else {
                        format!("{first}::{name}={result}")
                    }
                }
                ('G', true) if first.is_empty() => name
                    .split_once('.')
                    .context("missing Go receiver")?
                    .0
                    .to_owned(),
                _ => reader.decode(search.db, first, lang == 'r')?,
            };
            out.push(Row {
                file: row.get(0)?,
                package: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                source,
                lines: if def {
                    vec![]
                } else {
                    lines::unpack(rusqlite::types::ValueRef::Blob(field()?))?
                },
            });
        }
    }
    Ok(out)
}
