use std::{fs, path::Path, process::Command};

fn run(cmd: &mut Command) -> (String, String) {
    let out = cmd.output().unwrap();
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{cmd:?}: {log}");
    (String::from_utf8(out.stdout).unwrap(), log)
}

fn git(root: &Path, args: &[&str]) {
    run(Command::new("git").current_dir(root).args(args));
}

fn commit(root: &Path) {
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "Fixture",
        ],
    );
}

fn cli(root: &Path, compressed: bool, args: &[&str]) -> (String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_committags"));
    cmd.current_dir(root).args(["--parser", "tree-sitter"]);
    if compressed {
        cmd.arg("--zstd");
    }
    #[cfg(unix)]
    {
        // Only Git is available. Any Global invocation would fail.
        let tools = root.parent().unwrap().join("tools");
        if !tools.exists() {
            fs::create_dir(&tools).unwrap();
            let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|dir| dir.join("git"))
                .find(|bin| bin.is_file())
                .unwrap();
            std::os::unix::fs::symlink(git.canonicalize().unwrap(), tools.join("git")).unwrap();
        }
        cmd.env("PATH", tools);
    }
    run(cmd.args(args))
}

#[test]
fn extracts_definitions_and_calls_without_global() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir(root).unwrap();
    git(root, &["init", "-q"]);
    let fixtures = [
        (
            "a.c",
            "alpha",
            "int\nalpha(void){return 0;}\nint use(void){return alpha()+alpha();}\n// alpha()\n",
        ),
        (
            "a.cpp",
            "beta",
            "namespace ns {\nint beta(){return 0;} }\nint use(){return ns::beta();}\n",
        ),
        (
            "a.go",
            "Gamma",
            "package demo\nfunc Gamma() {}\nfunc Use(){Gamma()}\n",
        ),
        (
            "a.rs",
            "delta",
            "mod util {\npub fn delta() {} }\nfn main(){util::delta();}\n",
        ),
        (
            "a.js",
            "epsilon",
            "// epsilon()\nconst epsilon = () => 1;\nepsilon();\nconst s = 'epsilon()';\n",
        ),
        (
            "a.jsx",
            "Widget",
            "// component\nfunction Widget(){return null;}\nconst page=<Widget/>;\n",
        ),
        (
            "a.ts",
            "zeta",
            "// typed\nfunction zeta(): number {return 1;}\nzeta();\n",
        ),
        (
            "a.tsx",
            "Card",
            "// typed component\nfunction Card(): any {return null;}\nconst page=<Card></Card>;\n",
        ),
    ];
    for (name, _, source) in fixtures {
        fs::write(root.join(name), source).unwrap();
    }
    fs::write(root.join("binary.rs"), b"fn binary() {}\0").unwrap();
    commit(root);
    for compressed in [false, true] {
        let query = |args: &[&str]| cli(root, compressed, args);
        assert!(query(&["index"]).1.contains("parsed=9"));
        for (file, symbol, _) in fixtures {
            let (def, log) = query(&["def", symbol]);
            assert!(log.contains("cached=true parsed=0"));
            assert_eq!(def, format!("{file}:2\n"), "{symbol}");
            assert_eq!(query(&["ref", symbol]).0, format!("{file}:3\n"), "{symbol}");
        }
        assert_eq!(query(&["def", "binary"]).0, "");
    }
}

#[test]
fn tree_changes_reuse_blob_tags_and_filter_references() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir(root).unwrap();
    git(root, &["init", "-q"]);
    fs::write(root.join("lib.rs"), "fn target() {}\n").unwrap();
    fs::write(root.join("call.rs"), "fn main(){ target(); }\n").unwrap();
    for n in 0..130 {
        fs::write(
            root.join(format!("file{n}.rs")),
            format!("fn sample{n}() {{}}\n"),
        )
        .unwrap();
    }
    commit(root);
    let query = |args: &[&str]| cli(root, true, args);
    assert!(query(&["index", "-j", "2"]).1.contains("parsed=132"));
    fs::rename(root.join("call.rs"), root.join("renamed file.rs")).unwrap();
    commit(root);
    let (hits, log) = query(&["ref", "target"]);
    assert!(log.contains("parsed=0 kind=delta"), "{log}");
    assert_eq!(hits, "renamed file.rs:1\n");
    fs::write(root.join("lib.rs"), "fn replacement() {}\n").unwrap();
    commit(root);
    let (hits, log) = query(&["ref", "target"]);
    assert!(log.contains("parsed=1 kind=delta"), "{log}");
    assert!(hits.is_empty());
    fs::write(root.join("lib.rs"), "fn dirty() {}\n").unwrap();
    assert_eq!(
        query(&["ref", "target", "--rev", "HEAD~2"]).0,
        "call.rs:1\n"
    );
    assert_eq!(query(&["def", "replacement"]).0, "lib.rs:1\n");
    assert_eq!(query(&["def", "dirty"]).0, "");
}

#[test]
fn global_and_tree_sitter_keep_separate_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir(root).unwrap();
    git(root, &["init", "-q"]);
    fs::write(root.join("fixture.rs"), "fn recover() {}\nfn broken(\n").unwrap();
    fs::write(root.join("fixture.c"), "int example(void) {return 0;}\n").unwrap();
    commit(root);
    let default = || {
        run(Command::new(env!("CARGO_BIN_EXE_committags"))
            .current_dir(root)
            .args(["def", "recover"]))
    };
    assert!(default().0.is_empty());
    let (result, log) = cli(root, false, &["def", "recover"]);
    assert_eq!(result, "fixture.rs:1\n");
    assert!(log.contains("parsed=2"));
    let (result, log) = default();
    assert!(result.is_empty());
    assert!(log.contains("cached=true parsed=0"));
}
