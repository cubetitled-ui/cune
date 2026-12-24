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
    fs::write(proj.join("src/main.cn"), "fn main() { print(\"v2\"); }\n").unwrap();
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
        r#"fn main() {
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
    fs::write(proj.join("src/main.cn"), "fn main() { sys.exit(7); }\n").unwrap();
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
        "fn main() {\n    var s = 0;\n    for i in 1..=10 { s += i; }\n    if s != 55 { sys.exit(1); }\n}\n",
    )
    .unwrap();
    // `_helper.cn` is skipped as a test target.
    fs::write(proj.join("tests/_helper.cn"), "fn this_would_not_compile( {\n").unwrap();
    fs::write(proj.join("tests/failing.cn"), "fn main() { print(\"boom\"); sys.exit(3); }\n").unwrap();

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
    fs::write(proj.join("src/main.cn"), "fn main() {\n    let x: int = \"nope\";\n}\n").unwrap();
    let c2 = run_in(&proj, &["check"]);
    assert!(!c2.status.success());
    let err = String::from_utf8_lossy(&c2.stderr);
    assert!(err.contains("error"), "stderr:\n{err}");
    assert!(err.contains("^"), "expected caret diagnostic:\n{err}");

    // Direct file invocation works outside a project.
    let loose = tmp.join("loose.cn");
    fs::write(&loose, "fn main() { print(\"loose\"); }\n").unwrap();
    let c3 = run_in(&tmp, &["check", "loose.cn"]);
    assert_ok(&c3, "cune check file");
    let c4 = run_in(&tmp, &["emit-ll", "loose.cn"]);
    assert_ok(&c4, "cune emit-ll file");

    // `info` prints resolved manifest details.
    let inf = run_in(&proj, &["info"]);
    assert_ok(&inf, "cune info");
    let info_out = String::from_utf8_lossy(&inf.stdout);
    assert!(info_out.contains("package  : chk v0.1.0"), "{info_out}");
    assert!(info_out.contains("profiles : debug(O0) release(O2)"), "{info_out}");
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

    let _ = fs::remove_dir_all(&tmp);
}
