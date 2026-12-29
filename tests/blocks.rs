use std::{fs, process::Command};

#[test]
fn compressed_search_delta_and_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let git = |args: &[&str]| run(root, "git", args);
    let cli = |args: &[&str]| run(root, env!("CARGO_BIN_EXE_committags"), args);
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
            "Change source",
        ]);
    };
    git(&["init"]);
    for i in 0..260 {
        fs::write(
            root.join(format!("f{i}.c")),
            format!("int f{i}(void){{\n foo();\n return foo();\n}}\n"),
        )
        .unwrap();
    }
    fs::write(root.join("def.c"), "int foo(void){return 1;}\n").unwrap();
    commit();
    let output = cli(&[
        "--zstd",
        "--block-kib",
        "1",
        "--zstd-level",
        "1",
        "ref",
        "foo",
    ]);
    assert_eq!(output.lines().count(), 520);
    assert!(!root.join(".git/committags/metadata.sqlite3").exists());
    assert_eq!(output, cli(&["ref", "foo"]));
    fs::remove_file(root.join("def.c")).unwrap();
    commit();
    assert_eq!(cli(&["--zstd", "ref", "foo"]), "");
    assert_eq!(cli(&["--zstd", "ref", "foo", "--rev", "HEAD~1"]), output);
    cli(&["--zstd", "cache", "gc", "--keep", "0"]);
    assert_eq!(cli(&["--zstd", "ref", "foo", "--rev", "HEAD~1"]), output);
}

#[test]
fn gc_does_not_alias_deleted_blob_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let git = |args: &[&str]| run(root, "git", args);
    let cli = |args: &[&str]| run(root, env!("CARGO_BIN_EXE_committags"), args);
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
            "Change source",
        ]);
        cli(&["--zstd", "index"]);
    };
    git(&["init"]);
    fs::write(root.join("a.c"), "int alive(void){return 1;}\n").unwrap();
    fs::write(root.join("b.c"), "int gone(void){return 1;}\n").unwrap();
    commit();
    fs::remove_file(root.join("b.c")).unwrap();
    commit();
    cli(&["--zstd", "cache", "gc", "--keep", "1"]);
    fs::write(root.join("b.c"), "int fresh(void){return 2;}\n").unwrap();
    commit();
    assert_eq!(cli(&["--zstd", "def", "gone"]), "");
    assert_eq!(cli(&["--zstd", "def", "alive"]), "a.c:1\n");
    assert_eq!(cli(&["--zstd", "def", "fresh"]), "b.c:1\n");
}

fn run(root: &std::path::Path, bin: &str, args: &[&str]) -> String {
    let out = Command::new(bin)
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
