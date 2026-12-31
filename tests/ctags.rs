use std::{fs, process::Command};

const BIN: &str = env!("CARGO_BIN_EXE_committags");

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
    let run = |cmd: &mut Command| {
        let out = cmd.current_dir(root).output().unwrap();
        let log = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{cmd:?}: {log}");
        (String::from_utf8(out.stdout).unwrap(), log)
    };
    let git = |args: &[&str]| run(Command::new("git").args(args));
    let commit = || {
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
    };
    git(&["init", "-q"]);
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
    commit();
    fs::write(root.join("space name.py"), "def replacement(): pass\n").unwrap();
    commit();
    for compressed in [false, true] {
        let query = |args: &[&str]| {
            let mut cmd = Command::new(BIN);
            cmd.args(["--parser", "ctags", "-j", "2"]);
            if compressed {
                cmd.arg("--zstd");
            }
            run(cmd.args(args))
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
    assert!(
        run(Command::new(BIN).args(["def", "replacement"]))
            .0
            .is_empty()
    );
}
