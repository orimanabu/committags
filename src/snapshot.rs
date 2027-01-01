use crate::{git, parser::Config};
use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::{Component, Path, PathBuf};

// Layered queries bind the selected snapshot to ?1. A delta replaces or
// removes base paths, even when the same blob survives at another path.
pub(crate) const LAYERS: &str = "WITH layers(id) AS (
    SELECT ?1 UNION ALL SELECT base FROM deltas WHERE snapshot=?1
)";

macro_rules! visible_file {
    () => {
        "f.snapshot=layers.id AND (layers.id=?1 OR NOT EXISTS (
            SELECT 1 FROM invalidated i WHERE i.snapshot=?1 AND i.path=f.path))"
    };
}
pub(crate) const VISIBLE: &str = visible_file!();
pub(crate) const ACTIVE: &str = concat!(" AND f.blob=t.blob AND ", visible_file!());

// Interpret source paths lexically within the Git tree. Neither the working
// directory nor symlinks on disk participate in module or include resolution.
pub(crate) fn join(dir: &Path, relative: impl AsRef<Path>) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for part in dir.components().chain(relative.as_ref().components()) {
        match part {
            Component::Normal(name) => path.push(name),
            Component::CurDir => {}
            Component::ParentDir if path.pop() => {}
            _ => return None,
        }
    }
    Some(path)
}

pub struct Change {
    pub path: String,
    pub oid: Option<String>,
    pub invalidate: bool,
}

pub struct Plan {
    pub base: Option<i64>,
    pub changes: Vec<Change>,
}

fn supported(path: &str, parser: &Config) -> bool {
    if parser.mode == crate::parser::Mode::TreeSitter
        && (crate::ts_workspace::is_manifest(Path::new(path))
            || Path::new(path)
                .file_name()
                .is_some_and(|n| n == "Cargo.toml" || n == "go.mod"))
    {
        return true;
    }
    Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| parser.supports(ext))
}

fn full(tree: &str, parser: &Config) -> Result<Plan> {
    let mut changes = Vec::new();
    let listing = git(&["ls-tree", "-rz", tree])?;
    for entry in listing.split_terminator('\0') {
        let (meta, path) = entry.split_once('\t').context("invalid Git tree")?;
        if meta.starts_with("100") && supported(path, parser) {
            let oid = meta.split_whitespace().last().context("missing blob id")?;
            changes.push(Change {
                path: path.into(),
                oid: Some(oid.into()),
                invalidate: false,
            });
        }
    }
    Ok(Plan {
        base: None,
        changes,
    })
}

fn diff(base: &str, tree: &str, parser: &Config) -> Result<Vec<Change>> {
    let raw = git(&[
        "diff-tree",
        "-r",
        "--raw",
        "-z",
        "--no-renames",
        "--no-abbrev",
        "--no-commit-id",
        base,
        tree,
        "--",
    ])?;
    let mut entries = raw.split_terminator('\0');
    let mut changes = Vec::new();
    while let Some(meta) = entries.next() {
        let path = entries.next().context("missing diff path")?;
        if !supported(path, parser) {
            continue;
        }
        let mut fields = meta.trim_start_matches(':').split_whitespace();
        let old = fields
            .next()
            .context("missing old mode")?
            .starts_with("100");
        let new = fields
            .next()
            .context("missing new mode")?
            .starts_with("100");
        let before = fields.next().context("missing old oid")?;
        let after = fields.next().context("missing new oid")?;
        // Ignore executable-bit changes and transitions between non-source objects.
        if old == new && (!old || before == after) {
            continue;
        }
        changes.push(Change {
            path: path.into(),
            oid: new.then(|| after.into()),
            invalidate: old,
        });
    }
    Ok(changes)
}

pub fn plan(db: &Connection, tree: &str, config: i64, parser: &Config) -> Result<Plan> {
    let mut stmt = db.prepare(
        "SELECT id,tree FROM snapshots s WHERE config=? AND NOT EXISTS
        (SELECT 1 FROM deltas WHERE snapshot=s.id) ORDER BY id DESC",
    )?;
    let mut rows = stmt.query([config])?;
    let mut best: Option<Plan> = None;
    while let Some(row) = rows.next()? {
        let base: String = row.get(1)?;
        // A cached tree can outlive its Git objects after pruning.
        if base.len() != tree.len() || !base.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let changes = match diff(&base, tree, parser) {
            Ok(changes) => changes,
            Err(_) if git(&["cat-file", "-e", &base]).is_err() => continue,
            Err(err) => return Err(err),
        };
        if best
            .as_ref()
            .is_none_or(|p| changes.len() < p.changes.len())
        {
            best = Some(Plan {
                base: Some(row.get(0)?),
                changes,
            });
        }
        if best.as_ref().is_some_and(|p| p.changes.is_empty()) {
            break;
        }
    }
    if let Some(plan) = best {
        // Cache the size once, including for full snapshots created by Phase 1.
        db.execute(
            "INSERT INTO full_sizes SELECT ?1, (SELECT count(*) FROM files WHERE snapshot=?1)
                    WHERE NOT EXISTS (SELECT 1 FROM full_sizes WHERE snapshot=?1)",
            [plan.base],
        )?;
        let count: usize = db.query_row(
            "SELECT file_count FROM full_sizes WHERE snapshot=?",
            [plan.base],
            |r| r.get(0),
        )?;
        let removed = plan.changes.iter().filter(|c| c.invalidate).count();
        let written = plan.changes.iter().filter(|c| c.oid.is_some()).count();
        let target_count = count
            .checked_sub(removed)
            .context("invalid base file count")?
            + written;
        if plan.changes.len() <= target_count / 8 {
            return Ok(plan);
        }
    }
    full(tree, parser)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_paths_stay_in_the_git_tree() {
        let dir = Path::new("pkg/src");
        assert_eq!(
            join(dir, ".././gen/a/../b.h").as_deref(),
            Some(Path::new("pkg/gen/b.h"))
        );
        assert_eq!(join(dir, "../..").as_deref(), Some(Path::new("")));
        for invalid in ["../../../x", "/outside", "a/../../../../x"] {
            assert!(join(dir, invalid).is_none());
        }
        assert!(join(Path::new("../base"), "local").is_none());
    }
}
