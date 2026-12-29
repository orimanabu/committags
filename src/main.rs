mod parser;
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use parser::{Blob, output};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{fs, path::Path, process::Command, time::Duration};

#[derive(Parser)]
#[command(version, about = "Search C/C++ symbols in committed Git trees")]
struct Cli {
    #[arg(long, global = true, default_value = "HEAD")]
    rev: String,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Build or reuse the index for a revision
    Index,
    /// Find definitions by exact name
    Def { symbol: String },
    /// Find references to a defined symbol
    Ref { symbol: String },
}

fn git(args: &[&str]) -> Result<String> {
    output(Command::new("git").args(args))
}

fn index(db: &mut Connection, tree: &str, config: &str) -> Result<i64> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("INSERT OR IGNORE INTO configs(value) VALUES(?)", [config])?;
    let config: i64 = tx.query_row("SELECT id FROM configs WHERE value=?", [config], |r| {
        r.get(0)
    })?;
    if let Some(id) = tx
        .query_row(
            "SELECT id FROM snapshots WHERE tree=? AND config=?",
            params![tree, config],
            |r| r.get(0),
        )
        .optional()?
    {
        eprintln!("tree={tree} cached=true parsed=0");
        return Ok(id);
    }
    tx.execute(
        "INSERT INTO snapshots(tree,config) VALUES(?,?)",
        params![tree, config],
    )?;
    let id = tx.last_insert_rowid();
    let mut pending = Vec::new();
    let listing = git(&["ls-tree", "-rz", tree])?;
    for entry in listing.split_terminator('\0') {
        let (meta, path) = entry.split_once('\t').context("invalid Git tree")?;
        if !meta.starts_with("100") {
            continue;
        }
        let Some(ext) = Path::new(path).extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if !matches!(
            ext,
            "c" | "c++" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "C" | "H"
        ) {
            continue;
        }
        let oid = meta.split_whitespace().last().context("missing blob id")?;
        let key = params![oid, ext, config];
        let added = tx
            .prepare_cached("INSERT OR IGNORE INTO blobs(oid,ext,config) VALUES(?,?,?)")?
            .execute(key)?;
        let blob = tx
            .prepare_cached("SELECT id FROM blobs WHERE oid=? AND ext=? AND config=?")?
            .query_row(key, |r| r.get(0))?;
        if added == 1 {
            pending.push(Blob {
                id: blob,
                oid: oid.into(),
                ext: ext.into(),
            });
        }
        tx.prepare_cached("INSERT INTO files VALUES(?,?,?)")?
            .execute(params![id, blob, path])?;
    }
    for batch in pending.chunks(1024) {
        parser::parse(&tx, batch)?;
    }
    tx.commit()?;
    eprintln!("tree={tree} cached=false parsed={}", pending.len());
    Ok(id)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let tree = git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{}^{{tree}}", cli.rev),
    ])?;
    let tree = tree.trim();
    ensure!(tree.bytes().all(|x| x.is_ascii_hexdigit()), "invalid tree");
    let common = git(&["rev-parse", "--git-common-dir"])?;
    let dir = Path::new(common.trim_end_matches('\n')).join("committags");
    fs::create_dir_all(&dir)?;
    let mut db = Connection::open(dir.join("metadata.sqlite3"))?;
    db.busy_timeout(Duration::from_secs(60))?;
    db.execute_batch(include_str!("schema.sql"))?;
    let id = index(&mut db, tree, &parser::config()?)?;
    let (symbol, def) = match cli.command {
        Action::Index => return Ok(()),
        Action::Def { symbol } => (symbol, true),
        Action::Ref { symbol } => (symbol, false),
    };
    let mut stmt = db.prepare(
        "SELECT f.path,t.line FROM tags t JOIN files f ON f.blob=t.blob
        WHERE f.snapshot=?1 AND t.symbol=?2 AND t.def=?3 AND (?3 OR EXISTS(
        SELECT 1 FROM tags d JOIN files g ON g.blob=d.blob
        WHERE g.snapshot=?1 AND d.symbol=?2 AND d.def=1))
        ORDER BY f.path,t.line",
    )?;
    let mut rows = stmt.query(params![id, symbol, def])?;
    while let Some(row) = rows.next()? {
        println!("{}:{}", row.get::<_, String>(0)?, row.get::<_, i64>(1)?);
    }
    Ok(())
}
