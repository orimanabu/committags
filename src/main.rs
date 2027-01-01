mod blocks;
mod cache;
mod cpp_search;
mod ctags;
mod deferred;
mod dictionary;
mod go_search;
mod java_search;
mod lexer;
mod lines;
mod modules;
mod parser;
mod scoped_search;
mod snapshot;
mod syntax;
mod ts_workspace;
mod type_resolution;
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
    /// Report C++ resolution limits on stderr for qualified reference queries
    #[arg(long, global = true)]
    cpp_diagnostics: bool,
    /// Also search the Git tree root for quoted C++ includes
    #[arg(long, global = true)]
    cpp_include_root: bool,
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
    let rust_paths_changed = plan
        .changes
        .iter()
        .any(|c| c.path.ends_with(".rs") && c.invalidate != c.oid.is_some());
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
    if parser.mode == parser::Mode::TreeSitter {
        modules::index_routes(tx, id, plan.base, rust_paths_changed)?;
    }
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
    let search = Search {
        db: &tx,
        id,
        compressed: cli.zstd,
        cpp_diagnostics: cli.cpp_diagnostics,
        cpp_include_root: cli.cpp_include_root,
        jobs,
        tree_sitter: cli.parser == parser::Mode::TreeSitter,
    };
    let hits = match cli.command {
        Action::Index => Vec::new(),
        Action::Cache(_) => unreachable!(),
        Action::Def { symbol } => search.run(&symbol, true)?,
        Action::Ref { symbol } => search.run(&symbol, false)?,
    };
    tx.commit()?;
    for (path, lines) in hits {
        for line in lines {
            println!("{path}:{line}");
        }
    }
    Ok(())
}

struct Search<'a> {
    cpp_diagnostics: bool,
    cpp_include_root: bool,
    db: &'a Connection,
    id: i64,
    compressed: bool,
    jobs: usize,
    tree_sitter: bool,
}

type Hits = Vec<(String, Vec<u32>)>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lookup {
    Normal,
    FileDefinition,
    // The module graph has already verified a definition in the caller's crate.
    ImportedCall,
}

impl Search<'_> {
    fn run(&self, symbol: &str, def: bool) -> Result<Hits> {
        self.db
            .execute_batch("CREATE TEMP TABLE matches(blob INTEGER,line BLOB,def INTEGER)")?;
        if !self.tree_sitter {
            return self.lookup(symbol, def, Lookup::Normal);
        }
        if symbol.contains([
            type_resolution::INTERNAL,
            syntax::FILE_ITEM,
            syntax::SUFFIX,
            syntax::go::GO,
            syntax::go::INTERFACE,
        ]) {
            return Ok(Vec::new());
        }
        let rooted = symbol.starts_with("crate::");
        let mut hits = if scoped_search::file_symbol(symbol).is_some() {
            scoped_search::search(self.db, self.id, symbol, def)?
        } else if symbol.contains('.') && !symbol.contains("::") {
            let mut hits = go_search::search(self, symbol, def)?;
            hits.extend(java_search::search(self, symbol, def)?);
            hits.extend(scoped_search::search(self.db, self.id, symbol, def)?);
            hits
        } else if rooted {
            Vec::new()
        } else {
            self.lookup(symbol, def, Lookup::Normal)?
        };
        if !def && !rooted && symbol.contains("::") {
            hits.extend(cpp_search::references(self, symbol)?);
        }
        if symbol.contains("::") {
            let key = symbol.strip_prefix("crate::").unwrap_or(symbol);
            if rooted
                || key.matches("::").count() >= 2
                || key.starts_with(char::is_lowercase)
                || self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM rust_links WHERE name GLOB '@?*' AND name=?1)",
                    [format!("@{}", key.split("::").next().unwrap())],
                    |row| row.get::<_, bool>(0),
                )?
            {
                hits.extend(modules::exports::search(self, key, def)?);
            }
            let mut local_methods = Vec::new();
            let (definitions, callers) = modules::resolve(
                self.db,
                self.id,
                key,
                rooted,
                |relative| {
                    let found = self.lookup(relative, true, Lookup::FileDefinition)?;
                    if !def && relative != key && relative.contains("::") && !found.is_empty() {
                        local_methods.push((relative.to_owned(), found.clone()));
                    }
                    Ok(found)
                },
                !def,
            )?;
            if !def && key.contains("::") {
                hits.extend(modules::chained_references(self, key, rooted)?);
            }
            if def {
                hits.extend(definitions);
            } else if !callers.is_empty() && key.contains("::") {
                // A method called in its defining file can omit the file module.
                for (relative, files) in local_methods {
                    let local: std::collections::HashSet<_> = files
                        .iter()
                        .filter(|item| definitions.contains(item))
                        .map(|(file, _)| file)
                        .collect();
                    if !local.is_empty() {
                        hits.extend(
                            self.lookup(&relative, false, Lookup::ImportedCall)?
                                .into_iter()
                                .filter(|(file, _)| local.contains(file)),
                        );
                    }
                }
                // The definition was verified under a file-relative key. Look up
                // the full imported call path only in files of those targets.
                hits.extend(
                    self.lookup(key, false, Lookup::ImportedCall)?
                        .into_iter()
                        .filter(|(file, _)| callers.contains(Path::new(file))),
                );
            }
        }
        // A short name can match several owners, including on the same line.
        hits.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        hits.dedup_by(|later, earlier| {
            if later.0 != earlier.0 {
                return false;
            }
            earlier.1.append(&mut later.1);
            true
        });
        for (_, lines) in &mut hits {
            lines.sort_unstable();
            lines.dedup();
        }
        Ok(hits)
    }

    fn extra(&self, name: &str, def: bool) -> Result<()> {
        if self.compressed {
            blocks::lookup(self.db, name, def, self.jobs)?;
        } else {
            self.db.execute(
                "INSERT INTO matches
              SELECT t.blob,t.line,t.def FROM tag_ranges r CROSS JOIN ranged_tags t
              WHERE t.bucket=r.id AND t.symbol=? AND t.def>=?",
                params![name, def],
            )?;
        }
        Ok(())
    }

    fn range(&self, lower: String, upper: String, def: bool) -> Result<()> {
        self.db.execute(
            "INSERT INTO matches
             SELECT t.blob,t.line,t.def FROM tag_ranges r CROSS JOIN ranged_tags t
             WHERE t.bucket=r.id AND t.symbol>=? AND t.symbol<? AND t.def>=?",
            params![lower, upper, def],
        )?;
        Ok(())
    }

    fn lookup(&self, name: &str, def: bool, mode: Lookup) -> Result<Hits> {
        self.db.execute("DELETE FROM matches", [])?;
        let mut key = name.to_owned();
        if self.tree_sitter && mode == Lookup::Normal {
            cpp_search::lookup(self, name, def)?;
        }
        if self.tree_sitter {
            match name.matches("::").count() {
                0 if name.contains('.') => {}
                0 => {
                    let file_item = format!("{}{name}", syntax::FILE_ITEM);
                    if mode == Lookup::FileDefinition {
                        key = file_item;
                    } else {
                        self.extra(&file_item, true)?;
                        if !self.compressed {
                            let separator = syntax::go::GO;
                            let after = char::from_u32(separator as u32 + 1).unwrap();
                            self.range(
                                format!("{name}{separator}"),
                                format!("{name}{after}"),
                                def,
                            )?;
                        }
                    }
                }
                n => {
                    if !self.compressed {
                        key = syntax::reverse_path(name);
                    }
                    if n == 1 && mode == Lookup::Normal {
                        if self.compressed {
                            self.extra(&format!("{}{name}", syntax::SUFFIX), def)?;
                        } else {
                            // Range over the complete separator, not an identifier prefix.
                            self.range(format!("{key}::"), format!("{key}:;"), def)?;
                        }
                    }
                }
            }
        }
        if self.compressed {
            blocks::lookup(self.db, &key, def, self.jobs)?;
        }
        let mut stmt = self.db.prepare_cached(include_str!("search.sql"))?;
        let short =
            self.tree_sitter && !def && mode == Lookup::Normal && name.matches("::").count() == 1;
        let filter = if short {
            2
        } else {
            i32::from(mode == Lookup::ImportedCall)
        };
        let mut rows = stmt.query(params![self.id, key, def, filter])?;
        let mut hits = Vec::new();
        let mut fixture_roots = std::collections::HashSet::new();
        let mut regular = false;
        while let Some(row) = rows.next()? {
            let file: String = row.get(0)?;
            if short && row.get::<_, bool>(3)? {
                if let Some(root) = modules::fixture_root(&file) {
                    fixture_roots.insert(root.to_owned());
                } else {
                    regular = true;
                }
                continue;
            }
            hits.push((file, lines::unpack(row.get_ref(1)?)?));
        }
        if short && !regular {
            hits.retain(|(file, _)| {
                !file.ends_with(".rs")
                    || modules::fixture_root(file).is_some_and(|root| fixture_roots.contains(root))
            });
        }
        if self.tree_sitter && mode != Lookup::ImportedCall && name.contains("::") {
            hits.extend(modules::alias_hits(
                self,
                name,
                def,
                mode == Lookup::Normal,
            )?);
        }
        Ok(hits)
    }
}
