//! File I/O, channels, tasks, string builder.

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
use crate::ffi::*;

unsafe extern "C" {
    fn memchr(s: *const c_void, c: i32, n: usize) -> *const c_void;
}



// ── File I/O (`fs`) and OS (`sys`) ─────────────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_init(argc: i32, argv: *const *const c_char) {
    ARGS.with(|cell| {
        let mut v = cell.borrow_mut();
        v.clear();
        for i in 0..argc.max(0) as usize {
            let p = unsafe { *argv.add(i) };
            v.push(unsafe { cstr_to_str(p).to_string() });
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_args() -> *mut CuneArr {
    let arr = cune_arr_new(std::mem::size_of::<*const c_char>());
    ARGS.with(|cell| {
        for a in cell.borrow().iter() {
            let p = track_string(a.clone());
            cune_arr_push_raw(arr, (&p as *const *const c_char).cast());
        }
    });
    arr
}

thread_local! {
    pub(crate) static STDIN_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_io_read_line(ok: *mut bool) -> *const c_char {
    use std::io::Read;
    let mut line: Vec<u8> = Vec::new();
    let eof = STDIN_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        loop {
            if !buf.is_empty() {
                let q = unsafe { memchr(buf.as_ptr().cast(), b'\n' as i32, buf.len()) };
                if !q.is_null() {
                    let rel = (q as usize) - (buf.as_ptr() as usize);
                    line.extend_from_slice(&buf[..rel]);
                    buf.drain(..=rel);
                    return false;
                }
                line.extend_from_slice(&buf);
                buf.clear();
            }
            let mut chunk = [0u8; 8192];
            let n = std::io::stdin().read(&mut chunk).unwrap_or(0);
            if n == 0 {
                return true;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    });
    if eof && line.is_empty() {
        unsafe { *ok = false };
        track_bytes(b"")
    } else {
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        unsafe { *ok = true };
        track_bytes(&line)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sys_env_raw(key: *const c_char, has: *mut bool) -> *const c_char {
    let k = unsafe { cstr_to_str(key) };
    match std::env::var(k) {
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
pub extern "C" fn cune_sys_exit(code: i64) -> ! {
    cune_heap_shutdown();
    std::process::exit(code as i32);
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_path_join(a: *const c_char, b: *const c_char) -> *const c_char {
    let sa = unsafe { cstr_to_str(a) };
    let sb = unsafe { cstr_to_str(b) };
    let joined = std::path::Path::new(sa).join(sb);
    track_string(joined.to_string_lossy().into_owned())
}

pub struct CuneFile {
    file: Option<fs::File>,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_file_open_write(
    path: *const c_char,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *mut CuneFile {
    let p = unsafe { cstr_to_str(path) };
    match fs::File::create(p) {
        Ok(f) => {
            unsafe { *ok = true };
            Box::into_raw(Box::new(CuneFile { file: Some(f) }))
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
pub extern "C" fn cune_file_write(f: *mut CuneFile, content: *const c_char) -> CuneUnitRes {
    if f.is_null() {
        return CuneUnitRes { ok: false, message: track_string("file handle is null".into()) };
    }
    let bytes = unsafe { cstr_to_str(content).as_bytes() };
    let file_opt = unsafe { &mut (*f).file };
    let Some(file) = file_opt.as_mut() else {
        return CuneUnitRes { ok: false, message: track_string("file is closed".into()) };
    };
    match file.write_all(bytes) {
        Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_file_close(f: *mut CuneFile) {
    if !f.is_null() {
        unsafe {
            if let Some(mut file) = (*f).file.take() {
                let _ = file.flush();
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_file_free(f: *mut CuneFile) {
    if !f.is_null() {
        unsafe {
            let mut cf = Box::from_raw(f);
            if let Some(mut file) = cf.file.take() {
                let _ = file.flush();
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_csv_resolve_input(
    input: *const c_char,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *const c_char {
    let s = unsafe { cstr_to_str(input) };
    if !s.contains('\n') && !s.contains(',') {
        let p = std::path::Path::new(s);
        if p.is_file() {
            return cune_fs_read_raw(input, ok, err_out);
        }
        if s.ends_with(".csv") {
            unsafe {
                *ok = false;
                *err_out = track_string(format!("file not found: {s}"));
            }
            return ptr::null();
        }
    }
    unsafe { *ok = true };
    input
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_json_prettify(input: *const c_char) -> *const c_char {
    let s = unsafe { cstr_to_str(input) };
    let mut out = String::with_capacity(s.len() + s.len() / 2);
    let mut indent: usize = 0;
    let mut in_str = false;
    let mut escape = false;
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if in_str {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
        } else {
            match ch {
                '"' => {
                    in_str = true;
                    out.push(ch);
                }
                '{' | '[' => {
                    out.push(ch);
                    // Keep empty `{}` / `[]` compact.
                    let mut j = i + 1;
                    while j < chars.len() && chars[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < chars.len() && ((ch == '{' && chars[j] == '}') || (ch == '[' && chars[j] == ']')) {
                        out.push(chars[j]);
                        i = j;
                    } else {
                        indent += 1;
                        out.push('\n');
                        for _ in 0..indent {
                            out.push_str("  ");
                        }
                    }
                }
                '}' | ']' => {
                    indent = indent.saturating_sub(1);
                    out.push('\n');
                    for _ in 0..indent {
                        out.push_str("  ");
                    }
                    out.push(ch);
                }
                ',' => {
                    out.push(',');
                    out.push('\n');
                    for _ in 0..indent {
                        out.push_str("  ");
                    }
                }
                ':' => {
                    out.push_str(": ");
                }
                c if c.is_ascii_whitespace() => {}
                c => out.push(c),
            }
        }
        i += 1;
    }
    track_string(out)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_exists(path: *const c_char) -> bool {
    std::path::Path::new(unsafe { cstr_to_str(path) }).exists()
}

pub(crate) fn fs_read_direct(p: &str) -> std::io::Result<*const c_char> {
    use std::io::Read;
    let mut f = fs::File::open(p)?;
    let meta = f.metadata()?;
    if meta.is_file() {
        let size = meta.len() as usize;
        // Read directly into the string arena: one buffer instead of
        // `String` + arena copy (halves peak memory for large `fs.read`).
        let dst = with_arena(|arena| arena.alloc_region(size + 1));
        let slice = unsafe { std::slice::from_raw_parts_mut(dst, size) };
        f.read_exact(slice)?;
        if std::str::from_utf8(slice).is_err() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "stream did not contain valid UTF-8",
            ));
        }
        unsafe { *dst.add(size) = 0 };
        return Ok(dst as *const c_char);
    }
    let mut s = String::new();
    f.read_to_string(&mut s)?;
    Ok(track_string(s))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_read_raw(
    path: *const c_char,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *const c_char {
    let p = unsafe { cstr_to_str(path) };
    match fs_read_direct(p) {
        Ok(s) => {
            unsafe { *ok = true };
            s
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
pub extern "C" fn cune_fs_read_raw_bytes(
    path: *const c_char,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *const c_char {
    let p = unsafe { cstr_to_str(path) };
    match fs::read(p) {
        Ok(bytes) => {
            unsafe { *ok = true };
            let out = track_cstr_bytes(&bytes);
            let ascii = bytes.is_ascii();
            with_str_state(|st| {
                st.cache_set(out as usize, bytes.len(), ascii);
                st.register_raw(out as usize, bytes.len());
            });
            out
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

pub struct CuneFileLines {
    file: fs::File,
    buf: Vec<u8>,
    pos: usize,
    filled: usize,
    spill: Vec<u8>,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_read_bytes_raw(
    path: *const c_char,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *mut CuneArr {
    let p = unsafe { cstr_to_str(path) };
    match fs::read(p) {
        Ok(bytes) => {
            unsafe { *ok = true };
            let arr = cune_arr_new_cap(8, bytes.len());
            unsafe {
                let a = &mut *arr;
                if !bytes.is_empty() {
                    let ptr = a.data as *mut i64;
                    for (i, b) in bytes.iter().enumerate() {
                        *ptr.add(i) = *b as i64;
                    }
                    a.len = bytes.len();
                }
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
pub extern "C" fn cune_fs_write_ints(path: *const c_char, arr: *mut CuneArr) -> CuneUnitRes {
    let p = unsafe { cstr_to_str(path) };
    if arr.is_null() {
        return CuneUnitRes { ok: false, message: track_string("ints array is null".into()) };
    }
    let n = cune_arr_len(arr) as usize;
    let data = cune_arr_data(arr) as *const i64;
    let mut out: Vec<u8> = Vec::with_capacity(n * 8);
    unsafe {
        let dst = out.as_mut_ptr();
        for i in 0..n {
            ptr::copy_nonoverlapping(data.add(i) as *const u8, dst.add(i * 8), 8);
        }
        out.set_len(n * 8);
    }
    match fs::write(p, out) {
        Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_write_bytes(path: *const c_char, arr: *mut CuneArr) -> CuneUnitRes {
    let p = unsafe { cstr_to_str(path) };
    if arr.is_null() {
        return CuneUnitRes { ok: false, message: track_string("bytes array is null".into()) };
    }
    let n = cune_arr_len(arr) as usize;
    let data = cune_arr_data(arr) as *const i64;
    let mut out: Vec<u8> = Vec::with_capacity(n);
    unsafe {
        let dst = out.as_mut_ptr();
        for i in 0..n {
            *dst.add(i) = ((*data.add(i) as u64) & 0xFF) as u8;
        }
        out.set_len(n);
    }
    match fs::write(p, out) {
        Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_lines_open(path: *const c_char) -> *mut CuneFileLines {
    if path.is_null() {
        return ptr::null_mut();
    }
    let p = unsafe { cstr_to_str(path) };
    match fs::File::open(p) {
        Ok(f) => Box::into_raw(Box::new(CuneFileLines {
            file: f,
            buf: vec![0u8; 64 * 1024],
            pos: 0,
            filled: 0,
            spill: Vec::new(),
        })),
        Err(_) => ptr::null_mut(),
    }
}

#[inline(always)]
pub(crate) fn fs_lines_read_chunk(it: &mut CuneFileLines) -> Option<(*const u8, usize)> {
    use std::io::Read;
    if it.pos >= it.filled {
        it.pos = 0;
        it.filled = match it.file.read(&mut it.buf) {
            Ok(n) => n,
            Err(_) => 0,
        };
        if it.filled == 0 {
            return None;
        }
        with_str_state(|st| st.clear_str_cache());
    }
    let rem = it.filled - it.pos;
    let nl = unsafe { memchr(it.buf.as_ptr().add(it.pos).cast(), b'\n' as i32, rem) };
    if !nl.is_null() {
        let nl_off = (nl as usize) - (it.buf.as_ptr() as usize);
        let start = it.pos;
        let mut end = nl_off;
        if end > start && it.buf[end - 1] == b'\r' {
            end -= 1;
        }
        it.buf[end] = 0;
        it.pos = nl_off + 1;
        return Some((unsafe { it.buf.as_ptr().add(start) }, end - start));
    }
    if !it.spill.is_empty() {
        let prev_spill = it.spill.as_ptr() as usize;
        with_str_state(|st| st.invalidate_str_cache(prev_spill));
    }
    it.spill.clear();
    it.spill.extend_from_slice(&it.buf[it.pos..it.filled]);
    it.pos = it.filled;
    loop {
        let n = match it.file.read(&mut it.buf) {
            Ok(n) => n,
            Err(_) => 0,
        };
        if n == 0 {
            it.filled = 0;
            break;
        }
        it.filled = n;
        with_str_state(|st| st.clear_str_cache());
        let nl2 = unsafe { memchr(it.buf.as_ptr().cast(), b'\n' as i32, n) };
        if !nl2.is_null() {
            let nl_off = (nl2 as usize) - (it.buf.as_ptr() as usize);
            it.spill.extend_from_slice(&it.buf[..nl_off]);
            it.pos = nl_off + 1;
            break;
        }
        it.spill.extend_from_slice(&it.buf[..n]);
    }
    if it.spill.last() == Some(&b'\r') {
        it.spill.pop();
    }
    let len = it.spill.len();
    it.spill.push(0);
    Some((it.spill.as_ptr(), len))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_lines_next(it: *mut CuneFileLines) -> *const c_char {
    if it.is_null() {
        return ptr::null();
    }
    let it = unsafe { &mut *it };
    match fs_lines_read_chunk(it) {
        None => {
            with_str_state(|st| st.clear_str_cache());
            ptr::null()
        }
        Some((ptr, _len)) => ptr as *const c_char,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_lines_next_copy(it: *mut CuneFileLines) -> *const c_char {
    if it.is_null() {
        return ptr::null();
    }
    let it = unsafe { &mut *it };
    match fs_lines_read_chunk(it) {
        None => ptr::null(),
        Some((ptr, len)) => track_cstr_bytes(unsafe { std::slice::from_raw_parts(ptr, len) }),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_lines_close(it: *mut CuneFileLines) {
    if !it.is_null() {
        let _boxed = unsafe { Box::from_raw(it) };
        with_str_state(|st| st.clear_str_cache());
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_write(path: *const c_char, content: *const c_char) -> CuneUnitRes {
    let p = unsafe { cstr_to_str(path) };
    let c = unsafe { cstr_to_str(content) };
    match fs::write(p, c) {
        Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

// ── Thread-safe Channels & OS tasks (pure Rust Mutex + Condvar) ────────────

pub(crate) const CHAN_SLOT_MASK: u32 = 3;
pub(crate) const CHAN_SLOT_EMPTY: u32 = 0;
pub(crate) const CHAN_SLOT_WRITING: u32 = 1;
pub(crate) const CHAN_SLOT_FULL: u32 = 2;
pub(crate) const CHAN_SLOT_READING: u32 = 3;
pub(crate) const CHAN_SLOW_NONEMPTY: u32 = 4;
pub(crate) const CHAN_CLOSED: u32 = 8;
pub(crate) const CHAN_SLOW_ONLY: u32 = 16;
pub(crate) const CHAN_WAITER_ONE: u32 = 32;
pub(crate) const CHAN_FAST_SEND_BLOCK_MASK: u32 =
    CHAN_SLOT_MASK | CHAN_SLOW_NONEMPTY | CHAN_CLOSED | CHAN_SLOW_ONLY;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[inline]
pub(crate) fn futex_wait_private(atom: &AtomicU32, expected: u32) {
    unsafe extern "C" {
        fn syscall(num: isize, ...) -> isize;
        fn __errno_location() -> *mut i32;
    }
    const SYS_FUTEX: isize = 202;
    const FUTEX_WAIT_PRIVATE: i32 = 128;
    const EINTR: i32 = 4;
    loop {
        let rc = unsafe {
            syscall(
                SYS_FUTEX,
                atom as *const AtomicU32,
                FUTEX_WAIT_PRIVATE,
                expected,
                ptr::null::<c_void>(),
                ptr::null::<u32>(),
                0i32,
            )
        };
        if rc == 0 {
            return;
        }
        if unsafe { *__errno_location() } == EINTR {
            continue;
        }
        return;
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[inline]
pub(crate) fn futex_wake_private(atom: &AtomicU32, count: i32) {
    unsafe extern "C" {
        fn syscall(num: isize, ...) -> isize;
    }
    const SYS_FUTEX: isize = 202;
    const FUTEX_WAKE_PRIVATE: i32 = 129;
    unsafe {
        syscall(
            SYS_FUTEX,
            atom as *const AtomicU32,
            FUTEX_WAKE_PRIVATE,
            count,
            ptr::null::<c_void>(),
            ptr::null::<u32>(),
            0i32,
        );
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
#[inline]
pub(crate) fn futex_wait_private(_atom: &AtomicU32, _expected: u32) {
    thread::yield_now();
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
#[inline]
pub(crate) fn futex_wake_private(_atom: &AtomicU32, _count: i32) {}

pub(crate) struct ChanSlow {
    /// Small scalar elements (<= 8 bytes) when spilling past the inline baton slot or in SLOW_ONLY mode.
    pub(crate) inline: VecDeque<u64>,
    pub(crate) queue: VecDeque<Vec<u8>>,
    pub(crate) closed: bool,
    /// 0 = unbounded; otherwise a bounded queue with this capacity (implies `CHAN_SLOW_ONLY`).
    pub(crate) cap: usize,
    /// Updated and checked only while holding `mu` so skips of `notify_*` never miss a sleeping waiter.
    pub(crate) recv_waiters: usize,
    pub(crate) send_waiters: usize,
}

/// Lock-free single-word Linux futex baton channel (`cap == 0`, `elem_size <= 8`, non-str),
/// spilling bursty depth (`len > 1`), bounded (`cap > 0`), wide (`elem_size > 8`), and string
/// channels into `mu` + `Condvar`.
#[repr(C, align(64))]
pub(crate) struct ChanInner {
    pub(crate) state: AtomicU32,
    pub(crate) slot: std::cell::UnsafeCell<u64>,
    pub(crate) mu: Mutex<ChanSlow>,
    pub(crate) not_empty: Condvar,
    pub(crate) not_full: Condvar,
    pub(crate) elem_size: usize,
    pub(crate) is_obj: bool,
}

unsafe impl Send for ChanInner {}
unsafe impl Sync for ChanInner {}

impl Drop for ChanInner {
    fn drop(&mut self) {
        if self.is_obj {
            let s = *self.state.get_mut();
            if (s & CHAN_SLOT_MASK) == CHAN_SLOT_FULL {
                let raw = *self.slot.get_mut();
                cune_release(raw as *mut c_void);
            }
            let st = self.mu.get_mut().unwrap_or_else(|e| e.into_inner());
            while let Some(raw) = st.inline.pop_front() {
                cune_release(raw as *mut c_void);
            }
            while let Some(v) = st.queue.pop_front() {
                let mut raw: *mut c_void = ptr::null_mut();
                unsafe {
                    ptr::copy_nonoverlapping(
                        v.as_ptr(),
                        (&mut raw as *mut *mut c_void).cast(),
                        std::mem::size_of::<*mut c_void>(),
                    );
                }
                cune_release(raw);
            }
        }
    }
}

pub struct CuneChan {
    inner: Arc<ChanInner>,
}

#[inline]
pub(crate) fn chan_sync_token(inner: &ChanInner) -> *const c_void {
    (inner as *const ChanInner) as *const c_void
}

/// Distinct TSan token modeling happens-before of the uninstrumented Rust `Mutex<ChanSlow>`.
#[inline]
pub(crate) fn chan_mu_token(inner: &ChanInner) -> *const c_void {
    ((inner as *const ChanInner) as usize).wrapping_add(1) as *const c_void
}

#[inline]
pub(crate) fn lock_chan_mu(inner: &ChanInner) -> std::sync::MutexGuard<'_, ChanSlow> {
    let g = inner.mu.lock().unwrap();
    if tsan_hooks().0.is_some() {
        tsan_acquire(chan_mu_token(inner));
    }
    g
}

#[inline]
pub(crate) fn unlock_chan_mu(inner: &ChanInner, g: std::sync::MutexGuard<'_, ChanSlow>) {
    if tsan_hooks().1.is_some() {
        tsan_release(chan_mu_token(inner));
    }
    drop(g);
}

#[inline]
pub(crate) fn wait_not_empty<'a>(
    inner: &'a ChanInner,
    st: std::sync::MutexGuard<'a, ChanSlow>,
) -> std::sync::MutexGuard<'a, ChanSlow> {
    if tsan_hooks().1.is_some() {
        tsan_release(chan_mu_token(inner));
    }
    let st = inner.not_empty.wait(st).unwrap();
    if tsan_hooks().0.is_some() {
        tsan_acquire(chan_mu_token(inner));
    }
    st
}

#[inline]
pub(crate) fn wait_not_full<'a>(
    inner: &'a ChanInner,
    st: std::sync::MutexGuard<'a, ChanSlow>,
) -> std::sync::MutexGuard<'a, ChanSlow> {
    if tsan_hooks().1.is_some() {
        tsan_release(chan_mu_token(inner));
    }
    let st = inner.not_full.wait(st).unwrap();
    if tsan_hooks().0.is_some() {
        tsan_acquire(chan_mu_token(inner));
    }
    st
}

#[inline]
pub(crate) fn chan_len(st: &ChanSlow) -> usize {
    st.inline.len() + st.queue.len()
}

/// Permanently transitions a channel to `CHAN_SLOW_ONLY` (caller must hold `mu`).
/// Moves any in-flight `slot` value to the front of `st.inline` to preserve strict FIFO.
/// Returns `true` if the caller should call `futex_wake_private(&inner.state, i32::MAX)` after unlocking.
pub(crate) fn transition_to_slow_only(inner: &ChanInner, st: &mut ChanSlow) -> bool {
    let cur = inner.state.load(Ordering::Acquire);
    if (cur & CHAN_SLOW_ONLY) != 0 {
        return false;
    }
    let prev = inner.state.fetch_or(CHAN_SLOW_ONLY, Ordering::AcqRel);
    if (prev & CHAN_SLOW_ONLY) != 0 {
        return false;
    }
    // No new fast-path sender can now win EMPTY -> WRITING. Drain any in-flight slot.
    let mut s = prev | CHAN_SLOW_ONLY;
    loop {
        match s & CHAN_SLOT_MASK {
            CHAN_SLOT_EMPTY => break,
            CHAN_SLOT_WRITING | CHAN_SLOT_READING => {
                core::hint::spin_loop();
                s = inner.state.load(Ordering::Acquire);
            }
            CHAN_SLOT_FULL => {
                match inner.state.compare_exchange_weak(
                    s,
                    s | CHAN_SLOT_READING,
                    Ordering::Acquire,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        let raw = unsafe { *inner.slot.get() };
                        st.inline.push_front(raw);
                        inner.state.fetch_and(!CHAN_SLOT_MASK, Ordering::Release);
                        break;
                    }
                    Err(next) => s = next,
                }
            }
            _ => unreachable!(),
        }
    }
    inner.state.load(Ordering::Acquire) >= CHAN_WAITER_ONE
}

#[inline]
pub(crate) fn chan_new_impl(elem_size: usize, is_obj: bool, cap: usize) -> *mut CuneChan {
    let init_state = if cap > 0 || elem_size > 8 {
        CHAN_SLOW_ONLY
    } else {
        0
    };
    Box::into_raw(Box::new(CuneChan {
        inner: Arc::new(ChanInner {
            state: AtomicU32::new(init_state),
            slot: std::cell::UnsafeCell::new(0),
            mu: Mutex::new(ChanSlow {
                inline: VecDeque::new(),
                queue: VecDeque::new(),
                closed: false,
                cap,
                recv_waiters: 0,
                send_waiters: 0,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            elem_size,
            is_obj,
        }),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_new(elem_size: usize) -> *mut CuneChan {
    chan_new_impl(elem_size, false, 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_new_obj() -> *mut CuneChan {
    chan_new_impl(std::mem::size_of::<*mut c_void>(), true, 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_set_capacity(c: *mut CuneChan, cap: i64) {
    if c.is_null() {
        return;
    }
    let inner = unsafe { &(*c).inner };
    let mut st = lock_chan_mu(inner);
    st.cap = if cap > 0 { cap as usize } else { 0 };
    let wake_futex = if st.cap > 0 {
        transition_to_slow_only(inner, &mut st)
    } else {
        false
    };
    let wake_send = st.send_waiters > 0;
    unlock_chan_mu(inner, st);
    if wake_futex {
        futex_wake_private(&inner.state, i32::MAX);
    }
    if wake_send {
        inner.not_full.notify_all();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_clone(c: *mut CuneChan) -> *mut CuneChan {
    if c.is_null() {
        return ptr::null_mut();
    }
    Box::into_raw(Box::new(CuneChan {
        inner: Arc::clone(unsafe { &(*c).inner }),
    }))
}

/// Returns a stable pointer shared by all clones of a channel (for TSan happens-before annotations).
#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_sync_token(c: *const CuneChan) -> *const c_void {
    if c.is_null() {
        return ptr::null();
    }
    chan_sync_token(unsafe { &(*c).inner })
}

#[inline]
pub(crate) fn chan_send_u64(inner: &ChanInner, val: u64) {
    let mut s = inner.state.load(Ordering::Relaxed);
    loop {
        if (s & CHAN_FAST_SEND_BLOCK_MASK) != 0 {
            break;
        }
        match inner.state.compare_exchange_weak(
            s,
            s | CHAN_SLOT_WRITING,
            Ordering::Acquire,
            Ordering::Relaxed,
        ) {
            Ok(_) => {
                unsafe { *inner.slot.get() = val };
                if tsan_hooks().1.is_some() {
                    tsan_release(chan_sync_token(inner));
                }
                // WRITING (1) -> FULL (2), preserving any concurrent WAITER_ONE/CLOSED bits.
                let prev = inner.state.fetch_add(1, Ordering::Release);
                if prev >= CHAN_WAITER_ONE {
                    futex_wake_private(&inner.state, 1);
                }
                return;
            }
            Err(cur) => s = cur,
        }
    }
    chan_send_u64_slow(inner, val);
}

pub(crate) fn chan_send_u64_slow(inner: &ChanInner, val: u64) {
    let mut st = lock_chan_mu(inner);
    while st.cap > 0 && chan_len(&st) >= st.cap && !st.closed {
        st.send_waiters += 1;
        st = wait_not_full(inner, st);
        st.send_waiters -= 1;
    }
    if st.closed {
        let is_obj = inner.is_obj;
        unlock_chan_mu(inner, st);
        if is_obj {
            cune_release(val as *mut c_void);
        }
        return;
    }
    st.inline.push_back(val);
    if tsan_hooks().1.is_some() {
        tsan_release(chan_sync_token(inner));
    }
    let cur = inner.state.load(Ordering::Relaxed);
    let wake_futex = if (cur & CHAN_SLOW_ONLY) == 0 {
        let prev = inner.state.fetch_or(CHAN_SLOW_NONEMPTY, Ordering::Release);
        (prev & CHAN_SLOW_ONLY) == 0 && prev >= CHAN_WAITER_ONE
    } else {
        false
    };
    let wake_cv = st.recv_waiters > 0;
    unlock_chan_mu(inner, st);
    if wake_futex {
        futex_wake_private(&inner.state, 1);
    }
    if wake_cv {
        inner.not_empty.notify_one();
    }
}

pub(crate) fn chan_recv_u64_slow_only(inner: &ChanInner) -> Option<u64> {
    let mut st = lock_chan_mu(inner);
    while chan_len(&st) == 0 && !st.closed {
        st.recv_waiters += 1;
        st = wait_not_empty(inner, st);
        st.recv_waiters -= 1;
    }
    let res = st.inline.pop_front();
    if res.is_some() {
        if chan_len(&st) == 0 && (inner.state.load(Ordering::Relaxed) & CHAN_SLOW_NONEMPTY) != 0 {
            inner.state.fetch_and(!CHAN_SLOW_NONEMPTY, Ordering::Release);
        }
        let wake_send = st.cap > 0 && st.send_waiters > 0;
        if tsan_hooks().0.is_some() {
            tsan_acquire(chan_sync_token(inner));
        }
        unlock_chan_mu(inner, st);
        if wake_send {
            inner.not_full.notify_one();
        }
        res
    } else {
        unlock_chan_mu(inner, st);
        None
    }
}

#[inline]
pub(crate) fn chan_recv_u64(inner: &ChanInner) -> Option<u64> {
    loop {
        let s = inner.state.load(Ordering::Acquire);
        if (s & CHAN_SLOW_ONLY) != 0 {
            return chan_recv_u64_slow_only(inner);
        }
        let slot = s & CHAN_SLOT_MASK;
        if slot == CHAN_SLOT_FULL {
            if inner
                .state
                .compare_exchange_weak(
                    s,
                    s | CHAN_SLOT_READING,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                let val = unsafe { *inner.slot.get() };
                if tsan_hooks().0.is_some() {
                    tsan_acquire(chan_sync_token(inner));
                }
                inner.state.fetch_and(!CHAN_SLOT_MASK, Ordering::Release);
                return Some(val);
            }
            continue;
        }
        if slot == CHAN_SLOT_WRITING || slot == CHAN_SLOT_READING {
            core::hint::spin_loop();
            continue;
        }
        if (s & CHAN_SLOW_NONEMPTY) != 0 {
            let mut st = lock_chan_mu(inner);
            if let Some(val) = st.inline.pop_front() {
                if chan_len(&st) == 0 {
                    inner.state.fetch_and(!CHAN_SLOW_NONEMPTY, Ordering::Release);
                }
                let wake_send = st.cap > 0 && st.send_waiters > 0;
                if tsan_hooks().0.is_some() {
                    tsan_acquire(chan_sync_token(inner));
                }
                unlock_chan_mu(inner, st);
                if wake_send {
                    inner.not_full.notify_one();
                }
                return Some(val);
            }
            unlock_chan_mu(inner, st);
            continue;
        }
        if (s & CHAN_CLOSED) != 0 {
            return None;
        }
        let wait_val = s + CHAN_WAITER_ONE;
        if inner
            .state
            .compare_exchange_weak(s, wait_val, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            futex_wait_private(&inner.state, wait_val);
            inner.state.fetch_sub(CHAN_WAITER_ONE, Ordering::Relaxed);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_send_i64(c: *mut CuneChan, val: i64) {
    if c.is_null() {
        return;
    }
    let inner = unsafe { &(*c).inner };
    chan_send_u64(inner, val as u64);
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_recv_i64(c: *mut CuneChan, ok: *mut u8) -> i64 {
    if c.is_null() {
        if !ok.is_null() {
            unsafe { *ok = 0 };
        }
        return 0;
    }
    let inner = unsafe { &(*c).inner };
    match chan_recv_u64(inner) {
        Some(raw) => {
            if !ok.is_null() {
                unsafe { *ok = 1 };
            }
            raw as i64
        }
        None => {
            if !ok.is_null() {
                unsafe { *ok = 0 };
            }
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_send_raw(c: *mut CuneChan, elem: *const u8) {
    if c.is_null() || elem.is_null() {
        return;
    }
    let inner = unsafe { &(*c).inner };
    if inner.elem_size <= 8 {
        let mut raw: u64 = 0;
        unsafe {
            ptr::copy_nonoverlapping(elem, (&mut raw as *mut u64).cast::<u8>(), inner.elem_size);
        }
        chan_send_u64(inner, raw);
        return;
    }
    let v = unsafe { std::slice::from_raw_parts(elem, inner.elem_size).to_vec() };
    let mut st = lock_chan_mu(inner);
    while st.cap > 0 && chan_len(&st) >= st.cap && !st.closed {
        st.send_waiters += 1;
        st = wait_not_full(inner, st);
        st.send_waiters -= 1;
    }
    if st.closed {
        let is_obj = inner.is_obj;
        unlock_chan_mu(inner, st);
        if is_obj {
            let mut raw: *mut c_void = ptr::null_mut();
            unsafe {
                ptr::copy_nonoverlapping(
                    elem,
                    (&mut raw as *mut *mut c_void).cast(),
                    std::mem::size_of::<*mut c_void>(),
                );
            }
            cune_release(raw);
        }
        return;
    }
    st.queue.push_back(v);
    if tsan_hooks().1.is_some() {
        tsan_release(chan_sync_token(inner));
    }
    let wake = st.recv_waiters > 0;
    unlock_chan_mu(inner, st);
    if wake {
        inner.not_empty.notify_one();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_recv_raw(c: *mut CuneChan, out: *mut u8) -> bool {
    if c.is_null() || out.is_null() {
        return false;
    }
    let inner = unsafe { &(*c).inner };
    if inner.elem_size <= 8 {
        if let Some(raw) = chan_recv_u64(inner) {
            unsafe {
                ptr::copy_nonoverlapping((&raw as *const u64).cast::<u8>(), out, inner.elem_size);
            }
            return true;
        }
        return false;
    }
    let mut st = lock_chan_mu(inner);
    while chan_len(&st) == 0 && !st.closed {
        st.recv_waiters += 1;
        st = wait_not_empty(inner, st);
        st.recv_waiters -= 1;
    }
    if let Some(v) = st.queue.pop_front() {
        let wake = st.cap > 0 && st.send_waiters > 0;
        if tsan_hooks().0.is_some() {
            tsan_acquire(chan_sync_token(inner));
        }
        unlock_chan_mu(inner, st);
        if wake {
            inner.not_full.notify_one();
        }
        unsafe { ptr::copy_nonoverlapping(v.as_ptr(), out, inner.elem_size) };
        true
    } else {
        unlock_chan_mu(inner, st);
        false
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_send_str(c: *mut CuneChan, s: *const c_char) {
    if c.is_null() {
        return;
    }
    let inner = unsafe { &(*c).inner };
    let bytes = unsafe { cstr_to_str(s).as_bytes().to_vec() };
    let mut st = lock_chan_mu(inner);
    let wake_futex = transition_to_slow_only(inner, &mut st);
    while st.cap > 0 && chan_len(&st) >= st.cap && !st.closed {
        st.send_waiters += 1;
        st = wait_not_full(inner, st);
        st.send_waiters -= 1;
    }
    if st.closed {
        unlock_chan_mu(inner, st);
        if wake_futex {
            futex_wake_private(&inner.state, i32::MAX);
        }
        return;
    }
    st.queue.push_back(bytes);
    if tsan_hooks().1.is_some() {
        tsan_release(chan_sync_token(inner));
    }
    let wake = st.recv_waiters > 0;
    unlock_chan_mu(inner, st);
    if wake_futex {
        futex_wake_private(&inner.state, i32::MAX);
    }
    if wake {
        inner.not_empty.notify_one();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_recv_str(c: *mut CuneChan, out: *mut *const c_char) -> bool {
    if c.is_null() || out.is_null() {
        return false;
    }
    let inner = unsafe { &(*c).inner };
    let mut st = lock_chan_mu(inner);
    let wake_futex = transition_to_slow_only(inner, &mut st);
    if wake_futex {
        futex_wake_private(&inner.state, i32::MAX);
    }
    while chan_len(&st) == 0 && !st.closed {
        st.recv_waiters += 1;
        st = wait_not_empty(inner, st);
        st.recv_waiters -= 1;
    }
    if let Some(bytes) = st.queue.pop_front() {
        if chan_len(&st) == 0 && (inner.state.load(Ordering::Relaxed) & CHAN_SLOW_NONEMPTY) != 0 {
            inner.state.fetch_and(!CHAN_SLOW_NONEMPTY, Ordering::Release);
        }
        let wake = st.cap > 0 && st.send_waiters > 0;
        if tsan_hooks().0.is_some() {
            tsan_acquire(chan_sync_token(inner));
        }
        unlock_chan_mu(inner, st);
        if wake {
            inner.not_full.notify_one();
        }
        let s = String::from_utf8_lossy(&bytes).into_owned();
        unsafe { *out = track_string(s) };
        true
    } else {
        unlock_chan_mu(inner, st);
        false
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_close(c: *mut CuneChan) {
    if c.is_null() {
        return;
    }
    let inner = unsafe { &(*c).inner };
    let mut st = lock_chan_mu(inner);
    st.closed = true;
    let prev = inner.state.fetch_or(CHAN_CLOSED, Ordering::AcqRel);
    let wake_recv = st.recv_waiters > 0;
    let wake_send = st.send_waiters > 0;
    unlock_chan_mu(inner, st);
    if (prev & CHAN_SLOW_ONLY) == 0 && prev >= CHAN_WAITER_ONE {
        futex_wake_private(&inner.state, i32::MAX);
    }
    if wake_recv {
        inner.not_empty.notify_all();
    }
    if wake_send {
        inner.not_full.notify_all();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_release(c: *mut CuneChan) {
    if c.is_null() {
        return;
    }
    drop(unsafe { Box::from_raw(c) });
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_alloc_env(size: usize) -> *mut u8 {
    if size == 0 {
        return ptr::null_mut();
    }
    let layout = std::alloc::Layout::from_size_align(size, 16)
        .unwrap_or_else(|_| panic!("cune_alloc_env: invalid layout size={size}"));
    let p = unsafe { std::alloc::alloc(layout) };
    if p.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    p
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_free_env(ptr: *mut u8, size: usize) {
    if ptr.is_null() || size == 0 {
        return;
    }
    let layout = std::alloc::Layout::from_size_align(size, 16)
        .unwrap_or_else(|_| panic!("cune_free_env: invalid layout size={size}"));
    unsafe { std::alloc::dealloc(ptr, layout) };
}

pub struct CuneTask {
    handle: Option<JoinHandle<()>>,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_spawn(tramp: extern "C" fn(*mut u8), env: *mut u8) -> *mut CuneTask {
    SINGLE_THREADED.store(false, Ordering::Release);
    CUNE_GC_FAST_OK.store(0, Ordering::Release);
    let env_addr = env as usize;
    let handle = thread::spawn(move || {
        tramp(env_addr as *mut u8);
        cune_heap_shutdown();
    });
    Box::into_raw(Box::new(CuneTask { handle: Some(handle) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_spawn_chan(
    worker: extern "C" fn(*mut CuneChan),
    ch: *mut CuneChan,
) -> *mut CuneTask {
    let ch_addr = cune_chan_clone(ch) as usize;
    let handle = thread::spawn(move || {
        let c = ch_addr as *mut CuneChan;
        worker(c);
        cune_chan_release(c);
        cune_heap_shutdown();
    });
    Box::into_raw(Box::new(CuneTask { handle: Some(handle) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_spawn_chan2(
    worker: extern "C" fn(*mut CuneChan, *mut CuneChan),
    ch1: *mut CuneChan,
    ch2: *mut CuneChan,
) -> *mut CuneTask {
    let c1_addr = cune_chan_clone(ch1) as usize;
    let c2_addr = cune_chan_clone(ch2) as usize;
    let handle = thread::spawn(move || {
        let c1 = c1_addr as *mut CuneChan;
        let c2 = c2_addr as *mut CuneChan;
        worker(c1, c2);
        cune_chan_release(c2);
        cune_chan_release(c1);
        cune_heap_shutdown();
    });
    Box::into_raw(Box::new(CuneTask { handle: Some(handle) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_join(task: *mut CuneTask) {
    if task.is_null() {
        return;
    }
    let mut t = unsafe { Box::from_raw(task) };
    if let Some(h) = t.handle.take() {
        let _ = h.join();
    }
}

pub(crate) fn par_workers(len: usize) -> usize {
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(len.max(1))
        .min(16)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_par_map_raw(
    a: *mut CuneArr,
    out_elem_size: usize,
    cv: *mut c_void,
    tramp: extern "C" fn(*mut c_void, *const u8, *mut u8),
) -> *mut CuneArr {
    if a.is_null() {
        return cune_arr_new(out_elem_size);
    }
    let (len, in_elem_size, in_data) = unsafe {
        let arr = &*a;
        let es = arr.elem_size();
        (arr.len, es, std::slice::from_raw_parts(arr.data, arr.len * es).to_vec())
    };
    if len == 0 {
        return cune_arr_new(out_elem_size);
    }
    let out_arr = cune_arr_new_cap(out_elem_size, len);
    let workers = par_workers(len);
    if len < 2 || workers <= 1 {
        let out_ptr = unsafe { (*out_arr).data };
        for i in 0..len {
            unsafe {
                tramp(
                    cv,
                    in_data.as_ptr().add(i * in_elem_size),
                    out_ptr.add(i * out_elem_size),
                );
            }
        }
    } else {
        let shared_in = Arc::new(in_data);
        let cv_addr = cv as usize;
        let chunk_len = len.div_ceil(workers);
        let mut handles = Vec::with_capacity(workers);
        for w in 0..workers {
            let start = w * chunk_len;
            if start >= len {
                break;
            }
            let end = (start + chunk_len).min(len);
            let data = Arc::clone(&shared_in);
            handles.push((start, thread::spawn(move || {
                let mut local = vec![0u8; (end - start) * out_elem_size];
                for j in 0..(end - start) {
                    let i = start + j;
                    unsafe {
                        tramp(
                            cv_addr as *mut c_void,
                            data.as_ptr().add(i * in_elem_size),
                            local.as_mut_ptr().add(j * out_elem_size),
                        );
                    }
                }
                cune_heap_shutdown();
                local
            })));
        }
        let out_ptr = unsafe { (*out_arr).data };
        for (start, h) in handles {
            let part = h.join().expect("parMap worker panicked");
            if !part.is_empty() {
                unsafe {
                    ptr::copy_nonoverlapping(part.as_ptr(), out_ptr.add(start * out_elem_size), part.len());
                }
            }
        }
    }
    unsafe {
        (*out_arr).len = len;
    }
    out_arr
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_par_map_str_out(
    a: *mut CuneArr,
    cv: *mut c_void,
    tramp: extern "C" fn(*mut c_void, *const u8) -> *const c_char,
) -> *mut CuneArr {
    let out_arr = cune_arr_new(std::mem::size_of::<*const c_char>());
    if a.is_null() {
        return out_arr;
    }
    let (len, in_elem_size, in_data) = unsafe {
        let arr = &*a;
        let es = arr.elem_size();
        (arr.len, es, std::slice::from_raw_parts(arr.data, arr.len * es).to_vec())
    };
    if len == 0 {
        return out_arr;
    }
    let workers = par_workers(len);
    let results: Vec<String> = if len < 2 || workers <= 1 {
        let mut local = Vec::with_capacity(len);
        for i in 0..len {
            let p = unsafe { tramp(cv, in_data.as_ptr().add(i * in_elem_size)) };
            local.push(unsafe { cstr_to_str(p).to_string() });
        }
        local
    } else {
        let shared_in = Arc::new(in_data);
        let cv_addr = cv as usize;
        let chunk_len = len.div_ceil(workers);
        let mut handles = Vec::with_capacity(workers);
        for w in 0..workers {
            let start = w * chunk_len;
            if start >= len {
                break;
            }
            let end = (start + chunk_len).min(len);
            let data = Arc::clone(&shared_in);
            handles.push(thread::spawn(move || {
                let mut local = Vec::with_capacity(end - start);
                for i in start..end {
                    let p = unsafe { tramp(cv_addr as *mut c_void, data.as_ptr().add(i * in_elem_size)) };
                    local.push(unsafe { cstr_to_str(p).to_string() });
                }
                cune_heap_shutdown();
                local
            }));
        }
        let mut all = Vec::with_capacity(len);
        for h in handles {
            let part = h.join().expect("parMap worker panicked");
            all.extend(part);
        }
        all
    };
    for s in results {
        let p = track_string(s);
        cune_arr_push_raw(out_arr, (&p as *const *const c_char).cast());
    }
    out_arr
}

// ── StringBuf & JSON/TOML/CSV runtime helpers ──────────────────────────────

pub struct CuneStrBuf {
    buf: String,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sb_new() -> *mut CuneStrBuf {
    Box::into_raw(Box::new(CuneStrBuf { buf: String::new() }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sb_push(sb: *mut CuneStrBuf, s: *const c_char) {
    unsafe { (*sb).buf.push_str(cstr_to_str(s)) };
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sb_push_json_str(sb: *mut CuneStrBuf, s: *const c_char) {
    let rs = unsafe { cstr_to_str(s) };
    let out = unsafe { &mut (*sb).buf };
    out.push('"');
    for ch in rs.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sb_push_csv_field(sb: *mut CuneStrBuf, s: *const c_char) {
    let rs = unsafe { cstr_to_str(s) };
    let out = unsafe { &mut (*sb).buf };
    if rs.contains(',') || rs.contains('"') || rs.contains('\n') || rs.contains('\r') {
        out.push('"');
        for ch in rs.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(rs);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sb_take(sb: *mut CuneStrBuf) -> *const c_char {
    let s = unsafe { Box::from_raw(sb) };
    track_string(s.buf)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_cycle_stack_has(stack: *const *mut c_void, len: i32, ptr_val: *mut c_void) -> bool {
    for i in 0..len.max(0) as usize {
        if unsafe { *stack.add(i) } == ptr_val {
            return true;
        }
    }
    false
}

