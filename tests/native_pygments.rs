use std::{fs, path::Path, process::Command};

fn run(root: &Path, program: &str, args: &[&str]) -> (String, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    let log = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{program} {args:?}: {log}");
    (String::from_utf8(out.stdout).unwrap(), log)
}

fn exercise(compressed: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| run(root, "git", args);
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
    let invoke = |args: &[&str]| {
        let mut opts = Vec::new();
        if compressed {
            opts.push("--zstd");
        }
        opts.extend_from_slice(args);
        run(root, env!("CARGO_BIN_EXE_committags"), &opts)
    };
    let cli = |args: &[&str]| {
        let mut opts = vec!["--parser", "global-pygments"];
        opts.extend_from_slice(args);
        invoke(&opts)
    };
    git(&["init", "-q"]);
    for (name, source) in [
        ("lib.go", "package demo\nfunc Alpha() {}\n"),
        ("use.go", "package demo\nfunc Use(){ Alpha() }\n"),
        ("main.rs", "fn bravo() {}\nfn main(){ bravo(); }\n"),
        ("main.js", "function charlie() {}\ncharlie();\n"),
        ("main.ts", "function delta() {}\ndelta();\n"),
        (
            "main.c",
            "int echo(void){ return 0; }\nint main(void){ return echo(); }\n",
        ),
        ("a.go", "package demo\n"),
        ("b.go", "package demo\n"),
        ("c.go", "package demo\n"),
    ] {
        fs::write(root.join(name), source).unwrap();
    }
    commit();
    let global = || invoke(&["--parser", "global", "def", "Alpha"]);
    assert!(global().0.is_empty());
    assert!(cli(&["index"]).1.contains("parsed=7"));
    let tree = || invoke(&["def", "Alpha"]);
    let (hits, log) = tree();
    assert_eq!(hits, "lib.go:2\n");
    assert!(log.contains("cached=false parsed=7"), "{log}");
    for mode in ["global", "default"] {
        let (hits, log) = invoke(&["--parser", mode, "def", "echo"]);
        assert_eq!(hits, "main.c:1\n");
        assert!(log.contains("cached=true parsed=0"), "{log}");
    }
    for mode in ["tree-sitter", "native-pygments"] {
        let (hits, log) = invoke(&["--parser", mode, "def", "Alpha"]);
        assert_eq!(hits, "lib.go:2\n");
        assert!(log.contains("cached=true parsed=0"), "{log}");
    }
    for (name, def, reference) in [
        ("Alpha", "lib.go:2", "use.go:2"),
        ("bravo", "main.rs:1", "main.rs:2"),
        ("charlie", "main.js:1", "main.js:2"),
        ("delta", "main.ts:1", "main.ts:2"),
        ("echo", "main.c:1", "main.c:2"),
    ] {
        let (result, log) = cli(&["def", name]);
        assert_eq!(result.trim(), def);
        assert!(log.contains("cached=true parsed=0"));
        assert_eq!(cli(&["ref", name]).0.trim(), reference);
    }
    assert!(cli(&["def", "Probe"]).0.is_empty());
    assert!(global().0.is_empty());
    fs::write(root.join("lib.go"), "package demo\nfunc Other() {}\n").unwrap();
    commit();
    let (result, log) = cli(&["ref", "Alpha"]);
    assert!(result.is_empty());
    assert!(log.contains("parsed=1 kind=delta"), "{log}");
    fs::write(root.join("lib.go"), "package demo\n").unwrap();
    let (result, log) = cli(&["ref", "Alpha", "--rev", "HEAD~1"]);
    assert_eq!(result, "use.go:2\n");
    assert!(log.contains("cached=true parsed=0"));
    assert_eq!(cli(&["def", "Other"]).0, "lib.go:2\n");
}

#[test]
#[ignore = "requires GNU Global native-pygments and Universal Ctags"]
fn multilingual() {
    exercise(false);
    exercise(true);
}

#[cfg(unix)]
#[test]
#[ignore = "requires GNU Global native-pygments and Universal Ctags"]
fn silent_plugin_failure_rolls_back() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    run(root, "git", &["init", "-q"]);
    fs::write(root.join("demo.rs"), "fn example() {}\n").unwrap();
    run(root, "git", &["add", "demo.rs"]);
    run(
        root,
        "git",
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "Test",
        ],
    );
    let wrapper = root.join("global");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
if [ "$3" = "-rs" ]; then exit 0; fi
PATH="$ORIGINAL_PATH" exec global "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let bin = env!("CARGO_BIN_EXE_committags");
    let args = ["--parser", "global-pygments", "def", "example"];
    let result = Command::new(bin)
        .current_dir(root)
        .args(args)
        .env("ORIGINAL_PATH", &path)
        .env(
            "PATH",
            std::env::join_paths(
                std::iter::once(root.to_owned()).chain(std::env::split_paths(&path)),
            )
            .unwrap(),
        )
        .output()
        .unwrap();
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("failed -rs check"), "{error}");
    let (result, log) = run(root, bin, &args);
    assert!(log.contains("cached=false parsed=1"), "{log}");
    assert_eq!(result, "demo.rs:1\n");
}

#[test]
#[ignore = "requires GNU Global native-pygments and Universal Ctags"]
fn probe_is_reused_and_refreshes_when_import_paths_change() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    run(root, "git", &["init", "-q"]);
    run(
        root,
        "git",
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--allow-empty",
            "--no-gpg-sign",
            "-qm",
            "Empty",
        ],
    );
    let imports = root.join("imports");
    fs::create_dir(&imports).unwrap();
    let invoke = || {
        let result = Command::new(env!("CARGO_BIN_EXE_committags"))
            .current_dir(root)
            .env("PYTHONPATH", &imports)
            .args(["--parser", "global-pygments", "index"])
            .output()
            .unwrap();
        let log = String::from_utf8(result.stderr).unwrap();
        assert!(result.status.success(), "{log}");
        log
    };
    assert!(invoke().contains("cached=false"));
    let db = rusqlite::Connection::open(root.join(".git/committags/metadata.sqlite3")).unwrap();
    db.execute_batch("CREATE TABLE refreshes(id INTEGER);
        CREATE TRIGGER refresh AFTER INSERT ON pygments_probe BEGIN INSERT INTO refreshes VALUES(1); END;").unwrap();
    let refreshes = || {
        db.query_row("SELECT count(*) FROM refreshes", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert!(invoke().contains("cached=true"));
    assert_eq!(refreshes(), 0);
    fs::write(imports.join("pygments.py"), "__version__ = 'fixture'\n").unwrap();
    assert!(invoke().contains("cached=false"));
    assert_eq!(refreshes(), 1);
    fs::write(imports.join("pygments.py"), "__version__ = 'fixture-two'\n").unwrap();
    assert!(invoke().contains("cached=false"));
    assert_eq!(refreshes(), 2);
    fs::remove_file(imports.join("pygments.py")).unwrap();
    assert!(invoke().contains("cached=true"));
    assert_eq!(refreshes(), 3);
}
