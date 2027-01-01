use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    process::{ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

fn output_bytes(cmd: &mut Command) -> Result<Vec<u8>> {
    let result = cmd.output().with_context(|| format!("running {cmd:?}"))?;
    ensure!(
        result.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(result.stdout)
}

pub fn output(cmd: &mut Command) -> Result<String> {
    Ok(String::from_utf8(output_bytes(cmd)?)?)
}

// Git metadata and configuration remain strict. Only tag records can be
// discarded independently without changing the identity of an input.
pub(crate) fn tag_output(cmd: &mut Command) -> Result<String> {
    let bytes = output_bytes(cmd)?;
    match String::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(error) => {
            let mut text = String::new();
            let mut skipped = 0;
            for row in error.as_bytes().split_inclusive(|&b| b == b'\n') {
                match std::str::from_utf8(row) {
                    Ok(line) => text.push_str(line),
                    Err(_) => skipped += 1,
                }
            }
            eprintln!(
                "warning: {} skipped {skipped} invalid UTF-8 tag rows",
                cmd.get_program().to_string_lossy()
            );
            Ok(text)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Mode {
    #[value(alias = "default")]
    Global,
    #[value(alias = "native-pygments")]
    GlobalPygments,
    TreeSitter,
    /// Universal Ctags (definitions only)
    Ctags,
    /// Universal Ctags definitions and lexical reference candidates
    CtagsHybrid,
}

impl Mode {
    fn uses_ctags(self) -> bool {
        matches!(self, Self::Ctags | Self::CtagsHybrid)
    }
}

fn tool(name: &str, mode: Mode) -> Command {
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
    if mode == Mode::GlobalPygments {
        c.env("GTAGSLABEL", "native-pygments")
            .env_remove("GTAGSPYGMENTSOPTS");
    }
    c.env("LC_ALL", "C");
    c
}

pub struct Config {
    pub mode: Mode,
    pub key: String,
    extensions: std::collections::HashSet<String>,
}

pub fn config(mode: Mode) -> Result<Config> {
    let (mut key, extensions) = if mode.uses_ctags() {
        crate::ctags::config()?
    } else {
        (config_key(mode)?, Default::default())
    };
    if mode != Mode::TreeSitter {
        key.push_str("\nskip-nul-blobs-v1\n");
    }
    if mode == Mode::CtagsHybrid {
        key.push_str("\nlexical-references-v1\n");
    }
    Ok(Config {
        mode,
        key,
        extensions,
    })
}

fn config_key(mode: Mode) -> Result<String> {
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
        let probes = commands.map(|(name, arg)| {
            scope.spawn(move || output(tool(name, mode).current_dir(path).arg(arg)))
        });
        for probe in probes {
            key.push_str(
                &probe
                    .join()
                    .map_err(|_| anyhow::anyhow!("configuration probe panicked"))??,
            );
        }
        Ok(())
    })?;
    if mode == Mode::GlobalPygments {
        key.push_str("\nnative-pygments-v1\n");
    }
    Ok(key)
}

// GNU Global's effective configuration and versions are checked on every run.
// Only reuse the plugin suffix for the exact same configuration and inputs.
pub fn complete_config(db: &Connection, mode: Mode, key: &mut String) -> Result<()> {
    use rusqlite::OptionalExtension;
    if mode != Mode::GlobalPygments {
        return Ok(());
    }
    let cached = db
        .query_row(
            "SELECT paths,stamp,suffix FROM pygments_probe WHERE id=1 AND config=?1",
            [key.as_str()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((paths, stamp, suffix)) = cached
        && probe_stamp(&paths).as_ref() == Some(&stamp)
    {
        key.push_str(&suffix);
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let mut suffix = String::new();
    let paths = plugin_config(&mut suffix, dir.path()).context(
        "global-pygments requires GNU Global's Pygments plugin, Universal Ctags and Python Pygments"
    )?;
    if let Some(stamp) = probe_stamp(&paths) {
        db.execute(
            "INSERT OR REPLACE INTO pygments_probe(id,config,paths,stamp,suffix)
             VALUES(1,?1,?2,?3,?4)",
            rusqlite::params![key.as_str(), paths, stamp, suffix],
        )?;
    }
    key.push_str(&suffix);
    Ok(())
}

fn plugin_config(key: &mut String, dir: &std::path::Path) -> Result<String> {
    let setting = |name: &str| -> Result<String> {
        Ok(output(
            tool("gtags", Mode::GlobalPygments)
                .current_dir(dir)
                .arg(format!("--config={name}")),
        )?
        .trim()
        .to_owned())
    };
    let ctags = setting("ctagscom")?;
    let version = output(Command::new(&ctags).current_dir(dir).arg("--version"))?;
    ensure!(
        version.contains("Universal Ctags"),
        "expected Universal Ctags at {ctags}"
    );
    key.push_str(&version);

    // Use the interpreter selected by GNU Global's helper, which can differ from PATH.
    let script =
        std::path::PathBuf::from(setting("datadir")?).join("gtags/script/pygments_parser.py");
    let source = std::fs::read_to_string(&script)
        .with_context(|| format!("reading {}", script.display()))?;
    let shebang = source
        .lines()
        .next()
        .unwrap_or_default()
        .trim_start_matches("#!");
    let python = shebang
        .split_whitespace()
        .next()
        .filter(|p| p.contains("python"))
        .unwrap_or("python3");
    let info = output(
        Command::new(python)
            .current_dir(dir)
            .args(["-c", PYTHON_PROBE]),
    )?;
    let (version, roots) = info.split_once('\n').context("invalid Pygments probe")?;
    key.push_str(version);
    key.push('\n');
    let lib = std::path::PathBuf::from(setting("pygmentslib")?);
    let candidates = [lib.with_extension("so"), lib.with_extension("dylib"), lib];
    let library = candidates
        .iter()
        .find(|p| p.is_file())
        .context("missing pygments-parser library")?;
    key.push_str(&output(
        Command::new("git")
            .args(["hash-object", "--no-filters", "--"])
            .arg(&script)
            .arg(library),
    )?);
    let mut paths = format!("{roots}{ctags}\n{}\n", script.display());
    for path in candidates {
        paths.push_str(&path.to_string_lossy());
        paths.push('\n');
    }
    Ok(paths)
}

// Watch import roots as well as the selected package so a new installation
// earlier in sys.path invalidates the cached result.
const PYTHON_PROBE: &str = r#"
import os, sys, site, pygments
print(sys.executable, pygments.__version__)
print(sys.executable)
print(pygments.__file__)
for root in sys.path + [site.getusersitepackages()]:
    if root:
        print(os.path.abspath(root))
        print(os.path.abspath(os.path.join(root, "pygments")))
"#;

fn probe_stamp(paths: &str) -> Option<String> {
    use std::fmt::Write;
    let mut stamp = String::from("v1");
    for name in [
        "PATH",
        "HOME",
        "PYTHONHOME",
        "PYTHONPATH",
        "PYTHONUSERBASE",
        "PYTHONNOUSERSITE",
        "VIRTUAL_ENV",
    ] {
        write!(stamp, " {:?}", std::env::var_os(name)).ok()?;
    }
    let gtags = std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|p| p.join("gtags"))
        .find(|p| p.is_file())?;
    for path in std::iter::once(gtags.as_path()).chain(paths.lines().map(std::path::Path::new)) {
        write!(stamp, " {path:?}").ok()?;
        if !path.is_absolute() {
            return None;
        }
        match path.metadata() {
            Ok(m) => {
                write!(stamp, " {} {:?}", m.len(), m.modified().ok()?).ok()?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    write!(
                        stamp,
                        " {} {} {} {}",
                        m.dev(),
                        m.ino(),
                        m.ctime(),
                        m.ctime_nsec()
                    )
                    .ok()?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => stamp.push_str(" missing"),
            Err(_) => return None,
        }
    }
    Some(stamp)
}

// Include one known definition and call for each plugin language in a batch.
// The helper can exit successfully even when the definitions backend is absent.
const PLUGIN_LANGUAGES: &[(&str, &str)] = &[
    (
        "go",
        "package probe\nfunc Probe() {}\nfunc Use() { Probe() }\n",
    ),
    ("rs", "fn Probe() {}\nfn main() { Probe(); }\n"),
    ("js", "function Probe() {}\nProbe();\n"),
    ("ts", "function Probe() {}\nProbe();\n"),
];

impl Config {
    pub fn supports(&self, ext: &str) -> bool {
        if self.mode.uses_ctags() {
            return self.extensions.contains(ext);
        }
        if self.mode == Mode::TreeSitter {
            return crate::syntax::Language::from_ext(ext).is_some();
        }
        matches!(
            ext,
            "c" | "c++" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "C" | "H"
        ) || (self.mode == Mode::GlobalPygments
            && PLUGIN_LANGUAGES.iter().any(|(suffix, _)| *suffix == ext))
    }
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
    let mut dictionary = crate::dictionary::Writer::default();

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
    let batches = if matches!(mode, Mode::TreeSitter | Mode::CtagsHybrid) && blobs.len() > 1 {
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
                    let mut syntax = (mode == Mode::TreeSitter)
                        .then(|| crate::syntax::Worker::new(opt.is_some()));
                    loop {
                        let next = batches.lock().unwrap().next();
                        let Some(batch) = next else { break };
                        let (tags, g, p) = match &mut syntax {
                            Some(worker) => worker.parse_batch(git, batch),
                            None => parse_batch(git, batch, mode),
                        }?;
                        let count = tags.len();
                        let start = Instant::now();
                        let mut links = syntax
                            .as_mut()
                            .map(|w| std::mem::take(&mut w.links))
                            .unwrap_or_default();
                        let data = match opt {
                            Some(opt) => {
                                let mut blocks = crate::blocks::encode(tags, batch[0].id, opt)?;
                                crate::cpp_search::compress(
                                    &mut links,
                                    &mut blocks,
                                    batch[0].id,
                                    opt,
                                )?;
                                Batch::Blocks(blocks)
                            }
                            None => Batch::Rows(tags),
                        };
                        if sender
                            .send(Ok((data, links, g, p + start.elapsed(), count)))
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
            let (data, links, g, p, rows) = result?;
            git_time += g;
            parsing += p;
            let write = Instant::now();
            for link in links {
                dictionary.store(db, link)?;
            }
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
    dictionary.flush(db)?;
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

fn parse_batch(
    git: &mut BlobReader,
    blobs: &[Blob],
    mode: Mode,
) -> Result<(Tags, Duration, Duration)> {
    let start = Instant::now();
    let dir = tempfile::tempdir()?;
    let mut filenames: Vec<_> = blobs
        .iter()
        .map(|b| format!("{}.{}", b.id, b.ext))
        .collect();
    let mut probes = Vec::new();
    if !mode.uses_ctags() {
        // global -f requires registered source paths. Build GPATH with empty
        // placeholders so gtags never builds a second full symbol index.
        probes = PLUGIN_LANGUAGES
            .iter()
            .filter(|(ext, _)| mode == Mode::GlobalPygments && blobs.iter().any(|b| b.ext == *ext))
            .map(|(ext, source)| (format!("probe.{ext}"), source))
            .collect();
        for name in filenames.iter().chain(probes.iter().map(|(name, _)| name)) {
            File::create(dir.path().join(name))?;
        }
        output(tool("gtags", mode).current_dir(dir.path()))?;
        for (name, source) in &probes {
            std::fs::write(dir.path().join(name), source)?;
        }
    }
    let setup = start.elapsed();
    let fetch = Instant::now();
    let mut chunk = [0; 32 * 1024];
    let mut active = Vec::with_capacity(blobs.len());
    let mut names = filenames.iter();
    git.read(blobs, |blob, reader| {
        let name = names.next().unwrap();
        let mut file = File::create(dir.path().join(name))?;
        loop {
            let n = reader.read(&mut chunk)?;
            if n == 0 {
                active.push(blob);
                return Ok(());
            }
            if chunk[..n].contains(&0) {
                // Drain the remainder to keep the cat-file stream aligned.
                std::io::copy(reader, &mut std::io::sink())?;
                return Ok(());
            }
            file.write_all(&chunk[..n])?;
        }
    })?;
    let git_time = fetch.elapsed();
    if active.len() != blobs.len() {
        eprintln!(
            "warning: skipped {} binary blobs containing NUL",
            blobs.len() - active.len()
        );
        if active.is_empty() {
            return Ok((Tags::new(), git_time, setup));
        }
        filenames = active
            .iter()
            .map(|b| format!("{}.{}", b.id, b.ext))
            .collect();
    }
    let parsing = Instant::now();
    if mode.uses_ctags() {
        let mut tags = crate::ctags::definitions(dir.path(), &filenames, &active)?;
        if mode == Mode::CtagsHybrid {
            for (blob, name) in active.iter().zip(&filenames) {
                if let Some(language) = crate::lexer::Language::from_ext(&blob.ext) {
                    let source = std::fs::read(dir.path().join(name))?;
                    language.references(&source, blob.id, &mut tags)?;
                }
            }
        }
        return Ok((tags, git_time, setup + parsing.elapsed()));
    }
    let mut tags = Tags::new();
    for kind in ["-d", "-rs"] {
        let data = tag_output(
            tool("global", mode)
                .current_dir(dir.path())
                .args(["--result=ctags", "-f", kind])
                .args(&filenames)
                .args(probes.iter().map(|(name, _)| name)),
        )?;
        let mut verified = std::collections::HashSet::new();
        for row in data.lines() {
            let mut fields = row.split('\t');
            let symbol = fields.next().unwrap();
            let path = fields
                .next()
                .context("missing tag path")?
                .trim_start_matches("./");
            if path.starts_with("probe.") {
                if symbol == "Probe" {
                    verified.insert(path);
                }
                continue;
            }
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
        for (name, _) in &probes {
            ensure!(
                verified.contains(name.as_str()),
                "global-pygments failed {kind} check for {name}, check the language map, Universal Ctags and Pygments"
            );
        }
    }
    Ok((tags, git_time, setup + parsing.elapsed()))
}

pub(crate) struct BlobReader {
    input: ChildStdin,
    reader: BufReader<ChildStdout>,
}

impl BlobReader {
    pub(crate) fn read<'a>(
        &mut self,
        blobs: &'a [Blob],
        mut consume: impl FnMut(&'a Blob, &mut dyn Read) -> Result<()>,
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

    #[cfg(unix)]
    #[test]
    fn malformed_tag_rows_do_not_hide_valid_rows_or_process_errors() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", r"printf 'before\n\306\t1.go\t50\nƒ\nafter'"]);
        assert_eq!(tag_output(&mut cmd).unwrap(), "before\nƒ\nafter");
        assert!(output(&mut cmd).is_err());
        assert!(tag_output(Command::new("sh").args(["-c", "echo valid; exit 1"])).is_err());
    }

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
