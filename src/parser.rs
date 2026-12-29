use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use std::{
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

pub fn parse(db: &Connection, blobs: &[Blob]) -> Result<()> {
    if blobs.is_empty() {
        return Ok(());
    }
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
    let mut insert = db.prepare("INSERT OR IGNORE INTO tags VALUES(?,?,?,?)")?;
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
            let line: i64 = fields.next().context("missing line")?.parse()?;
            insert.execute(rusqlite::params![symbol, kind == "-d", id, line])?;
        }
    }
    Ok(())
}
