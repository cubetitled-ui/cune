pub mod ast;
pub mod generics;
pub mod lexer;
pub mod llvm_codegen;
pub mod parser;
pub mod sema;

/// Version of the normative language specification implemented by this compiler.
/// It changes only for breaking language or standard-library changes.
pub const LANGUAGE_EDITION: u32 = 1;

/// Canonical release code: `YY.N<letter>`, for example `26.1a`.
/// The language edition is intentionally not part of this code.
pub const RELEASE_CODE: &str = "26.1a";

/// Optional human-readable name of the current release.
/// It may change between releases or stay the same; it does not affect identity.
pub const RELEASE_NAME: &str = "Uruk";

/// Value of a lowercase release letter: `a=1`, `b=2`, ..., `z=26`.
pub fn release_letter_number(ch: char) -> Option<u32> {
    if !ch.is_ascii_lowercase() {
        return None;
    }
    Some(ch as u32 - 'a' as u32 + 1)
}

/// Parse a release code into `(YY, N, letter)`.
/// The code has the form `YY.N<letter>`, with `N` in `1..=10` and a lowercase letter.
pub fn parse_release_code(code: &str) -> Option<(u32, u32, char)> {
    let (year_s, rest) = code.split_once('.')?;
    if year_s.len() != 2 || !year_s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let letter_pos = rest.find(|c: char| c.is_ascii_alphabetic())?;
    let (number_s, letter_s) = rest.split_at(letter_pos);
    if number_s.is_empty() || !number_s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let number: u32 = number_s.parse().ok()?;
    if !(1..=10).contains(&number) {
        return None;
    }
    let mut letters = letter_s.chars();
    let letter = letters.next()?;
    if letters.next().is_some() || !letter.is_ascii_lowercase() {
        return None;
    }
    Some((year_s.parse().ok()?, number, letter))
}

/// Cargo-compatible numeric version derived from `RELEASE_CODE`:
/// `26.1a` -> `26.1.1`, `26.1b` -> `26.1.2`, `26.10z` -> `26.10.26`.
pub fn release_cargo_version(code: &str) -> Option<String> {
    let (year, number, letter) = parse_release_code(code)?;
    Some(format!("{year}.{number}.{}", release_letter_number(letter)?))
}

/// Human-facing release label, for example `26.1a "Uruk"` or just `26.1a`.
pub fn release_label() -> String {
    if RELEASE_NAME.is_empty() {
        RELEASE_CODE.to_string()
    } else {
        format!("{} \"{}\"", RELEASE_CODE, RELEASE_NAME)
    }
}

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatPart {
    Lit(String),
    Int,
    Float,
    FixedFloat(usize),
    Str,
}

/// Parse a printf-style template for the built-in `format(template, ...)` function.
/// Supported specifiers: `%%`, `%d`, `%s`, `%f`, `%.Nf` (0 <= N <= 20).
pub fn parse_format_template(template: &str) -> Result<Vec<FormatPart>, String> {
    let chars: Vec<char> = template.chars().collect();
    let mut parts: Vec<FormatPart> = Vec::new();
    let mut lit = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch != '%' {
            lit.push(ch);
            i += 1;
            continue;
        }
        if i + 1 >= chars.len() {
            return Err("trailing '%' in format template".to_string());
        }
        let next = chars[i + 1];
        match next {
            '%' => {
                lit.push('%');
                i += 2;
            }
            'd' => {
                if !lit.is_empty() {
                    parts.push(FormatPart::Lit(std::mem::take(&mut lit)));
                }
                parts.push(FormatPart::Int);
                i += 2;
            }
            's' => {
                if !lit.is_empty() {
                    parts.push(FormatPart::Lit(std::mem::take(&mut lit)));
                }
                parts.push(FormatPart::Str);
                i += 2;
            }
            'f' => {
                if !lit.is_empty() {
                    parts.push(FormatPart::Lit(std::mem::take(&mut lit)));
                }
                parts.push(FormatPart::Float);
                i += 2;
            }
            '.' => {
                let mut j = i + 2;
                let mut digits = String::new();
                while j < chars.len() && chars[j].is_ascii_digit() {
                    digits.push(chars[j]);
                    j += 1;
                }
                if digits.is_empty() || j >= chars.len() || chars[j] != 'f' {
                    return Err(format!(
                        "invalid format specifier starting at '%{}' (expected %.Nf)",
                        chars[i + 1..].iter().take(6).collect::<String>()
                    ));
                }
                let prec: usize = digits
                    .parse()
                    .map_err(|_| "invalid precision in format specifier".to_string())?;
                if prec > 20 {
                    return Err(format!("format precision {prec} is too large (max 20)"));
                }
                if !lit.is_empty() {
                    parts.push(FormatPart::Lit(std::mem::take(&mut lit)));
                }
                parts.push(FormatPart::FixedFloat(prec));
                i = j + 1;
            }
            other => {
                return Err(format!("unknown format specifier '%{other}'"));
            }
        }
    }
    if !lit.is_empty() {
        parts.push(FormatPart::Lit(lit));
    }
    Ok(parts)
}

pub fn format_diagnostic(source: &str, message: &str) -> String {
    if let Some((loc, _rest)) = message.split_once(": ") {
        if let Some((line_s, col_s)) = loc.split_once(':') {
            if let (Ok(line), Ok(col)) = (line_s.parse::<usize>(), col_s.parse::<usize>()) {
                if let Some(src_line) = source.lines().nth(line.saturating_sub(1)) {
                    let gutter_pad = " ".repeat(line_s.len());
                    let caret_pad = " ".repeat(col.saturating_sub(1));
                    return format!("{message}\n  {line} | {src_line}\n  {gutter_pad} | {caret_pad}^");
                }
            }
        }
    }
    message.to_string()
}

pub fn compile_to_llvm_ir(source: &str) -> Result<String, String> {
    compile_to_llvm_ir_with_base(source, None)
}

pub fn compile_to_llvm_ir_with_base(
    source: &str,
    base_dir: Option<&Path>,
) -> Result<String, String> {
    compile_to_llvm_ir_inner(source, base_dir, None, &HashMap::new(), false)
}

/// Compile a program with package dependency entry-point resolution
/// (`pkg_entries` maps package name -> entry `.cn` file, e.g. `src/lib.cn`).
pub fn compile_to_llvm_ir_with_deps(
    source: &str,
    base_dir: Option<&Path>,
    entry_path: Option<&Path>,
    pkg_entries: &HashMap<String, PathBuf>,
) -> Result<String, String> {
    compile_to_llvm_ir_inner(source, base_dir, entry_path, pkg_entries, false)
}

/// Internal compiler-test entry point: enables heap inspection builtins
/// (`gc.live()`, `gc.sweep()`), which are not part of the user-facing language.
#[doc(hidden)]
pub fn compile_to_llvm_ir_testing(source: &str) -> Result<String, String> {
    compile_to_llvm_ir_inner(source, None, None, &HashMap::new(), true)
}

fn compile_to_llvm_ir_inner(
    source: &str,
    base_dir: Option<&Path>,
    entry_path: Option<&Path>,
    pkg_entries: &HashMap<String, PathBuf>,
    allow_internal_builtins: bool,
) -> Result<String, String> {
    let mut visited = HashSet::new();
    if let Some(ep) = entry_path {
        let canon = ep
            .canonicalize()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| ep.to_string_lossy().into_owned());
        visited.insert(canon);
    }
    let mut imported_mods = HashSet::new();
    let mut prog = load_program_recursive(source, base_dir, pkg_entries, &mut visited, &mut imported_mods)?;
    if !imported_mods.is_empty() {
        rewrite_qualified_module_calls(&mut prog, &imported_mods);
    }
    generics::monomorphize_program(&mut prog).map_err(|e| format_diagnostic(source, &e))?;
    let mut checker = sema::Checker::new();
    checker.allow_internal_builtins = allow_internal_builtins;
    checker.check_program(&prog).map_err(|errs| {
        errs.into_iter()
            .map(|e| format_diagnostic(source, &e.to_string()))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let sendable: HashSet<String> = checker
        .classes
        .keys()
        .filter(|name| checker.class_is_sendable(name))
        .cloned()
        .collect();
    attach_impl_methods(&mut prog);
    Ok(llvm_codegen::LlvmCodegen::new(sendable)
        .with_internal_builtins(allow_internal_builtins)
        .emit_program(&prog))
}

/// Desugar validated `impl Trait for Class { methods... }` blocks onto `ClassDecl.methods`
/// so LLVM codegen emits them identically to inherent class methods with zero extra overhead.
fn attach_impl_methods(prog: &mut ast::Program) {
    let mut extra: std::collections::HashMap<String, Vec<ast::FnDecl>> =
        std::collections::HashMap::new();
    for item in &mut prog.items {
        if let ast::Item::Impl(imp) = item {
            extra
                .entry(imp.class_name.clone())
                .or_default()
                .append(&mut imp.methods);
        }
    }
    if extra.is_empty() {
        return;
    }
    for item in &mut prog.items {
        if let ast::Item::Class(c) = item {
            if let Some(methods) = extra.remove(&c.name) {
                c.methods.extend(methods);
            }
        }
    }
}

/// Locate the compiled pure-Rust `libcune_rt.a` staticlib.
///
/// Search order:
/// 1. `CUNE_RUNTIME_LIB` (explicit override; returned even if missing so
///    `cune doctor` can show the bad path);
/// 2. next to the running executable (`<bin>/libcune_rt.a`);
/// 3. the installed layout `<prefix>/bin/../lib/cune/libcune_rt.a`
///    (also `<prefix>/lib/libcune_rt.a`);
/// 4. the Cargo build tree used during development.
pub fn find_runtime_lib() -> PathBuf {
    if let Some(explicit) = std::env::var_os("CUNE_RUNTIME_LIB") {
        return PathBuf::from(explicit);
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("libcune_rt.a"));
            candidates.push(dir.join("../lib/cune/libcune_rt.a"));
            candidates.push(dir.join("../lib/libcune_rt.a"));
        }
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../runtime/target/release/libcune_rt.a"),
    );
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../runtime/target/debug/libcune_rt.a"),
    );
    for c in &candidates {
        if c.exists() {
            return c.clone();
        }
    }
    candidates.last().cloned().unwrap_or_else(|| PathBuf::from("libcune_rt.a"))
}

/// Render a tool failure with a short IR excerpt around the reported line
/// instead of dumping the whole module (full IR via `CUNE_DUMP_IR=1`).
fn format_opt_error(tool: &str, stderr: &[u8], ir: &str) -> String {
    let err = String::from_utf8_lossy(stderr);
    let mut out = format!("{tool} failed:\n{}", err.trim_end());
    if let Some(snippet) = ir_error_snippet(ir, &err) {
        out.push_str("\n--- IR near the error ---\n");
        out.push_str(&snippet);
    }
    if std::env::var_os("CUNE_DUMP_IR").is_some() {
        out.push_str("\n--- full IR ---\n");
        out.push_str(ir);
    } else {
        out.push_str("\n(hint: set CUNE_DUMP_IR=1 to print the full generated IR)");
    }
    out
}

/// Extract `<file>.ll:<line>:<col>` from tool stderr and show that line with context.
fn ir_error_snippet(ir: &str, stderr: &str) -> Option<String> {
    let mut line_no = None;
    for l in stderr.lines() {
        if let Some(pos) = l.find(".ll:") {
            let digits: String = l[pos + 4..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<usize>() {
                line_no = Some(n);
                break;
            }
        }
    }
    let n = line_no?;
    let lines: Vec<&str> = ir.lines().collect();
    if n == 0 || n > lines.len() {
        return None;
    }
    let start = n.saturating_sub(4).max(1);
    let end = (n + 3).min(lines.len());
    let mut out = String::new();
    for i in start..=end {
        let marker = if i == n { ">" } else { " " };
        out.push_str(&format!("{marker}{i:>5} | {}\n", lines[i - 1]));
    }
    Some(out)
}

/// Compile LLVM 21 IR -> `opt-21 -passes=default<opt_level>` -> `llc-21 -O2 -filetype=obj` -> `clang-21 -fuse-ld=lld` + `libcune_rt.a`.
/// Release projects default to `O3`.
pub fn build_native_from_ir(ir: &str, out_bin: &Path, opt_level: &str) -> Result<(), String> {
    build_native_from_ir_with_opts(ir, out_bin, opt_level, false, false)
}

/// Compile LLVM 21 IR with optional host SIMD (`-mcpu=native` for AVX2/FMA/AVX-VNNI)
/// and fast floating-point reduction/FMA flags (`fadd fast`, `fmul fast`).
pub fn build_native_from_ir_with_opts(
    ir: &str,
    out_bin: &Path,
    opt_level: &str,
    native_cpu: bool,
    fast_math: bool,
) -> Result<(), String> {
    let ll_path = out_bin.with_extension("ll");
    let bc_path = out_bin.with_extension("bc");
    let obj_path = out_bin.with_extension("o");
    let ir_buf;
    let ir_use = if fast_math {
        ir_buf = ir
            .replace(" = fadd double ", " = fadd fast double ")
            .replace(" = fmul double ", " = fmul fast double ")
            .replace(" = fsub double ", " = fsub fast double ")
            .replace(" = fdiv double ", " = fdiv fast double ");
        ir_buf.as_str()
    } else {
        ir
    };
    fs::write(&ll_path, ir_use).map_err(|e| format!("failed to write {}: {e}", ll_path.display()))?;

    let mut opt_cmd = Command::new("opt-21");
    opt_cmd.arg(format!("-passes=default<{opt_level}>"));
    if native_cpu {
        opt_cmd.arg("-mcpu=native");
    }
    let opt = opt_cmd
        .arg(&ll_path)
        .arg("-o")
        .arg(&bc_path)
        .output()
        .map_err(|e| format!("failed to invoke opt-21: {e}"))?;
    if !opt.status.success() {
        return Err(format_opt_error("opt-21", &opt.stderr, ir_use));
    }

    let mut llc_cmd = Command::new("llc-21");
    llc_cmd.args([format!("-{opt_level}"), "-filetype=obj".into(), "-relocation-model=pic".into()]);
    if native_cpu {
        llc_cmd.arg("-mcpu=native");
    }
    let llc = llc_cmd
        .arg(&bc_path)
        .arg("-o")
        .arg(&obj_path)
        .output()
        .map_err(|e| format!("failed to invoke llc-21: {e}"))?;
    if !llc.status.success() {
        return Err(format!(
            "llc-21 failed:\n{}",
            String::from_utf8_lossy(&llc.stderr)
        ));
    }

    let rt_lib = find_runtime_lib();
    let link = Command::new("clang-21")
        .arg("-fuse-ld=lld")
        .arg(&obj_path)
        .arg(&rt_lib)
        .args([
            "-Wl,--gc-sections",
            "-Wl,--icf=all",
            "-Wl,--strip-all",
            "-Wl,-O2",
            "-lpthread",
            "-ldl",
            "-lm",
            "-lgcc_s",
            "-lc",
        ])
        .arg("-o")
        .arg(out_bin)
        .output()
        .map_err(|e| format!("failed to invoke clang-21 linker: {e}"))?;
    if !link.status.success() {
        return Err(format!(
            "clang-21 link failed:\n{}",
            String::from_utf8_lossy(&link.stderr)
        ));
    }
    Ok(())
}

/// Inject a function attribute group onto every `define ... {` line in LLVM IR.
pub fn inject_ir_sanitizer_attr(ir: &str, attr: &str) -> String {
    let mut out = String::with_capacity(ir.len() + 64);
    for line in ir.lines() {
        if line.starts_with("define ") && line.ends_with(" {") {
            out.push_str(&line[..line.len() - 2]);
            out.push_str(" #0 {");
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out.push_str(&format!("\nattributes #0 = {{ {attr} }}\n"));
    out
}

/// Annotate channel send/recv calls with TSan release/acquire on the shared channel
/// sync token so TSan observes happens-before edges across uninstrumented Rust `Mutex`.
pub fn inject_tsan_chan_happens_before(ir: &str) -> String {
    let mut out = String::with_capacity(ir.len() + 512);
    let mut counter: usize = 0;
    for line in ir.lines() {
        let trimmed = line.trim();
        let is_send = trimmed.starts_with("call void @cune_chan_send_raw(ptr ")
            || trimmed.starts_with("call void @cune_chan_send_str(ptr ")
            || trimmed.starts_with("call void @cune_chan_send_i64(ptr ");
        let is_recv = trimmed.contains("= call i1 @cune_chan_recv_raw(ptr ")
            || trimmed.contains("= call i1 @cune_chan_recv_str(ptr ")
            || trimmed.contains("= call i64 @cune_chan_recv_i64(ptr ");
        if is_send {
            if let Some(after) = trimmed.split("(ptr ").nth(1) {
                if let Some(ch_arg) = after.split(',').next() {
                    let tok = format!("%__tsan_tok_{counter}");
                    counter += 1;
                    out.push_str(&format!(
                        "  {tok} = call ptr @cune_chan_sync_token(ptr {ch_arg})\n"
                    ));
                    out.push_str(&format!("  call void @__tsan_release(ptr {tok})\n"));
                }
            }
            out.push_str(line);
            out.push('\n');
        } else if is_recv {
            out.push_str(line);
            out.push('\n');
            if let Some(after) = trimmed.split("(ptr ").nth(1) {
                if let Some(ch_arg) = after.split(',').next() {
                    let tok = format!("%__tsan_tok_{counter}");
                    counter += 1;
                    out.push_str(&format!(
                        "  {tok} = call ptr @cune_chan_sync_token(ptr {ch_arg})\n"
                    ));
                    out.push_str(&format!("  call void @__tsan_acquire(ptr {tok})\n"));
                }
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str(
        "\ndeclare ptr @cune_chan_sync_token(ptr)\n\
         declare void @__tsan_release(ptr)\n\
         declare void @__tsan_acquire(ptr)\n",
    );
    out
}

/// Compile LLVM 21 IR with real sanitizer instrumentation (`"asan"` or `"tsan"`).
pub fn build_native_from_ir_sanitized(
    ir: &str,
    out_bin: &Path,
    sanitizer: &str,
) -> Result<(), String> {
    let (attr, opt_pass, clang_flag) = match sanitizer {
        "asan" => ("sanitize_address", "asan", "-fsanitize=address"),
        "tsan" => ("sanitize_thread", "tsan", "-fsanitize=thread"),
        other => return Err(format!("unsupported sanitizer: {other}")),
    };
    let mut instrumented = inject_ir_sanitizer_attr(ir, attr);
    if sanitizer == "tsan" {
        instrumented = inject_tsan_chan_happens_before(&instrumented);
    }
    let ll_path = out_bin.with_extension("ll");
    let bc_path = out_bin.with_extension("bc");
    let obj_path = out_bin.with_extension("o");
    fs::write(&ll_path, &instrumented)
        .map_err(|e| format!("failed to write {}: {e}", ll_path.display()))?;

    let opt = Command::new("opt-21")
        .arg(format!("-passes={opt_pass}"))
        .arg(&ll_path)
        .arg("-o")
        .arg(&bc_path)
        .output()
        .map_err(|e| format!("failed to invoke opt-21: {e}"))?;
    if !opt.status.success() {
        return Err(format_opt_error(
            &format!("opt-21 ({opt_pass})"),
            &opt.stderr,
            &instrumented,
        ));
    }

    let llc = Command::new("llc-21")
        .args(["-O1", "-filetype=obj", "-relocation-model=pic"])
        .arg(&bc_path)
        .arg("-o")
        .arg(&obj_path)
        .output()
        .map_err(|e| format!("failed to invoke llc-21: {e}"))?;
    if !llc.status.success() {
        return Err(format!(
            "llc-21 failed:\n{}",
            String::from_utf8_lossy(&llc.stderr)
        ));
    }

    let rt_lib = find_runtime_lib();
    let link = Command::new("clang-21")
        .args(["-O1", "-g", clang_flag, "-fuse-ld=lld"])
        .arg(&obj_path)
        .arg(&rt_lib)
        .args(["-lpthread", "-ldl", "-lm", "-lgcc_s", "-lc"])
        .arg("-o")
        .arg(out_bin)
        .output()
        .map_err(|e| format!("failed to invoke clang-21 linker: {e}"))?;
    if !link.status.success() {
        return Err(format!(
            "clang-21 link ({clang_flag}) failed:\n{}",
            String::from_utf8_lossy(&link.stderr)
        ));
    }
    Ok(())
}

const KNOWN_CORE_MODULES: &[&str] = &[
    "fs", "io", "sys", "math", "json", "toml", "csv", "time", "rand", "path", "ffi",
];

fn resolve_module_path(
    imp_path: &[String],
    base_dir: Option<&Path>,
    pkg_entries: &HashMap<String, PathBuf>,
) -> Option<PathBuf> {
    let rel = imp_path.join("/") + ".cn";
    if let Some(dir) = base_dir {
        let local = dir.join(&rel);
        if local.exists() {
            return Some(local);
        }
    }
    if let Some(pkg) = imp_path.first() {
        if let Some(entry) = pkg_entries.get(pkg) {
            if imp_path.len() == 1 {
                if entry.exists() {
                    return Some(entry.clone());
                }
            } else if let Some(src_dir) = entry.parent() {
                let sub_rel = imp_path[1..].join("/") + ".cn";
                let cand = src_dir.join(&sub_rel);
                if cand.exists() {
                    return Some(cand);
                }
                if let Some(pkg_root) = src_dir.parent() {
                    let cand2 = pkg_root.join(&sub_rel);
                    if cand2.exists() {
                        return Some(cand2);
                    }
                }
            }
        }
    }
    None
}

fn load_program_recursive(
    source: &str,
    base_dir: Option<&Path>,
    pkg_entries: &HashMap<String, PathBuf>,
    visited: &mut HashSet<String>,
    imported_mods: &mut HashSet<String>,
) -> Result<ast::Program, String> {
    let tokens = lexer::Lexer::new(source)
        .tokenize()
        .map_err(|e| format_diagnostic(source, &e.to_string()))?;
    let mut prog = parser::Parser::new(tokens)
        .parse_program()
        .map_err(|e| format_diagnostic(source, &e.to_string()))?;

    let mut merged_items = Vec::new();
    for imp in &prog.imports {
        if imp.path.first().map(|s| s.as_str()) == Some("core") {
            let valid = imp.path.len() == 2
                && KNOWN_CORE_MODULES.contains(&imp.path[1].as_str());
            if !valid {
                return Err(format_diagnostic(
                    source,
                    &format!(
                        "{}:{}: error: unknown core module '{}' (available: {})",
                        imp.span.line,
                        imp.span.col,
                        imp.path.join("."),
                        KNOWN_CORE_MODULES.join(", ")
                    ),
                ));
            }
            continue;
        }
        let Some(mod_path) = resolve_module_path(&imp.path, base_dir, pkg_entries) else {
            let expected = base_dir
                .map(|d| d.join(imp.path.join("/") + ".cn").display().to_string())
                .unwrap_or_else(|| imp.path.join("."));
            return Err(format_diagnostic(
                source,
                &format!(
                    "{}:{}: error: module not found: {}",
                    imp.span.line, imp.span.col, expected
                ),
            ));
        };
        if let Some(mod_name) = imp.path.last() {
            imported_mods.insert(mod_name.clone());
        }
        let canon = mod_path
            .canonicalize()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| mod_path.to_string_lossy().into_owned());
        if visited.insert(canon) {
            let mod_src = fs::read_to_string(&mod_path)
                .map_err(|e| format!("error reading {}: {e}", mod_path.display()))?;
            let sub = load_program_recursive(&mod_src, mod_path.parent(), pkg_entries, visited, imported_mods)?;
            merged_items.extend(sub.items);
        }
    }
    merged_items.append(&mut prog.items);
    let mut seen_names = HashSet::new();
    for item in &merged_items {
        let (kind, name, span) = match item {
            ast::Item::Const(c) => ("const", c.name.as_str(), c.span),
            ast::Item::Enum(e) => ("enum", e.name.as_str(), e.span),
            ast::Item::Class(c) => ("class", c.name.as_str(), c.span),
            ast::Item::Trait(t) => ("trait", t.name.as_str(), t.span),
            ast::Item::Impl(imp) => {
                let key = format!("impl:{}:{}", imp.trait_name, imp.class_name);
                if !seen_names.insert(key) {
                    return Err(format_diagnostic(
                        source,
                        &format!(
                            "{}:{}: error: duplicate impl '{}' for '{}'",
                            imp.span.line, imp.span.col, imp.trait_name, imp.class_name
                        ),
                    ));
                }
                continue;
            }
            ast::Item::Fn(f) => ("fun", f.name.as_str(), f.span),
            ast::Item::ExternFn(ef) => ("fun", ef.name.as_str(), ef.span),
        };
        let key = format!("{kind}:{name}");
        if !seen_names.insert(key) {
            return Err(format_diagnostic(
                source,
                &format!(
                    "{}:{}: error: duplicate {kind} declaration '{name}' across imported modules",
                    span.line, span.col
                ),
            ));
        }
    }
    prog.items = merged_items;
    Ok(prog)
}

fn rewrite_qualified_module_calls(prog: &mut ast::Program, mods: &HashSet<String>) {
    let mut empty_locals = HashSet::new();
    for item in &mut prog.items {
        match item {
            ast::Item::Const(c) => {
                rw_expr_mod(&mut c.value, mods, &empty_locals);
            }
            ast::Item::Fn(f) => {
                let mut locals: HashSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
                rw_stmts_mod(&mut f.body, mods, &mut locals);
            }
            ast::Item::Class(c) => {
                for f in c.header_fields.iter_mut().chain(c.body_fields.iter_mut()) {
                    if let Some(def) = &mut f.default {
                        rw_expr_mod(def, mods, &empty_locals);
                    }
                }
                for m in &mut c.methods {
                    let mut locals: HashSet<String> = m.params.iter().map(|p| p.name.clone()).collect();
                    locals.insert("self".into());
                    rw_stmts_mod(&mut m.body, mods, &mut locals);
                }
            }
            ast::Item::Impl(imp) => {
                for m in &mut imp.methods {
                    let mut locals: HashSet<String> = m.params.iter().map(|p| p.name.clone()).collect();
                    locals.insert("self".into());
                    rw_stmts_mod(&mut m.body, mods, &mut locals);
                }
            }
            ast::Item::Enum(_) | ast::Item::Trait(_) | ast::Item::ExternFn(_) => {}
        }
    }
    let _ = &mut empty_locals;
}

fn rw_stmts_mod(stmts: &mut [ast::Stmt], mods: &HashSet<String>, locals: &mut HashSet<String>) {
    let saved = locals.clone();
    for s in stmts {
        match s {
            ast::Stmt::Let { name, init, .. } => {
                rw_expr_mod(init, mods, locals);
                locals.insert(name.clone());
            }
            ast::Stmt::Assign { target, value, .. } => {
                rw_expr_mod(target, mods, locals);
                rw_expr_mod(value, mods, locals);
            }
            ast::Stmt::Return(Some(e), _)
            | ast::Stmt::Fail(e, _)
            | ast::Stmt::Defer(e, _)
            | ast::Stmt::Expr(e, _) => rw_expr_mod(e, mods, locals),
            ast::Stmt::If { cond, then_body, else_body, .. } => {
                rw_expr_mod(cond, mods, locals);
                let mut then_locals = locals.clone();
                rw_stmts_mod(then_body, mods, &mut then_locals);
                if let Some(eb) = else_body {
                    let mut else_locals = locals.clone();
                    rw_stmts_mod(eb, mods, &mut else_locals);
                }
            }
            ast::Stmt::IfLet { name, expr, then_body, else_body, .. } => {
                rw_expr_mod(expr, mods, locals);
                let mut then_locals = locals.clone();
                then_locals.insert(name.clone());
                rw_stmts_mod(then_body, mods, &mut then_locals);
                if let Some(eb) = else_body {
                    let mut else_locals = locals.clone();
                    rw_stmts_mod(eb, mods, &mut else_locals);
                }
            }
            ast::Stmt::ForWhile { cond, body, .. } => {
                rw_expr_mod(cond, mods, locals);
                let mut inner = locals.clone();
                rw_stmts_mod(body, mods, &mut inner);
            }
            ast::Stmt::Arena(body, _) => {
                let mut inner = locals.clone();
                rw_stmts_mod(body, mods, &mut inner);
            }
            ast::Stmt::ForIn { key_var, var_name, iter, body, .. } => {
                rw_expr_mod(iter, mods, locals);
                let mut inner = locals.clone();
                if let Some(kv) = key_var {
                    inner.insert(kv.clone());
                }
                inner.insert(var_name.clone());
                rw_stmts_mod(body, mods, &mut inner);
            }
            _ => {}
        }
    }
    *locals = saved;
}

fn rw_expr_mod(e: &mut ast::Expr, mods: &HashSet<String>, locals: &HashSet<String>) {
    match e {
        ast::Expr::Call { callee, args, .. } => {
            for a in args.iter_mut() {
                rw_expr_mod(&mut a.value, mods, locals);
            }
            if let ast::Expr::Field { object, field, span } = callee.as_ref() {
                if let ast::Expr::Ident(m, _) = object.as_ref() {
                    if mods.contains(m) && !locals.contains(m) {
                        *callee = Box::new(ast::Expr::Ident(field.clone(), *span));
                        return;
                    }
                }
            }
            rw_expr_mod(callee, mods, locals);
        }
        ast::Expr::InterpStr(segs, _) => {
            for seg in segs {
                if let ast::InterpSegment::Expr { expr, .. } = seg {
                    rw_expr_mod(expr, mods, locals);
                }
            }
        }
        ast::Expr::Array(elems, _) | ast::Expr::Set(elems, _) => elems.iter_mut().for_each(|el| rw_expr_mod(el, mods, locals)),
        ast::Expr::Map(entries, _) => {
            for (k, v) in entries {
                rw_expr_mod(k, mods, locals);
                rw_expr_mod(v, mods, locals);
            }
        }
        ast::Expr::New { args, .. } => args.iter_mut().for_each(|a| rw_expr_mod(&mut a.value, mods, locals)),
        ast::Expr::Field { object, .. } => rw_expr_mod(object, mods, locals),
        ast::Expr::Index { object, index, .. } => {
            rw_expr_mod(object, mods, locals);
            rw_expr_mod(index, mods, locals);
        }
        ast::Expr::Slice { object, start, end, .. } => {
            rw_expr_mod(object, mods, locals);
            if let Some(s) = start { rw_expr_mod(s, mods, locals); }
            if let Some(en) = end { rw_expr_mod(en, mods, locals); }
        }
        ast::Expr::Range { start, end, .. } => {
            rw_expr_mod(start, mods, locals);
            rw_expr_mod(end, mods, locals);
        }
        ast::Expr::Unary { expr, .. } | ast::Expr::Try { expr, .. } => rw_expr_mod(expr, mods, locals),
        ast::Expr::Binary { lhs, rhs, .. } => {
            rw_expr_mod(lhs, mods, locals);
            rw_expr_mod(rhs, mods, locals);
        }
        ast::Expr::ChainedCmp { first, ops, .. } => {
            rw_expr_mod(first, mods, locals);
            for (_, rhs) in ops {
                rw_expr_mod(rhs, mods, locals);
            }
        }
        ast::Expr::Lambda { params, body, .. } => {
            let mut inner = locals.clone();
            for p in params {
                inner.insert(p.name.clone());
            }
            rw_stmts_mod(body, mods, &mut inner);
        }
        ast::Expr::Or { lhs, rhs, .. } => {
            rw_expr_mod(lhs, mods, locals);
            match rhs {
                ast::OrRhs::Value(v) | ast::OrRhs::Retry(v) | ast::OrRhs::Fail(v) => rw_expr_mod(v, mods, locals),
                ast::OrRhs::Return(Some(v)) => rw_expr_mod(v, mods, locals),
                ast::OrRhs::Block(stmts) => {
                    let mut inner = locals.clone();
                    rw_stmts_mod(stmts, mods, &mut inner);
                }
                ast::OrRhs::ErrBlock { err_name, body: stmts } => {
                    let mut inner = locals.clone();
                    inner.insert(err_name.clone());
                    rw_stmts_mod(stmts, mods, &mut inner);
                }
                _ => {}
            }
        }
        ast::Expr::Switch { scrutinee, arms, .. } => {
            rw_expr_mod(scrutinee, mods, locals);
            for arm in arms {
                rw_expr_mod(&mut arm.body, mods, locals);
            }
        }
        ast::Expr::If { cond, then_body, else_body, .. } => {
            rw_expr_mod(cond, mods, locals);
            let mut then_locals = locals.clone();
            rw_stmts_mod(then_body, mods, &mut then_locals);
            let mut else_locals = locals.clone();
            rw_stmts_mod(else_body, mods, &mut else_locals);
        }
        _ => {}
    }
}

#[cfg(test)]
mod ir_error_tests {
    use super::*;

    #[test]
    fn ir_snippet_points_at_reported_line() {
        let ir = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\n";
        let stderr = "/tmp/prog.ll:5:1: error: expected instruction opcode\n";
        let s = ir_error_snippet(ir, stderr).expect("snippet");
        assert!(s.contains(">    5 | l5"), "{s}");
        assert!(s.contains("     2 | l2"), "{s}");
        assert!(s.contains("     8 | l8"), "{s}");
        assert!(!s.contains("l9"), "{s}");

        assert!(ir_error_snippet(ir, "no line here").is_none());
        assert!(ir_error_snippet(ir, "/tmp/prog.ll:99:1: error").is_none());

        let msg = format_opt_error("opt-21", stderr.as_bytes(), ir);
        assert!(msg.contains("opt-21 failed"), "{msg}");
        assert!(msg.contains("IR near the error"), "{msg}");
        assert!(msg.contains("CUNE_DUMP_IR=1"), "{msg}");
        assert!(!msg.contains("l9"), "full IR must not be dumped by default:\n{msg}");
    }
}
