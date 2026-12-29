//! Interactive REPL for `cune` (`cune repl`).
//!
//! Accumulates imports, top-level declarations, and persistent `let`/`var`
//! statements in memory, compiles each turn through `cunec` + LLVM 21, and
//! executes only the new turn's output.

use std::collections::HashMap;
use std::env;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::load_project;
use crate::pkg;

const REPL_HELP: &str = "\
cune repl commands:
  :help          Show this help
  :reset         Clear accumulated imports, declarations, and bindings
  :list          Show accumulated session source
  :ir            Print LLVM IR for the current session
  :quit / :exit  Exit the REPL
";

#[derive(Default)]
struct Session {
    imports: Vec<String>,
    decls: Vec<String>,
    bindings: Vec<String>,
}

impl Session {
    fn clear(&mut self) {
        self.imports.clear();
        self.decls.clear();
        self.bindings.clear();
    }

    fn assemble(&self, extra_import: Option<&str>, extra_decl: Option<&str>, body_stmt: Option<&str>) -> String {
        let mut out = String::new();
        for imp in &self.imports {
            out.push_str(imp);
            out.push('\n');
        }
        if let Some(imp) = extra_import {
            out.push_str(imp);
            out.push('\n');
        }
        for d in &self.decls {
            out.push_str(d);
            out.push('\n');
        }
        if let Some(d) = extra_decl {
            out.push_str(d);
            out.push('\n');
        }
        out.push_str("fun main() -> ! {\n");
        for b in &self.bindings {
            out.push_str("    ");
            out.push_str(b);
            out.push('\n');
        }
        if let Some(s) = body_stmt {
            out.push_str("    ");
            out.push_str(s);
            out.push('\n');
        }
        out.push_str("}\n");
        out
    }

    fn show(&self) -> String {
        let mut out = String::new();
        for imp in &self.imports {
            out.push_str(imp);
            out.push('\n');
        }
        for d in &self.decls {
            out.push_str(d);
            out.push('\n');
        }
        for b in &self.bindings {
            out.push_str(b);
            out.push('\n');
        }
        if out.is_empty() {
            "(empty session)\n".to_string()
        } else {
            out
        }
    }
}

fn first_word(s: &str) -> &str {
    s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .find(|w| !w.is_empty())
        .unwrap_or("")
}

fn ensure_semi(s: &str) -> String {
    let t = s.trim();
    if t.ends_with(';') || t.ends_with('}') {
        t.to_string()
    } else {
        format!("{t};")
    }
}

fn is_decl(s: &str) -> bool {
    matches!(
        first_word(s),
        "class" | "enum" | "trait" | "impl" | "extern" | "fun" | "pub"
    )
}

fn is_binding(s: &str) -> bool {
    let w = first_word(s);
    if matches!(w, "let" | "var") {
        return true;
    }
    // Simple heuristic for reassignments (`x = ...`, `x += ...`) that don't have `==`.
    let mut in_str = false;
    let mut esc = false;
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
        } else if c == '=' {
            let prev = if i > 0 { chars[i - 1] } else { ' ' };
            let next = chars.get(i + 1).copied().unwrap_or(' ');
            if prev != '=' && prev != '!' && prev != '<' && prev != '>' && next != '=' && next != '>' {
                return true;
            }
            if next == '=' || next == '>' {
                i += 1;
            }
        }
        i += 1;
    }
    false
}

fn is_control_stmt(s: &str) -> bool {
    matches!(first_word(s), "if" | "for" | "return" | "fail" | "defer")
}

/// Returns true when braces, parens, and brackets are balanced (and not inside a string).
fn is_complete(src: &str) -> bool {
    let mut brace = 0i32;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut in_str = false;
    let mut esc = false;
    let mut line_comment = false;
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if line_comment {
            if c == '\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            line_comment = true;
            i += 2;
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => brace += 1,
            '}' => brace -= 1,
            '(' => paren += 1,
            ')' => paren -= 1,
            '[' => bracket += 1,
            ']' => bracket -= 1,
            _ => {}
        }
        i += 1;
    }
    !in_str && brace <= 0 && paren <= 0 && bracket <= 0
}

fn build_and_run_ir(ir: &str, bin_path: &Path) -> Result<(), String> {
    cunec::build_native_from_ir(ir, bin_path, "O0")?;
    let status = Command::new(bin_path)
        .status()
        .map_err(|e| format!("failed to run repl binary: {e}"))?;
    if !status.success() {
        return Err(format!("exited with status {}", status.code().unwrap_or(1)));
    }
    Ok(())
}

fn compile_and_run(
    source: &str,
    base_dir: &Path,
    pkg_map: &HashMap<String, PathBuf>,
    bin_path: &Path,
) -> Result<(), String> {
    let ir = cunec::compile_to_llvm_ir_with_deps(source, Some(base_dir), None, pkg_map)
        .map_err(|e| format!("{e}"))?;
    build_and_run_ir(&ir, bin_path)
}

pub fn run_repl(cwd: &Path) -> Result<i32, String> {
    let is_tty = io::stdin().is_terminal();
    let pkg_map: HashMap<String, PathBuf> = match load_project(None, cwd) {
        Ok(proj) => pkg::resolve_all(&proj, false)
            .map(|deps| pkg::pkg_entry_map(&deps))
            .unwrap_or_default(),
        Err(_) => HashMap::new(),
    };

    let bin_path = env::temp_dir().join(format!("cune_repl_{}", std::process::id()));
    let mut session = Session::default();

    if is_tty {
        println!("cune {} repl (type :help or :quit)", cunec::release_label());
    }

    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut buf = String::new();
    let mut line = String::new();

    loop {
        if is_tty {
            let prompt = if buf.is_empty() { "cune> " } else { "...   " };
            print!("{prompt}");
            let _ = io::stdout().flush();
        }
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("failed to read stdin: {e}"))?;
        if n == 0 {
            if is_tty {
                println!();
            }
            break;
        }
        let trimmed = line.trim();
        if buf.is_empty() && trimmed.is_empty() {
            continue;
        }
        if buf.is_empty() && trimmed.starts_with(':') {
            match trimmed {
                ":quit" | ":exit" | ":q" => break,
                ":help" | ":h" => print!("{REPL_HELP}"),
                ":reset" => {
                    session.clear();
                    println!("(session reset)");
                }
                ":list" => print!("{}", session.show()),
                ":ir" => {
                    let src = session.assemble(None, None, None);
                    match cunec::compile_to_llvm_ir_with_deps(&src, Some(cwd), None, &pkg_map) {
                        Ok(ir) => print!("{ir}"),
                        Err(e) => eprintln!("error: {e}"),
                    }
                }
                other => eprintln!("unknown repl command '{other}' (try :help)"),
            }
            continue;
        }

        buf.push_str(&line);
        if !is_complete(&buf) {
            continue;
        }

        let input = buf.trim().to_string();
        buf.clear();

        if first_word(&input) == "import" {
            let imp = ensure_semi(&input);
            let src = session.assemble(Some(&imp), None, None);
            match cunec::compile_to_llvm_ir_with_deps(&src, Some(cwd), None, &pkg_map) {
                Ok(_) => {
                    if !session.imports.contains(&imp) {
                        session.imports.push(imp);
                    }
                }
                Err(e) => eprintln!("error: {e}"),
            }
            continue;
        }

        if is_decl(&input) {
            let src = session.assemble(None, Some(&input), None);
            match cunec::compile_to_llvm_ir_with_deps(&src, Some(cwd), None, &pkg_map) {
                Ok(_) => session.decls.push(input),
                Err(e) => eprintln!("error: {e}"),
            }
            continue;
        }

        if is_binding(&input) {
            let stmt = ensure_semi(&input);
            let src = session.assemble(None, None, Some(&stmt));
            match compile_and_run(&src, cwd, &pkg_map, &bin_path) {
                Ok(()) => session.bindings.push(stmt),
                Err(e) => eprintln!("error: {e}"),
            }
            continue;
        }

        if is_control_stmt(&input) {
            let stmt = ensure_semi(&input);
            let src = session.assemble(None, None, Some(&stmt));
            if let Err(e) = compile_and_run(&src, cwd, &pkg_map, &bin_path) {
                eprintln!("error: {e}");
            }
            continue;
        }

        // Try as a printable expression first; if it has no value (void/unit), run as a statement.
        let expr_clean = input.trim_end_matches(';');
        let print_stmt = format!("print({expr_clean});");
        let print_src = session.assemble(None, None, Some(&print_stmt));
        if let Ok(ir) = cunec::compile_to_llvm_ir_with_deps(&print_src, Some(cwd), None, &pkg_map) {
            if let Err(e) = build_and_run_ir(&ir, &bin_path) {
                eprintln!("error: {e}");
            }
        } else {
            let stmt = ensure_semi(&input);
            let stmt_src = session.assemble(None, None, Some(&stmt));
            if let Err(e) = compile_and_run(&stmt_src, cwd, &pkg_map, &bin_path) {
                eprintln!("error: {e}");
            }
        }
    }

    let _ = std::fs::remove_file(&bin_path);
    Ok(0)
}
