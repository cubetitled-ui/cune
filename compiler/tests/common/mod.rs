//! Common test helpers shared across integration test files.
#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use cunec::compile_to_llvm_ir_testing as compile_to_c;

pub struct TempDirGuard(PathBuf);

impl TempDirGuard {
    pub fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if std::env::var_os("CUNE_KEEP_TEST_TMP").is_none() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

pub fn run_c_program(name: &str, source: &str) -> (i32, String, String) {
    let ir = compile_to_c(source).unwrap_or_else(|e| panic!("compile failed for {name}:\n{e}"));
    let guard = TempDirGuard::new(name);
    let bin_path = guard.path().join("prog");
    cunec::build_native_from_ir(&ir, &bin_path, "O2")
        .unwrap_or_else(|e| panic!("LLVM build failed for {name}:\n{e}"));
    let out = Command::new(&bin_path).output().expect("failed to run binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

pub fn run_c_program_asan_stdin(name: &str, source: &str, input: &str) -> (i32, String, String) {
    use std::io::Write as _;
    let ir = compile_to_c(source).unwrap_or_else(|e| panic!("compile failed for {name}:\n{e}"));
    let guard = TempDirGuard::new(&format!("{name}_asan"));
    let bin_path = guard.path().join("prog");
    cunec::build_native_from_ir_sanitized(&ir, &bin_path, "asan")
        .unwrap_or_else(|e| panic!("LLVM ASan build failed for {name}:\n{e}"));
    let mut child = Command::new(&bin_path)
        .env("ASAN_OPTIONS", "detect_leaks=1:halt_on_error=1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn ASan binary");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

pub fn run_c_program_asan(name: &str, source: &str) -> (i32, String, String) {
    run_c_program_asan_inner(name, source, true)
}

fn run_c_program_asan_inner(name: &str, source: &str, detect_leaks: bool) -> (i32, String, String) {
    let ir = compile_to_c(source).unwrap_or_else(|e| panic!("compile failed for {name}:\n{e}"));
    let guard = TempDirGuard::new(&format!("{name}_asan"));
    let bin_path = guard.path().join("prog");
    cunec::build_native_from_ir_sanitized(&ir, &bin_path, "asan")
        .unwrap_or_else(|e| panic!("LLVM ASan build failed for {name}:\n{e}"));
    let mut cmd = Command::new(&bin_path);
    cmd.env(
        "ASAN_OPTIONS",
        if detect_leaks {
            "detect_leaks=1:halt_on_error=1"
        } else {
            "detect_leaks=0:halt_on_error=1"
        },
    );
    let out = cmd.output().expect("failed to run ASan binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}


pub fn run_c_program_tsan(name: &str, source: &str) -> (i32, String, String) {
    let ir = compile_to_c(source).unwrap_or_else(|e| panic!("compile failed for {name}:\n{e}"));
    let guard = TempDirGuard::new(&format!("{name}_tsan"));
    let bin_path = guard.path().join("prog");
    cunec::build_native_from_ir_sanitized(&ir, &bin_path, "tsan")
        .unwrap_or_else(|e| panic!("LLVM TSan build failed for {name}:\n{e}"));
    // libcune_rt.a is built with stable rustc without -Zsanitizer=thread, so TSan
    // cannot observe std::sync::Mutex's Linux futex happens-before edges inside
    // cune_chan_{send,recv}_{raw,str} while still intercepting memcpy/malloc inside them.
    let supp_path = guard.path().join("tsan.supp");
    fs::write(
        &supp_path,
        "race:cune_chan_send_raw\nrace:cune_chan_recv_raw\nrace:cune_chan_send_str\nrace:cune_chan_recv_str\n",
    )
    .unwrap();
    let tsan_opts = format!(
        "halt_on_error=1:second_deadlock_stack=1:suppressions={}",
        supp_path.display()
    );
    let out = Command::new(&bin_path)
        .env("TSAN_OPTIONS", tsan_opts)
        .output()
        .expect("failed to run TSan binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}
