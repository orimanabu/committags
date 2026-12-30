//! Experimental immutable GNU Global snapshots, independent of the SQLite caches.
use crate::{
    git,
    parser::{extract, output, tool},
    snapshot,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashSet,
    fs::{self, File},
    path::{Component, Path},
    process::Command,
    time::{Duration, SystemTime},
};

const FILES: [&str; 3] = ["GTAGS", "GRTAGS", "GPATH"];

fn global(name: &str, cpp: bool) -> Command {
    let mut cmd = tool(name);
    cmd.env_remove("GTAGSPYGMENTSOPTS");
    cmd.env(
        "GTAGSLABEL",
        if cpp { "default" } else { "native-pygments" },
    );
    cmd
}

fn config(cpp: bool) -> Result<String> {
    let tmp = tempfile::tempdir()?;
    let mut key = format!("gtags-v1 cpp={cpp}\n");
    for (name, arg) in [
        ("global", "--version"),
        ("gtags", "--version"),
        ("gtags", "--config"),
    ] {
        key += &output(global(name, cpp).arg(arg).current_dir(tmp.path()))?;
    }
    if !cpp {
        let ctags = output(
            global("gtags", cpp)
                .arg("--config=ctagscom")
                .current_dir(tmp.path()),
        )?;
        let version = output(
            Command::new(ctags.trim())
                .current_dir(tmp.path())
                .arg("--version"),
        )
        .context("native-pygments requires Universal Ctags")?;
        ensure!(
            version.contains("Universal Ctags"),
            "expected Universal Ctags"
        );
        key += &version;
        key += &output(Command::new("python3").current_dir(tmp.path()).args([
            "-I",
            "-c",
            "import pygments; print(pygments.__version__)",
        ]))?;
    }
    let file = tmp.path().join("config");
    fs::write(&file, key)?;
    Ok(output(
        Command::new("git")
            .arg("hash-object")
            .arg("--no-filters")
            .arg(file),
    )?
    .trim()
    .to_owned())
}

// Some plugin installations silently fall back to a lexer without definitions.
fn check_plugin() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    fs::write(
        tmp.path().join("probe.go"),
        "package probe\nfunc Example() {}\nfunc Use() { Example() }\n",
    )?;
    output(global("gtags", false).current_dir(tmp.path()))?;
    for kind in ["-d", "-r"] {
        let result = output(
            global("global", false)
                .current_dir(tmp.path())
                .args([kind, "Example"]),
        )?;
        ensure!(
            !result.is_empty(),
            "native-pygments failed Go probe ({kind} Example)"
        );
    }
    Ok(())
}

fn complete(dir: &Path) -> bool {
    FILES.iter().all(|f| {
        dir.join(f)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0)
    })
}

fn valid_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn build(db: &Path, tree: &str, cpp: bool, base: Option<&Path>) -> Result<usize> {
    let src = tempfile::tempdir()?;
    let mut changed = HashSet::new();
    if let Some(base) = base {
        let id = base.file_name().unwrap().to_str().unwrap();
        let diff = git(&[
            "diff-tree",
            "-r",
            "--no-renames",
            "--no-commit-id",
            "--name-only",
            "-z",
            id,
            tree,
            "--",
        ])?;
        changed.extend(diff.split_terminator('\0').map(String::from));
        for name in FILES {
            let target = db.join(name);
            let cloned = Command::new("cp")
                .arg("--reflink=always")
                .arg(base.join(name))
                .arg(&target)
                .output()
                .is_ok_and(|r| r.status.success());
            if !cloned {
                fs::copy(base.join(name), &target)?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
            }
        }
        // GNU Global compares source mtimes to GTAGS in whole seconds.
        File::open(db.join("GTAGS"))?
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(60))?;
    }
    let listing = git(&["ls-tree", "-rz", tree])?;
    let mut pending = Vec::new();
    for entry in listing.split_terminator('\0') {
        let (meta, name) = entry.split_once('\t').context("invalid tree entry")?;
        let extra = matches!(
            Path::new(name).extension().and_then(|s| s.to_str()),
            Some("go" | "rs" | "js" | "ts")
        );
        if !meta.starts_with("100") || !(snapshot::supported(name) || !cpp && extra) {
            continue;
        }
        ensure!(
            Path::new(name)
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
            "invalid Git path"
        );
        let path = src.path().join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        if base.is_some() && !changed.contains(name) {
            File::create(path)?.set_modified(SystemTime::UNIX_EPOCH)?;
        } else {
            pending.push((
                meta.split_whitespace().last().context("missing blob")?,
                path,
            ));
        }
    }
    let count = pending.len();
    extract(pending)?;
    let mut cmd = global("gtags", cpp);
    if base.is_some() {
        cmd.arg("-i");
    }
    let result = cmd.current_dir(src.path()).arg(db).output()?;
    let errors = String::from_utf8_lossy(&result.stderr);
    ensure!(result.status.success(), "gtags failed: {errors}");
    if !errors.is_empty() {
        eprint!("{errors}");
    }
    ensure!(complete(db), "incomplete GNU Global database");
    output(
        global("global", cpp)
            .current_dir(src.path())
            .env("GTAGSROOT", src.path())
            .env("GTAGSDBPATH", db)
            .arg("-P")
            .arg("^$"),
    )?;
    Ok(count)
}

#[cfg(unix)]
fn activate(target: &Path, tree: &str) -> Result<()> {
    let dir = git(&["rev-parse", "--absolute-git-dir"])?;
    let root = Path::new(dir.trim_end_matches('\n')).join("committags");
    fs::create_dir_all(&root)?;
    let current = root.join("current");
    ensure!(
        current.is_symlink() || !current.try_exists()?,
        "refusing to replace {}",
        current.display()
    );
    let tmp = tempfile::tempdir_in(&root)?;
    let link = tmp.path().join("current");
    std::os::unix::fs::symlink(target, &link)?;
    ensure!(
        git(&["rev-parse", "HEAD^{tree}"])?.trim() == tree,
        "HEAD changed during indexing"
    );
    fs::rename(link, current)?;
    Ok(())
}

pub fn run(rev: &str, cpp: bool, switch: bool) -> Result<()> {
    ensure!(
        !switch || (cfg!(unix) && rev == "HEAD"),
        "--activate requires Unix and --rev HEAD"
    );
    let tree = git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{rev}^{{tree}}"),
    ])?;
    let tree = tree.trim();
    ensure!(valid_id(tree), "invalid tree");
    let common = git(&["rev-parse", "--git-common-dir"])?;
    let root = Path::new(common.trim_end_matches('\n'))
        .canonicalize()?
        .join("committags/snapshots")
        .join(config(cpp)?);
    fs::create_dir_all(&root)?;
    let target = root.join(tree);
    if complete(&target) && !switch {
        eprintln!("tree={tree} cached=true extracted=0");
        println!("{}", target.display());
        return Ok(());
    }
    let lock = File::create(root.join("build.lock"))?;
    lock.lock()?;
    if complete(&target) {
        eprintln!("tree={tree} cached=true extracted=0");
    } else {
        ensure!(
            !target.exists(),
            "incomplete snapshot at {}",
            target.display()
        );
        let base = fs::read_dir(&root)?
            .filter_map(Result::ok)
            .filter(|e| valid_id(&e.file_name().to_string_lossy()) && complete(&e.path()))
            .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
            .map(|e| e.path());
        if !cpp && base.is_none() {
            check_plugin().context(
                "check the GNU Global native-pygments plugin, Python Pygments and Universal Ctags",
            )?;
        }
        let mut staging = tempfile::tempdir_in(&root)?;
        let mut kind = "full";
        let mut count = None;
        if let Some(base) = base {
            match build(staging.path(), tree, cpp, Some(&base)) {
                Ok(n) => {
                    kind = "incremental";
                    count = Some(n);
                }
                Err(e) => {
                    eprintln!("incremental update failed ({e:#}), rebuilding");
                    staging = tempfile::tempdir_in(&root)?;
                }
            }
        }
        let n = match count {
            Some(n) => n,
            None => build(staging.path(), tree, cpp, None)?,
        };
        #[cfg(unix)]
        for name in FILES {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(staging.path().join(name), fs::Permissions::from_mode(0o400))?;
        }
        fs::rename(staging.path(), &target)?;
        eprintln!("tree={tree} cached=false kind={kind} extracted={n}");
    }
    #[cfg(unix)]
    if switch {
        activate(&target, tree)?;
    }
    println!("{}", target.display());
    Ok(())
}
