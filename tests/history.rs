use std::{fs, process::Command};

#[test]
fn history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |bin: &str, args: &[&str]| command(root, bin, args);
    let git = |args: &[&str]| run("git", args);
    let cli = |args: &[&str]| run(env!("CARGO_BIN_EXE_committags"), args);
    let commit = || {
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--no-gpg-sign",
            "-m",
            "Test fixture",
        ]);
    };
    git(&["init"]);
    fs::write(root.join("main.c"), "int main(void){ return foo(); }\n").unwrap();
    fs::write(root.join("foo.c"), "int foo(void){ return 1; }\n").unwrap();
    commit();
    assert!(cli(&["index"]).1.contains("parsed=2"));
    assert_eq!(cli(&["ref", "foo"]).0, "main.c:1\n");
    git(&["mv", "foo.c", "new name.c"]);
    commit();
    let (paths, stats) = cli(&["def", "foo"]);
    assert_eq!(paths, "new name.c:1\n");
    assert!(stats.contains("parsed=0"));
    fs::write(root.join("new name.c"), "int bar(void){return 2;}\n").unwrap();
    commit();
    let (paths, stats) = cli(&["ref", "foo"]);
    assert!(paths.is_empty());
    assert!(stats.contains("parsed=1"));
    fs::write(root.join("main.c"), "").unwrap();
    let (paths, stats) = cli(&["def", "foo", "--rev", "HEAD~2"]);
    assert_eq!(paths, "foo.c:1\n");
    assert!(stats.contains("cached=true parsed=0"));
    assert_eq!(fs::read(root.join("main.c")).unwrap(), b"");
    git(&["restore", "main.c"]);
    git(&["checkout", "--detach", "HEAD~2"]);
    let (paths, stats) = cli(&["ref", "foo"]);
    assert_eq!(paths, "main.c:1\n");
    assert!(stats.contains("cached=true parsed=0"));
}

#[test]
fn cpp_and_duplicate_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(root)
                .args(args)
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q"]);
    for path in ["a.cpp", "b.cpp"] {
        fs::write(root.join(path), "int compute() { return 42; }\n").unwrap();
    }
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "-q",
        "--no-gpg-sign",
        "-m",
        "Add duplicate C++ blobs",
    ]);
    let result = Command::new(env!("CARGO_BIN_EXE_committags"))
        .current_dir(root)
        .args(["def", "compute"])
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(result.stdout, b"a.cpp:1\nb.cpp:1\n");
    assert!(String::from_utf8_lossy(&result.stderr).contains("parsed=1"));
}

fn command(root: &std::path::Path, bin: &str, args: &[&str]) -> (String, String) {
    let result = Command::new(bin)
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    (
        String::from_utf8(result.stdout).unwrap(),
        String::from_utf8(result.stderr).unwrap(),
    )
}

#[test]
fn delta_layers_and_full_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| command(root, "git", args);
    let cli = |args: &[&str]| command(root, env!("CARGO_BIN_EXE_committags"), args);
    let commit = || {
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--no-gpg-sign",
            "-m",
            "Change fixture",
        ]);
        cli(&["index"]).1
    };
    git(&["init"]);
    for i in 0..14 {
        fs::write(root.join(format!("{i}.c")), "int filler(void){return 0;}\n").unwrap();
    }
    fs::write(root.join("main.c"), "int main(void){return foo();}\n").unwrap();
    fs::write(root.join("foo.c"), "int foo(void){return 1;}\n").unwrap();
    assert!(commit().contains("kind=full entries=16"));
    let db = rusqlite::Connection::open(root.join(".git/committags/metadata.sqlite3")).unwrap();
    // Simulate a Phase 1 database without the new tables.
    db.execute_batch("DROP TABLE full_sizes; DROP TABLE invalidated; DROP TABLE deltas;")
        .unwrap();
    git(&["mv", "foo.c", "renamed file.c"]);
    assert!(commit().contains("parsed=0 kind=delta entries=2"));
    assert_eq!(cli(&["def", "foo"]).0, "renamed file.c:1\n");
    assert_eq!(cli(&["ref", "foo"]).0, "main.c:1\n");
    fs::remove_file(root.join("renamed file.c")).unwrap();
    assert!(commit().contains("kind=delta entries=1"));
    assert!(cli(&["def", "foo"]).0.is_empty());
    assert!(cli(&["ref", "foo"]).0.is_empty());
    fs::write(root.join("foo.c"), "int bar(void){return 1;}\n").unwrap();
    fs::write(root.join("main.c"), "int main(void){return bar();}\n").unwrap();
    assert!(commit().contains("kind=delta entries=2"));
    assert_eq!(cli(&["ref", "bar"]).0, "main.c:1\n");
    assert!(cli(&["def", "foo"]).0.is_empty());
    fs::write(root.join("1.c"), "int extra(void){return bar();}\n").unwrap();
    assert!(commit().contains("parsed=1 kind=full entries=16"));
    assert_eq!(cli(&["ref", "bar"]).0, "1.c:1\nmain.c:1\n");
    git(&["checkout", "--detach", "HEAD~4"]);
    fs::write(root.join("added.c"), "int extra(void){return foo();}\n").unwrap();
    assert!(commit().contains("kind=delta entries=1"));
    assert_eq!(cli(&["ref", "foo"]).0, "added.c:1\nmain.c:1\n");
    let bases:Vec<(i64,i64)>=db.prepare("SELECT base,(SELECT count(*) FROM files f WHERE f.snapshot=d.snapshot) FROM deltas d ORDER BY snapshot").unwrap()
        .query_map([],|r|Ok((r.get(0)?,r.get(1)?))).unwrap().collect::<Result<_,_>>().unwrap();
    assert_eq!(bases, [(1, 1), (1, 0), (1, 2), (1, 1)]);
    assert!(
        cli(&["index", "--rev", "HEAD~1"])
            .1
            .contains("cached=true parsed=0")
    );
    cli(&["index"]);
    let preview = cli(&["cache", "gc", "--keep", "1", "--dry-run"]).0;
    assert!(preview.contains("remove_snapshots=4"));
    assert!(preview.contains("full=2 delta=4"));
    let report = cli(&["cache", "gc", "--keep", "1"]).0;
    assert!(report.contains("full=1 delta=1 blobs=4"));
    assert_eq!(cli(&["ref", "foo"]).0, "added.c:1\nmain.c:1\n");
    assert!(
        cli(&["cache", "gc", "--keep", "0"])
            .0
            .contains("full=0 delta=0 blobs=0")
    );
    assert!(cli(&["index"]).1.contains("parsed=4 kind=full"));
}

#[test]
fn parallel_and_serial_indexes_agree() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| command(root, "git", args);
    let cli = |args: &[&str]| command(root, env!("CARGO_BIN_EXE_committags"), args);
    git(&["init"]);
    fs::write(root.join("def.c"), "int foo(void){return 0;}\n").unwrap();
    for i in 0..130 {
        fs::write(
            root.join(format!("{i}.c")),
            format!("int f{i}(void){{\n foo();\n return foo();\n}}\n"),
        )
        .unwrap();
    }
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "--no-gpg-sign",
        "-m",
        "Add multiple parser batches",
    ]);
    let serial = cli(&["ref", "foo", "-j", "1"]).0;
    assert_eq!(serial.lines().count(), 260);
    assert!(serial.starts_with("0.c:2\n0.c:3\n"));
    cli(&["cache", "gc", "--keep", "0"]);
    assert_eq!(cli(&["ref", "foo", "-j", "2"]).0, serial);
}

#[test]
fn legacy_and_new_ranges_share_definitions_and_survive_gc() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| command(root, "git", args);
    let cli = |args: &[&str]| command(root, env!("CARGO_BIN_EXE_committags"), args);
    let commit = || {
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--no-gpg-sign",
            "-m",
            "Add symbols",
        ]);
    };
    git(&["init"]);
    fs::write(
        root.join("old.c"),
        "int foo(void){return 1;}\nint old(void){return foo();}\n",
    )
    .unwrap();
    commit();
    cli(&["index"]);
    let db = rusqlite::Connection::open(root.join(".git/committags/metadata.sqlite3")).unwrap();
    db.execute_batch(
        "INSERT INTO tags SELECT symbol,def,blob,line FROM ranged_tags;
        DROP TABLE ranged_tags; DROP TABLE tag_ranges;
        INSERT INTO blobs(id,oid,ext,config) VALUES(1023,'unused','c',1);",
    )
    .unwrap();
    assert_eq!(cli(&["ref", "foo"]).0, "old.c:2\n");
    for name in ["a", "b"] {
        fs::write(
            root.join(format!("{name}.c")),
            format!("int {name}(void){{return foo();}}\n"),
        )
        .unwrap();
    }
    commit();
    let expected = "a.c:1\nb.c:1\nold.c:2\n";
    assert_eq!(cli(&["ref", "foo"]).0, expected);
    let ranges = || {
        db.query_row("SELECT count(*) FROM tag_ranges", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(ranges(), 2);
    cli(&["cache", "gc", "--keep", "1"]);
    assert_eq!(cli(&["ref", "foo"]).0, expected);
    cli(&["cache", "gc", "--keep", "0"]);
    assert_eq!(ranges(), 0);
}
