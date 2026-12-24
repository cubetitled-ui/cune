//! `cune` — project manifest, build cache and command-line driver for the cune language.
//!
//! Commands mirror the ergonomics of `cargo` while remaining fully self-contained:
//! `new`, `init`, `build`, `run`, `check`, `emit-ll`, `test`, `clean`, `info`, `doctor`.

pub mod config;

use std::collections::hash_map::DefaultHasher;
use std::env;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use config::{find_manifest, load_project, render_manifest, LoadedProject, Manifest};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub const HELP: &str = "\
cune — package manager & build tool for the cune language

USAGE:
    cune <command> [options] [-- args...]

COMMANDS:
    new <name>          Create a new cune project in <name>/
    init                Initialize a cune project in the current directory
    build               Compile the project
    run [-- args...]    Build and run the project
    check [file.cn]     Type-check / compile to IR without linking
    emit-ll [file.cn]   Print LLVM IR for the project (or a single file)
    test [filter]       Build and run every tests/*.cn program (files starting with '_' are helpers)
    clean               Remove the target directory
    info                Show the resolved project manifest
    doctor              Verify the toolchain (opt-21, llc-21, clang-21, runtime lib)
    doc                 Show the full manual (commands, manifest, troubleshooting)
    help                Show this help
    version             Show version

OPTIONS:
    --release              Use the release profile
    -q, --quiet            Suppress progress output
    -f, --force            Ignore the build cache
    --manifest-path <path>  Path to cune.toml (default: search upward from cwd)
    --name <name>          Package name for `init`
    -h, --help             Show help
    -V, --version          Show version

MANIFEST (cune.toml):
    [package]
    name = \"myapp\"            # default: directory name
    version = \"0.1.0\"
    entry = \"src/main.cn\"

    [build]
    debug_opt_level = \"O0\"
    release_opt_level = \"O2\"

    [run]
    args = [\"--flag\"]         # default args when `cune run` gets none after `--`

    [run.env]
    KEY = \"value\"             # extra environment variables for `cune run`

    [test]
    dir = \"tests\"
";

pub const DOC: &str = "\
cune manual
===========

cune is the project tool for the cune language: manifest handling, incremental
builds, running, testing and diagnostics. It is self-contained (no external
crates) and ships with the compiler as one binary.

QUICK START
-----------
    cune new hello        # creates hello/cune.toml, hello/src/main.cn
    cd hello
    cune run              # compiles and executes
    cune test             # runs every tests/*.cn (files starting with _ are helpers)
    cune build --release  # optimized binary in target/release/
    cune clean            # removes target/

PROJECT LAYOUT
--------------
    myapp/
      cune.toml          manifest (the only required file)
      src/main.cn        default entry point
      tests/*.cn         integration tests (each file is a program; exit 0 = pass)
      target/            build cache and binaries (safe to delete)

MANIFEST REFERENCE (cune.toml)
-----------------------------
    [package]
    name = \"myapp\"              # default: directory name
    version = \"0.1.0\"
    entry = \"src/main.cn\"       # program compiled by build/run

    [build]
    debug_opt_level = \"O0\"      # O0..O3, passed to opt-21/llc-21
    release_opt_level = \"O2\"

    [run]
    args = [\"--verbose\"]        # used when `cune run` gets nothing after `--`

    [run.env]
    MODE = \"dev\"               # extra environment variables for `cune run`

    [test]
    dir = \"tests\"

Unknown sections/keys and malformed values are rejected with line numbers.

COMMANDS
--------
    new <name>            Create a project directory (refuses to overwrite cune.toml)
    init [--name <n>]     Create a project in the current directory
    build [--release]     Compile the entry file into target/<profile>/<name>
    run [--release] [-- args...]   Build, then run with args/env from the manifest
    check [file.cn]       Compile to IR without linking (fast feedback)
    emit-ll [file.cn]     Print the generated LLVM IR
    test [filter] [--release]      Run tests/*.cn; a name filter selects a subset
    clean                 Delete target/
    info                  Show the resolved manifest and paths
    doctor                Check the toolchain: opt-21, llc-21, clang-21, runtime lib
    doc                   Show this manual
    help / version

OPTIONS
-------
    --release              Use the release profile
    -q, --quiet            Suppress progress output
    -f, --force            Ignore the build cache
    --manifest-path <p>    Use a specific cune.toml (default: search upward)
    --name <n>             Package name for `init`

BUILD CACHE
-----------
A build is skipped when the fingerprint of the manifest, every .cn file in the
project (except target/) and the optimization level is unchanged. Use
`cune build --force` to rebuild anyway.

TROUBLESHOOTING
---------------
    cune: command not found   Add the directory containing the binary to PATH
                             (for a local build: export PATH=\"$PWD/target/release:$PATH\").
    cune doctor               Verifies opt-21, llc-21, clang-21 and libcune_rt.a;
                              build the runtime first: cd runtime && cargo build --release
";

#[derive(Debug, Default)]
struct Opts {
    release: bool,
    quiet: bool,
    force: bool,
    manifest_path: Option<PathBuf>,
    init_name: Option<String>,
    positionals: Vec<String>,
    rest: Vec<String>,
}

struct ParsedArgs {
    command: String,
    opts: Opts,
}

fn parse_args(args: &[String]) -> Result<ParsedArgs, String> {
    let mut opts = Opts::default();
    let mut command: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            opts.rest.extend(args[i + 1..].iter().cloned());
            break;
        }
        match a.as_str() {
            "--release" => opts.release = true,
            "-q" | "--quiet" => opts.quiet = true,
            "-f" | "--force" => opts.force = true,
            "-h" | "--help" => {
                if command.is_none() {
                    command = Some("help".to_string());
                }
            }
            "-V" | "--version" => {
                if command.is_none() {
                    command = Some("version".to_string());
                }
            }
            "--manifest-path" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "missing value after --manifest-path".to_string())?;
                opts.manifest_path = Some(PathBuf::from(v));
            }
            "--name" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "missing value after --name".to_string())?;
                opts.init_name = Some(v.clone());
            }
            _ => {
                if let Some(v) = a.strip_prefix("--manifest-path=") {
                    opts.manifest_path = Some(PathBuf::from(v));
                } else if let Some(v) = a.strip_prefix("--name=") {
                    opts.init_name = Some(v.to_string());
                } else if command.is_none() {
                    if a.starts_with('-') {
                        return Err(format!("unknown option '{a}' (see `cune help`)"));
                    }
                    command = Some(a.clone());
                } else if a.starts_with('-') {
                    return Err(format!("unknown option '{a}' (see `cune help`)"));
                } else {
                    opts.positionals.push(a.clone());
                }
            }
        }
        i += 1;
    }
    let command = command.unwrap_or_else(|| "help".to_string());
    Ok(ParsedArgs { command, opts })
}

fn valid_pkg_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !name.starts_with('-')
}

fn template_main(name: &str) -> String {
    format!(
        r#"fn greet(who: str) -> str {{
    return "hello, {{who}}!";
}}

fn main() {{
    print(greet("{name}"));
}}
"#
    )
}

fn create_skeleton(dir: &Path, name: &str, manifest: &Manifest, overwrite_manifest: bool) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    let manifest_path = dir.join("cune.toml");
    if manifest_path.exists() && !overwrite_manifest {
        return Err(format!("{} already exists (use `cune build` or remove it)", manifest_path.display()));
    }
    fs::write(&manifest_path, render_manifest(manifest))
        .map_err(|e| format!("failed to write {}: {e}", manifest_path.display()))?;

    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        fs::write(&gitignore, "target/\n").map_err(|e| format!("failed to write .gitignore: {e}"))?;
    }

    let entry_rel = manifest.package.entry.clone();
    let entry_path = dir.join(&entry_rel);
    if !entry_path.exists() {
        if let Some(parent) = entry_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        fs::write(&entry_path, template_main(name))
            .map_err(|e| format!("failed to write {}: {e}", entry_path.display()))?;
    }
    Ok(())
}

fn cmd_new(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let name = opts
        .positionals
        .first()
        .ok_or_else(|| "usage: cune new <name>".to_string())?;
    if !valid_pkg_name(name) {
        return Err(format!(
            "invalid project name '{name}' (use letters, digits, '_' or '-')"
        ));
    }
    let dir = if Path::new(name).is_absolute() {
        PathBuf::from(name)
    } else {
        cwd.join(name)
    };
    let dir_name = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.clone());
    let manifest = Manifest::defaults(&dir_name);
    create_skeleton(&dir, &dir_name, &manifest, false)?;
    if !opts.quiet {
        println!("Created cune project `{dir_name}` at {}", dir.display());
    }
    Ok(0)
}

fn cmd_init(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    if cwd.join("cune.toml").exists() {
        return Err(format!(
            "{} already exists; this directory is already a cune project",
            cwd.join("cune.toml").display()
        ));
    }
    let name = match &opts.init_name {
        Some(n) => {
            if !valid_pkg_name(n) {
                return Err(format!(
                    "invalid package name '{n}' (use letters, digits, '_' or '-')"
                ));
            }
            n.clone()
        }
        None => {
            let raw = cwd
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "app".to_string());
            raw.chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' })
                .collect::<String>()
        }
    };
    let manifest = Manifest::defaults(&name);
    create_skeleton(cwd, &name, &manifest, false)?;
    if !opts.quiet {
        println!("Initialized cune project `{name}` in {}", cwd.display());
    }
    Ok(0)
}

fn opt_level_for(manifest: &Manifest, release: bool) -> String {
    if release {
        manifest.build.release_opt_level.clone()
    } else {
        manifest.build.debug_opt_level.clone()
    }
}

fn profile_name(release: bool) -> &'static str {
    if release { "release" } else { "debug" }
}

fn collect_cn_files(dir: &Path, exclude: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if p.is_dir() {
            if name.starts_with('.') || p == exclude {
                continue;
            }
            collect_cn_files(&p, exclude, out)?;
        } else if p.extension().and_then(|e| e.to_str()) == Some("cn") {
            out.push(p);
        }
    }
    Ok(())
}

fn fingerprint(project: &LoadedProject, opt_level: &str, target_dir: &Path) -> Result<String, String> {
    let mut hasher = DefaultHasher::new();
    VERSION.hash(&mut hasher);
    project.raw.hash(&mut hasher);
    opt_level.hash(&mut hasher);
    project.manifest.package.name.hash(&mut hasher);
    project.manifest.package.entry.hash(&mut hasher);
    let mut files = Vec::new();
    collect_cn_files(&project.root, target_dir, &mut files)?;
    for f in files {
        let rel = f.strip_prefix(&project.root).unwrap_or(&f);
        rel.to_string_lossy().hash(&mut hasher);
        let bytes = fs::read(&f).map_err(|e| format!("failed to read {}: {e}", f.display()))?;
        bytes.hash(&mut hasher);
    }
    Ok(format!("{:016x}", hasher.finish()))
}

pub struct BuildOutput {
    pub bin_path: PathBuf,
    pub opt_level: String,
    pub fresh: bool,
    pub elapsed_ms: u128,
}

/// Compile the project's entry point into `target/<profile>/<name>` with a manifest+source fingerprint cache.
pub fn build_project(project: &LoadedProject, release: bool, quiet: bool, force: bool) -> Result<BuildOutput, String> {
    let started = Instant::now();
    let root = &project.root;
    let entry = root.join(&project.manifest.package.entry);
    if !entry.is_file() {
        return Err(format!(
            "entry file not found: {} (from [package] entry = \"{}\")",
            entry.display(),
            project.manifest.package.entry
        ));
    }
    let target_dir = root.join("target");
    let profile = profile_name(release);
    let profile_dir = target_dir.join(profile);
    let bin_path = profile_dir.join(&project.manifest.package.name);
    let opt_level = opt_level_for(&project.manifest, release);

    fs::create_dir_all(&profile_dir)
        .map_err(|e| format!("failed to create {}: {e}", profile_dir.display()))?;
    let fp_path = profile_dir.join(".fingerprint");
    let fp = fingerprint(project, &opt_level, &target_dir)?;
    let cached = !force
        && bin_path.is_file()
        && fs::read_to_string(&fp_path).map(|s| s.trim() == fp).unwrap_or(false);

    if cached {
        if !quiet {
            println!(
                "    Finished {profile} target(s) in {:.2}s (up to date)",
                started.elapsed().as_secs_f64()
            );
        }
        return Ok(BuildOutput { bin_path, opt_level, fresh: true, elapsed_ms: started.elapsed().as_millis() });
    }

    if !quiet {
        println!(
            "   Compiling {} v{} ({})",
            project.manifest.package.name, project.manifest.package.version, profile
        );
    }
    let source = fs::read_to_string(&entry)
        .map_err(|e| format!("failed to read {}: {e}", entry.display()))?;
    let ir = cunec::compile_to_llvm_ir_with_base(&source, entry.parent())
        .map_err(|e| format!("\n{e}"))?;
    cunec::build_native_from_ir(&ir, &bin_path, &opt_level)?;
    fs::write(&fp_path, &fp).map_err(|e| format!("failed to write build cache: {e}"))?;
    let elapsed_ms = started.elapsed().as_millis();
    if !quiet {
        let elapsed = started.elapsed().as_secs_f64();
        let tag = if release { "release [optimized]" } else { "debug" };
        println!("    Finished {tag} target(s) in {elapsed:.2}s");
    }
    Ok(BuildOutput { bin_path, opt_level, fresh: false, elapsed_ms })
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(c) = status.code() {
        c
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            return 128 + status.signal().unwrap_or(1);
        }
        #[allow(unreachable_code)]
        1
    }
}

fn cmd_build(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let project = load_project(opts.manifest_path.as_deref(), cwd)?;
    build_project(&project, opts.release, opts.quiet, opts.force)?;
    Ok(0)
}

fn cmd_run(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let project = load_project(opts.manifest_path.as_deref(), cwd)?;
    let out = build_project(&project, opts.release, opts.quiet, opts.force)?;
    let run_args: Vec<String> = if !opts.rest.is_empty() {
        opts.rest.clone()
    } else {
        project.manifest.run.args.clone()
    };
    let mut cmd = Command::new(&out.bin_path);
    cmd.args(&run_args);
    for (k, v) in &project.manifest.run.env {
        cmd.env(k, v);
    }
    cmd.current_dir(&project.root);
    let status = cmd
        .status()
        .map_err(|e| format!("failed to run {}: {e}", out.bin_path.display()))?;
    Ok(exit_code(status))
}

fn direct_file(opts: &Opts, cwd: &Path) -> Option<Result<PathBuf, String>> {
    let p = opts.positionals.first()?;
    let path = if Path::new(p).is_absolute() { PathBuf::from(p) } else { cwd.join(p) };
    if !path.is_file() {
        return Some(Err(format!("file not found: {}", path.display())));
    }
    Some(Ok(path))
}

fn compile_direct_or_project(opts: &Opts, cwd: &Path) -> Result<String, String> {
    if let Some(res) = direct_file(opts, cwd) {
        let path = res?;
        let source = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        return cunec::compile_to_llvm_ir_with_base(&source, path.parent());
    }
    let project = load_project(opts.manifest_path.as_deref(), cwd)?;
    let entry = project.root.join(&project.manifest.package.entry);
    if !entry.is_file() {
        return Err(format!(
            "entry file not found: {} (from [package] entry = \"{}\")",
            entry.display(),
            project.manifest.package.entry
        ));
    }
    let source = fs::read_to_string(&entry)
        .map_err(|e| format!("failed to read {}: {e}", entry.display()))?;
    cunec::compile_to_llvm_ir_with_base(&source, entry.parent())
}

fn cmd_check(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let started = Instant::now();
    match compile_direct_or_project(opts, cwd) {
        Ok(_) => {
            if !opts.quiet {
                println!("    Finished check in {:.2}s", started.elapsed().as_secs_f64());
            }
            Ok(0)
        }
        Err(e) => Err(e),
    }
}

fn cmd_emit_ll(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let ir = compile_direct_or_project(opts, cwd)?;
    print!("{ir}");
    std::io::stdout().flush().ok();
    Ok(0)
}

fn cmd_test(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let project = load_project(opts.manifest_path.as_deref(), cwd)?;
    let tests_dir = project.root.join(&project.manifest.test.dir);
    if !tests_dir.is_dir() {
        if !opts.quiet {
            println!(
                "no tests found (create {}/<name>.cn test programs)",
                project.manifest.test.dir
            );
        }
        return Ok(0);
    }
    let filter = opts.positionals.first().cloned();
    let mut test_files: Vec<PathBuf> = fs::read_dir(&tests_dir)
        .map_err(|e| format!("failed to read {}: {e}", tests_dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()) == Some("cn")
                && !p
                    .file_name()
                    .map(|n| n.to_string_lossy().starts_with('_'))
                    .unwrap_or(false)
        })
        .collect();
    test_files.sort();
    if let Some(f) = &filter {
        test_files.retain(|p| {
            p.file_stem()
                .map(|s| s.to_string_lossy().contains(f.as_str()))
                .unwrap_or(false)
        });
    }
    if test_files.is_empty() {
        if !opts.quiet {
            println!("no tests matched");
        }
        return Ok(0);
    }
    let profile = profile_name(opts.release);
    let opt_level = opt_level_for(&project.manifest, opts.release);
    let tests_out = project.root.join("target").join(profile).join("tests");
    fs::create_dir_all(&tests_out)
        .map_err(|e| format!("failed to create {}: {e}", tests_out.display()))?;

    let mut failed = 0usize;
    let total = test_files.len();
    for path in &test_files {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "test".into());
        let started = Instant::now();
        if !opts.quiet {
            print!("test {stem} ... ");
            std::io::stdout().flush().ok();
        }
        let source = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                println!("FAILED (read error: {e})");
                failed += 1;
                continue;
            }
        };
        let ir = match cunec::compile_to_llvm_ir_with_base(&source, path.parent()) {
            Ok(ir) => ir,
            Err(e) => {
                println!("FAILED (compile error)\n{e}");
                failed += 1;
                continue;
            }
        };
        let bin = tests_out.join(&stem);
        if let Err(e) = cunec::build_native_from_ir(&ir, &bin, &opt_level) {
            println!("FAILED (link error)\n{e}");
            failed += 1;
            continue;
        }
        match Command::new(&bin).output() {
            Ok(out) if out.status.success() => {
                println!("ok ({:.2}s)", started.elapsed().as_secs_f64());
            }
            Ok(out) => {
                failed += 1;
                println!("FAILED (exit {})", exit_code(out.status));
                let so = String::from_utf8_lossy(&out.stdout);
                let se = String::from_utf8_lossy(&out.stderr);
                if !so.trim().is_empty() {
                    println!("--- stdout ---\n{}", so.trim_end());
                }
                if !se.trim().is_empty() {
                    println!("--- stderr ---\n{}", se.trim_end());
                }
            }
            Err(e) => {
                failed += 1;
                println!("FAILED (run error: {e})");
            }
        }
    }
    if failed > 0 {
        println!("\ntest result: FAILED. {failed} failed; {} passed", total - failed);
        Ok(1)
    } else {
        println!("\ntest result: ok. {total} passed; 0 failed");
        Ok(0)
    }
}

fn cmd_clean(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let project = load_project(opts.manifest_path.as_deref(), cwd)?;
    let target = project.root.join("target");
    if target.exists() {
        fs::remove_dir_all(&target)
            .map_err(|e| format!("failed to remove {}: {e}", target.display()))?;
        if !opts.quiet {
            println!("Removed {}", target.display());
        }
    } else if !opts.quiet {
        println!("Nothing to clean ({})", target.display());
    }
    Ok(0)
}

fn cmd_info(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let project = load_project(opts.manifest_path.as_deref(), cwd)?;
    let m = &project.manifest;
    let rt = cunec::find_runtime_lib();
    println!("manifest : {}", project.manifest_path.display());
    println!("root     : {}", project.root.display());
    println!("package  : {} v{}", m.package.name, m.package.version);
    let entry = project.root.join(&m.package.entry);
    println!(
        "entry    : {} ({})",
        m.package.entry,
        if entry.is_file() { "found" } else { "MISSING" }
    );
    println!("profiles : debug({}) release({})", m.build.debug_opt_level, m.build.release_opt_level);
    println!("target   : {}", project.root.join("target").display());
    println!("run.args : {:?}", m.run.args);
    println!("run.env  : {:?}", m.run.env);
    println!("test.dir : {}", m.test.dir);
    println!(
        "runtime  : {} ({})",
        rt.display(),
        if rt.is_file() { "found" } else { "MISSING" }
    );
    Ok(0)
}

fn tool_version(cmd: &str, arg: &str) -> Result<String, String> {
    let out = Command::new(cmd)
        .arg(arg)
        .output()
        .map_err(|e| format!("{cmd}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{cmd} exited with {}", out.status));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("(no version)").trim();
    Ok(first.to_string())
}

fn cmd_doctor() -> Result<i32, String> {
    let mut problems = 0usize;
    for (tool, arg) in [("opt-21", "--version"), ("llc-21", "--version"), ("clang-21", "--version")] {
        match tool_version(tool, arg) {
            Ok(v) => println!("[ok]   {tool}: {v}"),
            Err(e) => {
                problems += 1;
                println!("[FAIL] {tool}: {e}");
            }
        }
    }
    let rt = cunec::find_runtime_lib();
    if rt.is_file() {
        let size = fs::metadata(&rt).map(|m| m.len()).unwrap_or(0);
        println!("[ok]   runtime: {} ({:.1} MiB)", rt.display(), size as f64 / (1024.0 * 1024.0));
    } else {
        problems += 1;
        println!(
            "[FAIL] runtime: {} not found (run `cargo build --release` in runtime/)",
            rt.display()
        );
    }
    if problems == 0 {
        println!("cune {VERSION}: toolchain looks good");
        Ok(0)
    } else {
        println!("cune {VERSION}: {problems} problem(s) found");
        Ok(1)
    }
}

/// Execute a `cune` command line. Returns the process exit code.
pub fn run_cli(args: &[String], cwd: &Path) -> Result<i32, String> {
    let parsed = parse_args(args)?;
    match parsed.command.as_str() {
        "help" => {
            print!("{HELP}");
            Ok(0)
        }
        "version" => {
            println!("cune {VERSION}");
            Ok(0)
        }
        "doc" | "docs" => {
            print!("{DOC}");
            Ok(0)
        }
        "new" => cmd_new(&parsed.opts, cwd),
        "init" => cmd_init(&parsed.opts, cwd),
        "build" => cmd_build(&parsed.opts, cwd),
        "run" => cmd_run(&parsed.opts, cwd),
        "check" => cmd_check(&parsed.opts, cwd),
        "emit-ll" => cmd_emit_ll(&parsed.opts, cwd),
        "test" => cmd_test(&parsed.opts, cwd),
        "clean" => cmd_clean(&parsed.opts, cwd),
        "info" => cmd_info(&parsed.opts, cwd),
        "doctor" => cmd_doctor(),
        other => Err(format!(
            "unknown command '{other}' (run `cune help` for the list of commands)"
        )),
    }
}

/// Convenience helper for tests: create an empty manifest-aware project in `dir`.
pub fn init_project_in(dir: &Path, name: &str) -> Result<(), String> {
    let manifest = Manifest::defaults(name);
    create_skeleton(dir, name, &manifest, false)
}

#[allow(dead_code)]
pub fn manifest_exists(start: &Path) -> bool {
    find_manifest(start).is_some()
}

#[allow(dead_code)]
pub fn current_dir() -> Result<PathBuf, String> {
    env::current_dir().map_err(|e| format!("cannot determine current directory: {e}"))
}
