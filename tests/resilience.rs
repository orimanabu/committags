use std::{
    fs,
    path::Path,
    process::{Command, Output},
    sync::Barrier,
    thread,
};

const BIN: &str = env!("CARGO_BIN_EXE_committags");

fn checked(cmd: &mut Command) -> Output {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn git(root: &Path, args: &[&str]) {
    checked(
        Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args),
    );
}

fn cli(root: &Path, args: &[&str]) -> Output {
    checked(Command::new(BIN).current_dir(root).args(args))
}

fn commit(root: &Path, path: &str, source: &str) {
    fs::write(root.join(path), source).unwrap();
    git(root, &["add", path]);
    git(root, &["commit", "-qm", "Update source"]);
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    for i in 0..16 {
        fs::write(root.join(format!("pad{i}.c")), "int pad(void){return 1;}\n").unwrap();
    }
    git(root, &["add", "."]);
    commit(root, "base.c", "int base(void){return 1;}\n");
    dir
}

fn check_db(root: &Path) {
    let db = rusqlite::Connection::open(root.join(".git/committags/metadata.sqlite3")).unwrap();
    let result: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(result, "ok");
    assert!(
        !db.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
}

#[test]
fn merge_revert_and_identical_trees() {
    let dir = fixture();
    let root = dir.path();
    cli(root, &["index"]);
    git(root, &["checkout", "-qb", "feature"]);
    commit(root, "feature.c", "int feature(void){return base();}\n");
    cli(root, &["index"]);
    git(root, &["checkout", "-q", "main"]);
    commit(root, "other.c", "int other(void){return base();}\n");
    cli(root, &["index"]);
    git(root, &["merge", "--no-edit", "feature"]);
    let merged = cli(root, &["ref", "base"]);
    assert_eq!(merged.stdout, b"feature.c:1\nother.c:1\n");
    assert!(String::from_utf8_lossy(&merged.stderr).contains("parsed=0 kind=delta"));
    git(root, &["revert", "--no-edit", "-m", "1", "HEAD"]);
    for _ in 0..2 {
        let result = cli(root, &["ref", "base"]);
        assert_eq!(result.stdout, b"other.c:1\n");
        assert!(String::from_utf8_lossy(&result.stderr).contains("cached=true parsed=0"));
        git(root, &["commit", "--allow-empty", "-qm", "Keep tree"]);
    }
    assert_eq!(
        cli(root, &["ref", "base", "--rev", "feature"]).stdout,
        b"feature.c:1\n"
    );
    check_db(root);
}

#[test]
fn concurrent_worktrees_share_one_snapshot_per_tree() {
    let dir = fixture();
    let root = dir.path();
    let other = root.join("linked");
    git(root, &["worktree", "add", "-q", "-b", "topic", "linked"]);
    commit(root, "first.c", "int first(void){return base();}\n");
    commit(&other, "second.c", "int second(void){return base();}\n");
    let barrier = Barrier::new(8);
    thread::scope(|s| {
        let mut children = Vec::new();
        for i in 0..8 {
            let barrier = &barrier;
            let cwd = if i % 2 == 0 { root } else { other.as_path() };
            children.push(s.spawn(move || {
                barrier.wait();
                let result = cli(cwd, &["ref", "base"]);
                let expected = if i % 2 == 0 {
                    "first.c:1\n"
                } else {
                    "second.c:1\n"
                };
                assert_eq!(result.stdout, expected.as_bytes());
                String::from_utf8(result.stderr)
                    .unwrap()
                    .contains("cached=false")
            }));
        }
        assert_eq!(
            children
                .into_iter()
                .map(|c| c.join().unwrap())
                .filter(|built| *built)
                .count(),
            2
        );
    });
    assert_eq!(
        cli(root, &["def", "second", "--rev", "topic"]).stdout,
        b"second.c:1\n"
    );
    assert_eq!(
        cli(&other, &["def", "first", "--rev", "main"]).stdout,
        b"first.c:1\n"
    );
    check_db(root);
}

#[cfg(unix)]
#[test]
fn killed_writer_leaves_existing_index_and_allows_retry() {
    use std::{
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };
    let dir = fixture();
    let root = dir.path();
    cli(root, &["--parser", "global", "index"]);
    commit(root, "next.c", "int next(void){return base();}\n");
    // Stop inside parsing, after the transaction has inserted snapshot and file rows.
    let tools = tempfile::tempdir().unwrap();
    let marker = tools.path().join("ready");
    let wrapper = tools.path().join("gtags");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
if [ "$#" -gt 0 ]; then
    PATH="$ORIGINAL_PATH" exec gtags "$@"
fi
touch "$MARKER"
for i in 1 2 3 4 5 6 7 8 9 10; do
    test -e "$MARKER" || exit 0
    sleep 1
done
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let original = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(
        std::iter::once(tools.path().to_owned()).chain(std::env::split_paths(&original)),
    )
    .unwrap();
    let mut child = Command::new(BIN)
        .current_dir(root)
        .args(["--parser", "global", "index"])
        .env("PATH", path)
        .env("ORIGINAL_PATH", original)
        .env("MARKER", &marker)
        .env("TMPDIR", tools.path())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !marker.exists() {
        assert!(child.try_wait().unwrap().is_none());
        assert!(start.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    fs::remove_file(marker).unwrap();
    let previous = cli(
        root,
        &["--parser", "global", "def", "base", "--rev", "HEAD~1"],
    );
    assert_eq!(previous.stdout, b"base.c:1\n");
    assert!(String::from_utf8_lossy(&previous.stderr).contains("cached=true parsed=0"));
    assert!(
        String::from_utf8_lossy(&cli(root, &["cache", "stats"]).stdout)
            .contains("full=1 delta=0 blobs=2 ")
    );
    let retry = cli(root, &["--parser", "global", "ref", "base"]);
    assert_eq!(retry.stdout, b"next.c:1\n");
    assert!(String::from_utf8_lossy(&retry.stderr).contains("cached=false parsed=1"));
    check_db(root);
}
