use std::{fs, path::Path, process::Command};

fn run(cmd: &mut Command) -> (String, String) {
    let out = cmd.output().unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{cmd:?}: {err}");
    (
        String::from_utf8(out.stdout).unwrap().trim_end().into(),
        err,
    )
}

fn commit(dir: &Path) {
    run(Command::new("git").current_dir(dir).args(["add", "."]));
    run(Command::new("git").current_dir(dir).args([
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "--no-gpg-sign",
        "-qm",
        "Fixture",
    ]));
}

fn query(dir: &Path, db: &str, args: &[&str]) -> Vec<String> {
    let mut lines: Vec<_> = run(Command::new("global")
        .current_dir(dir)
        .env("GTAGSROOT", dir)
        .env("GTAGSDBPATH", db)
        .args(["--result=ctags"])
        .args(args))
    .0
    .lines()
    .map(String::from)
    .collect();
    lines.sort();
    lines
}

fn snapshot(dir: &Path, rev: &str) -> (String, String) {
    run(Command::new(env!("CARGO_BIN_EXE_committags"))
        .current_dir(dir)
        .args(["dbpath", "--cpp-only", "--rev", rev]))
}

#[test]
fn incremental_matches_clean_build_and_preserves_old_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    run(Command::new("git").current_dir(root).args(["init", "-q"]));
    fs::write(root.join("main.c"), "int main(void){return foo();}\n").unwrap();
    fs::write(root.join("old.c"), "int foo(void){return 1;}\n").unwrap();
    fs::write(root.join("drop.c"), "int gone(void){return 3;}\n").unwrap();
    fs::write(root.join("edit.c"), "int before(void){return 4;}\n").unwrap();
    commit(root);
    let (old, log) = snapshot(root, "HEAD");
    assert!(log.contains("kind=full extracted=4"));
    let previous =
        ["GTAGS", "GRTAGS", "GPATH"].map(|name| fs::read(Path::new(&old).join(name)).unwrap());
    fs::rename(root.join("old.c"), root.join("new name.c")).unwrap();
    fs::remove_file(root.join("drop.c")).unwrap();
    fs::write(root.join("edit.c"), "int after(void){return foo();}\n").unwrap();
    commit(root);
    let clean = tempfile::tempdir().unwrap();
    run(Command::new("gtags").current_dir(root).arg(clean.path()));
    fs::write(root.join("main.c"), "int dirty;\n").unwrap();
    let (new, log) = snapshot(root, "HEAD");
    assert!(log.contains("kind=incremental extracted=2"), "{log}");
    assert_ne!(old, new);
    for args in [["-d", ".*"], ["-r", ".*"], ["-P", ".*"]] {
        assert_eq!(
            query(root, &new, &args),
            query(root, clean.path().to_str().unwrap(), &args)
        );
    }
    assert_eq!(query(root, &new, &["-r", "foo"]).len(), 2);
    let (again, log) = snapshot(root, "HEAD~1");
    assert_eq!(again, old);
    assert!(log.contains("cached=true extracted=0"));
    assert_eq!(
        previous,
        ["GTAGS", "GRTAGS", "GPATH"].map(|name| fs::read(Path::new(&old).join(name)).unwrap())
    );
    assert_eq!(
        fs::read_to_string(root.join("main.c")).unwrap(),
        "int dirty;\n"
    );
}

#[test]
#[ignore = "requires native-pygments, Universal Ctags and Python Pygments"]
fn native_pygments() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    run(Command::new("git").current_dir(root).args(["init", "-q"]));
    for (file, text) in [
        (
            "demo.go",
            "package demo\nfunc Alpha() {}\nfunc Use() { Alpha() }\n",
        ),
        ("demo.rs", "fn bravo() {}\nfn main() { bravo(); }\n"),
        ("demo.js", "function charlie() {}\ncharlie();\n"),
        ("demo.ts", "function delta() {}\ndelta();\n"),
    ] {
        fs::write(root.join(file), text).unwrap();
    }
    commit(root);
    let (db, _) = run(Command::new(env!("CARGO_BIN_EXE_committags"))
        .current_dir(root)
        .arg("dbpath"));
    for name in ["Alpha", "bravo", "charlie", "delta"] {
        for kind in ["-d", "-r"] {
            assert_eq!(query(root, &db, &[kind, name]).len(), 1, "{kind} {name}");
        }
    }
    assert_ne!(db, snapshot(root, "HEAD").0);
}

#[cfg(unix)]
#[test]
fn activation_is_local_to_each_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    run(Command::new("git").current_dir(root).args(["init", "-q"]));
    fs::write(root.join("foo.c"), "int first(void){return 1;}\n").unwrap();
    commit(root);
    let linked = root.join("linked");
    run(Command::new("git")
        .current_dir(root)
        .args(["worktree", "add", "--detach", "linked", "HEAD"]));
    let activate = |path: &Path| {
        let db = run(Command::new(env!("CARGO_BIN_EXE_committags"))
            .current_dir(path)
            .args(["dbpath", "--cpp-only", "--activate"]))
        .0;
        let gitdir = run(Command::new("git")
            .current_dir(path)
            .args(["rev-parse", "--absolute-git-dir"]))
        .0;
        let current = Path::new(&gitdir).join("committags/current");
        assert_eq!(fs::read_link(&current).unwrap(), Path::new(&db));
        current
    };
    let main_link = activate(root);
    let other_link = activate(&linked);
    let old = fs::read_link(&other_link).unwrap();
    fs::write(root.join("foo.c"), "int second(void){return 2;}\n").unwrap();
    run(Command::new("git").current_dir(root).args([
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "--no-gpg-sign",
        "-qam",
        "Change",
    ]));
    activate(root);
    snapshot(root, "HEAD~1");
    assert_eq!(fs::read_link(other_link).unwrap(), old);
    assert_ne!(fs::read_link(&main_link).unwrap(), old);
    assert_eq!(
        query(root, main_link.to_str().unwrap(), &["-d", "second"]).len(),
        1
    );
}
