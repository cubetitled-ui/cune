//! Project manifest (`cune.toml`) parsing for the `cune` build tool.
//!
//! A strict, zero-dependency subset of TOML is supported:
//! `#` comments, `[section]` headers, string keys, string values,
//! string arrays (`["a", "b"]`) and an open `[run.env]` table.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct PackageCfg {
    pub name: String,
    pub version: String,
    pub entry: String,
    pub kind: String, // "bin" | "lib"
}

#[derive(Debug, Clone, PartialEq)]
pub enum DepSpec {
    Registry { version: String },
    Path { path: String },
    Git {
        url: String,
        rev: Option<String>,
        tag: Option<String>,
        branch: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuildCfg {
    pub debug_opt_level: String,
    pub release_opt_level: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunCfg {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TestCfg {
    pub dir: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub package: PackageCfg,
    pub build: BuildCfg,
    pub run: RunCfg,
    pub test: TestCfg,
    pub dependencies: Vec<(String, DepSpec)>,
}

impl Manifest {
    pub fn defaults(name: &str) -> Self {
        Manifest {
            package: PackageCfg {
                name: name.to_string(),
                version: "0.1.0".to_string(),
                entry: "src/main.cn".to_string(),
                kind: "bin".to_string(),
            },
            build: BuildCfg {
                debug_opt_level: "O0".to_string(),
                release_opt_level: "O2".to_string(),
            },
            run: RunCfg { args: Vec::new(), env: Vec::new() },
            test: TestCfg { dir: "tests".to_string() },
            dependencies: Vec::new(),
        }
    }

    pub fn defaults_lib(name: &str) -> Self {
        let mut m = Self::defaults(name);
        m.package.kind = "lib".to_string();
        m.package.entry = "src/lib.cn".to_string();
        m
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "{}", self.message)
        } else {
            write!(f, "line {}: {}", self.line, self.message)
        }
    }
}

fn err(line: usize, msg: impl Into<String>) -> ConfigError {
    ConfigError { line, message: msg.into() }
}

fn valid_opt_level(s: &str) -> bool {
    matches!(s, "O0" | "O1" | "O2" | "O3")
}

fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_str = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'#' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

/// Parser cursor over a single value (string or array of strings).
struct ValueParser<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
}

impl<'a> ValueParser<'a> {
    fn new(src: &'a str, line: usize) -> Self {
        ValueParser { src, pos: 0, line }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.rest().as_bytes().first() {
            if *b == b' ' || *b == b'\t' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, ConfigError> {
        self.skip_ws();
        let r = self.rest();
        if !r.starts_with('"') {
            return Err(err(self.line, format!("expected string literal, got '{}'", r.trim())));
        }
        let mut out = String::new();
        let mut chars = r.char_indices().skip(1);
        let mut consumed = 0usize;
        let mut closed = false;
        while let Some((idx, ch)) = chars.next() {
            match ch {
                '"' => {
                    consumed = idx + 1;
                    closed = true;
                    break;
                }
                '\\' => match chars.next() {
                    Some((_, 'n')) => out.push('\n'),
                    Some((_, 't')) => out.push('\t'),
                    Some((_, 'r')) => out.push('\r'),
                    Some((_, '"')) => out.push('"'),
                    Some((_, '\\')) => out.push('\\'),
                    Some((_, other)) => {
                        return Err(err(self.line, format!("unknown escape '\\{other}' in string")));
                    }
                    None => return Err(err(self.line, "unterminated string literal")),
                },
                other => out.push(other),
            }
        }
        if !closed {
            return Err(err(self.line, "unterminated string literal"));
        }
        self.pos += consumed;
        Ok(out)
    }

    fn parse_string_array(&mut self) -> Result<Vec<String>, ConfigError> {
        self.skip_ws();
        if !self.rest().starts_with('[') {
            return Err(err(self.line, "expected array of strings, e.g. [\"a\", \"b\"]"));
        }
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.rest().starts_with(']') {
                self.pos += 1;
                break;
            }
            items.push(self.parse_string()?);
            self.skip_ws();
            if self.rest().starts_with(',') {
                self.pos += 1;
            } else if self.rest().starts_with(']') {
                self.pos += 1;
                break;
            } else {
                return Err(err(self.line, "expected ',' or ']' in array"));
            }
        }
        self.finish()?;
        Ok(items)
    }

    fn parse_string_value(&mut self) -> Result<String, ConfigError> {
        let s = self.parse_string()?;
        self.finish()?;
        Ok(s)
    }

    fn parse_inline_table(&mut self) -> Result<Vec<(String, String)>, ConfigError> {
        self.skip_ws();
        if !self.rest().starts_with('{') {
            return Err(err(self.line, "expected inline table '{ ... }'"));
        }
        self.pos += 1;
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        loop {
            self.skip_ws();
            if self.rest().starts_with('}') {
                self.pos += 1;
                break;
            }
            let r = self.rest();
            let key = if r.starts_with('"') {
                self.parse_string()?
            } else {
                let len = r
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
                    .count();
                if len == 0 {
                    return Err(err(self.line, "expected key in inline table"));
                }
                let k = r[..len].to_string();
                self.pos += len;
                k
            };
            self.skip_ws();
            if !self.rest().starts_with('=') {
                return Err(err(self.line, format!("expected '=' after key '{key}' in inline table")));
            }
            self.pos += 1;
            let val = self.parse_string()?;
            if !seen.insert(key.clone()) {
                return Err(err(self.line, format!("duplicate key '{key}' in inline table")));
            }
            entries.push((key, val));
            self.skip_ws();
            if self.rest().starts_with(',') {
                self.pos += 1;
            } else if self.rest().starts_with('}') {
                self.pos += 1;
                break;
            } else {
                return Err(err(self.line, "expected ',' or '}' in inline table"));
            }
        }
        self.finish()?;
        Ok(entries)
    }

    fn finish(&self) -> Result<(), ConfigError> {
        let left = self.rest().trim();
        if !left.is_empty() {
            return Err(err(self.line, format!("unexpected trailing input '{left}'")));
        }
        Ok(())
    }
}

/// Split `key = value` at the first `=` outside of quotes.
fn split_kv(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut in_str = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'=' {
            return Some((&s[..i], &s[i + 1..]));
        }
    }
    None
}

fn valid_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn parse_key(raw_key: &str, line_no: usize) -> Result<String, ConfigError> {
    let k = raw_key.trim();
    if k.is_empty() {
        return Err(err(line_no, "empty key"));
    }
    if k.starts_with('"') {
        let mut p = ValueParser::new(k, line_no);
        let parsed = p.parse_string_value()?;
        if parsed.is_empty() {
            return Err(err(line_no, "empty key"));
        }
        return Ok(parsed);
    }
    if k.contains('"') {
        return Err(err(line_no, format!("invalid quote in key '{k}'")));
    }
    Ok(k.to_string())
}

fn parse_dep_spec(val: &str, line_no: usize) -> Result<DepSpec, ConfigError> {
    let t = val.trim();
    if t.starts_with('"') {
        let version = ValueParser::new(t, line_no).parse_string_value()?;
        if version.is_empty() {
            return Err(err(line_no, "dependency version cannot be empty"));
        }
        return Ok(DepSpec::Registry { version });
    }
    if t.starts_with('{') {
        let entries = ValueParser::new(t, line_no).parse_inline_table()?;
        let mut path: Option<String> = None;
        let mut version: Option<String> = None;
        let mut git: Option<String> = None;
        let mut rev: Option<String> = None;
        let mut tag: Option<String> = None;
        let mut branch: Option<String> = None;
        for (k, v) in entries {
            match k.as_str() {
                "path" => path = Some(v),
                "version" => version = Some(v),
                "git" => git = Some(v),
                "rev" => rev = Some(v),
                "tag" => tag = Some(v),
                "branch" => branch = Some(v),
                other => {
                    return Err(err(
                        line_no,
                        format!("unknown dependency option '{other}' (allowed: version, path, git, rev, tag, branch)"),
                    ));
                }
            }
        }
        let sources = (path.is_some() as u8) + (git.is_some() as u8) + (version.is_some() as u8);
        if sources == 0 {
            return Err(err(line_no, "dependency must specify one of 'path', 'version', or 'git'"));
        }
        if path.is_some() && git.is_some() {
            return Err(err(line_no, "dependency cannot specify both 'path' and 'git'"));
        }
        if let Some(p) = path {
            if p.is_empty() {
                return Err(err(line_no, "dependency path cannot be empty"));
            }
            return Ok(DepSpec::Path { path: p });
        }
        if let Some(url) = git {
            if url.is_empty() {
                return Err(err(line_no, "dependency git URL cannot be empty"));
            }
            return Ok(DepSpec::Git { url, rev, tag, branch });
        }
        let v = version.unwrap();
        if v.is_empty() {
            return Err(err(line_no, "dependency version cannot be empty"));
        }
        return Ok(DepSpec::Registry { version: v });
    }
    Err(err(
        line_no,
        format!("expected version string or inline table for dependency, got '{t}'"),
    ))
}

pub fn parse_manifest(src: &str, default_name: &str) -> Result<Manifest, ConfigError> {
    let mut m = Manifest::defaults(default_name);
    let mut section: Option<String> = None;
    let mut seen_sections: HashSet<String> = HashSet::new();
    let mut seen_keys: HashSet<(String, String)> = HashSet::new();
    let mut pkg_name_set = false;

    for (idx, raw_line) in src.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') {
                return Err(err(line_no, format!("invalid section header '{line}'")));
            }
            let name = line[1..line.len() - 1].trim().to_string();
            match name.as_str() {
                "package" | "build" | "run" | "run.env" | "test" | "dependencies" => {
                    if !seen_sections.insert(name.clone()) {
                        return Err(err(line_no, format!("duplicate section '[{name}]'")));
                    }
                    section = Some(name);
                    continue;
                }
                other => {
                    return Err(err(
                        line_no,
                        format!(
                            "unknown section '[{other}]' (allowed: [package], [build], [run], [run.env], [test], [dependencies])"
                        ),
                    ));
                }
            }
        }
        let Some((raw_key, raw_val)) = split_kv(line) else {
            return Err(err(line_no, format!("expected 'key = value', got '{line}'")));
        };
        let key = parse_key(raw_key, line_no)?;
        let val = raw_val.trim();
        let sec = section.as_deref().unwrap_or("");
        if !sec.is_empty() && !seen_keys.insert((sec.to_string(), key.clone())) {
            return Err(err(line_no, format!("duplicate key '{key}' in [{sec}]")));
        }
        if sec == "run.env" {
            let s = ValueParser::new(val, line_no).parse_string_value()?;
            if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(err(line_no, format!("invalid environment variable name '{key}'")));
            }
            m.run.env.push((key, s));
            continue;
        }
        if sec == "dependencies" {
            if !valid_ident(&key) {
                return Err(err(
                    line_no,
                    format!("invalid dependency name '{key}' (use letters, digits, '_' or '-')"),
                ));
            }
            let spec = parse_dep_spec(val, line_no)?;
            m.dependencies.push((key, spec));
            continue;
        }
        match (sec, key.as_str()) {
            ("package", "name") => {
                let s = ValueParser::new(val, line_no).parse_string_value()?;
                if !valid_ident(&s) {
                    return Err(err(
                        line_no,
                        format!("invalid package name '{s}' (use letters, digits, '_' or '-')"),
                    ));
                }
                m.package.name = s;
                pkg_name_set = true;
            }
            ("package", "version") => {
                let s = ValueParser::new(val, line_no).parse_string_value()?;
                if s.is_empty() {
                    return Err(err(line_no, "package version cannot be empty"));
                }
                m.package.version = s;
            }
            ("package", "entry") => {
                let s = ValueParser::new(val, line_no).parse_string_value()?;
                if s.is_empty() {
                    return Err(err(line_no, "package entry cannot be empty"));
                }
                m.package.entry = s;
            }
            ("package", "kind") => {
                let s = ValueParser::new(val, line_no).parse_string_value()?;
                if s != "bin" && s != "lib" {
                    return Err(err(
                        line_no,
                        format!("invalid package kind '{s}' (expected \"bin\" or \"lib\")"),
                    ));
                }
                m.package.kind = s;
            }
            ("build", "debug_opt_level") => {
                let s = ValueParser::new(val, line_no).parse_string_value()?;
                if !valid_opt_level(&s) {
                    return Err(err(
                        line_no,
                        format!("invalid optimisation level '{s}' (expected O0, O1, O2 or O3)"),
                    ));
                }
                m.build.debug_opt_level = s;
            }
            ("build", "release_opt_level") => {
                let s = ValueParser::new(val, line_no).parse_string_value()?;
                if !valid_opt_level(&s) {
                    return Err(err(
                        line_no,
                        format!("invalid optimisation level '{s}' (expected O0, O1, O2 or O3)"),
                    ));
                }
                m.build.release_opt_level = s;
            }
            ("run", "args") => {
                m.run.args = ValueParser::new(val, line_no).parse_string_array()?;
            }
            ("test", "dir") => {
                let s = ValueParser::new(val, line_no).parse_string_value()?;
                if s.is_empty() {
                    return Err(err(line_no, "test dir cannot be empty"));
                }
                m.test.dir = s;
            }
            ("", _) => {
                return Err(err(
                    line_no,
                    format!("key '{key}' must be inside a section (e.g. [package])"),
                ));
            }
            (s, k) => {
                let allowed = match s {
                    "package" => "name, version, entry, kind",
                    "build" => "debug_opt_level, release_opt_level",
                    "run" => "args",
                    "test" => "dir",
                    "run.env" => "any valid environment variable name",
                    "dependencies" => "package = \"ver\" | { path = \"...\" } | { git = \"...\" }",
                    _ => "",
                };
                return Err(err(
                    line_no,
                    format!("unknown key '{k}' in [{s}] (allowed: {allowed})"),
                ));
            }
        }
    }
    let _ = pkg_name_set;
    Ok(m)
}

/// Serialize a manifest back to `cune.toml` text.
pub fn render_manifest(m: &Manifest) -> String {
    fn quote(s: &str) -> String {
        let mut out = String::from("\"");
        for ch in s.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '\r' => out.push_str("\\r"),
                other => out.push(other),
            }
        }
        out.push('"');
        out
    }
    fn quote_list(xs: &[String]) -> String {
        let parts: Vec<String> = xs.iter().map(|x| quote(x)).collect();
        format!("[{}]", parts.join(", "))
    }
    let mut s = String::new();
    s.push_str("[package]\n");
    s.push_str(&format!("name = {}\n", quote(&m.package.name)));
    s.push_str(&format!("version = {}\n", quote(&m.package.version)));
    s.push_str(&format!("entry = {}\n", quote(&m.package.entry)));
    if m.package.kind != "bin" {
        s.push_str(&format!("kind = {}\n", quote(&m.package.kind)));
    }
    s.push_str("\n[build]\n");
    s.push_str(&format!("debug_opt_level = {}\n", quote(&m.build.debug_opt_level)));
    s.push_str(&format!("release_opt_level = {}\n", quote(&m.build.release_opt_level)));
    s.push_str("\n[run]\n");
    s.push_str(&format!("args = {}\n", quote_list(&m.run.args)));
    if !m.run.env.is_empty() {
        s.push_str("\n[run.env]\n");
        for (k, v) in &m.run.env {
            s.push_str(&format!("{k} = {}\n", quote(v)));
        }
    }
    s.push_str("\n[test]\n");
    s.push_str(&format!("dir = {}\n", quote(&m.test.dir)));
    if !m.dependencies.is_empty() {
        s.push_str("\n[dependencies]\n");
        for (k, spec) in &m.dependencies {
            match spec {
                DepSpec::Registry { version } => {
                    s.push_str(&format!("{k} = {}\n", quote(version)));
                }
                DepSpec::Path { path } => {
                    s.push_str(&format!("{k} = {{ path = {} }}\n", quote(path)));
                }
                DepSpec::Git { url, rev, tag, branch } => {
                    let mut parts = vec![format!("git = {}", quote(url))];
                    if let Some(r) = rev {
                        parts.push(format!("rev = {}", quote(r)));
                    }
                    if let Some(t) = tag {
                        parts.push(format!("tag = {}", quote(t)));
                    }
                    if let Some(b) = branch {
                        parts.push(format!("branch = {}", quote(b)));
                    }
                    s.push_str(&format!("{k} = {{ {} }}\n", parts.join(", ")));
                }
            }
        }
    }
    s
}

/// Locate `cune.toml` starting at `start`, walking up parent directories.
pub fn find_manifest(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        let cand = dir.join("cune.toml");
        if cand.is_file() {
            return Some(cand);
        }
        cur = dir.parent();
    }
    None
}

pub struct LoadedProject {
    pub manifest_path: PathBuf,
    pub root: PathBuf,
    pub manifest: Manifest,
    pub raw: String,
}

/// Load `cune.toml` (or use `--manifest-path`) and resolve its root directory.
pub fn load_project(explicit_manifest: Option<&Path>, cwd: &Path) -> Result<LoadedProject, String> {
    let manifest_path = match explicit_manifest {
        Some(p) => {
            let p = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
            if !p.is_file() {
                return Err(format!("manifest not found: {}", p.display()));
            }
            p
        }
        None => find_manifest(cwd).ok_or_else(|| {
            "could not find `cune.toml` in this directory or any parent directory (run `cune init` or `cune new <name>`)".to_string()
        })?,
    };
    let root = manifest_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    let default_name = root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| valid_ident(s))
        .unwrap_or_else(|| "app".to_string());
    let manifest = parse_manifest(&raw, &default_name)
        .map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    Ok(LoadedProject { manifest_path, root, manifest, raw })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_manifest() {
        let src = r#"
# project config
[package]
name = "demo-app"
version = "1.2.3"
entry = "src/app.cn"

[build]
debug_opt_level = "O1"
release_opt_level = "O3"

[run]
args = ["--verbose", "hello world"]

[run.env]
APP_MODE = "test"
GREETING = "hi\tcune" # trailing comment

[test]
dir = "spec"
"#;
        let m = parse_manifest(src, "fallback").unwrap();
        assert_eq!(m.package.name, "demo-app");
        assert_eq!(m.package.version, "1.2.3");
        assert_eq!(m.package.entry, "src/app.cn");
        assert_eq!(m.build.debug_opt_level, "O1");
        assert_eq!(m.build.release_opt_level, "O3");
        assert_eq!(m.run.args, vec!["--verbose", "hello world"]);
        assert_eq!(
            m.run.env,
            vec![
                ("APP_MODE".to_string(), "test".to_string()),
                ("GREETING".to_string(), "hi\tcune".to_string())
            ]
        );
        assert_eq!(m.test.dir, "spec");
    }

    #[test]
    fn defaults_apply_when_empty() {
        let m = parse_manifest("", "myproj").unwrap();
        assert_eq!(m.package.name, "myproj");
        assert_eq!(m.package.version, "0.1.0");
        assert_eq!(m.package.entry, "src/main.cn");
        assert_eq!(m.build.debug_opt_level, "O0");
        assert_eq!(m.build.release_opt_level, "O2");
        assert!(m.run.args.is_empty());
        assert!(m.run.env.is_empty());
        assert_eq!(m.test.dir, "tests");
    }

    #[test]
    fn rejects_unknown_section_and_key() {
        let e = parse_manifest("[deps]\nfoo = \"1\"\n", "x").unwrap_err();
        assert!(e.message.contains("unknown section"), "{e}");
        let e = parse_manifest("[package]\nfoo = \"x\"\n", "x").unwrap_err();
        assert!(e.message.contains("unknown key 'foo'"), "{e}");
        let e = parse_manifest("name = \"x\"\n", "x").unwrap_err();
        assert!(e.message.contains("must be inside a section"), "{e}");
    }

    #[test]
    fn rejects_bad_values_with_line_numbers() {
        let e = parse_manifest("[build]\nrelease_opt_level = \"O9\"\n", "x").unwrap_err();
        assert_eq!(e.line, 2);
        assert!(e.message.contains("invalid optimisation level"), "{e}");

        let e = parse_manifest("[package]\nname = \"bad name\"\n", "x").unwrap_err();
        assert!(e.message.contains("invalid package name"), "{e}");

        let e = parse_manifest("[run]\nargs = [\"a\" \"b\"]\n", "x").unwrap_err();
        assert!(e.message.contains("expected ',' or ']'"), "{e}");

        let e = parse_manifest("[package]\nname = \"unterminated\n", "x").unwrap_err();
        assert!(e.message.contains("unterminated string"), "{e}");

        let e = parse_manifest("[package]\nfoo\" = \"x\"\n", "x").unwrap_err();
        assert!(
            e.message.contains("invalid quote in key") || e.message.contains("expected 'key = value'"),
            "{e}"
        );

        let e = parse_manifest("[package]\nname = \"a\"\nname = \"b\"\n", "x").unwrap_err();
        assert!(e.message.contains("duplicate key"), "{e}");

        let e = parse_manifest("[package]\n[package]\n", "x").unwrap_err();
        assert!(e.message.contains("duplicate section"), "{e}");
    }

    #[test]
    fn parses_dependencies_and_lib_kind() {
        let src = r#"[package]
name = "demo"
version = "0.2.0"
entry = "src/lib.cn"
kind = "lib"

[dependencies]
local = { path = "../local" }
reg = "1.0.0"
repo = { git = "https://example.com/repo.git", tag = "v1.0.0" }
"#;
        let m = parse_manifest(src, "x").unwrap();
        assert_eq!(m.package.kind, "lib");
        assert_eq!(m.dependencies.len(), 3);
        let rendered = render_manifest(&m);
        assert_eq!(parse_manifest(&rendered, "y").unwrap(), m);
    }

    #[test]
    fn round_trips_render() {
        let src = r#"[package]
name = "rt"
version = "0.1.0"
entry = "src/main.cn"

[build]
debug_opt_level = "O0"
release_opt_level = "O2"

[run]
args = ["a", "b c"]

[run.env]
KEY = "val"

[test]
dir = "tests"
"#;
        let m = parse_manifest(src, "x").unwrap();
        let rendered = render_manifest(&m);
        let again = parse_manifest(&rendered, "y").unwrap();
        assert_eq!(m, again);
    }
}
