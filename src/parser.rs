use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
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

pub fn config() -> Result<String> {
    let dir = tempfile::tempdir()?;
    let mut key = String::from("v1");
    for (name, arg) in [
        ("global", "--version"),
        ("gtags", "--version"),
        ("gtags", "--config"),
    ] {
        key.push_str(&output(tool(name).current_dir(dir.path()).arg(arg))?);
    }
    Ok(key)
}

pub struct Blob {
    pub id: i64,
    pub oid: String,
    pub ext: String,
}

type Tags = BTreeMap<(String, bool, i64), Vec<u32>>;

pub fn parse(db: &Connection, blobs: &[Blob], jobs: usize) -> Result<()> {
    const BATCH: usize = 128;
    let mut insert = db.prepare("INSERT INTO tags VALUES(?,?,?,?)")?;
    for group in blobs.chunks(BATCH * jobs) {
        std::thread::scope(|scope| -> Result<()> {
            let workers: Vec<_> = group
                .chunks(BATCH)
                .map(|batch| scope.spawn(move || parse_batch(batch)))
                .collect();
            for worker in workers {
                let tags = worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("parser worker panicked"))??;
                for ((symbol, def, id), mut lines) in tags {
                    insert.execute(rusqlite::params![
                        symbol,
                        def,
                        id,
                        crate::lines::pack(&mut lines)
                    ])?;
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn parse_batch(blobs: &[Blob]) -> Result<Tags> {
    let dir = tempfile::tempdir()?;
    let mut git = Command::new("git")
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = git.stdin.take().unwrap();
    let mut reader = BufReader::new(git.stdout.take().unwrap());
    for b in blobs {
        writeln!(input, "{}", b.oid)?;
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let size: u64 = header
            .trim_end()
            .strip_prefix(&format!("{} blob ", b.oid))
            .context("missing Git blob")?
            .parse()?;
        let mut file = File::create(dir.path().join(format!("{}.{}", b.id, b.ext)))?;
        ensure!(
            std::io::copy(&mut reader.by_ref().take(size), &mut file)? == size,
            "short Git blob"
        );
        let mut end = [0];
        reader.read_exact(&mut end)?;
        ensure!(end[0] == b'\n', "invalid Git batch response");
    }
    drop(input);
    ensure!(git.wait()?.success(), "git cat-file failed");
    output(tool("gtags").current_dir(dir.path()))?;
    let mut tags = Tags::new();
    for kind in ["-d", "-rs"] {
        let data =
            output(
                tool("global")
                    .current_dir(dir.path())
                    .args(["--result=ctags", kind, ".*"]),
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
    Ok(tags)
}
