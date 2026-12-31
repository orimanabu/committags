use std::{fs, path::Path, process::Command};

const BIN: &str = env!("CARGO_BIN_EXE_committags");

fn run(root: &Path, cmd: &mut Command) -> (String, String) {
    let out = cmd.current_dir(root).output().unwrap();
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{cmd:?}: {log}");
    (String::from_utf8(out.stdout).unwrap(), log)
}

fn commit(root: &Path) {
    let git = |args: &[&str]| run(root, Command::new("git").args(args));
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "--no-gpg-sign",
        "-qm",
        "Fixture",
    ]);
}

#[test]
fn rejects_reference_search_before_indexing() {
    let tmp = tempfile::tempdir().unwrap();
    let result = Command::new(BIN)
        .current_dir(tmp.path())
        .args(["ref", "example", "--parser", "ctags"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("definitions only"));
}

#[test]
#[ignore = "requires Universal Ctags"]
fn indexes_only_definitions_and_reuses_previous_revisions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    run(root, Command::new("git").args(["init", "-q"]));
    fs::write(
        root.join("space name.py"),
        "def example():\n    pass\nexample()\n",
    )
    .unwrap();
    fs::write(
        root.join("main.c"),
        "int sample(void){return 0;}\nint main(void){return sample();}\n",
    )
    .unwrap();
    for i in 0..130 {
        fs::write(
            root.join(format!("file{i}.rs")),
            format!("fn item{i}() {{}}\n"),
        )
        .unwrap();
    }
    commit(root);
    fs::write(root.join("space name.py"), "def replacement(): pass\n").unwrap();
    commit(root);
    for compressed in [false, true] {
        let query = |args: &[&str]| {
            let mut cmd = Command::new(BIN);
            cmd.args(["--parser", "ctags", "-j", "2"]);
            if compressed {
                cmd.arg("--zstd");
            }
            run(root, cmd.args(args))
        };
        let (hits, log) = query(&["def", "example", "--rev", "HEAD~1"]);
        assert_eq!(hits, "space name.py:1\n");
        assert!(log.contains("parsed=132"), "{log}");
        let (hits, log) = query(&["def", "replacement"]);
        assert_eq!(hits, "space name.py:1\n");
        assert!(log.contains("parsed=1 kind=delta"), "{log}");
        assert!(query(&["def", "example"]).0.is_empty());
        assert_eq!(query(&["def", "sample"]).0, "main.c:1\n");
        assert_eq!(query(&["def", "item129"]).0, "file129.rs:1\n");
        assert!(
            query(&["index", "--rev", "HEAD~1"])
                .1
                .contains("cached=true parsed=0")
        );
    }
    let db = rusqlite::Connection::open(root.join(".git/committags/metadata.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM ranged_tags WHERE def=0", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    // Both parsers support Python, but the default parser must build its own index.
    let (hits, log) = run(root, Command::new(BIN).args(["def", "replacement"]));
    assert_eq!(hits, "space name.py:1\n");
    assert!(log.contains("parsed=132"), "{log}");
    assert_eq!(
        run(
            root,
            Command::new(BIN).args(["ref", "example", "--rev", "HEAD~1"])
        )
        .0,
        "space name.py:3\n"
    );
}

#[test]
#[ignore = "requires Universal Ctags"]
fn hybrid_reuses_calls_across_changes_to_definitions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    run(root, Command::new("git").args(["init", "-q"]));
    fs::write(
        root.join("client.c"),
        "int caller(void){ return target(); }\n// target()\n",
    )
    .unwrap();
    fs::write(
        root.join("script.py"),
        "def example():\n    pass\nexample()\n",
    )
    .unwrap();
    for i in 0..8 {
        fs::write(root.join(format!("padding{i}.c")), "").unwrap();
    }
    commit(root);
    fs::write(root.join("lib.c"), "int target(void){return 1;}\n").unwrap();
    commit(root);
    for compressed in [false, true] {
        let query = |mode: &str, args: &[&str]| {
            let mut cmd = Command::new(BIN);
            cmd.args(["--parser", mode]);
            if compressed {
                cmd.arg("--zstd");
            }
            run(root, cmd.args(args))
        };
        let hybrid = |args: &[&str]| query("ctags-hybrid", args);
        assert_eq!(query("ctags", &["def", "target"]).0, "lib.c:1\n");
        let old = ["ref", "target", "--rev", "HEAD~1"];
        assert!(hybrid(&old).0.is_empty());
        let (hits, log) = hybrid(&["ref", "target"]);
        assert_eq!(hits, "client.c:1\n");
        assert!(log.contains("parsed=1 kind=delta"), "{log}");
        assert_eq!(hybrid(&["def", "target"]).0, "lib.c:1\n");
        assert_eq!(hybrid(&["ref", "example"]).0, "script.py:3\n");
        assert!(hybrid(&old).1.contains("cached=true parsed=0"));
    }
}

#[test]
#[ignore = "requires Universal Ctags and GNU Global"]
fn binary_blobs_do_not_shift_tags_or_break_the_next_git_read() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    run(root, Command::new("git").args(["init", "-q"]));
    let mut bytes = b"int hidden(void) {return 1;}\n".to_vec();
    bytes.resize(40000, b' ');
    bytes.resize(150000, 0);
    fs::write(root.join("a.c"), b"int hidden(void){}\0").unwrap();
    commit(root);
    fs::write(root.join("a.c"), bytes).unwrap();
    fs::write(root.join("b.c"), b"int visible(void){return 2;}\n").unwrap();
    commit(root);
    for mode in ["ctags", "ctags-hybrid", "global", "tree-sitter"] {
        let query =
            |args: &[&str]| run(root, Command::new(BIN).args(["--parser", mode]).args(args));
        let (hits, log) = query(&["def", "visible"]);
        assert_eq!(hits, "b.c:1\n");
        if mode != "tree-sitter" {
            assert!(log.contains("binary blobs"), "{log}");
        }
        assert!(query(&["def", "hidden"]).0.is_empty());
        assert!(query(&["def", "hidden", "--rev", "HEAD~1"]).0.is_empty());
    }
}
