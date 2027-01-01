use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_cune")
}

fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cune_cli_{}_{}", std::process::id(), tag));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .current_dir(dir)
        .args(args)
        .output()
        .expect("failed to spawn cune")
}

fn assert_ok(out: &Output, ctx: &str) {
    assert!(
        out.status.success(),
        "{ctx}: exit={:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn new_build_cache_run_and_clean() {
    let tmp = fresh_dir("new_build");
    let out = run_in(&tmp, &["new", "demo"]);
    assert_ok(&out, "cune new");
    let proj = tmp.join("demo");
    assert!(proj.join("cune.toml").is_file());
    assert!(proj.join("src/main.cn").is_file());
    assert!(proj.join(".gitignore").is_file());

    // `new` refuses to clobber an existing project's manifest.
    let again = run_in(&tmp, &["new", "demo"]);
    assert!(!again.status.success());

    // First build compiles.
    let b1 = run_in(&proj, &["build"]);
    assert_ok(&b1, "cune build");
    let b1_out = String::from_utf8_lossy(&b1.stdout);
    assert!(b1_out.contains("Compiling demo v0.1.0"), "{b1_out}");
    assert!(proj.join("target/debug/demo").is_file());

    // Second build is cached.
    let b2 = run_in(&proj, &["build"]);
    assert_ok(&b2, "cune build cached");
    let b2_out = String::from_utf8_lossy(&b2.stdout);
    assert!(b2_out.contains("up to date"), "{b2_out}");
    assert!(!b2_out.contains("Compiling"), "{b2_out}");

    // `--force` rebuilds.
    let b3 = run_in(&proj, &["build", "--force", "-q"]);
    assert_ok(&b3, "cune build --force");
    assert!(String::from_utf8_lossy(&b3.stdout).trim().is_empty());

    // `run` executes the template.
    let r = run_in(&proj, &["run", "-q"]);
    assert_ok(&r, "cune run");
    assert_eq!(String::from_utf8_lossy(&r.stdout).trim(), "hello, demo!");

    // Release build goes to target/release and uses release profile.
    let br = run_in(&proj, &["build", "--release"]);
    assert_ok(&br, "cune build --release");
    let br_out = String::from_utf8_lossy(&br.stdout);
    assert!(br_out.contains("release [optimized]"), "{br_out}");
    assert!(proj.join("target/release/demo").is_file());

    // Editing a source file invalidates the cache.
    fs::write(proj.join("src/main.cn"), "fun main() { print(\"v2\"); }\n").unwrap();
    let b4 = run_in(&proj, &["build"]);
    assert_ok(&b4, "cune build after edit");
    assert!(String::from_utf8_lossy(&b4.stdout).contains("Compiling"));
    let r2 = run_in(&proj, &["run", "-q"]);
    assert_ok(&r2, "cune run v2");
    assert_eq!(String::from_utf8_lossy(&r2.stdout).trim(), "v2");

    // `clean` removes target/.
    let c = run_in(&proj, &["clean"]);
    assert_ok(&c, "cune clean");
    assert!(!proj.join("target").exists());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn run_passes_args_and_config_env() {
    let tmp = fresh_dir("run_env");
    let proj = tmp.join("args_app");
    assert_ok(&run_in(&tmp, &["new", "args_app"]), "cune new");
    fs::write(
        proj.join("src/main.cn"),
        r#"fun main() {
    let a = sys.args();
    let mode = sys.env("CUNE_DEMO_MODE") or "unset";
    var joined = "";
    for i in 1..a.len() {
        joined = joined + "[" + a[i] + "]";
    }
    print("args={joined} mode={mode}");
}
"#,
    )
    .unwrap();
    fs::write(
        proj.join("cune.toml"),
        r#"[package]
name = "args_app"
version = "0.2.0"
entry = "src/main.cn"

[run]
args = ["from-config"]

[run.env]
CUNE_DEMO_MODE = "config-mode"
"#,
    )
    .unwrap();

    // No CLI args after `--`: manifest `[run] args` are used, env is injected.
    let r1 = run_in(&proj, &["run", "-q"]);
    assert_ok(&r1, "cune run config args");
    assert_eq!(
        String::from_utf8_lossy(&r1.stdout).trim(),
        "args=[from-config] mode=config-mode"
    );

    // Explicit CLI args override manifest args.
    let r2 = run_in(&proj, &["run", "-q", "--", "x", "y z"]);
    assert_ok(&r2, "cune run cli args");
    assert_eq!(
        String::from_utf8_lossy(&r2.stdout).trim(),
        "args=[x][y z] mode=config-mode"
    );

    // Exit code propagates from the program.
    fs::write(proj.join("src/main.cn"), "fun main() { sys.exit(7); }\n").unwrap();
    let r3 = run_in(&proj, &["run", "-q"]);
    assert_eq!(r3.status.code(), Some(7));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn test_command_and_init() {
    let tmp = fresh_dir("test_cmd");
    let proj = tmp.join("suite");
    fs::create_dir_all(&proj).unwrap();
    let init = run_in(&proj, &["init", "--name", "suite"]);
    assert_ok(&init, "cune init");
    assert!(proj.join("cune.toml").is_file());
    assert!(proj.join("src/main.cn").is_file());
    // Calling init twice fails cleanly.
    assert!(!run_in(&proj, &["init"]).status.success());

    fs::create_dir_all(proj.join("tests")).unwrap();
    fs::write(
        proj.join("tests/sums.cn"),
        "fun main() {\n    var s = 0;\n    for i in 1..=10 { s += i; }\n    if s != 55 { sys.exit(1); }\n}\n",
    )
    .unwrap();
    // `_helper.cn` is skipped as a test target.
    fs::write(proj.join("tests/_helper.cn"), "fun this_would_not_compile( {\n").unwrap();
    fs::write(proj.join("tests/failing.cn"), "fun main() { print(\"boom\"); sys.exit(3); }\n").unwrap();

    let t1 = run_in(&proj, &["test"]);
    assert_eq!(t1.status.code(), Some(1), "failing test must fail the run");
    let t1_out = String::from_utf8_lossy(&t1.stdout);
    assert!(t1_out.contains("test sums ... ok"), "{t1_out}");
    assert!(t1_out.contains("test failing ... FAILED"), "{t1_out}");
    assert!(t1_out.contains("1 failed; 1 passed"), "{t1_out}");
    assert!(!t1_out.contains("_helper"), "{t1_out}");
    assert!(t1_out.contains("boom"), "{t1_out}");

    // Filter selects a single passing test.
    let t2 = run_in(&proj, &["test", "sums"]);
    assert_ok(&t2, "cune test filter");
    let t2_out = String::from_utf8_lossy(&t2.stdout);
    assert!(t2_out.contains("test sums ... ok"), "{t2_out}");
    assert!(t2_out.contains("1 passed; 0 failed"), "{t2_out}");

    // Removing the failing test makes the suite green in release mode too.
    fs::remove_file(proj.join("tests/failing.cn")).unwrap();
    let t3 = run_in(&proj, &["test", "--release", "-q"]);
    assert_ok(&t3, "cune test --release");
    assert!(String::from_utf8_lossy(&t3.stdout).contains("1 passed; 0 failed"));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn check_emit_ll_info_doctor() {
    let tmp = fresh_dir("check_info");
    let proj = tmp.join("chk");
    assert_ok(&run_in(&tmp, &["new", "chk"]), "cune new");

    let c1 = run_in(&proj, &["check"]);
    assert_ok(&c1, "cune check ok");
    assert!(String::from_utf8_lossy(&c1.stdout).contains("Finished check"));

    let em = run_in(&proj, &["emit-ll"]);
    assert_ok(&em, "cune emit-ll");
    let ir = String::from_utf8_lossy(&em.stdout);
    assert!(ir.contains("define i32 @main"), "missing main in IR:\n{}", &ir[..ir.len().min(400)]);

    // Broken source yields a non-zero exit and a useful diagnostic.
    fs::write(proj.join("src/main.cn"), "fun main() {\n    let x: int = \"nope\";\n}\n").unwrap();
    let c2 = run_in(&proj, &["check"]);
    assert!(!c2.status.success());
    let err = String::from_utf8_lossy(&c2.stderr);
    assert!(err.contains("error"), "stderr:\n{err}");
    assert!(err.contains("^"), "expected caret diagnostic:\n{err}");

    // Direct file invocation works outside a project.
    let loose = tmp.join("loose.cn");
    fs::write(&loose, "fun main() { print(\"loose\"); }\n").unwrap();
    let c3 = run_in(&tmp, &["check", "loose.cn"]);
    assert_ok(&c3, "cune check file");
    let c4 = run_in(&tmp, &["emit-ll", "loose.cn"]);
    assert_ok(&c4, "cune emit-ll file");

    // `info` prints resolved manifest details.
    let inf = run_in(&proj, &["info"]);
    assert_ok(&inf, "cune info");
    let info_out = String::from_utf8_lossy(&inf.stdout);
    assert!(info_out.contains("package  : chk v0.1.0"), "{info_out}");
    assert!(info_out.contains("profiles : debug(O0) release(O3)"), "{info_out}");
    assert!(info_out.contains("runtime  :"), "{info_out}");

    // `doctor` passes when the toolchain and runtime are present.
    let doc = run_in(&tmp, &["doctor"]);
    assert_ok(&doc, "cune doctor");
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(doc_out.contains("[ok]   opt-21"), "{doc_out}");
    assert!(doc_out.contains("[ok]   runtime"), "{doc_out}");

    // Bad manifest reports line + key and fails unknown commands.
    fs::write(proj.join("cune.toml"), "[package]\nname = \"chk\"\nbogus = \"1\"\n").unwrap();
    let bad = run_in(&proj, &["info"]);
    assert!(!bad.status.success());
    let bad_err = String::from_utf8_lossy(&bad.stderr);
    assert!(bad_err.contains("line 3"), "{bad_err}");
    assert!(bad_err.contains("unknown key 'bogus'"), "{bad_err}");

    let unk = run_in(&proj, &["frobnicate"]);
    assert!(!unk.status.success());
    assert!(String::from_utf8_lossy(&unk.stderr).contains("unknown command"));

    // Usage on missing project.
    let noproj = tmp.join("empty");
    fs::create_dir_all(&noproj).unwrap();
    let np = run_in(&noproj, &["build"]);
    assert!(!np.status.success());
    assert!(String::from_utf8_lossy(&np.stderr).contains("cune.toml"));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn doc_and_help_cover_commands() {
    let tmp = fresh_dir("doc");
    let d = run_in(&tmp, &["doc"]);
    assert_ok(&d, "cune doc");
    let out = String::from_utf8_lossy(&d.stdout);
    assert!(out.contains("MANIFEST REFERENCE"), "{out}");
    assert!(out.contains("TROUBLESHOOTING"), "{out}");
    assert!(out.contains("cune doctor"), "{out}");

    let h = run_in(&tmp, &["help"]);
    assert_ok(&h, "cune help");
    let hout = String::from_utf8_lossy(&h.stdout);
    assert!(hout.contains("doc"), "{hout}");
    assert!(hout.contains("publish"), "{hout}");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn package_manager_lib_publish_path_registry_lock_and_fixes() {
    let tmp = fresh_dir("pkg_mgr");
    let cune_home = tmp.join("cune_home");
    let run_env = |dir: &Path, args: &[&str]| -> Output {
        Command::new(bin())
            .args(args)
            .env("CUNE_HOME", &cune_home)
            .current_dir(dir)
            .output()
            .expect("failed to execute cune binary")
    };

    // 1. Create a library package, publish it to local registry.
    let lib_dir = tmp.join("mathlib");
    assert_ok(&run_env(&tmp, &["new", "--lib", "mathlib"]), "new --lib");
    fs::write(
        lib_dir.join("src/lib.cn"),
        "pub fun addTen(x: int) -> int => x + 10;\n",
    )
    .unwrap();
    fs::write(
        lib_dir.join("src/extra.cn"),
        "pub fun sq(x: int) -> int => x * x;\n",
    )
    .unwrap();
    assert_ok(&run_env(&lib_dir, &["publish"]), "publish");
    assert!(cune_home.join("registry/mathlib/0.1.0/cune.toml").is_file());

    // Duplicate publish without --force must fail.
    let dup = run_env(&lib_dir, &["publish"]);
    assert!(!dup.status.success(), "duplicate publish should fail");

    // 2. Create app, add mathlib@0.1.0 from registry, build, run, test.
    let app_dir = tmp.join("app");
    assert_ok(&run_env(&tmp, &["new", "app"]), "new app");
    assert_ok(&run_env(&app_dir, &["add", "mathlib@0.1.0"]), "add registry");
    assert!(app_dir.join("cune.lock").is_file());
    fs::write(
        app_dir.join("src/main.cn"),
        "import mathlib;\nimport mathlib.extra;\nfun main() { print(\"{addTen(5)}|{sq(4)}\"); }\n",
    )
    .unwrap();
    let run_out = run_env(&app_dir, &["run", "-q"]);
    assert_ok(&run_out, "app run with registry dep");
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "15|16");

    // Test command resolves dependencies and respects -q.
    fs::create_dir_all(app_dir.join("tests")).unwrap();
    fs::write(
        app_dir.join("tests/dep_test.cn"),
        "import mathlib;\nfun main() { assert(addTen(1) == 11); }\n",
    )
    .unwrap();
    let qt = run_env(&app_dir, &["test", "-q"]);
    assert_ok(&qt, "cune test -q");
    let qt_out = String::from_utf8_lossy(&qt.stdout);
    assert!(!qt_out.contains("test dep_test"), "expected per-test line suppressed under -q, got: {qt_out}");
    assert!(qt_out.contains("1 passed; 0 failed"), "expected summary line, got: {qt_out}");

    // `cune clean --help` must NOT delete target/.
    assert!(app_dir.join("target").is_dir());
    let ch = run_env(&app_dir, &["clean", "--help"]);
    assert_ok(&ch, "clean --help");
    assert!(app_dir.join("target").is_dir(), "clean --help must not remove target/");

    // `cune list` shows dependency and registry entry.
    let ls = run_env(&app_dir, &["list"]);
    assert_ok(&ls, "cune list");
    let ls_out = String::from_utf8_lossy(&ls.stdout);
    assert!(ls_out.contains("mathlib v0.1.0"), "{ls_out}");

    // Switch to --path dep, install, run, then remove.
    assert_ok(&run_env(&app_dir, &["add", "mathlib", "--path", "../mathlib"]), "add --path");
    assert_ok(&run_env(&app_dir, &["install"]), "install");
    let run2 = run_env(&app_dir, &["run", "-q"]);
    assert_ok(&run2, "run with path dep");
    assert_eq!(String::from_utf8_lossy(&run2.stdout).trim(), "15|16");

    assert_ok(&run_env(&app_dir, &["remove", "mathlib"]), "remove");
    assert!(!app_dir.join("cune.lock").exists(), "empty deps should remove cune.lock");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn git_dependency_and_repl_smoke() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let tmp = fresh_dir("git_dep_repl");
    let cune_home = tmp.join("cune_home");
    fs::create_dir_all(&cune_home).unwrap();

    // 1. Create a local git repo containing a library package.
    let git_pkg = tmp.join("gitpkg");
    let out = Command::new(bin())
        .args(["new", "gitpkg", "--lib"])
        .current_dir(&tmp)
        .env("CUNE_HOME", &cune_home)
        .output()
        .unwrap();
    assert_ok(&out, "new gitpkg --lib");
    fs::write(
        git_pkg.join("src/lib.cn"),
        "pub fun triple(x: int) -> int => x * 3;\n",
    )
    .unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.name", "Test"],
        vec!["config", "user.email", "test@example.com"],
        vec!["add", "."],
        vec!["commit", "-m", "init"],
    ] {
        let o = Command::new("git")
            .args(&args)
            .current_dir(&git_pkg)
            .output()
            .unwrap();
        assert_ok(&o, &format!("git {}", args.join(" ")));
    }

    // 2. Consume it via `cune add --git file://... --branch main`.
    let app = tmp.join("app");
    let out = Command::new(bin())
        .args(["new", "app"])
        .current_dir(&tmp)
        .env("CUNE_HOME", &cune_home)
        .output()
        .unwrap();
    assert_ok(&out, "new app");
    let url = format!("file://{}", git_pkg.display());
    let add_out = Command::new(bin())
        .args(["add", "gitpkg", "--git", &url, "--branch", "main"])
        .current_dir(&app)
        .env("CUNE_HOME", &cune_home)
        .output()
        .unwrap();
    assert_ok(&add_out, "add --git");
    assert!(app.join("cune.lock").is_file(), "expected cune.lock for git dep");
    fs::write(
        app.join("src/main.cn"),
        "import gitpkg;\nfun main() { print(triple(7)); }\n",
    )
    .unwrap();
    let run_out = Command::new(bin())
        .args(["run", "-q"])
        .current_dir(&app)
        .env("CUNE_HOME", &cune_home)
        .output()
        .unwrap();
    assert_ok(&run_out, "run with git dep");
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "21");

    // 3. Smoke-test `cune repl` over piped stdin.
    let mut child = Command::new(bin())
        .arg("repl")
        .current_dir(&tmp)
        .env("CUNE_HOME", &cune_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        stdin
            .write_all(b"fun dbl(x: int) -> int => x * 2;\nlet a = 6;\na |> dbl\n:quit\n")
            .unwrap();
    }
    let repl_out = child.wait_with_output().unwrap();
    assert_ok(&repl_out, "cune repl");
    assert_eq!(String::from_utf8_lossy(&repl_out.stdout).trim(), "12");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn focused_help_suggestions_and_safe_info() {
    let tmp = fresh_dir("ux");

    let help = run_in(&tmp, &["help", "run"]);
    assert_ok(&help, "cune help run");
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("Usage: cune run"), "{help_text}");
    assert!(!help_text.contains("COMMANDS:"), "{help_text}");

    let command_help = run_in(&tmp, &["fmt", "--help"]);
    assert_ok(&command_help, "cune fmt --help");
    assert!(String::from_utf8_lossy(&command_help.stdout).contains("Usage: cune fmt"));

    let typo = run_in(&tmp, &["buidl"]);
    assert!(!typo.status.success());
    assert!(String::from_utf8_lossy(&typo.stderr).contains("Did you mean 'build'?"));

    let unknown_help = run_in(&tmp, &["help", "buidl"]);
    assert!(!unknown_help.status.success());
    assert!(String::from_utf8_lossy(&unknown_help.stderr).contains("Did you mean 'build'?"));

    let project = tmp.join("safe_info");
    assert_ok(&run_in(&tmp, &["new", "safe_info"]), "cune new");
    fs::write(
        project.join("cune.toml"),
        r#"[package]
name = "safe_info"
version = "0.1.0"
entry = "src/main.cn"

[run.env]
API_TOKEN = "do-not-print-this"
"#,
    )
    .unwrap();
    let info = run_in(&project, &["info"]);
    assert_ok(&info, "cune info");
    let info_text = String::from_utf8_lossy(&info.stdout);
    assert!(info_text.contains("API_TOKEN (values hidden)"), "{info_text}");
    assert!(!info_text.contains("do-not-print-this"), "{info_text}");

    let created = run_in(&tmp, &["new", "next_steps"]);
    assert_ok(&created, "cune new next_steps");
    assert!(String::from_utf8_lossy(&created.stdout).contains("Next: cd next_steps && cune run"));

    // `cune new` accepts relative and absolute paths; the package name is the
    // last path component.
    let nested = run_in(&tmp, &["new", "apps/nested_app"]);
    assert_ok(&nested, "cune new apps/nested_app");
    let nested_out = String::from_utf8_lossy(&nested.stdout).into_owned();
    assert!(nested_out.contains("Created cune project `nested_app`"), "{nested_out}");
    assert!(nested_out.contains("Next: cd apps/nested_app && cune run"), "{nested_out}");
    assert!(tmp.join("apps/nested_app/cune.toml").is_file());
    assert!(tmp.join("apps/nested_app/src/main.cn").is_file());

    let abs_dir = tmp.join("abs_app");
    let abs_arg = abs_dir.to_string_lossy().into_owned();
    let abs = run_in(&tmp, &["new", &abs_arg]);
    assert_ok(&abs, "cune new <absolute path>");
    let abs_out = String::from_utf8_lossy(&abs.stdout).into_owned();
    assert!(abs_out.contains("Created cune project `abs_app`"), "{abs_out}");
    assert!(abs_out.contains(&format!("Next: cd {abs_arg} && cune run")), "{abs_out}");
    assert!(abs_dir.join("cune.toml").is_file());
    let manifest = fs::read_to_string(abs_dir.join("cune.toml")).unwrap();
    assert!(manifest.contains("name = \"abs_app\""), "{manifest}");

    let bad = run_in(&tmp, &["new", "bad name"]);
    assert!(!bad.status.success());
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("invalid project name 'bad name'"),
        "{}",
        String::from_utf8_lossy(&bad.stderr)
    );

    // `--help` after a command with positional arguments shows that command's help.
    let help_after_arg = run_in(&tmp, &["fmt", "some.cn", "--help"]);
    assert_ok(&help_after_arg, "cune fmt some.cn --help");
    let help_after_arg_text = String::from_utf8_lossy(&help_after_arg.stdout).into_owned();
    assert!(help_after_arg_text.contains("Usage: cune fmt"), "{help_after_arg_text}");
    assert!(!help_after_arg_text.contains("COMMANDS:"), "{help_after_arg_text}");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn version_reports_language_edition() {
    let tmp = fresh_dir("version");
    let out = run_in(&tmp, &["--version"]);
    assert_ok(&out, "cune --version");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.trim()
            == format!(
                "cune {} (language edition {})",
                cunec::release_label(),
                cunec::LANGUAGE_EDITION
            ),
        "{text}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn outline_and_check_json_smoke() {
    let tmp = fresh_dir("outline_json");
    let src = tmp.join("sample.cn");
    fs::write(
        &src,
        "import core.math;\n\npub enum Color { Red, Green }\npub class Vec2(pub var x: float, pub var y: float) {\n    pub fun length() -> float {\n        return math.sqrt(self.x * self.x + self.y * self.y);\n    }\n}\npub fun add(a: int, b: int) -> int => a + b;\n",
    )
    .unwrap();

    // 1. `cune outline` prints compact signatures with line numbers and no bodies.
    let out = run_in(&tmp, &["outline", "sample.cn"]);
    assert_ok(&out, "cune outline");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("import core.math"), "{text}");
    assert!(text.contains("pub enum Color { Red, Green }"), "{text}");
    assert!(text.contains("pub class Vec2(pub var x: float, pub var y: float)"), "{text}");
    assert!(text.contains("pub fun length() -> float"), "{text}");
    assert!(text.contains("pub fun add(a: int, b: int) -> int"), "{text}");
    assert!(!text.contains("math.sqrt"), "outline should omit function bodies:\n{text}");

    // 2. `cune check --json` reports structured ok/error JSON.
    let ok_chk = run_in(&tmp, &["check", "--json", "sample.cn"]);
    assert_ok(&ok_chk, "cune check --json ok");
    assert_eq!(
        String::from_utf8_lossy(&ok_chk.stdout).trim(),
        "{\"ok\":true,\"errors\":[]}"
    );

    let bad = tmp.join("bad.cn");
    fs::write(&bad, "fun main() {\n  let alpha = 1;\n  print(alpa);\n}\n").unwrap();
    let bad_chk = run_in(&tmp, &["check", "--json", "bad.cn"]);
    assert!(!bad_chk.status.success());
    let bad_json = String::from_utf8_lossy(&bad_chk.stdout);
    assert!(bad_json.contains("\"ok\":false"), "{bad_json}");
    assert!(bad_json.contains("\"line\":3"), "{bad_json}");
    assert!(bad_json.contains("did you mean 'alpha'?"), "{bad_json}");

    let _ = fs::remove_dir_all(&tmp);
}
