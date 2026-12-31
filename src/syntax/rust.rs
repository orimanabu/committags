//! Run both the simple tag query and scope analysis on a single syntax tree.
use super::rust_scopes::{Analysis, parser};
use crate::parser::Tags;
use anyhow::{Context, Result};
use tree_sitter::{Parser, Query, QueryCursor, StreamingIterator};

pub(super) struct Extractor {
    parser: Parser,
    query: Query,
    cursor: QueryCursor,
}

impl Extractor {
    pub(super) fn new() -> Result<Self> {
        let source = [tree_sitter_rust::TAGS_QUERY, super::RUST].join("\n");
        Ok(Self {
            parser: parser()?,
            query: Query::new(&tree_sitter_rust::LANGUAGE.into(), &source)?,
            cursor: QueryCursor::new(),
        })
    }

    pub(super) fn collect(
        &mut self,
        source: &[u8],
        id: i64,
        tags: &mut Tags,
        compressed: bool,
        links: &mut Vec<crate::modules::Link>,
    ) -> Result<()> {
        let tree = self
            .parser
            .parse(source, None)
            .context("Rust parse cancelled")?;
        let root = tree.root_node();
        let names = self.query.capture_names();
        let mut matches = self.cursor.matches(&self.query, root, source);
        while let Some(m) = matches.next() {
            let captures = m.captures();
            let Some(name) = captures.iter().find(|c| names[c.index as usize] == "name") else {
                continue;
            };
            let text = std::str::from_utf8(&source[name.node.byte_range()])?;
            if !text.is_empty() {
                let def = captures
                    .iter()
                    .any(|c| names[c.index as usize].starts_with("definition."));
                let file_item = def
                    && name
                        .node
                        .parent()
                        .and_then(|p| p.parent())
                        .is_some_and(|n| n.kind() == "source_file");
                let symbol = if file_item {
                    format!("{}{text}", super::FILE_ITEM)
                } else {
                    text.to_owned()
                };
                tags.entry((symbol, def, id))
                    .or_default()
                    .push(u32::try_from(name.node.start_position().row + 1)?);
            }
        }
        let Ok(source) = std::str::from_utf8(source) else {
            return Ok(());
        };
        crate::modules::declarations(root, source, id, links);
        let analysis = Analysis::from_root(root, source);
        // Only compressed blocks need explicit suffixes for exact Bloom lookups.
        let mut add = |name: &str, def: bool, line: usize| -> Result<()> {
            let Some((owner, _)) = name.rsplit_once("::") else {
                return Ok(());
            };
            let line = u32::try_from(line)?;
            if !compressed {
                tags.entry((super::reverse_path(name), def, id))
                    .or_default()
                    .push(line);
                return Ok(());
            }
            tags.entry((name.to_owned(), def, id))
                .or_default()
                .push(line);
            if let Some((prefix, _)) = owner.rsplit_once("::") {
                tags.entry((
                    format!("{}{}", super::SUFFIX, &name[prefix.len() + 2..]),
                    def,
                    id,
                ))
                .or_default()
                .push(line);
            }
            Ok(())
        };
        for (name, lines) in analysis.definitions {
            for line in lines {
                add(&name, true, line)?;
            }
        }
        let mut sites = crate::deferred::Sites::default();
        for (line, target) in analysis.calls {
            if let Some(name) = target {
                if name.starts_with(crate::type_resolution::INTERNAL) {
                    sites.record(&name, u32::try_from(line)?);
                } else {
                    add(&name, false, line)?;
                }
            }
        }
        sites.store('r', id, &analysis.returns, links);
        Ok(())
    }
}
