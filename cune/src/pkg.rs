//! Minimal zero-dependency package manager for `cune`.
//!
//! Supports local path dependencies, a local filesystem registry
//! (`$CUNE_HOME/registry/<name>/<version>` or `~/.cune/registry`), and `git`
//! dependencies cached under `$CUNE_HOME/cache/git`.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{load_project, DepSpec, LoadedProject};

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedDep {
    pub name: String,
    pub version: String,
    pub source: String,
    pub root: PathBuf,
    pub entry: PathBuf,
    pub checksum: String,
}

pub fn cune_home() -> PathBuf {
    if let Some(h) = env::var_os("CUNE_HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
        if !home.is_empty() {
            return PathBuf::from(home).join(".cune");
        }
    }
    PathBuf::from(".cune")
}

pub fn registry_dir() -> PathBuf {
    cune_home().join("registry")
}

pub fn git_cache_dir() -> PathBuf {
    cune_home().join("cache").join("git")
}

fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

pub fn fnv64_str(s: &str) -> String {
    format!("{:016x}", fnv1a_update(0xcbf2_9ce4_8422_2325, s.as_bytes()))
}

fn collect_pkg_files(
    base: &Path,
    dir: &Path,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !visited.insert(canon) {
        return Ok(());
    }
    let mut entries = Vec::new();
    for entry_res in fs::read_dir(dir).map_err(|e| format!("failed to read {}: {e}", dir.display()))? {
        let entry = entry_res.map_err(|e| format!("failed to read entry in {}: {e}", dir.display()))?;
        entries.push(entry.path());
    }
    entries.sort();
    for p in entries {
        let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if p.is_dir() {
            if name.starts_with('.') || name == "target" {
                continue;
            }
            collect_pkg_files(base, &p, visited, out)?;
        } else if name == "cune.toml" || p.extension().and_then(|e| e.to_str()) == Some("cn") {
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, p));
        }
    }
    Ok(())
}

/// Deterministic content digest over `cune.toml` and all `.cn` files in a package.
pub fn dir_digest(dir: &Path) -> Result<String, String> {
    let mut visited = HashSet::new();
    let mut files = Vec::new();
    collect_pkg_files(dir, dir, &mut visited, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (rel, path) in files {
        h = fnv1a_update(h, rel.as_bytes());
        h = fnv1a_update(h, &[0]);
        let bytes = fs::read(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        h = fnv1a_update(h, &bytes);
        h = fnv1a_update(h, &[0xff]);
    }
    Ok(format!("fnv64:{h:016x}"))
}

fn ensure_git_checkout(
    name: &str,
    url: &str,
    rev: Option<&str>,
    tag: Option<&str>,
    branch: Option<&str>,
    fetch: bool,
) -> Result<PathBuf, String> {
    let key = format!("{url}|{}|{}|{}", rev.unwrap_or(""), tag.unwrap_or(""), branch.unwrap_or(""));
    let dest = git_cache_dir().join(format!("{name}-{}", fnv64_str(&key)));
    if !dest.join("cune.toml").is_file() {
        if !fetch {
            return Err(format!(
                "git dependency '{name}' ({url}) is not cached; run `cune install`"
            ));
        }
        fs::create_dir_all(git_cache_dir())
            .map_err(|e| format!("failed to create {}: {e}", git_cache_dir().display()))?;
        if dest.exists() {
            fs::remove_dir_all(&dest)
                .map_err(|e| format!("failed to clean {}: {e}", dest.display()))?;
        }
        let mut cmd = Command::new("git");
        cmd.args(["clone", "--quiet"]);
        if let Some(b) = branch {
            cmd.args(["--depth", "1", "--branch", b]);
        } else if let Some(t) = tag {
            cmd.args(["--depth", "1", "--branch", t]);
        } else if rev.is_none() {
            cmd.args(["--depth", "1"]);
        }
        cmd.arg(url).arg(&dest);
        let out = cmd.output().map_err(|e| format!("failed to invoke git: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git clone failed for '{name}' ({url}):\n{}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        if let Some(r) = rev {
            let co = Command::new("git")
                .current_dir(&dest)
                .args(["checkout", "--quiet", r])
                .output()
                .map_err(|e| format!("failed to invoke git checkout: {e}"))?;
            if !co.status.success() {
                return Err(format!(
                    "git checkout '{r}' failed for '{name}':\n{}",
                    String::from_utf8_lossy(&co.stderr).trim()
                ));
            }
        }
    }
    Ok(dest)
}

fn resolve_dep_dir(
    declaring_root: &Path,
    name: &str,
    spec: &DepSpec,
    fetch_git: bool,
) -> Result<(PathBuf, String), String> {
    match spec {
        DepSpec::Path { path } => {
            let p = Path::new(path);
            let dir = if p.is_absolute() {
                p.to_path_buf()
            } else {
                declaring_root.join(p)
            };
            let canon = fs::canonicalize(&dir)
                .map_err(|e| format!("dependency '{name}': path '{}' not found: {e}", dir.display()))?;
            Ok((canon.clone(), format!("path:{path}")))
        }
        DepSpec::Registry { version } => {
            let dir = registry_dir().join(name).join(version);
            if !dir.join("cune.toml").is_file() {
                return Err(format!(
                    "dependency '{name}@{version}' not found in local registry ({})",
                    registry_dir().display()
                ));
            }
            Ok((dir, format!("registry:{version}")))
        }
        DepSpec::Git { url, rev, tag, branch } => {
            let dir = ensure_git_checkout(
                name,
                url,
                rev.as_deref(),
                tag.as_deref(),
                branch.as_deref(),
                fetch_git,
            )?;
            let src = if let Some(r) = rev {
                format!("git:{url}#{r}")
            } else if let Some(t) = tag {
                format!("git:{url}#tag={t}")
            } else if let Some(b) = branch {
                format!("git:{url}#branch={b}")
            } else {
                format!("git:{url}")
            };
            Ok((dir, src))
        }
    }
}

/// Resolve all direct and transitive dependencies of `project`.
pub fn resolve_all(project: &LoadedProject, fetch_git: bool) -> Result<Vec<ResolvedDep>, String> {
    let mut resolved: BTreeMap<String, ResolvedDep> = BTreeMap::new();
    let mut queue: VecDeque<(PathBuf, String, DepSpec)> = VecDeque::new();
    for (name, spec) in &project.manifest.dependencies {
        queue.push_back((project.root.clone(), name.clone(), spec.clone()));
    }

    while let Some((decl_root, name, spec)) = queue.pop_front() {
        let (dep_root, source) = resolve_dep_dir(&decl_root, &name, &spec, fetch_git)?;
        let dep_proj = load_project(Some(&dep_root.join("cune.toml")), &dep_root)?;
        if let DepSpec::Registry { version } = &spec {
            if dep_proj.manifest.package.version != *version {
                return Err(format!(
                    "registry package '{name}' at {} has version '{}', expected '{version}'",
                    dep_root.display(),
                    dep_proj.manifest.package.version
                ));
            }
        }
        let entry = dep_root.join(&dep_proj.manifest.package.entry);
        if !entry.is_file() {
            return Err(format!(
                "dependency '{name}' entry file not found: {}",
                entry.display()
            ));
        }
        let checksum = dir_digest(&dep_root)?;
        if let Some(prev) = resolved.get(&name) {
            if prev.checksum != checksum || prev.version != dep_proj.manifest.package.version {
                return Err(format!(
                    "conflicting versions of dependency '{name}': {} ({}) vs {} ({})",
                    prev.version, prev.source, dep_proj.manifest.package.version, source
                ));
            }
            continue;
        }
        for (sub_name, sub_spec) in &dep_proj.manifest.dependencies {
            queue.push_back((dep_root.clone(), sub_name.clone(), sub_spec.clone()));
        }
        resolved.insert(
            name.clone(),
            ResolvedDep {
                name,
                version: dep_proj.manifest.package.version,
                source,
                root: dep_root,
                entry,
                checksum,
            },
        );
    }

    Ok(resolved.into_values().collect())
}

pub fn pkg_entry_map(deps: &[ResolvedDep]) -> std::collections::HashMap<String, PathBuf> {
    deps.iter()
        .map(|d| (d.name.clone(), d.entry.clone()))
        .collect()
}

pub fn write_lockfile(root: &Path, deps: &[ResolvedDep]) -> Result<(), String> {
    let lock_path = root.join("cune.lock");
    if deps.is_empty() {
        if lock_path.exists() {
            fs::remove_file(&lock_path)
                .map_err(|e| format!("failed to remove {}: {e}", lock_path.display()))?;
        }
        return Ok(());
    }
    let mut out = String::from("# Generated by `cune` — do not edit by hand.\n");
    for d in deps {
        out.push_str("\n[[package]]\n");
        out.push_str(&format!("name = \"{}\"\n", d.name));
        out.push_str(&format!("version = \"{}\"\n", d.version));
        out.push_str(&format!("source = \"{}\"\n", d.source.replace('\\', "\\\\").replace('"', "\\\"")));
        out.push_str(&format!("checksum = \"{}\"\n", d.checksum));
    }
    fs::write(&lock_path, out)
        .map_err(|e| format!("failed to write {}: {e}", lock_path.display()))
}

pub fn list_registry() -> Result<Vec<(String, Vec<String>)>, String> {
    let reg = registry_dir();
    if !reg.is_dir() {
        return Ok(Vec::new());
    }
    let mut pkgs = Vec::new();
    for ent in fs::read_dir(&reg).map_err(|e| format!("failed to read {}: {e}", reg.display()))? {
        let ent = ent.map_err(|e| format!("failed to read registry entry: {e}"))?;
        let p = ent.path();
        if !p.is_dir() {
            continue;
        }
        let pkg_name = ent.file_name().to_string_lossy().into_owned();
        let mut versions = Vec::new();
        for vent in fs::read_dir(&p).map_err(|e| format!("failed to read {}: {e}", p.display()))? {
            let vent = vent.map_err(|e| format!("failed to read version entry: {e}"))?;
            if vent.path().join("cune.toml").is_file() {
                versions.push(vent.file_name().to_string_lossy().into_owned());
            }
        }
        versions.sort();
        if !versions.is_empty() {
            pkgs.push((pkg_name, versions));
        }
    }
    pkgs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(pkgs)
}

fn copy_dir_filtered(src_base: &Path, src: &Path, dst_base: &Path) -> Result<(), String> {
    let mut visited = HashSet::new();
    let mut files = Vec::new();
    collect_pkg_files(src_base, src, &mut visited, &mut files)?;
    for (rel, path) in files {
        let target = dst_base.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        fs::copy(&path, &target)
            .map_err(|e| format!("failed to copy {} -> {}: {e}", path.display(), target.display()))?;
    }
    Ok(())
}

/// Publish a package into the local registry (`$CUNE_HOME/registry/<name>/<version>`).
pub fn publish_package(project: &LoadedProject, force: bool) -> Result<PathBuf, String> {
    let name = &project.manifest.package.name;
    let ver = &project.manifest.package.version;
    let entry = project.root.join(&project.manifest.package.entry);
    if !entry.is_file() {
        return Err(format!("entry file not found: {}", entry.display()));
    }
    let dst = registry_dir().join(name).join(ver);
    if dst.exists() {
        if !force {
            return Err(format!(
                "package '{name}@{ver}' is already published at {} (use --force to overwrite)",
                dst.display()
            ));
        }
        fs::remove_dir_all(&dst)
            .map_err(|e| format!("failed to replace {}: {e}", dst.display()))?;
    }
    fs::create_dir_all(&dst)
        .map_err(|e| format!("failed to create {}: {e}", dst.display()))?;
    copy_dir_filtered(&project.root, &project.root, &dst)?;
    Ok(dst)
}
