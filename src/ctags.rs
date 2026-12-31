//! Definition extraction using the Universal Ctags executable.
use crate::parser::{Blob, Tags, output, tag_output};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    process::Command,
};

fn command() -> Command {
    let mut cmd = Command::new("ctags");
    cmd.arg("--options=NONE").env("LC_ALL", "C");
    cmd
}

pub fn config() -> Result<(String, HashSet<String>)> {
    let version = output(command().arg("--version")).context("Universal Ctags is required")?;
    ensure!(
        version.starts_with("Universal Ctags"),
        "expected Universal Ctags on PATH"
    );
    let maps = output(command().args(["--with-list-header=no", "--list-map-extensions"]))?;
    // The blob cache preserves only the final extension, not the original path.
    let extensions: HashSet<_> = maps
        .lines()
        .filter_map(|row| row.split_whitespace().nth(1))
        .filter(|ext| !ext.contains(['.', '/', '\\']))
        .map(str::to_owned)
        .collect();
    ensure!(
        !extensions.is_empty(),
        "no Universal Ctags extensions found"
    );
    Ok((format!("universal-ctags-v1\n{version}\n{maps}"), extensions))
}

pub fn definitions(dir: &Path, filenames: &[String], blobs: &[&Blob]) -> Result<Tags> {
    // Format 1 with numeric addresses emits name, filename and line only.
    let data = tag_output(
        command()
            .current_dir(dir)
            .args(["--format=1", "--sort=no", "--extras=-rp", "-n", "-f", "-"])
            .args(filenames),
    )?;
    let ids: HashMap<_, _> = filenames
        .iter()
        .zip(blobs)
        .map(|(name, b)| (name.as_str(), b.id))
        .collect();
    let mut tags = Tags::new();
    for row in data.lines() {
        let mut fields = row.rsplitn(3, '\t');
        let line: u32 = fields.next().context("missing ctags line")?.parse()?;
        let path = fields.next().context("missing ctags path")?;
        let symbol = fields.next().context("missing ctags symbol")?;
        let id = *ids.get(path).context("unexpected ctags path")?;
        ensure!(line > 0 && !symbol.is_empty(), "invalid ctags record");
        tags.entry((symbol.to_owned(), true, id))
            .or_default()
            .push(line);
    }
    Ok(tags)
}
