//! Project manifest (`cune.toml`) parsing for the `cune` build tool.
//!
//! A strict, zero-dependency subset of TOML is supported:
//! `#` comments, `[section]` headers, string keys, string values,
//! string arrays (`["a", "b"]`) and an open `[run.env]` table.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct PackageCfg {
    pub name: String,
    pub version: String,
    pub entry: String,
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
}

impl Manifest {
    pub fn defaults(name: &str) -> Self {
        Manifest {
            package: PackageCfg {
                name: name.to_string(),
                version: "0.1.0".to_string(),
                entry: "src/main.cn".to_string(),
            },
            build: BuildCfg {
                debug_opt_level: "O0".to_string(),
                release_opt_level: "O2".to_string(),
            },
            run: RunCfg { args: Vec::new(), env: Vec::new() },
            test: TestCfg { dir: "tests".to_string() },
        }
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

pub fn parse_manifest(src: &str, default_name: &str) -> Result<Manifest, ConfigError> {
    let mut m = Manifest::defaults(default_name);
    let mut section: Option<String> = None;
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
                "package" | "build" | "run" | "run.env" | "test" => {
                    section = Some(name);
                    continue;
                }
                other => {
                    return Err(err(
                        line_no,
                        format!(
                            "unknown section '[{other}]' (allowed: [package], [build], [run], [run.env], [test])"
                        ),
                    ));
                }
            }
        }
        let Some((raw_key, raw_val)) = split_kv(line) else {
            return Err(err(line_no, format!("expected 'key = value', got '{line}'")));
        };
        let key = raw_key.trim().trim_matches('"').to_string();
        let val = raw_val.trim();
        if key.is_empty() {
            return Err(err(line_no, "empty key"));
        }
        let sec = section.as_deref().unwrap_or("");
        if sec == "run.env" {
            let s = ValueParser::new(val, line_no).parse_string_value()?;
            if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(err(line_no, format!("invalid environment variable name '{key}'")));
            }
            m.run.env.push((key, s));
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
                    "package" => "name, version, entry",
                    "build" => "debug_opt_level, release_opt_level",
                    "run" => "args",
                    "test" => "dir",
                    "run.env" => "any valid environment variable name",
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
