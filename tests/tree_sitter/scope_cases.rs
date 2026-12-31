//! CLI contracts and executable examples of known scope-resolution gaps.
//! See docs/scope-test-coverage.md for the coverage matrix and update procedure.
use super::{cli, commit, fs, git};
use std::path::Path;

struct Case<'a> {
    root: &'a Path,
    compressed: bool,
}

fn fixture(files: &[(&str, &str)], check: impl Fn(Case<'_>)) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    for (path, source) in files {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    git(&root, &["init", "-q"]);
    commit(&root);
    for compressed in [false, true] {
        check(Case {
            root: &root,
            compressed,
        });
    }
}

impl Case<'_> {
    fn check(&self, op: &str, symbol: &str, expected: &str) {
        assert_eq!(
            cli(self.root, self.compressed, &[op, symbol]).0,
            expected,
            "{op} {symbol}, zstd={}",
            self.compressed
        );
    }

    // Keep limitations visible in ordinary CI, including unexpected improvements.
    // Once resolved, replace this call with check() using the desired output.
    fn gap(&self, reason: &str, op: &str, symbol: &str, current: &str, desired: &str) {
        assert_ne!(current, desired, "{reason}: this is no longer a gap");
        for location in desired.lines() {
            let (file, line) = location.rsplit_once(':').unwrap();
            let source = fs::read_to_string(self.root.join(file)).unwrap();
            let line: usize = line.parse().unwrap();
            assert!(
                source
                    .lines()
                    .nth(line - 1)
                    .is_some_and(|s| !s.trim().is_empty()),
                "{reason}: invalid desired location {location}"
            );
        }
        let actual = cli(self.root, self.compressed, &[op, symbol]).0;
        assert_eq!(
            actual, current,
            "{reason}: {op} {symbol}, zstd={}, desired={desired:?}",
            self.compressed
        );
    }
}

#[test]
fn rust_lexical_paths_forward_calls_and_trait_boundaries() {
    fixture(
        &[(
            "lib.rs",
            r#"mod api {
    pub fn start() {}
    pub mod inner {
        pub fn invoke() {
            super::start();
            self::later();
            let later = later();
            later();
        }
        fn later() -> fn() { || {} }
    }
    pub struct Job {}
    impl Job {
        pub fn run(&self) {}
        pub const LIMIT: usize = 3;
    }
    trait Extra { fn extra(&self); }
    impl Extra for Job { fn extra(&self) {} }
    fn work(job: &Job) {
        job.run();
        let callback = |job: &Job| job.run();
        let other: fn(fn()) = |job| job();
        job.run();
        Job {}.run();
    }
}
"#,
        )],
        |c| {
            c.check("ref", "api::start", "lib.rs:5\n");
            c.check("ref", "api::inner::later", "lib.rs:6\nlib.rs:7\n");
            c.check("def", "api::Job::LIMIT", "lib.rs:15\n");
            c.check(
                "ref",
                "api::Job::run",
                "lib.rs:20\nlib.rs:21\nlib.rs:23\nlib.rs:24\n",
            );
            c.check("def", "api::Job::extra", "");
        },
    );
}

#[test]
fn rust_known_gaps_receiver_inference_and_function_values() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job;
impl Job {
    fn run(&self) {}
    fn new() -> Other { Other }
}
struct Other;
impl Other { fn run(&self) {} }
struct Wrapper(Job);
impl std::ops::Deref for Wrapper {
    type Target = Job;
    fn deref(&self) -> &Job { &self.0 }
}
fn use_job(w: Wrapper, pair: (Job, Job)) {
    let j = Job::new();
    j.run();
    w.run();
    let (first, _) = pair;
    first.run();
    let callback = Job::run;
    let valid: Job = Job;
    valid.run();
}
"#,
        )],
        |c| {
            c.check("def", "Job::run", "lib.rs:3\n");
            c.check("def", "Other::run", "lib.rs:7\n");
            c.check(
                "ref",
                "run",
                "lib.rs:15\nlib.rs:16\nlib.rs:18\nlib.rs:19\nlib.rs:21\n",
            );
            c.gap(
                "new, Deref, tuple bindings and function values",
                "ref",
                "Job::run",
                "lib.rs:15\nlib.rs:21\n",
                "lib.rs:16\nlib.rs:18\nlib.rs:19\nlib.rs:21\n",
            );
            c.gap("new returns Other", "ref", "Other::run", "", "lib.rs:15\n");
        },
    );
}

#[test]
fn rust_known_gaps_globs_reexports_and_macro_expansion() {
    fixture(
        &[
            (
                "lib.rs",
                "mod api;\nmod facade { pub use crate::api::start; }\nmod client;\n",
            ),
            ("api.rs", "pub fn start() {}\n"),
            (
                "client.rs",
                r#"use crate::api::*;
macro_rules! invoke { () => { crate::api::start() } }
fn f() {
    crate::api::start();
    start();
    crate::facade::start();
    invoke!();
}
"#,
            ),
        ],
        |c| {
            c.check("def", "crate::api::start", "api.rs:1\n");
            c.gap(
                "re-exported definition",
                "def",
                "crate::facade::start",
                "",
                "api.rs:1\n",
            );
            c.gap(
                "glob import, re-export and macro invocation",
                "ref",
                "crate::api::start",
                "client.rs:4\n",
                "client.rs:4\nclient.rs:5\nclient.rs:6\nclient.rs:7\n",
            );
        },
    );
}

#[test]
fn go_vendor_copies_range_and_initializer_scope() {
    fixture(
        &[
            ("go.mod", "module example.com/app\n"),
            (
                "vendor/example.org/jobs/jobs.go",
                "package jobs\ntype Job struct{}\nfunc (Job) Run() {}\n",
            ),
            (
                "main.go",
                r#"package main
import "example.org/jobs"
func use(j jobs.Job, xs []func()) {
    alias := j
    alias.Run()
    if j := j; true { j.Run() }
    for _, j := range xs { j() }
    j.Run()
    func(j func()) { j() }(func(){})
    j.Run()
    x, y := jobs.Job{}, new(jobs.Job)
    x.Run()
    y.Run()
}
"#,
            ),
        ],
        |c| {
            c.check(
                "def",
                "example.org/jobs.Job.Run",
                "vendor/example.org/jobs/jobs.go:3\n",
            );
            c.check(
                "ref",
                "example.org/jobs.Job.Run",
                "main.go:5\nmain.go:6\nmain.go:8\nmain.go:10\nmain.go:12\nmain.go:13\n",
            );
            c.check("def", "example.com/app/vendor/example.org/jobs.Job.Run", "");
        },
    );
}

#[test]
fn go_known_gaps_receivers_fields_embedding_and_aliases() {
    fixture(
        &[(
            "jobs.go",
            r#"package jobs
type Job struct{}
func (Job) Run() {}
type Alias = Job
type Embedded struct { Job }
type Holder struct { Field Job }
func makeJob() Job { return Job{} }
func use(j Job, a Alias, e Embedded, h Holder) {
    j.Run()
    a.Run()
    e.Run()
    h.Field.Run()
    makeJob().Run()
    callback := j.Run
    callback()
}
"#,
        )],
        |c| {
            c.check("def", "jobs.Job.Run", "jobs.go:3\n");
            c.gap(
                "type aliases, promoted methods, fields, return types and method values",
                "ref",
                "jobs.Job.Run",
                "jobs.go:9\n",
                "jobs.go:9\njobs.go:10\njobs.go:11\njobs.go:12\njobs.go:13\njobs.go:14\n",
            );
        },
    );
}

#[test]
fn go_known_gaps_import_names_and_build_constraints() {
    fixture(
        &[
            ("go.mod", "module example.org/app\n"),
            ("v2/api.go", "package engine\nfunc Start() {}\n"),
            (
                "implicit.go",
                "package app\nimport \"example.org/app/v2\"\nfunc implicit() { engine.Start() }\n",
            ),
            (
                "dot.go",
                "package app\nimport . \"example.org/app/v2\"\nfunc dot() { Start() }\n",
            ),
            (
                "alias.go",
                "package app\nimport e \"example.org/app/v2\"\nfunc alias() { e.Start() }\n",
            ),
            (
                "disabled.go",
                "//go:build ignore\n\npackage app\nfunc Disabled() {}\n",
            ),
        ],
        |c| {
            c.check("def", "example.org/app/v2.Start", "v2/api.go:2\n");
            c.gap(
                "dot imports and package names different from path tails",
                "ref",
                "example.org/app/v2.Start",
                "alias.go:3\n",
                "alias.go:3\ndot.go:3\nimplicit.go:3\n",
            );
            c.gap(
                "build constraints are not evaluated (default tags)",
                "def",
                "app.Disabled",
                "disabled.go:4\n",
                "",
            );
        },
    );
}

#[test]
fn typescript_namespace_this_satisfies_and_shadowing() {
    fixture(
        &[(
            "app.ts",
            r#"export namespace Api {
    export function create(): Task { return new Task(); }
}
class Task {
    run() {}
    ready(): this { return this; }
}
function test(t: Task) {
    Api.create().run();
    t.ready().run();
    (t satisfies Task).run();
    t!.run();
    const cb = (t: any) => t.run();
    const cb2 = t => t.run();
    try {} catch (t: any) { t.run(); }
    t.run();
}
"#,
        )],
        |c| {
            c.check("def", "Api.create", "app.ts:2\n");
            c.check("ref", "Api.create", "app.ts:9\n");
            c.check(
                "ref",
                "Task.run",
                "app.ts:9\napp.ts:10\napp.ts:11\napp.ts:12\napp.ts:16\n",
            );
        },
    );
}

#[test]
fn typescript_module_extensions_and_explicit_reexport_precedence() {
    fixture(
        &[
            ("pkg/a.mts", "export class Task { run() {} }\n"),
            ("pkg/b.cts", "export class Task { run() {} }\n"),
            (
                "pkg/index.ts",
                "export * from './a.mjs';\nexport { Task } from './b.cjs';\n",
            ),
            (
                "app.ts",
                "import { Task } from './pkg';\nimport {Task as A} from './pkg/a.mjs';\nnew Task().run();\nnew A().run();\n",
            ),
        ],
        |c| {
            c.check("def", "pkg/index.ts#Task.run", "pkg/b.cts:1\n");
            c.check("ref", "pkg/a.mts#Task.run", "app.ts:4\n");
            c.check("ref", "pkg/b.cts#Task.run", "app.ts:3\n");
        },
    );
}

#[test]
fn typescript_known_gaps_inferred_generic_async_and_chained_returns() {
    fixture(
        &[(
            "types.ts",
            r#"class Job {
    run() {}
    ready(): Job { return this; }
}
function make(): Job { return new Job(); }
function implicit() { return new Job(); }
function identity<T>(v: T): T { return v; }
async function load(): Promise<Job> { return make(); }
async function test(j: Job | undefined) {
    make().run();
    implicit().run();
    identity(new Job()).run();
    (await load()).run();
    make().ready().run();
    j?.run();
    const callback = new Job().run;
}
"#,
        )],
        |c| {
            c.check("def", "Job.run", "types.ts:2\n");
            c.gap(
                "return inference, nullable union and method value",
                "ref",
                "Job.run",
                "types.ts:10\n",
                concat!(
                    "types.ts:10\ntypes.ts:11\ntypes.ts:12\ntypes.ts:13\n",
                    "types.ts:14\ntypes.ts:15\ntypes.ts:16\n"
                ),
            );
        },
    );
}

#[test]
fn typescript_known_gaps_paths_and_reexported_return() {
    fixture(
        &[
            (
                "tsconfig.json",
                r#"{"compilerOptions":{"paths":{"@lib/*":["./lib/*"]}}}"#,
            ),
            (
                "lib/job.ts",
                "export class Job { run() {} }\nexport function make(): Job { return new Job(); }\n",
            ),
            ("lib/index.ts", "export { make } from './job';\n"),
            (
                "client.ts",
                r#"import { Job } from '@lib/job';
import { make } from './lib';
import { make as direct } from './lib/job';
new Job().run();
make().run();
direct().run();
"#,
            ),
        ],
        |c| {
            c.check("ref", "lib/job.ts#make", "client.ts:5\nclient.ts:6\n");
            c.gap(
                "tsconfig paths and result through a barrel",
                "ref",
                "lib/job.ts#Job.run",
                "client.ts:6\n",
                "client.ts:4\nclient.ts:5\nclient.ts:6\n",
            );
        },
    );
}

#[test]
fn typescript_known_gaps_overload_selection_and_mixins() {
    fixture(
        &[(
            "app.ts",
            r#"class A { run() {} }
class B { run() {} }
function make(kind: 'a'): A;
function make(kind: 'b'): B;
function make(kind: string): A | B { return kind === 'a' ? new A() : new B(); }
make('a').run();
make('b').run();
function decorate<T extends new (...args: any[]) => {}>(Base: T) {
    return class extends Base {};
}
class Child extends decorate(A) {}
new Child().run();
"#,
        )],
        |c| {
            c.gap(
                "both overloads match and mixin base is missing",
                "ref",
                "A.run",
                "app.ts:6\napp.ts:7\n",
                "app.ts:6\napp.ts:12\n",
            );
            c.gap(
                "overload argument ignored",
                "ref",
                "B.run",
                "app.ts:6\napp.ts:7\n",
                "app.ts:7\n",
            );
        },
    );
}

#[test]
fn typed_interface_calls_stay_on_the_declared_interface() {
    fixture(
        &[
            (
                "runner.go",
                r#"package task
type Runner interface { Run() }
type Job struct{}
func (Job) Run() {}
func execute(r Runner, j Job) {
    r.Run()
    j.Run()
}
"#,
            ),
            (
                "runner.ts",
                r#"interface Runner { Run(): void }
class Job implements Runner { Run() {} }
function execute(r: Runner, j: Job) {
    r.Run();
    j.Run();
}
"#,
            ),
            (
                "runner.py",
                "class Job:\n    def Run(self): pass\nJob().Run()\n",
            ),
        ],
        |c| {
            c.check("def", "task.Runner.Run", "runner.go:2\n");
            c.check("ref", "task.Runner.Run", "runner.go:6\n");
            c.check("ref", "task.Job.Run", "runner.go:7\n");
            c.check("ref", "runner.ts#Runner.Run", "runner.ts:4\n");
            c.check("ref", "runner.ts#Job.Run", "runner.ts:5\n");
            c.check("ref", "Job.Run", "runner.go:7\nrunner.py:3\nrunner.ts:5\n");
            c.check("def", "Job.Run", "runner.go:4\nrunner.py:2\nrunner.ts:2\n");
        },
    );
}

#[test]
fn rust_cargo_targets_respect_discovery_flags_and_explicit_paths() {
    let root_src = "mod api { pub fn run() {} }\n";
    fixture(
        &[
            (
                "Cargo.toml",
                r#"[package]
name = "demo"
version = "0.1.0"
autobins = false
autotests = false
build = "tools/build.rs"
[[bin]]
name = "cli"
path = "tools/cli.rs"
"#,
            ),
            ("src/lib.rs", root_src),
            ("src/main.rs", root_src),
            ("src/bin/ignored.rs", root_src),
            ("tests/ignored.rs", root_src),
            ("examples/demo/main.rs", root_src),
            ("benches/demo.rs", root_src),
            ("tools/cli.rs", root_src),
            ("tools/build.rs", root_src),
        ],
        |c| {
            c.check(
                "def",
                "crate::api::run",
                concat!(
                    "benches/demo.rs:1\nexamples/demo/main.rs:1\nsrc/lib.rs:1\n",
                    "tools/build.rs:1\ntools/cli.rs:1\n"
                ),
            );
        },
    );
}

#[test]
fn rust_known_gaps_cfg_attr_and_include() {
    fixture(
        &[
            (
                "lib.rs",
                "#[cfg_attr(all(), path = \"real.rs\")]\nmod platform;\nmod generated { include!(\"items.rs\"); }\n",
            ),
            ("real.rs", "pub fn start() {}\n"),
            ("platform.rs", "pub fn start() {}\n"),
            ("items.rs", "pub fn stop() {}\n"),
        ],
        |c| {
            c.check("def", "start", "platform.rs:1\nreal.rs:1\n");
            c.check("def", "stop", "items.rs:1\n");
            c.gap(
                "cfg_attr path ignored",
                "def",
                "crate::platform::start",
                "platform.rs:1\n",
                "real.rs:1\n",
            );
            c.gap(
                "include! not expanded",
                "def",
                "crate::generated::stop",
                "",
                "items.rs:1\n",
            );
        },
    );
}

#[test]
fn rust_known_gaps_trait_dispatch_and_cross_file_super() {
    fixture(
        &[
            ("lib.rs", "pub mod parent;\n"),
            (
                "parent.rs",
                r#"mod child;
pub fn start() {}
pub trait Execute { fn execute(&self); }
pub struct Job;
impl Execute for Job { fn execute(&self) {} }
fn invoke(j: Job) { j.execute(); }
"#,
            ),
            ("parent/child.rs", "fn f() { super::start(); }\n"),
        ],
        |c| {
            c.check("def", "crate::parent::start", "parent.rs:2\n");
            c.gap(
                "super lacks the containing file's module path",
                "ref",
                "crate::parent::start",
                "",
                "parent/child.rs:1\n",
            );
            c.gap(
                "trait implementation is not indexed as an inherent method",
                "def",
                "parent::Job::execute",
                "",
                "parent.rs:5\n",
            );
            c.gap(
                "no trait dispatch",
                "ref",
                "parent::Job::execute",
                "",
                "parent.rs:6\n",
            );
        },
    );
}

#[test]
fn go_no_manifest_relative_paths_and_ambiguous_short_names() {
    fixture(
        &[
            ("lib/tasks/api.go", "package tasks\nfunc Start() {}\n"),
            (
                "client/c.go",
                r#"package client
import "lib/tasks"
type tasksType struct{}
func (tasksType) Start() {}
func use() { tasks.Start() }
"#,
            ),
            (
                "local/api.go",
                "package local\ntype tasks struct{}\nfunc (tasks) Start() {}\nfunc use(t tasks) { t.Start() }\n",
            ),
        ],
        |c| {
            c.check("def", "lib/tasks.Start", "lib/tasks/api.go:2\n");
            c.check("ref", "lib/tasks.Start", "client/c.go:5\n");
            c.check("def", "tasks.Start", "lib/tasks/api.go:2\nlocal/api.go:3\n");
            c.check("ref", "tasks.Start", "client/c.go:5\nlocal/api.go:4\n");
            c.check("ref", "local.tasks.Start", "local/api.go:4\n");
        },
    );
}

#[test]
fn go_known_gaps_workspace_replacement_and_range_elements() {
    fixture(
        &[
            (
                "go.work",
                "go 1.22\nuse ./app\nreplace example.org/api => ./local\n",
            ),
            (
                "app/go.mod",
                "module example.org/client\ngo 1.22\nrequire example.org/api v1.0.0\n",
            ),
            ("local/go.mod", "module local.org/api\ngo 1.22\n"),
            ("local/jobs.go", "package api\nfunc Start() {}\n"),
            (
                "app/client.go",
                r#"package client
import "example.org/api"
type Job struct{}
func (Job) Run() {}
func use(j Job, items []Job) {
    api.Start()
    for _, x := range items { x.Run() }
    j.Run()
}
"#,
            ),
        ],
        |c| {
            c.check("def", "local.org/api.Start", "local/jobs.go:2\n");
            c.gap(
                "go.work replace ignored",
                "ref",
                "example.org/api.Start",
                "",
                "app/client.go:6\n",
            );
            c.gap(
                "range element type unknown",
                "ref",
                "client.Job.Run",
                "app/client.go:8\n",
                "app/client.go:7\napp/client.go:8\n",
            );
        },
    );
}

#[test]
fn typescript_known_gaps_unexported_namespace_and_static_instance_collision() {
    fixture(
        &[(
            "local.ts",
            r#"namespace Local { export function start() {} }
Local.start();
class Task {
    static run() {}
    run() {}
}
Task.run();
new Task().run();
"#,
        )],
        |c| {
            c.check("def", "Local.start", "local.ts:1\n");
            c.gap(
                "non-exported namespace binding missing",
                "ref",
                "Local.start",
                "",
                "local.ts:2\n",
            );
            // The short key intentionally merges both members. A static-only
            // query would require a way to select the member kind.
            c.check("def", "Task.run", "local.ts:4\nlocal.ts:5\n");
            c.check("ref", "Task.run", "local.ts:7\nlocal.ts:8\n");
        },
    );
}

#[test]
fn typescript_star_excludes_default_and_preserves_explicit_default_alias() {
    fixture(
        &[
            ("base.ts", "export default class Base { run() {} }\n"),
            ("wild.ts", "export * from './base';\n"),
            ("named.ts", "export { default as Service } from './base';\n"),
            (
                "client.ts",
                "import { Service } from './named';\nnew Service().run();\n",
            ),
        ],
        |c| {
            c.check("def", "wild.ts#default.run", "");
            c.check("def", "named.ts#Service.run", "base.ts:1\n");
            c.check("ref", "base.ts#Base.run", "client.ts:2\n");
        },
    );
}

#[test]
fn rust_generic_receivers_and_nested_imports() {
    fixture(
        &[(
            "lib.rs",
            r#"mod outer {
    pub mod jobs {
        pub struct Job<T>(pub T);
        impl<T> Job<T> {
            pub fn run<U>(&self, _u: U) {}
        }
    }
    mod worker {
        use super::jobs::Job as Local;
        pub fn execute(j: &Local<u8>) {
            j.run::<u32>(1);
            let k: Local<u8> = Local(42);
            k.run(0);
        }
    }
}
use crate::{outer::{jobs::Job as Alias}};
fn invoke(j: &mut Alias<u16>) { j.run(0); }
"#,
        )],
        |c| {
            c.check("def", "outer::jobs::Job::run", "lib.rs:5\n");
            c.check(
                "ref",
                "outer::jobs::Job::run",
                "lib.rs:11\nlib.rs:13\nlib.rs:18\n",
            );
        },
    );
}

#[test]
fn go_control_flow_shadows_and_restores_receivers() {
    fixture(
        &[(
            "client.go",
            r#"package client
type Job struct{}
func (Job) Run() {}
type Other struct{}
func (Other) Run() {}
func use(j Job, items []Other) {
    if j := (Other{}); true { j.Run() }
    j.Run()
    for _, j := range items { j.Run() }
    j.Run()
    func(j Other) { j.Run() }(Other{})
    j.Run()
    switch j := (Other{}); true { case true: j.Run() }
    j.Run()
    new := func(Other) Job { return Job{} }
    Other := Other{}
    new(Other).Run()
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "Job.Run",
                "client.go:8\nclient.go:10\nclient.go:12\nclient.go:14\n",
            );
            c.check(
                "ref",
                "Other.Run",
                "client.go:7\nclient.go:11\nclient.go:13\n",
            );
            c.check(
                "ref",
                "Run",
                concat!(
                    "client.go:7\nclient.go:8\nclient.go:9\nclient.go:10\n",
                    "client.go:11\nclient.go:12\nclient.go:13\nclient.go:14\nclient.go:17\n"
                ),
            );
        },
    );
}

#[test]
fn typescript_known_gaps_inherited_results_and_anonymous_default() {
    fixture(
        &[
            (
                "factory.ts",
                r#"export class Job { run() {} }
class Factory { create(): Job { return new Job(); } }
export class Child extends Factory {}
export default class { start() {} }
"#,
            ),
            (
                "client.ts",
                r#"import Service, { Child } from './factory';
new Child().create().run();
new Service().start();
"#,
            ),
        ],
        |c| {
            c.check("ref", "factory.ts#Factory.create", "client.ts:2\n");
            c.gap(
                "inherited signature",
                "ref",
                "factory.ts#Job.run",
                "",
                "client.ts:2\n",
            );
            c.gap(
                "anonymous default class",
                "def",
                "factory.ts#default.start",
                "",
                "factory.ts:4\n",
            );
        },
    );
}
