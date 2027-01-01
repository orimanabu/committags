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

#[test]
fn rust_qualified_calls_follow_scope_and_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir(root).unwrap();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("lib.rs"),
        r#"mod left {
    pub struct A;
    impl A {
        pub fn new() -> Self { Self }
        pub fn run(&self) {}
        fn again(&self) { self.run(); Self::run(self); }
    }
    pub fn start() {}
}
mod right {
    pub struct B;
    impl B { pub fn run(&self) {} }
    pub fn start() {}
}
"#,
    )
    .unwrap();
    let calls = r#"fn f(x: &Alias, other: right::B) {
    x.run();
    { let x = unknown(); x.run(); }
    { let x = right::B {}; x.run(); }
    x.run();
    let a = Alias::new();
    a
        .run();
    other.run();
    crate::left::start();
    right::start();
    left::A::run(x);
}
use crate::left::{A as Alias};
"#;
    fs::write(root.join("calls.rs"), calls).unwrap();
    commit(root);
    for compressed in [false, true] {
        let query = |args: &[&str]| cli(root, compressed, args).0;
        assert_eq!(query(&["def", "run"]), "lib.rs:5\nlib.rs:12\n");
        assert_eq!(query(&["def", "left::A::run"]), "lib.rs:5\n");
        assert_eq!(
            query(&["ref", "A::run"]),
            "calls.rs:2\ncalls.rs:5\ncalls.rs:8\ncalls.rs:12\nlib.rs:6\n"
        );
        assert_eq!(query(&["ref", "right::B::run"]), "calls.rs:4\ncalls.rs:9\n");
        assert_eq!(query(&["ref", "left::start"]), "calls.rs:10\n");
        assert_eq!(query(&["ref", "right::start"]), "calls.rs:11\n");
        assert_eq!(query(&["ref", "A::new"]), "calls.rs:6\n");
        assert!(query(&["ref", "Alias::run"]).is_empty());
    }
    fs::write(root.join("calls.rs"), "fn f(x: &right::B) { x.run(); }\n").unwrap();
    commit(root);
    for compressed in [false, true] {
        assert_eq!(cli(root, compressed, &["ref", "A::run"]).0, "lib.rs:6\n");
        assert_eq!(
            cli(root, compressed, &["--rev", "HEAD~1", "ref", "B::run"]).0,
            "calls.rs:4\ncalls.rs:9\n"
        );
    }
}

#[test]
fn rust_qualified_names_keep_ambiguous_suffixes_and_require_live_definitions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir(root).unwrap();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("types.rs"),
        r#"mod a {
    pub struct Job;
    impl Job { pub fn run(&self) {} }
}
mod b {
    pub struct Job;
    impl Job { pub fn run(&self) {} }
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("caller.rs"),
        "fn f(x: &a::Job) { x.run(); }\nfn g(x: &b::Job) { x.run(); }\n",
    )
    .unwrap();
    commit(root);
    let query = |args: &[&str]| cli(root, false, args).0;
    assert_eq!(query(&["def", "Job::run"]), "types.rs:3\ntypes.rs:7\n");
    assert_eq!(query(&["ref", "Job::run"]), "caller.rs:1\ncaller.rs:2\n");
    assert_eq!(query(&["ref", "a::Job::run"]), "caller.rs:1\n");
    fs::remove_file(root.join("types.rs")).unwrap();
    commit(root);
    assert!(query(&["ref", "Job::run"]).is_empty());
    assert_eq!(
        query(&["--rev", "HEAD~1", "ref", "b::Job::run"]),
        "caller.rs:2\n"
    );
}

#[test]
fn rust_modules_follow_manifest_and_revision_without_checkout() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir_all(root.join("code/parts/nested")).unwrap();
    git(root, &["init", "-q"]);
    let manifest = |file: &str| {
        fs::write(
            root.join("Cargo.toml"),
            format!("[package]\nname='demo'\n[lib]\npath='code/{file}.rs'\n"),
        )
        .unwrap();
    };
    manifest("one");
    fs::write(
        root.join("code/one.rs"),
        "mod parts;\n#[path = \"alternate.rs\"] mod api;\n",
    )
    .unwrap();
    fs::write(
        root.join("code/two.rs"),
        "#[path=\"alternate.rs\"] mod renamed;\n",
    )
    .unwrap();
    fs::write(root.join("code/parts.rs"), "mod nested;\n").unwrap();
    fs::write(
        root.join("code/parts/nested/mod.rs"),
        "pub fn run() {}\nmod child;\n",
    )
    .unwrap();
    let src = "pub struct Job;\nimpl Job { pub fn run(&self) {} }\npub fn run() {}\n";
    for path in [
        "code/parts/nested/child.rs",
        "code/alternate.rs",
        "code/api.rs",
    ] {
        fs::write(root.join(path), src).unwrap();
    }
    for i in 0..10 {
        fs::write(root.join(format!("code/unused{i}.rs")), "fn run() {}").unwrap();
    }
    commit(root);
    for z in [false, true] {
        let def = |name| cli(root, z, &["def", name]).0;
        assert_eq!(
            def("crate::parts::nested::run"),
            "code/parts/nested/mod.rs:1\n"
        );
        assert_eq!(
            def("parts::nested::child::Job::run"),
            "code/parts/nested/child.rs:2\n"
        );
        assert_eq!(def("api::run"), "code/alternate.rs:3\n");
        assert_eq!(def("crate::api::Job::run"), "code/alternate.rs:2\n");
        assert_eq!(def("crate::api::Job"), "code/alternate.rs:1\n");
        assert!(def("crate::renamed::run").is_empty());
    }
    manifest("two");
    commit(root);
    manifest("one");
    for z in [false, true] {
        let result = cli(root, z, &["def", "crate::renamed::run"]);
        assert!(result.1.contains("parsed=1 kind=delta"), "{}", result.1);
        assert_eq!(result.0, "code/alternate.rs:3\n");
        assert!(cli(root, z, &["def", "api::run"]).0.is_empty());
        assert_eq!(
            cli(root, z, &["--rev", "HEAD~1", "def", "api::run"]).0,
            "code/alternate.rs:3\n"
        );
        cli(root, z, &["cache", "gc", "--keep", "2"]);
        assert_eq!(
            cli(root, z, &["def", "renamed::run"]).0,
            "code/alternate.rs:3\n"
        );
    }
}

#[test]
fn rust_suffix_lookup_keeps_boundaries_and_merges_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir_all(root.join("src/outer")).unwrap();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("src/lib.rs"),
        r#"mod outer { mod nested; }
struct Job;
impl Job { fn run() {} }
mod other {
    pub struct Job;
    impl Job { pub fn run() {} }
    pub struct JobQueue;
    impl JobQueue { pub fn run() {} }
}
fn calls() {
    Job::run(); other::Job::run();
    other::Job::run();
    other::JobQueue::run();
}
"#,
    )
    .unwrap();
    fs::write(root.join("src/outer/nested.rs"), "fn execute() {}").unwrap();
    commit(root);
    for z in [false, true] {
        let query = |args: &[&str]| cli(root, z, args).0;
        assert_eq!(query(&["def", "Job::run"]), "src/lib.rs:3\nsrc/lib.rs:6\n");
        assert_eq!(
            query(&["ref", "Job::run"]),
            "src/lib.rs:11\nsrc/lib.rs:12\n"
        );
        assert_eq!(query(&["def", "crate::Job::run"]), "src/lib.rs:3\n");
        assert_eq!(
            query(&["def", "crate::outer::nested::execute"]),
            "src/outer/nested.rs:1\n"
        );
        assert!(query(&["def", "JobQ::run"]).is_empty());
    }
}

#[test]
fn rust_parent_changes_and_cfg_paths_survive_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir_all(root.join("src")).unwrap();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("src/lib.rs"),
        r#"#[cfg(unix)]
#[path = "a.rs"]
mod platform;
#[cfg(windows)]
#[path = "b.rs"]
mod platform;
"#,
    )
    .unwrap();
    for path in ["a", "b", "platform"] {
        fs::write(root.join(format!("src/{path}.rs")), "pub fn start() {}").unwrap();
    }
    commit(root);
    let search = ["def", "crate::platform::start"];
    for z in [false, true] {
        assert_eq!(cli(root, z, &search).0, "src/a.rs:1\nsrc/b.rs:1\n");
    }
    fs::write(root.join("src/lib.rs"), "mod platform;").unwrap();
    commit(root);
    for z in [false, true] {
        assert_eq!(cli(root, z, &search).0, "src/platform.rs:1\n");
        cli(root, z, &["cache", "gc", "--keep", "1"]);
        assert_eq!(cli(root, z, &search).0, "src/platform.rs:1\n");
        assert_eq!(
            cli(
                root,
                z,
                &["def", "crate::platform::start", "--rev", "HEAD~1"]
            )
            .0,
            "src/a.rs:1\nsrc/b.rs:1\n"
        );
    }
}

#[test]
fn rust_imports_resolve_calls_within_the_selected_crate_and_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir_all(root.join("other")).unwrap();
    git(root, &["init", "-q"]);
    let lib = "mod left; mod right; mod caller;\n";
    fs::write(root.join("lib.rs"), lib).unwrap();
    let module = "pub struct Job;\nimpl Job { pub fn run() {} }\npub fn start() {}\n";
    for file in ["left.rs", "right.rs"] {
        fs::write(root.join(file), module).unwrap();
    }
    let caller = r#"use crate::left::Job;
use crate::right::Job as Other;
use crate::left::{Job as Alias, start};
fn f() {
    Job::run();
    Other::run();
    Alias::run();
    start();
    let start = || {};
    start();
}
"#;
    fs::write(root.join("caller.rs"), caller).unwrap();
    // The same caller blob belongs to another crate without a left module.
    fs::write(root.join("other/lib.rs"), "mod caller; mod right;\n").unwrap();
    fs::write(root.join("other/caller.rs"), caller).unwrap();
    fs::write(root.join("other/right.rs"), module).unwrap();
    commit(root);
    for z in [false, true] {
        let query = |key: &str| cli(root, z, &["ref", key]).0;
        for prefix in ["", "crate::"] {
            assert_eq!(
                query(&format!("{prefix}left::Job::run")),
                "caller.rs:5\ncaller.rs:7\n"
            );
            assert_eq!(
                query(&format!("{prefix}right::Job::run")),
                "caller.rs:6\nother/caller.rs:6\n"
            );
            assert_eq!(query(&format!("{prefix}left::start")), "caller.rs:8\n");
        }
        assert_eq!(
            query("Job::run"),
            "caller.rs:5\ncaller.rs:6\ncaller.rs:7\nother/caller.rs:5\nother/caller.rs:6\nother/caller.rs:7\n"
        );
    }
    fs::write(root.join("lib.rs"), "mod right; mod caller;\n").unwrap();
    commit(root);
    for z in [false, true] {
        assert!(cli(root, z, &["ref", "left::Job::run"]).0.is_empty());
        assert_eq!(
            cli(
                root,
                z,
                &["--rev", "HEAD~1", "ref", "crate::left::Job::run"]
            )
            .0,
            "caller.rs:5\ncaller.rs:7\n"
        );
    }
}

#[test]
fn go_packages_receivers_and_shadowing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    for dir in ["left", "right", "client"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    git(root, &["init", "-q"]);
    fs::write(root.join("go.mod"), "module example.org/demo\n").unwrap();
    let types = r#"package jobs
type Job[T any] struct{}
func (j *Job[T]) Run() {}
func (j *Job[T]) Again() { j.Run() }
type Other struct{}
func (Other) Run() {}
func Start() {}
"#;
    for dir in ["left", "right"] {
        fs::write(root.join(dir).join("jobs.go"), types).unwrap();
    }
    fs::write(
        root.join("left/local.go"),
        r#"package jobs
func work(j, k *Job[int]) {
    j.Run()
    { j := Other{}; j.Run() }
    { j := unknown(); j.Run() }
    j.Run()
    k.Run()
    var o Other
    o.Run()
    Start()
    Start := func() {}
    Start()
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("client/main.go"),
        r#"package client
import (
    l "example.org/demo/left"
    r "example.org/demo/right"
)
func use(a *l.Job[int]) {
    a.Run()
    b := &r.Job[int]{}
    b.Run()
    l.Start()
    { l := unknown(); l.Start() }
    c := new(l.Other)
    c.Run()
}
"#,
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        let query = |op: &str, key: &str| cli(root, z, &[op, key]).0;
        assert_eq!(
            query("def", "Run"),
            "left/jobs.go:3\nleft/jobs.go:6\nright/jobs.go:3\nright/jobs.go:6\n"
        );
        assert_eq!(query("def", "Job.Run"), "left/jobs.go:3\nright/jobs.go:3\n");
        assert_eq!(query("def", "jobs.Job.Run"), query("def", "Job.Run"));
        assert_eq!(
            query("def", "example.org/demo/left.Job.Run"),
            "left/jobs.go:3\n"
        );
        assert_eq!(
            query("ref", "example.org/demo/left.Job.Run"),
            "client/main.go:7\nleft/jobs.go:4\nleft/local.go:3\nleft/local.go:6\nleft/local.go:7\n"
        );
        assert_eq!(
            query("ref", "example.org/demo/right.Job.Run"),
            "client/main.go:9\nright/jobs.go:4\n"
        );
        assert_eq!(
            query("ref", "jobs.Other.Run"),
            "client/main.go:13\nleft/local.go:4\nleft/local.go:9\n"
        );
        assert_eq!(
            query("ref", "jobs.Start"),
            "client/main.go:10\nleft/local.go:10\n"
        );
    }
}

#[test]
fn go_module_paths_follow_snapshots_and_interface_receivers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    for dir in ["api", "cmd", "nested/api"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    git(root, &["init", "-q"]);
    fs::write(root.join("go.mod"), "module demo.org/main\n").unwrap();
    fs::write(root.join("nested/go.mod"), "module demo.org/nested\n").unwrap();
    let api = "package api\ntype Runner interface { Run() }\nfunc Start() {}\n";
    for dir in ["api", "nested/api"] {
        fs::write(root.join(dir).join("api.go"), api).unwrap();
    }
    for i in 0..12 {
        fs::write(root.join(format!("api/z{i}.go")), "package api\n").unwrap();
    }
    fs::write(
        root.join("cmd/main.go"),
        r#"package main
import "demo.org/main/api"
func invoke(r api.Runner) {
    r.Run()
    api.Start()
}
"#,
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        let query = |op: &str, s: &str| cli(root, z, &[op, s]).0;
        assert_eq!(
            query("def", "demo.org/main/api.Runner.Run"),
            "api/api.go:2\n"
        );
        assert_eq!(query("ref", "api.Runner.Run"), "cmd/main.go:4\n");
        assert_eq!(query("ref", "demo.org/main/api.Runner"), "cmd/main.go:3\n");
        assert_eq!(query("ref", "demo.org/main/api.Start"), "cmd/main.go:5\n");
        assert!(query("ref", "demo.org/nested/api.Start").is_empty());
    }
    fs::write(root.join("go.mod"), "module demo.org/changed\n").unwrap();
    commit(root);
    for z in [false, true] {
        let (result, log) = cli(root, z, &["def", "demo.org/changed/api.Start"]);
        assert!(log.contains("parsed=1 kind=delta"), "{log}");
        assert_eq!(result, "api/api.go:3\n");
        assert!(cli(root, z, &["ref", "api.Start"]).0.is_empty());
        cli(root, z, &["cache", "gc", "--keep", "2"]);
        assert_eq!(
            cli(
                root,
                z,
                &["--rev", "HEAD~1", "ref", "demo.org/main/api.Start"]
            )
            .0,
            "cmd/main.go:5\n"
        );
    }
}

#[test]
fn typescript_scopes_and_relative_imports() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    for folder in ["a", "b"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    git(root, &["init", "-q"]);
    let service = r#"export class Store<T> {
    dispose() {}
    close() { this.dispose(); }
    static create() {}
    #clear() {}
    reset() { this.#clear(); }
}
export interface Runner { run(): void }
export function start() {}
"#;
    for folder in ["a", "b"] {
        fs::write(root.join(folder).join("store.ts"), service).unwrap();
        fs::write(
            root.join(folder).join("view.tsx"),
            r#"import { Store as S, start as begin } from './store.js';
import type { Runner } from './store';
import * as api from '../b/store';
class View {
    private subscriptions = new S<number>();
    constructor(private readonly job: Runner) {}
    render(s: S<number>) {
        s.dispose();
        { const s = unknown(); s.dispose(); }
        s.dispose();
        this.subscriptions.dispose();
        this.job.run();
        api.Store.create();
        const other = new api.Store();
        other.dispose();
        begin();
        return <div />;
    }
}
"#,
        )
        .unwrap();
    }
    commit(root);
    for z in [false, true] {
        let query = |op: &str, s: &str| cli(root, z, &[op, s]).0;
        assert_eq!(
            query("def", "Store.dispose"),
            "a/store.ts:2\nb/store.ts:2\n"
        );
        assert_eq!(query("def", "a/store.ts#Store.dispose"), "a/store.ts:2\n");
        assert_eq!(
            query("ref", "a/store.ts#Store.dispose"),
            "a/store.ts:3\na/view.tsx:8\na/view.tsx:10\na/view.tsx:11\n"
        );
        assert_eq!(
            query("ref", "b/store.ts#Store.dispose"),
            "a/view.tsx:15\nb/store.ts:3\nb/view.tsx:8\nb/view.tsx:10\nb/view.tsx:11\nb/view.tsx:15\n"
        );
        assert_eq!(query("ref", "a/store.ts#Runner.run"), "a/view.tsx:12\n");
        assert_eq!(
            query("ref", "Store.create"),
            "a/view.tsx:13\nb/view.tsx:13\n"
        );
        assert_eq!(query("def", "Store.#clear"), "a/store.ts:5\nb/store.ts:5\n");
        assert_eq!(query("ref", "a/store.ts#Store.#clear"), "a/store.ts:6\n");
        assert_eq!(query("ref", "a/store.ts#start"), "a/view.tsx:16\n");
        assert!(query("ref", "dispose").contains("a/view.tsx:9\n"));
    }
}

#[test]
fn typescript_default_import_and_moved_caller_follow_history() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    for d in ["one", "two"] {
        fs::create_dir_all(root.join(d).join("lib")).unwrap();
    }
    git(root, &["init", "-q"]);
    for d in ["one", "two"] {
        fs::write(
            root.join(d).join("lib/index.ts"),
            "export default class Stream { flush() {} }\n",
        )
        .unwrap();
    }
    fs::write(
        root.join("one/client.ts"),
        "import Local from './lib';\nconst x = new Local();\nx.flush();\n",
    )
    .unwrap();
    for i in 0..16 {
        fs::write(root.join(format!("extra{i}.ts")), "// empty\n").unwrap();
    }
    commit(root);
    for z in [false, true] {
        assert_eq!(
            cli(root, z, &["ref", "one/lib/index.ts#Stream.flush"]).0,
            "one/client.ts:3\n"
        );
        assert_eq!(
            cli(root, z, &["ref", "one/lib/index.ts#Stream"]).0,
            "one/client.ts:2\n"
        );
    }
    fs::rename(root.join("one/client.ts"), root.join("two/client.ts")).unwrap();
    commit(root);
    for z in [false, true] {
        let (hits, log) = cli(root, z, &["ref", "two/lib/index.ts#Stream.flush"]);
        assert!(log.contains("parsed=0 kind=delta"), "{log}");
        assert_eq!(hits, "two/client.ts:3\n");
        assert!(
            cli(root, z, &["ref", "one/lib/index.ts#Stream.flush"])
                .0
                .is_empty()
        );
        cli(root, z, &["cache", "gc", "--keep", "2"]);
        assert_eq!(
            cli(
                root,
                z,
                &["ref", "one/lib/index.ts#Stream.flush", "--rev", "HEAD~1"]
            )
            .0,
            "one/client.ts:3\n"
        );
    }
}

#[test]
fn typescript_barrels_inheritance_and_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    fs::write(root.join("base.ts"), "export default class Base<T> { run() {} }\nexport interface Api { update(): void }\nexport function start() {}\n").unwrap();
    fs::write(root.join("other.ts"), "export function start() {}\n").unwrap();
    fs::write(root.join("barrel.ts"), "export { default as Parent, type Api, start as begin } from './base.js';\nexport * from './index';\n").unwrap();
    fs::write(root.join("index.ts"), "export * from './barrel';\n").unwrap();
    fs::write(
        root.join("child.ts"),
        r#"import { Parent as P, Api, begin } from './index.js';
export class Child extends P<number> { call() { this.run(); } }
class Grandchild extends Child { test() { this.run(); } }
class Override extends Child {
    run() { super.run(); }
    test() { this.run(); }
}
interface Extended extends Api { }
function invoke(a: Extended) { a.update(); }
begin();
new Grandchild().run();
"#,
    )
    .unwrap();
    fs::write(
        root.join("ambiguous.ts"),
        "export * from './base';\nexport * from './other';\n",
    )
    .unwrap();
    fs::write(
        root.join("client.ts"),
        "import { start } from './ambiguous';\nstart();\n",
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        let query = |op: &str, s: &str| cli(root, z, &[op, s]).0;
        assert_eq!(query("def", "child.ts#Grandchild.run"), "base.ts:1\n");
        assert_eq!(query("def", "index.ts#Parent.run"), "base.ts:1\n");
        assert_eq!(query("def", "Override.run"), "child.ts:5\n");
        assert_eq!(
            query("ref", "base.ts#Base.run"),
            "child.ts:2\nchild.ts:3\nchild.ts:5\nchild.ts:11\n"
        );
        assert_eq!(query("ref", "Override.run"), "child.ts:6\n");
        assert_eq!(query("ref", "base.ts#Api.update"), "child.ts:9\n");
        assert_eq!(query("ref", "base.ts#start"), "child.ts:10\n");
        assert_eq!(query("def", "ambiguous.ts#start"), "");
    }
    fs::write(
        root.join("index.ts"),
        "export { start as begin } from './other';\n",
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        assert_eq!(cli(root, z, &["ref", "base.ts#start"]).0, "");
        assert_eq!(cli(root, z, &["ref", "other.ts#start"]).0, "child.ts:10\n");
        assert_eq!(
            cli(root, z, &["ref", "base.ts#start", "--rev", "HEAD~1"]).0,
            "child.ts:10\n"
        );
    }
}

#[test]
fn typescript_explicit_returns_follow_the_declaring_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("types.ts"),
        "export class First { run() {} }\nexport class Second { run() {} }\n",
    )
    .unwrap();
    fs::write(
        root.join("client.tsx"),
        r#"import { make as build, Factory as F } from './factory.js';
import { First } from './types';
build().run();
const result = build();
result.run();
F.create().run();
class View {
    field = F.create();
    test() { this.field.run(); }
}
function use(x: unknown) { (x as First).run(); }
function shadow(build: unknown) { build().run(); }
"#,
    )
    .unwrap();
    for i in 0..16 {
        fs::write(root.join(format!("extra{i}.ts")), "// empty\n").unwrap();
    }
    for ty in ["First", "Second"] {
        fs::write(root.join("factory.ts"),format!("import {{ {ty} as Result }} from './types';\nexport function make(): Result {{ return new Result(); }}\nexport class Factory {{ static create(): Result {{ return make(); }} }}\n")).unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", &format!("types.ts#{ty}.run")]);
            let common = "client.tsx:3\nclient.tsx:5\nclient.tsx:6\nclient.tsx:9\n";
            let first = format!("{common}client.tsx:11\n");
            if ty == "First" {
                assert_eq!(hits, first);
            } else {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert_eq!(hits, common);
                assert_eq!(
                    cli(root, z, &["ref", "types.ts#First.run"]).0,
                    "client.tsx:11\n"
                );
                assert_eq!(
                    cli(root, z, &["ref", "types.ts#First.run", "--rev", "HEAD~1"]).0,
                    first
                );
            }
        }
    }
}

#[test]
fn python_modules_inheritance_and_shadowing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir_all(root.join("pkg")).unwrap();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("pkg/core.py"),
        r#"class Engine:
    @classmethod
    def generate(cls): pass
    def run(self): self.generate()

async def launch():
    helper()
def helper(): pass
"#,
    )
    .unwrap();
    fs::write(
        root.join("pkg/__init__.py"),
        "if TYPE_CHECKING:\n    from .core import Engine as LLM\n",
    )
    .unwrap();
    fs::write(
        root.join("client.py"),
        r#"from pkg import LLM as Model
from pkg import core
import pkg.core as api
from pkg.core import helper as begin

class Child(Model):
    def run(self): self.generate()
class Override(Child):
    def generate(self): super().generate()
    def test(self): self.generate()

class Worker:
    def __init__(self): self.llm = Model()
    async def run(self): self.llm.generate()

def test(m: Model):
    m.generate()
    core.Engine().generate()
    api.Engine.generate()
    llm = Model()
    llm.generate()
    llm = unknown()
    llm.generate()
    begin()
    # llm.generate()
    text = "llm.generate()"
"#,
    )
    .unwrap();
    fs::write(
        root.join("other.pyi"),
        "class Engine:\n    def generate(self): ...\n",
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        let query = |op: &str, s: &str| cli(root, z, &[op, s]).0;
        assert_eq!(
            query("def", "Engine.generate"),
            "other.pyi:2\npkg/core.py:3\n"
        );
        assert_eq!(query("def", "Child.generate"), "pkg/core.py:3\n");
        assert_eq!(
            query("def", "pkg/__init__.py#LLM.generate"),
            "pkg/core.py:3\n"
        );
        assert_eq!(
            query("ref", "pkg/core.py#Engine.generate"),
            "client.py:7\nclient.py:9\nclient.py:14\nclient.py:17\nclient.py:18\nclient.py:19\nclient.py:21\npkg/core.py:4\n"
        );
        assert_eq!(query("ref", "Override.generate"), "client.py:10\n");
        assert_eq!(
            query("ref", "pkg/core.py#helper"),
            "client.py:24\npkg/core.py:7\n"
        );
        assert_eq!(query("def", "launch"), "pkg/core.py:6\n");
        let simple = query("ref", "generate");
        assert!(simple.contains("client.py:23\n"));
        assert!(!simple.contains("client.py:25\n") && !simple.contains("client.py:26\n"));
    }
}

#[test]
fn python_relative_imports_follow_renames_and_history() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    for dir in ["a", "b"] {
        fs::create_dir_all(root.join(dir).join("sub")).unwrap();
        fs::write(
            root.join(dir).join("models.py"),
            "class Model:\n    def save(self): pass\n",
        )
        .unwrap();
    }
    git(root, &["init", "-q"]);
    fs::write(
        root.join("a/sub/client.py"),
        "from .. import models\nclass Post(models.Model): pass\nPost().save()\n",
    )
    .unwrap();
    for i in 0..16 {
        fs::write(root.join(format!("extra{i}.py")), "# empty\n").unwrap();
    }
    commit(root);
    for z in [false, true] {
        assert_eq!(
            cli(root, z, &["ref", "a/models.py#Model.save"]).0,
            "a/sub/client.py:3\n"
        );
    }
    fs::rename(root.join("a/sub/client.py"), root.join("b/sub/client.py")).unwrap();
    commit(root);
    for z in [false, true] {
        let (hits, log) = cli(root, z, &["ref", "b/models.py#Model.save"]);
        assert!(log.contains("parsed=0 kind=delta"), "{log}");
        assert_eq!(hits, "b/sub/client.py:3\n");
        assert!(
            cli(root, z, &["ref", "a/models.py#Model.save"])
                .0
                .is_empty()
        );
        cli(root, z, &["cache", "gc", "--keep", "2"]);
        assert_eq!(
            cli(
                root,
                z,
                &["ref", "a/models.py#Model.save", "--rev", "HEAD~1"]
            )
            .0,
            "a/sub/client.py:3\n"
        );
    }
}

#[test]
fn python_optional_forward_annotations_and_late_initializers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("engine.py"),
        "class Engine:\n    def run(self): pass\n",
    )
    .unwrap();
    fs::write(root.join("use.py"),r#"import engine as m
from engine import Engine as E
import typing
from typing import Optional, Union
class Worker:
    declared: "m.Engine"
    def work(self):
        self.llm.run()
        self.declared.run()
        self.local.run()
    def __init__(self, model: Optional["E"]):
        self.llm = model
        self.local = E()
def test(a: E | None, b: None | m.Engine, c: "E", d: typing.Optional[E], e: "E | None", f: Union[E, None], g: E | Worker):
    a.run()
    b.run()
    c.run()
    d.run()
    e.run()
    f.run()
    g.run()
    print("E.run()")
"#).unwrap();
    commit(root);
    for z in [false, true] {
        assert_eq!(
            cli(root, z, &["ref", "engine.py#Engine.run"]).0,
            "use.py:8\nuse.py:9\nuse.py:10\nuse.py:15\nuse.py:16\nuse.py:17\nuse.py:18\nuse.py:19\nuse.py:20\nuse.py:21\n"
        );
    }
}

#[test]
fn python_rebindings_and_comprehension_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("scope.py"),
        r#"class A:
    def go(self): pass
class B(Exception):
    def go(self): pass
def f(x: A, y: A, z: A, w: A):
    x.go()
    for x in [B()]:
        x.go()
    x.go()
    with unknown() as y:
        y.go()
    y.go()
    try: pass
    except B as z:
        z.go()
    z.go()
    [w.go() for w in [B()]]
    w.go()
    for key, w in items:
        w.go()
"#,
    )
    .unwrap();
    commit(root);
    assert_eq!(
        cli(root, false, &["ref", "A.go"]).0,
        "scope.py:6\nscope.py:18\n"
    );
    assert_eq!(
        cli(root, false, &["ref", "B.go"]).0,
        "scope.py:8\nscope.py:9\nscope.py:15\nscope.py:17\n"
    );
}

#[test]
fn python_container_annotations_distinguish_elements_and_containers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("data.py"),r#"from typing import Sequence, List, Iterable
class Job:
    def run(self): pass

def f(xs: list[Job], ys: Sequence["Job"], zs: Iterable[Job], table: dict[str, Job], items: tuple[Job, ...]):
    xs[0].run()
    for x in xs: x.run()
    ys[-1].run()
    [z.run() for z in zs]
    table["k"].run()
    for v in table.values(): v.run()
    items[0].run()
    later: List[Job] = []
    later[0].run()
    xs.run()
    xs[1:].run()
    for key in table: key.run()
    zs[0].run()

class Factory:
    model = Job
    def process(self):
        instance = self.model()
        instance.run()
"#).unwrap();
    commit(root);
    for z in [false, true] {
        assert_eq!(
            cli(root, z, &["ref", "Job.run"]).0,
            "data.py:6\ndata.py:7\ndata.py:8\ndata.py:9\ndata.py:10\ndata.py:11\ndata.py:12\ndata.py:14\ndata.py:24\n"
        );
    }
}

#[test]
fn python_return_types_self_and_await_follow_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("models.py"),
        r#"from typing import Self
class A:
    def run(self): pass
    def chain(self) -> Self: return self
    def configure(self):
        self.ready = True
        return self
    def ambiguous(self, flag):
        if flag: return None
        return self
class B:
    def run(self): pass
"#,
    )
    .unwrap();
    fs::write(
        root.join("use.py"),
        r#"from factory import make as build, fetch, Factory
from models import A
from typing import Awaitable
async def test(f: Factory, pending: Awaitable[A]):
    x = build()
    x.run()
    build().run()
    (await fetch()).run()
    value = await f.get()
    value.run()
    A().chain().run()
    A().configure().run()
    (await pending).run()
    fetch().run()
    f.get().run()
    A().ambiguous(False).run()
    (await build()).run()
"#,
    )
    .unwrap();
    for i in 0..16 {
        fs::write(root.join(format!("extra{i}.py")), "# empty\n").unwrap();
    }
    for name in ["A", "B"] {
        fs::write(root.join("factory.py"),format!("from models import {name} as Result\ndef make() -> Result: ...\nasync def fetch() -> 'Result': ...\nclass Factory:\n    async def get(self) -> Result: ...\n")).unwrap();
        commit(root);
        for z in [false, true] {
            let calls = "use.py:6\nuse.py:7\nuse.py:8\nuse.py:10\n";
            let local = "use.py:11\nuse.py:12\nuse.py:13\n";
            let all = format!("{calls}{local}");
            let (hits, log) = cli(root, z, &["ref", "models.py#A.run"]);
            if name == "A" {
                assert_eq!(hits, all);
            } else {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert_eq!(hits, local);
                assert_eq!(cli(root, z, &["ref", "B.run"]).0, calls);
                assert_eq!(cli(root, z, &["ref", "A.run", "--rev", "HEAD~1"]).0, all);
            }
        }
    }
}

#[path = "tree_sitter/scope_cases.rs"]
mod scope_cases;
