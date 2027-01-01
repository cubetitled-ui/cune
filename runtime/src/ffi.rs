//! Math, core modules, time, rand, path, generic C FFI.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::fs;
use std::io::Write as _;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use crate::string::*;
use crate::memory::*;
use crate::collections::*;
use crate::io::*;


// ── Math helpers (`core.math`) ─────────────────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_abs_int(x: i64) -> i64 {
    x.wrapping_abs()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_abs_float(x: f64) -> f64 {
    x.abs()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_min_int(a: i64, b: i64) -> i64 {
    a.min(b)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_max_int(a: i64, b: i64) -> i64 {
    a.max(b)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_min_float(a: f64, b: f64) -> f64 {
    a.min(b)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_max_float(a: f64, b: f64) -> f64 {
    a.max(b)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_clamp_int(x: i64, lo: i64, hi: i64) -> i64 {
    let (a, b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
    x.clamp(a, b)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_clamp_float(x: f64, lo: f64, hi: f64) -> f64 {
    if x.is_nan() || lo.is_nan() || hi.is_nan() {
        return f64::NAN;
    }
    let (a, b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
    x.clamp(a, b)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_sqrt(x: f64) -> f64 {
    x.sqrt()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_pow(x: f64, y: f64) -> f64 {
    x.powf(y)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_floor(x: f64) -> f64 {
    x.floor()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_ceil(x: f64) -> f64 {
    x.ceil()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_round(x: f64) -> f64 {
    x.round()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_sin(x: f64) -> f64 {
    x.sin()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_cos(x: f64) -> f64 {
    x.cos()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_tan(x: f64) -> f64 {
    x.tan()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_log(x: f64) -> f64 {
    x.ln()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_exp(x: f64) -> f64 {
    x.exp()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_log2(x: f64) -> f64 {
    x.log2()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_log10(x: f64) -> f64 {
    x.log10()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_asin(x: f64) -> f64 {
    x.asin()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_acos(x: f64) -> f64 {
    x.acos()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_atan(x: f64) -> f64 {
    x.atan()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_atan2(y: f64, x: f64) -> f64 {
    y.atan2(x)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_hypot(x: f64, y: f64) -> f64 {
    x.hypot(y)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_trunc(x: f64) -> f64 {
    x.trunc()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_sign_int(x: i64) -> i64 {
    x.signum()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_sign_float(x: f64) -> f64 {
    if x.is_nan() {
        f64::NAN
    } else if x == 0.0 {
        0.0
    } else {
        x.signum()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_deg(x: f64) -> f64 {
    x.to_degrees()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_math_rad(x: f64) -> f64 {
    x.to_radians()
}

// ── Extended `core.fs` helpers ─────────────────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_append(path: *const c_char, content: *const c_char) -> CuneUnitRes {
    let p = unsafe { cstr_to_str(path) };
    let c = unsafe { cstr_to_str(content) };
    match fs::OpenOptions::new().create(true).append(true).open(p) {
        Ok(mut f) => match f.write_all(c.as_bytes()) {
            Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
            Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
        },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_remove(path: *const c_char) -> CuneUnitRes {
    let p = std::path::Path::new(unsafe { cstr_to_str(path) });
    let res = if p.is_dir() && !p.is_symlink() {
        fs::remove_dir(p)
    } else {
        fs::remove_file(p)
    };
    match res {
        Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_remove_all(path: *const c_char) -> CuneUnitRes {
    let p = std::path::Path::new(unsafe { cstr_to_str(path) });
    let res = if p.is_dir() && !p.is_symlink() {
        fs::remove_dir_all(p)
    } else {
        fs::remove_file(p)
    };
    match res {
        Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_mkdir(path: *const c_char) -> CuneUnitRes {
    let p = unsafe { cstr_to_str(path) };
    match fs::create_dir_all(p) {
        Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_is_dir(path: *const c_char) -> bool {
    std::path::Path::new(unsafe { cstr_to_str(path) }).is_dir()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_is_file(path: *const c_char) -> bool {
    std::path::Path::new(unsafe { cstr_to_str(path) }).is_file()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_size_raw(
    path: *const c_char,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> i64 {
    let p = unsafe { cstr_to_str(path) };
    match fs::metadata(p) {
        Ok(m) => {
            unsafe { *ok = true };
            m.len() as i64
        }
        Err(e) => {
            unsafe {
                *ok = false;
                *err_out = track_string(e.to_string());
            }
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_list_dir_raw(
    path: *const c_char,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *mut CuneArr {
    let p = unsafe { cstr_to_str(path) };
    match fs::read_dir(p) {
        Ok(rd) => {
            let mut names = Vec::new();
            for entry in rd {
                match entry {
                    Ok(e) => names.push(e.file_name().to_string_lossy().into_owned()),
                    Err(e) => {
                        unsafe {
                            *ok = false;
                            *err_out = track_string(e.to_string());
                        }
                        return ptr::null_mut();
                    }
                }
            }
            names.sort();
            let arr = cune_arr_new(std::mem::size_of::<*const c_char>());
            for name in names {
                let sp = track_string(name);
                cune_arr_push_raw(arr, (&sp as *const *const c_char).cast());
            }
            unsafe { *ok = true };
            arr
        }
        Err(e) => {
            unsafe {
                *ok = false;
                *err_out = track_string(e.to_string());
            }
            ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_copy(src: *const c_char, dst: *const c_char) -> CuneUnitRes {
    let s = unsafe { cstr_to_str(src) };
    let d = unsafe { cstr_to_str(dst) };
    match fs::copy(s, d) {
        Ok(_) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_rename(src: *const c_char, dst: *const c_char) -> CuneUnitRes {
    let s = unsafe { cstr_to_str(src) };
    let d = unsafe { cstr_to_str(dst) };
    match fs::rename(s, d) {
        Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

// ── Extended `core.io` helpers ─────────────────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn cune_io_read_all_raw(
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *const c_char {
    use std::io::Read;
    let mut buf = String::new();
    match std::io::stdin().read_to_string(&mut buf) {
        Ok(_) => {
            unsafe { *ok = true };
            track_string(buf)
        }
        Err(e) => {
            unsafe {
                *ok = false;
                *err_out = track_string(e.to_string());
            }
            ptr::null()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_io_read_all_bytes_raw(
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *mut CuneArr {
    use std::io::Read;
    let mut bytes: Vec<u8> = Vec::new();
    match std::io::stdin().read_to_end(&mut bytes) {
        Ok(_) => {
            let arr = cune_arr_new_cap(8, bytes.len());
            unsafe {
                let a = &mut *arr;
                if !bytes.is_empty() {
                    let dst = a.data as *mut i64;
                    for (i, b) in bytes.iter().enumerate() {
                        *dst.add(i) = *b as i64;
                    }
                    a.len = bytes.len();
                }
                *ok = true;
            }
            arr
        }
        Err(e) => {
            unsafe {
                *ok = false;
                *err_out = track_string(e.to_string());
            }
            ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_io_write(s: *const c_char) {
    let rs = unsafe { cstr_to_str(s) };
    let mut out = std::io::stdout();
    let _ = out.write_all(rs.as_bytes());
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_io_write_bytes(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &*a;
        if arr.elem_size() != 8 {
            cune_panic(c"io.writeBytes expects a [int] array".as_ptr());
        }
        let ptrs = arr.data as *const i64;
        let mut bytes = Vec::with_capacity(arr.len);
        for i in 0..arr.len {
            bytes.push((*ptrs.add(i) & 0xFF) as u8);
        }
        let mut out = std::io::stdout();
        let _ = out.write_all(&bytes);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_io_writeln(s: *const c_char) {
    let rs = unsafe { cstr_to_str(s) };
    println!("{rs}");
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_io_ewrite(s: *const c_char) {
    let rs = unsafe { cstr_to_str(s) };
    let mut err = std::io::stderr();
    let _ = err.write_all(rs.as_bytes());
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_io_flush() {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
}

// ── Extended `core.sys` helpers ────────────────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_cwd_raw(
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *const c_char {
    match std::env::current_dir() {
        Ok(p) => {
            unsafe { *ok = true };
            track_string(p.to_string_lossy().into_owned())
        }
        Err(e) => {
            unsafe {
                *ok = false;
                *err_out = track_string(e.to_string());
            }
            ptr::null()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_chdir(path: *const c_char) -> CuneUnitRes {
    let p = unsafe { cstr_to_str(path) };
    match std::env::set_current_dir(p) {
        Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_home_raw(has: *mut bool) -> *const c_char {
    let val = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"));
    match val {
        Ok(v) => {
            unsafe { *has = true };
            track_string(v)
        }
        Err(_) => {
            unsafe { *has = false };
            ptr::null()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_platform() -> *const c_char {
    track_string(std::env::consts::OS.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_arch() -> *const c_char {
    track_string(std::env::consts::ARCH.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_pid() -> i64 {
    std::process::id() as i64
}

pub(crate) fn read_str_arr(a: *mut CuneArr) -> Vec<String> {
    if a.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    unsafe {
        let arr = &*a;
        out.reserve(arr.len);
        let base = arr.data as *const *const c_char;
        for i in 0..arr.len {
            let p = *base.add(i);
            out.push(cstr_to_str(p).to_string());
        }
    }
    out
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_exec_raw(
    cmd: *const c_char,
    args: *mut CuneArr,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> i64 {
    let c = unsafe { cstr_to_str(cmd) };
    let av = read_str_arr(args);
    match std::process::Command::new(c).args(&av).status() {
        Ok(st) => {
            unsafe { *ok = true };
            st.code().unwrap_or(-1) as i64
        }
        Err(e) => {
            unsafe {
                *ok = false;
                *err_out = track_string(e.to_string());
            }
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_capture_raw(
    cmd: *const c_char,
    args: *mut CuneArr,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *const c_char {
    let c = unsafe { cstr_to_str(cmd) };
    let av = read_str_arr(args);
    match std::process::Command::new(c).args(&av).output() {
        Ok(out) if out.status.success() => {
            unsafe { *ok = true };
            track_string(String::from_utf8_lossy(&out.stdout).into_owned())
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let msg = if stderr.is_empty() {
                format!("command '{c}' exited with status {}", out.status.code().unwrap_or(-1))
            } else {
                stderr
            };
            unsafe {
                *ok = false;
                *err_out = track_string(msg);
            }
            ptr::null()
        }
        Err(e) => {
            unsafe {
                *ok = false;
                *err_out = track_string(e.to_string());
            }
            ptr::null()
        }
    }
}

// ── Time helpers (`core.time`) ─────────────────────────────────────────────

pub(crate) static MONO_ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

#[unsafe(no_mangle)]
pub extern "C" fn cune_time_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_time_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_time_monotonic_ns() -> i64 {
    let origin = MONO_ORIGIN.get_or_init(std::time::Instant::now);
    origin.elapsed().as_nanos() as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_time_sleep_ms(ms: i64) {
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms as u64));
    }
}

// ── Pseudo-random helpers (`core.rand`, thread-local SplitMix64) ───────────

thread_local! {
    pub(crate) static RNG_STATE: std::cell::Cell<u64> = std::cell::Cell::new({
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            .hash(&mut h);
        std::thread::current().id().hash(&mut h);
        let s = h.finish();
        if s == 0 { 0x9e37_79b9_7f4a_7c15 } else { s }
    });
}

pub(crate) fn next_u64() -> u64 {
    RNG_STATE.with(|cell| {
        let s = cell.get().wrapping_add(0x9e37_79b9_7f4a_7c15);
        cell.set(s);
        let mut z = s;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_rand_seed(s: i64) {
    RNG_STATE.with(|cell| {
        cell.set(s as u64);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_rand_int(lo: i64, hi: i64) -> i64 {
    if hi <= lo {
        return lo;
    }
    let span = (hi as i128 - lo as i128) as u128;
    let limit = (u64::MAX as u128 + 1) - ((u64::MAX as u128 + 1) % span);
    loop {
        let r = next_u64() as u128;
        if r < limit {
            return (lo as i128 + (r % span) as i128) as i64;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_rand_float() -> f64 {
    // 53 bits of uniform mantissa in [0.0, 1.0)
    ((next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_rand_bool() -> bool {
    (next_u64() & 1) != 0
}

// ── Path helpers (`core.path`) ─────────────────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn cune_path_dirname(p: *const c_char) -> *const c_char {
    let s = unsafe { cstr_to_str(p) };
    let dir = std::path::Path::new(s)
        .parent()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    track_string(dir)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_path_basename(p: *const c_char) -> *const c_char {
    let s = unsafe { cstr_to_str(p) };
    let base = std::path::Path::new(s)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    track_string(base)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_path_stem(p: *const c_char) -> *const c_char {
    let s = unsafe { cstr_to_str(p) };
    let stem = std::path::Path::new(s)
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    track_string(stem)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_path_ext(p: *const c_char) -> *const c_char {
    let s = unsafe { cstr_to_str(p) };
    let ext = std::path::Path::new(s)
        .extension()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    track_string(ext)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_path_normalize(p: *const c_char) -> *const c_char {
    use std::path::Component;
    let s = unsafe { cstr_to_str(p) };
    let path = std::path::Path::new(s);
    let mut out = std::path::PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    if !path.is_absolute() {
                        out.push("..");
                    }
                }
            }
            c => out.push(c.as_os_str()),
        }
    }
    let res = out.to_string_lossy().into_owned();
    track_string(if res.is_empty() { ".".to_string() } else { res })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_path_is_abs(p: *const c_char) -> bool {
    std::path::Path::new(unsafe { cstr_to_str(p) }).is_absolute()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_path_abs_raw(
    p: *const c_char,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *const c_char {
    let s = unsafe { cstr_to_str(p) };
    match fs::canonicalize(s) {
        Ok(abs) => {
            unsafe { *ok = true };
            track_string(abs.to_string_lossy().into_owned())
        }
        Err(e) => {
            unsafe {
                *ok = false;
                *err_out = track_string(e.to_string());
            }
            ptr::null()
        }
    }
}

// ── Generic C FFI (`extern "lib"` & `core.ffi`, Python `ctypes`-style) ─────

#[cfg(unix)]
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

#[cfg(unix)]
pub(crate) const RTLD_LAZY: i32 = 1;

pub(crate) static FFI_LIBS: std::sync::OnceLock<Mutex<HashMap<String, usize>>> = std::sync::OnceLock::new();

#[cfg(unix)]
pub(crate) fn ffi_dlopen_candidates(lib: &str) -> Vec<String> {
    if lib.is_empty() || lib == "self" {
        return Vec::new();
    }
    if lib.contains('/') || lib.contains(".so") || lib.contains(".dylib") {
        return vec![lib.to_string()];
    }
    if lib == "c" || lib == "libc" {
        return vec!["libc.so.6".to_string(), "libc.so".to_string()];
    }
    if lib == "m" || lib == "libm" {
        return vec!["libm.so.6".to_string(), "libm.so".to_string()];
    }
    vec![
        format!("lib{lib}.so"),
        format!("lib{lib}-2.0.so.0"),
        format!("lib{lib}.so.0"),
        format!("lib{lib}.so.1"),
        format!("lib{lib}.so.6"),
        lib.to_string(),
    ]
}

#[cfg(unix)]
pub(crate) fn ffi_resolve_sym_result(lib: &str, sym: &str) -> Result<*mut c_void, String> {
    let map_mutex = FFI_LIBS.get_or_init(|| Mutex::new(HashMap::new()));
    let handle = {
        let mut map = map_mutex.lock().unwrap();
        if let Some(&h) = map.get(lib) {
            h as *mut c_void
        } else {
            let mut found: *mut c_void = ptr::null_mut();
            if lib.is_empty() || lib == "self" || lib == "c" || lib == "libc" {
                found = unsafe { dlopen(ptr::null(), RTLD_LAZY) };
            }
            if found.is_null() {
                for cand in ffi_dlopen_candidates(lib) {
                    if let Ok(cs) = std::ffi::CString::new(cand.as_str()) {
                        let h = unsafe { dlopen(cs.as_ptr(), RTLD_LAZY) };
                        if !h.is_null() {
                            found = h;
                            break;
                        }
                    }
                }
            }
            if found.is_null() {
                let err = unsafe {
                    let e = dlerror();
                    if e.is_null() { "dlopen failed".to_string() } else { cstr_to_str(e).to_string() }
                };
                return Err(format!("FFI: failed to load library '{lib}': {err}"));
            }
            map.insert(lib.to_string(), found as usize);
            found
        }
    };
    let cs = std::ffi::CString::new(sym).map_err(|_| format!("FFI: invalid symbol name '{sym}'"))?;
    let ptr = unsafe {
        let _ = dlerror();
        dlsym(handle, cs.as_ptr())
    };
    if ptr.is_null() {
        let err = unsafe {
            let e = dlerror();
            if e.is_null() { "symbol not found".to_string() } else { cstr_to_str(e).to_string() }
        };
        return Err(format!("FFI: failed to resolve symbol '{sym}' in '{lib}': {err}"));
    }
    Ok(ptr)
}

#[cfg(not(unix))]
pub(crate) fn ffi_resolve_sym_result(lib: &str, sym: &str) -> Result<*mut c_void, String> {
    Err(format!("FFI dlopen not implemented on this platform ({lib}:{sym})"))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_sym(lib: *const c_char, sym: *const c_char) -> *mut c_void {
    let l = unsafe { cstr_to_str(lib) };
    let s = unsafe { cstr_to_str(sym) };
    match ffi_resolve_sym_result(l, s) {
        Ok(p) => p,
        Err(msg) => {
            if let Ok(cs) = std::ffi::CString::new(msg) {
                cune_panic(cs.as_ptr());
            }
            cune_panic(c"FFI symbol resolution failed".as_ptr());
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_sym_raw(
    lib: *const c_char,
    sym: *const c_char,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> i64 {
    let l = unsafe { cstr_to_str(lib) };
    let s = unsafe { cstr_to_str(sym) };
    match ffi_resolve_sym_result(l, s) {
        Ok(p) => {
            unsafe { *ok = true };
            p as usize as i64
        }
        Err(msg) => {
            unsafe {
                *ok = false;
                *err_out = track_string(msg);
            }
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_alloc(bytes: i64) -> i64 {
    if bytes <= 0 {
        return 0;
    }
    let total = (bytes as usize) + 16;
    let lay = std::alloc::Layout::from_size_align(total, 16).unwrap();
    let base = unsafe { std::alloc::alloc_zeroed(lay) };
    if base.is_null() {
        cune_panic(c"ffi.alloc out of memory".as_ptr());
    }
    unsafe {
        *(base as *mut usize) = total;
        base.add(16) as usize as i64
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_free(addr: i64) {
    if addr == 0 {
        return;
    }
    unsafe {
        let base = (addr as usize as *mut u8).sub(16);
        let total = *(base as *const usize);
        let lay = std::alloc::Layout::from_size_align(total, 16).unwrap();
        std::alloc::dealloc(base, lay);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_read_u8(addr: i64, off: i64) -> i64 {
    if addr == 0 { return 0; }
    unsafe { *((addr as usize as *const u8).offset(off as isize)) as i64 }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_write_u8(addr: i64, off: i64, val: i64) {
    if addr == 0 { return; }
    unsafe { *((addr as usize as *mut u8).offset(off as isize)) = val as u8; }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_read_i32(addr: i64, off: i64) -> i64 {
    if addr == 0 { return 0; }
    let mut v = 0i32;
    unsafe {
        ptr::copy_nonoverlapping(
            (addr as usize as *const u8).offset(off as isize),
            (&mut v as *mut i32).cast(),
            4,
        );
    }
    v as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_write_i32(addr: i64, off: i64, val: i64) {
    if addr == 0 { return; }
    let v = val as i32;
    unsafe {
        ptr::copy_nonoverlapping(
            (&v as *const i32).cast(),
            (addr as usize as *mut u8).offset(off as isize),
            4,
        );
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_read_u32(addr: i64, off: i64) -> i64 {
    if addr == 0 { return 0; }
    let mut v = 0u32;
    unsafe {
        ptr::copy_nonoverlapping(
            (addr as usize as *const u8).offset(off as isize),
            (&mut v as *mut u32).cast(),
            4,
        );
    }
    v as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_write_u32(addr: i64, off: i64, val: i64) {
    if addr == 0 { return; }
    let v = val as u32;
    unsafe {
        ptr::copy_nonoverlapping(
            (&v as *const u32).cast(),
            (addr as usize as *mut u8).offset(off as isize),
            4,
        );
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_read_i64(addr: i64, off: i64) -> i64 {
    if addr == 0 { return 0; }
    let mut v = 0i64;
    unsafe {
        ptr::copy_nonoverlapping(
            (addr as usize as *const u8).offset(off as isize),
            (&mut v as *mut i64).cast(),
            8,
        );
    }
    v
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_write_i64(addr: i64, off: i64, val: i64) {
    if addr == 0 { return; }
    unsafe {
        ptr::copy_nonoverlapping(
            (&val as *const i64).cast(),
            (addr as usize as *mut u8).offset(off as isize),
            8,
        );
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_read_f32(addr: i64, off: i64) -> f64 {
    if addr == 0 { return 0.0; }
    let mut v = 0f32;
    unsafe {
        ptr::copy_nonoverlapping(
            (addr as usize as *const u8).offset(off as isize),
            (&mut v as *mut f32).cast(),
            4,
        );
    }
    v as f64
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_write_f32(addr: i64, off: i64, val: f64) {
    if addr == 0 { return; }
    let v = val as f32;
    unsafe {
        ptr::copy_nonoverlapping(
            (&v as *const f32).cast(),
            (addr as usize as *mut u8).offset(off as isize),
            4,
        );
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_read_f64(addr: i64, off: i64) -> f64 {
    if addr == 0 { return 0.0; }
    let mut v = 0f64;
    unsafe {
        ptr::copy_nonoverlapping(
            (addr as usize as *const u8).offset(off as isize),
            (&mut v as *mut f64).cast(),
            8,
        );
    }
    v
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_write_f64(addr: i64, off: i64, val: f64) {
    if addr == 0 { return; }
    unsafe {
        ptr::copy_nonoverlapping(
            (&val as *const f64).cast(),
            (addr as usize as *mut u8).offset(off as isize),
            8,
        );
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_read_cstr(addr: i64) -> *const c_char {
    if addr == 0 {
        return track_string(String::new());
    }
    track_string(unsafe { cstr_to_str(addr as usize as *const c_char).to_string() })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_write_f64_buf(addr: i64, arr: *mut CuneArr) {
    if addr == 0 || arr.is_null() {
        return;
    }
    unsafe {
        let a = &*arr;
        let bytes = a.len * std::mem::size_of::<f64>();
        if bytes > 0 {
            ptr::copy_nonoverlapping(a.data, addr as usize as *mut u8, bytes);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_read_f64_buf(addr: i64, count: i64) -> *mut CuneArr {
    if addr == 0 || count <= 0 {
        return cune_arr_new(std::mem::size_of::<f64>());
    }
    let n = count as usize;
    let out = cune_arr_new_cap(std::mem::size_of::<f64>(), n);
    let bytes = n * std::mem::size_of::<f64>();
    unsafe {
        let a = &mut *out;
        ptr::copy_nonoverlapping(addr as usize as *const u8, a.data, bytes);
        a.len = n;
    }
    out
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_ffi_write_u32_buf(addr: i64, arr: *mut CuneArr) {
    if addr == 0 || arr.is_null() {
        return;
    }
    unsafe {
        let a = &*arr;
        let dst = addr as usize as *mut u32;
        let src = a.data as *const i64;
        for i in 0..a.len {
            *dst.add(i) = *src.add(i) as u32;
        }
    }
}
