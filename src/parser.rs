use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub fn output(cmd: &mut Command) -> Result<String> {
    let result = cmd.output().with_context(|| format!("running {cmd:?}"))?;
    ensure!(
        result.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}

fn tool(name: &str) -> Command {
    let mut c = Command::new(name);
    for key in [
        "GTAGSROOT",
        "GTAGSDBPATH",
        "GTAGSLIBPATH",
        "GTAGSOBJDIR",
        "GTAGSOBJDIRPREFIX",
        "GTAGSCONF",
        "GTAGSLABEL",
        "GTAGS_OPTIONS",
        "GLOBAL_OPTIONS",
        "GTAGSFORCECPP",
        "GTAGSFORCEENDBLOCK",
    ] {
        c.env_remove(key);
    }
    c.env("LC_ALL", "C");
    c
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Mode {
    Global,
    TreeSitter,
}

pub fn config(mode: Mode) -> Result<String> {
    if mode == Mode::TreeSitter {
        return Ok(crate::syntax::config());
    }
    let dir = tempfile::tempdir()?;
    let mut key = String::from("v1");
    let commands = [
        ("global", "--version"),
        ("gtags", "--version"),
        ("gtags", "--config"),
    ];
    // Preserve the cache key order even if the probes finish out of order.
    std::thread::scope(|scope| -> Result<()> {
        let path = dir.path();
        let probes = commands
            .map(|(name, arg)| scope.spawn(move || output(tool(name).current_dir(path).arg(arg))));
        for probe in probes {
            key.push_str(
                &probe
                    .join()
                    .map_err(|_| anyhow::anyhow!("configuration probe panicked"))??,
            );
        }
        Ok(())
    })?;
    Ok(key)
}

pub struct Blob {
    pub id: i64,
    pub oid: String,
    pub ext: String,
}

pub(crate) type Tags = BTreeMap<(String, bool, i64), Vec<u32>>;
enum Batch {
    Rows(Tags),
    Blocks(Vec<crate::blocks::Block>),
}

pub fn parse(
    db: &Connection,
    blobs: &[Blob],
    jobs: usize,
    opt: Option<crate::blocks::Options>,
    mode: Mode,
) -> Result<()> {
    let start = Instant::now();
    let mut waits = Duration::ZERO;
    let mut writes = Duration::ZERO;
    let mut git_time = Duration::ZERO;
    let mut parsing = Duration::ZERO;
    let mut count = 0;
    let mut directory = crate::blocks::Directory::default();
    const BATCH: usize = 128;
    const RANGE: i64 = 1024;
    if opt.is_none() {
        let mut add_range = db.prepare("INSERT OR IGNORE INTO tag_ranges VALUES(?)")?;
        // Register each range once, even when batches complete out of order.
        let mut ranges = blobs.iter().map(|b| (b.id - 1) / RANGE).collect::<Vec<_>>();
        ranges.dedup();
        for bucket in ranges {
            add_range.execute([bucket])?;
        }
    }
    let mut insert = db.prepare("INSERT INTO ranged_tags VALUES(?,?,?,?,?)")?;
    // A rendezvous channel bounds memory while allowing the next batch to start
    // as soon as the writer takes ownership of the previous one.
    let batches = std::sync::Mutex::new(blobs.chunks(BATCH));
    std::thread::scope(|scope| -> Result<()> {
        let (sender, receiver) = std::sync::mpsc::sync_channel(0);
        for _ in 0..jobs.min(blobs.len().div_ceil(BATCH)) {
            let sender = sender.clone();
            let batches = &batches;
            scope.spawn(move || {
                let mut syntax = (mode == Mode::TreeSitter).then(crate::syntax::Worker::new);
                loop {
                    let next = batches.lock().unwrap().next();
                    let Some(batch) = next else { break };
                    let result = match &mut syntax {
                        Some(worker) => worker.parse_batch(batch),
                        None => parse_batch(batch),
                    };
                    let parsed = result.and_then(|(tags, g, p)| -> Result<_> {
                        let count = tags.len();
                        let start = Instant::now();
                        let data = match opt {
                            Some(opt) => {
                                Batch::Blocks(crate::blocks::encode(tags, batch[0].id, opt)?)
                            }
                            None => Batch::Rows(tags),
                        };
                        Ok((data, g, p + start.elapsed(), count))
                    });
                    if sender.send(parsed).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        let mut wait = Instant::now();
        for result in receiver {
            waits += wait.elapsed();
            let (data, g, p, rows) = result?;
            git_time += g;
            parsing += p;
            let write = Instant::now();
            count += rows;
            match data {
                Batch::Blocks(blocks) => directory.store(db, blocks)?,
                Batch::Rows(tags) => {
                    for ((symbol, def, id), mut lines) in tags {
                        let bucket = (id - 1) / RANGE;
                        insert.execute(rusqlite::params![
                            bucket,
                            symbol,
                            def,
                            id,
                            crate::lines::pack(&mut lines)
                        ])?;
                    }
                }
            }
            writes += write.elapsed();
            wait = Instant::now();
        }
        Ok(())
    })?;
    let publish = Instant::now();
    directory.publish(db)?;
    writes += publish.elapsed();
    if std::env::var_os("COMMITTAGS_PROFILE").is_some() {
        eprintln!(
            "pipeline={:.3?} wait={waits:.3?} sqlite_insert={writes:.3?} rows={count} git_workers={git_time:.3?} parser_workers={parsing:.3?}",
            start.elapsed()
        );
    }
    Ok(())
}

fn parse_batch(blobs: &[Blob]) -> Result<(Tags, Duration, Duration)> {
    let start = Instant::now();
    let dir = tempfile::tempdir()?;
    // global -f requires registered source paths. Build GPATH with empty
    // placeholders so gtags never builds a second full symbol index.
    let filenames: Vec<_> = blobs
        .iter()
        .map(|b| format!("{}.{}", b.id, b.ext))
        .collect();
    for name in &filenames {
        File::create(dir.path().join(name))?;
    }
    output(tool("gtags").current_dir(dir.path()))?;
    let setup = start.elapsed();
    let fetch = Instant::now();
    read_blobs(blobs, |b, reader| {
        let mut file = File::create(dir.path().join(format!("{}.{}", b.id, b.ext)))?;
        std::io::copy(reader, &mut file)?;
        Ok(())
    })?;
    let git_time = fetch.elapsed();
    let parsing = Instant::now();
    let mut tags = Tags::new();
    for kind in ["-d", "-rs"] {
        let data = output(
            tool("global")
                .current_dir(dir.path())
                .args(["--result=ctags", "-f", kind])
                .args(&filenames),
        )?;
        for row in data.lines() {
            let mut fields = row.split('\t');
            let symbol = fields.next().unwrap();
            let path = fields
                .next()
                .context("missing tag path")?
                .trim_start_matches("./");
            let id: i64 = path
                .split_once('.')
                .context("invalid tag path")?
                .0
                .parse()?;
            let line: u32 = fields.next().context("missing line")?.parse()?;
            ensure!(line > 0, "invalid line number");
            tags.entry((symbol.to_owned(), kind == "-d", id))
                .or_default()
                .push(line);
        }
    }
    Ok((tags, git_time, setup + parsing.elapsed()))
}

pub(crate) fn read_blobs(
    blobs: &[Blob],
    mut consume: impl FnMut(&Blob, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let mut git = Command::new("git")
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = git.stdin.take().unwrap();
    let mut reader = BufReader::new(git.stdout.take().unwrap());
    let result = (|| -> Result<()> {
        for b in blobs {
            writeln!(input, "{}", b.oid)?;
            let mut header = String::new();
            reader.read_line(&mut header)?;
            let size: u64 = header
                .trim_end()
                .strip_prefix(&format!("{} blob ", b.oid))
                .context("missing Git blob")?
                .parse()?;
            let mut content = reader.by_ref().take(size);
            consume(b, &mut content)?;
            ensure!(content.limit() == 0, "short Git blob");
            let mut end = [0];
            reader.read_exact(&mut end)?;
            ensure!(end[0] == b'\n', "invalid Git batch response");
        }
        Ok(())
    })();
    drop(input);
    drop(reader);
    let status = git.wait()?;
    result?;
    ensure!(status.success(), "git cat-file failed");
    Ok(())
}
