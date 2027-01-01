mod bindings;
mod c_family;
mod cpp;
pub(crate) mod go;
pub(crate) mod java;
mod python;
mod rust;
pub(crate) mod rust_scopes;
mod typescript;
use crate::parser::{Blob, BlobReader, Tags};
use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Language {
    C,
    Cpp,
    Go,
    Java,
    Rust,
    Javascript,
    Typescript,
    Tsx,
    Python,
}

const C: &str = include_str!("../queries/c.scm");
const CPP: &str = include_str!("../queries/cpp.scm");
const RUST: &str = include_str!("../queries/rust.scm");
const JSX: &str = include_str!("../queries/jsx.scm");

enum Extractor {
    CFamily(c_family::Extractor),
    Rust(rust::Extractor),
    Go(go::Extractor),
    Java(java::Extractor),
    TypeScript(typescript::Extractor),
    Python(python::Extractor),
}

impl Language {
    pub fn from_ext(ext: &str) -> Option<Self> {
        Some(match ext {
            "c" | "h" => Self::C,
            "c++" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "C" | "H" => Self::Cpp,
            "go" => Self::Go,
            "java" => Self::Java,
            "rs" => Self::Rust,
            "js" | "jsx" | "mjs" | "cjs" => Self::Javascript,
            "ts" | "mts" | "cts" => Self::Typescript,
            "py" | "pyi" => Self::Python,
            "tsx" => Self::Tsx,
            _ => return None,
        })
    }

    fn compile(self) -> Result<Extractor> {
        Ok(match self {
            Self::C | Self::Cpp => Extractor::CFamily(c_family::Extractor::new(self == Self::Cpp)?),
            Self::Python => Extractor::Python(python::Extractor::new()?),
            Self::Go => Extractor::Go(go::Extractor::new()?),
            Self::Java => Extractor::Java(java::Extractor::new()?),
            Self::Rust => Extractor::Rust(rust::Extractor::new()?),
            Self::Javascript | Self::Typescript | Self::Tsx => {
                Extractor::TypeScript(typescript::Extractor::new(self)?)
            }
        })
    }
}

// Bump the revision for changes to language selection or tag normalization.
pub fn config() -> String {
    let mut key = String::from("tree-sitter-v63\n");
    for package in include_str!("../Cargo.lock").split("[[package]]") {
        if package.trim_start().starts_with("name = \"tree-sitter") {
            key.push_str(package);
        }
    }
    for query in [C, CPP, RUST, JSX] {
        key.push_str(query);
        key.push('\n');
    }
    key
}

pub struct Worker {
    header_probe: Option<tree_sitter::Parser>,
    pub links: Vec<crate::modules::Link>,
    compressed: bool,
    configs: BTreeMap<Language, Extractor>,
    source: Vec<u8>,
}

impl Worker {
    pub fn new(compressed: bool) -> Self {
        Self {
            compressed,
            header_probe: None,
            links: Vec::new(),
            configs: BTreeMap::new(),
            source: Vec::new(),
        }
    }

    pub fn parse_batch(
        &mut self,
        git: &mut BlobReader,
        blobs: &[Blob],
    ) -> Result<(Tags, Duration, Duration)> {
        let start = Instant::now();
        let mut parsing = Duration::ZERO;
        let mut tags = Tags::new();
        git.read(blobs, |blob, reader| {
            self.source.clear();
            reader.read_to_end(&mut self.source)?;
            let parse = Instant::now();
            if !self.source.contains(&0) {
                self.collect(blob, &mut tags)
                    .with_context(|| format!("parsing {} as .{}", blob.oid, blob.ext))?;
            }
            parsing += parse.elapsed();
            Ok(())
        })?;
        Ok((tags, start.elapsed() - parsing, parsing))
    }

    fn collect(&mut self, blob: &Blob, tags: &mut Tags) -> Result<()> {
        if blob.ext == "json" {
            crate::ts_workspace::manifest(&self.source, blob.id, &mut self.links);
            return Ok(());
        }
        if blob.ext == "mod" {
            go::manifest(&self.source, blob.id, &mut self.links);
            return Ok(());
        }
        if blob.ext == "toml" {
            let before = self.links.len();
            crate::modules::manifest(&self.source, blob.id, &mut self.links);
            // Retain package boundaries even when all Cargo targets are disabled.
            if self.links.len() == before {
                self.links.push(crate::modules::Link::Rust {
                    blob: blob.id,
                    name: String::new(),
                    path: String::new(),
                });
            }
            return Ok(());
        }
        let language = if blob.ext == "h" && cpp::header(&self.source, &mut self.header_probe)? {
            Language::Cpp
        } else {
            Language::from_ext(&blob.ext).context("unsupported extension")?
        };
        let extractor = match self.configs.entry(language) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(language.compile()?),
        };
        match extractor {
            Extractor::Python(parser) => {
                parser.collect(&self.source, blob.id, tags, &mut self.links)
            }
            Extractor::TypeScript(parser) => {
                parser.collect(&self.source, blob.id, tags, &mut self.links)
            }
            Extractor::Go(parser) => parser.collect(
                &self.source,
                blob.id,
                tags,
                &mut self.links,
                self.compressed,
            ),
            Extractor::Rust(parser) => parser.collect(
                &self.source,
                blob.id,
                tags,
                self.compressed,
                &mut self.links,
            ),
            Extractor::Java(parser) => parser.collect(&self.source, blob.id, tags, &mut self.links),
            Extractor::CFamily(parser) => parser.collect(
                &self.source,
                blob.ext == "h",
                blob.id,
                tags,
                self.compressed,
                &mut self.links,
            ),
        }
    }
}

// Standard-library paths must not satisfy short queries for a project type.
// Keep exact lookups available in both posting formats.
pub(crate) fn standard_path(name: &str) -> bool {
    name.starts_with("std::")
        || name.starts_with("alloc::")
        || [
            "core::option::",
            "core::result::",
            "core::convert::",
            "core::fmt::",
            "core::iter::",
            "core::ops::",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}
pub fn reverse_path(name: &str) -> String {
    let mut key = name.rsplit("::").collect::<Vec<_>>().join("::");
    if standard_path(name) && name.matches("::").count() >= 2 {
        key.insert(0, SUFFIX);
    }
    key
}

// These bytes cannot occur in Rust identifiers. Keep file-level definitions
// and compressed suffix aliases distinct from exact file-relative paths.
pub const FILE_ITEM: char = '\u{1f}';
pub const SUFFIX: char = '\u{1e}';

fn qualified_tags(
    tags: &mut Tags,
    language: Language,
    id: i64,
    compressed: bool,
) -> impl FnMut(&str, bool, usize) -> Result<()> + '_ {
    // Only compressed blocks need explicit suffixes for exact Bloom lookups.
    move |name: &str, def: bool, line: usize| -> Result<()> {
        let Some((owner, _)) = name.rsplit_once("::") else {
            return Ok(());
        };
        let line = u32::try_from(line)?;
        if !compressed {
            tags.entry((reverse_path(name), def, id))
                .or_default()
                .push(line);
            return Ok(());
        }
        tags.entry((name.to_owned(), def, id))
            .or_default()
            .push(line);
        if let Some((prefix, _)) = owner.rsplit_once("::")
            && (language != Language::Rust || !standard_path(name))
        {
            tags.entry((format!("{}{}", SUFFIX, &name[prefix.len() + 2..]), def, id))
                .or_default()
                .push(line);
        }
        Ok(())
    }
}
