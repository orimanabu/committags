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
    let global = || {
        run(Command::new(env!("CARGO_BIN_EXE_committags"))
            .current_dir(root)
            .args(["--parser", "global", "def", "recover"]))
    };
    assert!(global().0.is_empty());
    let (result, log) = cli(root, false, &["def", "recover"]);
    assert_eq!(result, "fixture.rs:1\n");
    assert!(log.contains("parsed=2"));
    let (hits, log) = run(Command::new(env!("CARGO_BIN_EXE_committags"))
        .current_dir(root)
        .env("PATH", tmp.path().join("tools"))
        .args(["def", "recover"]));
    assert_eq!(hits, result);
    assert!(log.contains("cached=true parsed=0"));
    let (result, log) = global();
    assert!(result.is_empty());
    assert!(log.contains("cached=true parsed=0"));
}

#[test]
fn c_family_values_declarations_and_macro_bodies() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir(root).unwrap();
    git(root, &["init", "-q"]);
    let source = r#"void schedule(void);
void schedule(void) {}
void **make(void) { return 0; }
#define GFP_KERNEL 1
#define MASK (GFP_KERNEL | 2)
#define ALLOC(x) \
    alloc(x, GFP_KERNEL)
#define SKIP(GFP_KERNEL) (GFP_KERNEL)
#define DEBUG "schedule GFP_KERNEL"
void use(void) {
    void *ip = (void *)schedule;
    install(schedule);
    schedule();
    alloc(GFP_KERNEL | 1);
    // schedule(); GFP_KERNEL
    const char *s = "GFP_KERNEL schedule";
    { int schedule = 0; install(schedule); }
    void (*ptr)(void) = &schedule;
}
void shadow(int schedule) { install(schedule); }
#define INDIRECT() schedule()
#define TEXT "quoted \"schedule\"" /* schedule */
#define WITH_COMMENT(v) \
    (GFP_KERNEL | /* schedule */ \
    v | GFP_KERNEL)
#define HIDDEN(schedule) schedule /* GFP_KERNEL */ + GFP_KERNEL
"#;
    for suffix in ["c", "cpp"] {
        fs::write(root.join(format!("sample.{suffix}")), source).unwrap();
    }
    fs::write(
        root.join("method.cpp"),
        "struct Foo { void run(); };\nvoid Foo::run() {}\nvoid invoke(Foo &a) { a.run(); }\n",
    )
    .unwrap();
    commit(root);
    for zstd in [false, true] {
        let expect = |action: &str, name: &str, lines: &[usize]| {
            let mut expected = String::new();
            for ext in ["c", "cpp"] {
                for line in lines {
                    expected.push_str(&format!("sample.{ext}:{line}\n"));
                }
            }
            assert_eq!(
                cli(root, zstd, &[action, name]).0,
                expected,
                "{action} {name}"
            );
        };
        expect("def", "schedule", &[2]);
        expect("ref", "schedule", &[11, 12, 13, 18, 21]);
        expect("def", "make", &[3]);
        expect("def", "GFP_KERNEL", &[4]);
        expect("ref", "GFP_KERNEL", &[5, 7, 14, 24, 25, 26]);
        assert_eq!(cli(root, zstd, &["def", "run"]).0, "method.cpp:2\n");
        assert_eq!(cli(root, zstd, &["ref", "run"]).0, "method.cpp:3\n");
    }
}

#[test]
fn rust_constant_values_and_c_enum_references() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir(root).unwrap();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("flags.rs"),
        r#"pub const GFP_KERNEL: u32 = 1;
pub static DEFAULT_FLAGS: u32 = 0;
fn run() {
    reserve(GFP_KERNEL);
    reserve(flags::GFP_KERNEL);
    let mask = GFP_KERNEL | DEFAULT_FLAGS;
    let text = "GFP_KERNEL";
    wrap!(reserve(GFP_KERNEL));
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("enum.c"),
        "enum mark { MARK = 1 };\nint get(void) { return MARK; }\n",
    )
    .unwrap();
    commit(root);
    let query = |args: &[&str]| cli(root, false, args).0;
    assert_eq!(query(&["def", "GFP_KERNEL"]), "flags.rs:1\n");
    assert_eq!(
        query(&["ref", "GFP_KERNEL"]),
        "flags.rs:4\nflags.rs:5\nflags.rs:6\nflags.rs:8\n"
    );
    assert_eq!(query(&["def", "DEFAULT_FLAGS"]), "flags.rs:2\n");
    assert_eq!(query(&["ref", "DEFAULT_FLAGS"]), "flags.rs:6\n");
    assert_eq!(query(&["def", "MARK"]), "enum.c:1\n");
    assert_eq!(query(&["ref", "MARK"]), "enum.c:2\n");
}

#[cfg(unix)]
#[test]
fn a_worker_reuses_git_and_checks_its_exit_status() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir(root).unwrap();
    git(root, &["init", "-q"]);
    for n in 0..129 {
        fs::write(root.join(format!("{n}.rs")), format!("fn f{n}() {{}}")).unwrap();
    }
    commit(root);
    let wrapper = tmp.path().join("git");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
PATH="$ORIGINAL_PATH"
if [ "$1 $2" = "cat-file --batch" ]; then
    echo batch >> ../starts
    git "$@" || exit 1
    exit "$BATCH_STATUS"
fi
exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_committags"));
    cmd.current_dir(root)
        .env("ORIGINAL_PATH", std::env::var_os("PATH").unwrap())
        .env("PATH", tmp.path())
        .args(["-j", "1", "index"]);
    let failed = cmd.env("BATCH_STATUS", "1").output().unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("git cat-file failed"));
    let (_, log) = run(cmd.env("BATCH_STATUS", "0"));
    assert!(log.contains("parsed=129"), "{log}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("starts")).unwrap(),
        "batch\nbatch\n"
    );
}

#[test]
fn rust_type_paths_and_function_values() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir(root).unwrap();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("types.rs"),
        r#"mod types {
    pub struct Recipe;
    impl Recipe {
        pub fn make() -> Self { Self }
    }
}
use types::{Recipe};
type Alias = Vec<Recipe>;
struct Holder { value: Option<Box<Recipe>> }
enum Event { Ready(Recipe) }
fn update(value: &mut Recipe) -> types::Recipe {
    let copy: Recipe = Recipe::make();
    let factory = types::Recipe::make;
    register(Recipe::make);
    let _ = "Recipe::make";
    // Recipe::make();
    factory()
}
fn unrelated<Recipe>() {}
fn build() {
    let _ = types::Recipe;
    let _ = Recipe {};
    let _ = Recipe::<u8>::make();
    let _ = None::<types::Recipe>;
    let _ = None::<Recipe<u8>>;
    wrap!(Recipe::make());
    let _ = offset_of!(Recipe, value);
    wrap!(offset_of!(Recipe, value));
    wrap!(Recipe, value);
    wrap!("Recipe::make");
}
"#,
    )
    .unwrap();
    commit(root);
    for compressed in [false, true] {
        let expect = |op: &str, name: &str, lines: &[usize]| {
            let expected: String = lines.iter().map(|n| format!("types.rs:{n}\n")).collect();
            assert_eq!(
                cli(root, compressed, &[op, name]).0,
                expected,
                "{op} {name}"
            );
        };
        expect("def", "Recipe", &[2]);
        expect(
            "ref",
            "Recipe",
            &[
                3, 7, 8, 9, 10, 11, 12, 13, 14, 21, 22, 23, 24, 25, 26, 27, 28,
            ],
        );
        expect("def", "make", &[4]);
        expect("ref", "make", &[12, 13, 14, 23, 26]);
    }
}
