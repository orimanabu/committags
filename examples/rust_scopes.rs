//! Inspect file-local Rust call targets without modifying the tag index.
#[path = "../src/syntax/rust_scopes.rs"]
mod rust_scopes;
#[allow(dead_code)]
#[path = "../src/type_resolution.rs"]
mod type_resolution;
use anyhow::{Context, Result};
use rust_scopes::{Analysis, parser};
use tree_sitter::Parser;

fn main() -> Result<()> {
    let mut parser = parser()?;
    for path in std::env::args_os().skip(1) {
        let source = std::fs::read_to_string(&path)?;
        let analysis = Analysis::analyze(&mut parser, &source)?;
        for (line, target) in &analysis.calls {
            let target = target
                .as_deref()
                .filter(|s| !s.starts_with(type_resolution::INTERNAL));
            let def = analysis
                .unique(target)
                .map_or("-".into(), |n| n.to_string());
            println!(
                "{}\t{line}\t{}\t{def}",
                std::path::Path::new(&path).display(),
                target.unwrap_or("-")
            );
        }
    }
    Ok(())
}

impl<'a> Analysis<'a> {
    pub fn analyze(parser: &mut Parser, source: &'a str) -> Result<Self> {
        let tree = parser.parse(source, None).context("Rust parse failed")?;
        Ok(Self::from_root(tree.root_node(), source))
    }

    pub fn unique(&self, candidate: Option<&str>) -> Option<usize> {
        match self.definitions.get(candidate?)?.as_slice() {
            [line] => Some(*line),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(source: &str) -> Vec<Option<usize>> {
        let a = Analysis::analyze(&mut parser().unwrap(), source).unwrap();
        a.calls
            .iter()
            .map(|(_, target)| a.unique(target.as_deref()))
            .collect()
    }

    #[test]
    fn modules_receivers_and_forward_references() {
        let src = "fn f(a: &A, b: B) { left::run(); right::run(); a.run(); b.run(); }
mod left { pub fn run() {} }
mod right { pub fn run() {} }
struct A;
struct B;
impl A { fn run(&self) {} fn again(&self) { self.run(); Self::run(self); } }
impl B { fn run(&self) {} }";
        assert_eq!(lines(src), [2, 3, 6, 7, 6, 6].map(Some));
    }

    #[test]
    fn shadowing_starts_after_initialization_and_ends_at_block_exit() {
        let src = "fn run() -> fn() { || {} }
fn f() {
    { let run = run(); run(); }
    run();
    let closure = |run| run();
    run();
}";
        assert_eq!(lines(src), [Some(1), None, Some(1), None, Some(1)]);
    }

    #[test]
    fn ambiguous_and_unknown_targets_stay_unresolved() {
        let src = "#[cfg(unix)] fn run() {}
#[cfg(windows)] fn run() {}
fn f() { run(); let a = external(); a.run(); }";
        assert_eq!(lines(src), [None; 3]);
    }
}
