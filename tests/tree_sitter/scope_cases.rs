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
            c.check("def", "api::Job::extra", "lib.rs:18\n");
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
                "Deref and function values",
                "ref",
                "Job::run",
                "lib.rs:18\nlib.rs:21\n",
                "lib.rs:16\nlib.rs:18\nlib.rs:19\nlib.rs:21\n",
            );
            c.check("ref", "Other::run", "lib.rs:15\n");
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
            c.check("def", "crate::facade::start", "api.rs:1\n");
            c.gap(
                "glob import and macro invocation",
                "ref",
                "crate::api::start",
                "client.rs:4\nclient.rs:6\n",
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
                "method values",
                "ref",
                "jobs.Job.Run",
                "jobs.go:9\njobs.go:10\njobs.go:11\njobs.go:12\njobs.go:13\n",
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
                "package names different from path tails",
                "ref",
                "example.org/app/v2.Start",
                "alias.go:3\ndot.go:3\n",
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
                "return inference and method value",
                "ref",
                "Job.run",
                "types.ts:10\ntypes.ts:13\ntypes.ts:14\ntypes.ts:15\n",
                concat!(
                    "types.ts:10\ntypes.ts:11\ntypes.ts:12\ntypes.ts:13\n",
                    "types.ts:14\ntypes.ts:15\ntypes.ts:16\n"
                ),
            );
        },
    );
}

#[test]
fn typescript_reexported_return() {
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
            c.check(
                "ref",
                "lib/job.ts#Job.run",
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
                "runner.java",
                r#"package jobs;
interface Runner { void Run(); }
class Job implements Runner {
    public void Run() {}
    void execute(Runner r, Job j) {
        r.Run();
        j.Run();
    }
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
            c.check("ref", "jobs.Runner.Run", "runner.java:6\n");
            c.check("ref", "jobs.Job.Run", "runner.java:7\n");
            c.check(
                "ref",
                "Job.Run",
                "runner.go:7\nrunner.java:7\nrunner.py:3\nrunner.ts:5\n",
            );
            c.check(
                "def",
                "Job.Run",
                "runner.go:4\nrunner.java:4\nrunner.py:2\nrunner.ts:2\n",
            );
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
fn rust_trait_dispatch_and_known_gap_cross_file_super() {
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
            c.check("def", "parent::Job::execute", "parent.rs:5\n");
            c.check("ref", "parent::Job::execute", "parent.rs:6\n");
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
            c.check(
                "ref",
                "client.Job.Run",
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
                "client.go:7\nclient.go:9\nclient.go:11\nclient.go:13\n",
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
            c.check("ref", "factory.ts#Job.run", "client.ts:2\n");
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

#[test]
fn typescript_package_exports_and_local_aliases() {
    fixture(
        &[
            (
                "lib/package.json",
                r#"{
            "name":"@demo/core",
            "exports":{
                ".":"./src/index.js",
                "./jobs":{"input":"./src/index.ts","default":"./dist/index.js"},
                "./features/*":{"import":{"types":"./src/*.ts"}}
            }
        }"#,
            ),
            ("lib/src/index.ts", "export * from './worker.js';\n"),
            ("lib/src/worker.ts", "export class Worker { run() {} }\n"),
            ("lib/dist/index.ts", "export class Worker { run() {} }\n"),
            (
                "other/package.json",
                r#"{"name":"simple","exports":"./entry.js"}"#,
            ),
            (
                "other/entry.ts",
                "export { Worker } from '@demo/core/jobs';\n",
            ),
            (
                "client.ts",
                r#"import { Worker as W } from '@demo/core';
import { Worker as Alias } from '@demo/core/jobs';
import { Worker as Direct } from '@demo/core/features/worker';
import { Worker as Hidden } from '@demo/core/src/worker';
import { Worker as External } from '@missing/core/jobs';
import { Worker as Reexport } from 'simple';
class Child extends Alias {}
new W().run();
new Child().run();
new Direct().run();
new Hidden().run();
new External().run();
new Reexport().run();
"#,
            ),
        ],
        |c| {
            c.check("def", "client.ts#Child.run", "lib/src/worker.ts:1\n");
            c.check(
                "ref",
                "lib/src/worker.ts#Worker.run",
                "client.ts:8\nclient.ts:9\nclient.ts:10\nclient.ts:13\n",
            );
            c.check("ref", "lib/dist/index.ts#Worker.run", "");
        },
    );
}

#[test]
fn typescript_tsconfig_extends_and_ordered_paths() {
    let job = "export class Job { run() {} }\n";
    fixture(
        &[
            (
                "tsconfig.json",
                r#"{"compilerOptions":{"paths":{"@lib/*":["fallback/*"]}}}"#,
            ),
            (
                "configs/tsconfig.base.json",
                r#"{
          // Resolve paths relative to the base configuration.
          "compilerOptions":{"baseUrl":"../src","paths":{
            "@lib/*":["missing/*","general/*"],
            "@lib/jobs/*":["specific/*"],
            "@lib/jobs/pinned":["pinned.ts"],
            "@ordered":["empty","pinned"],
          },},
        }"#,
            ),
            (
                "app/tsconfig.json",
                r#"{"extends":"../configs/tsconfig.base"}"#,
            ),
            ("src/general/job.ts", job),
            ("src/specific/job.ts", job),
            ("src/pinned.ts", job),
            ("src/empty.ts", "export const other = 1;\n"),
            ("fallback/job.ts", job),
            (
                "outside.ts",
                "import { Job } from '@lib/job';\nnew Job().run();\n",
            ),
            (
                "app/view.tsx",
                r#"import { Job as A } from '@lib/job';
import { Job as B } from '@lib/jobs/job';
import { Job as C } from '@lib/jobs/pinned';
import { Job as D } from 'pinned';
import { Job as E } from '@ordered';
new A().run();
new B().run();
new C().run();
new D().run();
new E().run();
"#,
            ),
        ],
        |c| {
            c.check("ref", "fallback/job.ts#Job.run", "outside.ts:2\n");
            c.check("ref", "src/general/job.ts#Job.run", "app/view.tsx:6\n");
            c.check("ref", "src/specific/job.ts#Job.run", "app/view.tsx:7\n");
            c.check(
                "ref",
                "src/pinned.ts#Job.run",
                "app/view.tsx:8\napp/view.tsx:9\n",
            );
        },
    );
}

#[test]
fn typescript_workspace_resolution_follows_config_only_deltas() {
    let tmp = tempfile::tempdir().unwrap();
    let root = &tmp.path().join("repo");
    fs::create_dir_all(root.join("lib")).unwrap();
    git(root, &["init", "-q"]);
    for path in ["a", "b"] {
        fs::write(
            root.join(format!("lib/{path}.ts")),
            "export class Job { run() {} }\n",
        )
        .unwrap();
    }
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.ts")), "// empty\n").unwrap();
    }
    fs::write(root.join("app.ts"),"import { Job } from 'pkg';\nimport { Job as J } from '@jobs';\nnew Job().run();\nnew J().run();\n").unwrap();
    for path in ["a", "b"] {
        fs::write(
            root.join("lib/package.json"),
            format!(r#"{{"name":"pkg","exports":"./{path}.ts"}}"#),
        )
        .unwrap();
        fs::write(
            root.join("tsconfig.json"),
            format!(r#"{{"compilerOptions":{{"paths":{{"@jobs":["lib/{path}"]}}}}}}"#),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", &format!("lib/{path}.ts#Job.run")]);
            assert_eq!(hits, "app.ts:3\napp.ts:4\n");
            if path == "b" {
                assert!(log.contains("parsed=2 kind=delta"), "{log}");
                assert!(cli(root, z, &["ref", "lib/a.ts#Job.run"]).0.is_empty());
                cli(root, z, &["cache", "gc", "--keep", "2"]);
                assert_eq!(
                    cli(root, z, &["ref", "lib/a.ts#Job.run", "--rev", "HEAD~1"]).0,
                    "app.ts:3\napp.ts:4\n"
                );
            }
        }
    }
}

#[test]
fn typescript_workspace_duplicates_cycles_and_path_boundaries() {
    let job = "export class Job { run() {} }\n";
    let duplicate = r#"{"name":"dupe","exports":"./index.ts"}"#;
    fixture(
        &[
            ("a/index.ts", job),
            ("b/index.ts", job),
            ("a/package.json", duplicate),
            ("b/package.json", duplicate),
            ("bad/package.json", "{ malformed"),
            (
                "pkg/package.json",
                r#"{"name":"pkg","exports":{".":"./index.js","./escape":"../a/index.ts"}}"#,
            ),
            ("pkg/index.ts", job),
            (
                "tsconfig.json",
                r#"{"extends":"./tsconfig.base","compilerOptions":{"paths":{"pkg":["b/index"]}}}"#,
            ),
            ("tsconfig.base.json", r#"{"extends":"./tsconfig.json"}"#),
            ("child/tsconfig.json", "{}"),
            (
                "child/use.ts",
                "import { Job } from 'pkg';\nnew Job().run();\n",
            ),
            (
                "app.ts",
                r#"import { Job as D } from 'dupe';
import { Job as P } from 'pkg';
import { Job as E } from 'pkg/escape';
new D().run();
new P().run();
new E().run();
"#,
            ),
        ],
        |c| {
            c.check("ref", "a/index.ts#Job.run", "");
            c.check("ref", "b/index.ts#Job.run", "app.ts:5\n");
            c.check("ref", "pkg/index.ts#Job.run", "child/use.ts:2\n");
        },
    );
}

#[test]
fn rust_macro_arguments_resolve_explicit_calls() {
    fixture(
        &[(
            "lib.rs",
            r#"mod api {
    pub struct Symbol;
    impl Symbol {
        pub fn intern() {}
        fn test() { assert_eq!(Self::intern(), ()); }
    }
}
use crate::api::Symbol as Alias;
fn f() {
    vec![Alias::intern(), Alias::intern()];
    outer!(inner!(crate::api::Symbol::
        intern()));
    log!("Alias::intern()", /* Alias::intern() */ Alias::intern);
    stringify!(Alias::intern());
    outer!(stringify!(Alias::intern()));
    outer!(Alias::intern!());
}
macro_rules! m { () => { Alias::intern() } }
"#,
        )],
        |c| {
            c.check(
                "ref",
                "api::Symbol::intern",
                "lib.rs:5\nlib.rs:10\nlib.rs:12\n",
            );
            c.check("ref", "Symbol::intern", "lib.rs:5\nlib.rs:10\nlib.rs:12\n");
        },
    );
}

#[test]
fn rust_two_part_queries_keep_external_modules_and_macro_imports() {
    fixture(
        &[
            (
                "lib.rs",
                "mod Api;\nuse crate::Api as A;\nfn f() { assert!(A::ready()); }\n",
            ),
            ("Api.rs", "pub fn ready() -> bool { true }\n"),
        ],
        |c| {
            c.check("def", "Api::ready", "Api.rs:1\n");
            c.check("ref", "Api::ready", "lib.rs:3\n");
            c.check("ref", "crate::Api::ready", "lib.rs:3\n");
        },
    );
}

#[test]
fn java_package_imports_receivers_and_shadowing() {
    fixture(
        &[
            (
                "a/Producer.java",
                r#"package a;
public class Producer<T> {
    public Producer() {}
    public void send(T value) {}
    public void send(T value, int count) {}
    public static int hash(int x) { return x; }
}"#,
            ),
            (
                "b/Producer.java",
                "package b; public interface Producer { void send(String s); }",
            ),
            (
                "Client.java",
                r#"package c;
import a.Producer;
import static a.Producer.hash;
class Client {
    void run(b.Producer other) {
        p.send("one");
        { b.Producer p = other; p.send("two"); }
        this.p.send("three");
        var local = new Producer<String>();
        local.send("four");
        java.util.function.Consumer<String> f = local::send;
        new Producer<String>().send("five");
        int h = hash(Producer.hash(1));
        // p.send("ignored");
        String x = "p.send(null)";
    }
    Producer<String> p;
    void unknown() { factory().send("six"); }
}"#,
            ),
        ],
        |c| {
            c.check(
                "def",
                "a.Producer.send",
                "a/Producer.java:4\na/Producer.java:5\n",
            );
            c.check("def", "a.Producer", "a/Producer.java:2\n");
            c.check(
                "ref",
                "a.Producer.send",
                "Client.java:6\nClient.java:8\nClient.java:10\nClient.java:11\nClient.java:12\n",
            );
            c.check("ref", "b.Producer.send", "Client.java:7\n");
            c.check("ref","Producer.send","Client.java:6\nClient.java:7\nClient.java:8\nClient.java:10\nClient.java:11\nClient.java:12\n");
            c.check("ref","send","Client.java:6\nClient.java:7\nClient.java:8\nClient.java:10\nClient.java:11\nClient.java:12\nClient.java:18\n");
            c.check("ref", "a.Producer.hash", "Client.java:13\n");
            c.check("def", "Producer.Producer", "a/Producer.java:3\n");
            c.check(
                "ref",
                "Producer.Producer",
                "Client.java:9\nClient.java:12\n",
            );
            c.check("ref", "b.Producer", "Client.java:5\nClient.java:7\n");
        },
    );
}

#[test]
fn java_records_nested_types_constants_and_annotations() {
    fixture(
        &[(
            "Types.java",
            r#"package demo;
@interface Flag { String value(); }
@Flag("ok") record Item(int id) {}
enum State { OPEN, CLOSED }
class Box {
    static class Inner { static void run() {} }
    static final int LIMIT = 5;
    void test(Item it) {
        Box.Inner.run();
        int x = it.id() + LIMIT;
        State state = State.OPEN;
    }
}"#,
        )],
        |c| {
            c.check("def", "demo.Item.id", "Types.java:3\n");
            c.check("ref", "Item.id", "Types.java:10\n");
            c.check("def", "Box.Inner", "Types.java:6\n");
            c.check("ref", "demo.Box.Inner.run", "Types.java:9\n");
            c.check("ref", "Box.LIMIT", "Types.java:10\n");
            c.check("ref", "State.OPEN", "Types.java:11\n");
            c.check("ref", "demo.Flag", "Types.java:3\n");
            c.check("def", "Flag.value", "Types.java:2\n");
        },
    );
}

#[test]
fn java_import_changes_follow_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    for pkg in ["a", "b"] {
        fs::write(
            root.join(format!("{pkg}.java")),
            format!("package {pkg}; class Job {{ static void run() {{}} }}"),
        )
        .unwrap();
    }
    for pkg in ["a", "b"] {
        fs::write(
            root.join("Caller.java"),
            format!("import {pkg}.Job; class Caller {{ void test() {{ Job.run(); }} }}"),
        )
        .unwrap();
        commit(&root);
    }
    for z in [false, true] {
        for (rev, active, other) in [
            ("HEAD~1", "a", "b"),
            ("HEAD", "b", "a"),
            ("HEAD~1", "a", "b"),
        ] {
            let query = |pkg| cli(&root, z, &["ref", &format!("{pkg}.Job.run"), "--rev", rev]).0;
            assert_eq!(query(active), "Caller.java:1\n");
            assert_eq!(query(other), "");
        }
    }
}

#[test]
fn java_constructor_references_and_factories() {
    fixture(
        &[(
            "Job.java",
            r#"package example;
class Job {
    Job() {}
    void run() {}
    static Job create() { return new Job(); }
    void work() {
        java.util.function.Supplier<Job> factory = Job::new;
        Job.create().run();
        Runnable callback = new Runnable() { public void run() {} };
    }
}
class Child extends Job { void start() { run(); } }
"#,
        )],
        |c| {
            c.check("def", "Job.run", "Job.java:4\n");
            c.check("ref", "Job.Job", "Job.java:5\nJob.java:7\n");
            c.check("ref", "run", "Job.java:8\nJob.java:12\n");
            c.check("ref", "Job.run", "Job.java:8\nJob.java:12\n");
        },
    );
}

#[test]
fn java_inheritance_overrides_and_cycles() {
    fixture(
        &[(
            "Types.java",
            r#"package app;
interface Root { default void ping() {} }
interface Mid extends Root {}
class Base<T> implements Mid { void run() {} }
class Child extends Base<String> { void execute() { run(); ping(); } }
class Leaf extends Child { void call() { this.run(); } }
class Override extends Child { void run() { super.run(); } void call() { run(); } }
class Caller { void f(Child c, Override o) {
    c.run();
    o.run();
} }
class A extends B {}
class B extends A {}
"#,
        )],
        |c| {
            c.check("def", "Child.run", "Types.java:4\n");
            c.check("def", "app.Override.run", "Types.java:7\n");
            c.check(
                "ref",
                "Base.run",
                "Types.java:5\nTypes.java:6\nTypes.java:7\nTypes.java:9\n",
            );
            c.check("ref", "Override.run", "Types.java:7\nTypes.java:10\n");
            c.check("def", "Leaf.ping", "Types.java:2\n");
            c.check("ref", "app.Root.ping", "Types.java:5\n");
            c.check("def", "A.run", "");
        },
    );
}

#[test]
fn java_return_types_and_inheritance_follow_declaration_only_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    fs::write(
        root.join("Caller.java"),
        r#"package demo;
class Caller {
    void use(Factory f, Child c) {
        f.make().run();
        var x = f.make();
        x.run();
        c.run();
        f.all().get(0).run();
        f.inherited().run();
    }
}"#,
    )
    .unwrap();
    fs::write(
        root.join("Types.java"),
        "package demo; class A { void run() {} } class B { void run() {} }
         class Parent<T> { T inherited() { return null; } }",
    )
    .unwrap();
    // Keep the one-file change small enough to exercise delta invalidation.
    for i in 0..8 {
        fs::write(
            root.join(format!("Other{i}.java")),
            format!("class Other{i} {{}}"),
        )
        .unwrap();
    }
    for ty in ["A", "B"] {
        fs::write(
            root.join("Factory.java"),
            format!(
                "package demo;
                class Base extends Parent<{ty}> {{
                    {ty} make() {{ return null; }}
                    java.util.List<{ty}> all() {{ return null; }}
                }}
                class Factory extends Base {{}}
                class Child extends {ty} {{}}"
            ),
        )
        .unwrap();
        commit(&root);
    }
    for z in [false, true] {
        for (rev, active, other) in [
            ("HEAD~1", "A", "B"),
            ("HEAD", "B", "A"),
            ("HEAD~1", "A", "B"),
        ] {
            let (_, log) = cli(&root, z, &["index", "--rev", rev]);
            if rev == "HEAD" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                cli(&root, z, &["cache", "gc", "--keep", "1"]);
            }
            let query = |ty| cli(&root, z, &["ref", &format!("demo.{ty}.run"), "--rev", rev]).0;
            assert_eq!(
                query(active),
                "Caller.java:4\nCaller.java:6\nCaller.java:7\nCaller.java:8\nCaller.java:9\n"
            );
            assert_eq!(query(other), "");
        }
    }
}

#[test]
fn java_known_gaps_ambiguous_overloads() {
    fixture(
        &[(
            "Types.java",
            r#"package demo;
class A { void run() {} A next() { return this; } }
class B { void run() {} }
class Test {
    A get(int i) { return null; }
    B get(String s) { return null; }
    void test(A a) {
        get(1).run();
        a.next().next().run();
        int index = 1;
        get(index).run();
    }
}"#,
        )],
        |c| {
            c.check("ref", "run", "Types.java:8\nTypes.java:9\nTypes.java:11\n");
            c.gap(
                "overload selection for nonliteral arguments",
                "ref",
                "A.run",
                "Types.java:8\nTypes.java:9\n",
                "Types.java:8\nTypes.java:9\nTypes.java:11\n",
            );
            c.check("ref", "B.run", "");
        },
    );
}

#[test]
fn java_static_import_record_and_sibling_boundaries() {
    fixture(
        &[
            (
                "Types.java",
                r#"package api;
class Base { void run() {} }
class Left extends Base {}
class Right extends Base {}
record Box(Left value) {}
class Factory { static Right create() { return new Right(); } }
"#,
            ),
            (
                "Caller.java",
                r#"package client;
import api.Box;
import static api.Factory.create;
class Caller {
    void work(Box box) {
        box.value().run();
        create().run();
        create().run();
    }
}
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "api.Base.run",
                "Caller.java:6\nCaller.java:7\nCaller.java:8\n",
            );
            c.check("ref", "Left.run", "Caller.java:6\n");
            c.check("ref", "api.Right.run", "Caller.java:7\nCaller.java:8\n");
        },
    );
}

#[test]
fn java_builders_and_bounded_chains() {
    fixture(
        &[(
            "Types.java",
            r#"package app;
class Product { void send() {} }
class Base { Product build() { return new Product(); } }
class Builder extends Base {
    Builder set() { return this; }
    void test(Builder b) {
        new Builder().set().set().build().send();
        var configured = b.set().set();
        configured.build().send();
        b.set().set().set().set().set().set().set().build().send();
        b.set().set().set().set().set().set().set().set().build().send();
    }
}"#,
        )],
        |c| {
            c.check(
                "ref",
                "app.Product.send",
                "Types.java:7\nTypes.java:9\nTypes.java:10\nTypes.java:11\n",
            );
            c.check(
                "ref",
                "send",
                "Types.java:7\nTypes.java:9\nTypes.java:10\nTypes.java:11\n",
            );
            c.check(
                "ref",
                "Builder.build",
                "Types.java:7\nTypes.java:9\nTypes.java:10\nTypes.java:11\n",
            );
        },
    );
}

#[test]
fn java_jdk_containers_and_returned_generics() {
    fixture(
        &[
            (
                "Client.java",
                r#"package app;
import java.util.Map;
import java.util.List;
import java.util.Optional;
import api.Work;
import api.Item;
class Client {
    Map.Entry<Item, Work> entry;
    List<Item> items;
    void f(Optional<Work> opt, Map<String,Item> map, api.Factory factory) {
        entry.getKey().work().run();
        this.entry.getValue().run();
        items.get(0).work().run();
        var w = opt.orElseThrow();
        w.run();
        map.get("key").work().run();
        factory.items().get(0).work().run();
        factory.work().get().run();
        factory.map().entrySet().iterator().next().getValue().run();
        factory.map().get("key").run();
        factory.map().values().iterator().next().run();
    }
    void unknown(List<?> items, other.List<Work> other) {
        items.get(0).run();
        other.get(0).run();
    }
}"#,
            ),
            (
                "Types.java",
                r#"package api;
class Work { void run() {} }
class Item { Work work() {return null;} }
class Factory {
    java.util.List<Item> items() { return null; }
    java.util.Optional<Work> work() { return null; }
    java.util.Map<java.util.Map<Item,Work>,Work> map() { return null; }
}"#,
            ),
        ],
        |c| {
            c.check("ref","api.Work.run","Client.java:11\nClient.java:12\nClient.java:13\nClient.java:15\nClient.java:16\nClient.java:17\nClient.java:18\nClient.java:19\nClient.java:20\nClient.java:21\n");
            c.check(
                "ref",
                "Item.work",
                "Client.java:11\nClient.java:13\nClient.java:16\nClient.java:17\n",
            );
        },
    );
}

#[test]
fn java_generic_returns_and_known_gaps_method_scope() {
    fixture(
        &[(
            "Types.java",
            r#"package api;
import java.util.List;
import java.util.Map;
class A { void run() {} }
class B { void run() {} }
record Pair<K,V>(K key, V value) {}
class Box<T> {
    T get() {return null;}
    List<T> many() {return null;}
    Pair<T, B> pair() {return null;}
    <T> T shadow(T arg) {return arg;}
    <X> T unshadowed(X arg) {return null;}
}
class Caller {
    void test(Box<A> a, Box<B> b, Box<?> unknown, Box raw, Pair<Map<A,B>, Box<B>> nested) {
        a.get().run();
        b.get().run();
        a.many().get(0).run();
        a.pair().key().run();
        a.pair().value().run();
        nested.value().get().run();
        nested.key().get(null).run();
        unknown.get().run();
        raw.get().run();
        a.shadow(new B()).run();
        a.unshadowed(new B()).run();
    }
}"#,
        )],
        |c| {
            c.check(
                "ref",
                "api.A.run",
                "Types.java:16\nTypes.java:18\nTypes.java:19\nTypes.java:26\n",
            );
            c.gap(
                "method type parameters shadow class parameters and need argument inference",
                "ref",
                "B.run",
                "Types.java:17\nTypes.java:20\nTypes.java:21\nTypes.java:22\n",
                "Types.java:17\nTypes.java:20\nTypes.java:21\nTypes.java:22\nTypes.java:25\n",
            );
        },
    );
}

#[test]
fn java_generic_inheritance_remaps_slots_and_stops_at_overrides() {
    fixture(
        &[(
            "Types.java",
            r#"package api;
class A { void run() {} }
class B extends A { void run() {} }
interface Source<T> { T read(); }
interface More<U> extends Source<java.util.List<U>> {}
abstract class Parent<X,Y> implements More<Y> { X first() { return null; } }
abstract class Flip<L,R> extends Parent<R,L> {}
abstract class Child extends Flip<A,B> {}
class Base<T> { T get() {return null;} }
class Concrete extends Base<A> {
    B get() {return null;}
    void call() { super.get().run(); }
}
class Items extends java.util.ArrayList<A> {}
class Caller {
    void f(Child c, Concrete d, Items items) {
        c.first().run();
        c.read().get(0).run();
        d.get().run();
        items.get(0).run();
    }
}"#,
        )],
        |c| {
            c.check(
                "ref",
                "A.run",
                "Types.java:12\nTypes.java:18\nTypes.java:20\n",
            );
            c.check("ref", "B.run", "Types.java:17\nTypes.java:19\n");
            c.check("def", "Child.read", "Types.java:4\n");
            c.check("ref", "Source.read", "Types.java:18\n");
        },
    );
}

#[test]
fn java_generic_self_typed_builder_and_recursive_parent() {
    fixture(
        &[(
            "Builders.java",
            r#"package example;
class Product { void start() {} }
abstract class Base<C, B extends Base<C,B>> {
    abstract B configure();
    abstract C build();
}
abstract class Builder extends Base<Product, Builder> {}
class Cycle<T> extends Cycle<Cycle<T>> {}
class Client {
    void test(Builder b, Cycle<Product> c) {
        b.configure().configure().build().start();
        c.unresolved().start();
    }
}"#,
        )],
        |c| {
            c.check("ref", "Product.start", "Builders.java:11\n");
            c.check("ref", "start", "Builders.java:11\nBuilders.java:12\n");
        },
    );
}

#[test]
fn typescript_chains_await_and_collections() {
    fixture(
        &[(
            "app.ts",
            r#"class Job {
    run() {}
    ready(): this { return this; }
}
function load(): Promise<Job[]> { throw 0; }
async function test(jobs: ReadonlyArray<Job>, table: Map<string, Job>, queue: Set<Job>) {
    (await load())[0].ready().run();
    const xs = await load();
    xs.at(1)?.run();
    jobs.slice(0)[0].run();
    table.get("a")!.run();
    for (const item of queue) item.run();
    for (const job of table.values()) job.ready().run();
    load().run();
    jobs.run();
}"#,
        )],
        |c| {
            c.check(
                "ref",
                "Job.run",
                "app.ts:7\napp.ts:9\napp.ts:10\napp.ts:11\napp.ts:12\napp.ts:13\n",
            );
            c.check("ref", "Job.ready", "app.ts:7\napp.ts:13\n");
        },
    );
}

#[test]
fn typescript_generic_origins_and_inherited_returns() {
    fixture(
        &[
            ("a.ts", "export class Job { run() {} }"),
            ("b.ts", "export class Job { run() {} }"),
            (
                "base.ts",
                r#"import { Job } from './b';
export class Pair<X,Y> {
    first(): X { throw 0; }
    second(): Y { throw 0; }
    swap(): Pair<Y,X> { throw 0; }
    both(): Map<string,X[]> { throw 0; }
    local(): Job { throw 0; }
    generic<X>(): X { throw 0; }
    fluent(): this {return this;}
}
export interface Source<T> { load(): Promise<T>; }
export function make<T>(): Pair<T,Job> { throw 0; }"#,
            ),
            (
                "barrel.ts",
                "export { Pair as Base, make, Source } from './base';",
            ),
            (
                "child.ts",
                r#"import { Base, Source } from './barrel';
import { Job } from './b';
class Flip<L,R> extends Base<R,L> {}
export class Child<U> extends Flip<Job,U> { done() {} }
export interface Derived<U> extends Source<U[]> {}"#,
            ),
            (
                "caller.ts",
                r#"import { Child, Derived } from './child';
import { Job as A } from './a';
import { Job as B } from './b';
import { make } from './barrel';
async function use(a: Child<A>, b: Child<B>, d: Derived<A>) {
    a.first().run();
    b.first().run();
    a.second().run();
    a.swap().second().run();
    a.both().get("k")![0].run();
    a.local().run();
    a.generic<B>().run();
    a.generic().run();
    a.fluent().done();
    make<A>().first().run();
    (await d.load())[0].run();
    new Child<A>().first().run();
}"#,
            ),
        ],
        |c| {
            c.check("ref","a.ts#Job.run","caller.ts:6\ncaller.ts:9\ncaller.ts:10\ncaller.ts:15\ncaller.ts:16\ncaller.ts:17\n");
            c.check(
                "ref",
                "b.ts#Job.run",
                "caller.ts:7\ncaller.ts:8\ncaller.ts:11\ncaller.ts:12\n",
            );
            c.check("ref", "child.ts#Child.done", "caller.ts:14\n");
        },
    );
}

#[test]
fn typescript_deferred_generic_changes_follow_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    fs::write(
        root.join("types.ts"),
        "export class A { run() {} }\nexport class B { run() {} }",
    )
    .unwrap();
    fs::write(
        root.join("base.ts"),
        "export interface Store<T> { items(): Promise<T[]>; }",
    )
    .unwrap();
    fs::write(root.join("call.tsx"),"import { Jobs } from './child';\nasync function call(j: Jobs) { (await j.items())[0].run(); }").unwrap();
    for i in 0..8 {
        fs::write(root.join(format!("padding{i}.ts")), "export {};").unwrap();
    }
    for name in ["A", "B"] {
        fs::write(root.join("child.ts"),format!("import {{ Store }} from './base'; import {{ {name} }} from './types'; export interface Jobs extends Store<{name}> {{}}")).unwrap();
        commit(&root);
    }
    for z in [false, true] {
        for (rev, active, other) in [
            ("HEAD~1", "A", "B"),
            ("HEAD", "B", "A"),
            ("HEAD~1", "A", "B"),
        ] {
            let (_, log) = cli(&root, z, &["index", "--rev", rev]);
            if rev == "HEAD" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                cli(&root, z, &["cache", "gc", "--keep", "1"]);
            }
            let query = |name| {
                cli(
                    &root,
                    z,
                    &["ref", &format!("types.ts#{name}.run"), "--rev", rev],
                )
                .0
            };
            assert_eq!(query(active), "call.tsx:2\n");
            assert_eq!(query(other), "");
        }
    }
}

#[test]
fn typescript_chain_boundaries_and_overrides() {
    fixture(
        &[(
            "test.ts",
            r#"class Job { run() {} next(): this { return this; } }
class Factory { make(): Job { return new Job(); } }
class Other extends Factory { make() { return new Job(); } }
class Map<K,V> { get(k: K): Factory { return new Factory(); } }
function use(j: Job, f: Other, map: Map<string, Job>) {
    j.next().next().next().next().next().next().next().next().run();
    j.next().next().next().next().next().next().next().next().next().run();
    f.make().run();
    map.get("x").run();
    map.get("x").make().run();
}"#,
        )],
        |c| {
            c.check("ref", "Job.run", "test.ts:6\ntest.ts:10\n");
        },
    );
}

#[test]
fn go_local_return_chains_and_type_arguments() {
    fixture(
        &[(
            "jobs.go",
            r#"package jobs
type Job struct{}
func (Job) Run() {}
type Other struct{}
func (Other) Run() {}
func use(box Pair[Other, Job]) {
    build().Next().Run()
    b := box.Second()
    b.Run()
    box.First().Run()
    nested().Second().First().Run()
    multi().Run()
    build := func() Other { return Other{} }
    build().Run()
}
func build() *Job { return &Job{} }
func (j *Job) Next() (result *Job) { return j }
type Pair[A,B any] struct { a A; b B }
func (p Pair[X,Y]) Second() Y { return p.b }
func (p Pair[X,Y]) First() X { return p.a }
func nested() Pair[Other,Pair[Job,Other]] { panic(0) }
func multi() (Job,error) { panic(0) }
func makeT[T any]() T { panic(0) }
func explicit() {
    makeT[Job]().Run()
    makeT[Other]().Run()
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "jobs.Job.Run",
                "jobs.go:7\njobs.go:9\njobs.go:11\njobs.go:25\n",
            );
            c.check("ref", "jobs.Other.Run", "jobs.go:10\njobs.go:26\n");
            c.check("ref", "jobs.Pair.First", "jobs.go:10\njobs.go:11\n");
        },
    );
}

#[test]
fn rust_local_return_chains_and_type_arguments() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job;
impl Job { fn run(&self) {} }
struct Other;
impl Other { fn run(&self) {} }
fn use_it(pair: Pair<Other, Job>) {
    build().next().run();
    let b = pair.second();
    b.run();
    pair.first().run();
    nested().second().first().run();
    let build = || Other;
    build().run();
    pending().run();
}
fn build() -> Job { Job }
impl Job { fn next(&self) -> &Self { self } }
struct Pair<A,B>(A,B);
impl<X,Y> Pair<X,Y> {
    fn first(&self) -> &X { &self.0 }
    fn second(&self) -> &Y { &self.1 }
}
fn nested() -> Pair<Other,Pair<Job,Other>> { todo!() }
async fn pending() -> Job { Job }
fn make<T>() -> T { todo!() }
fn explicit() {
    make::<Job>().run();
    make::<Other>().run();
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "Job::run",
                "lib.rs:6\nlib.rs:8\nlib.rs:10\nlib.rs:26\n",
            );
            c.check("ref", "Other::run", "lib.rs:9\nlib.rs:27\n");
            c.check("ref", "Pair::first", "lib.rs:9\nlib.rs:10\n");
        },
    );
}

#[test]
fn python_return_chains_across_modules() {
    fixture(
        &[
            (
                "models.py",
                r#"class Job:
    def run(self): pass
    def then(self) -> Self: return self
class Builder:
    def build(self) -> Job: ...
    async def jobs(self) -> list[Job]: ...
    def mapping(self) -> dict[str, Job]: ...
"#,
            ),
            (
                "factory.py",
                "from models import Builder\ndef make() -> Builder: ...\n",
            ),
            (
                "client.py",
                r#"from factory import make as create
async def use():
    create().build().then().run()
    (await create().jobs())[0].run()
    create().mapping()["one"].run()
    for j in await create().jobs():
        j.run()
    create().jobs()[0].run()
    create().mapping().run()
    create().build().then().then().then().then().then().then().run()
    create().build().then().then().then().then().then().then().then().run()
    for j in create().mapping().values():
        j.run()
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "models.py#Job.run",
                "client.py:3\nclient.py:4\nclient.py:5\nclient.py:7\nclient.py:10\nclient.py:13\n",
            );
        },
    );
}

#[test]
fn python_generic_returns_keep_argument_origins() {
    fixture(
        &[
            (
                "boxes.py",
                r#"from typing import Generic, Self, TypeVar
T = TypeVar("T")
class Box(Generic[T]):
    def get(self) -> T: ...
    def again(self) -> Self: return self
class Pair[A, B]:
    def second(self) -> B: ...
class Job:
    def run(self): ...
class Jobs(Box[Job]): pass
class Swapped[A,B](Pair[B,A]): pass
"#,
            ),
            (
                "use.py",
                r#"from boxes import Box, Pair, Jobs, Swapped
class Job:
    def run(self): ...
def use(pair: Pair[Job, Box[Job]], boxes: Jobs, raw: Box):
    pair.second().again().get().run()
    Box[Job]().get().run()
    boxes.get().run()
    raw.get().run()
    Swapped[Job, Jobs]().second().run()
"#,
            ),
        ],
        |c| {
            c.check("ref", "use.py#Job.run", "use.py:5\nuse.py:6\nuse.py:9\n");
            c.check("ref", "boxes.py#Job.run", "use.py:7\n");
        },
    );
}

#[test]
fn rust_reference_impl_preserves_self_receiver() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job;
impl Job { fn run(&self) {} }
trait Execute { fn execute(self); }
impl Execute for &'_ Job {
    fn execute(self) { self.run(); }
}
impl Execute for &mut Job {
    fn execute(self) { self.run(); }
}
"#,
        )],
        |c| c.check("ref", "Job::run", "lib.rs:5\nlib.rs:8\n"),
    );
}

#[test]
fn rust_parent_glob_respects_shadowing_and_macro_arguments() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job;
impl Job { fn run(&self) {} }
mod test {
    fn make() -> Job { Job }
    fn check(j: Job) {
        j.run();
        make().run();
        assert_eq!(make().run(), ());
        stringify!(make().run());
    }
    use super::*;
}
mod other {
    use super::*;
    struct Job;
    impl Job { fn run(&self) {} }
    fn check(j: Job) { j.run(); }
}
"#,
        )],
        |c| {
            c.check("ref", "crate::Job::run", "lib.rs:6\nlib.rs:7\nlib.rs:8\n");
            c.check("ref", "other::Job::run", "lib.rs:17\n");
        },
    );
}

#[test]
fn go_cross_file_returns_are_package_local() {
    fixture(
        &[
            ("go.mod", "module example.org/app\n"),
            (
                "jobs/types.go",
                "package jobs\ntype Job struct{}\nfunc(Job) Run() {}\ntype Box[T any] struct{}\nfunc(b Box[T]) Get() T {panic(0)}\n",
            ),
            (
                "jobs/factory.go",
                "package jobs\nfunc build() *Box[Job] {panic(0)}\nfunc makeT[T any]() T {panic(0)}\n",
            ),
            (
                "jobs/use.go",
                "package jobs\nfunc use(){\n build().Get().Run()\n b := build()\n b.Get().Run()\n makeT[Job]().Run()\n}\n",
            ),
            (
                "jobs/use_test.go",
                "package jobs_test\nfunc use(){build().Get().Run()}\n",
            ),
            (
                "other/use.go",
                "package jobs\nfunc use(){build().Get().Run()}\n",
            ),
        ],
        |c| {
            c.check(
                "ref",
                "example.org/app/jobs.Job.Run",
                "jobs/use.go:3\njobs/use.go:5\njobs/use.go:6\n",
            );
            c.check("ref", "jobs.Box.Get", "jobs/use.go:3\njobs/use.go:5\n");
        },
    );
}

#[test]
fn rust_cross_file_returns_follow_crate_and_type_arguments() {
    fixture(
        &[
            ("lib.rs", "mod jobs; mod factory; mod client;"),
            (
                "jobs.rs",
                "pub struct Job;\nimpl Job {pub fn run(&self) {}}\npub struct Boxed<T>(T);\nimpl<T> Boxed<T> {pub fn get(&self)->&T {&self.0}}\n",
            ),
            (
                "factory.rs",
                "use crate::jobs::{Boxed,Job};\npub fn build() -> Boxed<Job> {todo!()}\npub fn make<T>() -> T {todo!()}\n",
            ),
            (
                "client.rs",
                "use crate::factory::build as start;\nuse crate::jobs::Job;\nfn test(){\n start().get().run();\n let b = super::factory::build();\n b.get().run();\n crate::factory::make::<Job>().run();\n}\n",
            ),
            ("other/lib.rs", "mod client; mod factory;"),
            (
                "other/client.rs",
                "use crate::factory::build as start;\nfn test(){start().get().run();}\n",
            ),
            ("other/factory.rs", "pub fn build() -> Other {todo!()}"),
        ],
        |c| {
            let lines = "client.rs:4\nclient.rs:6\nclient.rs:7\n";
            c.check("ref", "crate::jobs::Job::run", lines);
            c.check("ref", "Job::run", lines);
            c.check(
                "ref",
                "crate::jobs::Boxed::get",
                "client.rs:4\nclient.rs:6\n",
            );
        },
    );
}

#[test]
fn cross_file_results_follow_declaration_only_deltas() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..24 {
        fs::write(root.join(format!("empty{i}.rs")), "").unwrap();
    }
    fs::write(
        root.join("lib.rs"),
        "mod factory; mod jobs;\nfn run(){factory::make().run();}",
    )
    .unwrap();
    fs::write(
        root.join("jobs.rs"),
        "pub struct A; pub struct B;\nimpl A {pub fn run(&self){}}\nimpl B {pub fn run(&self){}}",
    )
    .unwrap();
    fs::write(root.join("jobs.go"),"package jobs\ntype A struct{}\ntype B struct{}\nfunc (A) Run(){}\nfunc (B) Run(){}\nfunc use(){makeJob().Run()}").unwrap();
    for ty in ["A", "B"] {
        fs::write(
            root.join("factory.rs"),
            format!("pub fn make()->crate::jobs::{ty} {{todo!()}}"),
        )
        .unwrap();
        fs::write(
            root.join("factory.go"),
            format!("package jobs\nfunc makeJob() {ty} {{panic(0)}}"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (_, log) = cli(root, z, &["index"]);
            if ty == "B" {
                assert!(log.contains("parsed=2 kind=delta"), "{log}");
                cli(root, z, &["cache", "gc", "--keep", "2"]);
            }
            for (a, b, line) in [
                ("crate::jobs::A::run", "crate::jobs::B::run", "lib.rs:2\n"),
                ("jobs.A.Run", "jobs.B.Run", "jobs.go:6\n"),
            ] {
                assert_eq!(
                    cli(root, z, &["ref", a]).0,
                    if ty == "A" { line } else { "" }
                );
                assert_eq!(
                    cli(root, z, &["ref", b]).0,
                    if ty == "B" { line } else { "" }
                );
                if ty == "B" {
                    assert_eq!(cli(root, z, &["ref", a, "--rev", "HEAD~1"]).0, line);
                }
            }
        }
    }
}

#[test]
fn rust_cached_routes_follow_leaf_addition_and_root_removal() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..32 {
        fs::write(root.join(format!("spare{i}.rs")), "").unwrap();
    }
    fs::write(root.join("lib.rs"), "mod item; mod client;").unwrap();
    fs::write(
        root.join("client.rs"),
        "fn test(){crate::item::build().run();}",
    )
    .unwrap();
    for revision in 0..3 {
        if revision == 1 {
            fs::write(
                root.join("item.rs"),
                "pub struct Job;\nimpl Job {pub fn run(&self){}}\npub fn build()->Job{Job}",
            )
            .unwrap();
        } else if revision == 2 {
            fs::remove_file(root.join("lib.rs")).unwrap();
        }
        commit(root);
        for z in [false, true] {
            let query = "crate::item::Job::run";
            let (hits, log) = cli(root, z, &["ref", query]);
            if revision > 0 {
                assert!(log.contains("kind=delta"), "{log}");
            }
            assert_eq!(hits, if revision == 1 { "client.rs:1\n" } else { "" });
            assert_eq!(
                cli(root, z, &["def", query]).0,
                if revision == 1 { "item.rs:2\n" } else { "" }
            );
            if revision == 2 {
                cli(root, z, &["cache", "gc", "--keep", "2"]);
                assert_eq!(
                    cli(root, z, &["ref", query, "--rev", "HEAD~1"]).0,
                    "client.rs:1\n"
                );
                assert_eq!(cli(root, z, &["ref", query, "--rev", "HEAD~2"]).0, "");
            }
        }
    }
}

#[test]
fn rust_cached_routes_preserve_repeated_path_subtrees() {
    fixture(
        &[
            (
                "lib.rs",
                "#[path=\"shared.rs\"] mod left;\n#[path=\"shared.rs\"] mod right;",
            ),
            ("shared.rs", "pub mod inner;"),
            ("shared/inner.rs", "pub fn execute() {}"),
        ],
        |c| {
            c.check("def", "crate::left::inner::execute", "shared/inner.rs:1\n");
            c.check("def", "crate::right::inner::execute", "shared/inner.rs:1\n");
        },
    );
}

#[test]
fn packed_go_calls_distinguish_results_and_preserve_ambiguity() {
    fixture(
        &[
            (
                "types.go",
                "package x\ntype A struct{}\ntype B struct{}\nfunc (A) Run(){}\nfunc (B) Run(){}\nfunc (a A) Next() A{return a}",
            ),
            (
                "local.go",
                "package x\nfunc makeA() A{return A{}}\nfunc makeB() B{return B{}}\nfunc maybe() A{return A{}}",
            ),
            (
                "other.go",
                "package x\nimport ext \"other\"\nfunc maybe() ext.A{panic(0)}",
            ),
            (
                "client.go",
                "package x\nfunc use(){\nmakeA().Next().Run()\nmakeB().Run()\nmakeA().Next().Run()\nmaybe().Run()\n}",
            ),
        ],
        |c| {
            c.check("ref", "x.A.Run", "client.go:3\nclient.go:5\n");
            c.check("ref", "x.B.Run", "client.go:4\n");
        },
    );
}

#[test]
fn dictionary_promotion_keeps_old_go_keys_and_rust_recipes_searchable() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    for i in 0..30 {
        fs::write(root.join(format!("unused{i}.rs")), "").unwrap();
    }
    fs::write(
        root.join("lib.rs"),
        "mod api;\nfn use_it(){api::long_factory_function().run();}",
    )
    .unwrap();
    fs::write(root.join("api.rs"),"pub struct FinalResult;\nimpl FinalResult {pub fn run(&self){}}\npub fn long_factory_function()->FinalResult{FinalResult}").unwrap();
    fs::write(root.join("types.go"),"package x\ntype LongReceiverName struct{}\ntype LongResultName struct{}\nfunc (LongResultName) Run(){}\nfunc (LongReceiverName) Old() LongResultName {panic(0)}").unwrap();
    fs::write(
        root.join("calls.go"),
        "package x\nfunc use(r LongReceiverName){r.Old().Run()}",
    )
    .unwrap();
    commit(&root);
    for z in [false, true] {
        assert_eq!(
            cli(&root, z, &["ref", "x.LongResultName.Run"]).0,
            "calls.go:2\n"
        );
    }
    let mut methods = "package x\n".to_string();
    let calls = "package x\nfunc more(r LongReceiverName){\nr.New0().Run()\n}\n".to_string();
    let mut rust = "mod api;\nfn use_it(){\napi::long_factory_function().run();\n".to_string();
    for i in 0..12 {
        methods.push_str(&format!(
            "func (LongReceiverName) New{i}() LongResultName {{panic(0)}}\n"
        ));
        rust.push_str(&format!("api::long_factory_function().extra{i}();\n"));
    }
    rust.push_str("}\n");
    fs::write(root.join("lib.rs"), rust).unwrap();
    fs::write(root.join("more.go"), &calls).unwrap();
    fs::write(root.join("methods.go"), methods).unwrap();
    commit(&root);
    for z in [false, true] {
        let (hits, log) = cli(&root, z, &["ref", "x.LongResultName.Run"]);
        assert!(log.contains("kind=delta"), "{log}");
        assert_eq!(hits, "calls.go:2\nmore.go:3\n");
        let path = root.join(".git/committags").join(if z {
            "zstd.sqlite3"
        } else {
            "metadata.sqlite3"
        });
        let db = rusqlite::Connection::open(path).unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM scope_names WHERE name IN ('LongReceiverName','LongResultName','api::long_factory_function')",[],|r|r.get::<_,usize>(0)).unwrap(),3);
        drop(db);
        cli(&root, z, &["cache", "gc", "--keep", "1"]);
        assert_eq!(
            cli(
                &root,
                z,
                &["ref", "x.LongResultName.Run", "--rev", "HEAD~1"]
            )
            .0,
            "calls.go:2\n"
        );
        assert_eq!(
            cli(
                &root,
                z,
                &["ref", "crate::api::FinalResult::run", "--rev", "HEAD~1"]
            )
            .0,
            "lib.rs:2\n"
        );
        assert_eq!(
            cli(&root, z, &["ref", "crate::api::FinalResult::run"]).0,
            "lib.rs:3\n"
        );
        assert_eq!(cli(&root, z, &["ref", "x.LongResultName.Run"]).0, hits);
    }
}

#[test]
fn javascript_modules_inheritance_and_jsdoc() {
    fixture(
        &[
            (
                "lib.mjs",
                "export class Point { move() {} }\nexport class Child extends Point {}\n",
            ),
            (
                "index.js",
                "export { Child as Sub, Point } from './lib.mjs';\n",
            ),
            (
                "use.jsx",
                r#"import { Sub, Point as P } from './index';
new Sub().move();
/** @param {P} arg */
function apply(arg) { arg.move(); }
/** @returns {P} */
function make() { return new P(); }
make().move();
/** @type {P} */
let local;
local.move();
function shadow(local){ local.move(); }
const view = <Item/>;
"#,
            ),
        ],
        |c| {
            c.check("def", "index.js#Sub.move", "lib.mjs:1\n");
            c.check(
                "ref",
                "lib.mjs#Point.move",
                "use.jsx:2\nuse.jsx:4\nuse.jsx:7\nuse.jsx:10\n",
            );
        },
    );
}

#[test]
fn javascript_commonjs_exports_and_prototype() {
    fixture(
        &[
            (
                "lib/utils.js",
                "exports.normalize = function normalize() {};\n",
            ),
            (
                "response.cjs",
                "const res = Object.create(null);\nmodule.exports = res;\nres.send = function send() {};\nres.json = function(){ this.send(); };\n",
            ),
            (
                "app.js",
                r#"const {normalize: norm} = require('./lib/utils');
norm();
const utils = require('./lib/utils');
utils.normalize();
const response = require('./response.cjs');
response.send();
function Box() {}
Box.prototype.open = function(){};
new Box().open();
function handler(req,res){res.send();}
"#,
            ),
        ],
        |c| {
            c.check("ref", "lib/utils.js#normalize", "app.js:2\napp.js:4\n");
            c.check("def", "res.send", "response.cjs:3\n");
            c.check("ref", "response.cjs#res.send", "app.js:6\nresponse.cjs:4\n");
            c.check("ref", "Box.open", "app.js:9\n");
        },
    );
}

#[test]
fn javascript_commonjs_barrel_and_jsdoc_chains() {
    fixture(
        &[
            (
                "lib/box.js",
                r#"class Box {
    /** @returns {this} */
    ready(){ return this; }
    open(){}
}
/** @return {Box} */
const make = () => new Box();
module.exports = { build: make, Box, reset(){} };
"#,
            ),
            ("lib/index.js", "module.exports = require('./box');\n"),
            (
                "app.cjs",
                r#"const {build,Box} = require('./lib');
build().ready().open();
const reset = require('./lib/box').reset;
reset();
/** @param {Box} box */
const run = box => box.open();
function ignored(require) {
    const {reset} = require('./lib/box');
    reset();
}
"#,
            ),
        ],
        |c| {
            c.check("ref", "lib/box.js#Box.open", "app.cjs:2\napp.cjs:6\n");
            c.check("ref", "lib/box.js#reset", "app.cjs:4\n");
        },
    );
}

#[test]
fn javascript_mixed_modules_and_unknown_callback() {
    fixture(
        &[
            ("response.js", "export class Response { send() {} }\n"),
            ("other.js", "export class Response { send() {} }\n"),
            (
                "client.ts",
                "import { Response } from './response.js';\nnew Response().send();\n",
            ),
            (
                "handler.js",
                r#"import { Response } from './response';
/** @type {Response} */
const reply = {};
reply.send();
app.get('/', (req,res) => res.send());
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "response.js#Response.send",
                "client.ts:2\nhandler.js:4\n",
            );
            c.check("ref", "other.js#Response.send", "");
        },
    );
}

#[test]
fn javascript_dictionary_mixes_literal_and_encoded_sites_across_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    for i in 0..50 {
        fs::write(root.join(format!("empty{i}.js")), "").unwrap();
    }
    fs::write(
        root.join("long-module-name.js"),
        "export class LongReceiverName { run(){} }",
    )
    .unwrap();
    fs::write(
        root.join("old.js"),
        "import {LongReceiverName} from './long-module-name.js';\nnew LongReceiverName().run();",
    )
    .unwrap();
    commit(&root);
    let symbol = "long-module-name.js#LongReceiverName.run";
    for z in [false, true] {
        assert_eq!(cli(&root, z, &["ref", symbol]).0, "old.js:2\n");
    }
    let mut code="import {LongReceiverName} from './long-module-name.js';\nconst r = new LongReceiverName();\nr.run();\n".to_string();
    for i in 0..12 {
        code.push_str(&format!("r.method{i}();\nr.chain().next{i}();\n"));
    }
    fs::write(root.join("new.ts"), code).unwrap();
    commit(&root);
    for z in [false, true] {
        let (hits, log) = cli(&root, z, &["ref", symbol]);
        assert!(log.contains("kind=delta"), "{log}");
        assert_eq!(hits, "new.ts:3\nold.js:2\n");
        let path = root.join(".git/committags").join(if z {
            "zstd.sqlite3"
        } else {
            "metadata.sqlite3"
        });
        let db = rusqlite::Connection::open(&path).unwrap();
        let count = || {
            db.query_row("SELECT count(*) FROM scope_names WHERE name IN ('LongReceiverName','./long-module-name.js','LongReceiverName|./long-module-name.js;chain')",[],|r|r.get::<_,usize>(0)).unwrap()
        };
        assert_eq!(count(), 3);
        assert!(db.query_row("SELECT EXISTS(SELECT 1 FROM ts_scopes WHERE typeof(symbol)='blob' AND typeof(source)='blob')",[],|r|r.get::<_,bool>(0)).unwrap());
        cli(&root, z, &["cache", "gc", "--keep", "1"]);
        assert_eq!(count(), 3);
        assert_eq!(
            cli(&root, z, &["ref", symbol, "--rev", "HEAD~1"]).0,
            "old.js:2\n"
        );
        assert_eq!(cli(&root, z, &["ref", symbol]).0, hits);
    }
}

#[test]
fn go_result_positions_imports_and_field_chains() {
    fixture(
        &[
            ("go.mod", "module example.org/app\n"),
            (
                "model/job.go",
                "package model\ntype Job struct{}\nfunc (*Job) Run(){}\ntype Box[T any] struct{ Value T }\n",
            ),
            (
                "factory/f.go",
                r#"package factory
import m "example.org/app/model"
type Client struct { Next *m.Job }
func New() (client *Client, err error) { panic(0) }
func (c *Client) Pair() (a,b *m.Job) { panic(0) }
func Wrap() m.Box[*m.Job] { panic(0) }
func Get() *Client { panic(0) }
"#,
            ),
            (
                "app.go",
                r#"package app
import f "example.org/app/factory"
type Job struct{}
func (Job) Run(){}
func use(){
    c,err := f.New()
    c.Next.Run()
    err.Run()
    _, job := c.Pair()
    job.Run()
    f.Wrap().Value.Run()
    f.Get().Next.Run()
    f.New().Next.Run()
    { c := Job{}; c.Run() }
    c.Next.Run()
    var a,b = c.Pair()
    a.Run(); b.Run()
}
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "example.org/app/model.Job.Run",
                "app.go:7\napp.go:10\napp.go:11\napp.go:12\napp.go:15\napp.go:17\n",
            );
            c.check("ref", "app.Job.Run", "app.go:14\n");
            c.check("ref", "factory.Client.Pair", "app.go:9\napp.go:16\n");
        },
    );
}

#[test]
fn go_promoted_methods_ambiguity_cycles_and_overrides() {
    fixture(
        &[
            ("go.mod", "module example.org/app\n"),
            (
                "lib/base.go",
                "package lib\ntype Base struct{}\nfunc (*Base) Run(){}\ntype Other struct{}\nfunc (Other) Run(){}\n",
            ),
            (
                "use.go",
                r#"package app
import x "example.org/app/lib"
type A struct{ *x.Base }
type B struct{ A }
type C struct{ x.Other; A }
type D struct{ A; x.Base }
type E struct{ x.Base; x.Other }
type F struct{ x.Base }
func (F) Run(){}
type G struct{ x.Base; Run func() }
type H struct{ *H }
type I struct{ x.Base }
type Diamond struct{ A; I }
func use(a A,b B,c C,d D,e E,f F,g G,h H,v Diamond){
    a.Run()
    b.Run()
    c.Run()
    d.Run()
    e.Run()
    f.Run()
    g.Run()
    h.Run()
    v.Run()
}
"#,
            ),
        ],
        |c| {
            c.check("def", "app.B.Run", "lib/base.go:3\n");
            c.check("def", "app.E.Run", "");
            c.check("def", "app.H.Run", "");
            c.check("ref", "lib.Base.Run", "use.go:15\nuse.go:16\nuse.go:18\n");
            c.check("ref", "lib.Other.Run", "use.go:17\n");
            c.check("ref", "app.F.Run", "use.go:20\n");
            // Fully qualified direct queries must preserve the same ambiguity rules.
            c.check("def", "example.org/app/lib.Base.Run", "lib/base.go:3\n");
            c.check(
                "ref",
                "example.org/app/lib.Base.Run",
                "use.go:15\nuse.go:16\nuse.go:18\n",
            );
            c.check("ref", "example.org/app/lib.Other.Run", "use.go:17\n");
            c.check("ref", "example.org/app.F.Run", "use.go:20\n");
            c.check(
                "ref",
                "example.org/app.B.Run",
                "use.go:15\nuse.go:16\nuse.go:18\n",
            );
        },
    );
}

#[test]
fn go_promoted_field_and_interface_result() {
    fixture(
        &[
            (
                "api.go",
                r#"package api
type Task interface { Start() }
type Process interface { Task }
type Client interface { Make() (Process,error) }
type Config struct { client Client }
type Worker struct { *Config }
"#,
            ),
            (
                "use.go",
                r#"package api
func use(w Worker){
    p, _ := w.client.Make()
    p.Start()
}
"#,
            ),
        ],
        |c| {
            c.check("ref", "api.Client.Make", "use.go:3\n");
            c.check("ref", "api.Task.Start", "use.go:4\n");
            c.check("def", "api.Process.Start", "api.go:2\n");
        },
    );
}

#[test]
fn go_dot_imported_result_and_ambiguous_candidates() {
    fixture(
        &[
            ("go.mod", "module sample.org/root\n"),
            (
                "a/model.go",
                "package a\ntype Client struct{}\nfunc (Client) Close(){}\n",
            ),
            (
                "b/model.go",
                "package b\ntype Client struct{}\nfunc (Client) Close(){}\n",
            ),
            (
                "make.go",
                "package app\nimport . \"sample.org/root/a\"\nfunc create() (*Client,error){panic(0)}\nfunc here(){ c,_:=create();c.Close() }\n",
            ),
            (
                "ambiguous.go",
                "package app\nimport . \"sample.org/root/a\"\nimport . \"sample.org/root/b\"\nfunc unknown() *Client { panic(0) }\n",
            ),
            (
                "use.go",
                "package app\nfunc use(){ c,_:=create();c.Close()\nunknown().Close() }\n",
            ),
        ],
        |c| {
            c.check("ref", "a.Client.Close", "make.go:4\nuse.go:2\n");
            c.check("ref", "b.Client.Close", "");
        },
    );
}

#[test]
fn go_imported_result_tracks_declaration_only_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir_all(root.join("lib")).unwrap();
    git(&root, &["init", "-q"]);
    fs::write(root.join("go.mod"), "module example.org/demo\n").unwrap();
    for i in 0..30 {
        fs::write(root.join(format!("empty{i}.go")), "package main\n").unwrap();
    }
    fs::write(
        root.join("lib/types.go"),
        "package lib\ntype A struct{}\nfunc(A) Run(){}\ntype B struct{}\nfunc(B) Run(){}\n",
    )
    .unwrap();
    fs::write(
        root.join("main.go"),
        "package main\nimport l \"example.org/demo/lib\"\nfunc main(){ v,_:=l.New();v.Run() }\n",
    )
    .unwrap();
    for result in ["A", "B"] {
        fs::write(root.join("lib/factory.go"),format!("package lib\ntype Item struct{{ {result} }}\nfunc New() (*Item,error){{panic(0)}}\n")).unwrap();
        commit(&root);
        for z in [false, true] {
            let (hits, log) = cli(&root, z, &["ref", &format!("lib.{result}.Run")]);
            assert_eq!(hits, "main.go:3\n");
            if result == "B" {
                assert!(log.contains("kind=delta"), "{log}");
                assert_eq!(cli(&root, z, &["ref", "lib.A.Run"]).0, "");
                cli(&root, z, &["cache", "gc", "--keep", "2"]);
                assert_eq!(
                    cli(&root, z, &["ref", "lib.A.Run", "--rev", "HEAD~1"]).0,
                    hits
                );
            }
        }
    }
}

#[test]
fn go_result_type_arguments_keep_caller_and_declaration_packages() {
    fixture(
        &[
            ("go.mod", "module test.org/root\n"),
            (
                "lib/lib.go",
                r#"package lib
type Local struct{}
func (Local) Run(){}
type Pair[T any] struct { First T; Second Local }
func New[T any]() (Pair[T],error){panic(0)}
"#,
            ),
            (
                "app.go",
                r#"package app
import f "test.org/root/lib"
type Local struct{}
func (Local) Run(){}
func use(){
    pair, _ := f.New[Local]()
    pair.First.Run()
    pair.Second.Run()
}
"#,
            ),
        ],
        |c| {
            c.check("ref", "lib.Local.Run", "app.go:8\n");
            c.check("ref", "app.Local.Run", "app.go:7\n");
        },
    );
}

#[test]
fn go_deep_diamond_does_not_select_a_shared_ancestor() {
    fixture(
        &[(
            "a.go",
            r#"package app
type Base struct{}
func(Base) Run(){}
type Inner struct{ Base }
type A struct{ Inner }
type B struct{ Inner }
type Outer struct{ A; B }
func use(x Outer){ x.Run() }
"#,
        )],
        |c| {
            c.check("def", "app.Outer.Run", "");
            c.check("ref", "app.Base.Run", "");
        },
    );
}

#[test]
fn go_index_range_and_comma_ok_keep_key_value_and_bool_distinct() {
    fixture(
        &[(
            "items.go",
            r#"package items
type Key string
func (Key) Test(){}
type Job struct{}
func (*Job) Test(){}
func use(m map[Key]*Job, jobs []*Job, a [5]Job, k Key) {
    m[k].Test()
    x, ok := m[k]
    x.Test()
    ok.Test()
    var y, exists = m[k]
    y.Test()
    exists.Test()
    for key, v := range m {
        key.Test()
        v.Test()
    }
    for key := range m { key.Test() }
    for i, j := range jobs {
        i.Test()
        j.Test()
    }
    for j := range jobs { j.Test() }
    for _, t := range a { t.Test() }
    a[0].Test()
    jobs[1:][0].Test()
    z := make([]*Job, 2)
    z[1].Test()
    mm := make(map[Key]*Job)
    mm[k].Test()
    grid := [2][3]Job{}
    grid[0][1].Test()
    nested := map[Key][]*Job{}
    nested[k][0].Test()
    for _, row := range nested { row[0].Test() }
    t, bad := jobs[0]
    t.Test()
    bad.Test()
}
"#,
        )],
        |c| {
            c.check("ref", "items.Key.Test", "items.go:15\nitems.go:18\n");
            c.check("ref","items.Job.Test","items.go:7\nitems.go:9\nitems.go:12\nitems.go:16\nitems.go:21\nitems.go:24\nitems.go:25\nitems.go:26\nitems.go:28\nitems.go:30\nitems.go:32\nitems.go:34\nitems.go:35\n");
        },
    );
}

#[test]
fn go_named_collection_shapes_and_imported_results() {
    fixture(
        &[
            ("go.mod", "module example.org/demo\n"),
            (
                "lib/data.go",
                r#"package lib
type Item struct{}
func (*Item) Run(){}
type Key string
func (Key) Run(){}
type Items []*Item
type ByID[T any] map[Key]T
type Holder struct { Grid [][]*Item; Index ByID[*Item] }
func All() Items { return nil }
func Load() (map[Key]*Item,error){ panic(0) }
func (h Holder) Rows() [][]*Item {return h.Grid}
"#,
            ),
            (
                "use.go",
                r#"package consumer
import m "example.org/demo/lib"
type Item struct{}
func (Item) Run(){}
func use(h m.Holder, local m.ByID[Item], id m.Key){
    m.All()[0].Run()
    for _, v := range m.All(){v.Run()}
    h.Grid[0][1].Run()
    h.Rows()[0][1].Run()
    x, ok := h.Index[id]
    x.Run()
    ok.Run()
    for k,v := range h.Index { k.Run()
        v.Run() }
    r,_ := m.Load()
    r[id].Run()
    local[id].Run()
    for k,v := range local {k.Run()
        v.Run()}
}
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "lib.Item.Run",
                "use.go:6\nuse.go:7\nuse.go:8\nuse.go:9\nuse.go:11\nuse.go:14\nuse.go:16\n",
            );
            c.check("ref", "lib.Key.Run", "use.go:13\nuse.go:18\n");
            c.check("ref", "consumer.Item.Run", "use.go:17\nuse.go:19\n");
        },
    );
}

#[test]
fn go_collection_shadowing_and_generic_calls() {
    fixture(
        &[(
            "main.go",
            r#"package app
type Job struct{}
func (Job) Run(){}
type Other struct{}
func (Other) Run(){}
func Build[T any]() []T {return nil}
func use(job Job, jobs []Other, make func(int) []Job){
    for _,job := range jobs { job.Run() }
    job.Run()
    for job := range jobs { job.Run() }
    job.Run()
    Build[Job]()[0].Run()
    make(1)[0].Run()
    for _, jobs := range jobs { jobs.Run() }
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "app.Job.Run",
                "main.go:9\nmain.go:11\nmain.go:12\nmain.go:13\n",
            );
            c.check("ref", "app.Other.Run", "main.go:8\nmain.go:14\n");
        },
    );
}

#[test]
fn go_named_collection_changes_follow_snapshots_and_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir_all(root.join("lib")).unwrap();
    git(&root, &["init", "-q"]);
    fs::write(root.join("go.mod"), "module demo.org/app\n").unwrap();
    for i in 0..30 {
        fs::write(root.join(format!("empty{i}.go")), "package app\n").unwrap();
    }
    fs::write(
        root.join("lib/types.go"),
        "package lib\ntype A struct{}\nfunc (A) Run(){}\ntype B struct{}\nfunc (B) Run(){}\n",
    )
    .unwrap();
    fs::write(
        root.join("use.go"),
        r#"package app
import "demo.org/app/lib"
func use(items lib.Items) {
    items[0].Run()
    for _, v := range items { v.Run() }
}
"#,
    )
    .unwrap();
    for (name, shape) in [("A", "[]A"), ("B", "map[int]*B")] {
        fs::write(
            root.join("lib/collection.go"),
            format!("package lib\ntype Items {shape}\n"),
        )
        .unwrap();
        commit(&root);
        for z in [false, true] {
            let (hits, log) = cli(&root, z, &["ref", &format!("lib.{name}.Run")]);
            assert_eq!(hits, "use.go:4\nuse.go:5\n");
            if name == "B" {
                assert!(log.contains("kind=delta"), "{log}");
                assert_eq!(cli(&root, z, &["ref", "lib.A.Run"]).0, "");
                cli(&root, z, &["cache", "gc", "--keep", "2"]);
                assert_eq!(
                    cli(&root, z, &["ref", "lib.A.Run", "--rev", "HEAD~1"]).0,
                    hits
                );
            }
        }
    }
}

#[test]
fn go_package_variables_resolve_across_files_and_respect_shadowing() {
    fixture(
        &[
            ("go.mod", "module example.org/demo\n"),
            (
                "api/client.go",
                r#"package api
type Runner interface { New() *Client }
type Client struct{}
func (*Client) Close(){}
"#,
            ),
            (
                "app/globals.go",
                r#"package app
import svc "example.org/demo/api"
var (
    runner svc.Runner
    Shared *svc.Client
)
"#,
            ),
            (
                "app/use.go",
                r#"package app
func use() {
    c := runner.New()
    c.Close()
    Shared.Close()
    later.Close()
    runner := unknown()
    runner.New().Close()
}
var later *local
type local struct{}
func (*local) Close(){}
"#,
            ),
            (
                "app/external_test.go",
                "package app_test\nfunc f(){ Shared.Close() }\n",
            ),
            (
                "other/use.go",
                "package app\nfunc f(){ runner.New().Close() }\n",
            ),
        ],
        |c| {
            c.check("ref", "api.Runner.New", "app/use.go:3\n");
            c.check("ref", "api.Client.Close", "app/use.go:4\napp/use.go:5\n");
            c.check("ref", "app.local.Close", "app/use.go:6\n");
        },
    );
}

#[test]
fn go_channel_receives_ranges_and_select_cases_keep_value_scopes() {
    fixture(
        &[
            ("go.mod", "module example.org/demo\n"),
            (
                "api/events.go",
                r#"package api
type Event struct{}
func (*Event) Run(){}
type Stream <-chan *Event
func Watch() Stream { panic(0) }
"#,
            ),
            (
                "main.go",
                r#"package main
import "example.org/demo/api"
func use(ch <-chan *api.Event, send chan<- *api.Event) {
    (<-ch).Run()
    v, ok := <-ch
    v.Run()
    ok.Run()
    select {
    case resp, valid := <-api.Watch():
        resp.Run()
        valid.Run()
    case other := <-ch:
        other.Run()
        resp.Run()
    }
    for e := range api.Watch() { e.Run() }
    x := make(chan api.Event)
    var y = <-x
    y.Run()
    (<-send).Run()
    x[0].Run()
}
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "api.Event.Run",
                "main.go:4\nmain.go:6\nmain.go:10\nmain.go:13\nmain.go:16\nmain.go:19\n",
            )
        },
    );
}

#[test]
fn go_conversions_require_a_type_in_the_callee_package() {
    fixture(
        &[
            ("go.mod", "module example.org/demo\n"),
            (
                "api/id.go",
                r#"package api
type ID int
func (ID) Show(){}
type Other int
func (Other) Show(){}
func Build(x int) Other { return Other(x) }
"#,
            ),
            (
                "types.go",
                "package main\ntype Build int\nfunc (Build) Show(){}\n",
            ),
            (
                "use.go",
                r#"package main
import a "example.org/demo/api"
var id = a.ID(4)
func use() {
    id.Show()
    a.ID(1).Show()
    a.Build(2).Show()
    Build(3).Show()
    a.ID().Show()
    a.ID(1,2).Show()
    Build := unknown()
    Build(1).Show()
    a := unknown()
    a.ID(2).Show()
}
"#,
            ),
        ],
        |c| {
            c.check("ref", "api.ID.Show", "use.go:5\nuse.go:6\n");
            c.check("ref", "api.Other.Show", "use.go:7\n");
            c.check("ref", "main.Build.Show", "use.go:8\n");
        },
    );
}

#[test]
fn go_pointer_indexing_follows_deepcopy_field_bindings() {
    fixture(
        &[(
            "items.go",
            r#"package items
type Item struct{}
func (*Item) Copy(out *Item){}
type List []Item
type Box struct { Items []Item }
func (in *Box) Clone(out *Box) {
    in, out := &in.Items, &out.Items
    for i := range *in {
        (*in)[i].Copy(&(*out)[i])
    }
}
func use(xs *List, m *map[string]Item, arr *[2]Item) {
    (*xs)[0].Copy(nil)
    v, ok := (*m)["a"]
    v.Copy(nil)
    ok.Copy(nil)
    (*arr)[0].Copy(nil)
    for _, x := range *xs { x.Copy(nil) }
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "items.Item.Copy",
                "items.go:9\nitems.go:13\nitems.go:15\nitems.go:17\nitems.go:18\n",
            )
        },
    );
}

#[test]
fn go_dot_imports_resolve_direct_calls_and_receiver_chains_per_file() {
    fixture(
        &[
            ("go.mod", "module sample.org/root\n"),
            (
                "a/api.go",
                r#"package a
type Client struct{}
func New() (*Client,error) { panic(0) }
func (Client) Open() *Client { panic(0) }
func (Client) Close(){}
"#,
            ),
            (
                "b/api.go",
                "package b\ntype Client struct{}\nfunc New() (*Client,error) { panic(0) }\nfunc (Client) Close(){}\n",
            ),
            (
                "use.go",
                r#"package app
import . "sample.org/root/a"
func run(c *Client) {
    c.Close()
    c.Open().Close()
    x, _ := New()
    x.Close()
    New := unknown()
    y, _ := New()
    y.Close()
}
"#,
            ),
            (
                "other.go",
                "package app\nfunc other(c *Client) { c.Close() }\n",
            ),
            (
                "ambiguous.go",
                r#"package app
import . "sample.org/root/a"
import . "sample.org/root/b"
func ambiguous(c *Client) {
    c.Close()
    x, _ := New()
    x.Close()
}
"#,
            ),
        ],
        |c| {
            c.check("ref", "a.New", "use.go:6\n");
            c.check("ref", "a.Client.Close", "use.go:4\nuse.go:5\nuse.go:7\n");
            c.check("ref", "b.Client.Close", "");
        },
    );
}

#[test]
fn go_named_and_returned_functions_select_the_right_result_slot() {
    fixture(
        &[
            ("go.mod", "module sample.org/root\n"),
            (
                "api/types.go",
                r#"package api
type Item struct{}
func (*Item) Run(){}
type Factory func(int) (*Item, func() error, error)
func Named() Factory { panic(0) }
func Anonymous() func(int) (*Item, func() error, error) { panic(0) }
"#,
            ),
            (
                "use.go",
                r#"package app
import "sample.org/root/api"
func use(f api.Factory, g func() *api.Item) {
    a, cleanup, err := f(1)
    a.Run()
    cleanup.Run()
    err.Run()
    b, _, _ := api.Named()(2)
    b.Run()
    c, _, _ := api.Anonymous()(3)
    c.Run()
    g().Run()
    f(1).Run()
    h := api.Anonymous()
    d, _, _ := h(4)
    d.Run()
}
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "api.Item.Run",
                "use.go:5\nuse.go:9\nuse.go:11\nuse.go:12\nuse.go:16\n",
            )
        },
    );
}

#[test]
fn go_dot_imported_factory_tracks_signature_only_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("lib")).unwrap();
    git(root, &["init", "-q"]);
    fs::write(root.join("go.mod"), "module demo.org/app\n").unwrap();
    fs::write(
        root.join("lib/types.go"),
        "package lib\ntype A struct{}\nfunc (A) Run(){}\ntype B struct{}\nfunc (B) Run(){}\n",
    )
    .unwrap();
    fs::write(
        root.join("use.go"),
        "package app\nimport . \"demo.org/app/lib\"\nfunc use(f Factory){ f().Run() }\n",
    )
    .unwrap();
    for name in ["A", "B"] {
        fs::write(
            root.join("lib/factory.go"),
            format!("package lib\ntype Factory func() *{name}\n"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            assert_eq!(
                cli(root, z, &["ref", &format!("lib.{name}.Run")]).0,
                "use.go:3\n"
            );
            if name == "B" {
                assert_eq!(cli(root, z, &["ref", "lib.A.Run"]).0, "");
                assert_eq!(
                    cli(root, z, &["ref", "lib.A.Run", "--rev", "HEAD~1"]).0,
                    "use.go:3\n"
                );
            }
        }
    }
}

#[test]
fn go_embedded_dot_imports_follow_the_declaration_for_calls_and_results() {
    fixture(
        &[
            ("go.mod", "module demo.org/app\n"),
            (
                "api/model.go",
                r#"package api
type Base struct{}
type Result struct{}
func (*Base) Open() Result { panic(0) }
func (Result) Run(){}
"#,
            ),
            (
                "other/type.go",
                "package other\ntype Base struct{}\nfunc (*Base) Open() {}\n",
            ),
            (
                "wrap/type.go",
                "package wrap\nimport . \"demo.org/app/api\"\ntype Wrapper struct{ *Base }\n",
            ),
            (
                "wrap/ambiguous.go",
                "package wrap\nimport . \"demo.org/app/api\"\nimport . \"demo.org/app/other\"\ntype Unknown struct{ *Base }\n",
            ),
            (
                "use.go",
                r#"package app
import "demo.org/app/wrap"
func use(w wrap.Wrapper, u wrap.Unknown) {
    w.Open().Run()
    u.Open().Run()
}
"#,
            ),
        ],
        |c| {
            c.check("def", "wrap.Wrapper.Open", "api/model.go:4\n");
            c.check("ref", "api.Base.Open", "use.go:4\n");
            c.check("ref", "api.Result.Run", "use.go:4\n");
            c.check("ref", "other.Base.Open", "");
        },
    );
}

#[test]
fn go_imported_package_variables_follow_initializers_and_stop_at_cycles() {
    fixture(
        &[
            ("go.mod", "module demo.org/app\n"),
            (
                "api/model.go",
                r#"package api
type Item struct{}
func (Item) Run(){}
func (Item) Next() Item { panic(0) }
func New() *Item { panic(0) }
func Pair() (Item, error) { panic(0) }
"#,
            ),
            (
                "config/main.go",
                r#"package config
import model "demo.org/app/api"
var (
    Direct *model.Item
    Literal = &model.Item{}
    Created = model.New()
    First, Err = model.Pair()
    Cycle = Other
)
"#,
            ),
            (
                "config/more.go",
                r#"package config
var Other = Cycle
var Chained = Created.Next()
func here(){ Created.Run() }
"#,
            ),
            (
                "use.go",
                r#"package app
import cfg "demo.org/app/config"
func use(){
    cfg.Direct.Run()
    cfg.Literal.Run()
    cfg.Created.Next().Run()
    cfg.First.Run()
    cfg.Err.Run()
    cfg.Cycle.Run()
    v := cfg.Chained
    v.Run()
    cfg := unknown()
    cfg.Direct.Run()
}
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "api.Item.Run",
                "config/more.go:4\nuse.go:4\nuse.go:5\nuse.go:6\nuse.go:7\nuse.go:11\n",
            );
            c.check("ref", "api.Item.Next", "config/more.go:3\nuse.go:6\n");
        },
    );
}

#[test]
fn go_initializer_follows_changes_to_the_imported_factory_only() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("lib")).unwrap();
    git(root, &["init", "-q"]);
    fs::write(root.join("go.mod"), "module demo.org/app\n").unwrap();
    fs::write(
        root.join("lib/types.go"),
        "package lib\ntype A struct{}\nfunc (A) Run(){}\ntype B struct{}\nfunc (B) Run(){}\n",
    )
    .unwrap();
    fs::write(
        root.join("init.go"),
        "package app\nimport \"demo.org/app/lib\"\nvar current = lib.New()\n",
    )
    .unwrap();
    fs::write(
        root.join("use.go"),
        "package app\nfunc run(){ current.Run() }\n",
    )
    .unwrap();
    for name in ["A", "B"] {
        fs::write(
            root.join("lib/new.go"),
            format!("package lib\nfunc New() *{name} {{panic(0)}}\n"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            assert_eq!(
                cli(root, z, &["ref", &format!("lib.{name}.Run")]).0,
                "use.go:2\n"
            );
            if name == "B" {
                assert_eq!(cli(root, z, &["ref", "lib.A.Run"]).0, "");
                assert_eq!(
                    cli(root, z, &["ref", "lib.A.Run", "--rev", "HEAD~1"]).0,
                    "use.go:2\n"
                );
            }
        }
    }
}

#[test]
fn go_qualified_direct_methods_keep_competing_parents_and_same_named_types_separate() {
    fixture(
        &[
            ("go.mod", "module demo.org/app\n"),
            (
                "left/base.go",
                "package left\ntype Base struct{}\nfunc (Base) Run(){}\n",
            ),
            (
                "right/base.go",
                "package right\ntype Base struct{}\nfunc (Base) Run(){}\n",
            ),
            (
                "use.go",
                r#"package app
import "demo.org/app/left"
import "demo.org/app/right"
type A struct{ left.Base }
type B struct{ right.Base }
type C struct{ A; B }
type D struct{ A; *D }
type E struct{ A }
func (E) Run(){}
func use(a A, b B, c C, d D, e E) {
    a.Run()
    b.Run()
    c.Run()
    d.Run()
    e.Run()
}
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "demo.org/app/left.Base.Run",
                "use.go:11\nuse.go:14\n",
            );
            c.check("ref", "demo.org/app/right.Base.Run", "use.go:12\n");
            c.check("ref", "demo.org/app.E.Run", "use.go:15\n");
            c.check("def", "demo.org/app.C.Run", "");
        },
    );
}

#[test]
fn go_repeated_chains_keep_package_file_and_generic_contexts_separate() {
    fixture(
        &[
            ("go.mod", "module demo.org/app\n"),
            (
                "api/api.go",
                "package api\ntype Item struct{}\nfunc (Item) Run(){}\nfunc New() Item { panic(0) }\nfunc Make[T any]() T { panic(0) }\n",
            ),
            (
                "other/other.go",
                "package other\ntype Item struct{}\nfunc (Item) Run(){}\nfunc New() Item { panic(0) }\n",
            ),
            (
                "one/a.go",
                "package one\nimport . \"demo.org/app/api\"\nfunc a(){ New().Run() }\n",
            ),
            (
                "one/b.go",
                "package one\nimport . \"demo.org/app/other\"\nfunc b(){ New().Run() }\n",
            ),
            (
                "one/c.go",
                "package one\nimport \"demo.org/app/api\"\ntype Local struct{}\nfunc (Local) Run(){}\nfunc c(){ api.Make[Local]().Run()\napi.New().Run() }\n",
            ),
            (
                "two/d.go",
                "package two\nimport \"demo.org/app/api\"\ntype Local struct{}\nfunc (Local) Run(){}\nfunc d(){ api.Make[Local]().Run()\napi.New().Run()\napi.New().Run() }\n",
            ),
        ],
        |c| {
            c.check(
                "ref",
                "api.Item.Run",
                "one/a.go:3\none/c.go:6\ntwo/d.go:6\ntwo/d.go:7\n",
            );
            c.check("ref", "other.Item.Run", "one/b.go:3\n");
            c.check("ref", "one.Local.Run", "one/c.go:5\n");
            c.check("ref", "two.Local.Run", "two/d.go:5\n");
        },
    );
}

#[test]
fn java_enclosing_members_respect_shadowing_and_static_boundaries() {
    fixture(
        &[(
            "Outer.java",
            r#"package p;
class Item { void run(){} }
class Other { void run(){} }
class Outer {
    class Inner {
        void use(){ value.run(); make().run(); }
        void shadow(Other value){ value.run(); }
        class Nested { void call(){ make().run(); } }
    }
    class Local {
        Other value;
        Other make(){ return null; }
        void use(){ value.run(); make().run(); }
    }
    static class Static {
        void use(){ shared.run(); }
        void invalid(){ value.run(); make().run(); }
    }
    Item value;
    static Item shared;
    Item make(){ return null; }
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "p.Item.run",
                "Outer.java:6\nOuter.java:8\nOuter.java:16\n",
            );
            c.check("ref", "p.Other.run", "Outer.java:7\nOuter.java:13\n");
            c.check("ref", "p.Outer.make", "Outer.java:6\nOuter.java:8\n");
            c.check("ref", "p.Outer.value", "Outer.java:6\n");
        },
    );
}

#[test]
fn java_inherited_fields_bind_generic_arguments_across_revisions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("Types.java"),
        r#"package p;
class A { void run(){} }
class B { void run(){} }
class Base<T> { protected T item; private A hidden; }
class Use extends Middle {
    void f(){ item.run(); this.item.run(); super.item.run(); }
    class Inner { void f(){ item.run(); } }
    void bad(){ hidden.run(); }
}
"#,
    )
    .unwrap();
    for name in ["A", "B"] {
        fs::write(
            root.join("Middle.java"),
            format!("package p; class Middle extends Base<{name}> {{}}\n"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let expected = "Types.java:6\nTypes.java:7\n";
            assert_eq!(cli(root, z, &["ref", &format!("p.{name}.run")]).0, expected);
            if name == "B" {
                assert_eq!(cli(root, z, &["ref", "p.A.run"]).0, "");
                assert_eq!(
                    cli(root, z, &["ref", "p.A.run", "--rev", "HEAD~1"]).0,
                    expected
                );
            }
        }
    }
}

#[test]
fn java_inherited_overloads_use_arity_literals_and_varargs() {
    fixture(
        &[(
            "Factory.java",
            r#"package p;
class A { void run(){} }
class B { void run(){} }
class Base {
    A get(String s, Class<?> t) { return null; }
    A get() { return null; }
    A annotated(int @Nullable ... indexes) { return null; }
}
class Factory extends Base {
    B get(Class<?> t, @Nullable Object @Nullable ... args) { return null; }
    void use(){
        get("key", A.class).run();
        get(A.class).run();
        get(A.class, "x").run();
        get().run();
        annotated(1).run();
    }
}
"#,
        )],
        |c| {
            c.check("ref", "p.Base.get", "Factory.java:12\nFactory.java:15\n");
            c.check("ref", "p.Factory.get", "Factory.java:13\nFactory.java:14\n");
            c.check(
                "ref",
                "p.A.run",
                "Factory.java:12\nFactory.java:15\nFactory.java:16\n",
            );
            c.check("ref", "p.B.run", "Factory.java:13\nFactory.java:14\n");
        },
    );
}

#[test]
fn java_nested_builders_resolve_bounds_and_prefer_concrete_arguments() {
    fixture(
        &[
            (
                "Api.java",
                r#"package p;
interface Api {
    Builder<?> start();
    Builder<Done> concrete();
    interface Builder<B extends Builder<B>> {
        B next();
        void build();
    }
    interface Done extends Builder<Done> { void finish(); }
}
interface Other {
    Builder start();
    interface Builder { void build(); }
}
interface Mixed<T extends Api.Done & Runnable> { T next(); }
"#,
            ),
            (
                "Use.java",
                r#"package p;
class Use {
    void f(Api a, Other b, Mixed<?> m){
        a.start().next().next().build();
        b.start().build();
        a.concrete().next().finish();
        a.start().next().finish();
        m.next().finish();
    }
}
"#,
            ),
        ],
        |c| {
            c.check("ref", "p.Api.Builder.build", "Use.java:4\n");
            c.check("ref", "p.Other.Builder.build", "Use.java:5\n");
            c.check("ref", "p.Api.Done.finish", "Use.java:6\n");
        },
    );
}

#[test]
fn java_lambda_targets_from_returns_fields_and_locals() {
    fixture(
        &[
            (
                "Types.java",
                r#"package p;
class A { void run(){} }
class B { void run(){} }
interface Action<T> { void call(T item); default void skip(){} }
interface Pair { void call(A a, B b); }
interface Ambiguous { void one(A a); void two(A a); }
"#,
            ),
            (
                "Use.java",
                r#"package p;
class Use {
    Action<A> field = x -> x.run();
    Action<B> make(){ return (x) -> x.run(); }
    void f(){
        Action<A> local = x -> { x.run(); };
        Pair both = (x,y) -> { x.run(); y.run(); };
        Ambiguous bad = x -> x.run();
        unknown(x -> x.run());
    }
}
"#,
            ),
        ],
        |c| {
            c.check("ref", "p.A.run", "Use.java:3\nUse.java:6\nUse.java:7\n");
            c.check("ref", "p.B.run", "Use.java:4\nUse.java:7\n");
        },
    );
}

#[test]
fn java_lambda_and_bound_signatures_follow_snapshot_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("Use.java"),
        r#"package p;
class A { void run(){} }
class B { void run(){} }
class Use extends Base {
    Action make(){ return x -> x.run(); }
    void call(Box<?> box){ box.get().run(); }
    void field(){ sample.run(); }
}
"#,
    )
    .unwrap();
    for ty in ["A", "B"] {
        fs::write(
            root.join("Types.java"),
            format!(
                "package p;
interface Action {{ void call({ty} x); }}
interface Box<T extends {ty}> {{ T get(); }}
class Base {{ {ty} sample; }}
"
            ),
        )
        .unwrap();
        commit(root);
    }
    for compressed in [false, true] {
        let expected = "Use.java:5\nUse.java:6\nUse.java:7\n";
        assert_eq!(cli(root, compressed, &["ref", "p.B.run"]).0, expected);
        assert_eq!(
            cli(root, compressed, &["ref", "p.A.run", "--rev", "HEAD~1"]).0,
            expected
        );
        assert_eq!(cli(root, compressed, &["ref", "p.A.run"]).0, "");
    }
}

#[test]
fn java_large_hierarchy_batches_direct_and_chained_references_across_revisions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    let mut classes = String::from("package p;\nclass Base { void act(){} int flag; }\n");
    for n in 0..48 {
        classes.push_str(&format!("class Child{n} extends Base {{}}\n"));
    }
    fs::write(root.join("Base.java"), classes).unwrap();
    fs::write(
        root.join("Use.java"),
        r#"package p;
class Use {
    void f(Child1 a, Child10 b, Change c, Child47 d) {
        a.act();
        Runnable r = b::act;
        c.act();
        Runnable s = c::act;
        d.act();
        int x = b.flag;
        int y = c.flag;
    }
}
"#,
    )
    .unwrap();
    for body in ["", "void act(){} int flag;"] {
        fs::write(
            root.join("Change.java"),
            format!("package p; class Change extends Child10 {{ {body} }}\n"),
        )
        .unwrap();
        commit(root);
        for compressed in [false, true] {
            let query = |key: &str, rev: &str| cli(root, compressed, &["ref", key, "--rev", rev]).0;
            let all = "Use.java:4\nUse.java:5\nUse.java:6\nUse.java:7\nUse.java:8\n";
            if body.is_empty() {
                assert_eq!(query("p.Base.act", "HEAD"), all);
                assert_eq!(query("p.Base.flag", "HEAD"), "Use.java:9\nUse.java:10\n");
            } else {
                assert_eq!(
                    query("p.Base.act", "HEAD"),
                    "Use.java:4\nUse.java:5\nUse.java:8\n"
                );
                assert_eq!(query("p.Base.flag", "HEAD"), "Use.java:9\n");
                assert_eq!(query("p.Base.act", "HEAD~1"), all);
                assert_eq!(query("p.Change.act", "HEAD"), "Use.java:6\nUse.java:7\n");
            }
        }
    }
}

#[test]
fn java_static_fields_enum_constants_and_imports_respect_shadowing() {
    fixture(
        &[
            (
                "Api.java",
                r#"package api;
class A { void run() {} }
class B { void run() {} }
class Registry {
    static A instance;
    B nonStatic;
    static class Nested { static void run(){} }
}
interface Values { A DEFAULT = new A(); }
enum Mode {
    ON, OFF;
    void run(){}
    void check(){ ON.run(); }
}
"#,
            ),
            (
                "Use.java",
                r#"package api;
import static api.Registry.instance;
import static api.Mode.ON;
class Use extends Registry {
    void f(){
        Registry.instance.run();
        instance.run();
        Registry.Nested.run();
        Registry.nonStatic.run();
        Mode.OFF.run();
        ON.run();
        Values.DEFAULT.run();
        api.Registry.instance.run();
    }
    void shadow(B instance, B ON){
        instance.run();
        ON.run();
    }
    static class Inner {
        B instance;
        void f(){ instance.run(); }
    }
}
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "api.A.run",
                "Use.java:6\nUse.java:7\nUse.java:12\nUse.java:13\n",
            );
            c.check(
                "ref",
                "api.B.run",
                "Use.java:16\nUse.java:17\nUse.java:21\n",
            );
            c.check(
                "ref",
                "api.Mode.run",
                "Api.java:13\nUse.java:10\nUse.java:11\n",
            );
            c.check("ref", "api.Registry.Nested.run", "Use.java:8\n");
        },
    );
}

#[test]
fn java_mixed_field_chains_follow_generic_types_across_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("Use.java"),
        r#"package p;
class A { void run(){} }
class B { void run(){} }
class Parent<T> { T item; }
class Root {
    static Root instance;
    Box box;
    Box get(){ return box; }
    void f(Root obj){
        obj.box.item.run();
        this.box.item.run();
        Root.instance.get().item.run();
        var value = obj.get().item;
        value.run();
        Runnable action = obj.box.item::run;
    }
}
"#,
    )
    .unwrap();
    for kind in ["A", "B"] {
        fs::write(
            root.join("Box.java"),
            format!("package p; class Box extends Parent<{kind}> {{}}\n"),
        )
        .unwrap();
        commit(root);
        for compressed in [false, true] {
            let expected = "Use.java:10\nUse.java:11\nUse.java:12\nUse.java:14\nUse.java:15\n";
            assert_eq!(
                cli(root, compressed, &["ref", &format!("p.{kind}.run")]).0,
                expected
            );
            if kind == "B" {
                assert_eq!(cli(root, compressed, &["ref", "p.A.run"]).0, "");
                assert_eq!(
                    cli(root, compressed, &["ref", "p.A.run", "--rev", "HEAD~1"]).0,
                    expected
                );
            }
        }
    }
}

#[test]
fn java_field_receivers_keep_external_imports_and_super_distinct() {
    fixture(
        &[
            (
                "Local.java",
                r#"package metrics;
class Meter { void mark(){} }
class Parent { Meter REQUESTS; }
class Cache extends Parent {
    private static Meter TOTAL;
    void update(External other){
        super.REQUESTS.mark();
        Cache.TOTAL.mark();
        other.requests.mark();
    }
}
"#,
            ),
            (
                "External.java",
                r#"package metrics;
import external.Meter;
class External { Meter requests; }
"#,
            ),
        ],
        |c| c.check("ref", "metrics.Meter.mark", "Local.java:7\nLocal.java:8\n"),
    );
}

#[test]
fn java_receiver_chain_limit_keeps_simple_names() {
    let chain = "b.next()".to_owned() + &".next()".repeat(31);
    let src = format!(
        "package demo;
class B {{
    B next(){{return this;}}
    void send(){{}}
    void use(B b){{
        {chain}.send();
        {chain}.next().send();
    }}
}}"
    );
    fixture(&[("B.java", &src)], |c| {
        c.check("ref", "demo.B.send", "B.java:6\n");
        c.check("ref", "send", "B.java:6\nB.java:7\n");
    });
}

#[test]
fn java_argument_lambdas_resolve_casts_and_reject_ambiguous_overloads() {
    fixture(
        &[
            (
                "Types.java",
                r#"package p;
class A { void run() {} }
class B { void run() {} }
interface Visit<T> { void go(T x); }
interface Other { void go(B x); }
interface Both { void go(A a, B b); }
class Base<T> {
    void use(Visit<T> f){}
    void use(String s){}
    void pick(Visit<T> f){}
}
class Child extends Base<A> {
    void pick(Other x){}
    void use(Both b){}
    void multi(int i, Other o){}
}
"#,
            ),
            (
                "Call.java",
                r#"package p;
class Call {
    void test(Child c){
        c.use(x -> x.run());
        c.use((x,y) -> { x.run(); y.run(); });
        c.pick(x -> x.run());
        c.pick((Other) x -> x.run());
        c.pick((Visit<A>) (x -> x.run()));
        c.multi(1, x -> x.run());
        c.multi(1, (Other) x -> x.run());
        Other nested = x -> c.use(y -> { x.run(); y.run(); });
    }
}
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "p.A.run",
                "Call.java:4\nCall.java:5\nCall.java:8\nCall.java:11\n",
            );
            c.check(
                "ref",
                "p.B.run",
                "Call.java:5\nCall.java:7\nCall.java:9\nCall.java:10\nCall.java:11\n",
            );
        },
    );
}

#[test]
fn java_lambda_parameter_types_follow_the_selected_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("Use.java"),
        r#"package p;
import static p.Api.accept;
class A { void run() {} }
class B { void run() {} }
class Use {
    void test(){ accept(x -> x.run()); }
}
"#,
    )
    .unwrap();
    for ty in ["A", "B"] {
        fs::write(
            root.join("Api.java"),
            format!(
                "package p;
interface Op<T> {{ void apply(T x); }}
class Api {{ static void accept(Op<{ty}> op){{}} }}"
            ),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            assert_eq!(
                cli(root, z, &["ref", &format!("p.{ty}.run")]).0,
                "Use.java:6\n"
            );
            if ty == "B" {
                assert_eq!(cli(root, z, &["ref", "p.A.run"]).0, "");
                assert_eq!(
                    cli(root, z, &["ref", "p.A.run", "--rev", "HEAD~1"]).0,
                    "Use.java:6\n"
                );
            }
        }
    }
}

#[test]
fn java_lambda_argument_slots_respect_arity_and_ambiguity() {
    fixture(
        &[(
            "Calls.java",
            r#"package p;
class A { void run(){} }
class B { void run(){} }
interface Visit<T> { void go(T x); }
interface Other { void go(B x); }
class Calls {
    void pair(Visit<A> left, Other right){}
    void pair(Other only){}
    void pair(int n, Other right, String label){}
    void ambiguous(int n, Visit<A> x){}
    void ambiguous(String s, Other x){}
    void many(Visit<A> x, String... args){}
    void use(){
        pair(x -> x.run(),
            /* second */ (y -> y.run()));
        pair(x -> x.run());
        pair(1, x -> x.run(), "label");
        ambiguous(1, x -> x.run());
        many(x -> x.run(), "label");
    }
}
"#,
        )],
        |c| {
            c.check("ref", "p.A.run", "Calls.java:14\n");
            c.check(
                "ref",
                "p.B.run",
                "Calls.java:15\nCalls.java:16\nCalls.java:17\n",
            );
        },
    );
}

#[test]
fn java_inherited_sam_rejects_default_overrides_multiple_parents_and_cycles() {
    fixture(
        &[(
            "Types.java",
            r#"package p;
class Item { void run(){} }
interface Parent<T> { void accept(T x); }
interface Intermediate<T> extends Parent<T> { default void helper(T x){} }
interface Good extends Intermediate<Item> { default void accept(){} }
interface Replaced extends Parent<Item> { default void accept(Item x){} }
interface Indirect extends Replaced {}
interface Extra extends Parent<Item> { void another(); }
interface Mixed extends Parent<Item>, Runnable {}
interface Loop extends Cycle {}
interface Cycle extends Loop {}
class Use {
    Good ok = x -> x.run();
    Replaced bad = x -> x.run();
    Indirect badToo = x -> x.run();
    Extra extra = x -> x.run();
    Mixed multiple = x -> x.run();
    Loop loop = x -> x.run();
    void call(int n, Good visit){}
    void test(){ call(1, x -> x.run()); }
}
"#,
        )],
        |c| {
            c.check("ref", "p.Item.run", "Types.java:13\nTypes.java:20\n");
        },
    );
}

#[test]
fn java_inherited_sam_tracks_parent_only_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("Use.java"),
        r#"package p;
class A { void run(){} }
class B { void run(){} }
interface Child extends Parent { default void apply(A a){} }
class Use {
    void visit(String key, Child c){}
    void f(){ visit("key", x -> x.run()); }
    Child field = x -> x.run();
}
"#,
    )
    .unwrap();
    for (ty, name) in [("A", "accept"), ("B", "accept"), ("A", "apply")] {
        fs::write(
            root.join("Parent.java"),
            format!("package p; interface Parent {{ void {name}({ty} value); }}"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let query = |k: &str, rev: &str| cli(root, z, &["ref", k, "--rev", rev]).0;
            let hits = "Use.java:7\nUse.java:8\n";
            assert_eq!(
                query(&format!("p.{ty}.run"), "HEAD"),
                if name == "apply" { "" } else { hits }
            );
            if name == "apply" {
                assert_eq!(query("p.B.run", "HEAD"), "");
                assert_eq!(query("p.B.run", "HEAD~1"), hits);
                assert_eq!(query("p.A.run", "HEAD~2"), hits);
            }
        }
    }
}

#[test]
fn java_inherited_nested_types_track_parent_only_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("Use.java"),
        r#"package p;
import other.Item;
class Left { static class Item { void run(){} } }
class Right { static class Item { void run(){} } }
class Child extends Mid {
    Item field;
    void f(Item x){ x.run(); }
    void g(){ field.run(); }
    class Deep { void h(Item x){ x.run(); } }
    Item make(){ return field; }
}
class Call { void f(Child child){ child.make().run(); } }
class Local extends Mid { class Item {void run(){}} void f(Item x){ x.run(); } }
"#,
    )
    .unwrap();
    fs::write(
        root.join("Item.java"),
        "package other; public class Item { public void run(){} }",
    )
    .unwrap();
    for i in 0..35 {
        fs::write(root.join(format!("F{i}.java")), format!("class F{i} {{}}")).unwrap();
    }
    for parent in ["Left", "Right", "Object"] {
        fs::write(
            root.join("Mid.java"),
            format!("package p; class Mid extends {parent} {{}}"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let query = |k: &str, rev: &str| cli(root, z, &["ref", k, "--rev", rev]).0;
            let hits = "Use.java:7\nUse.java:8\nUse.java:9\nUse.java:12\n";
            for (base, key) in [
                ("Left", "p.Left.Item.run"),
                ("Right", "p.Right.Item.run"),
                ("Object", "other.Item.run"),
            ] {
                assert_eq!(
                    query(key, "HEAD"),
                    if parent == base { hits } else { "" },
                    "{key} under {parent}"
                );
            }
            assert_eq!(query("p.Local.Item.run", "HEAD"), "Use.java:13\n");
            if parent == "Object" {
                assert_eq!(query("p.Right.Item.run", "HEAD~1"), hits);
                assert_eq!(query("p.Left.Item.run", "HEAD~2"), hits);
                cli(root, z, &["cache", "gc", "--keep", "1"]);
                assert_eq!(query("other.Item.run", "HEAD"), hits);
                assert_eq!(query("p.Left.Item.run", "HEAD~2"), hits);
            }
        }
    }
}

#[test]
fn java_inherited_nested_visibility_and_ambiguity() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("Base.java"),
        r#"package p;
public class Base {
    private class Secret { public void run(){} }
    class Local { public void run(){} }
    protected class Shared { public void run(){} }
    public class Open { public void run(){} }
    public Base(){}
}
class Same extends Base { void f(Local x){ x.run(); } }
"#,
    )
    .unwrap();
    fs::write(
        root.join("Child.java"),
        r#"package q;
import p.Base;
class Child extends Base {
    void f(Shared x, Open y){ x.run(); y.run(); }
    void invalid(Local x, Secret y){ x.run(); y.run(); }
}
interface A { class Item { void run(){} } }
interface B { class Item { void run(){} } }
interface L extends A {}
interface R extends A {}
class Diamond implements L,R { void f(Item x){ x.run(); } }
class Ambiguous implements A,B { void f(Item x){ x.run(); } }
class Item { void run(){} }
class Plain extends Base { void f(Item x){ x.run(); } }
"#,
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        for (key, want) in [
            ("p.Base.Secret.run", ""),
            ("p.Base.Local.run", "Base.java:9\n"),
            ("p.Base.Shared.run", "Child.java:4\n"),
            ("p.Base.Open.run", "Child.java:4\n"),
            ("q.A.Item.run", "Child.java:11\n"),
            ("q.B.Item.run", ""),
            ("q.Item.run", "Child.java:14\n"),
        ] {
            assert_eq!(cli(root, z, &["ref", key]).0, want, "{key}");
        }
    }
}

#[test]
fn java_nested_constructor_and_static_receiver_use_declaring_blob() {
    fixture(
        &[
            (
                "A.java",
                r#"package one;
class A { public static class Tool { public Tool(){} public static void run(){} } }
class Use extends A {
    void f(){ new Tool().run(); }
    Runnable r = Tool::run;
    java.util.function.Supplier<Tool> s = Tool::new;
}
"#,
            ),
            (
                "B.java",
                r#"package two;
class B { public static class Tool { public Tool(){} public static void run(){} } }
class Use extends B {
    void f(){ Tool.run(); }
    Tool make(){ return new Tool(); }
}
class Caller { void f(Use u){ u.make().run(); } }
"#,
            ),
        ],
        |c| {
            c.check("ref", "one.A.Tool.Tool", "A.java:4\nA.java:6\n");
            c.check("ref", "two.B.Tool.Tool", "B.java:5\n");
            c.check("ref", "Tool.Tool", "A.java:4\nA.java:6\nB.java:5\n");
            c.check("ref", "one.A.Tool.run", "A.java:4\nA.java:5\n");
            c.check("ref", "two.B.Tool.run", "B.java:4\nB.java:7\n");
            c.check("ref", "one.Tool.Tool", "");
        },
    );
}

#[test]
fn java_overloads_filter_individual_calls_with_missing_external_parent() {
    fixture(
        &[(
            "Checks.java",
            r#"package p;
class Checks extends External {
    static void equal(StackTraceElement a, java.lang.StackTraceElement b) {}
    static void many(String key, Object... values) {}
    static void mixed(String key) {}
    static void mixed(int a, int b) {}
    int value;
    int value(int n) { return n; }
}
class Use extends Checks {
    void test(StackTraceElement a, StackTraceElement b, String s) {
        equal(1, b);
        equal("bad", b);
        equal(a, false);
        equal(Use.class, b);
        equal(a, b, s);
        equal(a, b);
        equal(null, b);
        equal(1, b); equal(a,b);
        java.util.function.BiConsumer<StackTraceElement,StackTraceElement> f = Checks::equal;
        many();
        many("key");
        many("key", 1, true);
        mixed("ok");
        mixed(1, 2);
        mixed(1);
        this.value = value();
        equal(s, b);
    }
}
"#,
        )],
        |c| {
            c.gap(
                "A String variable is not classified as a literal argument",
                "ref",
                "p.Checks.equal",
                "Checks.java:17\nChecks.java:18\nChecks.java:19\nChecks.java:20\nChecks.java:28\n",
                "Checks.java:17\nChecks.java:18\nChecks.java:19\nChecks.java:20\n",
            );
            c.check("ref", "p.Checks.many", "Checks.java:22\nChecks.java:23\n");
            c.check("ref", "p.Checks.mixed", "Checks.java:24\nChecks.java:25\n");
            c.check("ref", "p.Checks.value", "Checks.java:27\n");
        },
    );
}

#[test]
fn java_overloads_keep_boxing_widening_and_unknown_parameters() {
    fixture(
        &[(
            "Types.java",
            r#"package p;
class Types<T> extends External {
    void any(Object a, Number b, CharSequence c, T d) {}
    <U> void generic(U u, Boolean b, Integer n, double d) {}
    void array(String[] a) {}
    void test(String[] values) {
        any(true, 1, "x", Types.class);
        generic("x", true, 2, 3);
        generic(1, "x", 2, 3);
        array("x");
        array(null);
        array(values);
    }
}
"#,
        )],
        |c| {
            c.check("ref", "p.Types.any", "Types.java:7\n");
            c.check("ref", "p.Types.generic", "Types.java:8\n");
            c.check("ref", "p.Types.array", "Types.java:11\nTypes.java:12\n");
        },
    );
}

#[test]
fn java_overloads_recheck_unchanged_calls_after_parent_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("Use.java"),"package p; class Use extends Base { void f(){\n check(1);\n check(1, 2);\n check(null);\n} }").unwrap();
    for i in 0..35 {
        fs::write(root.join(format!("F{i}.java")), format!("class F{i} {{}}")).unwrap();
    }
    let versions = [
        ("Object a", "Use.java:2\nUse.java:4\n"),
        ("int a, int b", "Use.java:3\n"),
        ("StackTraceElement a", "Use.java:4\n"),
    ];
    for (params, hits) in versions {
        fs::write(
            root.join("Base.java"),
            format!("package p; class Base extends External {{ void check({params}) {{}} }}"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let query = |rev: &str| cli(root, z, &["ref", "p.Base.check", "--rev", rev]).0;
            assert_eq!(query("HEAD"), hits);
            if params == "StackTraceElement a" {
                assert_eq!(query("HEAD~1"), versions[1].1);
                cli(root, z, &["cache", "gc", "--keep", "1"]);
                assert_eq!(query("HEAD~2"), versions[0].1);
                assert_eq!(query("HEAD"), hits);
            }
        }
    }
}

#[test]
fn java_concurrent_wrappers_require_known_types_and_arity() {
    fixture(
        &[
            (
                "Use.java",
                r#"package p;
import java.util.concurrent.atomic.AtomicReference;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Future;
import java.util.List;
class Job { void run(){} }
class Use {
    void test(AtomicReference<Job> a, Future<Job> f, CompletableFuture<Job> c,
              Future<?> unknown, Future raw, Future<List<Job>> list) throws Exception {
        a.get().run();
        a.getAndSet(null).run();
        a.updateAndGet(x -> x).run();
        a.getAndUpdate(x -> x).run();
        f.get().run();
        f.get(1, java.util.concurrent.TimeUnit.SECONDS).run();
        c.get().run();
        c.join().run();
        c.getNow(null).run();
        list.get().get(0).run();
        f.get(1).run();
        a.get(1).run();
        c.join(1).run();
        c.getNow().run();
        a.set(null).run();
        c.complete(null).run();
        unknown.get().run();
        raw.get().run();
    }
}
"#,
            ),
            (
                "Other.java",
                r#"package p;
class Other {
    static class Future<T> { Other get(){return null;} }
    void run(){}
    void use(Future<Job> x){ x.get().run(); }
}
"#,
            ),
        ],
        |c| {
            let hits = (10..=19)
                .map(|n| format!("Use.java:{n}\n"))
                .collect::<String>();
            c.check("ref", "p.Job.run", &hits);
            c.check("ref", "p.Other.run", "Other.java:5\n");
        },
    );
}

#[test]
fn java_cast_and_array_receivers_keep_elements_separate() {
    fixture(
        &[(
            "Use.java",
            r#"package p;
class Job { void run(){} }
class Box<T> { T[] values(){return null;} }
class Use {
    Job[] field;
    void test(Object obj, Job[] jobs, Box<Job> box, Job single) {
        ((Job)obj).run();
        (/* comment */ (single)).run();
        ((Job[])obj)[0].run();
        field[0].run();
        (jobs[1]).run();
        box.values()[0].run();
        var job = jobs[0];
        job.run();
        jobs.run();
        single[0].run();
        box.values().run();
        ((Job & Runnable)obj).run();
    }
}
"#,
        )],
        |c| {
            c.check("ref","p.Job.run","Use.java:7\nUse.java:8\nUse.java:9\nUse.java:10\nUse.java:11\nUse.java:12\nUse.java:14\n");
            c.check("ref","run","Use.java:7\nUse.java:8\nUse.java:9\nUse.java:10\nUse.java:11\nUse.java:12\nUse.java:14\nUse.java:15\nUse.java:16\nUse.java:17\nUse.java:18\n");
        },
    );
}

#[test]
fn java_array_and_future_results_follow_parent_only_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(
        root.join("Use.java"),
        r#"package p;
class A { static class Item { void run(){} } }
class B { static class Item { void run(){} } }
class Child extends Parent {}
class Use {
    void use(Child x) throws Exception {
        x.items()[0].run();
        x.items().run();
        x.future().get().run();
        x.field[0].run();
    }
}
"#,
    )
    .unwrap();
    for n in 0..35 {
        fs::write(root.join(format!("F{n}.java")), format!("class F{n} {{}}")).unwrap();
    }
    for base in ["A", "B"] {
        fs::write(
            root.join("Parent.java"),
            format!(
                r#"package p;
import java.util.concurrent.Future;
class Parent extends {base} {{
    Item[] items() {{ return null; }}
    Item[] field;
    Future<{base}.Item> future() {{ return null; }}
}}"#
            ),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let query = |owner: &str, rev: &str| {
                cli(
                    root,
                    z,
                    &["ref", &format!("p.{owner}.Item.run"), "--rev", rev],
                )
                .0
            };
            let hits = "Use.java:7\nUse.java:9\nUse.java:10\n";
            assert_eq!(query(base, "HEAD"), hits);
            if base == "B" {
                assert_eq!(query("A", "HEAD"), "");
                assert_eq!(query("A", "HEAD~1"), hits);
                cli(root, z, &["cache", "gc", "--keep", "1"]);
                assert_eq!(query("B", "HEAD"), hits);
                assert_eq!(query("A", "HEAD~1"), hits);
            }
        }
    }
}

#[test]
fn java_known_gaps_array_dimensions_and_creation() {
    fixture(
        &[(
            "Use.java",
            r#"package p;
class Job { void run(){} }
class Use {
    void test(Job[][] matrix, Job trailing[]) {
        matrix[0][0].run();
        trailing[0].run();
        (new Job[]{new Job()})[0].run();
    }
}
"#,
        )],
        |c| {
            c.gap(
                "Only one-dimensional prefix array declarations supply element types",
                "ref",
                "p.Job.run",
                "",
                "Use.java:5\nUse.java:6\nUse.java:7\n",
            );
        },
    );
}

#[test]
fn rust_borrow_index_and_standard_wrapper_receivers() {
    fixture(
        &[(
            "lib.rs",
            r#"use std::option::Option as Maybe;
struct Job;
impl Job { fn run(&self) {} }
struct Error;
impl Error { fn run(&self) {} }
fn load() -> Option<Job> { None }
fn test(j: Job, xs: Vec<Job>, opt: Maybe<Job>, res: Result<Job, Error>, ys: &[Job], array: [Job; 2]) {
    j.run();
    (j).run();
    (&j).run();
    xs[0].run();
    ys[0].run();
    opt.unwrap().run();
    res.expect("job").run();
    load().unwrap().run();
    array[1].run();
    xs[..].run();
    xs[(0..1)].run();
    xs.run();
}
fn fallible(r: Result<Vec<Job>, Error>) -> Result<(), Error> {
    r?[0].run();
    Ok(())
}
fn maybe(x: Option<Job>) -> Option<()> {
    x?.run();
    Some(())
}
fn wrong(o: Option<Job>) {
    o.unwrap(1).run();
    o.expect().run();
}
"#,
        )],
        |c| {
            c.check("ref","Job::run","lib.rs:8\nlib.rs:9\nlib.rs:10\nlib.rs:11\nlib.rs:12\nlib.rs:13\nlib.rs:14\nlib.rs:15\nlib.rs:16\nlib.rs:22\nlib.rs:26\n");
            c.check("ref", "Error::run", "");
            // The standard library definition is outside this fixture.
            c.check("ref", "std::option::Option::unwrap", "");
        },
    );
}

#[test]
fn rust_standard_wrappers_do_not_override_user_types() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job;
impl Job {fn run(&self) {}}
struct Other;
impl Other {fn run(&self) {}}
fn test(o: Option<Job>, r: Result<Job, ()>, v: Vec<Job>) {
    o.unwrap().run();
    r.expect("msg").run();
    v[0].run();
}
struct Option<T>(T);
impl<T> Option<T> {fn unwrap(self) -> Other { Other }}
struct Result<T,E>(T,E);
impl<T,E> Result<T,E> {fn expect(self, msg: &str) -> Other { Other }}
struct Vec<T>(T);
fn standard(o: core::option::Option<Job>) { o.unwrap().run(); }
mod client {
    use crate::Option as Maybe;
    use crate::Job;
    fn f(o: Maybe<Job>) { o.unwrap().run(); }
}
"#,
        )],
        |c| {
            c.check("ref", "Job::run", "lib.rs:15\n");
            c.check("ref", "Other::run", "lib.rs:6\nlib.rs:7\nlib.rs:19\n");
        },
    );
}

#[test]
fn rust_projections_follow_the_declaring_module_and_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for n in 0..30 {
        fs::write(root.join(format!("F{n}.rs")), format!("struct F{n};")).unwrap();
    }
    fs::write(root.join("lib.rs"), "mod factory; mod client;").unwrap();
    fs::write(
        root.join("client.rs"),
        r#"use crate::factory::{jobs, array, fallible, pick, custom};
struct A;
impl A {fn run(&self){}}
fn use_it() -> Result<(), ()> {
    jobs()[0].run();
    let first = array()[0];
    first.run();
    fallible()?.run();
    pick().expect("job").run();
    custom().unwrap().run();
    jobs()[..].run();
    Ok(())
}
"#,
    )
    .unwrap();
    for ty in ["A", "B"] {
        fs::write(
            root.join("factory.rs"),
            format!(
                r#"use core::option::Option as Maybe;
pub struct A;
impl A {{pub fn run(&self){{}}}}
pub struct B;
impl B {{pub fn run(&self){{}}}}
pub struct Option<T>(T);
impl<T> Option<T> {{pub fn unwrap(self)->B {{B}}}}
pub fn jobs() -> Vec<{ty}> {{todo!()}}
pub fn array() -> [{ty}; 2] {{todo!()}}
pub fn fallible() -> Result<{ty}, ()> {{todo!()}}
pub fn pick() -> Maybe<{ty}> {{todo!()}}
pub fn custom() -> Option<A> {{todo!()}}
"#
            ),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let query = |owner: &str, rev: &str| {
                cli(
                    root,
                    z,
                    &["ref", &format!("crate::{owner}::run"), "--rev", rev],
                )
                .0
            };
            let calls = "client.rs:5\nclient.rs:7\nclient.rs:8\nclient.rs:9\n";
            assert_eq!(query("client::A", "HEAD"), "");
            if ty == "A" {
                assert_eq!(query("factory::A", "HEAD"), calls);
                assert_eq!(query("factory::B", "HEAD"), "client.rs:10\n");
            } else {
                assert_eq!(query("factory::A", "HEAD"), "");
                assert_eq!(
                    query("factory::B", "HEAD"),
                    format!("{calls}client.rs:10\n")
                );
                assert_eq!(query("factory::A", "HEAD~1"), calls);
                cli(root, z, &["cache", "gc", "--keep", "1"]);
                assert_eq!(query("factory::A", "HEAD"), "");
                assert_eq!(query("factory::A", "HEAD~1"), calls);
            }
        }
    }
}

#[test]
fn rust_projection_markers_stay_out_of_definition_and_macro_keys() {
    fixture(
        &[(
            "lib.rs",
            r#"impl<T> Vec<T> { fn len(&self) -> usize { 0 } }
impl<T> Option<T> { fn unwrap(self) -> T { todo!() } }
fn jobs() -> Vec<Job> { todo!() }
fn job() -> Option<Job> { todo!() }
struct Job;
fn test() {
    assert_eq!(jobs().len(), 0);
    dbg!(job().unwrap());
}
"#,
        )],
        |c| {
            c.check("def", "Vec::len", "lib.rs:1\n");
            c.check("def", "Option::unwrap", "lib.rs:2\n");
            c.check("ref", "Vec::len", "lib.rs:7\n");
            c.check("ref", "Option::unwrap", "lib.rs:8\n");
        },
    );
}

#[test]
fn rust_globs_do_not_guess_prelude_types() {
    fixture(
        &[(
            "lib.rs",
            r#"use external::*;
struct Job;
impl Job {fn run(&self) {}}
fn test(v: Vec<Job>, o: Option<Job>, a: &[Job], b: std::vec::Vec<Job>) {
    v[0].run();
    o.unwrap().run();
    a[0].run();
    b[0].run();
}
"#,
        )],
        |c| {
            c.check("ref", "Job::run", "lib.rs:7\nlib.rs:8\n");
        },
    );
}

#[test]
fn projection_typescript_callback_positions_and_overrides() {
    fixture(
        &[(
            "app.ts",
            r#"class Job {run(){}}
class Other {run(){}}
function work(xs: Job[], p: Promise<Job>) {
    xs.find(x=>x.run()).run();
    xs.findLast(x=>true).run();
    xs.forEach(x=>x.run());
    xs.forEach((x,i)=>i.run());
    xs.forEach(function(x){x.run()});
    xs.forEach((x: Other)=>x.run());
    p.then(x=>x.run(), e=>e.run());
    p.then(x=>0,e=>e.run());
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "app.ts#Job.run",
                "app.ts:4\napp.ts:5\napp.ts:6\napp.ts:8\napp.ts:10\n",
            );
            c.check("ref", "app.ts#Other.run", "app.ts:9\n");
        },
    );
}

#[test]
fn projection_javascript_callbacks_need_type_evidence() {
    fixture(
        &[(
            "app.js",
            r#"class Job {run(){}}
/** @param {Job[]} xs @param {Promise<Job>} p */
function work(xs,p,unknown) {
    xs.forEach(x=>x.run());
    xs.findLast(x=>true).run();
    p.then((x)=>x.run());
    unknown.forEach(x=>x.run());
}
"#,
        )],
        |c| c.check("ref", "app.js#Job.run", "app.js:4\napp.js:5\napp.js:6\n"),
    );
}

#[test]
fn projection_python_mapping_defaults_and_cast_imports() {
    fixture(
        &[(
            "mod.py",
            r#"from typing import Mapping, cast as convert
import typing as t
from typing_extensions import cast
class Job:
    def run(self): pass
def work(xs: Mapping[str, Job], x):
    xs.get('a').run()
    xs.get('a', None).run()
    xs.get('a', x).run()
    convert(Job, x).run()
    t.cast(Job, x).run()
    cast(Job, x).run()
def shadow(cast, x):
    cast(Job, x).run()
"#,
        )],
        |c| {
            c.check(
                "ref",
                "mod.py#Job.run",
                "mod.py:7\nmod.py:8\nmod.py:10\nmod.py:11\nmod.py:12\n",
            )
        },
    );
}

#[test]
fn projection_results_follow_producer_revision_after_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("use.ts"), "import {jobs, load} from './api';\njobs().forEach(j=>j.run());\nload().then(j=>j.run());\njobs().find(j=>true).run();\n").unwrap();
    fs::write(
        root.join("use.py"),
        "from api import jobs\njobs().get('key').run()\njobs().get('key', 42).run()\n",
    )
    .unwrap();
    for ty in ["A", "B"] {
        fs::write(root.join("api.ts"),format!("export class A {{run(){{}}}}\nexport class B {{run(){{}}}}\nexport function jobs(): {ty}[] {{return []}}\nexport function load(): Promise<{ty}> {{throw 0}}\n")).unwrap();
        fs::write(root.join("api.py"),format!("class A:\n    def run(self): pass\nclass B:\n    def run(self): pass\ndef jobs() -> dict[str, {ty}]: pass\n")).unwrap();
        commit(root);
        for z in [false, true] {
            for (ext, expected) in [
                ("ts", "use.ts:2\nuse.ts:3\nuse.ts:4\n"),
                ("py", "use.py:2\n"),
            ] {
                let query = |owner: &str, rev: &str| {
                    cli(
                        root,
                        z,
                        &["ref", &format!("api.{ext}#{owner}.run"), "--rev", rev],
                    )
                    .0
                };
                assert_eq!(query(ty, "HEAD"), expected, "{ext}");
                if ty == "B" {
                    assert_eq!(query("A", "HEAD"), "");
                    assert_eq!(query("A", "HEAD~1"), expected);
                    cli(root, z, &["cache", "gc", "--keep", "1"]);
                    assert_eq!(query("A", "HEAD"), "");
                    assert_eq!(query("A", "HEAD~1"), expected);
                }
            }
        }
    }
}

#[test]
fn javascript_constructor_assignments_preserve_receiver_and_jsdoc() {
    fixture(
        &[
            (
                "api.js",
                r#"export class Job { run() {} }
export class Renderer {
    constructor() {
        /** @param {Job} job @returns {this} */
        this.render = function(job) {
            job.run();
            this.clear();
            return this;
        };
        this.clear = () => {};
        this.load = async function() { this.clear(); };
        function nested() { this.fake = function() {}; }
        const obj = { constructor() { this.fake = () => {}; } };
        this.data = 42;
        this['computed'] = () => {};
    }
    reset() { this.fake = () => {}; }
    static constructor() { this.fake = () => {}; }
}
"#,
            ),
            (
                "use.js",
                r#"import {Renderer} from './api.js';
const r = new Renderer();
r.render(null).clear();
r.load();
"#,
            ),
        ],
        |c| {
            c.check("def", "api.js#Renderer.render", "api.js:5\n");
            c.check("def", "api.js#Renderer.clear", "api.js:10\n");
            c.check("def", "api.js#Renderer.load", "api.js:11\n");
            c.check("ref", "api.js#Renderer.render", "use.js:3\n");
            c.check(
                "ref",
                "api.js#Renderer.clear",
                "api.js:7\napi.js:11\nuse.js:3\n",
            );
            c.check("ref", "api.js#Renderer.load", "use.js:4\n");
            c.check("ref", "api.js#Job.run", "api.js:6\n");
            for name in ["fake", "data", "computed"] {
                c.check("def", &format!("api.js#Renderer.{name}"), "");
            }
        },
    );
}

#[test]
fn javascript_late_module_constants_only_fill_unbound_method_receivers() {
    fixture(
        &[
            ("job.js", "export class Job { run() {} }\n"),
            (
                "use.js",
                r#"import {Job as Task} from './job.js';
class Other { run() {} }
class Worker {
    work() { job.run(); }
    other(Task) { job.run(); }
    local() { const job = new Other(); job.run(); }
    param(job) { job.run(); }
    shadow() { job.run(); const job = new Other(); }
    nested() { { const job = null; job.run(); } }
    missing() { mutable.run(); }
    static work() { spare.run(); }
    pattern({job}) { job.run(); }
    caught() { try {} catch (job) { job.run(); } }
    destructured(x) { const {job} = x; job.run(); }
    [job.run()]() {}
    static field = job.run();
}
job.run();
function ordinary() { job.run(); }
export const job = /*@__PURE__*/ new Task(), spare = new Task();
let mutable = new Task();
job.run();
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "job.js#Job.run",
                "use.js:4\nuse.js:5\nuse.js:11\nuse.js:22\n",
            );
            c.check("ref", "use.js#Other.run", "use.js:6\n");
        },
    );
}

#[test]
fn javascript_documented_fields_follow_instance_receivers() {
    fixture(
        &[
            ("job.js", "export class Job { run() {} }\n"),
            (
                "use.js",
                r#"import {Job as Task} from './job.js';
class Worker {
    work() {
        const jobs = this.jobs;
        jobs[0].run();
        this.jobs.forEach(j => j.run());
        this.job.run();
        this.extra.run();
        this.dynamic.run();
        this.unknown.run();
        function nested() { this.job.run(); }
        const other = { work() { this.job.run(); } };
        const arrow = () => this.job.run();
    }
    constructor() {
        /** @type {Array<Task>} */
        this.jobs = [];
        /** @type {?Task} */
        this.job = null;
        Object.defineProperties(this, {
            /** @type {Task} */
            extra: { value: null }
        });
        this.start = function() { this.job.run(); };
        /** @type {Task} */
        this["dynamic"] = null;
        this.unknown = null;
    }
    /** @type {Task} */
    task;
    next() { this.task.run(); }
    static bad() { this.job.run(); }
}
class Other { work() { this.job.run(); } }
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "job.js#Job.run",
                "use.js:5\nuse.js:6\nuse.js:7\nuse.js:8\nuse.js:13\nuse.js:24\nuse.js:31\n",
            )
        },
    );
}

#[test]
fn javascript_constructor_initializers_respect_annotations_and_scopes() {
    fixture(
        &[
            ("api.js", "export class Job { run() {} }\n"),
            (
                "use.js",
                r#"import { Job as Task } from './api.js';
class Other { run() {} }
class Worker {
    work() {
        this.job.run();
        this.manual.run();
        this.changed.run();
        this.conditional.run();
        this.union.run();
    }
    constructor() {
        this.job = new Task();
        /** @type {Other} */
        this.manual = new Task();
        this.changed = new Task();
        this.changed = new Other();
        if (true) this.conditional = new Task();
        /** @type {Other|Task} */
        this.union = new Task();
        this.job.run();
    }
}
class Shadow {
    constructor({Task}) { this.job = new Task(); }
    work() { this.job.run(); }
}
class Local {
    constructor() { const Task = Other; this.job = new Task(); }
    work() { this.job.run(); }
}
"#,
            ),
        ],
        |c| {
            c.check("ref", "api.js#Job.run", "use.js:5\nuse.js:9\nuse.js:20\n");
            c.check("ref", "use.js#Other.run", "use.js:6\nuse.js:9\n");
        },
    );
}

#[test]
fn javascript_wildcard_paths_distinguish_inheritance_overrides_and_ambiguity() {
    fixture(
        &[
            ("base.js", "export class Base { run() {} }\n"),
            (
                "left.js",
                "import {Base} from './base.js';\nexport class Child extends Base {}\n",
            ),
            ("right.js", "export class Child { run() {} }\n"),
            (
                "all.js",
                "export * from './left.js';\nexport * from './right.js';\n",
            ),
            (
                "chosen.js",
                "export * from './right.js';\nexport {Child} from './left.js';\n",
            ),
            ("barrel.js", "export * from './chosen.js';\n"),
            (
                "use.js",
                r#"import { Child as Ambiguous } from './all.js';
import { Child as Good } from './barrel.js';
import { Child } from './right.js';
new Ambiguous().run();
new Good().run();
new Child().run();
"#,
            ),
        ],
        |c| {
            c.check("def", "all.js#Child.run", "");
            c.check("def", "barrel.js#Child.run", "base.js:1\n");
            c.check("ref", "base.js#Base.run", "use.js:5\n");
            c.check("ref", "right.js#Child.run", "use.js:6\n");
        },
    );
}

#[test]
fn javascript_constructor_field_follows_separate_default_export() {
    fixture(
        &[
            (
                "timer.js",
                "class Timer { update() {} }\nexport default Timer;\n",
            ),
            (
                "other.js",
                "class Timer { update() {} }\nexport default Timer;\n",
            ),
            (
                "audio.js",
                "import Clock from './timer.js';\nclass Listener {\n constructor() { this.clock = new Clock(); }\n tick() { this.clock.update(); }\n}\n",
            ),
        ],
        |c| {
            c.check("ref", "timer.js#Timer.update", "audio.js:4\n");
            c.check("ref", "other.js#Timer.update", "");
            c.check("def", "timer.js#default.update", "timer.js:1\n");
        },
    );
}

#[test]
fn javascript_jsdoc_union_members_respect_imports_and_source_roots() {
    fixture(
        &[
            ("src/a.js", "export class A { run() {} }\n"),
            ("src/b.js", "export class B { run() {} }\n"),
            ("build/a.js", "export class A { run() {} }\n"),
            (
                "src/use.js",
                r#"import { B as Picked } from './b.js';
/** @param {(A | Picked | null)} obj */
function work(obj) { obj.run(); }
/** @param {A[]} jobs */
function each(jobs) { jobs.forEach(j => j.run()); }
/** @returns {Picked|A} */
function make() { return null; }
make().run();
/** @param {A|A|undefined} a */
function repeated(a) { a.run(); }
/** @param {A|B|C|D|E|F|G|H|I} x */
function tooMany(x) { x.run(); }
/** @param {?A} a */
function shadow(a) { function inner(a) { a.run(); } }
"#,
            ),
            (
                "src/explicit.js",
                "import {A} from '../build/a.js';\n/** @param {A} a */\nfunction call(a) { a.run(); }\n",
            ),
            (
                "outside.js",
                "/** @param {A} a */\nfunction call(a) { a.run(); }\n",
            ),
        ],
        |c| {
            c.check(
                "ref",
                "src/a.js#A.run",
                "src/use.js:3\nsrc/use.js:5\nsrc/use.js:8\nsrc/use.js:10\n",
            );
            c.check("ref", "src/b.js#B.run", "src/use.js:3\nsrc/use.js:8\n");
            c.check("ref", "build/a.js#A.run", "src/explicit.js:3\n");
        },
    );
}

#[test]
fn javascript_jsdoc_ambiguity_follows_snapshot_and_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("a.js"), "export class Job { run() {} }\n").unwrap();
    fs::write(
        root.join("use.js"),
        "/** @param {Job} j */\nfunction work(j) { j.run(); }\n",
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        assert_eq!(cli(root, z, &["ref", "a.js#Job.run"]).0, "use.js:2\n");
    }
    fs::write(root.join("b.js"), "export class Job { run() {} }\n").unwrap();
    commit(root);
    for z in [false, true] {
        let query = |rev: &str| cli(root, z, &["ref", "a.js#Job.run", "--rev", rev]).0;
        assert_eq!(query("HEAD"), "");
        assert_eq!(cli(root, z, &["ref", "b.js#Job.run"]).0, "");
        assert_eq!(query("HEAD~1"), "use.js:2\n");
        cli(root, z, &["cache", "gc", "--keep", "1"]);
        assert_eq!(query("HEAD"), "");
        assert_eq!(query("HEAD~1"), "use.js:2\n");
    }
}

#[test]
fn typescript_shared_constructor_and_late_module_bindings() {
    fixture(
        &[
            ("job.ts", "class Job { run() {} }\nexport default Job;\n"),
            (
                "use.ts",
                r#"import Task from './job';
class Other { run() {} }
class Worker {
    static task = new Other();
    task;
    work() {
        this.task.run();
        later.run();
        this.named.run();
        this.changed.run();
        function inner() { this.task.run(); }
    }
    static work() { this.task.run(); }
    named: Other;
    constructor() {
        this.task = new Task();
        this.named = new Task();
        this.changed = new Task();
        this.changed = new Other();
    }
    local(later: Other) { later.run(); }
    shadow({later}: any) { later.run(); }
}
class Hidden {
    constructor(Task: any) { this.task = new Task(); }
    work() { this.task.run(); }
}
later.run();
const later = new Task();
"#,
            ),
        ],
        |c| {
            c.check("ref", "job.ts#Job.run", "use.ts:7\nuse.ts:8\n");
            c.check(
                "ref",
                "use.ts#Other.run",
                "use.ts:9\nuse.ts:13\nuse.ts:21\n",
            );
        },
    );
}

#[test]
fn typescript_union_receivers_preserve_origins_and_expand_return_types() {
    fixture(
        &[
            ("a.ts", "export class Job { run() {} }\n"),
            ("b.ts", "export class Job { run() {} }\n"),
            (
                "api.ts",
                r#"import {Job as A} from './a';
import {Job as B} from './b';
export function load(): A | B { throw 0; }
function work(x: A | null | B, jobs: (A | B)[], a: A | undefined) {
    x?.run();
    jobs[0].run();
    a?.run();
}
function tooMany(x: A|B|A|B|A|B|A|B|A) { x.run(); }
"#,
            ),
            ("use.ts", "import {load} from './api';\nload().run();\n"),
        ],
        |c| {
            c.check(
                "ref",
                "a.ts#Job.run",
                "api.ts:5\napi.ts:6\napi.ts:7\nuse.ts:2\n",
            );
            c.check("ref", "b.ts#Job.run", "api.ts:5\napi.ts:6\nuse.ts:2\n");
        },
    );
}

#[test]
fn python_union_receivers_preserve_origins_and_container_boundaries() {
    fixture(
        &[
            ("a.py", "class Job:\n    def run(self): pass\n"),
            ("b.py", "class Job:\n    def run(self): pass\n"),
            (
                "api.py",
                r#"from a import Job as A
from b import Job as B
from typing import Union as Either
def load() -> A | B: ...
def work(x: Either[A, B, None], jobs: list[A | B], a: A | None):
    x.run()
    jobs[0].run()
    a.run()
def mixed(x: A | list[B], y: A | B | A | B | A | B | A | B | A):
    x.run()
    y.run()
"#,
            ),
            ("use.py", "from api import load\nload().run()\n"),
        ],
        |c| {
            c.check(
                "ref",
                "a.py#Job.run",
                "api.py:6\napi.py:7\napi.py:8\nuse.py:2\n",
            );
            c.check("ref", "b.py#Job.run", "api.py:6\napi.py:7\nuse.py:2\n");
        },
    );
}

#[test]
fn javascript_and_typescript_object_methods_only_see_forwarded_fields() {
    let source = r#"class Job { run() {} }
class Host {
    job = new Job();
    api() {
        const that = this;
        return {
            get current() { return that.job; },
            good() { this.current.run(); },
            missing() { this.job.run(); },
        };
    }
}
"#;
    fixture(&[("app.ts", source), ("app.js", source)], |c| {
        c.check("ref", "app.ts#Job.run", "app.ts:8\n");
        c.check("ref", "app.js#Job.run", "app.js:8\n");
    });
}

#[test]
fn shared_union_return_candidates_follow_revision_and_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for ext in ["js", "ts", "py"] {
        let caller = if ext == "py" {
            "from .api import load\nload().run()\n"
        } else {
            "import {load} from './api';\nload().run();\n"
        };
        // Use separate directories to keep JS and TS resolution independent.
        fs::create_dir(root.join(ext)).unwrap();
        fs::write(root.join(format!("{ext}/use.{ext}")), caller).unwrap();
    }
    for ty in ["A | B", "B"] {
        let classes = "export class A { run() {} }\nexport class B { run() {} }";
        fs::write(
            root.join("js/api.js"),
            format!("{classes}\n/** @returns {{{ty}}} */\nexport function load() {{ throw 0; }}\n"),
        )
        .unwrap();
        fs::write(
            root.join("ts/api.ts"),
            format!("{classes}\nexport function load(): {ty} {{ throw 0; }}\n"),
        )
        .unwrap();
        fs::write(root.join("py/api.py"),format!("class A:\n    def run(self): pass\nclass B:\n    def run(self): pass\ndef load() -> {ty}: ...\n")).unwrap();
        commit(root);
        for z in [false, true] {
            for ext in ["js", "ts", "py"] {
                let query = |name: &str, rev: &str| {
                    cli(
                        root,
                        z,
                        &["ref", &format!("{ext}/api.{ext}#{name}.run"), "--rev", rev],
                    )
                    .0
                };
                let hit = format!("{ext}/use.{ext}:2\n");
                assert_eq!(query("B", "HEAD"), hit);
                if ty == "B" {
                    assert_eq!(query("A", "HEAD"), "");
                    cli(root, z, &["cache", "gc", "--keep", "1"]);
                    assert_eq!(query("A", "HEAD~1"), hit);
                    assert_eq!(query("A", "HEAD"), "");
                } else {
                    assert_eq!(query("A", "HEAD"), hit);
                }
            }
        }
    }
}

#[test]
fn known_gaps_union_receivers_are_not_narrowed_by_branch_conditions() {
    fixture(
        &[
            (
                "app.ts",
                r#"class A { run() {} }
class B { run() {} }
function work(x: A | B) {
    if (x instanceof A) x.run();
    else x.run();
}
"#,
            ),
            (
                "app.py",
                r#"class A:
    def run(self): pass
class B:
    def run(self): pass
def work(x: A | B):
    if isinstance(x, A):
        x.run()
    else:
        x.run()
"#,
            ),
        ],
        |c| {
            c.gap(
                "instanceof narrowing",
                "ref",
                "app.ts#A.run",
                "app.ts:4\napp.ts:5\n",
                "app.ts:4\n",
            );
            c.gap(
                "isinstance narrowing",
                "ref",
                "app.py#A.run",
                "app.py:7\napp.py:9\n",
                "app.py:7\n",
            );
        },
    );
}

#[test]
fn mixed_jsx_and_function_variables() {
    fixture(
        &[
            (
                "ui.tsx",
                "export const Button: () => any = () => null;\nexport const decode = function() {};\nfunction local() { const decode = () => {}; decode(); }\ndecode();\n",
            ),
            ("other.jsx", "export function Button() {}\n"),
            (
                "page.jsx",
                "import {Button as B,decode} from './ui';\nimport * as UI from './ui';\n<B/>;\n<UI.Button></UI.Button>;\ndecode();\nfunction render(B) { return <B/>; }\n",
            ),
            (
                "view.tsx",
                "import {Button, Button as button} from './other';\n<Button/>;\n<button/>;\nfunction render(Button:any) {return <Button/>;}\n",
            ),
        ],
        |c| {
            c.check("def", "ui.tsx#Button", "ui.tsx:1\n");
            c.check("ref", "ui.tsx#Button", "page.jsx:3\npage.jsx:4\n");
            c.check("ref", "other.jsx#Button", "view.tsx:2\n");
            c.check("def", "ui.tsx#decode", "ui.tsx:2\n");
            c.check("ref", "ui.tsx#decode", "page.jsx:5\nui.tsx:4\n");
        },
    );
}

#[test]
fn mixed_package_emitted_paths() {
    fixture(
        &[
            (
                "package.json",
                r#"{"name":"lib","private":true,"workspaces":["lib"]}"#,
            ),
            (
                "lib/package.json",
                r#"{"name":"lib","main":"build/index.js","types":"build/index.d.ts"}"#,
            ),
            (
                "lib/tsconfig.json",
                r#"{"compilerOptions":{"rootDir":"src","outDir":"build"}}"#,
            ),
            ("lib/src/index.ts", "export class Job { run() {} }\n"),
            (
                "lib/test/run.js",
                "const {Job}=require('..');\nnew Job().run();\n",
            ),
            ("app.js", "import {Job} from 'lib';\nnew Job().run();\n"),
            (
                "pkg/package.json",
                r#"{"name":"pkg","main":"dist/index.js"}"#,
            ),
            (
                "pkg/tsconfig.build.json",
                r#"{"compilerOptions":{"rootDir":"src"}}"#,
            ),
            ("pkg/src/index.ts", "export class Job {}"),
            ("pkg/server.d.ts", "export {Job} from 'pkg/dist/jobs';"),
            ("pkg/src/jobs.ts", "export class Job { run() {} }"),
            ("pkg/src/dup.ts", "export class Job { run() {} }"),
            ("pkg/src/dup.tsx", "export class Job { run() {} }"),
            (
                "run.ts",
                "import {Job} from 'pkg/server';\nnew Job().run();\nimport {Job as D} from 'pkg/dist/dup';\nnew D().run();",
            ),
        ],
        |c| {
            c.check(
                "ref",
                "lib/src/index.ts#Job.run",
                "app.js:2\nlib/test/run.js:2\n",
            );
            c.check("ref", "pkg/src/jobs.ts#Job.run", "run.ts:2\n");
            c.check("ref", "pkg/src/dup.ts#Job.run", "");
            c.check("ref", "pkg/src/dup.tsx#Job.run", "");
        },
    );
}

#[test]
fn emitted_source_follows_build_config_deltas() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for dir in ["a", "b"] {
        fs::create_dir(root.join(dir)).unwrap();
        fs::write(
            root.join(dir).join("index.ts"),
            "export const start = () => {};",
        )
        .unwrap();
    }
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.ts")), "// empty\n").unwrap();
    }
    fs::write(
        root.join("package.json"),
        r#"{"name":"app","exports":"./types/index.d.ts"}"#,
    )
    .unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"declarationDir":"types"}}"#,
    )
    .unwrap();
    fs::write(root.join("use.js"), "import {start} from 'app';\nstart();").unwrap();
    for dir in ["a", "b"] {
        fs::write(
            root.join("tsconfig.build.json"),
            format!(r#"{{"extends":"./tsconfig","compilerOptions":{{"rootDir":"{dir}"}}}}"#),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", &format!("{dir}/index.ts#start")]);
            assert_eq!(hits, "use.js:2\n");
            if dir == "b" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert!(cli(root, z, &["ref", "a/index.ts#start"]).0.is_empty());
                assert_eq!(
                    cli(root, z, &["ref", "a/index.ts#start", "--rev", "HEAD~1"]).0,
                    "use.js:2\n"
                );
            }
        }
    }
}

#[test]
fn imported_values_distinguish_instances_types_and_shadowing() {
    fixture(
        &[
            (
                "lib.ts",
                "export default function App() {}\nexport class Server { run() {} }\nexport const socket = factory();\n",
            ),
            ("barrel.ts", "export {socket as client} from './lib';"),
            (
                "use.js",
                r#"import View, {Server} from './lib';
import {client as s} from './barrel';
register(() => View);
accept(View, Server);
function render() { return View; }
s.io.engine.on('connect', View);
export const instance = new Server();
instance.run();
function hidden({nested: {s}}, [View]) { s.on(); accept(View); }
function local() { s.on(); const s = other; }
function plain(s) { return s; }
try {} catch ({s}) { s.on(); }
s.off();
export let mutable = factory();
const privateValue = factory();
"#,
            ),
            (
                "use.ts",
                r#"import type App from './lib';
import {type Server, socket} from './lib';
accept(App, Server);
function read({socket}: any) { return socket; }
function f(s: Server) { s.run(); }
function g() { return socket; }
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "lib.ts#App",
                "use.js:3\nuse.js:4\nuse.js:5\nuse.js:6\n",
            );
            c.check("ref", "lib.ts#Server", "use.js:4\nuse.js:7\nuse.ts:5\n");
            c.check("ref", "lib.ts#Server.run", "use.js:8\nuse.ts:5\n");
            c.check("def", "lib.ts#socket", "lib.ts:3\n");
            c.check("ref", "lib.ts#socket", "use.js:6\nuse.js:13\nuse.ts:6\n");
            c.check("def", "use.js#instance", "use.js:7\n");
            c.check("def", "use.js#mutable", "");
            c.check("def", "use.js#privateValue", "");
        },
    );
}

#[test]
fn imported_values_follow_barrel_only_deltas() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for name in ["a", "b"] {
        fs::write(
            root.join(format!("{name}.js")),
            "export const socket = io();",
        )
        .unwrap();
    }
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.ts")), "// empty\n").unwrap();
    }
    fs::write(
        root.join("use.ts"),
        "import {client} from './api';\nclient.on();",
    )
    .unwrap();
    for name in ["a", "b"] {
        fs::write(
            root.join("api.ts"),
            format!("export {{socket as client}} from './{name}';"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", &format!("{name}.js#socket")]);
            assert_eq!(hits, "use.ts:2\n");
            if name == "b" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert!(cli(root, z, &["ref", "a.js#socket"]).0.is_empty());
                assert_eq!(
                    cli(root, z, &["ref", "a.js#socket", "--rev", "HEAD~1"]).0,
                    "use.ts:2\n"
                );
            }
        }
    }
}

#[test]
fn cpp_namespaces_headers_and_receivers() {
    fixture(
        &[
            (
                "api.h",
                r#"namespace api {
class Client {
public:
  void send();
  void flush() { this->send(); }
  static void setup() {}
};
}
namespace other { struct Client { void send() {} }; }
"#,
            ),
            (
                "main.cc",
                r#"void api::Client::send() {}
void use(api::Client& c, other::Client* ptr) {
  c.send();
  ptr->send();
  api::Client::setup();
  { other::Client c; c.send(); }
  c.send();
  { auto c = make(); c.send(); }
}
void prototype(api::Client& ptr);
void unrelated() { ptr->send(); }
"#,
            ),
        ],
        |c| {
            c.check("def", "api::Client", "api.h:2\n");
            c.check("def", "api::Client::send", "main.cc:1\n");
            c.check("def", "Client::send", "api.h:9\nmain.cc:1\n");
            c.check(
                "ref",
                "api::Client::send",
                "api.h:5\nmain.cc:3\nmain.cc:7\n",
            );
            c.check("ref", "other::Client::send", "main.cc:4\nmain.cc:6\n");
            c.check("ref", "Client::setup", "main.cc:5\n");
            c.check("def", "Client::flush", "api.h:5\n");
        },
    );
}

#[test]
fn cpp_templates_and_nested_namespaces() {
    fixture(
        &[(
            "api.hpp",
            r#"namespace lib::net {
template<class T> struct Box { void clear(); };
template<class T> void Box<T>::clear() {}
void open() {}
}
void run(lib::net::Box<int> *box) {
    box->clear();
    lib::net::open();
}
"#,
        )],
        |c| {
            c.check("def", "lib::net::Box::clear", "api.hpp:3\n");
            c.check("ref", "Box::clear", "api.hpp:7\n");
            c.check("def", "lib::net::open", "api.hpp:4\n");
            c.check("ref", "lib::net::open", "api.hpp:8\n");
        },
    );
}

#[test]
fn cpp_explicit_type_and_enum_uses() {
    fixture(
        &[
            (
                "types.h",
                "namespace api {\nstruct Request {};\nenum class State { Ok, Error };\n}\n",
            ),
            (
                "use.cpp",
                "void run(api::Request* request) {\n  auto s = api::State::Ok;\n}\n",
            ),
        ],
        |c| {
            c.check("ref", "api::Request", "use.cpp:1\n");
            c.check("def", "api::State::Ok", "types.h:3\n");
            c.check("ref", "State::Ok", "use.cpp:2\n");
        },
    );
}

#[test]
fn cpp_aliases_and_implicit_receivers() {
    fixture(
        &[(
            "test.cc",
            r#"struct Client {
  void run() {}
  void start() { run(); }
};
using Handle = Client*;
void use(Handle c) { c->run(); }
"#,
        )],
        |c| {
            c.check("ref", "Client::run", "test.cc:3\ntest.cc:6\n");
        },
    );
}

#[test]
fn cpp_header_changes_follow_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.cpp")), "// empty\n").unwrap();
    }
    fs::write(
        root.join("use.cpp"),
        "void use(A* a, B* b) {\na->run();\nb->run();\n}",
    )
    .unwrap();
    for (class, line) in [("A", 2), ("B", 3)] {
        fs::write(
            root.join("client.h"),
            format!("class {class} {{ public: void run() {{}} }};"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", &format!("{class}::run")]);
            assert_eq!(hits, format!("use.cpp:{line}\n"));
            if class == "B" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert!(cli(root, z, &["ref", "A::run"]).0.is_empty());
                assert_eq!(
                    cli(root, z, &["ref", "A::run", "--rev", "HEAD~1"]).0,
                    "use.cpp:2\n"
                );
            }
        }
    }
}

#[test]
fn cpp_header_fields_chains_and_shadowing() {
    fixture(
        &[
            (
                "types.h",
                r#"class Job { public: void run() {} };
class Other { public: void run() {} };
typedef Job* Ptr;
using Handle = Ptr;
#ifdef __cplusplus
#define JOB_PTR Job *
#else
#define JOB_PTR void *
#endif
struct Worker {
    void start();
    void again() { start(); task->run(); }
    Handle task;
};
"#,
            ),
            (
                "use.cc",
                r#"void Worker::start() {
 task->run();
 this->task->run();
 { Other task; task.run(); }
 { auto task = unknown(); task.run(); }
}
void f(JOB_PTR j, Handle h, Ptr p) {
 j->run();
 h->run();
 p->run();
}
"#,
            ),
        ],
        |c| {
            c.check("ref", "Worker::start", "types.h:12\n");
            c.check(
                "ref",
                "Job::run",
                "types.h:12\nuse.cc:2\nuse.cc:3\nuse.cc:8\nuse.cc:9\nuse.cc:10\n",
            );
            c.check("ref", "Other::run", "use.cc:4\n");
        },
    );
}

#[test]
fn cpp_alias_conflicts_cycles_and_block_scope() {
    fixture(
        &[
            (
                "types.hpp",
                "struct A { void run() {} };\nstruct B { void run() {} };\n",
            ),
            ("one.h", "using Handle = A*;\nusing Cycle = Loop;\n"),
            ("two.h", "using Handle = B*;\nusing Loop = Cycle;\n"),
            (
                "use.cc",
                r#"void ambiguous(Handle h) { h->run(); }
void local() {
  using Local = A*;
  Local a;
  a->run();
  { typedef B* Local; Local b; b->run(); }
  a->run();
}
void cycle(Cycle c) { c.run(); }
"#,
            ),
        ],
        |c| {
            c.check("ref", "A::run", "use.cc:5\nuse.cc:7\n");
            c.check("ref", "B::run", "use.cc:6\n");
            c.check("ref", "Loop::run", "");
        },
    );
}

#[test]
fn cpp_header_alias_and_field_types_follow_deltas_and_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.cpp")), "// empty\n").unwrap();
    }
    fs::write(
        root.join("types.hpp"),
        "struct A { void run() {} };\nstruct B { void run() {} };",
    )
    .unwrap();
    fs::write(
        root.join("use.cc"),
        "void Holder::call() { field.run(); }\nvoid invoke(Handle h) { h->run(); }",
    )
    .unwrap();
    for ty in ["A", "B"] {
        fs::write(
            root.join("holder.h"),
            format!("typedef {ty} *Handle;\nclass Holder {{ {ty} field; void call(); }};"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", &format!("{ty}::run")]);
            assert_eq!(hits, "use.cc:1\nuse.cc:2\n");
            if ty == "B" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert!(cli(root, z, &["ref", "A::run"]).0.is_empty());
                cli(root, z, &["cache", "gc", "--keep", "2"]);
                assert_eq!(
                    cli(root, z, &["ref", "A::run", "--rev", "HEAD~1"]).0,
                    "use.cc:1\nuse.cc:2\n"
                );
                assert!(
                    cli(root, z, &["ref", "B::run", "--rev", "HEAD~1"])
                        .0
                        .is_empty()
                );
            }
        }
    }
}

#[test]
fn cpp_packed_symbols_keep_prefixes_and_line_numbers() {
    let prefix = "shared".repeat(24);
    let first = format!("{prefix}One");
    let second = format!("{prefix}Two");
    let mut source =
        format!("namespace a {{ void {first}() {{}} }}\nnamespace b {{ void {second}() {{}} }}\n");
    for i in 0..130 {
        source.push_str(&format!("void example{i}() {{}}\n"));
    }
    source.push_str(&format!(
        "void use() {{ a::{first}(); b::{second}(); }}\nvoid again() {{ a::{first}(); }}\n"
    ));
    fixture(&[("names.cc", &source)], |c| {
        c.check("def", &first, "names.cc:1\n");
        c.check("def", &second, "names.cc:2\n");
        c.check("ref", &first, "names.cc:133\nnames.cc:134\n");
        c.check(
            "ref",
            &format!("a::{first}"),
            "names.cc:133\nnames.cc:134\n",
        );
        c.check("ref", &second, "names.cc:133\n");
        c.check("def", "example12", "names.cc:15\n");
        c.check("def", "example120", "names.cc:123\n");
    });
}

#[test]
fn cpp_nearest_namespace_and_explicit_global() {
    fixture(
        &[
            (
                "types.h",
                r#"struct Job { void run() {} };
namespace api {
struct Job { static void run() {} };
namespace inner { struct Job { void run() {} }; }
}
"#,
            ),
            (
                "use.cc",
                r#"#include "types.h"
namespace api {
namespace nested {
void use(Job& j, ::Job& g) {
  j.run();
  g.run();
  Job::run();
}
}
namespace inner { void f(Job& j) { j.run(); } }
}
void test(api::Job& j) { j.run(); }
"#,
            ),
        ],
        |c| {
            c.check("ref", "api::Job::run", "use.cc:5\nuse.cc:7\nuse.cc:12\n");
            c.check("ref", "api::inner::Job::run", "use.cc:10\n");
            c.check(
                "ref",
                "Job::run",
                "use.cc:5\nuse.cc:6\nuse.cc:7\nuse.cc:10\nuse.cc:12\n",
            );
        },
    );
}

#[test]
fn cpp_free_calls_do_not_leak_to_unrelated_methods() {
    fixture(
        &[
            (
                "types.h",
                r#"namespace one { struct Job { void run(); void stop(); }; }
namespace two { struct Job { void stop(); }; }
"#,
            ),
            (
                "test.cc",
                r#"#include "types.h"
namespace one {
void run() {}
void Job::run() {}
void Job::stop() { run(); }
}
namespace two {
void run() {}
void Job::stop() { run(); }
}
"#,
            ),
        ],
        |c| {
            c.check("ref", "Job::run", "test.cc:5\n");
            c.check("ref", "one::Job::run", "test.cc:5\n");
            c.check("ref", "one::run", "");
            c.check("ref", "two::run", "test.cc:9\n");
        },
    );
}

#[test]
fn cpp_include_paths_are_relative_to_each_copy() {
    let use_handle = "#include \"../handle.h\"\nvoid f(Handle h) { h->run(); }";
    fixture(
        &[
            ("a/handle.h", "using Handle = A*;"),
            ("b/handle.h", "using Handle = B*;"),
            (
                "types.hpp",
                "struct A { void run() {} }; struct B { void run() {} };",
            ),
            ("a/src/use.cc", use_handle),
            ("b/src/use.cc", use_handle),
            (
                "both.cc",
                "#include \"a/handle.h\"\n#include \"b/handle.h\"\nvoid f(Handle h){ h->run(); }",
            ),
        ],
        |c| {
            c.check("ref", "A::run", "a/src/use.cc:2\n");
            c.check("ref", "B::run", "b/src/use.cc:2\n");
        },
    );
}

#[test]
fn cpp_quoted_alias_follows_header_moves_and_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.cpp")), "// empty\n").unwrap();
    }
    fs::write(root.join("types.hpp"), "struct A { void run() {} };").unwrap();
    fs::write(root.join("handle.h"), "using Handle = A*;").unwrap();
    fs::write(
        root.join("use.cc"),
        "#include \"handle.h\"\nvoid f(Handle h) { h->run(); }",
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        assert_eq!(cli(root, z, &["ref", "A::run"]).0, "use.cc:2\n");
    }
    fs::rename(root.join("handle.h"), root.join("moved.h")).unwrap();
    commit(root);
    for z in [false, true] {
        let (hits, log) = cli(root, z, &["ref", "A::run"]);
        assert!(hits.is_empty(), "{hits}");
        assert!(log.contains("parsed=0 kind=delta"), "{log}");
        cli(root, z, &["cache", "gc", "--keep", "2"]);
        assert_eq!(
            cli(root, z, &["ref", "A::run", "--rev", "HEAD~1"]).0,
            "use.cc:2\n"
        );
    }
}

#[test]
fn cpp_prototype_and_local_shadow_free_function() {
    fixture(
        &[
            (
                "job.hpp",
                "namespace example { struct Job { void run(); void stop(); }; }",
            ),
            (
                "job.cc",
                r#"#include "job.hpp"
namespace example {
void run() {}
void Job::stop() { run(); }
void f(Callback run) { run(); }
void g() { run();
run(); }
}"#,
            ),
        ],
        |c| {
            c.check("ref", "example::run", "job.cc:6\njob.cc:7\n");
            c.check("ref", "example::Job::run", "");
        },
    );
}

#[test]
fn cpp_auto_and_standard_smart_pointers() {
    fixture(
        &[(
            "use.cc",
            r#"namespace api {
struct Job { void run() {} void reset() {} };
void f(std::unique_ptr<Job>& a, std::shared_ptr<Job> b) {
  auto j = Job{};
  j.run();
  a->run();
  b->run();
  a.reset();
  auto p = std::make_shared<Job>();
  p->run();
  { auto j = unknown(); j.run(); }
}
}"#,
        )],
        |c| {
            c.check(
                "ref",
                "api::Job::run",
                "use.cc:5\nuse.cc:6\nuse.cc:7\nuse.cc:10\n",
            );
            c.check("ref", "api::Job::reset", "");
        },
    );
}

#[test]
fn cpp_return_and_base_follow_header_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.cpp")), "// empty\n").unwrap();
    }
    fs::write(
        root.join("use.cc"),
        r#"#include "types.hpp"
namespace api {
void f(Child& c) {
  make().run();
  auto j = make();
  j.run();
  c.run();
}
void Child::work() { run(); }
}
void g(api::Child& c) { c.run(); }
"#,
    )
    .unwrap();
    let all = "use.cc:4\nuse.cc:6\nuse.cc:7\nuse.cc:9\nuse.cc:11\n";
    let factory = "use.cc:4\nuse.cc:6\n";
    let inherited = "use.cc:7\nuse.cc:9\nuse.cc:11\n";
    for (ret, base, a, b) in [
        ("A", "A", all, ""),
        ("B", "A", inherited, factory),
        ("B", "B", "", all),
    ] {
        fs::write(
            root.join("types.hpp"),
            format!(
                r#"namespace api {{
struct A {{ void run() {{}} }};
struct B {{ void run() {{}} }};
{ret} make();
struct Child : public {base} {{ void work(); }};
}}"#
            ),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", "api::A::run"]);
            assert_eq!(hits, a);
            assert_eq!(cli(root, z, &["ref", "api::B::run"]).0, b);
            assert_eq!(cli(root, z, &["ref", "B::run"]).0, b);
            if ret == "B" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
            }
            if base == "B" {
                cli(root, z, &["cache", "gc", "--keep", "3"]);
                assert_eq!(
                    cli(root, z, &["ref", "api::A::run", "--rev", "HEAD~1"]).0,
                    inherited
                );
                assert_eq!(
                    cli(root, z, &["ref", "api::A::run", "--rev", "HEAD~2"]).0,
                    all
                );
            }
        }
    }
}

#[test]
fn cpp_ambiguous_returns_and_hidden_base_members() {
    fixture(
        &[(
            "use.cc",
            r#"struct A { void run() {} };
struct B { void run() {} };
struct Child : A { void run(); };
struct Multiple : A, B {};
A make(int);
B make(double);
void f(Child& c, Multiple& m) {
  make(1).run();
  c.run();
  m.run();
}
"#,
        )],
        |c| c.check("ref", "A::run", ""),
    );
}

#[test]
fn cpp_factory_method_and_pointer_results() {
    fixture(
        &[
            (
                "job.hpp",
                r#"namespace api {
struct Job { void run() {} };
struct Factory { Job& get(); };
Job* create();
}"#,
            ),
            (
                "use.cc",
                r#"#include "job.hpp"
void f(api::Factory& factory) {
  factory.get().run();
  api::create()->run();
  std::make_unique<api::Job>()->run();
}"#,
            ),
        ],
        |c| c.check("ref", "api::Job::run", "use.cc:3\nuse.cc:4\nuse.cc:5\n"),
    );
}

#[test]
fn cpp_grouped_fields_distinguish_owners_and_repeated_calls() {
    fixture(
        &[
            (
                "types.hpp",
                r#"namespace example {
struct A { void run() {} };
struct B { void run() {} };
struct FirstHolder { example::A item; example::B other; void f(); };
struct SecondHolder { example::B item; void f(); };
}"#,
            ),
            (
                "use.cc",
                r#"#include "types.hpp"
namespace example {
void FirstHolder::f() {
  item.run();
  other.run();
  this->item.run();
  A local;
  local.run();
}
void SecondHolder::f() { item.run(); }
}"#,
            ),
        ],
        |c| {
            c.check("ref", "example::A::run", "use.cc:4\nuse.cc:6\nuse.cc:8\n");
            c.check("ref", "example::B::run", "use.cc:5\nuse.cc:10\n");
        },
    );
}

#[test]
fn cpp_include_prefixes_can_split_utf8_and_exceed_one_byte() {
    let dir = "long/".repeat(55);
    let first = format!("{dir}あ.hpp");
    let second = format!("{dir}い.hpp");
    let source = format!(
        "#include \"{second}\"\n#include \"{first}\"\n#include \"{first}\"\n#include \"a/あ.hpp\"\n#include \"a/い.hpp\"\nvoid f(Handle h, Other x) {{ h->run(); x->run(); }}"
    );
    fixture(
        &[
            (&first, "using Handle = A*;"),
            (&second, "using Other = B*;"),
            (
                "types.hpp",
                "struct A { void run() {} }; struct B { void run() {} };",
            ),
            ("use.cc", &source),
        ],
        |c| {
            c.check("ref", "A::run", "use.cc:6\n");
            c.check("ref", "B::run", "use.cc:6\n");
        },
    );
}

#[test]
fn cpp_relative_field_type_in_qualified_search() {
    fixture(
        &[
            (
                "types.hpp",
                "namespace example { struct A { void run() {} }; struct Holder { A item; void f(); }; }",
            ),
            (
                "use.cc",
                "namespace example { void Holder::f(){ item.run(); } }",
            ),
        ],
        |c| {
            c.check("ref", "A::run", "use.cc:1\n");
            c.check("ref", "example::A::run", "use.cc:1\n");
        },
    );
}

#[test]
fn cpp_field_type_respects_global_and_nearest_namespace() {
    fixture(
        &[
            (
                "types.hpp",
                r#"struct Job { void run() {} };
namespace api {
struct Job { void run() {} };
namespace nested {
struct Holder { Job local; ::Job global; void f(); };
}
}
namespace other { struct Job { void run() {} }; }
"#,
            ),
            (
                "use.cc",
                r#"void api::nested::Holder::f() {
  local.run();
  global.run();
}"#,
            ),
        ],
        |c| {
            c.check("ref", "api::Job::run", "use.cc:2\n");
            c.check("ref", "other::Job::run", "");
            c.check("ref", "Job::run", "use.cc:2\nuse.cc:3\n");
        },
    );
}

#[test]
fn cpp_smart_fields_require_arrow_and_follow_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.cpp")), "// empty\n").unwrap();
    }
    fs::write(
        root.join("use.cc"),
        r#"#include "holder.hpp"
void api::Holder::call() {
  ptr->run();
  this->shared->run();
  ptr.reset();
  shared.reset();
  raw->run();
  ptr->reset();
  { api::Other* ptr; ptr->run(); }
}"#,
    )
    .unwrap();
    for (ty, old) in [("A", "B"), ("B", "A")] {
        fs::write(
            root.join("holder.hpp"),
            format!(
                r#"namespace api {{
struct A {{ void run() {{}} void reset() {{}} }};
struct B {{ void run() {{}} void reset() {{}} }};
struct Other {{ void run() {{}} }};
struct Holder {{
    std::unique_ptr<{ty}> ptr;
    std::shared_ptr<{ty}> shared;
    {ty}* raw;
    void call();
}};
}}"#
            ),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let expected = "use.cc:3\nuse.cc:4\nuse.cc:7\n";
            let (hits, log) = cli(root, z, &["ref", &format!("api::{ty}::run")]);
            assert_eq!(hits, expected);
            assert_eq!(cli(root, z, &["ref", &format!("{ty}::run")]).0, expected);
            assert_eq!(cli(root, z, &["ref", &format!("api::{old}::run")]).0, "");
            assert_eq!(
                cli(root, z, &["ref", &format!("api::{ty}::reset")]).0,
                "use.cc:8\n"
            );
            assert_eq!(cli(root, z, &["ref", "api::Other::run"]).0, "use.cc:9\n");
            if ty == "B" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                cli(root, z, &["cache", "gc", "--keep", "2"]);
                assert_eq!(
                    cli(root, z, &["ref", "api::A::run", "--rev", "HEAD~1"]).0,
                    expected
                );
            }
        }
    }
}

#[test]
fn cpp_guarded_fields_use_declaring_namespace() {
    fixture(
        &[(
            "use.cc",
            r#"namespace api {
struct Job { void run() {} };
struct Holder {
  Job item ABSL_GUARDED_BY(mu);
  void f() { item.run(); }
};
}"#,
        )],
        |c| c.check("ref", "api::Job::run", "use.cc:5\n"),
    );
}

#[test]
fn cpp_annotated_method_does_not_hide_smart_field() {
    fixture(
        &[(
            "use.cc",
            r#"namespace api {
struct Job { void run() {} };
struct Holder {
  ABSL_MUST_USE_RESULT Common::Handle
  add(int n) override { return callback(n); }
  std::unique_ptr<Job> job;
};
void Holder::f() { job->run(); }
}"#,
        )],
        |c| c.check("ref", "api::Job::run", "use.cc:8\n"),
    );
}

#[test]
fn cpp_multiline_struct_header_and_c_callbacks() {
    fixture(
        &[
            ("worker.h", "struct Worker {\n void run() {}\n};"),
            (
                "callbacks.h",
                "/* struct Fake { void run() {} }; */\nstruct Ops {\n void (*run)(int);\n};\n#ifdef __cplusplus\nextern \"C\" {\n#endif\nvoid invoke(void);\n#ifdef __cplusplus\n}\n#endif",
            ),
        ],
        |c| {
            c.check("def", "Worker::run", "worker.h:2\n");
            c.check("def", "Ops::run", "");
            c.check("def", "Fake::run", "");
        },
    );
}

#[test]
fn cpp_limit_diagnostics_are_opt_in() {
    let mut src = String::from("struct Root { void run() {} };\n");
    for i in 0..256 {
        src.push_str(&format!("using Alias{i} = Root;\n"));
    }
    src.push_str("using D0 = Root;\nstruct C1 : Root {};\n");
    for i in 2..=16 {
        src.push_str(&format!("struct C{i} : C{} {{}};\n", i - 1));
    }
    src.push_str("struct X : Y {}; struct Y : X {};\nvoid f(C15 a,C16 b,X x){ a.run();\nb.run();\nx.run(); }");
    fixture(&[("limits.hpp", &src)], |c| {
        let (out, log) = cli(c.root, c.compressed, &["ref", "Root::run"]);
        assert!(!log.contains("cpp_alias_skipped"));
        let (hits, log) = cli(
            c.root,
            c.compressed,
            &["ref", "Root::run", "--cpp-diagnostics"],
        );
        assert_eq!(hits, out);
        assert_eq!(hits.lines().count(), 1);
        for key in [
            "cpp_alias_skipped=1",
            "cpp_base_cutoffs=1",
            "cpp_base_cycles=1",
        ] {
            assert!(log.contains(key), "{log}");
        }
    });
}

#[test]
fn cpp_two_step_and_smart_returns_follow_declaration_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.cc")), "// empty").unwrap();
    }
    fs::write(
        root.join("use.cc"),
        r#"#include "types.hpp"
void f(api::Factory& factory) {
  factory.get().child().run();
  api::make().child().run();
  factory.smart()->run();
  factory.smart().reset();
  factory.get().shared()->run();
  factory.ptr()->child().run();
  auto p = factory.smart();
  p->run();
  p.reset();
  factory.get().again().child().run();
  factory.get().ambiguous(1).run();
}"#,
    )
    .unwrap();
    for (ty, other) in [("A", "B"), ("B", "A")] {
        fs::write(
            root.join("types.hpp"),
            format!(
                r#"namespace api {{
struct A {{ void run() {{}} void reset() {{}} }};
struct B {{ void run() {{}} void reset() {{}} }};
struct Node {{
  {ty} child();
  std::shared_ptr<{ty}> shared();
  Node again();
  A ambiguous(int);
  B ambiguous(double);
}};
Node make();
struct Factory {{
  Node get();
  std::unique_ptr<{ty}> smart();
  std::shared_ptr<Node> ptr();
}};
}}"#
            ),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let expected = "use.cc:3\nuse.cc:4\nuse.cc:5\nuse.cc:7\nuse.cc:8\nuse.cc:10\n";
            let (hits, log) = cli(root, z, &["ref", &format!("api::{ty}::run")]);
            assert_eq!(hits, expected);
            assert_eq!(cli(root, z, &["ref", &format!("api::{other}::run")]).0, "");
            assert_eq!(cli(root, z, &["ref", &format!("api::{ty}::reset")]).0, "");
            if ty == "B" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                cli(root, z, &["cache", "gc", "--keep", "2"]);
                assert_eq!(
                    cli(root, z, &["ref", "api::A::run", "--rev", "HEAD~1"]).0,
                    expected
                );
            }
        }
    }
}

#[test]
fn cpp_two_hop_includes_prefer_local_and_direct_paths() {
    fixture(
        &[
            (
                "types.hpp",
                "struct A { void run() {} }; struct B { void run() {} };",
            ),
            ("a/alias.h", "using Handle = A*;"),
            ("b/alias.h", "using Handle = B*;"),
            ("a/mid.h", "#include \"alias.h\"\n#include \"mid.h\""),
            ("b/mid.h", "#include \"alias.h\"\n#include \"mid.h\""),
            (
                "a/use.cc",
                "#include \"mid.h\"\nvoid f(Handle h){ h->run(); }",
            ),
            (
                "b/use.cc",
                "#include \"mid.h\"\nvoid f(Handle h){ h->run(); }",
            ),
            (
                "amb.cc",
                "#include \"a/mid.h\"\n#include \"b/mid.h\"\nvoid f(Handle h){ h->run(); }",
            ),
            (
                "direct.cc",
                "#include \"a/alias.h\"\n#include \"b/mid.h\"\nvoid f(Handle h){ h->run(); }",
            ),
            ("mid.h", "#include \"b/alias.h\""),
            (
                "src/root.cc",
                "#include \"a/mid.h\"\nvoid f(Handle h){ h->run(); }",
            ),
            ("src/skip.h", "#include \"../a/mid.h\""),
            (
                "src/deep.cc",
                "#include \"skip.h\"\nvoid f(Handle h){ h->run(); }",
            ),
        ],
        |c| {
            c.check("ref", "A::run", "a/use.cc:2\ndirect.cc:3\n");
            c.check("ref", "B::run", "b/use.cc:2\n");
            assert_eq!(
                cli(
                    c.root,
                    c.compressed,
                    &["ref", "A::run", "--cpp-include-root"]
                )
                .0,
                "a/use.cc:2\ndirect.cc:3\nsrc/root.cc:2\n"
            );
            assert_eq!(
                cli(
                    c.root,
                    c.compressed,
                    &["ref", "B::run", "--cpp-include-root"]
                )
                .0,
                "b/use.cc:2\n"
            );
        },
    );
}

#[test]
fn cpp_indirect_header_move_follows_revision_and_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.cc")), "// empty").unwrap();
    }
    fs::write(root.join("types.hpp"), "struct Job { void run() {} };").unwrap();
    fs::write(root.join("alias.h"), "using Handle = Job*;").unwrap();
    fs::write(root.join("mid.h"), "#include \"alias.h\"").unwrap();
    fs::write(
        root.join("use.cc"),
        "#include \"mid.h\"\nvoid f(Handle h){ h->run(); }",
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        assert_eq!(cli(root, z, &["ref", "Job::run"]).0, "use.cc:2\n");
    }
    fs::rename(root.join("mid.h"), root.join("other.h")).unwrap();
    commit(root);
    for z in [false, true] {
        let (hits, log) = cli(root, z, &["ref", "Job::run"]);
        assert_eq!(hits, "");
        assert!(log.contains("parsed=0 kind=delta"), "{log}");
        cli(root, z, &["cache", "gc", "--keep", "2"]);
        assert_eq!(
            cli(root, z, &["ref", "Job::run", "--rev", "HEAD~1"]).0,
            "use.cc:2\n"
        );
    }
}

#[test]
fn cpp_include_budget_never_chooses_a_partial_match() {
    let mut source = String::from("#include \"alias.h\"\n");
    for i in 0..255 {
        source.push_str(&format!("#include \"missing{i}.h\"\n"));
    }
    let caller = "void use(Handle h){ h->run(); }";
    let exact = format!("{source}{caller}");
    let over = format!("{source}#include \"extra.h\"\n{caller}");
    fixture(
        &[
            ("alias.h", "using Handle = Job*;"),
            ("types.hpp", "struct Job {void run() {}};"),
            ("exact.cc", &exact),
            ("over.cc", &over),
        ],
        |c| {
            let (hits, log) = cli(
                c.root,
                c.compressed,
                &["ref", "Job::run", "--cpp-diagnostics"],
            );
            assert_eq!(hits, "exact.cc:257\n");
            assert!(log.contains("cpp_include_cutoffs=1"), "{log}");
        },
    );
}

#[test]
fn cpp_chain_resolves_relative_to_each_return_declaration() {
    fixture(
        &[(
            "types.hpp",
            r#"namespace lib {
struct Item { void use() {} };
struct Producer { Item build(); };
}
namespace api { lib::Producer make(); }
namespace caller {
struct Item { void use() {} };
void run() { api::make().build().use(); }
}"#,
        )],
        |c| {
            c.check("ref", "lib::Item::use", "types.hpp:8\n");
            c.check("ref", "caller::Item::use", "");
        },
    );
}

#[test]
fn cpp_frequent_member_prefetch_respects_scopes_and_history() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..30 {
        fs::write(root.join(format!("f{i}.cc")), "// empty").unwrap();
    }
    let mut calls = String::from("#include \"types.hpp\"\n");
    let mut types =
        String::from("namespace api { struct A { void size() {} }; struct B { void size() {} };\n");
    for i in 0..32 {
        types.push_str(&format!("struct Item{i} : A {{}}; Item{i} make{i}();\n"));
        calls.push_str(&format!(
            "void f{i}(api::Item{i} v) {{ v.size(); api::make{i}().size(); }}\n"
        ));
    }
    types.push('}');
    fs::write(root.join("call.cc"), calls).unwrap();
    let expected = (2..=33)
        .map(|i| format!("call.cc:{i}\n"))
        .collect::<String>();
    for (current, other) in [("A", "B"), ("B", "A")] {
        fs::write(
            root.join("types.hpp"),
            types.replace(": A", &format!(": {current}")),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (out, log) = cli(
                root,
                z,
                &["ref", &format!("api::{current}::size"), "--cpp-diagnostics"],
            );
            assert_eq!(out, expected);
            assert!(log.contains("cpp_candidate_sites=64 "), "{log}");
            assert_eq!(cli(root, z, &["ref", &format!("api::{other}::size")]).0, "");
            if current == "B" {
                cli(root, z, &["cache", "gc", "--keep", "2"]);
                assert_eq!(
                    cli(root, z, &["ref", "api::A::size", "--rev", "HEAD~1"]).0,
                    expected
                );
            }
        }
    }
}

#[test]
fn go_import_batches_keep_package_and_embedding_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("go.mod"), "module example.org/batch\n").unwrap();
    fs::create_dir(root.join("base")).unwrap();
    fs::write(
        root.join("base/base.go"),
        "package base\ntype Base struct{}\nfunc (Base) Run() {}\n",
    )
    .unwrap();
    for n in 0..16 {
        let dir = root.join(format!("lib{n:02}"));
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("lib.go"),
            r#"package lib
import b "example.org/batch/base"
type Child struct { b.Base }
func Start() {}
"#,
        )
        .unwrap();
        fs::write(
            root.join(format!("call{n:02}.go")),
            format!(
                r#"package app
import x "example.org/batch/lib{n:02}"
func use{n}(v x.Child) {{
    x.Start()
    v.Run()
}}
"#
            ),
        )
        .unwrap();
    }
    commit(root);
    let expected = |line| {
        (0..16)
            .map(|n| format!("call{n:02}.go:{line}\n"))
            .collect::<String>()
    };
    for z in [false, true] {
        assert_eq!(cli(root, z, &["ref", "lib.Start"]).0, expected(4));
        assert_eq!(
            cli(root, z, &["ref", "example.org/batch/lib02.Start"]).0,
            "call02.go:4\n"
        );
        assert_eq!(cli(root, z, &["ref", "base.Base.Run"]).0, expected(5));
    }
    fs::write(
        root.join("lib02/lib.go"),
        "package lib\ntype Child struct{}\nfunc (Child) Run() {}\nfunc Start() {}\n",
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        let (hits, log) = cli(root, z, &["ref", "base.Base.Run"]);
        assert!(log.contains("kind=delta"), "{log}");
        assert_eq!(hits, expected(5).replace("call02.go:5\n", ""));
        cli(root, z, &["cache", "gc", "--keep", "2"]);
        assert_eq!(
            cli(root, z, &["ref", "base.Base.Run", "--rev", "HEAD~1"]).0,
            expected(5)
        );
    }
}

#[test]
fn rust_trait_methods_require_unique_local_owners_and_prefer_inherent() {
    fixture(
        &[(
            "lib.rs",
            r#"trait A { fn run(&self); }
trait B { fn run(&self); }
impl A for Job { fn run(&self) {} }
struct Job;
impl Job { fn run(&self) {} }
struct Both;
impl A for Both { fn run(&self) {} }
impl B for Both { fn run(&self) {} }
impl A for String { fn run(&self) {} }
struct Boxed<T>(T);
impl<T> A for Boxed<T> { fn run(&self) {} }
fn check(b: Boxed<i32>) { b.run(); }
"#,
        )],
        |c| {
            c.check("def", "Job::run", "lib.rs:5\n");
            c.check("def", "Both::run", "");
            c.check("def", "String::run", "");
            c.check("def", "Boxed::run", "lib.rs:11\n");
            c.check("ref", "Boxed::run", "lib.rs:12\n");
        },
    );
}

#[test]
fn rust_local_extension_trait_on_imported_type() {
    fixture(
        &[(
            "lib.rs",
            r#"use ui::App as Context;
trait Theme { fn theme(&self); fn create(); }
impl Theme for Context {
    fn theme(&self) {}
    fn create() {}
}
fn show(cx: &Context) { cx.theme(); }
"#,
        )],
        |c| {
            c.check("def", "App::theme", "lib.rs:4\n");
            c.check("ref", "App::theme", "lib.rs:7\n");
            c.check("def", "App::create", "");
        },
    );
}

#[test]
fn rust_identity_factories_across_packages_and_module_exports() {
    fixture(
        &[
            (
                "ui-kit/src/widget.rs",
                r#"pub struct Widget;
impl Widget {
    pub fn build() -> Self { Self }
    pub fn other() -> Other { todo!() }
    pub fn draw(&self) {}
}
"#,
            ),
            (
                "client/src/main.rs",
                r#"use ui_kit::Widget as Item;
fn show() {
    Item::build().draw();
    Item::other().draw();
    unrelated::Widget::build().draw();
    crate::Widget::build().draw();
}
"#,
            ),
            (
                "ui-kit/src/client.rs",
                "fn show(){ crate::Widget::build().draw(); }",
            ),
            (
                "net/src/core/probe/probe.rs",
                "struct Hook; impl Hook { fn from() -> Hook { Hook } fn apply(self) {} }",
            ),
            (
                "net/src/client.rs",
                "fn f(){ crate::core::probe::Hook::from().apply(); }",
            ),
        ],
        |c| {
            c.check(
                "ref",
                "Widget::draw",
                "client/src/main.rs:3\nui-kit/src/client.rs:1\n",
            );
            c.check("ref", "crate::Widget::draw", "");
            c.check("ref", "Hook::apply", "net/src/client.rs:1\n");
        },
    );
}

#[test]
fn rust_identity_factory_fallback_rejects_conflicts_and_unrelated_paths() {
    fixture(
        &[
            (
                "src/models/item.rs",
                "struct Job; impl Job { fn init() -> Self { Job } fn run(&self) {} }",
            ),
            (
                "src/client.rs",
                "fn f(){ crate::models::Job::init().run(); }",
            ),
            (
                "other/src/client.rs",
                "fn f(){ crate::models::Job::init().run(); }",
            ),
            (
                "one/src/lib.rs",
                "struct Boxed; impl Boxed { fn make() -> Self { Self } fn run(self) {} }",
            ),
            (
                "two/src/lib.rs",
                "struct Boxed; impl Boxed { fn make() -> Other { todo!() } }",
            ),
            (
                "client/src/main.rs",
                "fn main(){ one::Boxed::make().run(); }",
            ),
        ],
        |c| {
            c.check("ref", "Job::run", "src/client.rs:1\n");
            c.check("ref", "Boxed::run", "");
        },
    );
}

#[test]
fn rust_identity_factory_rechecks_unchanged_callers_across_revisions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::create_dir_all(root.join("tools/src")).unwrap();
    fs::write(root.join("main.rs"), "fn f(){ tools::Job::make().run(); }").unwrap();
    for i in 0..24 {
        fs::write(root.join(format!("empty{i}.rs")), "").unwrap();
    }
    for ty in ["Self", "Other"] {
        fs::write(
            root.join("tools/src/job.rs"),
            format!("struct Job; impl Job {{ fn make() -> {ty} {{ todo!() }} fn run(self) {{}} }}"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", "Job::run"]);
            if ty == "Self" {
                assert_eq!(hits, "main.rs:1\n");
            } else {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert!(hits.is_empty());
                assert_eq!(
                    cli(root, z, &["ref", "Job::run", "--rev", "HEAD~1"]).0,
                    "main.rs:1\n"
                );
            }
        }
    }
}

#[test]
fn rust_trait_method_on_unrelated_standard_type() {
    fixture(
        &[
            (
                "model.rs",
                "struct Metadata; impl MetadataExt for Metadata { fn rdev(&self) -> u64 { 0 } }",
            ),
            (
                "client.rs",
                "use std::fs::Metadata;\nfn use_std(m: &Metadata) { m.rdev(); }",
            ),
        ],
        |c| {
            c.check("ref", "Metadata::rdev", "");
            c.check("ref", "rdev", "client.rs:2\n");
        },
    );
}

#[test]
fn rust_conversion_signatures_keep_ambiguous_definitions_separate() {
    fixture(
        &[
            (
                "text.rs",
                r#"struct Text;
impl From<String> for Text { fn from(_: String) -> Self { Text } }
impl From<&str> for Text { fn from(_: &str) -> Self { Text } }
impl Text { fn paint(self) {} }
fn local(){Text::from("a").paint();}
struct Scene;
impl Default for Scene { fn default() -> Self { Scene } }
impl Scene { fn setup(self) {} }
"#,
            ),
            (
                "client.rs",
                "fn f(){\n Text::from(\"x\").paint();\n Scene::default().setup();\n other::Text::from(\"x\").paint();\n}",
            ),
        ],
        |c| {
            c.check("def", "Text::from", "");
            c.check("ref", "Text::paint", "client.rs:2\ntext.rs:5\n");
            c.check("ref", "Scene::setup", "client.rs:3\n");
        },
    );
}

#[test]
fn rust_conversion_does_not_override_an_inherent_return() {
    fixture(
        &[(
            "lib.rs",
            r#"struct A;
struct B;
impl From<u8> for A { fn from(_: u8) -> Self { A } }
impl A { fn from(_: u8) -> B { B } fn run(self) {} }
impl B { fn run(self) {} }
fn f(){ A::from(0).run(); }
"#,
        )],
        |c| {
            c.check("ref", "A::run", "");
            c.check("ref", "B::run", "lib.rs:6\n");
        },
    );
}

#[test]
fn rust_exports_alias_glob_visibility_and_precedence() {
    fixture(
        &[
            (
                "lib.rs",
                "mod imp; mod api; mod client; mod other; pub mod facade { pub use crate::api::*; }",
            ),
            (
                "imp.rs",
                "pub struct Job;\nimpl Job { pub fn run(&self) {} }\npub fn start() {}\nfn hidden() {}\npub fn clash() {}\n",
            ),
            (
                "api.rs",
                "pub use crate::imp::{Job as Task, start as begin};\npub(crate) use super::imp::*;\npub use crate::other::*;\npub fn start() {}",
            ),
            ("other.rs", "pub fn clash() {}"),
            (
                "client.rs",
                "use crate::facade::Task;\nfn f(t: Task) { t.run(); }\nfn g() { crate::api::begin(); }",
            ),
        ],
        |c| {
            c.check("def", "crate::facade::Task::run", "imp.rs:2\n");
            c.check("def", "api::begin", "imp.rs:3\n");
            c.check("def", "crate::facade::hidden", "");
            c.check("def", "crate::facade::clash", "");
            c.check("def", "crate::facade::start", "api.rs:4\n");
            c.check("ref", "crate::imp::Job::run", "client.rs:2\n");
            c.check("ref", "crate::facade::Task::run", "client.rs:2\n");
            c.check("ref", "crate::imp::start", "client.rs:3\n");
        },
    );
}

#[test]
fn rust_glob_exports_bound_cycles_and_depth() {
    fixture(
        &[(
            "lib.rs",
            r#"mod a {pub fn go() {}}
mod b {pub use crate::a::*;}
mod c {pub use crate::b::*; pub use crate::d::*;}
mod d {pub use crate::c::*;}
mod e {pub use crate::d::*;}
mod f {pub use crate::e::*;}
"#,
        )],
        |c| {
            c.check("def", "crate::e::go", "lib.rs:1\n");
            c.check("def", "crate::f::go", "");
            c.check("def", "crate::c::missing", "");
        },
    );
}

#[test]
fn rust_export_only_delta_updates_aliases_without_reparsing_callers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..24 {
        fs::write(root.join(format!("empty{i}.rs")), "").unwrap();
    }
    for module in ["left", "right"] {
        fs::write(
            root.join(format!("{module}.rs")),
            "pub struct Task; impl Task { pub fn run(&self) {} }",
        )
        .unwrap();
    }
    fs::write(
        root.join("client.rs"),
        "use crate::Public; fn f(x: Public){ x.run(); }",
    )
    .unwrap();
    for module in ["left", "right"] {
        fs::write(
            root.join("lib.rs"),
            format!("mod left; mod right; mod client; pub use crate::{module}::Task as Public;"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["def", "Public::run"]);
            assert_eq!(hits, format!("{module}.rs:1\n"));
            assert_eq!(
                cli(root, z, &["ref", &format!("crate::{module}::Task::run")]).0,
                "client.rs:1\n"
            );
            if module == "right" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert_eq!(cli(root, z, &["ref", "crate::left::Task::run"]).0, "");
                assert_eq!(
                    cli(root, z, &["def", "Public::run", "--rev", "HEAD~1"]).0,
                    "left.rs:1\n"
                );
            }
        }
    }
}

#[test]
fn rust_glob_exports_respect_crate_boundaries_and_private_shadows() {
    fixture(
        &[
            (
                "one/lib.rs",
                "mod inner; mod api { pub use super::inner::*; fn private() {} }",
            ),
            ("one/inner.rs", "pub fn ok() {} pub fn private() {}"),
            ("two/lib.rs", "mod inner; fn f(){crate::api::ok();}"),
            ("two/inner.rs", "pub fn ok() {}"),
        ],
        |c| {
            c.check("def", "crate::api::ok", "one/inner.rs:1\n");
            c.check("def", "crate::api::private", "one/lib.rs:1\n");
            c.check("ref", "crate::inner::ok", "");
        },
    );
}

#[test]
fn rust_grouped_export_can_rename_the_public_module() {
    fixture(
        &[
            (
                "lib.rs",
                "pub mod inner; pub use crate::inner::{self as renamed, launch};",
            ),
            ("inner.rs", "pub fn launch() {}"),
            ("main_client.rs", "fn unused() {}"),
        ],
        |c| {
            c.check("def", "crate::renamed::launch", "inner.rs:1\n");
            c.check("def", "crate::launch", "inner.rs:1\n");
        },
    );
}

#[test]
fn rust_conversion_follows_explicit_module_outside_src() {
    fixture(
        &[
            (
                "components/bindings/text.rs",
                "pub struct Text; impl From<String> for Text {fn from(_: String)->Self { Text }} impl Text {pub fn paint(self){}}",
            ),
            (
                "app.rs",
                "use bindings::text::Text; fn f(){ Text::from(String::new()).paint(); }\nfn g(){ unrelated::text::Text::from(String::new()).paint(); }",
            ),
        ],
        |c| c.check("ref", "Text::paint", "app.rs:1\n"),
    );
}

#[test]
fn rust_conversion_only_delta_rechecks_bare_receivers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..24 {
        fs::write(root.join(format!("empty{i}.rs")), "").unwrap();
    }
    fs::write(root.join("caller.rs"), "fn f(){ Text::from(1).paint(); }").unwrap();
    for conversion in [true, false] {
        let source = if conversion {
            "impl From<u8> for Text { fn from(_:u8)->Self { Text } }"
        } else {
            "impl Text { fn from(_:u8)->Other { todo!() } }"
        };
        fs::write(
            root.join("text.rs"),
            format!("struct Text; impl Text {{fn paint(self) {{}}}} {source}"),
        )
        .unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", "Text::paint"]);
            if conversion {
                assert_eq!(hits, "caller.rs:1\n");
            } else {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert_eq!(hits, "");
                assert_eq!(
                    cli(root, z, &["ref", "Text::paint", "--rev", "HEAD~1"]).0,
                    "caller.rs:1\n"
                );
            }
        }
    }
}

#[test]
fn rust_short_queries_isolate_fixture_only_definitions() {
    fixture(
        &[
            ("src/lib.rs", "fn unrelated(){Text::from(1);}"),
            (
                "tests/compile-fail/case.rs",
                "struct Text; impl Text {fn from(_:u8){}}\nfn f(){Text::from(1);}",
            ),
            ("other/fixtures/sample.rs", "fn other(){Text::from(1);}"),
            ("tests/compile-fail/sibling.rs", "fn test(){Text::from(1);}"),
        ],
        |c| {
            c.check("ref", "Text::from", "tests/compile-fail/case.rs:2\n");
            c.check(
                "ref",
                "from",
                "other/fixtures/sample.rs:1\nsrc/lib.rs:1\ntests/compile-fail/case.rs:2\ntests/compile-fail/sibling.rs:1\n",
            );
        },
    );
}

#[test]
fn rust_nested_pattern_projections_preserve_positions_and_scope() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job; impl Job { fn run(&self){} }
struct ErrTy; impl ErrTy { fn run(&self){} }
fn f(pair: (ErrTy,Job), v: Option<(ErrTy,Job)>, result: Result<Job,ErrTy>, x: ErrTy) {
    let (_, first) = pair;
    first.run();
    let (a,(b,_)) = (first,(x,first));
    a.run();
    b.run();
    if let Some((_, x)) = v { x.run(); }
    else { x.run(); }
    x.run();
    match result {
        Ok(x) => x.run(),
        Err(x) => x.run(),
    }
    x.run();
    while let Some((_,ref x)) = v { x.run(); break; }
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "Job::run",
                "lib.rs:5\nlib.rs:7\nlib.rs:9\nlib.rs:13\nlib.rs:17\n",
            );
            c.check(
                "ref",
                "ErrTy::run",
                "lib.rs:8\nlib.rs:10\nlib.rs:11\nlib.rs:14\nlib.rs:16\n",
            );
        },
    );
}

#[test]
fn rust_tuple_return_projection_across_modules() {
    fixture(
        &[
            ("lib.rs", "mod model; mod client;"),
            (
                "model.rs",
                "pub struct Job; impl Job {pub fn run(&self){}} pub fn pair()->(usize,Option<Job>){todo!()}",
            ),
            (
                "client.rs",
                "fn f(){ let (_, value)=crate::model::pair(); if let Some(x)=value { x.run(); }}",
            ),
        ],
        |c| c.check("ref", "crate::model::Job::run", "client.rs:1\n"),
    );
}

#[test]
fn rust_closure_adapters_project_elements_and_shadow_outer_types() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job; impl Job {fn run(&self){}}
struct Other; impl Other {fn run(&self){}}
fn f(v: Vec<(Other, Job)>, job: Other, o: Option<Job>, r: Result<Job,Other>) {
    v.iter().for_each(|(_, job)| job.run());
    o.map(|job| job.run());
    r.map_err(|err| err.run());
    r.and_then(|value| value.run());
    unknown(|job| job.run());
    job.run();
    unknown(|x: &Job| x.run());
    custom.map(|job| job.run());
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "Job::run",
                "lib.rs:4\nlib.rs:5\nlib.rs:7\nlib.rs:10\n",
            );
            c.check("ref", "Other::run", "lib.rs:6\nlib.rs:9\n");
        },
    );
}

#[test]
fn rust_entity_callbacks_distinguish_weak_handles_from_values() {
    fixture(
        &[(
            "lib.rs",
            r#"use gpui::{Context, Entity};
struct Workspace; impl Workspace {fn project(&self){}}
fn f(cx: &mut Context<Workspace>, entity: Entity<Workspace>) {
    cx.spawn_in(window, async move |ws, cx| {
        ws.project();
        ws.update_in(cx, |ws, window, cx| ws.project());
        ws.update(cx, |w, cx| w.project());
    });
    entity.read_with(cx, |ws, cx| ws.project());
    unknown.update(cx, |entity, cx| entity.project());
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "Workspace::project",
                "lib.rs:6\nlib.rs:7\nlib.rs:9\n",
            )
        },
    );
}

#[test]
fn rust_local_callback_signatures_substitute_receiver_types() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job; impl Job {fn run(&self){}}
struct Store<T>(T);
impl<T> Store<T> { fn update(&self, callback: impl FnOnce(&T)) {} }
fn visit(callback: impl FnMut(&Job)) {}
fn f(s: Store<Job>) {
    s.update(|x| x.run());
    visit(|j| j.run());
}
"#,
        )],
        |c| c.check("ref", "Job::run", "lib.rs:6\nlib.rs:7\n"),
    );
}

#[test]
fn rust_constructor_patterns_and_for_bindings_are_branch_local() {
    fixture(
        &[(
            "lib.rs",
            r#"struct A; impl A {fn run(&self){}}
struct B; impl B {fn run(&self){}}
fn f(a: A, b: B, pairs: Vec<(A,B)>) {
    let v = Some(a);
    if let Some(b) = v { b.run(); }
    for (b, _) in pairs { b.run(); }
    b.run();
    for b in unknown { b.run(); }
    let (b, _) = unknown;
    b.run();
}
"#,
        )],
        |c| {
            c.check("ref", "A::run", "lib.rs:5\nlib.rs:6\n");
            c.check("ref", "B::run", "lib.rs:7\n");
        },
    );
}

#[test]
fn rust_weak_handle_callback_and_cloned_handle() {
    fixture(
        &[(
            "lib.rs",
            r#"use gpui::{Entity,WeakEntity};
use ui::prelude::*;
struct Workspace; impl Workspace { fn project(&self) {} }
fn f(cx: &mut Context<Workspace>) {
    cx.spawn_in(window, async move |workspace, cx| {
        workspace.update_in(cx, |workspace, window, cx| {
            let handle = workspace.weak_handle();
            let workspace = handle.clone();
            workspace.update(cx, |workspace, cx| workspace.project());
        });
    });
}
"#,
        )],
        |c| c.check("ref", "Workspace::project", "lib.rs:9\n"),
    );
}

#[test]
fn rust_fixture_filter_rechecks_definition_paths_on_revision_change() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    fs::create_dir(root.join("fixtures")).unwrap();
    fs::write(root.join("caller.rs"), "fn f(v: Data){v.check();}").unwrap();
    fs::write(
        root.join("data.rs"),
        "struct Data; impl Data {fn check(&self){}}",
    )
    .unwrap();
    commit(root);
    for z in [false, true] {
        assert_eq!(cli(root, z, &["ref", "Data::check"]).0, "caller.rs:1\n");
    }
    fs::rename(root.join("data.rs"), root.join("fixtures/data.rs")).unwrap();
    commit(root);
    for z in [false, true] {
        let (hits, log) = cli(root, z, &["ref", "Data::check"]);
        assert!(log.contains("parsed=0"), "{log}");
        assert_eq!(hits, "");
        assert_eq!(
            cli(root, z, &["ref", "Data::check", "--rev", "HEAD~1"]).0,
            "caller.rs:1\n"
        );
    }
}

#[test]
fn rust_unrelated_closures_and_pattern_variants_do_not_guess() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job; impl Job { fn run(&self){} }
struct Entity<T>(T);
enum Option<T>{ Some(T) }
fn f(e: Entity<Job>, v: Option<Job>, job: Job) {
    e.update(cx, |job, cx| job.run());
    if let Some(job) = v { job.run(); }
    job.run();
}
"#,
        )],
        |c| c.check("ref", "Job::run", "lib.rs:7\n"),
    );
}

#[test]
fn rust_async_outputs_require_exactly_one_await() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job;
impl Job {
 fn run(&self) {}
 async fn new()->Self { Job }
 async fn next(&self)->Result<Self,()> { Ok(Job) }
}
async fn build<T>() -> T { todo!() }
fn sync() -> Job { Job }
async fn test() {
 Job::new().run();
 Job::new().await.run();
 let f = build::<Job>();
 f.run();
 f.await.run();
 Job::new().await.next().await?.run();
 sync().await.run();
 Job::new().await.await.run();
}
"#,
        )],
        |c| c.check("ref", "Job::run", "lib.rs:11\nlib.rs:14\nlib.rs:15\n"),
    );
}

#[test]
fn rust_async_signatures_follow_revision_without_caller_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..24 {
        fs::write(root.join(format!("empty{i}.rs")), "").unwrap();
    }
    fs::write(root.join("lib.rs"), "mod jobs; mod client;").unwrap();
    fs::write(
        root.join("client.rs"),
        r#"use crate::jobs::Job;
async fn f(){
 Job::new().run();
 Job::new().await.run();
 let p=crate::jobs::make();
 p?.run();
 p.await?.run();
 p.await.await?.run();
}
"#,
    )
    .unwrap();
    for modifier in ["", "async "] {
        fs::write(root.join("jobs.rs"),format!("pub struct Job; impl Job {{ pub fn run(&self){{}} pub {modifier}fn new()->Self{{Job}} }} pub {modifier}fn make()->Result<Job,()>{{todo!()}}")).unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", "crate::jobs::Job::run"]);
            let sync = "client.rs:3\nclient.rs:6\n";
            if modifier.is_empty() {
                assert_eq!(hits, sync)
            } else {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert_eq!(hits, "client.rs:4\nclient.rs:7\n");
                assert_eq!(cli(root, z, &["ref", "Job::run"]).0, hits);
                assert_eq!(
                    cli(root, z, &["ref", "Job::run", "--rev", "HEAD~1"]).0,
                    sync
                );
            }
        }
    }
}

#[test]
fn rust_aliases_follow_fixed_arguments_and_preserve_the_declaration() {
    fixture(
        &[(
            "lib.rs",
            r#"mod api {
    type Public = Resource;
    fn f(item: Public) {
        item.id();
        Public::id();
        Resource::id();
    }
    type Resource = Counter<0>;
    struct Counter<const N: u8>;
    impl<const N: u8> Counter<N> { fn id() {} }
}
mod unrelated {
    struct Counter;
    impl Counter { fn id() {} }
    fn f() { Counter::id(); }
}
"#,
        )],
        |c| {
            c.check("def", "api::Public", "lib.rs:2\n");
            c.check("def", "Public::id", "lib.rs:10\n");
            c.check("def", "crate::api::Resource::id", "lib.rs:10\n");
            c.check("ref", "api::Counter::id", "lib.rs:4\nlib.rs:5\nlib.rs:6\n");
            c.check("ref", "Public::id", "lib.rs:5\n");
            c.check("ref", "unrelated::Counter::id", "lib.rs:15\n");
        },
    );
}

#[test]
fn rust_generic_aliases_reorder_slots_and_project_awaited_results() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job; impl Job {fn run(&self){}}
struct Other; impl Other {fn run(&self){}}
type Maybe<T> = Option<T>;
type Wrapped<T> = Result<Maybe<T>,Other>;
type Flip<A,B> = Pair<B,A>;
struct Pair<A,B>(A,B);
impl<A,B> Pair<A,B> {fn first(&self) -> &A { &self.0 }}
async fn make<T>() -> Wrapped<T> { todo!() }
async fn f(x: Flip<Other,Job>, y: Maybe<Other>, z: Vec<Maybe<Job>>) {
    x.first().run();
    y.unwrap().run();
    make::<Job>().await?.unwrap().run();
    z[0].unwrap().run();
    make::<Job>().unwrap().run();
}
"#,
        )],
        |c| {
            c.check("ref", "Job::run", "lib.rs:10\nlib.rs:12\nlib.rs:13\n");
            c.check("ref", "Other::run", "lib.rs:11\n");
        },
    );
}

#[test]
fn rust_ambiguous_recursive_aliases_do_not_escape_their_module() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job; impl Job { fn run(&self){} }
struct Other; impl Other { fn run(&self){} }
type A = B;
type B = A;
type Cycle<T> = Cycle<(T,T)>;
type Unknown = Job;
type Unknown = Other;
fn f(a:A, b:Cycle<Job>, c:Unknown) { a.run(); b.run(); c.run(); }
mod inner {
 use super::Other as A;
 fn f(a: A) { a.run(); }
}
"#,
        )],
        |c| {
            c.check("ref", "Job::run", "");
            c.check("ref", "Other::run", "lib.rs:11\n");
            c.check("def", "Unknown::run", "");
        },
    );
}

#[test]
fn rust_generic_aliases_respect_shadowing_and_explicit_arguments() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Job; impl Job {fn run(&self) {}}
type J = Job;
type Result<T> = std::result::Result<T, ()>;
fn make<T>() -> T { todo!() }
fn shadow<J>(job:J) { job.run(); }
fn f(result: Result<J>) {
 result.unwrap().run();
 make::<J>().run();
}
"#,
        )],
        |c| c.check("ref", "Job::run", "lib.rs:7\nlib.rs:8\n"),
    );
}

#[test]
fn rust_async_generic_output_substitutes_before_projection_across_files() {
    fixture(
        &[
            ("lib.rs", "mod model; mod caller;"),
            (
                "model.rs",
                r#"pub struct Job; impl Job { pub fn run(&self) {} }
type Wrapped<T> = Result<T, ()>;
pub async fn make<T>() -> Wrapped<T> { todo!() }
pub struct Container<T>(T);
impl<T> Container<T> { pub async fn take(self) -> T { self.0 } }
"#,
            ),
            (
                "caller.rs",
                r#"use crate::model::{Job, Container};
async fn f(c: Container<Job>) {
 crate::model::make::<Job>().await?.run();
 c.take().run();
 c.take().await.run();
 crate::model::make::<Job>()?.run();
}
"#,
            ),
        ],
        |c| {
            c.check(
                "ref",
                "crate::model::Job::run",
                "caller.rs:3\ncaller.rs:5\n",
            )
        },
    );
}

#[test]
fn rust_alias_impl_remains_visible_to_callers_using_its_declared_name() {
    fixture(
        &[
            (
                "lib.rs",
                r#"pub struct Root<T>(T);
pub struct Dom<T>(T);
pub type DomRoot<T> = Root<Dom<T>>;
impl<T> DomRoot<T> { pub fn from_ref(_: &T) -> Self {todo!()} }
fn local(){ DomRoot::from_ref(&0); }
"#,
            ),
            ("external.rs", "fn external(){ DomRoot::from_ref(&0); }"),
        ],
        |c| {
            c.check("def", "DomRoot::from_ref", "lib.rs:4\n");
            c.check("ref", "DomRoot::from_ref", "external.rs:1\nlib.rs:5\n");
            c.check("ref", "Root::from_ref", "lib.rs:5\n");
        },
    );
}

#[test]
fn rust_aliases_share_nominal_methods_but_keep_distinct_calls() {
    fixture(
        &[(
            "lib.rs",
            r#"struct Counter<const K: usize>;
impl<const K: usize> Counter<K> {fn id(){}}
type A = Counter<0>;
type B = Counter<1>;
fn f() {
 A::id();
 B::id();
 assert_eq!(A::id(), 0);
 stringify!(B::id());
}
"#,
        )],
        |c| {
            c.check("ref", "A::id", "lib.rs:6\nlib.rs:8\n");
            c.check("ref", "B::id", "lib.rs:7\n");
            c.check("ref", "Counter::id", "lib.rs:6\nlib.rs:7\nlib.rs:8\n");
        },
    );
}

#[test]
fn rust_alias_only_edits_retarget_unchanged_awaited_calls() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    for i in 0..24 {
        fs::write(root.join(format!("empty{i}.rs")), "").unwrap();
    }
    fs::write(root.join("lib.rs"), "mod model; mod client;").unwrap();
    fs::write(
        root.join("client.rs"),
        "async fn f(){crate::model::load().await.run();}",
    )
    .unwrap();
    for item in ["First", "Second"] {
        fs::write(root.join("model.rs"),format!("pub struct First; impl First {{ pub fn run(&self) {{}} }}\npub struct Second; impl Second {{ pub fn run(&self) {{}} }}\ntype Current={item};\npub async fn load()->Current {{todo!()}}")).unwrap();
        commit(root);
        for z in [false, true] {
            let (hits, log) = cli(root, z, &["ref", &format!("{item}::run")]);
            assert_eq!(hits, "client.rs:1\n");
            if item == "Second" {
                assert!(log.contains("parsed=1 kind=delta"), "{log}");
                assert_eq!(cli(root, z, &["ref", "First::run"]).0, "");
                assert_eq!(cli(root, z, &["def", "Current::run"]).0, "model.rs:2\n");
                assert_eq!(
                    cli(root, z, &["def", "Current::run", "--rev", "HEAD~1"]).0,
                    "model.rs:1\n"
                );
            }
        }
    }
}

#[test]
fn go_file_alias_templates_and_shadowing() {
    fixture(
        &[(
            "jobs.go",
            r#"package jobs
type Job struct{}
func (Job) Run() {}
func makeJob() Alias { return Job{} }
type Alias = Later
type Later = Job
type Values[K comparable, V any] = map[K][]V
type Different Job
func use(items Values[string, Alias], d Different) {
    items["a"][0].Run()
    makeJob().Run()
    d.Run()
    Alias{}.Run()
}
func shadow[Alias any](x Alias) { x.Run() }
type A = B
type B = A
func cycle(x A) { x.Run() }
func block() {
    {
        type Alias struct{}
        var v Alias
        v.Run()
    }
    var v Alias
    v.Run()
}
type Holder struct { Alias }
func embedded(h Holder) {
    h.Alias.Run()
    h.Job.Run()
}
"#,
        )],
        |c| {
            c.check(
                "ref",
                "jobs.Job.Run",
                "jobs.go:10\njobs.go:11\njobs.go:13\njobs.go:26\njobs.go:30\n",
            );
        },
    );
}
