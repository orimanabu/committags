mod blocks;
mod cache;
mod ctags;
mod lexer;
mod lines;
mod parser;
mod snapshot;
mod syntax;
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use parser::{Blob, output};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{fs, path::Path, process::Command, time::Duration};

#[derive(Parser)]
#[command(version, about = "Search symbols in committed Git trees")]
struct Cli {
    #[arg(long, global = true, default_value = "HEAD")]
    rev: String,
    /// Choose the tag extractor
    #[arg(long, global = true, value_enum, default_value_t = parser::Mode::TreeSitter)]
    parser: parser::Mode,
    /// Use the separate experimental zstd cache
    #[arg(long, global = true)]
    zstd: bool,
    /// Target uncompressed block size in KiB
    #[arg(long,global=true,default_value_t=16,requires="zstd",value_parser=clap::value_parser!(u16).range(1..=1024))]
    block_kib: u16,
    /// Compression level for newly indexed blobs
    #[arg(long,global=true,default_value_t=3,requires="zstd",value_parser=clap::value_parser!(i32).range(1..=19))]
    zstd_level: i32,
    /// Maximum concurrent parser or block reader workers
    #[arg(short='j',long,global=true,value_parser=clap::value_parser!(u16).range(1..=64))]
    jobs: Option<u16>,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    #[command(subcommand)]
    Cache(cache::Cache),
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

fn index(
    tx: &Connection,
    tree: &str,
    parser: &parser::Config,
    jobs: usize,
    opt: Option<blocks::Options>,
) -> Result<i64> {
    let config = parser.key.as_str();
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
    let plan = snapshot::plan(tx, tree, config, parser)?;
    tx.execute(
        "INSERT INTO snapshots(tree,config) VALUES(?,?)",
        params![tree, config],
    )?;
    let id = tx.last_insert_rowid();
    let mut pending = Vec::new();
    if let Some(base) = plan.base {
        tx.execute("INSERT INTO deltas VALUES(?,?)", [id, base])?;
    }
    let changed = plan.changes.len();
    for change in plan.changes {
        let path = change.path;
        if change.invalidate {
            tx.prepare_cached("INSERT INTO invalidated VALUES(?,?)")?
                .execute(params![id, path])?;
        }
        let Some(oid) = change.oid else { continue };
        let ext = Path::new(&path)
            .extension()
            .and_then(|s| s.to_str())
            .context("missing extension")?;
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
                oid,
                ext: ext.into(),
            });
        }
        tx.prepare_cached("INSERT INTO files VALUES(?,?,?)")?
            .execute(params![id, blob, path])?;
    }
    parser::parse(tx, &pending, jobs, opt, parser.mode)?;
    let kind = if plan.base.is_some() { "delta" } else { "full" };
    eprintln!(
        "tree={tree} cached=false parsed={} kind={kind} entries={changed}",
        pending.len()
    );
    Ok(id)
}

fn open_db(common: &str, compressed: bool) -> Result<Connection> {
    let dir = Path::new(common).join("committags");
    fs::create_dir_all(&dir)?;
    let mut db = Connection::open(dir.join(if compressed {
        "zstd.sqlite3"
    } else {
        "metadata.sqlite3"
    }))?;
    db.busy_timeout(Duration::from_secs(60))?;
    db.execute_batch(include_str!("schema.sql"))?;
    db.execute_batch("PRAGMA mmap_size=268435456; PRAGMA cache_size=-32768;")?;
    if compressed {
        blocks::initialize(&mut db)?;
    }
    Ok(db)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let opt = cli.zstd.then_some(blocks::Options {
        bytes: usize::from(cli.block_kib) * 1024,
        level: cli.zstd_level,
    });
    // Cache maintenance must also work on an unborn branch.
    if let Action::Cache(action) = cli.command {
        let common = git(&["rev-parse", "--git-common-dir"])?;
        let mut db = open_db(common.trim_end_matches('\n'), cli.zstd)?;
        return cache::run(&mut db, action, opt);
    }
    ensure!(
        cli.parser != parser::Mode::Ctags || !matches!(cli.command, Action::Ref { .. }),
        "--parser ctags supports definitions only; ref is unavailable"
    );
    let (common, tree, mut config) = std::thread::scope(|scope| -> Result<_> {
        let probe = scope.spawn(|| parser::config(cli.parser));
        let output = git(&[
            "rev-parse",
            "--git-common-dir",
            "--verify",
            "--end-of-options",
            &format!("{}^{{tree}}", cli.rev),
        ])?;
        let (common, tree) = output
            .trim_end()
            .rsplit_once('\n')
            .context("missing Git tree")?;
        ensure!(
            !tree.is_empty() && tree.bytes().all(|x| x.is_ascii_hexdigit()),
            "invalid tree"
        );
        let config = probe
            .join()
            .map_err(|_| anyhow::anyhow!("configuration probe panicked"))??;
        Ok((common.to_owned(), tree.to_owned(), config))
    })?;
    let mut db = open_db(&common, cli.zstd)?;
    parser::complete_config(&db, cli.parser, &mut config.key)?;
    let available = std::thread::available_parallelism().map_or(1, usize::from);
    let workers = |limit| cli.jobs.map(usize::from).unwrap_or(available.min(limit));
    let jobs = workers(4);
    let parse_jobs = match cli.parser {
        parser::Mode::Global
        | parser::Mode::GlobalPygments
        | parser::Mode::Ctags
        | parser::Mode::CtagsHybrid => jobs,
        parser::Mode::TreeSitter => workers(6),
    };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id = index(&tx, &tree, &config, parse_jobs, opt)?;
    tx.execute(
        "INSERT OR REPLACE INTO visits SELECT ?1,coalesce(max(sequence),0)+1 FROM visits
        HAVING ?1 IS NOT (SELECT snapshot FROM visits ORDER BY sequence DESC LIMIT 1)",
        [id],
    )?;
    let hits = match cli.command {
        Action::Index => Vec::new(),
        Action::Cache(_) => unreachable!(),
        Action::Def { symbol } => search(&tx, id, symbol, true, cli.zstd, jobs)?,
        Action::Ref { symbol } => search(&tx, id, symbol, false, cli.zstd, jobs)?,
    };
    tx.commit()?;
    for (path, lines) in hits {
        for line in lines {
            println!("{path}:{line}");
        }
    }
    Ok(())
}

fn search(
    db: &Connection,
    id: i64,
    symbol: String,
    def: bool,
    compressed: bool,
    jobs: usize,
) -> Result<Vec<(String, Vec<u32>)>> {
    let mut hits = Vec::new();
    db.execute_batch("CREATE TEMP TABLE matches(blob INTEGER,line BLOB,def INTEGER)")?;
    if compressed {
        blocks::lookup(db, &symbol, def, jobs)?;
    }
    let mut stmt = db.prepare(include_str!("search.sql"))?;
    let mut rows = stmt.query(params![id, symbol, def])?;
    while let Some(row) = rows.next()? {
        hits.push((row.get(0)?, lines::unpack(row.get_ref(1)?)?));
    }
    Ok(hits)
}
