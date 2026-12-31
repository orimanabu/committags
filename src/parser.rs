use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    process::{ChildStdin, ChildStdout, Command, Stdio},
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

const MAX_BLOBS: usize = 128;
const MAX_BYTES: u64 = 8 * 1024 * 1024;

fn blob_sizes(blobs: &[Blob]) -> Result<Vec<u64>> {
    let mut git = Command::new("git")
        .args(["cat-file", "--batch-check=%(objectsize)", "--buffer"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = std::io::BufWriter::new(git.stdin.take().unwrap());
    // Drain stdout concurrently so neither pipe can block the other.
    let output = std::thread::scope(|scope| -> Result<_> {
        let writer = scope.spawn(move || {
            for blob in blobs {
                writeln!(input, "{}", blob.oid)?;
            }
            input.flush()
        });
        let output = git.wait_with_output()?;
        writer.join().unwrap()?;
        Ok(output)
    })?;
    ensure!(output.status.success(), "git cat-file --batch-check failed");
    let sizes = std::str::from_utf8(&output.stdout)?
        .lines()
        .map(str::parse)
        .collect::<Result<Vec<u64>, _>>()
        .context("invalid Git blob size")?;
    ensure!(sizes.len() == blobs.len(), "missing Git blob sizes");
    Ok(sizes)
}

fn split_batches<'a>(blobs: &'a [Blob], sizes: &[u64]) -> Vec<&'a [Blob]> {
    let mut batches = Vec::new();
    let mut start = 0;
    let mut bytes = 0u64;
    for (i, &size) in sizes.iter().enumerate() {
        // Compressed blocks use seven bits for the offset from the first ID.
        if i > start
            && (blobs[i].id - blobs[start].id >= MAX_BLOBS as i64
                || bytes.saturating_add(size) > MAX_BYTES)
        {
            batches.push(&blobs[start..i]);
            start = i;
            bytes = 0;
        }
        bytes += size;
    }
    if start < blobs.len() {
        batches.push(&blobs[start..]);
    }
    batches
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
    let sizing = Instant::now();
    let batches = if mode == Mode::TreeSitter && blobs.len() > 1 {
        split_batches(blobs, &blob_sizes(blobs)?)
    } else {
        blobs.chunks(MAX_BLOBS).collect()
    };
    let sizing = sizing.elapsed();
    let batch_count = batches.len();
    let workers = jobs.min(batch_count);
    let batches = std::sync::Mutex::new(batches.into_iter());
    std::thread::scope(|scope| -> Result<()> {
        // A rendezvous channel bounds memory while allowing the next batch to start
        // as soon as the writer takes ownership of the previous one.
        let (sender, receiver) = std::sync::mpsc::sync_channel(0);
        for _ in 0..workers {
            let sender = sender.clone();
            let batches = &batches;
            scope.spawn(move || {
                let result = with_reader(|git| {
                    let mut syntax = (mode == Mode::TreeSitter).then(crate::syntax::Worker::new);
                    loop {
                        let next = batches.lock().unwrap().next();
                        let Some(batch) = next else { break };
                        let (tags, g, p) = match &mut syntax {
                            Some(worker) => worker.parse_batch(git, batch),
                            None => parse_batch(git, batch),
                        }?;
                        let count = tags.len();
                        let start = Instant::now();
                        let data = match opt {
                            Some(opt) => {
                                Batch::Blocks(crate::blocks::encode(tags, batch[0].id, opt)?)
                            }
                            None => Batch::Rows(tags),
                        };
                        if sender
                            .send(Ok((data, g, p + start.elapsed(), count)))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(())
                });
                if let Err(error) = result {
                    let _ = sender.send(Err(error));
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
            "pipeline={:.3?} wait={waits:.3?} sqlite_insert={writes:.3?} rows={count} batches={batch_count} workers={workers} sizing={sizing:.3?} git_workers={git_time:.3?} parser_workers={parsing:.3?}",
            start.elapsed()
        );
    }
    Ok(())
}

fn parse_batch(git: &mut BlobReader, blobs: &[Blob]) -> Result<(Tags, Duration, Duration)> {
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
    git.read(blobs, |b, reader| {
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

pub(crate) struct BlobReader {
    input: ChildStdin,
    reader: BufReader<ChildStdout>,
}

impl BlobReader {
    pub(crate) fn read(
        &mut self,
        blobs: &[Blob],
        mut consume: impl FnMut(&Blob, &mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        let Self { input, reader } = self;
        // Keep one request ahead while parsing the current blob. The next
        // request is small enough to fit even if Git is blocked on stdout.
        let mut requests = blobs.iter();
        if let Some(first) = requests.next() {
            writeln!(input, "{}", first.oid)?;
        }
        for b in blobs {
            if let Some(next) = requests.next() {
                writeln!(input, "{}", next.oid)?;
            }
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
    }
}

fn with_reader(run: impl FnOnce(&mut BlobReader) -> Result<()>) -> Result<()> {
    let mut git = Command::new("git")
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    // Close both pipes before waiting, including on a partial read.
    let result = run(&mut BlobReader {
        input: git.stdin.take().unwrap(),
        reader: BufReader::new(git.stdout.take().unwrap()),
    });
    let status = git.wait()?;
    result?;
    ensure!(status.success(), "git cat-file failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_bound_bytes_and_id_offsets() {
        let mut blobs: Vec<_> = (1..=129)
            .map(|id| Blob {
                id,
                oid: String::new(),
                ext: String::new(),
            })
            .collect();
        let batches = split_batches(&blobs, &[1; 129]);
        assert_eq!(
            batches.iter().map(|b| b.len()).collect::<Vec<_>>(),
            [128, 1]
        );
        blobs[5].id = 133;
        let batches = split_batches(&blobs[..6], &[1, MAX_BYTES - 1, 1, MAX_BYTES + 1, 1, 1]);
        assert_eq!(
            batches.iter().map(|b| b.len()).collect::<Vec<_>>(),
            [2, 1, 1, 1, 1]
        );
    }
}
