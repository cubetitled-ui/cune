//! `cune` — project manifest, build cache and command-line driver for the cune language.
//!
//! Commands mirror the ergonomics of `cargo` while remaining fully self-contained:
//! `new`, `init`, `build`, `run`, `check`, `emit-ll`, `test`, `clean`, `info`, `doctor`.

pub mod config;
pub mod fmt;
pub mod outline;
pub mod pkg;
pub mod repl;

use std::collections::{hash_map::DefaultHasher, HashSet};
use std::env;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use config::{find_manifest, load_project, render_manifest, DepSpec, LoadedProject, Manifest};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub const HELP: &str = "\
cune — project tool for the cune language

USAGE:
    cune <command> [options] [-- args...]
    cune help <command>       Show focused help for one command

GETTING STARTED:
    cune new hello            Create a project
    cd hello && cune run      Build and run it
    cune test                 Run tests/*.cn programs
    cune fmt --check          Check formatting without writing

COMMANDS:
    new <path> [--lib]  Create a binary or library project
    init [--lib]        Initialize a project in the current directory
    build               Compile the project
    run [-- args...]    Build and run the project
    check [file.cn]     Check types / generate LLVM IR without linking
    outline [file.cn]   Print a compact API outline
    emit-ll [file.cn]   Print generated LLVM IR
    repl                Start an interactive cune REPL
    fmt [file.cn]       Format .cn files (--check verifies without writing)
    test [filter]       Run tests/*.cn programs ('_' files are helpers)
    add <name> [opts]   Add a dependency
    remove <name>       Remove a dependency and update cune.lock
    install             Resolve dependencies and refresh cune.lock
    list                List project dependencies and registry packages
    publish             Publish to the local registry ($CUNE_HOME/registry)
    clean               Remove the target directory
    info                Show the resolved project manifest
    doctor              Verify the compiler toolchain and runtime
    doc                 Show the full manual
    help [command]      Show general or command-specific help
    version             Show version

Run `cune help <command>` for options and examples.
";

const COMMAND_HELP: &[(&str, &str)] = &[
    ("new", "Usage: cune new <path> [--lib]\n\nCreate a project directory at <path> (a name, a relative path or an absolute path) with cune.toml, src/main.cn or src/lib.cn, and .gitignore.\n"),
    ("init", "Usage: cune init [--lib] [--name <name>]\n\nInitialize a project in the current directory without overwriting cune.toml.\n"),
    ("build", "Usage: cune build [--release] [--native] [--fast-math] [--force]\n\nCompile the project entry point into target/<profile>/<name>. Use --force to bypass the cache.\n"),
    ("run", "Usage: cune run [--release] [-- args...]\n\nBuild and run the project. Arguments after -- override [run] args from cune.toml.\n"),
    ("check", "Usage: cune check [file.cn] [--json]\n\nCheck a file or the project entry point without linking. --json emits compact diagnostics.\n"),
    ("outline", "Usage: cune outline [file.cn]\n\nPrint public declarations and signatures with line numbers.\n"),
    ("emit-ll", "Usage: cune emit-ll [file.cn]\n\nPrint LLVM IR for a file or the project entry point.\n"),
    ("repl", "Usage: cune repl\n\nStart the interactive REPL. Use :help, :list, :ir, :reset and :quit.\n"),
    ("fmt", "Usage: cune fmt [file-or-directory ...] [--check]\n\nFormat .cn files with canonical indentation. --check exits 1 if changes are needed.\n"),
    ("test", "Usage: cune test [filter] [--release]\n\nBuild and run tests/*.cn programs. Files starting with _ are helpers.\n"),
    ("add", "Usage: cune add <name>[@<version>] (--path <dir> | --version <ver> | --git <url>)\n\nAdd or replace a dependency in cune.toml and refresh cune.lock.\n"),
    ("remove", "Usage: cune remove <name>\n\nRemove a dependency from cune.toml and refresh cune.lock.\n"),
    ("install", "Usage: cune install\n\nResolve project dependencies and refresh cune.lock.\n"),
    ("list", "Usage: cune list\n\nList project dependencies and packages in the local registry.\n"),
    ("publish", "Usage: cune publish [--force]\n\nPublish this package to $CUNE_HOME/registry. --force overwrites an existing package.\n"),
    ("clean", "Usage: cune clean\n\nRemove the project target directory.\n"),
    ("info", "Usage: cune info\n\nShow resolved paths and manifest settings. Environment variable names are shown, never values.\n"),
    ("doctor", "Usage: cune doctor\n\nCheck opt-21, llc-21, clang-21 and the cune runtime library.\n"),
    ("doc", "Usage: cune doc\n\nShow the full command, manifest and troubleshooting manual.\n"),
    ("help", "Usage: cune help [command]\n\nShow general help or focused help for one command.\n"),
    ("version", "Usage: cune version\n\nShow the cune tool version and language edition.\n"),
];

fn command_names() -> Vec<&'static str> {
    COMMAND_HELP.iter().map(|(name, _)| *name).collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let mut previous: Vec<usize> = (0..=b.chars().count()).collect();
    let mut current = vec![0; previous.len()];
    for (i, ca) in a.chars().enumerate() {
        current[0] = i + 1;
        for (j, cb) in b.chars().enumerate() {
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + usize::from(ca != cb));
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.chars().count()]
}

fn suggest_command(command: &str) -> Option<&'static str> {
    command_names()
        .into_iter()
        .map(|name| (edit_distance(command, name), name))
        .min_by_key(|(distance, _)| *distance)
        .and_then(|(distance, name)| (distance <= 3).then_some(name))
}

fn command_help(name: &str) -> Option<&'static str> {
    let canonical = match name {
        "rm" => "remove",
        "ls" => "list",
        "docs" => "doc",
        other => other,
    };
    COMMAND_HELP
        .iter()
        .find(|(candidate, _)| *candidate == canonical)
        .map(|(_, help)| *help)
}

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
    release_opt_level = \"O3\"

    [run]
    args = [\"--verbose\"]        # used when `cune run` gets nothing after `--`

    [run.env]
    MODE = \"dev\"               # extra environment variables for `cune run`

    [test]
    dir = \"tests\"

Unknown sections/keys and malformed values are rejected with line numbers.

COMMANDS
--------
    new <path> [--lib]    Create a binary (or library) project directory
    init [--lib] [--name <n>]  Create a project in the current directory
    build [--release]     Compile the entry file into target/<profile>/<name>
    run [--release] [-- args...]   Build, then run with args/env from the manifest
    check [file.cn]       Compile to IR without linking (fast feedback)
    outline [file.cn]     Print a compact API outline (signatures & line numbers)
    emit-ll [file.cn]     Print the generated LLVM IR
    repl                  Start an interactive cune REPL session
    fmt [--check] [file]  Format .cn files with 4-space canonical indentation
    test [filter] [--release]      Run tests/*.cn; a name filter selects a subset
    add <name> [opts]     Add dependency (--path <dir> | @<ver> | --version <v> | --git <url>)
    remove <name>         Remove dependency from cune.toml and refresh cune.lock
    install               Resolve/fetch all dependencies and refresh cune.lock
    list                  List project dependencies and local registry packages
    publish [--force]     Publish package to $CUNE_HOME/registry/<name>/<version>
    clean                 Delete target/
    info                  Show the resolved manifest and paths
    doctor                Check the toolchain: opt-21, llc-21, clang-21, runtime lib
    doc                   Show this manual
    help / version

DEPENDENCIES ([dependencies])
-----------------------------
    [dependencies]
    my_lib = { path = \"../my_lib\" }
    shared = \"0.1.0\"
    remote = { git = \"https://example.com/remote.git\", tag = \"v0.1.0\" }

Packages resolve via `import my_lib;` (entry `src/lib.cn` or manifest `entry`)
and `import my_lib.sub;` (submodule `src/sub.cn`). `cune.lock` pins resolved
versions and deterministic `fnv64:` content checksums. The local registry lives
at `$CUNE_HOME/registry` (default: `~/.cune/registry`).

OPTIONS
-------
    --release              Use the release profile
    --native               Enable host CPU SIMD (-mcpu=native: AVX2/FMA/AVX-VNNI)
    --fast-math            Enable fast FP reduction/FMA flags for SIMD loops
    --lib                  For `new`/`init`: create a library package (src/lib.cn)
    --check                For `fmt`: exit non-zero if any file needs formatting
    --json                 For `check`: print compact JSON diagnostics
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
    native_cpu: bool,
    fast_math: bool,
    quiet: bool,
    force: bool,
    check_only: bool,
    json: bool,
    lib: bool,
    dep_path: Option<String>,
    dep_version: Option<String>,
    dep_git: Option<String>,
    dep_rev: Option<String>,
    dep_tag: Option<String>,
    dep_branch: Option<String>,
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
            "--native" => opts.native_cpu = true,
            "--fast-math" => opts.fast_math = true,
            "--check" => opts.check_only = true,
            "--json" => opts.json = true,
            "--lib" => opts.lib = true,
            "-q" | "--quiet" => opts.quiet = true,
            "-f" | "--force" => opts.force = true,
            "-h" | "--help" => {
                if let Some(current) = command.take() {
                    if current != "help" {
                        opts.positionals.insert(0, current);
                    }
                }
                command = Some("help".to_string());
                break;
            }
            "-V" => {
                command = Some("version".to_string());
                break;
            }
            "--version" => {
                if command.is_none() {
                    command = Some("version".to_string());
                    break;
                }
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "missing value after --version".to_string())?;
                opts.dep_version = Some(v.clone());
            }
            "--path" => {
                i += 1;
                opts.dep_path = Some(
                    args.get(i)
                        .ok_or_else(|| "missing value after --path".to_string())?
                        .clone(),
                );
            }
            "--git" => {
                i += 1;
                opts.dep_git = Some(
                    args.get(i)
                        .ok_or_else(|| "missing value after --git".to_string())?
                        .clone(),
                );
            }
            "--rev" => {
                i += 1;
                opts.dep_rev = Some(
                    args.get(i)
                        .ok_or_else(|| "missing value after --rev".to_string())?
                        .clone(),
                );
            }
            "--tag" => {
                i += 1;
                opts.dep_tag = Some(
                    args.get(i)
                        .ok_or_else(|| "missing value after --tag".to_string())?
                        .clone(),
                );
            }
            "--branch" => {
                i += 1;
                opts.dep_branch = Some(
                    args.get(i)
                        .ok_or_else(|| "missing value after --branch".to_string())?
                        .clone(),
                );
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
                } else if let Some(v) = a.strip_prefix("--path=") {
                    opts.dep_path = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--version=") {
                    opts.dep_version = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--git=") {
                    opts.dep_git = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--rev=") {
                    opts.dep_rev = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--tag=") {
                    opts.dep_tag = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--branch=") {
                    opts.dep_branch = Some(v.to_string());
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
        r#"fun greet(who: str) -> str {{
    return "hello, {{who}}!";
}}

fun main() {{
    print(greet("{name}"));
}}
"#
    )
}

fn template_lib(name: &str) -> String {
    format!(
        r#"// Library package `{name}`
pub fun greet(who: str) -> str {{
    return "hello, {{who}} from {name}!";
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
        let body = if manifest.package.kind == "lib" {
            template_lib(name)
        } else {
            template_main(name)
        };
        fs::write(&entry_path, body)
            .map_err(|e| format!("failed to write {}: {e}", entry_path.display()))?;
    }
    Ok(())
}

fn cmd_new(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let raw = opts
        .positionals
        .first()
        .ok_or_else(|| "usage: cune new <path>".to_string())?;
    let dir = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        cwd.join(raw)
    };
    // The package name comes from the last path component, so
    // `cune new /tmp/demo`, `cune new apps/demo` and `cune new demo` all work.
    let dir_name = match Path::new(raw).components().next_back() {
        Some(std::path::Component::Normal(part)) => part.to_string_lossy().into_owned(),
        _ => String::new(),
    };
    if !valid_pkg_name(&dir_name) {
        return Err(format!(
            "invalid project name '{raw}' (the last path component must use letters, digits, '_' or '-')"
        ));
    }
    let manifest = if opts.lib {
        Manifest::defaults_lib(&dir_name)
    } else {
        Manifest::defaults(&dir_name)
    };
    create_skeleton(&dir, &dir_name, &manifest, false)?;
    if !opts.quiet {
        println!("Created cune project `{dir_name}` at {}", dir.display());
        println!("Next: cd {raw} && cune run");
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
    let manifest = if opts.lib {
        Manifest::defaults_lib(&name)
    } else {
        Manifest::defaults(&name)
    };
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

fn collect_cn_files_inner(
    dir: &Path,
    exclude: &Path,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !visited.insert(canon) {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = Vec::new();
    for entry_res in fs::read_dir(dir).map_err(|e| format!("failed to read {}: {e}", dir.display()))? {
        let entry = entry_res.map_err(|e| format!("failed to read entry in {}: {e}", dir.display()))?;
        entries.push(entry.path());
    }
    entries.sort();
    for p in entries {
        let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if p.is_dir() {
            if name.starts_with('.') || p == exclude {
                continue;
            }
            collect_cn_files_inner(&p, exclude, visited, out)?;
        } else if p.extension().and_then(|e| e.to_str()) == Some("cn") {
            out.push(p);
        }
    }
    Ok(())
}

fn collect_cn_files(dir: &Path, exclude: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut visited = HashSet::new();
    collect_cn_files_inner(dir, exclude, &mut visited, out)
}

fn hash_file_meta(path: &Path, hasher: &mut DefaultHasher) {
    if let Ok(meta) = fs::metadata(path) {
        meta.len().hash(hasher);
        if let Ok(m) = meta.modified() {
            if let Ok(d) = m.duration_since(std::time::UNIX_EPOCH) {
                d.as_nanos().hash(hasher);
            }
        }
    }
}

fn fingerprint(
    project: &LoadedProject,
    opt_level: &str,
    target_dir: &Path,
    entry: &Path,
    deps: &[pkg::ResolvedDep],
) -> Result<String, String> {
    let mut hasher = DefaultHasher::new();
    VERSION.hash(&mut hasher);
    if let Ok(exe) = env::current_exe() {
        hash_file_meta(&exe, &mut hasher);
    }
    let rt = cunec::find_runtime_lib();
    hash_file_meta(&rt, &mut hasher);
    project.raw.hash(&mut hasher);
    opt_level.hash(&mut hasher);
    project.manifest.package.name.hash(&mut hasher);
    project.manifest.package.entry.hash(&mut hasher);
    // Include entry bytes explicitly in case `entry` points outside `project.root`.
    if let Ok(entry_bytes) = fs::read(entry) {
        entry_bytes.hash(&mut hasher);
    }
    for d in deps {
        d.name.hash(&mut hasher);
        d.version.hash(&mut hasher);
        d.checksum.hash(&mut hasher);
    }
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
    build_project_with_opts(project, release, false, false, quiet, force)
}

pub fn build_project_with_opts(
    project: &LoadedProject,
    release: bool,
    native_cpu: bool,
    fast_math: bool,
    quiet: bool,
    force: bool,
) -> Result<BuildOutput, String> {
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
    let deps = pkg::resolve_all(project, true)?;
    if !deps.is_empty() {
        pkg::write_lockfile(root, &deps)?;
    }
    let fp = format!(
        "{}|n={}|f={}",
        fingerprint(project, &opt_level, &target_dir, &entry, &deps)?,
        native_cpu as u8,
        fast_math as u8
    );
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
    let pkg_map = pkg::pkg_entry_map(&deps);
    let ir = cunec::compile_to_llvm_ir_with_deps(&source, entry.parent(), Some(&entry), &pkg_map)
        .map_err(|e| format!("\n{e}"))?;
    cunec::build_native_from_ir_with_opts(&ir, &bin_path, &opt_level, native_cpu, fast_math)?;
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
    build_project_with_opts(&project, opts.release, opts.native_cpu, opts.fast_math, opts.quiet, opts.force)?;
    Ok(0)
}

fn cmd_run(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let project = load_project(opts.manifest_path.as_deref(), cwd)?;
    let out = build_project_with_opts(&project, opts.release, opts.native_cpu, opts.fast_math, opts.quiet, opts.force)?;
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
    let deps = pkg::resolve_all(&project, true)?;
    let mut pkg_map = pkg::pkg_entry_map(&deps);
    if project.manifest.package.kind == "lib" {
        let entry = project.root.join(&project.manifest.package.entry);
        if entry.is_file() {
            pkg_map.insert(project.manifest.package.name.clone(), entry);
        }
    }
    let source = fs::read_to_string(&entry)
        .map_err(|e| format!("failed to read {}: {e}", entry.display()))?;
    cunec::compile_to_llvm_ir_with_deps(&source, entry.parent(), Some(&entry), &pkg_map)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn format_errors_json(err: &str) -> String {
    let mut items = Vec::new();
    for line in err.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('|') || line.starts_with("  ") {
            continue;
        }
        if let Some((loc, rest)) = trimmed.split_once(": ") {
            if let Some((ls, cs)) = loc.split_once(':') {
                if let (Ok(ln), Ok(col)) = (ls.parse::<usize>(), cs.parse::<usize>()) {
                    items.push(format!(
                        "{{\"line\":{ln},\"col\":{col},\"message\":\"{}\"}}",
                        json_escape(rest)
                    ));
                    continue;
                }
            }
        }
        items.push(format!(
            "{{\"line\":0,\"col\":0,\"message\":\"{}\"}}",
            json_escape(trimmed)
        ));
    }
    format!("{{\"ok\":false,\"errors\":[{}]}}", items.join(","))
}

fn cmd_check(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let started = Instant::now();
    match compile_direct_or_project(opts, cwd) {
        Ok(_) => {
            if opts.json {
                println!("{{\"ok\":true,\"errors\":[]}}");
            } else if !opts.quiet {
                println!("    Finished check in {:.2}s", started.elapsed().as_secs_f64());
            }
            Ok(0)
        }
        Err(e) => {
            if opts.json {
                println!("{}", format_errors_json(&e));
                Ok(1)
            } else {
                Err(e)
            }
        }
    }
}

fn cmd_outline(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let path = if let Some(p) = opts.positionals.first() {
        cwd.join(p)
    } else {
        let project = load_project(opts.manifest_path.as_deref(), cwd)?;
        project.root.join(&project.manifest.package.entry)
    };
    let source = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let text = outline::render_outline(&source)?;
    print!("{text}");
    std::io::stdout().flush().ok();
    Ok(0)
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

    let deps = pkg::resolve_all(&project, true)?;
    let mut pkg_map = pkg::pkg_entry_map(&deps);
    if project.manifest.package.kind == "lib" {
        let entry = project.root.join(&project.manifest.package.entry);
        if entry.is_file() {
            pkg_map.insert(project.manifest.package.name.clone(), entry);
        }
    }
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
                if opts.quiet { print!("test {stem} ... "); }
                println!("FAILED (read error: {e})");
                failed += 1;
                continue;
            }
        };
        let ir = match cunec::compile_to_llvm_ir_with_deps(&source, path.parent(), Some(path), &pkg_map) {
            Ok(ir) => ir,
            Err(e) => {
                if opts.quiet { print!("test {stem} ... "); }
                println!("FAILED (compile error)\n{e}");
                failed += 1;
                continue;
            }
        };
        let bin = tests_out.join(&stem);
        if let Err(e) = cunec::build_native_from_ir_with_opts(&ir, &bin, &opt_level, opts.native_cpu, opts.fast_math) {
            if opts.quiet { print!("test {stem} ... "); }
            println!("FAILED (link error)\n{e}");
            failed += 1;
            continue;
        }
        match Command::new(&bin).output() {
            Ok(out) if out.status.success() => {
                if !opts.quiet {
                    println!("ok ({:.2}s)", started.elapsed().as_secs_f64());
                }
            }
            Ok(out) => {
                failed += 1;
                if opts.quiet { print!("test {stem} ... "); }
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
                if opts.quiet { print!("test {stem} ... "); }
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

fn cmd_fmt(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let files: Vec<PathBuf> = if !opts.positionals.is_empty() {
        let mut list = Vec::new();
        for p in &opts.positionals {
            let path = if Path::new(p).is_absolute() {
                PathBuf::from(p)
            } else {
                cwd.join(p)
            };
            if path.is_dir() {
                collect_cn_files(&path, &path.join("target"), &mut list)?;
            } else if path.is_file() {
                list.push(path);
            } else {
                return Err(format!("file not found: {}", path.display()));
            }
        }
        list
    } else {
        let project = load_project(opts.manifest_path.as_deref(), cwd)?;
        let mut list = Vec::new();
        collect_cn_files(&project.root, &project.root.join("target"), &mut list)?;
        list
    };

    let mut changed = 0usize;
    for path in &files {
        let src = fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let formatted = fmt::format_source(&src);
        if formatted != src {
            changed += 1;
            if opts.check_only {
                println!("needs formatting: {}", path.display());
            } else {
                fs::write(path, formatted)
                    .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
                if !opts.quiet {
                    println!("formatted {}", path.display());
                }
            }
        }
    }
    if opts.check_only && changed > 0 {
        return Ok(1);
    }
    if !opts.quiet && changed == 0 {
        println!("all {} file(s) already formatted", files.len());
    }
    Ok(0)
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
    if m.run.env.is_empty() {
        println!("run.env  : (none)");
    } else {
        let names = m.run.env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>().join(", ");
        println!("run.env  : {names} (values hidden)");
    }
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
        println!("cune {}: toolchain looks good", cunec::release_label());
        Ok(0)
    } else {
        println!("cune {}: {problems} problem(s) found", cunec::release_label());
        Ok(1)
    }
}

fn cmd_add(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let raw_name = opts
        .positionals
        .first()
        .ok_or_else(|| "usage: cune add <name> (--path <dir> | @<version> | --version <ver> | --git <url>)".to_string())?;
    let (name, at_ver) = match raw_name.split_once('@') {
        Some((n, v)) => (n.to_string(), Some(v.to_string())),
        None => (raw_name.clone(), None),
    };
    if !valid_pkg_name(&name) {
        return Err(format!("invalid package name '{name}'"));
    }
    let spec = if let Some(path) = &opts.dep_path {
        DepSpec::Path { path: path.clone() }
    } else if let Some(url) = &opts.dep_git {
        DepSpec::Git {
            url: url.clone(),
            rev: opts.dep_rev.clone(),
            tag: opts.dep_tag.clone(),
            branch: opts.dep_branch.clone(),
        }
    } else if let Some(ver) = opts.dep_version.clone().or(at_ver) {
        DepSpec::Registry { version: ver }
    } else {
        return Err("specify one of --path <dir>, --version <ver> (or name@ver), or --git <url>".to_string());
    };
    let mut project = load_project(opts.manifest_path.as_deref(), cwd)?;
    if let Some((_, existing)) = project.manifest.dependencies.iter_mut().find(|(k, _)| k == &name) {
        *existing = spec.clone();
    } else {
        project.manifest.dependencies.push((name.clone(), spec.clone()));
    }
    let deps = pkg::resolve_all(&project, true)?;
    let rendered = render_manifest(&project.manifest);
    fs::write(&project.manifest_path, rendered)
        .map_err(|e| format!("failed to write {}: {e}", project.manifest_path.display()))?;
    pkg::write_lockfile(&project.root, &deps)?;
    if !opts.quiet {
        if let Some(d) = deps.iter().find(|d| d.name == name) {
            println!("Added {name} v{} ({})", d.version, d.source);
        }
    }
    Ok(0)
}

fn cmd_remove(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let name = opts
        .positionals
        .first()
        .ok_or_else(|| "usage: cune remove <name>".to_string())?;
    let mut project = load_project(opts.manifest_path.as_deref(), cwd)?;
    let before = project.manifest.dependencies.len();
    project.manifest.dependencies.retain(|(k, _)| k != name);
    if project.manifest.dependencies.len() == before {
        return Err(format!("dependency '{name}' is not in {}", project.manifest_path.display()));
    }
    let deps = pkg::resolve_all(&project, false)?;
    fs::write(&project.manifest_path, render_manifest(&project.manifest))
        .map_err(|e| format!("failed to write {}: {e}", project.manifest_path.display()))?;
    pkg::write_lockfile(&project.root, &deps)?;
    if !opts.quiet {
        println!("Removed {name}");
    }
    Ok(0)
}

fn cmd_install(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let project = load_project(opts.manifest_path.as_deref(), cwd)?;
    let deps = pkg::resolve_all(&project, true)?;
    pkg::write_lockfile(&project.root, &deps)?;
    if !opts.quiet {
        if deps.is_empty() {
            println!("No dependencies to install.");
        } else {
            println!("Installed {} package(s):", deps.len());
            for d in &deps {
                println!("  {} v{} ({})", d.name, d.version, d.source);
            }
        }
    }
    Ok(0)
}

fn cmd_list(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    if let Ok(project) = load_project(opts.manifest_path.as_deref(), cwd) {
        let deps = pkg::resolve_all(&project, false).unwrap_or_default();
        println!("project dependencies ({}):", project.manifest.package.name);
        if project.manifest.dependencies.is_empty() {
            println!("  (none)");
        } else {
            for (name, _) in &project.manifest.dependencies {
                if let Some(d) = deps.iter().find(|d| &d.name == name) {
                    println!("  {name} v{} ({}) -> {}", d.version, d.source, d.root.display());
                } else {
                    println!("  {name} (unresolved — run `cune install`)");
                }
            }
        }
    }
    let reg = pkg::list_registry()?;
    println!("local registry ({}):", pkg::registry_dir().display());
    if reg.is_empty() {
        println!("  (empty)");
    } else {
        for (name, vers) in reg {
            println!("  {name}: {}", vers.join(", "));
        }
    }
    Ok(0)
}

fn cmd_publish(opts: &Opts, cwd: &Path) -> Result<i32, String> {
    let project = load_project(opts.manifest_path.as_deref(), cwd)?;
    let dst = pkg::publish_package(&project, opts.force)?;
    if !opts.quiet {
        println!(
            "Published {} v{} to {}",
            project.manifest.package.name,
            project.manifest.package.version,
            dst.display()
        );
    }
    Ok(0)
}

/// Execute a `cune` command line. Returns the process exit code.
pub fn run_cli(args: &[String], cwd: &Path) -> Result<i32, String> {
    let parsed = parse_args(args)?;
    match parsed.command.as_str() {
        "help" => {
            if let Some(topic) = parsed.opts.positionals.first() {
                match command_help(topic) {
                    Some(help) => print!("{help}"),
                    None => {
                        let suggestion = suggest_command(topic)
                            .map(|name| format!(" Did you mean '{name}'?"))
                            .unwrap_or_default();
                        return Err(format!("unknown help topic '{topic}'.{suggestion}"));
                    }
                }
            } else {
                print!("{HELP}");
            }
            Ok(0)
        }
        "version" => {
            println!("cune {} (language edition {})", cunec::release_label(), cunec::LANGUAGE_EDITION);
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
        "outline" => cmd_outline(&parsed.opts, cwd),
        "emit-ll" => cmd_emit_ll(&parsed.opts, cwd),
        "repl" => repl::run_repl(cwd),
        "fmt" => cmd_fmt(&parsed.opts, cwd),
        "test" => cmd_test(&parsed.opts, cwd),
        "add" => cmd_add(&parsed.opts, cwd),
        "remove" | "rm" => cmd_remove(&parsed.opts, cwd),
        "install" => cmd_install(&parsed.opts, cwd),
        "list" | "ls" => cmd_list(&parsed.opts, cwd),
        "publish" => cmd_publish(&parsed.opts, cwd),
        "clean" => cmd_clean(&parsed.opts, cwd),
        "info" => cmd_info(&parsed.opts, cwd),
        "doctor" => cmd_doctor(),
        other => {
            let suggestion = suggest_command(other)
                .map(|name| format!(" Did you mean '{name}'?"))
                .unwrap_or_default();
            Err(format!(
                "unknown command '{other}'.{suggestion} Run `cune help` for the list of commands"
            ))
        }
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
