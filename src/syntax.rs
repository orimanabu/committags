mod c_family;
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
use tree_sitter_tags::{TagsConfiguration, TagsContext};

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
    Tags(TagsConfiguration),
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
        let js = tree_sitter_javascript::TAGS_QUERY;
        let (language, queries): (_, &[&str]) = match self {
            Self::C | Self::Cpp => {
                return Ok(Extractor::CFamily(c_family::Extractor::new(
                    self == Self::Cpp,
                )?));
            }
            Self::Python => return Ok(Extractor::Python(python::Extractor::new()?)),
            Self::Go => return Ok(Extractor::Go(go::Extractor::new()?)),
            Self::Java => return Ok(Extractor::Java(java::Extractor::new()?)),
            Self::Rust => return Ok(Extractor::Rust(rust::Extractor::new()?)),
            Self::Javascript => (tree_sitter_javascript::LANGUAGE, &[js, JSX]),
            Self::Typescript | Self::Tsx => {
                return Ok(Extractor::TypeScript(typescript::Extractor::new(
                    self == Self::Tsx,
                )?));
            }
        };
        TagsConfiguration::new(language.into(), &queries.join("\n"), "")
            .map(Extractor::Tags)
            .with_context(|| format!("compiling {self:?} tag queries"))
    }
}

// Bump the revision for changes to language selection or tag normalization.
pub fn config() -> String {
    let mut key = String::from("tree-sitter-v23\n");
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
    pub links: Vec<crate::modules::Link>,
    compressed: bool,
    context: TagsContext,
    configs: BTreeMap<Language, Extractor>,
    source: Vec<u8>,
}

impl Worker {
    pub fn new(compressed: bool) -> Self {
        Self {
            compressed,
            links: Vec::new(),
            context: TagsContext::new(),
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
        let language = Language::from_ext(&blob.ext).context("unsupported extension")?;
        let extractor = match self.configs.entry(language) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(language.compile()?),
        };
        let config = match extractor {
            Extractor::Python(parser) => {
                return parser.collect(&self.source, blob.id, tags, &mut self.links);
            }
            Extractor::TypeScript(parser) => {
                return parser.collect(&self.source, blob.id, tags, &mut self.links);
            }
            Extractor::Go(parser) => {
                return parser.collect(
                    &self.source,
                    blob.id,
                    tags,
                    &mut self.links,
                    self.compressed,
                );
            }
            Extractor::Rust(parser) => {
                return parser.collect(
                    &self.source,
                    blob.id,
                    tags,
                    self.compressed,
                    &mut self.links,
                );
            }
            Extractor::Java(parser) => {
                return parser.collect(&self.source, blob.id, tags, &mut self.links);
            }
            Extractor::CFamily(parser) => return parser.collect(&self.source, blob.id, tags),
            Extractor::Tags(config) => config,
        };
        // Keep recoverable tags even if the syntax tree contains error nodes.
        let (iter, _) = self.context.generate_tags(config, &self.source, None)?;
        for tag in iter {
            let tag = tag?;
            let name = std::str::from_utf8(&self.source[tag.name_range])?;
            if !name.is_empty() {
                let line = u32::try_from(tag.span.start.row + 1)?;
                tags.entry((name.to_owned(), tag.is_definition, blob.id))
                    .or_default()
                    .push(line);
            }
        }
        Ok(())
    }
}

pub fn reverse_path(name: &str) -> String {
    name.rsplit("::").collect::<Vec<_>>().join("::")
}

// These bytes cannot occur in Rust identifiers. Keep file-level definitions
// and compressed suffix aliases distinct from exact file-relative paths.
pub const FILE_ITEM: char = '\u{1f}';
pub const SUFFIX: char = '\u{1e}';
