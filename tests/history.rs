use std::{fs, process::Command};

#[test]
fn history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |bin: &str, args: &[&str]| {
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
    };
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
