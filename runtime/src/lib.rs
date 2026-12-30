//! Pure-Rust micro-runtime (`libcune_rt.a`) for LLVM-compiled cune programs.
//! Zero C code. Exports a stable C ABI invoked from generated LLVM 21 IR.

pub mod serde_rt;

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

// ── Single-threaded fast path ──────────────────────────────────────────────
// Programs that never use `spawn`/`.parMap`/`Channel` mark themselves as
// single-threaded at startup; runtime state then lives in plain globals instead
// of thread-local storage (cheaper on every call). Multi-threaded programs keep
// using the thread-local paths below.
static SINGLE_THREADED: AtomicBool = AtomicBool::new(false);

/// Set to `1` iff the process is single-threaded and no GC sweep is active.
/// Codegen may check this flag to inline `FLAG_NO_GC` retain/release fast paths.
#[unsafe(no_mangle)]
pub static CUNE_GC_FAST_OK: AtomicU8 = AtomicU8::new(0);

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_single_threaded() {
    SINGLE_THREADED.store(true, Ordering::Relaxed);
    let _ = single_heap_cell();
    if !HEAP_SWEEPING.load(Ordering::Relaxed) {
        CUNE_GC_FAST_OK.store(1, Ordering::Relaxed);
    }
}

// ── Panic & Error ──────────────────────────────────────────────────────────

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CuneUnitRes {
    pub ok: bool,
    pub message: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CuneError {
    pub message: *const c_char,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_panic(msg: *const c_char) -> ! {
    let s = unsafe { cstr_to_str(msg) };
    eprintln!("panic: {s}");
    std::process::exit(101);
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_eprintln(msg: *const c_char) {
    let s = unsafe { cstr_to_str(msg) };
    eprintln!("{s}");
}

#[inline(always)]
unsafe fn cstr_ascii_finish<'a>(bytes: *const u8, len: usize, non_ascii: bool) -> (&'a str, bool) {
    let slice = unsafe { std::slice::from_raw_parts(bytes, len) };
    if !non_ascii {
        (unsafe { std::str::from_utf8_unchecked(slice) }, true)
    } else {
        (std::str::from_utf8(slice).unwrap_or(""), false)
    }
}

#[inline]
unsafe fn cstr_to_str_ascii<'a>(p: *const c_char) -> (&'a str, bool) {
    if p.is_null() {
        return ("", true);
    }
    // Single pass for length + ASCII check (SSE2 16 bytes/iteration on x86_64).
    let bytes = p as *const u8;
    let mut len = 0usize;
    let mut non_ascii = false;
    loop {
        let addr = (bytes as usize) + len;
        #[cfg(target_arch = "x86_64")]
        if (addr & 0xFFF) <= 0xFF0 {
            use core::arch::x86_64::*;
            let (zmask, hmask) = unsafe {
                let chunk = _mm_loadu_si128(bytes.add(len) as *const __m128i);
                let zero = _mm_setzero_si128();
                let eq = _mm_cmpeq_epi8(chunk, zero);
                (
                    _mm_movemask_epi8(eq) as u32 & 0xFFFF,
                    _mm_movemask_epi8(chunk) as u32 & 0xFFFF,
                )
            };
            if zmask != 0 {
                let off = zmask.trailing_zeros() as usize;
                let before = if off == 0 { 0 } else { (1u32 << off) - 1 };
                if (hmask & before) != 0 {
                    non_ascii = true;
                }
                return unsafe { cstr_ascii_finish(bytes, len + off, non_ascii) };
            }
            if hmask != 0 {
                non_ascii = true;
            }
            len += 16;
            continue;
        }
        let b = unsafe { *bytes.add(len) };
        if b == 0 {
            break;
        }
        if b >= 128 {
            non_ascii = true;
        }
        len += 1;
    }
    unsafe { cstr_ascii_finish(bytes, len, non_ascii) }
}

#[inline]
unsafe fn cstr_to_str<'a>(p: *const c_char) -> &'a str {
    unsafe { cstr_to_str_ascii(p).0 }
}

/// Copy `len` bytes with an inline fixed-width ladder for short spans, avoiding
/// libc `memcpy` call overhead in hot string paths.
#[inline(always)]
unsafe fn copy_bytes(dst: *mut u8, src: *const u8, len: usize) {
    if len <= 64 {
        let mut i = 0usize;
        while i + 16 <= len {
            unsafe {
                (dst.add(i) as *mut u128).write_unaligned(
                    (src.add(i) as *const u128).read_unaligned(),
                );
            }
            i += 16;
        }
        if len - i >= 8 {
            unsafe {
                (dst.add(i) as *mut u64)
                    .write_unaligned((src.add(i) as *const u64).read_unaligned());
            }
            i += 8;
        }
        if len - i >= 4 {
            unsafe {
                (dst.add(i) as *mut u32)
                    .write_unaligned((src.add(i) as *const u32).read_unaligned());
            }
            i += 4;
        }
        if len - i >= 2 {
            unsafe {
                (dst.add(i) as *mut u16)
                    .write_unaligned((src.add(i) as *const u16).read_unaligned());
            }
            i += 2;
        }
        if len > i {
            unsafe { *dst.add(i) = *src.add(i) };
        }
    } else {
        unsafe { ptr::copy_nonoverlapping(src, dst, len) };
    }
}

// ── Thread-local bump-arena string pool ────────────────────────────────────

const STR_ARENA_CHUNK: usize = 64 * 1024;
const STR_ARENA_MAX_SPARE: usize = 4;

struct StrArena {
    /// Fixed-capacity byte chunks. Never reallocated once handed out, so every
    /// returned `*const c_char` stays pinned until `reset` or `free_all`.
    chunks: Vec<Vec<u8>>,
    /// Retired `grow_buf` allocations that may still back live strings.
    /// Never rewound or reused by `reset`; freed only on `free_all`.
    pinned_chunks: Vec<Vec<u8>>,
    cur_chunk: usize,
    cur_off: usize,
    /// Conservative [lo, hi) address range of all arena chunks (O(1) membership test).
    lo: usize,
    hi: usize,
    /// Reusable `StrBuf` headers for string interpolation/builders.
    buf_spare: Vec<Box<StrBuf>>,
}

impl StrArena {
    const fn new() -> Self {
        Self {
            chunks: Vec::new(),
            pinned_chunks: Vec::new(),
            cur_chunk: 0,
            cur_off: 0,
            lo: usize::MAX,
            hi: 0,
            buf_spare: Vec::new(),
        }
    }

    #[inline]
    fn note_chunk(&mut self, start: usize, cap: usize) {
        if start < self.lo {
            self.lo = start;
        }
        if start + cap > self.hi {
            self.hi = start + cap;
        }
    }

    /// Fast path for byte slices that are known not to contain NUL (all strings
    /// coming from a C string, e.g. `lines`/`split`/`trim` operands).
    #[inline]
    fn alloc_bytes_no_nul(&mut self, src: &[u8]) -> *const c_char {
        if src.is_empty() {
            return ascii_char_ptr(0);
        }
        if src.len() == 1 && src[0] < 128 {
            return ascii_char_ptr(src[0]);
        }
        let need = src.len() + 1;
        // Allocate in 16-byte-aligned increments so `cune_str_buf_new` can alias the
        // chunk tail in place without any allocation for long string builders.
        let aligned_need = (need + 15) & !15;
        let (chunk_idx, off) = loop {
            if self.cur_chunk < self.chunks.len() {
                let cap = self.chunks[self.cur_chunk].capacity();
                if cap - self.cur_off >= aligned_need {
                    break (self.cur_chunk, self.cur_off);
                }
                self.cur_chunk += 1;
                self.cur_off = 0;
            } else {
                let alloc_cap = aligned_need.max(STR_ARENA_CHUNK);
                let c = Vec::with_capacity(alloc_cap);
                self.note_chunk(c.as_ptr() as usize, c.capacity());
                self.chunks.push(c);
                break (self.cur_chunk, 0);
            }
        };
        let chunk = &mut self.chunks[chunk_idx];
        unsafe {
            let dst = chunk.as_mut_ptr().add(off);
            if !src.is_empty() {
                copy_bytes(dst, src.as_ptr(), src.len());
            }
            *dst.add(src.len()) = 0;
            self.cur_off = off + need;
            dst as *const c_char
        }
    }

    /// Reserve `total` bytes (16-byte aligned) as one contiguous region and return
    /// a raw pointer to it. Used by `split` to place all fields in one bump.
    #[inline]
    fn alloc_region(&mut self, total: usize) -> *mut u8 {
        let aligned_need = (total.max(1) + 15) & !15;
        let (chunk_idx, off) = loop {
            if self.cur_chunk < self.chunks.len() {
                let cap = self.chunks[self.cur_chunk].capacity();
                if cap - self.cur_off >= aligned_need {
                    break (self.cur_chunk, self.cur_off);
                }
                self.cur_chunk += 1;
                self.cur_off = 0;
            } else {
                let alloc_cap = aligned_need.max(STR_ARENA_CHUNK);
                let c = Vec::with_capacity(alloc_cap);
                self.note_chunk(c.as_ptr() as usize, c.capacity());
                self.chunks.push(c);
                break (self.cur_chunk, 0);
            }
        };
        self.cur_off = off + aligned_need;
        unsafe { self.chunks[chunk_idx].as_mut_ptr().add(off) }
    }

    /// Append `b` to `a`, growing a string in place up to its reserved capacity
    /// (`old_cap`) or allocating a geometrically larger region. Returns
    /// `(new_ptr, new_capacity)`. Keeps repeated `s += ...` amortized O(n).
    #[inline]
    fn grow_str(
        &mut self,
        a: *const u8,
        a_len: usize,
        old_cap: usize,
        b: &[u8],
    ) -> (*const c_char, usize) {
        let need = a_len + b.len() + 1;
        if a_len > 0 && old_cap >= need {
            let dst = a as *mut u8;
            unsafe {
                if !b.is_empty() {
                    copy_bytes(dst.add(a_len), b.as_ptr(), b.len());
                }
                *dst.add(a_len + b.len()) = 0;
            }
            return (a as *const c_char, old_cap);
        }
        // If the string is still at the tail of the current arena chunk, extend it
        // there without reserving extra capacity (keeps memory tight for a single
        // growing string with no interleaved allocations).
        if a_len > 0 && self.cur_chunk < self.chunks.len() {
            let chunk = &mut self.chunks[self.cur_chunk];
            let base = chunk.as_mut_ptr();
            let a_end = a as usize + a_len + 1;
            let tail = base as usize + self.cur_off;
            if a_end == tail && self.cur_off + b.len() <= chunk.capacity() {
                let dst = a as *mut u8;
                unsafe {
                    if !b.is_empty() {
                        copy_bytes(dst.add(a_len), b.as_ptr(), b.len());
                    }
                    *dst.add(a_len + b.len()) = 0;
                }
                self.cur_off += b.len();
                return (a as *const c_char, a_len + b.len());
            }
        }
        let owned = a_len > 0 && self.owns_mut_ptr(a);
        let new_cap = if owned {
            need.next_power_of_two().max(16)
        } else {
            need
        };
        let dst = self.alloc_raw_exact(new_cap);
        unsafe {
            if a_len > 0 {
                ptr::copy_nonoverlapping(a, dst, a_len);
            }
            if !b.is_empty() {
                copy_bytes(dst.add(a_len), b.as_ptr(), b.len());
            }
            *dst.add(a_len + b.len()) = 0;
        }
        (dst as *const c_char, new_cap)
    }

    /// Reserve exactly `need` bytes (no 16-byte rounding) for small strings.
    #[inline]
    fn alloc_raw_exact(&mut self, need: usize) -> *mut u8 {
        let (chunk_idx, off) = loop {
            if self.cur_chunk < self.chunks.len() {
                let cap = self.chunks[self.cur_chunk].capacity();
                if cap - self.cur_off >= need {
                    break (self.cur_chunk, self.cur_off);
                }
                self.cur_chunk += 1;
                self.cur_off = 0;
            } else {
                let alloc_cap = need.max(STR_ARENA_CHUNK);
                let c = Vec::with_capacity(alloc_cap);
                self.note_chunk(c.as_ptr() as usize, c.capacity());
                self.chunks.push(c);
                break (self.cur_chunk, 0);
            }
        };
        self.cur_off = off + need;
        unsafe { self.chunks[chunk_idx].as_mut_ptr().add(off) }
    }

    /// Whether `p` points into a chunk owned by this arena (and is therefore
    /// writable and private to the current thread's arena).
    #[inline]
    fn owns_mut_ptr(&self, p: *const u8) -> bool {
        let addr = p as usize;
        if addr == 0 {
            return false;
        }
        for chunk in self.chunks.iter().rev() {
            let base = chunk.as_ptr() as usize;
            if addr >= base && addr < base + chunk.capacity() {
                return true;
            }
        }
        false
    }

    fn alloc_bytes(&mut self, src: &[u8]) -> *const c_char {
        if !src.contains(&0) {
            return self.alloc_bytes_no_nul(src);
        }
        let need = src.len() + 1;
        let aligned_need = (need + 15) & !15;
        let (chunk_idx, off) = loop {
            if self.cur_chunk < self.chunks.len() {
                let cap = self.chunks[self.cur_chunk].capacity();
                if cap - self.cur_off >= aligned_need {
                    break (self.cur_chunk, self.cur_off);
                }
                self.cur_chunk += 1;
                self.cur_off = 0;
            } else {
                let alloc_cap = aligned_need.max(STR_ARENA_CHUNK);
                let c = Vec::with_capacity(alloc_cap);
                self.note_chunk(c.as_ptr() as usize, c.capacity());
                self.chunks.push(c);
                break (self.cur_chunk, 0);
            }
        };
        let chunk = &mut self.chunks[chunk_idx];
        unsafe {
            let dst = chunk.as_mut_ptr().add(off);
            let mut w = 0usize;
            for &b in src {
                if b != 0 {
                    *dst.add(w) = b;
                    w += 1;
                }
            }
            *dst.add(w) = 0;
            self.cur_off = off + w + 1;
            dst as *const c_char
        }
    }

    /// Reserve `bytes` (rounded to 16-byte alignment) at the arena tail and return
    /// `(chunk_idx, off, raw_ptr)` for in-place writing by `cune_str_buf_*`.
    #[inline]
    fn alloc_tail_raw(&mut self, bytes: usize) -> (usize, usize, *mut u8) {
        let aligned = (bytes + 1 + 15) & !15;
        let (chunk_idx, off) = loop {
            if self.cur_chunk < self.chunks.len() {
                let cap = self.chunks[self.cur_chunk].capacity();
                if cap - self.cur_off >= aligned {
                    break (self.cur_chunk, self.cur_off);
                }
                self.cur_chunk += 1;
                self.cur_off = 0;
            } else {
                let alloc_cap = aligned.max(STR_ARENA_CHUNK);
                let c = Vec::with_capacity(alloc_cap);
                self.note_chunk(c.as_ptr() as usize, c.capacity());
                self.chunks.push(c);
                break (self.cur_chunk, 0);
            }
        };
        self.cur_off = off + aligned;
        (chunk_idx, off, unsafe { self.chunks[chunk_idx].as_mut_ptr().add(off) })
    }

    /// Try to extend the most recent chunk tail in place; returns `None` if insufficient space.
    #[allow(dead_code)]
    #[inline]
    fn try_grow_tail(&mut self, off: usize, new_len: usize) -> Option<*mut u8> {
        if self.cur_chunk >= self.chunks.len() {
            return None;
        }
        let cap = self.chunks[self.cur_chunk].capacity();
        let new_used = off + new_len;
        if new_used <= cap && self.cur_off == off {
            self.cur_off = new_used;
            unsafe { return Some(self.chunks[self.cur_chunk].as_mut_ptr().add(off)); }
        }
        None
    }

    #[inline]
    fn mark(&self) -> usize {
        #[cfg(target_pointer_width = "64")]
        {
            if self.cur_off <= 0xFFFF_FFFF {
                (self.cur_chunk << 32) | self.cur_off
            } else {
                usize::MAX
            }
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            usize::MAX
        }
    }

    #[inline]
    fn reset(&mut self, mark: usize) -> bool {
        if mark == usize::MAX {
            return false;
        }
        let mc = mark >> 32;
        let mo = mark & 0xFFFF_FFFF;
        if mc < self.cur_chunk || (mc == self.cur_chunk && mo < self.cur_off) {
            self.cur_chunk = mc;
            self.cur_off = mo;
            if self.chunks.len() > mc + 1 + STR_ARENA_MAX_SPARE {
                self.chunks.truncate(mc + 1 + STR_ARENA_MAX_SPARE);
            }
            return true;
        }
        false
    }

    fn used_bytes(&self) -> usize {
        if self.chunks.is_empty() {
            return 0;
        }
        let mut total = self.cur_off;
        for c in self.chunks.iter().take(self.cur_chunk) {
            total += c.capacity();
        }
        total
    }

    fn free_all(&mut self) {
        self.chunks.clear();
        self.pinned_chunks.clear();
        self.cur_chunk = 0;
        self.cur_off = 0;
        self.lo = usize::MAX;
        self.hi = 0;
    }

    #[inline(always)]
    fn contains_addr(&self, addr: usize) -> bool {
        addr >= self.lo && addr < self.hi
    }
}

const STR_CACHE_SLOTS: usize = 256;

struct StrState {
    arena: RefCell<StrArena>,
    /// Direct-mapped cache of `(ptr, meta)`; `meta` packs
    /// `(generation << 32) | (byte_len << 1) | is_ascii`.
    last_info: [std::cell::Cell<(usize, u64)>; STR_CACHE_SLOTS],
    arena_mask: [std::cell::Cell<u64>; STR_CACHE_SLOTS / 64],
    /// Lengths of binary strings from `fs.readRaw` (which may contain NUL bytes and
    /// therefore cannot be rescanned with C-string semantics after a cache eviction).
    raw_lens: std::cell::RefCell<Vec<(usize, usize)>>,
    cache_gen: std::cell::Cell<u32>,
    last_owned_epoch: std::cell::Cell<u32>,
    /// Last string produced by in-place concatenation (`cune_str_cat_unique`).
    grow_ptr: std::cell::Cell<usize>,
    grow_len: std::cell::Cell<usize>,
    grow_cap: std::cell::Cell<usize>,
    /// Dedicated `realloc`-backed buffer for the active growing string once it
    /// leaves the arena tail, avoiding dead power-of-two chunks pinned in the arena.
    grow_buf: RefCell<Option<Vec<u8>>>,
}

#[inline]
fn str_cache_slot(addr: usize) -> usize {
    (addr.wrapping_mul(0x9E37_79B1) >> 24) & (STR_CACHE_SLOTS - 1)
}

impl StrState {
    const fn new() -> Self {
        StrState {
            arena: RefCell::new(StrArena::new()),
            last_info: [const { std::cell::Cell::new((0, 0)) }; STR_CACHE_SLOTS],
            arena_mask: [const { std::cell::Cell::new(0) }; STR_CACHE_SLOTS / 64],
            raw_lens: std::cell::RefCell::new(Vec::new()),
            cache_gen: std::cell::Cell::new(1),
            last_owned_epoch: std::cell::Cell::new(1),
            grow_ptr: std::cell::Cell::new(0),
            grow_len: std::cell::Cell::new(0),
            grow_cap: std::cell::Cell::new(0),
            grow_buf: RefCell::new(None),
        }
    }

    #[inline]
    fn cache_get(&self, addr: usize) -> Option<(usize, bool)> {
        if addr == 0 {
            return None;
        }
        if !SINGLE_THREADED.load(Ordering::Relaxed) {
            let ep = OWNED_STR_EPOCH.load(Ordering::Acquire);
            if ep != self.last_owned_epoch.get() {
                self.last_owned_epoch.set(ep);
                self.clear_str_cache();
                return None;
            }
        }
        let (cp, meta) = self.last_info[str_cache_slot(addr)].get();
        if cp != addr || (meta >> 32) as u32 != self.cache_gen.get() {
            return None;
        }
        Some((((meta >> 1) & 0x7FFF_FFFF) as usize, (meta & 1) != 0))
    }

    #[inline(always)]
    fn cache_set(&self, addr: usize, len: usize, ascii: bool) {
        if addr == 0 {
            return;
        }
        let meta = ((self.cache_gen.get() as u64) << 32)
            | (((len as u64) & 0x7FFF_FFFF) << 1)
            | (ascii as u64);
        let slot = str_cache_slot(addr);
        self.last_info[slot].set((addr, meta));
        let wi = slot >> 6;
        let bit = 1u64 << (slot & 63);
        let in_arena = with_arena_ref(|a| a.contains_addr(addr));
        if in_arena {
            self.arena_mask[wi].set(self.arena_mask[wi].get() | bit);
        } else {
            self.arena_mask[wi].set(self.arena_mask[wi].get() & !bit);
        }
    }

    #[inline(always)]
    fn cache_set_arena(&self, addr: usize, len: usize, ascii: bool) {
        if addr == 0 {
            return;
        }
        if len >= 0x8000_0000 {
            self.register_raw(addr, len);
            return;
        }
        let meta = ((self.cache_gen.get() as u64) << 32)
            | ((len as u64) << 1)
            | (ascii as u64);
        let slot = str_cache_slot(addr);
        self.last_info[slot].set((addr, meta));
        let wi = slot >> 6;
        let bit = 1u64 << (slot & 63);
        self.arena_mask[wi].set(self.arena_mask[wi].get() | bit);
    }

    /// O(1) invalidation of the whole cache: bump the generation.
    #[inline]
    fn clear_str_cache(&self) {
        let g = self.cache_gen.get().wrapping_add(1);
        if g == 0 {
            for slot in &self.last_info {
                slot.set((0, 0));
            }
            self.cache_gen.set(1);
        } else {
            self.cache_gen.set(g);
        }
    }

    #[inline]
    fn register_raw(&self, addr: usize, len: usize) {
        let mut v = self.raw_lens.borrow_mut();
        for e in v.iter_mut() {
            if e.0 == addr {
                e.1 = len;
                return;
            }
        }
        v.push((addr, len));
    }

    #[inline]
    fn raw_len_get(&self, addr: usize) -> Option<usize> {
        for &(p, l) in self.raw_lens.borrow().iter() {
            if p == addr {
                return Some(l);
            }
        }
        None
    }

    #[inline]
    fn invalidate_str_cache(&self, addr: usize) {
        if addr != 0 {
            let slot = &self.last_info[str_cache_slot(addr)];
            if slot.get().0 == addr {
                slot.set((0, 0));
            }
        }
    }

    /// Drop cache entries pointing into the string arena (about to be rewound),
    /// keeping entries for static string literals and the grow buffer.
    #[inline]
    fn invalidate_arena_cache(&self) {
        for wi in 0..self.arena_mask.len() {
            let mut bits = self.arena_mask[wi].replace(0);
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                self.last_info[wi * 64 + bit].set((0, 0));
            }
        }
        self.raw_lens.borrow_mut().clear();
    }
}

thread_local! {
    static STR_STATE: StrState = const { StrState::new() };
    static ARGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

struct SyncStrState(StrState);
unsafe impl Send for SyncStrState {}
unsafe impl Sync for SyncStrState {}
static SINGLE_STR_STATE: SyncStrState = SyncStrState(StrState::new());

#[inline(always)]
fn with_str_state<R>(f: impl FnOnce(&StrState) -> R) -> R {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        return f(&SINGLE_STR_STATE.0);
    }
    STR_STATE.with(f)
}

#[inline]
fn with_arena<R>(f: impl FnOnce(&mut StrArena) -> R) -> R {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        return f(unsafe { &mut *SINGLE_STR_STATE.0.arena.as_ptr() });
    }
    with_str_state(|st| f(&mut st.arena.borrow_mut()))
}

#[inline]
fn with_arena_ref<R>(f: impl FnOnce(&StrArena) -> R) -> R {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        return f(unsafe { &*SINGLE_STR_STATE.0.arena.as_ptr() });
    }
    with_str_state(|st| f(&st.arena.borrow()))
}

#[inline(always)]
fn with_str_arena<R>(f: impl FnOnce(&StrState, &mut StrArena) -> R) -> R {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        let st = &SINGLE_STR_STATE.0;
        return f(st, unsafe { &mut *st.arena.as_ptr() });
    }
    STR_STATE.with(|st| f(st, &mut st.arena.borrow_mut()))
}

#[cold]
#[inline(never)]
fn cstr_to_str_cache_miss(st: &StrState, addr: usize, ptr: *const c_char) -> (&'static str, bool) {
    let (s, ascii) = unsafe { cstr_to_str_ascii(ptr) };
    st.cache_set(addr, s.len(), ascii);
    (s, ascii)
}

#[inline]
unsafe fn cstr_info_in(st: &StrState, ptr: *const c_char) -> (usize, bool) {
    if ptr.is_null() {
        return (0, true);
    }
    let addr = ptr as usize;
    if let Some(info) = st.cache_get(addr) {
        return info;
    }
    let (s, ascii) = cstr_to_str_cache_miss(st, addr, ptr);
    (s.len(), ascii)
}

#[inline]
unsafe fn cstr_to_str_cached(ptr: *const c_char) -> (&'static str, bool) {
    if ptr.is_null() {
        return ("", true);
    }
    let addr = ptr as usize;
    with_str_state(|st| {
        if let Some((clen, cascii)) = st.cache_get(addr) {
            let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, clen) };
            return (unsafe { std::str::from_utf8_unchecked(bytes) }, cascii);
        }
        cstr_to_str_cache_miss(st, addr, ptr)
    })
}

#[cold]
#[inline(never)]
fn str_char_code_slow(st: &StrState, ptr: *const c_char, idx: i64) -> u32 {
    let (byte_len, ascii) = unsafe { cstr_info_in(st, ptr) };
    if ascii {
        let n = byte_len as i64;
        let real = if idx < 0 { n + idx } else { idx };
        if real < 0 || real >= n {
            cune_panic(c"string index out of bounds".as_ptr());
        }
        return unsafe { *(ptr as *const u8).offset(real as isize) } as u32;
    }
    let rs = unsafe { cstr_to_str_cached(ptr) }.0;
    let n = rs.chars().count() as i64;
    let real = if idx < 0 { n + idx } else { idx };
    if real < 0 || real >= n {
        cune_panic(c"string index out of bounds".as_ptr());
    }
    rs.chars().nth(real as usize).unwrap() as u32
}

#[inline(always)]
fn str_char_code_in(st: &StrState, ptr: *const c_char, idx: i64) -> u32 {
    if !ptr.is_null() {
        let addr = ptr as usize;
        if let Some((clen, cascii)) = st.cache_get(addr) {
            if cascii {
                let n = clen as i64;
                let real = if idx < 0 { n + idx } else { idx };
                if real >= 0 && real < n {
                    return unsafe { *(ptr as *const u8).offset(real as isize) } as u32;
                }
                cune_panic(c"string index out of bounds".as_ptr());
            }
        }
    }
    str_char_code_slow(st, ptr, idx)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_char_eq(
    a: *const c_char,
    ia: i64,
    b: *const c_char,
    ib: i64,
) -> bool {
    with_str_state(|st| {
        let ca = str_char_code_in(st, a, ia);
        let cb = str_char_code_in(st, b, ib);
        ca == cb
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_char_eq_lit(s: *const c_char, idx: i64, code: u32) -> bool {
    with_str_state(|st| str_char_code_in(st, s, idx) == code)
}

#[inline]
fn track_string(s: String) -> *const c_char {
    track_bytes(s.as_bytes())
}

#[inline]
fn track_bytes(src: &[u8]) -> *const c_char {
    with_arena(|arena| arena.alloc_bytes(src))
}

/// For byte slices known to come from a C string (never contain NUL).
#[inline]
pub(crate) fn track_cstr_bytes(src: &[u8]) -> *const c_char {
    with_arena(|arena| arena.alloc_bytes_no_nul(src))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_pool_free_all() {
    with_str_state(|st| {
        st.clear_str_cache();
        for w in &st.arena_mask {
            w.set(0);
        }
        st.raw_lens.borrow_mut().clear();
        st.grow_ptr.set(0);
        st.grow_len.set(0);
        st.grow_cap.set(0);
        *st.grow_buf.borrow_mut() = None;
        st.arena.borrow_mut().free_all();
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_pool_mark() -> usize {
    with_arena_ref(|arena| arena.mark())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_assert(cond: bool, msg: *const c_char) {
    if !cond {
        let s = unsafe { cstr_to_str(msg) };
        let full = if s.is_empty() { "assertion failed" } else { s };
        eprintln!("panic: {full}");
        std::process::exit(101);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_pool_len() -> usize {
    with_arena_ref(|arena| arena.used_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_pool_reset(mark: usize) {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        let st = &SINGLE_STR_STATE.0;
        let arena = unsafe { &mut *st.arena.as_ptr() };
        let rewound = arena.reset(mark);
        if rewound {
            st.invalidate_arena_cache();
            let gp = st.grow_ptr.get();
            if gp != 0 {
                let in_grow_buf = st
                    .grow_buf
                    .borrow()
                    .as_ref()
                    .is_some_and(|v| gp == v.as_ptr() as usize);
                if !in_grow_buf {
                    st.grow_ptr.set(0);
                    st.grow_len.set(0);
                    st.grow_cap.set(0);
                }
            }
        }
        return;
    }
    with_str_state(|st| {
        let rewound = st.arena.borrow_mut().reset(mark);
        if rewound {
            st.invalidate_arena_cache();
            // Do not clear `grow_buf` itself here — it may back a string created
            // before `mark`. Only invalidate the fast-path cache if it pointed
            // into the rewound arena (not into `grow_buf`).
            let gp = st.grow_ptr.get();
            if gp != 0 {
                let in_grow_buf = st
                    .grow_buf
                    .borrow()
                    .as_ref()
                    .is_some_and(|v| gp == v.as_ptr() as usize);
                if !in_grow_buf {
                    st.grow_ptr.set(0);
                    st.grow_len.set(0);
                    st.grow_cap.set(0);
                }
            }
        }
    });
}

#[repr(C)]
pub struct StrBuf {
    ptr: *mut u8,
    cap: usize,      // bytes available before NUL (excluding NUL)
    len: usize,      // bytes written so far
    overflow: Vec<u8>,
    using_overflow: bool,
    chunk_idx: usize,
    chunk_off: usize,
    reserved_len: usize,
}

impl StrBuf {
    #[cold]
    #[inline(never)]
    fn push_bytes_slow(&mut self, src: &[u8]) {
        let extra = src.len();
        if !self.using_overflow {
            let new_cap = (self.cap * 2).max(self.len + extra + 32);
            let mut v = Vec::with_capacity(new_cap);
            unsafe {
                v.extend_from_slice(std::slice::from_raw_parts(self.ptr, self.len));
            }
            self.overflow = v;
            self.using_overflow = true;
        } else if self.overflow.len() + extra + 1 > self.overflow.capacity() {
            self.overflow.reserve(extra + 32);
        }
        self.overflow.extend_from_slice(src);
        self.len += extra;
    }

    #[inline(always)]
    fn push_bytes(&mut self, src: &[u8]) {
        let n = src.len();
        if !self.using_overflow && self.len + n < self.cap {
            unsafe {
                if n != 0 {
                    copy_bytes(self.ptr.add(self.len), src.as_ptr(), n);
                }
            }
            self.len += n;
            return;
        }
        self.push_bytes_slow(src);
    }

    /// Append the decimal representation of `v` directly into the buffer.
    #[inline]
    fn push_i64_fast(&mut self, v: i64, tmp: &mut [u8; 24]) {
        if !self.using_overflow && self.len + 24 <= self.cap {
            let dst = unsafe { self.ptr.add(self.len) };
            if v >= 0 {
                let u = v as usize;
                if u < 10 {
                    unsafe { *dst = b'0' + u as u8; }
                    self.len += 1;
                    return;
                }
                if u < 100 {
                    let d = u * 2;
                    unsafe {
                        (dst as *mut u16).write_unaligned(
                            (DIGIT_PAIRS.as_ptr().add(d) as *const u16).read_unaligned()
                        );
                    }
                    self.len += 2;
                    return;
                }
                if u < 10_000 {
                    let hi = u / 100;
                    let lo = u % 100;
                    if hi < 10 {
                        unsafe {
                            *dst = b'0' + hi as u8;
                            (dst.add(1) as *mut u16).write_unaligned(
                                (DIGIT_PAIRS.as_ptr().add(lo * 2) as *const u16).read_unaligned()
                            );
                        }
                        self.len += 3;
                        return;
                    }
                    unsafe {
                        (dst as *mut u16).write_unaligned(
                            (DIGIT_PAIRS.as_ptr().add(hi * 2) as *const u16).read_unaligned()
                        );
                        (dst.add(2) as *mut u16).write_unaligned(
                            (DIGIT_PAIRS.as_ptr().add(lo * 2) as *const u16).read_unaligned()
                        );
                    }
                    self.len += 4;
                    return;
                }
                if u < 1_000_000 {
                    let hi = u / 10_000;
                    let rem = u % 10_000;
                    let mid = rem / 100;
                    let lo = rem % 100;
                    if hi < 10 {
                        unsafe {
                            *dst = b'0' + hi as u8;
                            (dst.add(1) as *mut u16).write_unaligned(
                                (DIGIT_PAIRS.as_ptr().add(mid * 2) as *const u16).read_unaligned()
                            );
                            (dst.add(3) as *mut u16).write_unaligned(
                                (DIGIT_PAIRS.as_ptr().add(lo * 2) as *const u16).read_unaligned()
                            );
                        }
                        self.len += 5;
                        return;
                    }
                    unsafe {
                        (dst as *mut u16).write_unaligned(
                            (DIGIT_PAIRS.as_ptr().add(hi * 2) as *const u16).read_unaligned()
                        );
                        (dst.add(2) as *mut u16).write_unaligned(
                            (DIGIT_PAIRS.as_ptr().add(mid * 2) as *const u16).read_unaligned()
                        );
                        (dst.add(4) as *mut u16).write_unaligned(
                            (DIGIT_PAIRS.as_ptr().add(lo * 2) as *const u16).read_unaligned()
                        );
                    }
                    self.len += 6;
                    return;
                }
            }
        }
        let neg = v < 0;
        let mut u: u64 = if neg { v.unsigned_abs() } else { v as u64 };
        let mut i = 24usize;
        while u >= 100 {
            let d = (u % 100) as usize;
            u /= 100;
            i -= 2;
            tmp[i] = DIGIT_PAIRS[d * 2];
            tmp[i + 1] = DIGIT_PAIRS[d * 2 + 1];
        }
        if u >= 10 {
            let d = (u * 2) as usize;
            i -= 2;
            tmp[i] = DIGIT_PAIRS[d];
            tmp[i + 1] = DIGIT_PAIRS[d + 1];
        } else {
            i -= 1;
            tmp[i] = b'0' + u as u8;
        }
        if neg {
            i -= 1;
            tmp[i] = b'-';
        }
        let n = 24 - i;
        if !self.using_overflow && self.len + n < self.cap {
            unsafe {
                copy_bytes(self.ptr.add(self.len), tmp.as_ptr().add(i), n);
            }
            self.len += n;
            return;
        }
        self.push_bytes(&tmp[i..]);
    }
}

static DIGIT_PAIRS: [u8; 200] = {
    let mut t = [0u8; 200];
    let mut i = 0;
    while i < 100 {
        t[i * 2] = b'0' + (i / 10) as u8;
        t[i * 2 + 1] = b'0' + (i % 10) as u8;
        i += 1;
    }
    t
};

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_buf_new(cap: usize) -> *mut StrBuf {
    let want = cap.max(48);
    let aligned = (want + 1 + 15) & !15;
    let (chunk_idx, off, raw_ptr, mut b) = with_arena(|arena| {
        let (ci, of, ptr) = arena.alloc_tail_raw(want);
        let b = arena.buf_spare.pop().unwrap_or_else(|| Box::new(StrBuf {
            ptr: ptr::null_mut(),
            cap: 0,
            len: 0,
            overflow: Vec::new(),
            using_overflow: false,
            chunk_idx: 0,
            chunk_off: 0,
            reserved_len: 0,
        }));
        (ci, of, ptr, b)
    });
    // Ensure NUL terminator even on the empty string path.
    unsafe { *raw_ptr = 0; }
    b.ptr = raw_ptr;
    b.cap = aligned.saturating_sub(1);
    b.len = 0;
    b.overflow = Vec::new();
    b.using_overflow = false;
    b.chunk_idx = chunk_idx;
    b.chunk_off = off;
    b.reserved_len = aligned;
    Box::into_raw(b)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_buf_push_cstr(buf: *mut StrBuf, s: *const c_char) {
    if buf.is_null() || s.is_null() {
        return;
    }
    unsafe {
        let p = s as *const u8;
        let b0 = *p;
        if b0 == 0 {
            return;
        }
        if *p.add(1) == 0 {
            (*buf).push_bytes(&[b0]);
            return;
        }
        let mut n = 1usize;
        while n < 24 {
            if *p.add(n) == 0 {
                (*buf).push_bytes(std::slice::from_raw_parts(p, n));
                return;
            }
            n += 1;
        }
        let bytes = CStr::from_ptr(s).to_bytes();
        (*buf).push_bytes(bytes);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_buf_push_bytes(buf: *mut StrBuf, s: *const u8, n: i64) {
    if buf.is_null() || s.is_null() || n <= 0 {
        return;
    }
    unsafe {
        (*buf).push_bytes(std::slice::from_raw_parts(s, n as usize));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_buf_push_i64(buf: *mut StrBuf, v: i64) {
    if buf.is_null() {
        return;
    }
    let mut tmp = [0u8; 24];
    unsafe { (*buf).push_i64_fast(v, &mut tmp) };
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_buf_push_f64(buf: *mut StrBuf, v: f64) {
    if buf.is_null() {
        return;
    }
    use std::fmt::Write;
    let mut s = String::with_capacity(24);
    let _ = write!(&mut s, "{v}");
    unsafe { (*buf).push_bytes(s.as_bytes()) };
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_buf_push_bool(buf: *mut StrBuf, v: bool) {
    if buf.is_null() {
        return;
    }
    unsafe {
        (*buf).push_bytes(if v { b"true" } else { b"false" });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_buf_finish(buf: *mut StrBuf) -> *const c_char {
    if buf.is_null() {
        return c"".as_ptr();
    }
    let mut b = unsafe { Box::from_raw(buf) };
    let out = if b.using_overflow {
        let slice = &b.overflow[..b.len];
        let len_out = b.len;
        if len_out >= 2 && !slice.contains(&0) {
            let ascii = slice.is_ascii();
            with_str_arena(|st, arena| {
                let p = arena.alloc_bytes_no_nul(slice);
                st.cache_set_arena(p as usize, len_out, ascii);
                p
            })
        } else {
            track_bytes(slice)
        }
    } else {
        unsafe {
            *b.ptr.add(b.len) = 0;
        }
        // Reclaim unused tail in the arena chunk if we are still at the top,
        // and return the StrBuf header to the spare pool in one lock/borrow.
        let used_aligned = (b.len + 1 + 15) & !15;
        let actual_end = b.chunk_off + used_aligned;
        let expected_end = b.chunk_off + b.reserved_len;
        let ptr_out = b.ptr as *const c_char;
        let len_out = b.len;
        let ascii = unsafe { std::slice::from_raw_parts(b.ptr, len_out) }.is_ascii();
        b.ptr = ptr::null_mut();
        b.overflow = Vec::new();
        b.using_overflow = false;
        with_str_arena(|st, arena| {
            st.cache_set_arena(ptr_out as usize, len_out, ascii);
            if arena.cur_chunk == b.chunk_idx && arena.cur_off == expected_end {
                arena.cur_off = actual_end;
            }
            if arena.buf_spare.len() < 8 {
                arena.buf_spare.push(b);
            }
        });
        return ptr_out;
    };
    b.ptr = ptr::null_mut();
    b.overflow = Vec::new();
    b.using_overflow = false;
    with_arena(|arena| {
        if arena.buf_spare.len() < 8 {
            arena.buf_spare.push(b);
        }
    });
    out
}

// ── Strings & formatting ───────────────────────────────────────────────────

#[unsafe(no_mangle)]
pub extern "C" fn cune_fmt_int(v: i64) -> *const c_char {
    track_string(v.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fmt_float(v: f64) -> *const c_char {
    // Match concise printf `%g` style for round-trip tests (e.g. `3.5`, `42`).
    let s = format!("{v}");
    track_string(s)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_float_to_fixed(v: f64, prec: i64) -> *const c_char {
    let p = prec.clamp(0, 20) as usize;
    track_string(format!("{v:.p$}"))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fmt_bool(v: bool) -> *const c_char {
    track_string(if v { "true" } else { "false" }.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fmt_str(s: *const c_char) -> *const c_char {
    let rs = unsafe { cstr_to_str(s) };
    track_string(rs.to_string())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fmt_str_debug(s: *const c_char) -> *const c_char {
    let rs = unsafe { cstr_to_str(s) };
    track_string(format!("\"{rs}\""))
}

#[inline]
fn cstr_len_fast(p: *const c_char) -> usize {
    if p.is_null() {
        return 0;
    }
    let start = std::ptr::addr_of!(ASCII_CHARS) as usize;
    let addr = p as usize;
    let off = addr.wrapping_sub(start);
    if off < 128 * 2 && (off & 1) == 0 {
        return if off == 0 { 0 } else { 1 };
    }
    unsafe { strlen(p) }
}

#[inline(always)]
fn cat_unique_slices(a: *const c_char, b1: &[u8], b2: &[u8]) -> *const c_char {
    let a_ptr = a as *const u8;
    let a_key = a as usize;
    let total_b = b1.len() + b2.len();
    with_str_state(|st| {
        if a_key != 0 && st.grow_ptr.get() == a_key {
            let a_len = st.grow_len.get();
            let old_cap = st.grow_cap.get();
            if a_len > 0 && old_cap >= a_len + total_b + 1 {
                let dst = a_ptr as *mut u8;
                unsafe {
                    if !b1.is_empty() {
                        copy_bytes(dst.add(a_len), b1.as_ptr(), b1.len());
                    }
                    if !b2.is_empty() {
                        copy_bytes(dst.add(a_len + b1.len()), b2.as_ptr(), b2.len());
                    }
                    *dst.add(a_len + total_b) = 0;
                }
                st.grow_len.set(a_len + total_b);
                st.invalidate_str_cache(a_key);
                return a;
            }
        }
        st.invalidate_str_cache(a_key);
        let is_active_grow = a_key != 0 && st.grow_ptr.get() == a_key;
        let (a_len, old_cap) = if is_active_grow {
            (st.grow_len.get(), st.grow_cap.get())
        } else {
            (cstr_len_fast(a), 0)
        };
        let need = a_len + total_b + 1;
        // Fast realloc path: if this active growing string already lives in
        // `grow_buf`, grow it in place with `Vec::reserve` so glibc can `mremap`
        // or free the old allocation immediately instead of pinning dead chunks.
        if is_active_grow {
            let mut gb_opt = st.grow_buf.borrow_mut();
            if let Some(ref mut v) = *gb_opt {
                if v.as_ptr() as usize == a_key {
                    let target_cap = (need + need / 2).max(64).max(need);
                    unsafe { v.set_len(a_len + 1) };
                    if target_cap > v.capacity() {
                        v.reserve_exact(target_cap - (a_len + 1));
                    }
                    unsafe {
                        let dst = v.as_mut_ptr();
                        if !b1.is_empty() {
                            copy_bytes(dst.add(a_len), b1.as_ptr(), b1.len());
                        }
                        if !b2.is_empty() {
                            copy_bytes(dst.add(a_len + b1.len()), b2.as_ptr(), b2.len());
                        }
                        *dst.add(a_len + total_b) = 0;
                        v.set_len(need);
                        let res = dst as *const c_char;
                        let cap = v.capacity();
                        st.grow_ptr.set(res as usize);
                        st.grow_len.set(a_len + total_b);
                        st.grow_cap.set(cap);
                        return res;
                    }
                }
            }
        }
        // Check arena tail extension first (zero extra reserve for a single
        // growing string with no interleaved allocations).
        let (res, new_cap) = {
            let mut arena = st.arena.borrow_mut();
            let cc = arena.cur_chunk;
            let co = arena.cur_off;
            if a_len > 0 && cc < arena.chunks.len() {
                let chunk = &mut arena.chunks[cc];
                let base = chunk.as_mut_ptr();
                let a_end = a_key + a_len + 1;
                let tail = base as usize + co;
                if a_end == tail && co + total_b <= chunk.capacity() {
                    let dst = a_ptr as *mut u8;
                    unsafe {
                        if !b1.is_empty() {
                            copy_bytes(dst.add(a_len), b1.as_ptr(), b1.len());
                        }
                        if !b2.is_empty() {
                            copy_bytes(dst.add(a_len + b1.len()), b2.as_ptr(), b2.len());
                        }
                        *dst.add(a_len + total_b) = 0;
                    }
                    arena.cur_off = co + total_b;
                    st.grow_ptr.set(a_key);
                    st.grow_len.set(a_len + total_b);
                    st.grow_cap.set(a_len + total_b);
                    return a;
                }
            }
            // If this string is already owned (being grown with interleaved
            // allocations) and exceeds a chunk boundary, promote it to `grow_buf`
            // (pinning any previous `grow_buf` into `arena.pinned_chunks` so it stays valid).
            let owned = a_len > 0 && arena.owns_mut_ptr(a_ptr);
            if owned && need >= 4096 {
                let target_cap = (need + need / 2).max(1024);
                let mut v = Vec::with_capacity(target_cap);
                unsafe {
                    let dst = v.as_mut_ptr();
                    ptr::copy_nonoverlapping(a_ptr, dst, a_len);
                    if !b1.is_empty() {
                        copy_bytes(dst.add(a_len), b1.as_ptr(), b1.len());
                    }
                    if !b2.is_empty() {
                        copy_bytes(dst.add(a_len + b1.len()), b2.as_ptr(), b2.len());
                    }
                    *dst.add(a_len + total_b) = 0;
                    v.set_len(need);
                }
                let res = v.as_ptr() as *const c_char;
                let cap = v.capacity();
                let mut gb_opt = st.grow_buf.borrow_mut();
                if let Some(prev) = gb_opt.replace(v) {
                    arena.pinned_chunks.push(prev);
                }
                st.grow_ptr.set(res as usize);
                st.grow_len.set(a_len + total_b);
                st.grow_cap.set(cap);
                return res;
            }
            if b2.is_empty() {
                arena.grow_str(a_ptr, a_len, old_cap, b1)
            } else if total_b <= 64 {
                let mut stack = [0u8; 64];
                stack[..b1.len()].copy_from_slice(b1);
                stack[b1.len()..total_b].copy_from_slice(b2);
                arena.grow_str(a_ptr, a_len, old_cap, &stack[..total_b])
            } else {
                let mut tmp = Vec::with_capacity(total_b);
                tmp.extend_from_slice(b1);
                tmp.extend_from_slice(b2);
                arena.grow_str(a_ptr, a_len, old_cap, &tmp)
            }
        };
        st.grow_ptr.set(res as usize);
        st.grow_len.set(a_len + total_b);
        st.grow_cap.set(new_cap);
        res
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_cat_unique(a: *const c_char, b: *const c_char) -> *const c_char {
    let bb: &[u8] = if b.is_null() { b"" } else { unsafe { CStr::from_ptr(b).to_bytes() } };
    cat_unique_slices(a, bb, b"")
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_cat_unique_lit_int(
    a: *const c_char,
    lit: *const c_char,
    v: i64,
) -> *const c_char {
    let lb: &[u8] = if lit.is_null() { b"" } else { unsafe { CStr::from_ptr(lit).to_bytes() } };
    let mut tmp = [0u8; 20];
    let i = fmt_i64_start(v, &mut tmp);
    cat_unique_slices(a, lb, &tmp[i..])
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_cat_unique_int_lit(
    a: *const c_char,
    v: i64,
    lit: *const c_char,
) -> *const c_char {
    let lb: &[u8] = if lit.is_null() { b"" } else { unsafe { CStr::from_ptr(lit).to_bytes() } };
    let mut tmp = [0u8; 20];
    let i = fmt_i64_start(v, &mut tmp);
    cat_unique_slices(a, &tmp[i..], lb)
}

#[inline]
fn fmt_i64_start(v: i64, out: &mut [u8; 20]) -> usize {
    let mut i = out.len();
    let neg = v < 0;
    let mut u: u64 = if neg { (v as i128).unsigned_abs() as u64 } else { v as u64 };
    if u == 0 {
        i -= 1;
        out[i] = b'0';
    } else {
        while u > 0 {
            i -= 1;
            out[i] = b'0' + (u % 10) as u8;
            u /= 10;
        }
    }
    if neg {
        i -= 1;
        out[i] = b'-';
    }
    i
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_from_int(v: i64) -> *const c_char {
    let mut tmp = [0u8; 20];
    let i = fmt_i64_start(v, &mut tmp);
    track_cstr_bytes(&tmp[i..])
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_cat_int(lit: *const c_char, v: i64) -> *const c_char {
    let lb: &[u8] = if lit.is_null() { b"" } else { unsafe { CStr::from_ptr(lit).to_bytes() } };
    let mut tmp = [0u8; 20];
    let i = fmt_i64_start(v, &mut tmp);
    let db = &tmp[i..];
    let total = lb.len() + db.len();
    let ascii = lb.is_ascii();
    with_str_arena(|st, arena| {
        let dst = arena.alloc_raw_exact(total + 1);
        unsafe {
            if !lb.is_empty() {
                copy_bytes(dst, lb.as_ptr(), lb.len());
            }
            copy_bytes(dst.add(lb.len()), db.as_ptr(), db.len());
            *dst.add(total) = 0;
        }
        st.cache_set_arena(dst as usize, total, ascii);
        dst as *const c_char
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_int_cat(v: i64, lit: *const c_char) -> *const c_char {
    let lb: &[u8] = if lit.is_null() { b"" } else { unsafe { CStr::from_ptr(lit).to_bytes() } };
    let mut tmp = [0u8; 20];
    let i = fmt_i64_start(v, &mut tmp);
    let db = &tmp[i..];
    let total = db.len() + lb.len();
    let ascii = lb.is_ascii();
    with_str_arena(|st, arena| {
        let dst = arena.alloc_raw_exact(total + 1);
        unsafe {
            copy_bytes(dst, db.as_ptr(), db.len());
            if !lb.is_empty() {
                copy_bytes(dst.add(db.len()), lb.as_ptr(), lb.len());
            }
            *dst.add(total) = 0;
        }
        st.cache_set_arena(dst as usize, total, ascii);
        dst as *const c_char
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_cat(a: *const c_char, b: *const c_char) -> *const c_char {
    let ab: &[u8] = if a.is_null() { b"" } else { unsafe { CStr::from_ptr(a).to_bytes() } };
    let bb: &[u8] = if b.is_null() { b"" } else { unsafe { CStr::from_ptr(b).to_bytes() } };
    let total = ab.len() + bb.len();
    let ascii = ab.is_ascii() && bb.is_ascii();
    with_str_arena(|st, arena| {
        let dst = arena.alloc_raw_exact(total + 1);
        unsafe {
            if !ab.is_empty() {
                copy_bytes(dst, ab.as_ptr(), ab.len());
            }
            if !bb.is_empty() {
                copy_bytes(dst.add(ab.len()), bb.as_ptr(), bb.len());
            }
            *dst.add(total) = 0;
        }
        st.cache_set_arena(dst as usize, total, ascii);
        dst as *const c_char
    })
}

unsafe extern "C" {
    fn strcmp(a: *const c_char, b: *const c_char) -> i32;
    fn strlen(s: *const c_char) -> usize;
    fn memchr(s: *const c_void, c: i32, n: usize) -> *const c_void;
    fn strchr(s: *const c_char, c: i32) -> *const c_char;
    fn strstr(haystack: *const c_char, needle: *const c_char) -> *const c_char;
    fn malloc(size: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
}

/// Epoch bumped before `free` whenever a heap-owned string is freed so other
/// threads never serve stale lengths for a reused `malloc` address from their
/// per-thread `StrState::last_info` cache.
static OWNED_STR_EPOCH: AtomicU32 = AtomicU32::new(1);

/// Allocate a heap-owned NUL-terminated copy of `s` independent of any
/// thread-local string arena. Returns null if `s` is null.
/// Must be freed with `cune_str_free_owned`.
#[unsafe(no_mangle)]
pub extern "C" fn cune_str_dup_owned(s: *const c_char) -> *const c_char {
    if s.is_null() {
        return ptr::null();
    }
    unsafe {
        let len = strlen(s);
        let dst = malloc(len + 1) as *mut u8;
        if dst.is_null() {
            std::alloc::handle_alloc_error(
                std::alloc::Layout::from_size_align_unchecked(len + 1, 1),
            );
        }
        ptr::copy_nonoverlapping(s as *const u8, dst, len + 1);
        dst as *const c_char
    }
}

/// Free a string previously returned by `cune_str_dup_owned`. Safe on null.
#[unsafe(no_mangle)]
pub extern "C" fn cune_str_free_owned(s: *const c_char) {
    if s.is_null() {
        return;
    }
    with_str_state(|st| st.invalidate_str_cache(s as usize));
    // Advance epoch before `free` so any thread receiving the reused address
    // observes the bumped epoch via the allocator's happens-before edge.
    OWNED_STR_EPOCH.fetch_add(1, Ordering::Release);
    unsafe { free(s as *mut c_void) };
}

#[inline]
unsafe fn cstr_eq_raw(a: *const c_char, b: *const c_char) -> bool {
    if a == b {
        return true;
    }
    let pa: *const u8 = if a.is_null() { c"".as_ptr() as *const u8 } else { a as *const u8 };
    let pb: *const u8 = if b.is_null() { c"".as_ptr() as *const u8 } else { b as *const u8 };
    let ca = unsafe { *pa };
    let cb = unsafe { *pb };
    if ca != cb {
        return false;
    }
    if ca == 0 {
        return true;
    }
    unsafe { strcmp(pa as *const c_char, pb as *const c_char) == 0 }
}

#[inline]
unsafe fn cstr_cmp_raw(a: *const c_char, b: *const c_char) -> i32 {
    if a == b {
        return 0;
    }
    let pa: *const u8 = if a.is_null() { c"".as_ptr() as *const u8 } else { a as *const u8 };
    let pb: *const u8 = if b.is_null() { c"".as_ptr() as *const u8 } else { b as *const u8 };
    let ca = unsafe { *pa };
    let cb = unsafe { *pb };
    if ca != cb {
        return (ca as i32) - (cb as i32);
    }
    if ca == 0 {
        return 0;
    }
    unsafe { strcmp(pa as *const c_char, pb as *const c_char) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_eq(a: *const c_char, b: *const c_char) -> bool {
    unsafe { cstr_eq_raw(a, b) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_cmp(a: *const c_char, b: *const c_char) -> i64 {
    unsafe { cstr_cmp_raw(a, b) as i64 }
}

static ASCII_CHARS: [[u8; 2]; 256] = {
    let mut t = [[0u8; 2]; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = [i as u8, 0];
        i += 1;
    }
    t
};

#[inline]
fn ascii_char_ptr(b: u8) -> *const c_char {
    ASCII_CHARS[b as usize].as_ptr().cast()
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_byte_len(s: *const c_char) -> i64 {
    if s.is_null() {
        return 0;
    }
    let addr = s as usize;
    with_str_state(|st| {
        if let Some((clen, _)) = st.cache_get(addr) {
            return clen as i64;
        }
        if st.grow_ptr.get() == addr {
            return st.grow_len.get() as i64;
        }
        if let Some(len) = st.raw_len_get(addr) {
            return len as i64;
        }
        let (rs, _) = cstr_to_str_cache_miss(st, addr, s);
        rs.len() as i64
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_len(s: *const c_char) -> i64 {
    if s.is_null() {
        return 0;
    }
    let addr = s as usize;
    with_str_state(|st| {
        if let Some((clen, cascii)) = st.cache_get(addr) {
            return if cascii { clen as i64 } else { unsafe { cstr_to_str_cached(s) }.0.chars().count() as i64 };
        }
        let (rs, ascii) = cstr_to_str_cache_miss(st, addr, s);
        if ascii { rs.len() as i64 } else { rs.chars().count() as i64 }
    })
}

/// Returns the byte length if `s` is pure ASCII, or `-1` if it contains non-ASCII UTF-8.
#[unsafe(no_mangle)]
pub extern "C" fn cune_str_ascii_len(s: *const c_char) -> i64 {
    if s.is_null() {
        return 0;
    }
    let addr = s as usize;
    with_str_state(|st| {
        if let Some((clen, cascii)) = st.cache_get(addr) {
            return if cascii { clen as i64 } else { -1 };
        }
        let (rs, ascii) = cstr_to_str_cache_miss(st, addr, s);
        if ascii { rs.len() as i64 } else { -1 }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_trim(s: *const c_char) -> *const c_char {
    if s.is_null() {
        return ascii_char_ptr(0);
    }
    unsafe {
        let len = strlen(s);
        if len == 0 {
            return s;
        }
        let b = s as *const u8;
        let first = *b;
        let last = *b.add(len - 1);
        if first < 0x80 && last < 0x80 && !first.is_ascii_whitespace() && !last.is_ascii_whitespace() {
            return s;
        }
        if first < 0x80 && first.is_ascii_whitespace() && last < 0x80 && !last.is_ascii_whitespace() {
            let mut off = 1usize;
            while off < len {
                let c = *b.add(off);
                if c >= 0x80 || !c.is_ascii_whitespace() {
                    break;
                }
                off += 1;
            }
            if off < len && *b.add(off) < 0x80 {
                return s.add(off);
            }
        }
        track_cstr_bytes(cstr_to_str(s).trim().as_bytes())
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_upper(s: *const c_char) -> *const c_char {
    let bytes = if s.is_null() { b"" } else { unsafe { CStr::from_ptr(s).to_bytes() } };
    if bytes.is_ascii() {
        let dst = with_arena(|arena| arena.alloc_region(bytes.len() + 1));
        for (i, &b) in bytes.iter().enumerate() {
            unsafe { *dst.add(i) = b.to_ascii_uppercase() };
        }
        unsafe { *dst.add(bytes.len()) = 0 };
        return dst as *const c_char;
    }
    let up = unsafe { cstr_to_str(s).to_uppercase() };
    track_cstr_bytes(up.as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_lower(s: *const c_char) -> *const c_char {
    let bytes = if s.is_null() { b"" } else { unsafe { CStr::from_ptr(s).to_bytes() } };
    if bytes.is_ascii() {
        let dst = with_arena(|arena| arena.alloc_region(bytes.len() + 1));
        for (i, &b) in bytes.iter().enumerate() {
            unsafe { *dst.add(i) = b.to_ascii_lowercase() };
        }
        unsafe { *dst.add(bytes.len()) = 0 };
        return dst as *const c_char;
    }
    let lo = unsafe { cstr_to_str(s).to_lowercase() };
    track_cstr_bytes(lo.as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_contains(s: *const c_char, sub: *const c_char) -> bool {
    if sub.is_null() {
        return true;
    }
    unsafe {
        let b0 = *(sub as *const u8);
        if b0 == 0 {
            return true;
        }
        if s.is_null() {
            return false;
        }
        if *(sub.add(1) as *const u8) == 0 {
            return !strchr(s, b0 as i32).is_null();
        }
        !strstr(s, sub).is_null()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_starts_with(s: *const c_char, p: *const c_char) -> bool {
    if p.is_null() {
        return true;
    }
    if s.is_null() {
        return unsafe { *(p as *const u8) == 0 };
    }
    unsafe {
        let mut ps = s as *const u8;
        let mut pp = p as *const u8;
        loop {
            let cp = *pp;
            if cp == 0 {
                return true;
            }
            if *ps != cp {
                return false;
            }
            ps = ps.add(1);
            pp = pp.add(1);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_ends_with(s: *const c_char, suf: *const c_char) -> bool {
    let ss: *const c_char = if s.is_null() { c"".as_ptr() } else { s };
    let sp: *const c_char = if suf.is_null() { c"".as_ptr() } else { suf };
    unsafe {
        let ls = CStr::from_ptr(ss).to_bytes().len();
        let lf = CStr::from_ptr(sp).to_bytes().len();
        if lf > ls {
            return false;
        }
        let tail = (ss as *const u8).add(ls - lf);
        cstr_cmp_raw(tail.cast(), sp) == 0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_replace(
    s: *const c_char,
    from: *const c_char,
    to: *const c_char,
) -> *const c_char {
    let rs = unsafe { cstr_to_str(s) };
    let rf = unsafe { cstr_to_str(from) };
    let rt = unsafe { cstr_to_str(to) };
    let res = rs.replace(rf, rt);
    track_cstr_bytes(res.as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_find(s: *const c_char, sub: *const c_char, ok: *mut bool) -> i64 {
    if s.is_null() || sub.is_null() {
        if !ok.is_null() {
            unsafe { *ok = false };
        }
        return -1;
    }
    unsafe {
        let b0 = *(sub as *const u8);
        if b0 == 0 {
            if !ok.is_null() {
                *ok = true;
            }
            return 0;
        }
        // Cache length/ASCII for this string once so subsequent find/find_from on
        // the same line reuse it instead of rescanning the prefix/whole line.
        let (rs, all_ascii) = cstr_to_str_cached(s);
        let found = if *(sub.add(1) as *const u8) == 0 {
            if all_ascii {
                memchr(s.cast(), b0 as i32, rs.len()) as *const c_char
            } else {
                strchr(s, b0 as i32)
            }
        } else {
            strstr(s, sub)
        };
        if found.is_null() {
            if !ok.is_null() {
                *ok = false;
            }
            return -1;
        }
        let byte_idx = (found as usize) - (s as usize);
        let char_idx = if all_ascii {
            byte_idx as i64
        } else {
            rs[..byte_idx].chars().count() as i64
        };
        if !ok.is_null() {
            *ok = true;
        }
        char_idx
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_find_from(
    s: *const c_char,
    sub: *const c_char,
    start: i64,
    ok: *mut bool,
) -> i64 {
    if s.is_null() || sub.is_null() {
        if !ok.is_null() {
            unsafe { *ok = false };
        }
        return -1;
    }
    if start <= 0 {
        return cune_str_find(s, sub, ok);
    }
    unsafe {
        let (rs, all_ascii) = cstr_to_str_cached(s);
        let start_usize = start as usize;
        let start_byte = if all_ascii {
            if start_usize > rs.len() {
                if !ok.is_null() {
                    *ok = false;
                }
                return -1;
            }
            start_usize
        } else {
            match rs.char_indices().nth(start_usize) {
                Some((bi, _)) => bi,
                None => {
                    if start_usize == rs.chars().count() {
                        rs.len()
                    } else {
                        if !ok.is_null() {
                            *ok = false;
                        }
                        return -1;
                    }
                }
            }
        };
        let s_from = s.add(start_byte);
        let b0 = *(sub as *const u8);
        if b0 == 0 {
            if !ok.is_null() {
                *ok = true;
            }
            return start;
        }
        let found = if *(sub.add(1) as *const u8) == 0 {
            if all_ascii {
                memchr(s_from.cast(), b0 as i32, rs.len() - start_usize) as *const c_char
            } else {
                strchr(s_from, b0 as i32)
            }
        } else {
            strstr(s_from, sub)
        };
        if found.is_null() {
            if !ok.is_null() {
                *ok = false;
            }
            return -1;
        }
        let rel = (found as usize) - (s_from as usize);
        let char_idx = if all_ascii {
            start + (rel as i64)
        } else {
            rs[..start_byte + rel].chars().count() as i64
        };
        if !ok.is_null() {
            *ok = true;
        }
        char_idx
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_byte_at(s: *const c_char, idx: i64) -> i64 {
    if s.is_null() {
        return -1;
    }
    unsafe {
        let addr = s as usize;
        let cached_len = with_str_state(|st| {
            if let Some((clen, _)) = st.cache_get(addr) {
                Some(clen)
            } else if st.grow_ptr.get() == addr {
                Some(st.grow_len.get())
            } else {
                st.raw_len_get(addr)
            }
        });
        if let Some(clen) = cached_len {
            let n = clen as i64;
            let real = if idx < 0 { n + idx } else { idx };
            if real < 0 || real >= n {
                return -1;
            }
            return *(s as *const u8).add(real as usize) as i64;
        }
        if idx >= 0 {
            let mut p = s as *const u8;
            let target = idx as usize;
            let mut i = 0usize;
            while i < target {
                if *p == 0 {
                    return -1;
                }
                p = p.add(1);
                i += 1;
            }
            let b = *p;
            return if b == 0 { -1 } else { b as i64 };
        }
        let len = strlen(s) as i64;
        let real = len + idx;
        if real < 0 || real >= len {
            return -1;
        }
        *(s as *const u8).add(real as usize) as i64
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_u64_at(s: *const c_char, off: i64) -> i64 {
    if s.is_null() {
        return 0;
    }
    let addr = s as usize;
    let len: i64 = with_str_state(|st| {
        if let Some((clen, _)) = st.cache_get(addr) {
            clen as i64
        } else if st.grow_ptr.get() == addr {
            st.grow_len.get() as i64
        } else if let Some(len) = st.raw_len_get(addr) {
            len as i64
        } else {
            let (rs, _) = cstr_to_str_cache_miss(st, addr, s);
            rs.len() as i64
        }
    });
    if off < 0 || off + 8 > len {
        cune_panic(c"u64At index out of bounds".as_ptr());
    }
    unsafe {
        let d = (s as *const u8).add(off as usize);
        let mut v: u64 = 0;
        for k in 0..8 {
            v |= (*d.add(k) as u64) << (k * 8);
        }
        v as i64
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_byte_slice(s: *const c_char, mut start: i64, end_in: i64) -> *const c_char {
    let (rs, ascii) = unsafe { cstr_to_str_cached(s) };
    let bytes = rs.as_bytes();
    let n = bytes.len() as i64;
    let mut end = end_in;
    if start < 0 {
        start += n;
    }
    if end < 0 {
        end += n;
    }
    let s_idx = start.clamp(0, n) as usize;
    let e_idx = end.clamp(0, n) as usize;
    if s_idx >= e_idx {
        return ascii_char_ptr(0);
    }
    let slice = &bytes[s_idx..e_idx];
    if slice.len() == 1 && slice[0] < 128 {
        return ascii_char_ptr(slice[0]);
    }
    if e_idx == bytes.len() {
        let out = unsafe { s.add(s_idx) };
        let slice_ascii = ascii || slice.is_ascii();
        with_str_state(|st| st.cache_set(out as usize, slice.len(), slice_ascii));
        return out;
    }
    let out = track_cstr_bytes(slice);
    let slice_ascii = ascii || slice.is_ascii();
    with_str_state(|st| st.cache_set(out as usize, slice.len(), slice_ascii));
    out
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_slice(s: *const c_char, mut start: i64, mut end: i64) -> *const c_char {
    let (rs, ascii) = unsafe { cstr_to_str_cached(s) };
    if ascii {
        let bytes = rs.as_bytes();
        let n = bytes.len() as i64;
        if start < 0 {
            start += n;
        }
        if end < 0 {
            end += n;
        }
        let s_idx = start.clamp(0, n) as usize;
        let e_idx = end.clamp(0, n) as usize;
        if s_idx >= e_idx {
            return ascii_char_ptr(0);
        }
        if e_idx - s_idx == 1 {
            return ascii_char_ptr(bytes[s_idx]);
        }
        if e_idx == n as usize {
            let out = unsafe { s.add(s_idx) };
            with_str_state(|st| st.cache_set(out as usize, (n as usize) - s_idx, true));
            return out;
        }
        let len = e_idx - s_idx;
        let slice = &bytes[s_idx..e_idx];
        return with_str_arena(|st, arena| {
            let out = arena.alloc_bytes_no_nul(slice);
            st.cache_set_arena(out as usize, len, true);
            out
        });
    }
    let n = rs.chars().count() as i64;
    if start < 0 {
        start += n;
    }
    if end < 0 {
        end += n;
    }
    let s_idx = start.clamp(0, n) as usize;
    let e_idx = end.clamp(0, n) as usize;
    if s_idx >= e_idx {
        return ascii_char_ptr(0);
    }
    let b_start = rs.char_indices().nth(s_idx).map(|(i, _)| i).unwrap_or(rs.len());
    let b_end = rs.char_indices().nth(e_idx).map(|(i, _)| i).unwrap_or(rs.len());
    let slice = &rs.as_bytes()[b_start..b_end];
    let out = track_cstr_bytes(slice);
    let slice_ascii = slice.is_ascii();
    with_str_state(|st| st.cache_set(out as usize, slice.len(), slice_ascii));
    out
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_at(s: *const c_char, idx: i64) -> *const c_char {
    if !s.is_null() {
        let addr = s as usize;
        return with_str_state(|st| {
            if let Some((clen, cascii)) = st.cache_get(addr) {
                if cascii {
                    let n = clen as i64;
                    let real = if idx < 0 { n + idx } else { idx };
                    if real >= 0 && real < n {
                        let b = unsafe { *(s as *const u8).offset(real as isize) };
                        return ascii_char_ptr(b);
                    }
                    cune_panic(c"string index out of bounds".as_ptr());
                }
            }
            let (byte_len, ascii) = unsafe { cstr_info_in(st, s) };
            if ascii {
                let n = byte_len as i64;
                let real = if idx < 0 { n + idx } else { idx };
                if real < 0 || real >= n {
                    cune_panic(c"string index out of bounds".as_ptr());
                }
                let b = unsafe { *(s as *const u8).offset(real as isize) };
                return ascii_char_ptr(b);
            }
            let code = str_char_code_slow(st, s, idx);
            let ch = char::from_u32(code).unwrap_or('\u{fffd}');
            let mut buf = [0u8; 4];
            track_cstr_bytes(ch.encode_utf8(&mut buf).as_bytes())
        });
    }
    cune_panic(c"string index out of bounds".as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_repeat(s: *const c_char, n: i64) -> *const c_char {
    let rs = unsafe { cstr_to_str(s) };
    if n <= 0 || rs.is_empty() {
        return ascii_char_ptr(0);
    }
    let count = n as usize;
    const MAX_REPEAT_BYTES: usize = 256 * 1024 * 1024;
    let total = match rs.len().checked_mul(count) {
        Some(t) if t <= MAX_REPEAT_BYTES => t,
        _ => cune_panic(c"string repeat size exceeds limit".as_ptr()),
    };
    let src = rs.as_bytes();
    let slen = src.len();
    with_arena(|arena| {
        let dst = arena.alloc_region(total + 1);
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), dst, slen);
            let mut filled = slen;
            while filled < total {
                let copy_len = filled.min(total - filled);
                ptr::copy_nonoverlapping(dst, dst.add(filled), copy_len);
                filled += copy_len;
            }
            *dst.add(total) = 0;
        }
        dst as *const c_char
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_reverse(s: *const c_char) -> *const c_char {
    track_cstr_bytes(unsafe { cstr_to_str(s) }.chars().rev().collect::<String>().as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_pad_left(s: *const c_char, width: i64, pad: *const c_char) -> *const c_char {
    let rs = unsafe { cstr_to_str(s) };
    let rpad = unsafe { cstr_to_str(pad) };
    let cur = rs.chars().count();
    if width <= 0 || cur >= width as usize {
        return track_cstr_bytes(rs.as_bytes());
    }
    let need = width as usize - cur;
    let pad_chars: Vec<char> = if rpad.is_empty() { vec![' '] } else { rpad.chars().collect() };
    let mut out = String::with_capacity(rs.len() + need);
    for i in 0..need {
        out.push(pad_chars[i % pad_chars.len()]);
    }
    out.push_str(rs);
    track_cstr_bytes(out.as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_pad_right(s: *const c_char, width: i64, pad: *const c_char) -> *const c_char {
    let rs = unsafe { cstr_to_str(s) };
    let rpad = unsafe { cstr_to_str(pad) };
    let cur = rs.chars().count();
    if width <= 0 || cur >= width as usize {
        return track_cstr_bytes(rs.as_bytes());
    }
    let need = width as usize - cur;
    let pad_chars: Vec<char> = if rpad.is_empty() { vec![' '] } else { rpad.chars().collect() };
    let mut out = String::with_capacity(rs.len() + need);
    out.push_str(rs);
    for i in 0..need {
        out.push(pad_chars[i % pad_chars.len()]);
    }
    track_string(out)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_count(s: *const c_char, sub: *const c_char) -> i64 {
    let rs = unsafe { cstr_to_str(s) };
    let rsub = unsafe { cstr_to_str(sub) };
    if rsub.is_empty() {
        return 0;
    }
    rs.matches(rsub).count() as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_bytes(s: *const c_char) -> *mut CuneArr {
    let (rs, _) = unsafe { cstr_to_str_cached(s) };
    let bytes = rs.as_bytes();
    let n = bytes.len();
    let arr = cune_arr_new_cap(8, n);
    unsafe {
        let a = &mut *arr;
        if n > 0 {
            let dst = a.data as *mut i64;
            for (i, &b) in bytes.iter().enumerate() {
                *dst.add(i) = b as i64;
            }
            a.len = n;
        }
    }
    arr
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_to_bytes(s: *const c_char) -> *mut CuneArr {
    let (rs, _) = unsafe { cstr_to_str_cached(s) };
    let bytes = rs.as_bytes();
    let n = bytes.len();
    let arr = cune_arr_new_cap(1, n);
    if n > 0 {
        unsafe {
            let a = &mut *arr;
            ptr::copy_nonoverlapping(bytes.as_ptr(), a.data, n);
            a.len = n;
        }
    }
    arr
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_bytes_to_str_raw(
    a: *mut CuneArr,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *const c_char {
    let slice = if a.is_null() {
        &[]
    } else {
        unsafe {
            let arr = &*a;
            if arr.len == 0 || arr.data.is_null() {
                &[]
            } else {
                std::slice::from_raw_parts(arr.data, arr.len)
            }
        }
    };
    if slice.contains(&0) {
        unsafe {
            *ok = false;
            *err_out = track_string("invalid UTF-8: embedded NUL byte".to_string());
        }
        return ptr::null();
    }
    match std::str::from_utf8(slice) {
        Ok(s) => {
            unsafe { *ok = true };
            track_string(s.to_owned())
        }
        Err(e) => {
            unsafe {
                *ok = false;
                *err_out = track_string(format!("invalid UTF-8: {e}"));
            }
            ptr::null()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_chars(s: *const c_char) -> *mut CuneArr {
    let (rs, ascii) = unsafe { cstr_to_str_cached(s) };
    if ascii {
        let bytes = rs.as_bytes();
        let n = bytes.len();
        let arr = cune_arr_new_cap(std::mem::size_of::<*const c_char>(), n);
        unsafe {
            let a = &mut *arr;
            if n > 0 {
                let dst = a.data as *mut *const c_char;
                for (i, &b) in bytes.iter().enumerate() {
                    *dst.add(i) = ascii_char_ptr(b);
                }
                a.len = n;
            }
        }
        return arr;
    }
    let est = rs.len().min(1024);
    let arr = cune_arr_new_cap(std::mem::size_of::<*const c_char>(), est);
    let mut enc = [0u8; 4];
    for ch in rs.chars() {
        let p = if ch.is_ascii() {
            ascii_char_ptr(ch as u8)
        } else {
            let sub = ch.encode_utf8(&mut enc);
            track_cstr_bytes(sub.as_bytes())
        };
        cune_arr_push_raw(arr, (&p as *const *const c_char).cast());
    }
    arr
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_lines(s: *const c_char) -> *mut CuneArr {
    let bytes: &[u8] = if s.is_null() {
        b""
    } else {
        unsafe { CStr::from_ptr(s).to_bytes() }
    };
    let est = (bytes.len() / 48).clamp(8, 262_144);
    let arr = cune_arr_new_cap(std::mem::size_of::<*const c_char>(), est);
    let a = unsafe { &mut *arr };
    with_arena(|arena| {
        let n = bytes.len();
        let base = arena.alloc_region(n + 1);
        unsafe {
            if n > 0 {
                ptr::copy_nonoverlapping(bytes.as_ptr(), base, n);
            }
            *base.add(n) = 0;
        }
        let end = unsafe { base.add(n) };
        let mut cap = a.cap;
        let mut out_ptr = a.data as *mut usize;
        let mut p = base;
        let mut count = 0usize;
        while p < end {
            let nl = unsafe { memchr(p.cast(), b'\n' as i32, (end as usize) - (p as usize)) } as *mut u8;
            let mut line_end = if nl.is_null() { end } else { nl };
            if line_end > p && unsafe { *line_end.sub(1) } == b'\r' {
                line_end = unsafe { line_end.sub(1) };
            }
            unsafe { *line_end = 0 };
            if count == cap {
                a.len = count;
                unsafe { a.set_cap_elems(cap.saturating_mul(2).max(8)) };
                cap = a.cap;
                out_ptr = a.data as *mut usize;
            }
            unsafe { *out_ptr.add(count) = p as usize };
            count += 1;
            if nl.is_null() {
                break;
            }
            p = unsafe { nl.add(1) };
            if p >= end {
                break;
            }
        }
        a.len = count;
    });
    arr
}

/// Like `cune_str_lines`, but when `s` lives in this thread's string arena it
/// splits the existing buffer in place (no full-file copy). Used only when the
/// compiler proved the source string is not observed after this call.
#[unsafe(no_mangle)]
pub extern "C" fn cune_str_lines_inplace(s: *const c_char) -> *mut CuneArr {
    if s.is_null() {
        return cune_str_lines(s);
    }
    let writable = with_str_state(|st| {
        let a = st.arena.borrow();
        a.owns_mut_ptr(s as *const u8)
    });
    if !writable {
        return cune_str_lines(s);
    }
    with_str_state(|st| st.invalidate_str_cache(s as usize));
    let bytes = unsafe { CStr::from_ptr(s).to_bytes() };
    let n = bytes.len();
    let ptr_sz = std::mem::size_of::<*const c_char>();
    let init_cap = (n / 48).clamp(8, 262_144);
    let arr = cune_arr_new_cap(ptr_sz, init_cap);
    let a = unsafe { &mut *arr };
    unsafe {
        let mut cap = a.cap;
        let mut out = a.data as *mut usize;
        let base = s as *mut u8;
        let end = base.add(n);
        let mut p = base;
        let mut count = 0usize;
        while p < end {
            let rem = (end as usize) - (p as usize);
            let nl = memchr(p.cast(), b'\n' as i32, rem) as *mut u8;
            let mut line_end = if nl.is_null() { end } else { nl };
            if line_end > p && *line_end.sub(1) == b'\r' {
                line_end = line_end.sub(1);
            }
            *line_end = 0;
            if count == cap {
                a.len = count;
                a.set_cap_elems(cap.saturating_mul(2).max(8));
                cap = a.cap;
                out = a.data as *mut usize;
            }
            *out.add(count) = p as usize;
            count += 1;
            if nl.is_null() {
                break;
            }
            p = nl.add(1);
            if p >= end {
                break;
            }
        }
        a.len = count;
    }
    arr
}

/// Initialize a zero-allocation streaming cursor over `s` in place when `s`
/// lives in this thread's string arena. Returns `false` if `s` is null or not
/// writable in the arena (caller should fall back to `cune_str_lines`).
#[unsafe(no_mangle)]
pub extern "C" fn cune_str_lines_inplace_init(
    s: *const c_char,
    cur_out: *mut *mut u8,
    end_out: *mut *mut u8,
) -> bool {
    if s.is_null() {
        return false;
    }
    let writable = with_str_state(|st| {
        let a = st.arena.borrow();
        a.owns_mut_ptr(s as *const u8)
    });
    if !writable {
        return false;
    }
    with_str_state(|st| st.invalidate_str_cache(s as usize));
    let len = unsafe { strlen(s) };
    let base = s as *mut u8;
    unsafe {
        *cur_out = base;
        *end_out = base.add(len);
    }
    true
}

/// Return the next NUL-terminated line from a cursor initialized by
/// `cune_str_lines_inplace_init`, or null when exhausted.
#[unsafe(no_mangle)]
pub extern "C" fn cune_str_lines_next(cur_io: *mut *mut u8, end: *mut u8) -> *const c_char {
    unsafe {
        let p = *cur_io;
        if p >= end {
            return std::ptr::null();
        }
        let rem = (end as usize) - (p as usize);
        let nl = memchr(p.cast(), b'\n' as i32, rem) as *mut u8;
        let mut line_end = if nl.is_null() { end } else { nl };
        if line_end > p && *line_end.sub(1) == b'\r' {
            line_end = line_end.sub(1);
        }
        *line_end = 0;
        *cur_io = if nl.is_null() { end } else { nl.add(1) };
        p as *const c_char
    }
}

#[inline]
unsafe fn split_single_byte_into_buf(base: *mut u8, len: usize, sep_b: u8, arr: &mut CuneArr) {
    let end = unsafe { base.add(len) };
    let mut p = base;
    let mut spill: Vec<usize> = Vec::new();
    let mut count = 0usize;
    let cap = arr.cap;
    let out = arr.data as *mut usize;
    if len <= 65536 {
        let mut cur = base;
        unsafe {
            #[cfg(target_arch = "x86_64")]
            {
                use core::arch::x86_64::*;
                let sep_vec = _mm_set1_epi8(sep_b as i8);
                while (end as usize) - (cur as usize) >= 16 {
                    let chunk = _mm_loadu_si128(cur as *const __m128i);
                    let eq = _mm_cmpeq_epi8(chunk, sep_vec);
                    let mut mask = _mm_movemask_epi8(eq) as u32;
                    while mask != 0 {
                        let off = mask.trailing_zeros() as usize;
                        let sep_ptr = cur.add(off);
                        if count < cap {
                            *out.add(count) = p as usize;
                        } else {
                            spill.push(p as usize);
                        }
                        count += 1;
                        *sep_ptr = 0;
                        p = sep_ptr.add(1);
                        mask &= mask - 1;
                    }
                    cur = cur.add(16);
                }
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                // Single-pass SWAR scan (8 bytes at a time).
                let pat = 0x0101_0101_0101_0101u64 * (sep_b as u64);
                while (end as usize) - (cur as usize) >= 8 {
                    let word = ptr::read_unaligned(cur as *const u64) ^ pat;
                    let t = ((word & 0x7F7F_7F7F_7F7F_7F7F)
                        .wrapping_add(0x7F7F_7F7F_7F7F_7F7F))
                        | word;
                    let mut mask = !t & 0x8080_8080_8080_8080;
                    while mask != 0 {
                        let off = (mask.trailing_zeros() >> 3) as usize;
                        let sep_ptr = cur.add(off);
                        if count < cap {
                            *out.add(count) = p as usize;
                        } else {
                            spill.push(p as usize);
                        }
                        count += 1;
                        *sep_ptr = 0;
                        p = sep_ptr.add(1);
                        mask &= mask - 1;
                    }
                    cur = cur.add(8);
                }
            }
            while cur < end {
                if *cur == sep_b {
                    if count < cap {
                        *out.add(count) = p as usize;
                    } else {
                        spill.push(p as usize);
                    }
                    count += 1;
                    *cur = 0;
                    p = cur.add(1);
                }
                cur = cur.add(1);
            }
            if count < cap {
                *out.add(count) = p as usize;
            } else {
                spill.push(p as usize);
            }
            count += 1;
        }
    } else {
        loop {
            let remaining = (end as usize) - (p as usize);
            let q = unsafe { memchr(p.cast(), sep_b as i32, remaining) } as *mut u8;
            if count < cap {
                unsafe { *out.add(count) = p as usize };
            } else {
                spill.push(p as usize);
            }
            count += 1;
            if q.is_null() {
                break;
            }
            unsafe { *q = 0 };
            p = unsafe { q.add(1) };
        }
    }
    if !spill.is_empty() {
        let inline_cnt = count - spill.len();
        arr.len = inline_cnt;
        unsafe {
            arr.set_cap_elems(count);
            let dst = (arr.data as *mut usize).add(inline_cnt);
            ptr::copy_nonoverlapping(spill.as_ptr(), dst, spill.len());
        }
    }
    arr.len = count;
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_split(s: *const c_char, sep: *const c_char) -> *mut CuneArr {
    let s_bytes = if s.is_null() { b"" } else { unsafe { CStr::from_ptr(s) }.to_bytes() };
    let sep_bytes = if sep.is_null() { b"" } else { unsafe { CStr::from_ptr(sep) }.to_bytes() };
    let ptr_sz = std::mem::size_of::<*const c_char>();
    let init_cap = if sep_bytes.len() == 1 && s_bytes.len() > 256 {
        if sep_bytes[0] == b'\n' {
            (s_bytes.len() / 48).clamp(8, 262_144)
        } else {
            (s_bytes.len() / 32).clamp(8, 65_536)
        }
    } else {
        8
    };
    let arr = cune_arr_new_cap(ptr_sz, init_cap);
    let a = unsafe { &mut *arr };
    if sep_bytes.is_empty() {
        let p = with_arena(|arena| arena.alloc_bytes_no_nul(s_bytes)) as usize;
        unsafe {
            a.grow_for(1);
            *(a.data as *mut usize) = p;
        }
        a.len = 1;
    } else if sep_bytes.len() == 1 {
        let sep_b = sep_bytes[0];
        with_arena(|arena| {
            let len = s_bytes.len();
            let base = arena.alloc_region(len + 1);
            unsafe {
                if len > 0 {
                    ptr::copy_nonoverlapping(s_bytes.as_ptr(), base, len);
                }
                *base.add(len) = 0;
                split_single_byte_into_buf(base, len, sep_b, a);
            }
        });
    } else {
        let rs = unsafe { cstr_to_str(s) };
        let rsep = unsafe { cstr_to_str(sep) };
        with_arena(|arena| {
            let mut count = 0usize;
            for part in rs.split(rsep) {
                let p = arena.alloc_bytes_no_nul(part.as_bytes()) as usize;
                unsafe {
                    a.grow_for(1);
                    *(a.data as *mut usize).add(count) = p;
                }
                count += 1;
                a.len = count;
            }
        });
    }
    arr
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_println_str(s: *const c_char) {
    println!("{}", unsafe { cstr_to_str(s) });
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_println_int(v: i64) {
    println!("{v}");
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_println_float(v: f64) {
    println!("{v}");
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_println_bool(v: bool) {
    println!("{}", if v { "true" } else { "false" });
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_parse_int_raw(s: *const c_char, ok: *mut bool) -> i64 {
    if !s.is_null() {
        let mut p = s as *const u8;
        unsafe {
            let b0 = *p;
            if b0.is_ascii_digit() && *p.add(1) == 0 {
                if !ok.is_null() {
                    *ok = true;
                }
                return (b0 - b'0') as i64;
            }
            while *p == b' ' || *p == b'\t' || *p == b'\r' || *p == b'\n' {
                p = p.add(1);
            }
            let neg = if *p == b'-' {
                p = p.add(1);
                true
            } else {
                false
            };
            let d0 = *p;
            if d0.is_ascii_digit() {
                let mut acc: i64 = (d0 - b'0') as i64;
                p = p.add(1);
                let mut digits = 1usize;
                while (*p).is_ascii_digit() && digits < 18 {
                    acc = acc * 10 + (*p - b'0') as i64;
                    p = p.add(1);
                    digits += 1;
                }
                while *p == b' ' || *p == b'\t' || *p == b'\r' || *p == b'\n' {
                    p = p.add(1);
                }
                if *p == 0 {
                    *ok = true;
                    return if neg { -acc } else { acc };
                }
            }
        }
    }
    let rs = unsafe { cstr_to_str(s).trim() };
    match rs.parse::<i64>() {
        Ok(v) => {
            unsafe { *ok = true };
            v
        }
        Err(_) => {
            unsafe { *ok = false };
            0
        }
    }
}

const POW10: [f64; 13] = [
    1.0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12,
];

#[unsafe(no_mangle)]
pub extern "C" fn cune_parse_float_raw(s: *const c_char, ok: *mut bool) -> f64 {
    if !s.is_null() {
        unsafe {
            let mut p = s as *const u8;
            while *p == b' ' || *p == b'\t' || *p == b'\r' || *p == b'\n' {
                p = p.add(1);
            }
            let neg = if *p == b'-' {
                p = p.add(1);
                true
            } else {
                false
            };
            let mut acc: u64 = 0;
            let mut digits = 0usize;
            let mut frac = 0usize;
            let mut seen_dot = false;
            loop {
                let b = *p;
                if b.is_ascii_digit() {
                    if digits >= 15 {
                        break;
                    }
                    acc = acc * 10 + (b - b'0') as u64;
                    digits += 1;
                    if seen_dot {
                        frac += 1;
                    }
                    p = p.add(1);
                } else if b == b'.' && !seen_dot {
                    seen_dot = true;
                    p = p.add(1);
                } else {
                    break;
                }
            }
            if digits > 0 && frac < POW10.len() {
                while *p == b' ' || *p == b'\t' || *p == b'\r' || *p == b'\n' {
                    p = p.add(1);
                }
                if *p == 0 {
                    let v = (acc as f64) / POW10[frac];
                    *ok = true;
                    return if neg { -v } else { v };
                }
            }
        }
    }
    let rs = unsafe { cstr_to_str(s).trim() };
    match rs.parse::<f64>() {
        Ok(v) => {
            unsafe { *ok = true };
            v
        }
        Err(_) => {
            unsafe { *ok = false };
            0.0
        }
    }
}

// ── 8 B / 16 B object headers + per-task slab + RC/icnt incremental sweep ──

const FLAG_MARKED: u32 = 0x8000_0000;
const FLAG_FREED: u32 = 0x4000_0000;
const FLAG_SHARED: u32 = 0x2000_0000;
/// Object type can never participate in a reference cycle; it is freed eagerly by RC
/// and skipped by the cycle collector (no heap slot bookkeeping).
const FLAG_NO_GC: u32 = 0x1000_0000;
const FLAGS_TYPE_MASK: u32 = FLAG_FREED | FLAG_SHARED | FLAG_NO_GC;
const ICNT_MASK: u32 = 0x0FFF_FFFF;
const TID_MASK: u32 = 0x0FFF_FFFF;

type VisitFn = extern "C" fn(*mut CuneObjHeader, extern "C" fn(*mut CuneObjHeader, *mut c_void), *mut c_void);
type DropFn = extern "C" fn(*mut CuneObjHeader);

#[repr(C)]
pub struct CuneTypeDesc {
    pub name: *const c_char,
    pub visit: Option<VisitFn>,
    pub drop: Option<DropFn>,
    pub is_sendable: bool,
    pub needs_gc: bool,
    pub obj_size: usize,
}

unsafe impl Sync for CuneTypeDesc {}

#[repr(C)]
pub struct CuneNoGcHeader {
    pub rc: u32,        // @0 (AtomicU32 when FLAG_SHARED)
    pub flags_tid: u32, // @4 (bits 31..28: MARKED/FREED/SHARED/NO_GC; bits 27..0: type_id)
}

#[repr(C)]
pub struct CuneObjHeader {
    pub rc: u32,         // @0
    pub icnt_flags: u32, // @4 (bits 31..28: flags; bits 27..0: icnt)
    pub slot: u32,       // @8 (index in Heap.slots)
    pub type_id: u32,    // @12 (index in TYPE_REGISTRY)
}

const _: () = assert!(std::mem::size_of::<CuneNoGcHeader>() == 8);
const _: () = assert!(std::mem::size_of::<CuneObjHeader>() == 16);

const MAX_TYPES: usize = 65536;
static TYPE_REGISTRY: [AtomicUsize; MAX_TYPES] = {
    const ZERO: AtomicUsize = AtomicUsize::new(0);
    [ZERO; MAX_TYPES]
};
static TYPE_LOCK: Mutex<Option<FastUsizeMap<u32>>> = Mutex::new(None);
/// Slot 0 is reserved for null/missing descriptors.
static TYPE_COUNT: AtomicU32 = AtomicU32::new(1);

const TYPE_CACHE_SLOTS: usize = 64;
thread_local! {
    static TYPE_ID_CACHE: [std::cell::Cell<(usize, u32)>; TYPE_CACHE_SLOTS] =
        const { [const { std::cell::Cell::new((0, 0)) }; TYPE_CACHE_SLOTS] };
}

#[inline(always)]
fn desc_from_tid(tid: u32) -> *const CuneTypeDesc {
    let idx = tid as usize;
    if idx == 0 || idx >= MAX_TYPES {
        return ptr::null();
    }
    TYPE_REGISTRY[idx].load(Ordering::Acquire) as *const CuneTypeDesc
}

#[inline]
fn register_type(desc: *const CuneTypeDesc) -> u32 {
    if desc.is_null() {
        return 0;
    }
    let key = desc as usize;
    let cache_idx = (key >> 5) & (TYPE_CACHE_SLOTS - 1);
    if let Ok(Some(tid)) = TYPE_ID_CACHE.try_with(|tbl| {
        let entry = tbl[cache_idx].get();
        if entry.0 == key { Some(entry.1) } else { None }
    }) {
        return tid;
    }
    register_type_slow(desc, cache_idx)
}

#[cold]
fn register_type_slow(desc: *const CuneTypeDesc, cache_idx: usize) -> u32 {
    let key = desc as usize;
    let tid = {
        let mut guard = TYPE_LOCK.lock().unwrap();
        let map = guard.get_or_insert_with(FastUsizeMap::default);
        if let Some(&existing) = map.get(&key) {
            existing
        } else {
            let slot = TYPE_COUNT.load(Ordering::Relaxed);
            if (slot as usize) >= MAX_TYPES {
                cune_panic(c"type registry overflow (exceeded MAX_TYPES)".as_ptr());
            }
            TYPE_REGISTRY[slot as usize].store(key, Ordering::Release);
            TYPE_COUNT.store(slot + 1, Ordering::Release);
            map.insert(key, slot);
            slot
        }
    };
    let _ = TYPE_ID_CACHE.try_with(|tbl| {
        tbl[cache_idx].set((key, tid));
    });
    tid
}

const SLAB_PAGE_SIZE: usize = 65536;
const SLAB_CLASSES: usize = 32;

#[repr(align(16))]
struct SlabAlloc {
    pages: Vec<*mut u8>,
    used: usize,
    freelists: [*mut u8; SLAB_CLASSES],
}

impl Drop for SlabAlloc {
    fn drop(&mut self) {
        let layout = std::alloc::Layout::from_size_align(SLAB_PAGE_SIZE, 16).unwrap();
        for p in self.pages.drain(..) {
            unsafe { std::alloc::dealloc(p, layout) };
        }
    }
}

impl SlabAlloc {
    fn new() -> Self {
        Self {
            pages: Vec::new(),
            used: SLAB_PAGE_SIZE,
            freelists: [ptr::null_mut(); SLAB_CLASSES],
        }
    }

    #[inline(always)]
    fn bucket(size: usize) -> Option<usize> {
        let aligned = (size.max(8) + 7) & !7;
        let b = (aligned / 8) - 1;
        if b < SLAB_CLASSES { Some(b) } else { None }
    }

    #[inline]
    fn alloc(&mut self, size: usize) -> *mut u8 {
        let p = self.alloc_unzeroed(size);
        if !p.is_null() {
            let aligned = (size.max(8) + 7) & !7;
            unsafe { ptr::write_bytes(p, 0, aligned) };
        }
        p
    }

    /// Allocate without clearing; the caller must initialize every field.
    #[inline(always)]
    fn alloc_unzeroed(&mut self, size: usize) -> *mut u8 {
        let aligned = (size.max(8) + 7) & !7;
        if let Some(b) = Self::bucket(aligned) {
            let p = unsafe { *self.freelists.get_unchecked(b) };
            if !p.is_null() {
                unsafe { *self.freelists.get_unchecked_mut(b) = *(p as *mut *mut u8) };
                return p;
            }
            if self.used + aligned > SLAB_PAGE_SIZE {
                let layout = std::alloc::Layout::from_size_align(SLAB_PAGE_SIZE, 16).unwrap();
                let page = unsafe { std::alloc::alloc(layout) };
                if page.is_null() {
                    std::alloc::handle_alloc_error(layout);
                }
                self.pages.push(page);
                self.used = 0;
            }
            let base = unsafe { *self.pages.last().unwrap_unchecked() };
            let p = unsafe { base.add(self.used) };
            self.used += aligned;
            return p;
        }
        unsafe { std::alloc::alloc(std::alloc::Layout::from_size_align(aligned, 16).unwrap()) }
    }

    #[inline(always)]
    fn free(&mut self, ptr: *mut u8, size: usize) {
        if ptr.is_null() {
            return;
        }
        let aligned = (size.max(8) + 7) & !7;
        if let Some(b) = Self::bucket(aligned) {
            unsafe {
                let fl = self.freelists.get_unchecked_mut(b);
                *(ptr as *mut *mut u8) = *fl;
                *fl = ptr;
            }
        } else {
            unsafe {
                std::alloc::dealloc(ptr, std::alloc::Layout::from_size_align(aligned, 16).unwrap());
            }
        }
    }

    fn clear(&mut self) {
        let layout = std::alloc::Layout::from_size_align(SLAB_PAGE_SIZE, 16).unwrap();
        for p in self.pages.drain(..) {
            unsafe { std::alloc::dealloc(p, layout) };
        }
        self.used = SLAB_PAGE_SIZE;
        for fl in &mut self.freelists {
            *fl = ptr::null_mut();
        }
    }
}

// The slab only owns process-wide heap pages; raw pointers inside it are valid
// to move between threads.
// The slab only owns process-wide heap pages; raw pointers inside it are valid
// to move between threads.
unsafe impl Send for SlabAlloc {}

static SHARED_SLAB: Mutex<Option<SlabAlloc>> = Mutex::new(None);

type TsanFn = unsafe extern "C" fn(*const c_void);
static TSAN_HOOKS: std::sync::OnceLock<(Option<TsanFn>, Option<TsanFn>)> = std::sync::OnceLock::new();

#[inline]
fn tsan_hooks() -> &'static (Option<TsanFn>, Option<TsanFn>) {
    TSAN_HOOKS.get_or_init(|| unsafe {
        unsafe extern "C" {
            fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        }
        let acq = dlsym(ptr::null_mut(), c"__tsan_acquire".as_ptr());
        let rel = dlsym(ptr::null_mut(), c"__tsan_release".as_ptr());
        let to_fn = |p: *mut c_void| -> Option<TsanFn> {
            if p.is_null() { None } else { Some(std::mem::transmute::<*mut c_void, TsanFn>(p)) }
        };
        (to_fn(acq), to_fn(rel))
    })
}

#[inline]
fn tsan_acquire(p: *const c_void) {
    if let Some(f) = tsan_hooks().0 {
        unsafe { f(p) };
    }
}

#[inline]
fn tsan_release(p: *const c_void) {
    if let Some(f) = tsan_hooks().1 {
        unsafe { f(p) };
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SweepPhase {
    Idle,
    Mark,
    Reclaim,
}

enum ObjColRef {
    Arr(usize),
    Map(std::rc::Weak<RefCell<MapInner<SsoKey>>>),
    IMap(std::rc::Weak<RefCell<IMapInner>>),
    OSet(std::rc::Weak<RefCell<OSetInner>>),
}

type FastUsizeMap<V> = HashMap<usize, V, FastBuildHasher>;

struct Heap {
    slots: Vec<*mut CuneObjHeader>,
    obj_cols: FastUsizeMap<ObjColRef>,
    slab: SlabAlloc,
    live_count: usize,
    live_nogc: usize,
    sweep_cursor: usize,
    phase: SweepPhase,
    mark_stack: Vec<*mut CuneObjHeader>,
    allocs_since_sweep: usize,
    pending_drops: Vec<(*mut CuneObjHeader, *const CuneTypeDesc)>,
}

impl Heap {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            obj_cols: FastUsizeMap::default(),
            slab: SlabAlloc::new(),
            live_count: 0,
            live_nogc: 0,
            sweep_cursor: 0,
            phase: SweepPhase::Idle,
            mark_stack: Vec::new(),
            allocs_since_sweep: 0,
            pending_drops: Vec::new(),
        }
    }

    #[inline]
    fn desc_of(&self, obj: *mut CuneObjHeader) -> Option<*const CuneTypeDesc> {
        let idx = unsafe { (*obj).slot as usize };
        if idx < self.slots.len() && self.slots[idx] == obj {
            Some(desc_from_tid(unsafe { (*obj).type_id }))
        } else {
            None
        }
    }

    #[inline]
    fn insert_slot(&mut self, obj: *mut CuneObjHeader) {
        let idx = self.slots.len();
        if idx > u32::MAX as usize {
            cune_panic(c"heap slot index overflow".as_ptr());
        }
        self.slots.push(obj);
        unsafe { (*obj).slot = idx as u32 };
        self.live_count += 1;
    }

    /// O(1) removal: move the last slot into the hole and fix its index.
    #[inline]
    fn remove_slot(&mut self, obj: *mut CuneObjHeader) -> bool {
        let idx = unsafe { (*obj).slot as usize };
        if idx >= self.slots.len() || self.slots[idx] != obj {
            return false;
        }
        let last_idx = self.slots.len() - 1;
        self.slots.swap_remove(idx);
        if idx != last_idx {
            let moved = self.slots[idx];
            unsafe { (*moved).slot = idx as u32 };
        }
        self.live_count = self.live_count.saturating_sub(1);
        true
    }
}

thread_local! {
    static HEAP: RefCell<Heap> = RefCell::new(Heap::new());
}

static HEAP_SWEEPING: AtomicBool = AtomicBool::new(false);

struct SyncHeap(RefCell<Heap>);
unsafe impl Send for SyncHeap {}
unsafe impl Sync for SyncHeap {}
static SINGLE_HEAP_PTR: std::sync::atomic::AtomicPtr<RefCell<Heap>> =
    std::sync::atomic::AtomicPtr::new(ptr::null_mut());
static SINGLE_HEAP_INIT: std::sync::OnceLock<SyncHeap> = std::sync::OnceLock::new();

#[cold]
fn init_single_heap_cell() -> &'static RefCell<Heap> {
    let cell = &SINGLE_HEAP_INIT.get_or_init(|| SyncHeap(RefCell::new(Heap::new()))).0;
    SINGLE_HEAP_PTR.store(cell as *const RefCell<Heap> as *mut RefCell<Heap>, Ordering::Release);
    cell
}

#[inline(always)]
fn single_heap_cell() -> &'static RefCell<Heap> {
    let p = SINGLE_HEAP_PTR.load(Ordering::Relaxed);
    if !p.is_null() {
        return unsafe { &*p };
    }
    init_single_heap_cell()
}

#[inline(always)]
fn with_heap_cell<R>(f: impl FnOnce(&RefCell<Heap>) -> R) -> R {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        return f(single_heap_cell());
    }
    HEAP.with(f)
}

#[inline(always)]
fn try_with_heap_cell<R>(f: impl FnOnce(&RefCell<Heap>) -> R) -> Option<R> {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        return Some(f(single_heap_cell()));
    }
    HEAP.try_with(f).ok()
}

#[inline(always)]
unsafe fn single_heap_mut() -> &'static mut Heap {
    unsafe { &mut *single_heap_cell().as_ptr() }
}

/// Fast constructor path for non-sendable, acyclic (`needs_gc == false`) objects
/// whose caller initializes every field immediately (no zero-fill, no GC tracking).
#[unsafe(no_mangle)]
pub extern "C" fn cune_alloc_obj_nogc_unzeroed(
    size: usize,
    desc: *const CuneTypeDesc,
) -> *mut c_void {
    let tid = register_type(desc);
    let raw = if SINGLE_THREADED.load(Ordering::Relaxed) && !HEAP_SWEEPING.load(Ordering::Relaxed) {
        unsafe {
            let heap = single_heap_mut();
            let p = heap.slab.alloc_unzeroed(size.max(8)) as *mut CuneNoGcHeader;
            heap.live_nogc += 1;
            p
        }
    } else {
        with_heap_cell(|cell| {
            let mut heap = cell.borrow_mut();
            if heap.phase != SweepPhase::Idle {
                heap_step_inner(&mut heap, 256);
            }
            let p = heap.slab.alloc_unzeroed(size.max(8)) as *mut CuneNoGcHeader;
            heap.live_nogc += 1;
            p
        })
    };
    unsafe {
        (*raw).rc = 1;
        (*raw).flags_tid = FLAG_NO_GC | (tid & TID_MASK);
    }
    raw.cast()
}

#[inline]
fn icnt(h: *const CuneObjHeader) -> u32 {
    unsafe {
        if ((*h).icnt_flags & (FLAG_NO_GC | FLAG_SHARED)) != 0 {
            0
        } else {
            (*h).icnt_flags & ICNT_MASK
        }
    }
}

#[inline]
fn icnt_inc(h: *mut CuneObjHeader) {
    unsafe {
        if ((*h).icnt_flags & FLAG_NO_GC) != 0 {
            return;
        }
        let c = (*h).icnt_flags & ICNT_MASK;
        if c == ICNT_MASK {
            cune_panic(c"icnt overflow".as_ptr());
        }
        (*h).icnt_flags = ((*h).icnt_flags & !ICNT_MASK) | (c + 1);
    }
}

#[inline]
fn icnt_dec(h: *mut CuneObjHeader) {
    unsafe {
        if ((*h).icnt_flags & FLAG_NO_GC) != 0 {
            return;
        }
        let c = (*h).icnt_flags & ICNT_MASK;
        if c == 0 {
            cune_panic(c"icnt underflow".as_ptr());
        }
        (*h).icnt_flags = ((*h).icnt_flags & !ICNT_MASK) | (c - 1);
    }
}

fn mark_push(heap: &mut Heap, h: *mut CuneObjHeader) {
    if h.is_null() {
        return;
    }
    unsafe {
        if ((*h).icnt_flags & (FLAG_SHARED | FLAG_NO_GC)) != 0 {
            return;
        }
        if ((*h).icnt_flags & FLAG_FREED) != 0 {
            (*h).icnt_flags &= !FLAG_FREED;
        } else if ((*h).icnt_flags & FLAG_MARKED) != 0 {
            return;
        }
        (*h).icnt_flags |= FLAG_MARKED;
    }
    heap.mark_stack.push(h);
}

#[inline]
fn gc_write_barrier(h: *mut CuneObjHeader) {
    if h.is_null() {
        return;
    }
    unsafe {
        if ((*h).icnt_flags & (FLAG_SHARED | FLAG_NO_GC)) != 0 {
            return;
        }
    }
    if !HEAP_SWEEPING.load(Ordering::Relaxed) {
        return;
    }
    let _ = try_with_heap_cell(|cell| {
        if let Ok(mut heap) = cell.try_borrow_mut() {
            if heap.phase != SweepPhase::Idle && heap.desc_of(h).is_some() {
                mark_push(&mut heap, h);
            }
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_alloc_obj(size: usize, desc: *const CuneTypeDesc) -> *mut c_void {
    let is_send = if desc.is_null() {
        false
    } else {
        unsafe { (*desc).is_sendable }
    };
    if is_send {
        let tid = register_type(desc);
        let aligned = (size.max(8) + 7) & !7;
        // The custom shared slab reuses addresses under a Rust Mutex, whose
        // futex synchronization is invisible to TSan when the runtime is not
        // built with -Zsanitizer=thread. Under TSan, use the system allocator
        // so TSan's malloc/free interceptors model address reuse.
        if tsan_hooks().0.is_some() {
            let layout = std::alloc::Layout::from_size_align(aligned, 16).unwrap();
            let raw = unsafe { std::alloc::alloc_zeroed(layout) } as *mut CuneNoGcHeader;
            if raw.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            unsafe {
                (*raw).rc = 1;
                (*raw).flags_tid = FLAG_SHARED | (tid & TID_MASK);
            }
            return raw.cast();
        }
        let raw = {
            let mut g = SHARED_SLAB.lock().unwrap();
            let slab = g.get_or_insert_with(SlabAlloc::new);
            slab.alloc_unzeroed(size.max(8)) as *mut CuneNoGcHeader
        };
        tsan_acquire(raw.cast());
        unsafe {
            ptr::write_bytes(raw as *mut u8, 0, aligned);
            (*raw).rc = 1;
            (*raw).flags_tid = FLAG_SHARED | (tid & TID_MASK);
        }
        return raw.cast();
    }

        let needs_gc = if desc.is_null() {
            true
        } else {
            unsafe { (*desc).needs_gc }
        };
        let tid = register_type(desc);
        let alloc_in = |heap: &mut Heap| {
            if needs_gc {
                if heap.phase != SweepPhase::Idle {
                    heap_step_inner(heap, 256);
                } else if heap.allocs_since_sweep >= heap.live_count / 2 + 1536 {
                    heap_start_sweep_inner(heap);
                    heap_step_inner(heap, 256);
                }
            } else if heap.phase != SweepPhase::Idle {
                heap_step_inner(heap, 256);
            }
            let raw_ptr = if needs_gc {
                let raw = heap.slab.alloc(size.max(std::mem::size_of::<CuneObjHeader>())) as *mut CuneObjHeader;
                unsafe {
                    (*raw).rc = 1;
                    (*raw).icnt_flags = if heap.phase != SweepPhase::Idle {
                        FLAG_MARKED
                    } else {
                        0
                    };
                    (*raw).type_id = tid;
                }
                heap.insert_slot(raw);
                heap.allocs_since_sweep += 1;
                raw.cast::<c_void>()
            } else {
                let raw = heap.slab.alloc(size.max(std::mem::size_of::<CuneNoGcHeader>())) as *mut CuneNoGcHeader;
                unsafe {
                    (*raw).rc = 1;
                    (*raw).flags_tid = FLAG_NO_GC | (tid & TID_MASK);
                }
                heap.live_nogc += 1;
                raw.cast::<c_void>()
            };
            let pending = if heap.pending_drops.is_empty() {
                Vec::new()
            } else {
                std::mem::take(&mut heap.pending_drops)
            };
            (raw_ptr, pending)
        };
        let (raw, pending) = if SINGLE_THREADED.load(Ordering::Relaxed)
            && !HEAP_SWEEPING.load(Ordering::Relaxed)
        {
            alloc_in(unsafe { single_heap_mut() })
        } else {
            with_heap_cell(|cell| alloc_in(&mut cell.borrow_mut()))
        };
        if !pending.is_empty() {
            run_pending_drops_batch(pending);
        }
        raw
}

fn shared_free(h: *mut CuneObjHeader) {
    let tid = unsafe { (*(h as *const CuneNoGcHeader)).flags_tid & TID_MASK };
    let mut size = std::mem::size_of::<CuneNoGcHeader>();
    let desc = desc_from_tid(tid);
    if !desc.is_null() {
        unsafe {
            size = (*desc).obj_size;
            if let Some(drop_fn) = (*desc).drop {
                drop_fn(h);
            }
        }
    }
    if tsan_hooks().0.is_some() {
        let aligned = (size.max(8) + 7) & !7;
        let layout = std::alloc::Layout::from_size_align(aligned, 16).unwrap();
        unsafe { std::alloc::dealloc(h.cast(), layout) };
        return;
    }
    tsan_release(h.cast());
    let mut g = SHARED_SLAB.lock().unwrap();
    let slab = g.get_or_insert_with(SlabAlloc::new);
    slab.free(h.cast(), size.max(8));
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_retain(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let h = ptr as *mut CuneObjHeader;
    unsafe {
        let flags = (*h).icnt_flags;
        if (flags & FLAGS_TYPE_MASK) == FLAG_NO_GC {
            (*h).rc += 1;
            return;
        }
        if (flags & FLAG_SHARED) != 0 {
            let rc = &(*h).rc as *const u32 as *const AtomicU32;
            (*rc).fetch_add(1, Ordering::Relaxed);
        } else {
            (*h).rc += 1;
            // Write barrier: a reference pulled into a local/argument while an
            // incremental sweep is active must stay reachable from the mark stack.
            if (flags & FLAG_NO_GC) == 0 && HEAP_SWEEPING.load(Ordering::Relaxed) {
                with_heap_cell(|cell| {
                    let mut heap = cell.borrow_mut();
                    if heap.phase != SweepPhase::Idle && heap.desc_of(h).is_some() {
                        mark_push(&mut heap, h);
                    }
                });
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_link_field(slot_addr: *mut c_void, new_val: *mut c_void) {
    if slot_addr.is_null() {
        return;
    }
    let slot = slot_addr as *mut *mut CuneObjHeader;
    let old_val = unsafe { *slot };
    let nv = new_val as *mut CuneObjHeader;
    if old_val == nv {
        return;
    }
    if !nv.is_null() {
        unsafe {
            if ((*nv).icnt_flags & FLAGS_TYPE_MASK) == FLAG_NO_GC {
                (*nv).rc += 1;
            } else if ((*nv).icnt_flags & FLAG_SHARED) != 0 {
                let rc = &(*nv).rc as *const u32 as *const AtomicU32;
                (*rc).fetch_add(1, Ordering::Relaxed);
            } else {
                (*nv).rc += 1;
                icnt_inc(nv);
                if ((*nv).icnt_flags & FLAG_NO_GC) == 0 && HEAP_SWEEPING.load(Ordering::Relaxed) {
                    with_heap_cell(|cell| {
                        let mut heap = cell.borrow_mut();
                        if heap.phase != SweepPhase::Idle {
                            mark_push(&mut heap, nv);
                        }
                    });
                }
            }
        }
    }
    unsafe { *slot = nv };
    if !old_val.is_null() {
        unsafe { release_header(old_val.cast(), true) };
    }
}

#[inline(always)]
unsafe fn release_header(ptr: *mut c_void, dec_icnt: bool) {
    if ptr.is_null() {
        return;
    }
    let h = ptr as *mut CuneObjHeader;
    unsafe {
        let flags = (*h).icnt_flags;
        if (flags & FLAGS_TYPE_MASK) == FLAG_NO_GC {
            let ng = ptr as *mut CuneNoGcHeader;
            let rc = (*ng).rc;
            if rc > 1 {
                (*ng).rc = rc - 1;
                return;
            }
            (*ng).rc = 0;
            (*ng).flags_tid = flags | FLAG_FREED;
            let desc = desc_from_tid(flags & TID_MASK);
            if !desc.is_null() {
                if let Some(drop_fn) = (*desc).drop {
                    drop_fn(h);
                }
            }
            let sz = if desc.is_null() {
                std::mem::size_of::<CuneNoGcHeader>()
            } else {
                (*desc).obj_size
            };
            if SINGLE_THREADED.load(Ordering::Relaxed) && !HEAP_SWEEPING.load(Ordering::Relaxed) {
                let heap = single_heap_mut();
                heap.slab.free(ng.cast(), sz);
                heap.live_nogc = heap.live_nogc.saturating_sub(1);
            } else {
                with_heap_cell(|cell| {
                    let mut heap = cell.borrow_mut();
                    heap.slab.free(ng.cast(), sz);
                    heap.live_nogc = heap.live_nogc.saturating_sub(1);
                });
            }
            return;
        }
        if (flags & FLAG_SHARED) != 0 {
            let rc = &(*h).rc as *const u32 as *const AtomicU32;
            // The runtime is built without -Zsanitizer=thread, so TSan cannot see
            // this atomic refcount edge. Release before the decrement and acquire
            // after it, so a thread that observes the final decrement also observes
            // all accesses made before the other threads' decrements.
            if tsan_hooks().0.is_some() {
                tsan_release(h.cast());
            }
            let prev = (*rc).fetch_sub(1, Ordering::AcqRel);
            if tsan_hooks().0.is_some() {
                tsan_acquire(h.cast());
            }
            if prev == 1 {
                shared_free(h);
            }
            return;
        }
        if (flags & FLAG_FREED) != 0 {
            return;
        }
        if dec_icnt {
            icnt_dec(h);
        }
        if (*h).rc > 0 {
            (*h).rc -= 1;
        }
        if (*h).rc == 0 && icnt(h) == 0 {
            if ((*h).icnt_flags & FLAG_NO_GC) != 0 {
                let desc = desc_from_tid((*h).icnt_flags & TID_MASK);
                if !desc.is_null() {
                    if let Some(drop_fn) = (*desc).drop {
                        drop_fn(h);
                    }
                }
                (*h).icnt_flags |= FLAG_FREED;
                with_heap_cell(|cell| {
                    let mut heap = cell.borrow_mut();
                    let sz = if desc.is_null() {
                        std::mem::size_of::<CuneNoGcHeader>()
                    } else {
                        (*desc).obj_size
                    };
                    heap.slab.free(h.cast(), sz);
                    heap.live_nogc = heap.live_nogc.saturating_sub(1);
                });
                return;
            }
            if SINGLE_THREADED.load(Ordering::Relaxed) && !HEAP_SWEEPING.load(Ordering::Relaxed) {
                let desc = desc_from_tid((*h).type_id);
                if !desc.is_null() {
                    if let Some(drop_fn) = (*desc).drop {
                        drop_fn(h);
                    }
                }
                (*h).icnt_flags |= FLAG_FREED;
                let heap = single_heap_mut();
                free_heap_slot(heap, h, desc);
                return;
            }
            let (needs_drop, desc) = with_heap_cell(|cell| {
                let mut heap = cell.borrow_mut();
                if heap.phase != SweepPhase::Idle {
                    return (false, ptr::null());
                }
                let desc = desc_from_tid((*h).type_id);
                let has_drop = !desc.is_null() && (*desc).drop.is_some();
                if has_drop {
                    (true, desc)
                } else {
                    (*h).icnt_flags |= FLAG_FREED;
                    free_heap_slot(&mut heap, h, desc);
                    (false, desc)
                }
            });
            if needs_drop {
                if !desc.is_null() {
                    if let Some(drop_fn) = (*desc).drop {
                        drop_fn(h);
                    }
                }
                (*h).icnt_flags |= FLAG_FREED;
                with_heap_cell(|cell| {
                    let mut heap = cell.borrow_mut();
                    free_heap_slot(&mut heap, h, desc);
                });
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_release(ptr: *mut c_void) {
    unsafe { release_header(ptr, false) };
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_unlink_release(ptr: *mut c_void) {
    unsafe { release_header(ptr, true) };
}

fn heap_start_sweep_inner(heap: &mut Heap) {
    if heap.phase != SweepPhase::Idle {
        return;
    }
    heap.phase = SweepPhase::Mark;
    HEAP_SWEEPING.store(true, Ordering::Relaxed);
    CUNE_GC_FAST_OK.store(0, Ordering::Relaxed);
    heap.sweep_cursor = 0;
    heap.mark_stack.clear();
    for &obj in &heap.slots {
        unsafe { (*obj).icnt_flags &= !FLAG_MARKED };
    }
    for i in 0..heap.slots.len() {
        let obj = heap.slots[i];
        if unsafe { (*obj).rc > icnt(obj) } {
            mark_push(heap, obj);
        }
    }
    // Any object-holding collection with handles outside heap fields (local vars,
    // iteration snapshots, etc.) is a root whose elements must stay live.
    let mut col_roots: Vec<*mut CuneObjHeader> = Vec::new();
    let mut dead_cols: Vec<usize> = Vec::new();
    for (&key, cref) in &heap.obj_cols {
        match cref {
            ObjColRef::Arr(addr) => unsafe {
                let arr = &*(*addr as *const CuneArr);
                if arr.is_obj() && arr.rc > arr.heap_owners {
                    let es = arr.elem_size();
                    for i in 0..arr.len {
                        let off = i * es;
                        let p = read_obj_ptr(std::slice::from_raw_parts(arr.data.add(off), es));
                        if !p.is_null() {
                            col_roots.push(p);
                        }
                    }
                }
            },
            ObjColRef::Map(w) => {
                if let Some(rc) = w.upgrade() {
                    let st = rc.borrow();
                    if st.is_obj && Rc::strong_count(&rc) - 1 > st.heap_owners as usize {
                        for bytes in st.items.values() {
                            let p = read_obj_ptr(bytes);
                            if !p.is_null() {
                                col_roots.push(p);
                            }
                        }
                    }
                } else {
                    dead_cols.push(key);
                }
            }
            ObjColRef::IMap(w) => {
                if let Some(rc) = w.upgrade() {
                    let st = rc.borrow();
                    if st.is_obj && Rc::strong_count(&rc) - 1 > st.heap_owners as usize {
                        for bytes in st.items.values() {
                            let p = read_obj_ptr(bytes);
                            if !p.is_null() {
                                col_roots.push(p);
                            }
                        }
                    }
                } else {
                    dead_cols.push(key);
                }
            }
            ObjColRef::OSet(w) => {
                if let Some(rc) = w.upgrade() {
                    let st = rc.borrow();
                    if Rc::strong_count(&rc) - 1 > st.heap_owners as usize {
                        for &p in &st.items {
                            let h = p as *mut CuneObjHeader;
                            if !h.is_null() {
                                col_roots.push(h);
                            }
                        }
                    }
                } else {
                    dead_cols.push(key);
                }
            }
        }
    }
    for k in dead_cols {
        heap.obj_cols.remove(&k);
    }
    for r in col_roots {
        mark_push(heap, r);
    }
}

extern "C" fn visit_mark_cb(child: *mut CuneObjHeader, ctx: *mut c_void) {
    if child.is_null() {
        return;
    }
    unsafe {
        if ((*child).icnt_flags & (FLAG_SHARED | FLAG_NO_GC)) != 0 {
            return;
        }
        if ((*child).icnt_flags & FLAG_FREED) != 0 {
            (*child).icnt_flags &= !FLAG_FREED;
        } else if ((*child).icnt_flags & FLAG_MARKED) != 0 {
            return;
        }
        (*child).icnt_flags |= FLAG_MARKED;
        let stack = &mut *(ctx as *mut Vec<*mut CuneObjHeader>);
        stack.push(child);
    }
}

fn heap_step_inner(heap: &mut Heap, budget: usize) -> bool {
    if heap.phase == SweepPhase::Idle {
        return true;
    }
    let mut work = 0usize;
    while heap.phase == SweepPhase::Mark && work < budget {
        let Some(h) = heap.mark_stack.pop() else {
            heap.phase = SweepPhase::Reclaim;
            heap.sweep_cursor = 0;
            break;
        };
        if let Some(desc) = heap.desc_of(h) {
            if !desc.is_null() {
                if let Some(visit) = unsafe { (*desc).visit } {
                    let stack_ptr: *mut c_void = (&mut heap.mark_stack as *mut Vec<*mut CuneObjHeader>).cast();
                    visit(h, visit_mark_cb, stack_ptr);
                }
            }
        }
        work += 1;
    }
    while heap.phase == SweepPhase::Reclaim && work < budget {
        while let Some(rh) = heap.mark_stack.pop() {
            if work >= budget {
                heap.mark_stack.push(rh);
                return false;
            }
            if let Some(rdesc) = heap.desc_of(rh) {
                if !rdesc.is_null() {
                    if let Some(visit) = unsafe { (*rdesc).visit } {
                        let stack_ptr: *mut c_void = (&mut heap.mark_stack as *mut Vec<*mut CuneObjHeader>).cast();
                        visit(rh, visit_mark_cb, stack_ptr);
                    }
                }
            }
            work += 1;
        }
        if heap.sweep_cursor >= heap.slots.len() {
            let mut w = 0usize;
            for i in 0..heap.slots.len() {
                let obj = heap.slots[i];
                unsafe {
                    if ((*obj).icnt_flags & FLAG_FREED) != 0 {
                        // Unreachable objects must run their generated drop hook while their
                        // memory is still valid: this releases owned collection buffers and
                        // decrements icnt/rc of still-live children. The actual drop runs
                        // outside the Heap borrow (see `run_pending_drops`).
                        heap.pending_drops.push((obj, desc_from_tid((*obj).type_id)));
                    } else {
                        (*obj).icnt_flags &= !FLAG_MARKED;
                        (*obj).slot = w as u32;
                        heap.slots[w] = obj;
                        w += 1;
                    }
                }
            }
            heap.slots.truncate(w);
            heap.sweep_cursor = 0;
            heap.phase = SweepPhase::Idle;
            HEAP_SWEEPING.store(false, Ordering::Relaxed);
            if SINGLE_THREADED.load(Ordering::Relaxed) {
                CUNE_GC_FAST_OK.store(1, Ordering::Relaxed);
            }
            heap.allocs_since_sweep = 0;
            return true;
        }
        let obj = heap.slots[heap.sweep_cursor];
        heap.sweep_cursor += 1;
        unsafe {
            if ((*obj).icnt_flags & FLAG_MARKED) == 0 {
                (*obj).icnt_flags |= FLAG_FREED;
            }
        }
        work += 1;
    }
    heap.phase == SweepPhase::Idle
}

#[inline]
fn free_heap_slot(heap: &mut Heap, h: *mut CuneObjHeader, fallback_desc: *const CuneTypeDesc) {
    if heap.remove_slot(h) {
        let d = if !fallback_desc.is_null() {
            fallback_desc
        } else {
            desc_from_tid(unsafe { (*h).type_id })
        };
        let sz = if d.is_null() {
            std::mem::size_of::<CuneObjHeader>()
        } else {
            unsafe { (*d).obj_size }
        };
        heap.slab.free(h.cast(), sz);
    }
}

fn run_pending_drops_batch(mut batch: Vec<(*mut CuneObjHeader, *const CuneTypeDesc)>) {
    loop {
        if batch.is_empty() {
            batch = with_heap_cell(|cell| {
                let mut heap = cell.borrow_mut();
                std::mem::take(&mut heap.pending_drops)
            });
            if batch.is_empty() {
                break;
            }
        }
        // Run all drop hooks while every object in `batch` still holds intact
        // header/FLAG_FREED state (avoids freelist writes clobbering `slot`),
        // then return all slabs under a single Heap borrow.
        for &(obj, desc) in &batch {
            if !desc.is_null() {
                unsafe {
                    if let Some(drop_fn) = (*desc).drop {
                        drop_fn(obj);
                    }
                }
            }
        }
        with_heap_cell(|cell| {
            let mut heap = cell.borrow_mut();
            let n = batch.len();
            for (obj, desc) in batch.drain(..) {
                let sz = if desc.is_null() {
                    std::mem::size_of::<CuneObjHeader>()
                } else {
                    unsafe { (*desc).obj_size }
                };
                heap.slab.free(obj.cast(), sz);
            }
            heap.live_count = heap.live_count.saturating_sub(n);
        });
    }
}

fn run_pending_drops() {
    run_pending_drops_batch(Vec::new());
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_heap_sweep_all() {
    with_heap_cell(|cell| {
        let mut heap = cell.borrow_mut();
        heap_start_sweep_inner(&mut heap);
        while !heap_step_inner(&mut heap, 256) {}
    });
    run_pending_drops();
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_heap_live() -> i64 {
    with_heap_cell(|cell| {
        let heap = cell.borrow();
        (heap.live_count + heap.live_nogc) as i64
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_heap_shutdown() {
    {
        let (mut head, _) = SMALL_ARR.with(|c| c.replace((0, 0)));
        while head != 0 {
            unsafe {
                let mut arr = Box::from_raw(head as *mut CuneArr);
                let next = if !arr.data.is_null() && arr.cap > 0 {
                    *(arr.data as *const usize)
                } else {
                    0
                };
                arr.dealloc_data();
                drop(arr);
                head = next;
            }
        }
    }
    CUNE_GC_FAST_OK.store(0, Ordering::Relaxed);
    let remaining = with_heap_cell(|cell| {
        let mut heap = cell.borrow_mut();
        heap.phase = SweepPhase::Reclaim;
        let mut drained = std::mem::take(&mut heap.slots);
        for (obj, _) in heap.pending_drops.drain(..) {
            drained.push(obj);
        }
        heap.obj_cols.clear();
        heap.mark_stack.clear();
        for &obj in &drained {
            if !obj.is_null() {
                unsafe { (*obj).icnt_flags |= FLAG_FREED };
            }
        }
        drained
    });
    // Run drop hooks for all remaining local objects while slab memory is still valid.
    // All local objects are already marked FLAG_FREED so cyclic/cross-edges are ignored
    // without double-freeing, while FLAG_SHARED children and Rust collection buffers
    // are properly released.
    for obj in remaining {
        if !obj.is_null() {
            unsafe {
                let desc = desc_from_tid((*obj).type_id);
                if !desc.is_null() {
                    if let Some(drop_fn) = (*desc).drop {
                        drop_fn(obj);
                    }
                }
            }
        }
    }
    with_heap_cell(|cell| {
        let mut heap = cell.borrow_mut();
        heap.live_count = 0;
        heap.live_nogc = 0;
        heap.sweep_cursor = 0;
        heap.allocs_since_sweep = 0;
        heap.phase = SweepPhase::Idle;
        HEAP_SWEEPING.store(false, Ordering::Relaxed);
        heap.slab.clear();
    });
    if std::env::var_os("CUNE_MEM_STATS").is_some() {
        with_str_state(|st| {
            let arena = st.arena.borrow();
            let chunk_cap: usize = arena.chunks.iter().map(|c| c.capacity()).sum();
            let gb_cap = st.grow_buf.borrow().as_ref().map(|v| v.capacity()).unwrap_or(0);
            let (live_gc, live_nogc, slots_len) = with_heap_cell(|cell| {
                let h = cell.borrow();
                (h.live_count, h.live_nogc, h.slots.len())
            });
            eprintln!(
                "[cune mem] arena_chunks={} arena_cap_kb={} grow_buf_kb={} cache_gen={} live_gc={} live_nogc={} slots={}",
                arena.chunks.len(),
                chunk_cap / 1024,
                gb_cap / 1024,
                st.cache_gen.get(),
                live_gc,
                live_nogc,
                slots_len
            );
        });
    }
    cune_str_pool_free_all();
}

// ── Reference arrays (no CoW) ──────────────────────────────────────────────

const ARR_FLAG_OBJ: u32 = 1 << 31;
const ARR_FLAG_ARR: u32 = 1 << 30;
const ARR_ELEM_MASK: u32 = (1 << 30) - 1;
const ARR_DATA_ALIGN: usize = 8;

#[repr(C)]
pub struct CuneArr {
    pub data: *mut u8,     // @0  (8 B)
    pub len: usize,        // @8  (8 B)
    pub cap: usize,        // @16 (8 B) — element capacity
    pub rc: u32,           // @24 (4 B)
    pub iter_count: u32,   // @28 (4 B)
    pub heap_owners: u32,  // @32 (4 B)
    pub flags_elem: u32,   // @36 (4 B) — bit31: is_obj, bit30: is_arr, bits 29..0: elem_size
}

const _: () = assert!(std::mem::size_of::<CuneArr>() == 40);

#[inline]
unsafe fn arr_alloc_bytes(bytes: usize) -> *mut u8 {
    if bytes == 0 {
        return ptr::null_mut();
    }
    let layout = std::alloc::Layout::from_size_align(bytes, ARR_DATA_ALIGN)
        .expect("array capacity overflow");
    let p = unsafe { std::alloc::alloc(layout) };
    if p.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    p
}

#[inline]
unsafe fn arr_dealloc_raw(data: *mut u8, cap: usize, elem_size: usize) {
    let old_bytes = cap.saturating_mul(elem_size);
    if old_bytes > 0 && !data.is_null() {
        let layout = unsafe { std::alloc::Layout::from_size_align_unchecked(old_bytes, ARR_DATA_ALIGN) };
        unsafe { std::alloc::dealloc(data, layout) };
    }
}

impl CuneArr {
    #[inline]
    fn elem_size(&self) -> usize {
        (self.flags_elem & ARR_ELEM_MASK) as usize
    }

    #[inline]
    fn is_obj(&self) -> bool {
        (self.flags_elem & ARR_FLAG_OBJ) != 0
    }

    #[inline]
    fn is_arr(&self) -> bool {
        (self.flags_elem & ARR_FLAG_ARR) != 0
    }

    #[inline]
    unsafe fn dealloc_data(&mut self) {
        unsafe { arr_dealloc_raw(self.data, self.cap, self.elem_size()) };
        self.data = ptr::null_mut();
        self.cap = 0;
    }

    #[inline]
    unsafe fn set_cap_elems(&mut self, new_cap: usize) {
        let es = self.elem_size();
        if es == 0 || new_cap <= self.cap {
            return;
        }
        let new_bytes = new_cap.checked_mul(es).expect("array capacity overflow");
        let new_layout = std::alloc::Layout::from_size_align(new_bytes, ARR_DATA_ALIGN)
            .expect("array capacity overflow");
        let old_bytes = self.cap * es;
        let p = if old_bytes == 0 || self.data.is_null() {
            unsafe { std::alloc::alloc(new_layout) }
        } else {
            let old_layout = unsafe { std::alloc::Layout::from_size_align_unchecked(old_bytes, ARR_DATA_ALIGN) };
            unsafe { std::alloc::realloc(self.data, old_layout, new_bytes) }
        };
        if p.is_null() {
            std::alloc::handle_alloc_error(new_layout);
        }
        self.data = p;
        self.cap = new_cap;
    }

    #[inline]
    unsafe fn grow_for(&mut self, add_elems: usize) {
        let es = self.elem_size();
        if es == 0 {
            return;
        }
        let need = self.len.checked_add(add_elems).expect("array capacity overflow");
        if need <= self.cap {
            return;
        }
        let min_elems = (64usize / es).max(1);
        let target = self.cap.saturating_mul(2).max(need).max(min_elems);
        unsafe { self.set_cap_elems(target) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_new(elem_size: usize) -> *mut CuneArr {
    cune_arr_new_cap(elem_size, 0)
}

thread_local! {
    static SMALL_ARR: std::cell::Cell<(usize, u32)> = const { std::cell::Cell::new((0, 0)) };
}

#[inline]
pub(crate) fn cune_arr_new_cap(elem_size: usize, cap: usize) -> *mut CuneArr {
    debug_assert!(elem_size <= ARR_ELEM_MASK as usize);
    if elem_size == 8 && cap <= 128 {
        let (head, head_count) = SMALL_ARR.with(|c| c.get());
        if head != 0 {
            let a = head as *mut CuneArr;
            unsafe {
                let arr = &mut *a;
                let next = if !arr.data.is_null() && arr.cap > 0 {
                    *(arr.data as *const usize)
                } else {
                    0
                };
                SMALL_ARR.with(|c| c.set((next, head_count.saturating_sub(1))));
                arr.len = 0;
                arr.iter_count = 0;
                arr.rc = 1;
                arr.heap_owners = 0;
                arr.flags_elem = 8;
                if arr.cap < cap {
                    arr.set_cap_elems(cap);
                }
            }
            return a;
        }
    }
    let bytes = cap.checked_mul(elem_size).expect("array capacity overflow");
    let data = unsafe { arr_alloc_bytes(bytes) };
    let actual_cap = if bytes == 0 { 0 } else { cap };
    Box::into_raw(Box::new(CuneArr {
        data,
        len: 0,
        cap: actual_cap,
        rc: 1,
        iter_count: 0,
        heap_owners: 0,
        flags_elem: (elem_size as u32) & ARR_ELEM_MASK,
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_new_arr() -> *mut CuneArr {
    let elem_size = std::mem::size_of::<*mut CuneArr>();
    Box::into_raw(Box::new(CuneArr {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
        rc: 1,
        iter_count: 0,
        heap_owners: 0,
        flags_elem: ARR_FLAG_ARR | (elem_size as u32),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_new_obj() -> *mut CuneArr {
    let elem_size = std::mem::size_of::<*mut c_void>();
    let a = Box::into_raw(Box::new(CuneArr {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
        rc: 1,
        iter_count: 0,
        heap_owners: 0,
        flags_elem: ARR_FLAG_OBJ | (elem_size as u32),
    }));
    let key = a as usize;
    let _ = try_with_heap_cell(|cell| {
        if let Ok(mut heap) = cell.try_borrow_mut() {
            heap.obj_cols.insert(key, ObjColRef::Arr(key));
        }
    });
    a
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_heap_attach(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        (*a).heap_owners = (*a).heap_owners.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_heap_detach(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        (*a).heap_owners = (*a).heap_owners.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_clone(a: *mut CuneArr) -> *mut CuneArr {
    if a.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        (*a).rc += 1;
    }
    a
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_free(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        if (*a).rc == 1 && !(*a).is_obj() && !(*a).is_arr() && (*a).elem_size() == 8 {
            let cap = (*a).cap;
            if cap > 0 && cap <= 128 && !(*a).data.is_null() {
                let pushed = SMALL_ARR.with(|c| {
                    let (head, cnt) = c.get();
                    if cnt < 16 {
                        *((*a).data as *mut usize) = head;
                        (*a).len = 0;
                        (*a).iter_count = 0;
                        c.set((a as usize, cnt + 1));
                        true
                    } else {
                        false
                    }
                });
                if pushed {
                    return;
                }
            }
        }
        (*a).rc -= 1;
        if (*a).rc == 0 {
            let is_obj = (*a).is_obj();
            let is_arr = (*a).is_arr();
            let len = (*a).len;
            let es = (*a).elem_size();
            let data = (*a).data;
            let cap = (*a).cap;
            if is_obj || is_arr {
                let key = a as usize;
                let _ = try_with_heap_cell(|cell| {
                    if let Ok(mut heap) = cell.try_borrow_mut() {
                        heap.obj_cols.remove(&key);
                    }
                });
            }
            if is_obj {
                for i in 0..len {
                    let off = i * es;
                    let mut p: *mut c_void = ptr::null_mut();
                    ptr::copy_nonoverlapping(
                        data.add(off),
                        (&mut p as *mut *mut c_void).cast(),
                        es,
                    );
                    // Array elements are graph edges: decrement icnt as well as
                    // the owned reference so class cycles through arrays are
                    // collectible.
                    release_header(p, true);
                }
            } else if is_arr {
                for i in 0..len {
                    let off = i * es;
                    let mut p: *mut CuneArr = ptr::null_mut();
                    ptr::copy_nonoverlapping(
                        data.add(off),
                        (&mut p as *mut *mut CuneArr).cast(),
                        es,
                    );
                    cune_arr_free(p);
                }
            }
            arr_dealloc_raw(data, cap, es);
            drop(Box::from_raw(a));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_rc(a: *mut CuneArr) -> u32 {
    if a.is_null() {
        return 0;
    }
    unsafe { (*a).rc }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sort_pairs_int(keys: *mut CuneArr, vals: *mut CuneArr) {
    if keys.is_null() || vals.is_null() {
        return;
    }
    unsafe {
        let kb = &*keys;
        let vb = &*vals;
        let n = kb.len;
        if kb.elem_size() != 8 || vb.elem_size() != 8 || vb.len != n {
            cune_panic(c"sortPairs expects two [int] arrays of equal length".as_ptr());
        }
        if n <= 1 {
            return;
        }
        let kp = kb.data as *mut i64;
        let vp = vb.data as *mut i64;
        let mut pairs: Vec<(u64, u64)> = Vec::with_capacity(n);
        for i in 0..n {
            pairs.push((*kp.add(i) as u64, *vp.add(i) as u64));
        }
        pairs.sort_unstable();
        for (i, (k, v)) in pairs.into_iter().enumerate() {
            *kp.add(i) = k as i64;
            *vp.add(i) = v as i64;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_reserve(a: *mut CuneArr, n: i64) {
    if a.is_null() || n <= 0 {
        return;
    }
    unsafe {
        let arr = &mut *a;
        let need = n as usize;
        if arr.cap < need {
            arr.set_cap_elems(need);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_append_u64(a: *mut CuneArr, v: i64) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.elem_size() != 8 {
            cune_panic(c"appendU64 expects an [int] array".as_ptr());
        }
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        if arr.len + 8 <= arr.cap {
            let dst = arr.data as *mut i64;
            let u = v as u64;
            for k in 0..8 {
                *dst.add(arr.len + k) = ((u >> (k * 8)) & 0xFF) as i64;
            }
            arr.len += 8;
            return;
        }
        let u = v as u64;
        for k in 0..8 {
            cune_arr_push_i64(a, ((u >> (k * 8)) & 0xFF) as i64);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_u64_at(a: *mut CuneArr, idx: i64) -> i64 {
    if a.is_null() {
        return 0;
    }
    unsafe {
        let arr = &*a;
        let off = idx as usize;
        if arr.elem_size() != 8 || idx < 0 || off + 8 > arr.len {
            cune_panic(c"array index out of bounds".as_ptr());
        }
        let d = arr.data as *const i64;
        let mut v: u64 = 0;
        for k in 0..8 {
            v |= ((*d.add(off + k) as u64) & 0xFF) << (k * 8);
        }
        v as i64
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_len(a: *mut CuneArr) -> i64 {
    if a.is_null() {
        return 0;
    }
    unsafe { (*a).len as i64 }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_data(a: *mut CuneArr) -> *mut u8 {
    if a.is_null() {
        return ptr::null_mut();
    }
    unsafe { (*a).data }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_check_index(a: *mut CuneArr, idx: i64) -> usize {
    let n = cune_arr_len(a);
    let real = if idx < 0 { n + idx } else { idx };
    if real < 0 || real >= n {
        cune_panic(c"array index out of bounds".as_ptr());
    }
    real as usize
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_iter_enter(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        (*a).iter_count = (*a).iter_count.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_iter_exit(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        (*a).iter_count = (*a).iter_count.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_push_raw(a: *mut CuneArr, elem: *const u8) {
    if a.is_null() || elem.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let es = arr.elem_size();
        arr.grow_for(1);
        if es > 0 {
            ptr::copy_nonoverlapping(elem, arr.data.add(arr.len * es), es);
        }
        arr.len += 1;
        if arr.is_obj() {
            let mut p: *mut CuneObjHeader = ptr::null_mut();
            ptr::copy_nonoverlapping(elem, (&mut p as *mut *mut CuneObjHeader).cast(), es);
            if !p.is_null() && ((*p).icnt_flags & FLAG_SHARED) == 0 {
                icnt_inc(p);
                gc_write_barrier(p);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_push_i64(a: *mut CuneArr, val: i64) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.len < arr.cap && arr.iter_count == 0 {
            *(arr.data as *mut i64).add(arr.len) = val;
            arr.len += 1;
            return;
        }
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        arr.grow_for(1);
        *(arr.data as *mut i64).add(arr.len) = val;
        arr.len += 1;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_push_ptr(a: *mut CuneArr, val: usize) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.len < arr.cap && arr.iter_count == 0 {
            *(arr.data as *mut usize).add(arr.len) = val;
            arr.len += 1;
            if arr.is_obj() {
                let p = val as *mut CuneObjHeader;
                if !p.is_null() && ((*p).icnt_flags & FLAG_SHARED) == 0 {
                    icnt_inc(p);
                    gc_write_barrier(p);
                }
            }
            return;
        }
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        arr.grow_for(1);
        *(arr.data as *mut usize).add(arr.len) = val;
        arr.len += 1;
        if arr.is_obj() {
            let p = val as *mut CuneObjHeader;
            if !p.is_null() && ((*p).icnt_flags & FLAG_SHARED) == 0 {
                icnt_inc(p);
                gc_write_barrier(p);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_push_f64(a: *mut CuneArr, val: f64) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.len < arr.cap && arr.iter_count == 0 {
            *(arr.data as *mut f64).add(arr.len) = val;
            arr.len += 1;
            return;
        }
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        arr.grow_for(1);
        *(arr.data as *mut f64).add(arr.len) = val;
        arr.len += 1;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_push_bool(a: *mut CuneArr, val: bool) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.len < arr.cap && arr.iter_count == 0 {
            *arr.data.add(arr.len) = val as u8;
            arr.len += 1;
            return;
        }
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        arr.grow_for(1);
        *arr.data.add(arr.len) = val as u8;
        arr.len += 1;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_set_raw(a: *mut CuneArr, idx: i64, elem: *const u8) {
    let i = cune_arr_check_index(a, idx);
    unsafe {
        let arr = &mut *a;
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let es = arr.elem_size();
        let is_obj = arr.is_obj();
        let is_arr = arr.is_arr();
        let off = i * es;
        let mut old: *mut CuneObjHeader = ptr::null_mut();
        if is_obj || is_arr {
            ptr::copy_nonoverlapping(arr.data.add(off), (&mut old as *mut *mut CuneObjHeader).cast(), es);
        }
        if es > 0 {
            ptr::copy_nonoverlapping(elem, arr.data.add(off), es);
        }
        if is_obj {
            let mut newp: *mut CuneObjHeader = ptr::null_mut();
            ptr::copy_nonoverlapping(elem, (&mut newp as *mut *mut CuneObjHeader).cast(), es);
            if old == newp {
                release_header(newp.cast(), false);
            } else {
                if !old.is_null() {
                    release_header(old.cast(), true);
                }
                if !newp.is_null() && ((*newp).icnt_flags & FLAG_SHARED) == 0 {
                    icnt_inc(newp);
                    gc_write_barrier(newp);
                }
            }
        } else if is_arr {
            let mut newp: *mut CuneObjHeader = ptr::null_mut();
            ptr::copy_nonoverlapping(elem, (&mut newp as *mut *mut CuneObjHeader).cast(), es);
            if old != newp && !old.is_null() {
                cune_arr_free(old.cast());
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_visit(a: *mut CuneArr, cb: extern "C" fn(*mut CuneObjHeader, *mut c_void), ctx: *mut c_void) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &*a;
        if !arr.is_obj() {
            return;
        }
        let es = arr.elem_size();
        for i in 0..arr.len {
            let off = i * es;
            let mut p: *mut CuneObjHeader = ptr::null_mut();
            ptr::copy_nonoverlapping(arr.data.add(off), (&mut p as *mut *mut CuneObjHeader).cast(), es);
            if !p.is_null() {
                cb(p, ctx);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_swap(a: *mut CuneArr, i: i64, j: i64) {
    if a.is_null() {
        cune_panic(c"array index out of bounds".as_ptr());
    }
    unsafe {
        let arr = &mut *a;
        let n = arr.len as i64;
        let ii = if i < 0 { n + i } else { i };
        let jj = if j < 0 { n + j } else { j };
        if ii < 0 || ii >= n || jj < 0 || jj >= n {
            cune_panic(c"array index out of bounds".as_ptr());
        }
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        if ii == jj {
            return;
        }
        let es = arr.elem_size();
        let a_off = (ii as usize) * es;
        let b_off = (jj as usize) * es;
        let ptr_base = arr.data;
        if es == 8 {
            let pa = ptr_base.add(a_off) as *mut u64;
            let pb = ptr_base.add(b_off) as *mut u64;
            let tmp = ptr::read_unaligned(pa);
            ptr::write_unaligned(pa, ptr::read_unaligned(pb));
            ptr::write_unaligned(pb, tmp);
            return;
        }
        if es == 1 {
            let pa = ptr_base.add(a_off);
            let pb = ptr_base.add(b_off);
            let tmp = *pa;
            *pa = *pb;
            *pb = tmp;
            return;
        }
        if es <= 64 {
            let mut tmp = [0u8; 64];
            ptr::copy_nonoverlapping(ptr_base.add(a_off), tmp.as_mut_ptr(), es);
            ptr::copy_nonoverlapping(ptr_base.add(b_off), ptr_base.add(a_off), es);
            ptr::copy_nonoverlapping(tmp.as_ptr(), ptr_base.add(b_off), es);
            return;
        }
        let mut tmp = vec![0u8; es];
        ptr::copy_nonoverlapping(ptr_base.add(a_off), tmp.as_mut_ptr(), es);
        ptr::copy_nonoverlapping(ptr_base.add(b_off), ptr_base.add(a_off), es);
        ptr::copy_nonoverlapping(tmp.as_ptr(), ptr_base.add(b_off), es);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_join_str(a: *mut CuneArr, sep: *const c_char) -> *const c_char {
    if a.is_null() {
        return ascii_char_ptr(0);
    }
    let sep_bytes = if sep.is_null() { b"" } else { unsafe { CStr::from_ptr(sep).to_bytes() } };
    unsafe {
        let arr = &*a;
        let es = std::mem::size_of::<*const c_char>();
        let elem_sz = arr.elem_size();
        let n = arr.len;
        let mut total = 0usize;
        if elem_sz == es {
            let ptrs = arr.data as *const *const c_char;
            for i in 0..n {
                let p = *ptrs.add(i);
                if !p.is_null() {
                    total += cstr_len_fast(p);
                }
            }
        } else {
            for i in 0..n {
                let mut p: *const c_char = ptr::null();
                ptr::copy_nonoverlapping(
                    arr.data.add(i * elem_sz),
                    (&mut p as *mut *const c_char).cast(),
                    es.min(elem_sz),
                );
                if !p.is_null() {
                    total += cstr_len_fast(p);
                }
            }
        }
        if n > 1 {
            total += (n - 1) * sep_bytes.len();
        }
        let dst = with_str_arena(|st, arena| {
            let dst = arena.alloc_region(total + 1);
            let mut off = 0usize;
            if elem_sz == es {
                let ptrs = arr.data as *const *const c_char;
                for i in 0..n {
                    if i > 0 && !sep_bytes.is_empty() {
                        ptr::copy_nonoverlapping(sep_bytes.as_ptr(), dst.add(off), sep_bytes.len());
                        off += sep_bytes.len();
                    }
                    let p = *ptrs.add(i);
                    if !p.is_null() {
                        let blen = cstr_len_fast(p);
                        if blen > 0 {
                            ptr::copy_nonoverlapping(p as *const u8, dst.add(off), blen);
                            off += blen;
                        }
                    }
                }
            } else {
                for i in 0..n {
                    if i > 0 && !sep_bytes.is_empty() {
                        ptr::copy_nonoverlapping(sep_bytes.as_ptr(), dst.add(off), sep_bytes.len());
                        off += sep_bytes.len();
                    }
                    let mut p: *const c_char = ptr::null();
                    ptr::copy_nonoverlapping(
                        arr.data.add(i * elem_sz),
                        (&mut p as *mut *const c_char).cast(),
                        es.min(elem_sz),
                    );
                    if !p.is_null() {
                        let blen = cstr_len_fast(p);
                        if blen > 0 {
                            ptr::copy_nonoverlapping(p as *const u8, dst.add(off), blen);
                            off += blen;
                        }
                    }
                }
            }
            *dst.add(total) = 0;
            let ascii = std::slice::from_raw_parts(dst, total).is_ascii();
            st.cache_set_arena(dst as usize, total, ascii);
            dst
        });
        dst as *const c_char
    }
}

fn arena_join_owned(items: &[String], sep: &[u8]) -> *const c_char {
    let mut total = 0usize;
    let mut ascii = true;
    for it in items {
        total += it.len();
        ascii &= it.is_ascii();
    }
    if items.len() > 1 {
        total += (items.len() - 1) * sep.len();
        ascii &= sep.is_ascii();
    }
    with_str_arena(|st, arena| {
        let dst = arena.alloc_region(total + 1);
        unsafe {
            let mut off = 0usize;
            for (i, it) in items.iter().enumerate() {
                if i > 0 && !sep.is_empty() {
                    ptr::copy_nonoverlapping(sep.as_ptr(), dst.add(off), sep.len());
                    off += sep.len();
                }
                let b = it.as_bytes();
                if !b.is_empty() {
                    ptr::copy_nonoverlapping(b.as_ptr(), dst.add(off), b.len());
                    off += b.len();
                }
            }
            *dst.add(total) = 0;
            st.cache_set_arena(dst as usize, total, ascii);
            dst as *const c_char
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_join_int(a: *mut CuneArr, sep: *const c_char) -> *const c_char {
    if a.is_null() {
        return ascii_char_ptr(0);
    }
    let sep_bytes = if sep.is_null() { b"" } else { unsafe { CStr::from_ptr(sep).to_bytes() } };
    unsafe {
        let arr = &*a;
        if arr.elem_size() != 8 {
            cune_panic(c"join(int) expects an [int] array".as_ptr());
        }
        let ptrs = arr.data as *const i64;
        let mut parts = Vec::with_capacity(arr.len);
        for i in 0..arr.len {
            parts.push((*ptrs.add(i)).to_string());
        }
        arena_join_owned(&parts, sep_bytes)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_join_float(a: *mut CuneArr, sep: *const c_char) -> *const c_char {
    if a.is_null() {
        return ascii_char_ptr(0);
    }
    let sep_bytes = if sep.is_null() { b"" } else { unsafe { CStr::from_ptr(sep).to_bytes() } };
    unsafe {
        let arr = &*a;
        if arr.elem_size() != 8 {
            cune_panic(c"join(float) expects a [float] array".as_ptr());
        }
        let ptrs = arr.data as *const f64;
        let mut parts = Vec::with_capacity(arr.len);
        for i in 0..arr.len {
            parts.push(format!("{}", *ptrs.add(i)));
        }
        arena_join_owned(&parts, sep_bytes)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_join_bool(a: *mut CuneArr, sep: *const c_char) -> *const c_char {
    if a.is_null() {
        return ascii_char_ptr(0);
    }
    let sep_bytes = if sep.is_null() { b"" } else { unsafe { CStr::from_ptr(sep).to_bytes() } };
    unsafe {
        let arr = &*a;
        if arr.elem_size() != 1 {
            cune_panic(c"join(bool) expects a [bool] array".as_ptr());
        }
        let ptrs = arr.data as *const u8;
        let mut parts = Vec::with_capacity(arr.len);
        for i in 0..arr.len {
            parts.push(if *ptrs.add(i) != 0 { "true".to_string() } else { "false".to_string() });
        }
        arena_join_owned(&parts, sep_bytes)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sort_int(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let es = std::mem::size_of::<i64>();
        if arr.elem_size() != es || arr.len <= 1 {
            return;
        }
        let slice = std::slice::from_raw_parts_mut(arr.data as *mut i64, arr.len);
        slice.sort_unstable();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sort_float(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let es = std::mem::size_of::<f64>();
        if arr.elem_size() != es || arr.len <= 1 {
            return;
        }
        let slice = std::slice::from_raw_parts_mut(arr.data as *mut f64, arr.len);
        // Fast IEEE compare for normal values; fall back to `total_cmp` only for NaN.
        slice.sort_unstable_by(|x, y| match x.partial_cmp(y) {
            Some(o) => o,
            None => x.total_cmp(y),
        });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sort_str(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let es = std::mem::size_of::<*const c_char>();
        if arr.elem_size() != es || arr.len <= 1 {
            return;
        }
        let slice = std::slice::from_raw_parts_mut(arr.data as *mut *const c_char, arr.len);
        slice.sort_unstable_by(|&x, &y| cstr_to_str(x).cmp(cstr_to_str(y)));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sort_cmp_i64(
    a: *mut CuneArr,
    cv: *mut c_void,
    tramp: extern "C" fn(*mut c_void, i64, i64) -> i64,
) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let es = std::mem::size_of::<i64>();
        if arr.elem_size() != es || arr.len <= 1 {
            return;
        }
        let slice = std::slice::from_raw_parts_mut(arr.data as *mut i64, arr.len);
        slice.sort_unstable_by(|&x, &y| tramp(cv, x, y).cmp(&0));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sorted_int(a: *mut CuneArr) -> *mut CuneArr {
    let copy = cune_arr_slice(a, 0, cune_arr_len(a));
    cune_arr_sort_int(copy);
    copy
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sorted_float(a: *mut CuneArr) -> *mut CuneArr {
    let copy = cune_arr_slice(a, 0, cune_arr_len(a));
    cune_arr_sort_float(copy);
    copy
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_clear(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    let (to_release, is_arr): (Vec<*mut c_void>, bool) = unsafe {
        let arr = &mut *a;
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let is_obj = arr.is_obj();
        let is_arr = arr.is_arr();
        let es = arr.elem_size();
        let mut rel = Vec::new();
        if is_obj || is_arr {
            rel.reserve(arr.len);
            for i in 0..arr.len {
                let off = i * es;
                let mut p: *mut c_void = ptr::null_mut();
                ptr::copy_nonoverlapping(
                    arr.data.add(off),
                    (&mut p as *mut *mut c_void).cast(),
                    es,
                );
                rel.push(p);
            }
        }
        arr.len = 0;
        (rel, is_arr)
    };
    if is_arr {
        for p in to_release {
            cune_arr_free(p.cast());
        }
    } else {
        for p in to_release {
            unsafe { release_header(p, true) };
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_pop_raw(a: *mut CuneArr, out: *mut u8) -> bool {
    if a.is_null() {
        return false;
    }
    unsafe {
        let arr = &mut *a;
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        if arr.len == 0 {
            return false;
        }
        let es = arr.elem_size();
        let is_obj = arr.is_obj();
        let is_arr = arr.is_arr();
        arr.len -= 1;
        let off = arr.len * es;
        let elem_ptr = arr.data.add(off);
        if !out.is_null() && es > 0 {
            ptr::copy_nonoverlapping(elem_ptr, out, es);
        }
        if is_obj {
            let mut p: *mut CuneObjHeader = ptr::null_mut();
            ptr::copy_nonoverlapping(
                elem_ptr,
                (&mut p as *mut *mut CuneObjHeader).cast(),
                es,
            );
            if out.is_null() {
                release_header(p.cast(), true);
            } else if !p.is_null() && ((*p).icnt_flags & FLAG_SHARED) == 0 {
                icnt_dec(p);
                gc_write_barrier(p);
            }
        } else if is_arr && out.is_null() {
            let mut p: *mut CuneArr = ptr::null_mut();
            ptr::copy_nonoverlapping(
                elem_ptr,
                (&mut p as *mut *mut CuneArr).cast(),
                es,
            );
            cune_arr_free(p);
        }
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_reverse(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        if arr.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let n = arr.len;
        let es = arr.elem_size();
        let ptr_base = arr.data;
        for i in 0..n / 2 {
            let a_off = i * es;
            let b_off = (n - 1 - i) * es;
            for k in 0..es {
                let tmp = *ptr_base.add(a_off + k);
                *ptr_base.add(a_off + k) = *ptr_base.add(b_off + k);
                *ptr_base.add(b_off + k) = tmp;
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_reversed(a: *mut CuneArr) -> *mut CuneArr {
    let copy = cune_arr_slice(a, 0, cune_arr_len(a));
    cune_arr_reverse(copy);
    copy
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_index_of_bytes(a: *mut CuneArr, needle: *const u8, ok: *mut bool) -> i64 {
    if a.is_null() || needle.is_null() {
        if !ok.is_null() {
            unsafe { *ok = false };
        }
        return -1;
    }
    unsafe {
        let arr = &*a;
        let es = arr.elem_size();
        let nslice = std::slice::from_raw_parts(needle, es);
        for i in 0..arr.len {
            let off = i * es;
            if std::slice::from_raw_parts(arr.data.add(off), es) == nslice {
                if !ok.is_null() {
                    *ok = true;
                }
                return i as i64;
            }
        }
        if !ok.is_null() {
            *ok = false;
        }
    }
    -1
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_index_of_float(a: *mut CuneArr, needle: f64, ok: *mut bool) -> i64 {
    if a.is_null() {
        if !ok.is_null() {
            unsafe { *ok = false };
        }
        return -1;
    }
    let nb = canon_f64_bits(needle);
    unsafe {
        let arr = &*a;
        let es = std::mem::size_of::<f64>();
        let elem_sz = arr.elem_size();
        for i in 0..arr.len {
            let mut v = 0f64;
            ptr::copy_nonoverlapping(arr.data.add(i * elem_sz), (&mut v as *mut f64).cast(), es.min(elem_sz));
            if canon_f64_bits(v) == nb {
                if !ok.is_null() {
                    *ok = true;
                }
                return i as i64;
            }
        }
        if !ok.is_null() {
            *ok = false;
        }
    }
    -1
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_contains_float(a: *mut CuneArr, needle: f64) -> bool {
    let mut ok = false;
    cune_arr_index_of_float(a, needle, &mut ok);
    ok
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_index_of_str(a: *mut CuneArr, needle: *const c_char, ok: *mut bool) -> i64 {
    if a.is_null() {
        if !ok.is_null() {
            unsafe { *ok = false };
        }
        return -1;
    }
    let ns = unsafe { cstr_to_str(needle) };
    unsafe {
        let arr = &*a;
        let es = std::mem::size_of::<*const c_char>();
        let elem_sz = arr.elem_size();
        for i in 0..arr.len {
            let off = i * elem_sz;
            let mut p: *const c_char = ptr::null();
            ptr::copy_nonoverlapping(
                arr.data.add(off),
                (&mut p as *mut *const c_char).cast(),
                es.min(elem_sz),
            );
            if cstr_to_str(p) == ns {
                if !ok.is_null() {
                    *ok = true;
                }
                return i as i64;
            }
        }
        if !ok.is_null() {
            *ok = false;
        }
    }
    -1
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_contains_bytes(a: *mut CuneArr, needle: *const u8) -> bool {
    let mut ok = false;
    cune_arr_index_of_bytes(a, needle, &mut ok);
    ok
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_contains_str(a: *mut CuneArr, needle: *const c_char) -> bool {
    let mut ok = false;
    cune_arr_index_of_str(a, needle, &mut ok);
    ok
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sorted_str(a: *mut CuneArr) -> *mut CuneArr {
    let copy = cune_arr_slice(a, 0, cune_arr_len(a));
    cune_arr_sort_str(copy);
    copy
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_get_raw(a: *mut CuneArr, idx: i64, out: *mut u8) -> bool {
    let n = cune_arr_len(a);
    if idx < 0 || idx >= n {
        return false;
    }
    unsafe {
        let arr = &*a;
        let es = arr.elem_size();
        if es > 0 {
            let off = (idx as usize) * es;
            ptr::copy_nonoverlapping(arr.data.add(off), out, es);
        }
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_slice(a: *mut CuneArr, mut start: i64, mut end: i64) -> *mut CuneArr {
    if a.is_null() {
        return cune_arr_new(8);
    }
    let n = cune_arr_len(a);
    if start < 0 {
        start += n;
    }
    if end < 0 {
        end += n;
    }
    if start < 0 {
        start = 0;
    }
    if end > n {
        end = n;
    }
    let (elem_size, is_obj, is_arr) = unsafe { ((*a).elem_size(), (*a).is_obj(), (*a).is_arr()) };
    if start >= end {
        return if is_obj {
            cune_arr_new_obj()
        } else if is_arr {
            cune_arr_new_arr()
        } else {
            cune_arr_new(elem_size)
        };
    }
    let count = (end - start) as usize;
    let s_off = (start as usize) * elem_size;
    let nbytes = count.checked_mul(elem_size).expect("array capacity overflow");
    let data = unsafe {
        let p = arr_alloc_bytes(nbytes);
        if nbytes > 0 {
            ptr::copy_nonoverlapping((*a).data.add(s_off), p, nbytes);
        }
        p
    };
    if is_obj {
        for i in 0..count {
            let off = i * elem_size;
            let mut p: *mut c_void = ptr::null_mut();
            unsafe {
                ptr::copy_nonoverlapping(
                    data.add(off),
                    (&mut p as *mut *mut c_void).cast(),
                    elem_size,
                );
            }
            cune_retain(p);
            unsafe {
                if !p.is_null() && ((*(p as *mut CuneObjHeader)).icnt_flags & FLAG_SHARED) == 0 {
                    icnt_inc(p as *mut CuneObjHeader);
                }
            }
        }
    } else if is_arr {
        for i in 0..count {
            let off = i * elem_size;
            let mut p: *mut CuneArr = ptr::null_mut();
            unsafe {
                ptr::copy_nonoverlapping(
                    data.add(off),
                    (&mut p as *mut *mut CuneArr).cast(),
                    elem_size,
                );
            }
            let cloned = cune_arr_clone(p);
            unsafe {
                ptr::copy_nonoverlapping(
                    (&cloned as *const *mut CuneArr).cast(),
                    data.add(off),
                    elem_size,
                );
            }
        }
    }
    let flags_elem = (if is_obj { ARR_FLAG_OBJ } else { 0 })
        | (if is_arr { ARR_FLAG_ARR } else { 0 })
        | ((elem_size as u32) & ARR_ELEM_MASK);
    let out = Box::into_raw(Box::new(CuneArr {
        data,
        len: count,
        cap: if nbytes == 0 { 0 } else { count },
        rc: 1,
        iter_count: 0,
        heap_owners: 0,
        flags_elem,
    }));
    if is_obj {
        let key = out as usize;
        let _ = try_with_heap_cell(|cell| {
            if let Ok(mut heap) = cell.try_borrow_mut() {
                heap.obj_cols.insert(key, ObjColRef::Arr(key));
            }
        });
    }
    out
}

// ── Reference HashMaps (`Map<str, V>` & `Map<int, V>`, no CoW) ─────────────

fn read_obj_ptr(bytes: &[u8]) -> *mut CuneObjHeader {
    let mut p: *mut CuneObjHeader = ptr::null_mut();
    let n = std::mem::size_of::<*mut CuneObjHeader>().min(bytes.len());
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), (&mut p as *mut *mut CuneObjHeader).cast(), n);
    }
    p
}

static HASH_SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

#[inline]
fn hash_seed() -> u64 {
    *HASH_SEED.get_or_init(|| {
        use std::hash::{BuildHasher, Hasher};
        let rs = std::collections::hash_map::RandomState::new();
        let mut h = rs.build_hasher();
        h.write_u64(0x243f_6a88_85a3_08d3);
        h.finish()
    })
}

struct FastHasher {
    state: u64,
}

impl std::hash::Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.state
    }
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.state;
        while bytes.len() >= 8 {
            let word = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            h = (h.rotate_left(5) ^ word).wrapping_mul(K);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let word = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u64;
            h = (h.rotate_left(5) ^ word).wrapping_mul(K);
            bytes = &bytes[4..];
        }
        for &b in bytes {
            h = (h.rotate_left(5) ^ (b as u64)).wrapping_mul(K);
        }
        self.state = h;
    }
    #[inline]
    fn write_i64(&mut self, i: i64) {
        let h = ((i as u64) ^ self.state).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.state = h ^ (h >> 32);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        let h = (i ^ self.state).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.state = h ^ (h >> 32);
    }
}

#[derive(Clone, Copy)]
struct FastBuildHasher(u64);

impl Default for FastBuildHasher {
    #[inline]
    fn default() -> Self {
        Self(hash_seed())
    }
}

impl std::hash::BuildHasher for FastBuildHasher {
    type Hasher = FastHasher;
    #[inline]
    fn build_hasher(&self) -> FastHasher {
        FastHasher { state: self.0 }
    }
}

type FastMap<K, V> = HashMap<K, V, FastBuildHasher>;

#[inline]
unsafe fn read_inline_val(val: *const u8, val_size: usize) -> [u8; 8] {
    if val_size == 8 {
        return unsafe { (val as *const u64).read_unaligned() }.to_ne_bytes();
    }
    let mut buf = [0u8; 8];
    let n = val_size.min(8);
    unsafe { ptr::copy_nonoverlapping(val, buf.as_mut_ptr(), n) };
    buf
}

#[inline]
unsafe fn write_inline_val(out: *mut u8, v: &[u8; 8], val_size: usize) {
    if val_size == 8 {
        unsafe { (out as *mut u64).write_unaligned(u64::from_ne_bytes(*v)) };
    } else {
        unsafe { ptr::copy_nonoverlapping(v.as_ptr(), out, val_size.min(8)) };
    }
}

struct MapInner<K> {
    items: FastMap<K, [u8; 8]>,
    iter_count: u32,
    is_obj: bool,
    heap_owners: u32,
}

impl<K> Drop for MapInner<K> {
    fn drop(&mut self) {
        if self.is_obj {
            let old: Vec<*mut c_void> = self
                .items
                .values()
                .map(|bytes| read_obj_ptr(bytes).cast())
                .collect();
            self.items.clear();
            for p in old {
                unsafe { release_header(p, true) };
            }
        }
    }
}

fn map_set_entry<K: std::cmp::Eq + std::hash::Hash>(
    inner: &Rc<RefCell<MapInner<K>>>,
    key: K,
    val_bytes: [u8; 8],
) {
    let (release_old, release_dup) = {
        let mut st = inner.borrow_mut();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let is_obj = st.is_obj;
        let newp = if is_obj { read_obj_ptr(&val_bytes) } else { ptr::null_mut() };
        match st.items.insert(key, val_bytes) {
            Some(old_bytes) if is_obj => {
                let oldp = read_obj_ptr(&old_bytes);
                if oldp == newp {
                    (ptr::null_mut(), newp)
                } else {
                    if !newp.is_null() && unsafe { ((*newp).icnt_flags & FLAG_SHARED) == 0 } {
                        icnt_inc(newp);
                        gc_write_barrier(newp);
                    }
                    (oldp, ptr::null_mut())
                }
            }
            None if is_obj => {
                if !newp.is_null() && unsafe { ((*newp).icnt_flags & FLAG_SHARED) == 0 } {
                    icnt_inc(newp);
                    gc_write_barrier(newp);
                }
                (ptr::null_mut(), ptr::null_mut())
            }
            _ => (ptr::null_mut(), ptr::null_mut()),
        }
    };
    if !release_dup.is_null() {
        cune_release(release_dup.cast());
    }
    if !release_old.is_null() {
        unsafe { release_header(release_old.cast(), true) };
    }
}

fn map_remove_entry<K: std::cmp::Eq + std::hash::Hash, Q: ?Sized + std::hash::Hash + std::cmp::Eq>(
    inner: &Rc<RefCell<MapInner<K>>>,
    key: &Q,
) -> bool
where
    K: std::borrow::Borrow<Q>,
{
    let (removed, oldp) = {
        let mut st = inner.borrow_mut();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        match st.items.remove(key) {
            Some(old_bytes) => {
                let p = if st.is_obj { read_obj_ptr(&old_bytes) } else { ptr::null_mut() };
                (true, p)
            }
            None => (false, ptr::null_mut()),
        }
    };
    if !oldp.is_null() {
        unsafe { release_header(oldp.cast(), true) };
    }
    removed
}

fn map_clear_entries<K>(inner: &Rc<RefCell<MapInner<K>>>) {
    let old_ptrs: Vec<*mut c_void> = {
        let mut st = inner.borrow_mut();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let ptrs = if st.is_obj {
            st.items.values().map(|b| read_obj_ptr(b).cast()).collect()
        } else {
            Vec::new()
        };
        st.items.clear();
        ptrs
    };
    for p in old_ptrs {
        unsafe { release_header(p, true) };
    }
}

fn map_values_arr<K>(inner: &Rc<RefCell<MapInner<K>>>, val_size: usize) -> *mut CuneArr {
    let st = inner.borrow();
    if st.is_obj {
        let arr = cune_arr_new_obj();
        for bytes in st.items.values() {
            let p = read_obj_ptr(bytes).cast::<c_void>();
            cune_retain(p);
            cune_arr_push_raw(arr, (&p as *const *mut c_void).cast());
        }
        arr
    } else {
        let arr = cune_arr_new(val_size);
        for bytes in st.items.values() {
            if val_size <= bytes.len() {
                cune_arr_push_raw(arr, bytes.as_ptr());
            }
        }
        arr
    }
}

fn map_visit_entries<K>(
    inner: &Rc<RefCell<MapInner<K>>>,
    cb: extern "C" fn(*mut CuneObjHeader, *mut c_void),
    ctx: *mut c_void,
) {
    let st = inner.borrow();
    if !st.is_obj {
        return;
    }
    for bytes in st.items.values() {
        let p = read_obj_ptr(bytes);
        if !p.is_null() {
            cb(p, ctx);
        }
    }
}

struct SsoKey {
    data: [u8; 24],
}

impl SsoKey {
    #[inline]
    fn from_str(s: &str) -> Self {
        let b = s.as_bytes();
        let len = b.len();
        if len <= 23 {
            let mut data = [0u8; 24];
            unsafe {
                ptr::copy_nonoverlapping(b.as_ptr(), data.as_mut_ptr(), len);
            }
            data[23] = len as u8;
            Self { data }
        } else {
            let boxed = b.to_vec().into_boxed_slice();
            let raw = Box::into_raw(boxed) as *mut u8;
            let mut data = [0u8; 24];
            data[0..8].copy_from_slice(&(raw as usize).to_ne_bytes());
            data[8..16].copy_from_slice(&len.to_ne_bytes());
            data[23] = 0xFF;
            Self { data }
        }
    }

    #[inline(always)]
    fn as_str(&self) -> &str {
        let tag = self.data[23];
        if tag <= 23 {
            unsafe {
                let slice = std::slice::from_raw_parts(self.data.as_ptr(), tag as usize);
                std::str::from_utf8_unchecked(slice)
            }
        } else {
            unsafe {
                let raw = usize::from_ne_bytes(self.data[0..8].try_into().unwrap_unchecked()) as *const u8;
                let len = usize::from_ne_bytes(self.data[8..16].try_into().unwrap_unchecked());
                let slice = std::slice::from_raw_parts(raw, len);
                std::str::from_utf8_unchecked(slice)
            }
        }
    }
}

impl std::borrow::Borrow<str> for SsoKey {
    #[inline(always)]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for SsoKey {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SsoKey {}

impl std::hash::Hash for SsoKey {
    #[inline(always)]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl Clone for SsoKey {
    #[inline]
    fn clone(&self) -> Self {
        Self::from_str(self.as_str())
    }
}

impl Drop for SsoKey {
    #[inline]
    fn drop(&mut self) {
        if self.data[23] == 0xFF {
            unsafe {
                let raw = usize::from_ne_bytes(self.data[0..8].try_into().unwrap_unchecked()) as *mut u8;
                let len = usize::from_ne_bytes(self.data[8..16].try_into().unwrap_unchecked());
                let slice = ptr::slice_from_raw_parts_mut(raw, len);
                drop(Box::from_raw(slice));
            }
        }
    }
}

pub struct CuneMap {
    inner: Rc<RefCell<MapInner<SsoKey>>>,
    val_size: usize,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_new(val_size: usize) -> *mut CuneMap {
    Box::into_raw(Box::new(CuneMap {
        inner: Rc::new(RefCell::new(MapInner {
            items: FastMap::default(),
            iter_count: 0,
            is_obj: false,
            heap_owners: 0,
        })),
        val_size,
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_new_obj() -> *mut CuneMap {
    let val_size = std::mem::size_of::<*mut c_void>();
    let inner = Rc::new(RefCell::new(MapInner {
        items: FastMap::default(),
        iter_count: 0,
        is_obj: true,
        heap_owners: 0,
    }));
    let key = Rc::as_ptr(&inner) as usize;
    let weak = Rc::downgrade(&inner);
    let _ = try_with_heap_cell(|cell| {
        if let Ok(mut heap) = cell.try_borrow_mut() {
            heap.obj_cols.insert(key, ObjColRef::Map(weak));
        }
    });
    Box::into_raw(Box::new(CuneMap { inner, val_size }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_heap_attach(m: *mut CuneMap) {
    if !m.is_null() {
        let mut st = unsafe { (*m).inner.borrow_mut() };
        st.heap_owners = st.heap_owners.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_heap_detach(m: *mut CuneMap) {
    if !m.is_null() {
        let mut st = unsafe { (*m).inner.borrow_mut() };
        st.heap_owners = st.heap_owners.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_clone(m: *mut CuneMap) -> *mut CuneMap {
    if m.is_null() {
        return ptr::null_mut();
    }
    let r = unsafe { &*m };
    Box::into_raw(Box::new(CuneMap {
        inner: Rc::clone(&r.inner),
        val_size: r.val_size,
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_free(m: *mut CuneMap) {
    if !m.is_null() {
        unsafe {
            let b = Box::from_raw(m);
            if Rc::strong_count(&b.inner) == 1 && b.inner.borrow().is_obj {
                let key = Rc::as_ptr(&b.inner) as usize;
                let _ = try_with_heap_cell(|cell| {
                    if let Ok(mut heap) = cell.try_borrow_mut() {
                        heap.obj_cols.remove(&key);
                    }
                });
            }
            drop(b);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_iter_enter(m: *mut CuneMap) {
    if m.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*m).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_iter_exit(m: *mut CuneMap) {
    if m.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*m).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_set_raw(m: *mut CuneMap, key: *const c_char, val: *const u8) {
    unsafe {
        let r = &*m;
        let k = cstr_to_str(key);
        let v = read_inline_val(val, r.val_size);
        let mut release_old: *mut CuneObjHeader = ptr::null_mut();
        let mut release_dup: *mut CuneObjHeader = ptr::null_mut();
        // Fast path: update existing entry without allocating a new `Box<str>` key.
        let hit = {
            let mut st = r.inner.borrow_mut();
            if st.iter_count > 0 {
                cune_panic(c"cannot mutate collection while iterating".as_ptr());
            }
            let is_obj = st.is_obj;
            if let Some(slot) = st.items.get_mut(k) {
                if is_obj {
                    let oldp = read_obj_ptr(slot);
                    let newp = read_obj_ptr(&v);
                    if oldp == newp {
                        release_dup = newp;
                    } else {
                        if !newp.is_null() && ((*newp).icnt_flags & FLAG_SHARED) == 0 {
                            icnt_inc(newp);
                            gc_write_barrier(newp);
                        }
                        *slot = v;
                        release_old = oldp;
                    }
                } else {
                    *slot = v;
                }
                true
            } else {
                false
            }
        };
        if !release_dup.is_null() {
            cune_release(release_dup.cast());
        }
        if !release_old.is_null() {
            cune_unlink_release(release_old.cast());
        }
        if !hit {
            map_set_entry(&r.inner, SsoKey::from_str(k), v);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_add_i64(m: *mut CuneMap, key: *const c_char, def: i64, delta: i64) -> i64 {
    unsafe {
        let r = &*m;
        let k = cstr_to_str(key);
        let mut st = r.inner.borrow_mut();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        if let Some(slot) = st.items.get_mut(k) {
            let old = i64::from_ne_bytes(*slot);
            *slot = old.wrapping_add(delta).to_ne_bytes();
            return old;
        }
        st.items.insert(SsoKey::from_str(k), def.wrapping_add(delta).to_ne_bytes());
        def
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_add_f64(m: *mut CuneMap, key: *const c_char, def: f64, delta: f64) -> f64 {
    unsafe {
        let r = &*m;
        let k = cstr_to_str(key);
        let mut st = r.inner.borrow_mut();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        if let Some(slot) = st.items.get_mut(k) {
            let old = f64::from_ne_bytes(*slot);
            *slot = (old + delta).to_ne_bytes();
            return old;
        }
        st.items.insert(SsoKey::from_str(k), (def + delta).to_ne_bytes());
        def
    }
}

thread_local! {
    static STREAM_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static SCRATCH_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_io_foreach_line_raw(
    path: *const c_char,
    cb: unsafe extern "C" fn(*mut c_void, *const c_char),
    ctx: *mut c_void,
    ok: *mut bool,
    err_out: *mut *const c_char,
) {
    if path.is_null() {
        if !ok.is_null() { unsafe { *ok = false }; }
        return;
    }
    let p = unsafe { CStr::from_ptr(path).to_string_lossy().into_owned() };
    let mut file = match fs::File::open(&p) {
        Ok(f) => f,
        Err(e) => {
            if !ok.is_null() { unsafe { *ok = false }; }
            if !err_out.is_null() { unsafe { *err_out = track_string(e.to_string()) }; }
            return;
        }
    };
    use std::io::Read;
    let mut chunk = vec![0u8; 64 * 1024];
    let mut pos = 0usize;
    let mut end = 0usize;
    STREAM_BUF.with(|cell| {
        let mut line_buf = cell.borrow_mut();
        loop {
            if pos >= end {
                pos = 0;
                end = match file.read(&mut chunk) {
                    Ok(n) => n,
                    Err(e) => {
                        if !ok.is_null() { unsafe { *ok = false }; }
                        if !err_out.is_null() { unsafe { *err_out = track_string(e.to_string()) }; }
                        return;
                    }
                };
                if end == 0 {
                    break;
                }
                with_str_state(|st| st.clear_str_cache());
            }
            let rem = end - pos;
            let nl = unsafe { memchr(chunk.as_ptr().add(pos).cast(), b'\n' as i32, rem) };
            if !nl.is_null() {
                let nl_off = (nl as usize) - (chunk.as_ptr() as usize);
                let mut line_end = nl_off;
                if line_end > pos && chunk[line_end - 1] == b'\r' {
                    line_end -= 1;
                }
                if std::str::from_utf8(&chunk[pos..line_end]).is_err() {
                    if !ok.is_null() { unsafe { *ok = false }; }
                    if !err_out.is_null() {
                        unsafe { *err_out = track_string("stream did not contain valid UTF-8".to_string()) };
                    }
                    return;
                }
                chunk[line_end] = 0;
                let line_ptr = unsafe { chunk.as_ptr().add(pos) as *const c_char };
                pos = nl_off + 1;
                unsafe { cb(ctx, line_ptr) };
                continue;
            }
            // Line spans chunk boundary: accumulate into `line_buf`.
            line_buf.clear();
            line_buf.extend_from_slice(&chunk[pos..end]);
            pos = end;
            loop {
                end = match file.read(&mut chunk) {
                    Ok(n) => n,
                    Err(e) => {
                        if !ok.is_null() { unsafe { *ok = false }; }
                        if !err_out.is_null() { unsafe { *err_out = track_string(e.to_string()) }; }
                        return;
                    }
                };
                if end == 0 {
                    pos = 0;
                    break;
                }
                with_str_state(|st| st.clear_str_cache());
                let nl2 = unsafe { memchr(chunk.as_ptr().cast(), b'\n' as i32, end) };
                if !nl2.is_null() {
                    let nl_off = (nl2 as usize) - (chunk.as_ptr() as usize);
                    line_buf.extend_from_slice(&chunk[..nl_off]);
                    pos = nl_off + 1;
                    break;
                }
                line_buf.extend_from_slice(&chunk[..end]);
            }
            if line_buf.last() == Some(&b'\r') {
                line_buf.pop();
            }
            if std::str::from_utf8(&line_buf).is_err() {
                if !ok.is_null() { unsafe { *ok = false }; }
                if !err_out.is_null() {
                    unsafe { *err_out = track_string("stream did not contain valid UTF-8".to_string()) };
                }
                return;
            }
            line_buf.push(0);
            unsafe { cb(ctx, line_buf.as_ptr() as *const c_char) };
        }
        if !ok.is_null() { unsafe { *ok = true }; }
    });
}

/// Split `s` by single-byte `sep` into a freshly allocated `[str]` array using a
/// thread-local scratch buffer (one memcpy per call, zero `STR_POOL` allocations per
/// field). The returned string pointers remain valid until the next call.
#[unsafe(no_mangle)]
pub extern "C" fn cune_str_split_scratch_new(s: *const c_char, sep: *const c_char) -> *mut CuneArr {
    let sep_bytes = if sep.is_null() { b"" } else { unsafe { CStr::from_ptr(sep).to_bytes() } };
    if sep_bytes.len() != 1 {
        return cune_str_split(s, sep);
    }
    let sep_b = sep_bytes[0];
    let s_bytes = if s.is_null() { b"" } else { unsafe { CStr::from_ptr(s).to_bytes() } };
    let ptr_sz = std::mem::size_of::<*const c_char>();
    let init_cap = if sep_bytes.len() == 1 && s_bytes.len() > 256 {
        if sep_bytes[0] == b'\n' {
            (s_bytes.len() / 48).clamp(8, 262_144)
        } else {
            (s_bytes.len() / 32).clamp(8, 65_536)
        }
    } else {
        8
    };
    let arr = cune_arr_new_cap(ptr_sz, init_cap);
    let a = unsafe { &mut *arr };
    SCRATCH_BUF.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let len = s_bytes.len();
        if scratch.capacity() < len + 1 {
            scratch.clear();
            scratch.reserve(len + 1);
        }
        let base = scratch.as_mut_ptr();
        unsafe {
            if len > 0 {
                ptr::copy_nonoverlapping(s_bytes.as_ptr(), base, len);
            }
            *base.add(len) = 0;
            scratch.set_len(len + 1);
            a.len = 0;
            split_single_byte_into_buf(base, len, sep_b, a);
        }
    });
    arr
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_get_raw(m: *mut CuneMap, key: *const c_char, out: *mut u8) -> bool {
    unsafe {
        let r = &*m;
        let k = cstr_to_str(key);
        let st = &*r.inner.as_ptr();
        if let Some(v) = st.items.get(k) {
            write_inline_val(out, v, r.val_size);
            true
        } else {
            false
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_has(m: *mut CuneMap, key: *const c_char) -> bool {
    unsafe { (&*(*m).inner.as_ptr()).items.contains_key(cstr_to_str(key)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_remove(m: *mut CuneMap, key: *const c_char) -> bool {
    unsafe { map_remove_entry(&(*m).inner, cstr_to_str(key)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_clear(m: *mut CuneMap) {
    if !m.is_null() {
        unsafe { map_clear_entries(&(*m).inner) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_len(m: *mut CuneMap) -> i64 {
    unsafe { (*m).inner.borrow().items.len() as i64 }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_keys(m: *mut CuneMap) -> *mut CuneArr {
    let arr = cune_arr_new(std::mem::size_of::<*const c_char>());
    unsafe {
        for k in (*m).inner.borrow().items.keys() {
            let p = track_cstr_bytes(k.as_str().as_bytes());
            cune_arr_push_raw(arr, (&p as *const *const c_char).cast());
        }
    }
    arr
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_values(m: *mut CuneMap) -> *mut CuneArr {
    if m.is_null() {
        return cune_arr_new(8);
    }
    unsafe { map_values_arr(&(*m).inner, (*m).val_size) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_visit(
    m: *mut CuneMap,
    cb: extern "C" fn(*mut CuneObjHeader, *mut c_void),
    ctx: *mut c_void,
) {
    if !m.is_null() {
        unsafe { map_visit_entries(&(*m).inner, cb, ctx) };
    }
}

#[derive(Clone, Copy)]
struct I64Slot {
    key: i64,
    val: [u8; 8],
}

/// Compact open-addressing table for `Map<int, V>`.
/// Keys and 8-byte values live side by side; control bytes are kept separately.
struct I64Map {
    slots: Vec<I64Slot>,
    ctrl: Vec<u8>,
    len: usize,
    tombstones: usize,
}

impl I64Map {
    const EMPTY: u8 = 0;
    const FULL: u8 = 1;
    const TOMB: u8 = 2;

    #[inline]
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            ctrl: Vec::new(),
            len: 0,
            tombstones: 0,
        }
    }

    #[inline(always)]
    fn hash_idx(key: i64, cap: usize) -> usize {
        let h = (key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (h >> (usize::BITS - cap.trailing_zeros())) as usize
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn find_slot(&self, key: i64) -> Option<usize> {
        let cap = self.ctrl.len();
        if cap == 0 {
            return None;
        }
        let mask = cap - 1;
        let mut i = Self::hash_idx(key, cap);
        loop {
            let c = unsafe { *self.ctrl.get_unchecked(i) };
            if c == Self::EMPTY {
                return None;
            }
            if c == Self::FULL && unsafe { self.slots.get_unchecked(i) }.key == key {
                return Some(i);
            }
            i = (i + 1) & mask;
        }
    }

    #[inline]
    fn get(&self, key: i64) -> Option<&[u8; 8]> {
        self.find_slot(key).map(|i| &self.slots[i].val)
    }

    #[inline]
    fn get_mut(&mut self, key: i64) -> Option<&mut [u8; 8]> {
        let i = self.find_slot(key)?;
        Some(unsafe { &mut self.slots.get_unchecked_mut(i).val })
    }

    #[inline(always)]
    fn insert_no_resize(&mut self, key: i64, val: [u8; 8]) -> Option<[u8; 8]> {
        let cap = self.ctrl.len();
        let mask = cap - 1;
        let mut i = Self::hash_idx(key, cap);
        let mut first_tomb = usize::MAX;
        loop {
            let c = unsafe { *self.ctrl.get_unchecked(i) };
            if c == Self::EMPTY {
                let dst = if first_tomb != usize::MAX {
                    self.tombstones -= 1;
                    first_tomb
                } else {
                    i
                };
                unsafe {
                    *self.ctrl.get_unchecked_mut(dst) = Self::FULL;
                    *self.slots.get_unchecked_mut(dst) = I64Slot { key, val };
                }
                self.len += 1;
                return None;
            }
            if c == Self::FULL && unsafe { self.slots.get_unchecked(i) }.key == key {
                let slot = unsafe { self.slots.get_unchecked_mut(i) };
                let old = slot.val;
                slot.val = val;
                return Some(old);
            }
            if c == Self::TOMB && first_tomb == usize::MAX {
                first_tomb = i;
            }
            i = (i + 1) & mask;
        }
    }

    #[cold]
    #[inline(never)]
    fn rehash(&mut self, new_cap: usize) {
        let old_ctrl = std::mem::replace(&mut self.ctrl, vec![0u8; new_cap]);
        let old_slots = std::mem::replace(
            &mut self.slots,
            vec![I64Slot { key: 0, val: [0; 8] }; new_cap],
        );
        self.len = 0;
        self.tombstones = 0;
        for (i, c) in old_ctrl.into_iter().enumerate() {
            if c == Self::FULL {
                let slot = old_slots[i];
                self.insert_no_resize(slot.key, slot.val);
            }
        }
    }

    #[inline]
    fn insert(&mut self, key: i64, val: [u8; 8]) -> Option<[u8; 8]> {
        let cap = self.ctrl.len();
        if cap == 0 {
            self.rehash(16);
        } else if self.len + 1 > cap - (cap >> 2) {
            self.rehash(cap * 2);
        } else if self.tombstones > 0 && self.len + self.tombstones >= cap - (cap >> 3) {
            self.rehash(cap);
        }
        self.insert_no_resize(key, val)
    }

    #[inline]
    fn remove(&mut self, key: i64) -> Option<[u8; 8]> {
        let i = self.find_slot(key)?;
        self.ctrl[i] = Self::TOMB;
        self.tombstones += 1;
        self.len -= 1;
        Some(self.slots[i].val)
    }

    #[inline]
    fn clear(&mut self) {
        for c in self.ctrl.iter_mut() {
            *c = Self::EMPTY;
        }
        self.len = 0;
        self.tombstones = 0;
    }

    #[inline]
    fn values(&self) -> impl Iterator<Item = &[u8; 8]> {
        self.slots
            .iter()
            .zip(self.ctrl.iter())
            .filter_map(|(s, &c)| if c == Self::FULL { Some(&s.val) } else { None })
    }
}

struct IMapInner {
    items: I64Map,
    iter_count: u32,
    is_obj: bool,
    heap_owners: u32,
}

impl Drop for IMapInner {
    fn drop(&mut self) {
        if self.is_obj {
            let old: Vec<*mut c_void> = self
                .items
                .values()
                .map(|bytes| read_obj_ptr(bytes).cast())
                .collect();
            self.items.clear();
            for p in old {
                unsafe { release_header(p, true) };
            }
        }
    }
}

fn imap_set_entry(
    inner: &Rc<RefCell<IMapInner>>,
    key: i64,
    val_bytes: [u8; 8],
) {
    let (release_old, release_dup) = {
        let mut st = inner.borrow_mut();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let is_obj = st.is_obj;
        let newp = if is_obj { read_obj_ptr(&val_bytes) } else { ptr::null_mut() };
        match st.items.insert(key, val_bytes) {
            Some(old_bytes) if is_obj => {
                let oldp = read_obj_ptr(&old_bytes);
                if oldp == newp {
                    (ptr::null_mut(), newp)
                } else {
                    if !newp.is_null() && unsafe { ((*newp).icnt_flags & FLAG_SHARED) == 0 } {
                        icnt_inc(newp);
                        gc_write_barrier(newp);
                    }
                    (oldp, ptr::null_mut())
                }
            }
            None if is_obj => {
                if !newp.is_null() && unsafe { ((*newp).icnt_flags & FLAG_SHARED) == 0 } {
                    icnt_inc(newp);
                    gc_write_barrier(newp);
                }
                (ptr::null_mut(), ptr::null_mut())
            }
            _ => (ptr::null_mut(), ptr::null_mut()),
        }
    };
    if !release_dup.is_null() {
        cune_release(release_dup.cast());
    }
    if !release_old.is_null() {
        unsafe { release_header(release_old.cast(), true) };
    }
}

fn imap_remove_entry(inner: &Rc<RefCell<IMapInner>>, key: i64) -> bool {
    let (removed, oldp) = {
        let mut st = inner.borrow_mut();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        match st.items.remove(key) {
            Some(old_bytes) => {
                let p = if st.is_obj { read_obj_ptr(&old_bytes) } else { ptr::null_mut() };
                (true, p)
            }
            None => (false, ptr::null_mut()),
        }
    };
    if !oldp.is_null() {
        unsafe { release_header(oldp.cast(), true) };
    }
    removed
}

fn imap_clear_entries(inner: &Rc<RefCell<IMapInner>>) {
    let old_ptrs: Vec<*mut c_void> = {
        let mut st = inner.borrow_mut();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let ptrs = if st.is_obj {
            st.items.values().map(|b| read_obj_ptr(b).cast()).collect()
        } else {
            Vec::new()
        };
        st.items.clear();
        ptrs
    };
    for p in old_ptrs {
        unsafe { release_header(p, true) };
    }
}

fn imap_values_arr(inner: &Rc<RefCell<IMapInner>>, val_size: usize) -> *mut CuneArr {
    let st = inner.borrow();
    if st.is_obj {
        let arr = cune_arr_new_obj();
        for bytes in st.items.values() {
            let p = read_obj_ptr(bytes).cast::<c_void>();
            cune_retain(p);
            cune_arr_push_raw(arr, (&p as *const *mut c_void).cast());
        }
        arr
    } else {
        let arr = cune_arr_new(val_size);
        for bytes in st.items.values() {
            if val_size <= bytes.len() {
                cune_arr_push_raw(arr, bytes.as_ptr());
            }
        }
        arr
    }
}

fn imap_visit_entries(
    inner: &Rc<RefCell<IMapInner>>,
    cb: extern "C" fn(*mut CuneObjHeader, *mut c_void),
    ctx: *mut c_void,
) {
    let st = inner.borrow();
    if !st.is_obj {
        return;
    }
    for bytes in st.items.values() {
        let p = read_obj_ptr(bytes);
        if !p.is_null() {
            cb(p, ctx);
        }
    }
}

pub struct CuneIMap {
    inner: Rc<RefCell<IMapInner>>,
    val_size: usize,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_new(val_size: usize) -> *mut CuneIMap {
    Box::into_raw(Box::new(CuneIMap {
        inner: Rc::new(RefCell::new(IMapInner {
            items: I64Map::new(),
            iter_count: 0,
            is_obj: false,
            heap_owners: 0,
        })),
        val_size,
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_new_obj() -> *mut CuneIMap {
    let val_size = std::mem::size_of::<*mut c_void>();
    let inner = Rc::new(RefCell::new(IMapInner {
        items: I64Map::new(),
        iter_count: 0,
        is_obj: true,
        heap_owners: 0,
    }));
    let key = Rc::as_ptr(&inner) as usize;
    let weak = Rc::downgrade(&inner);
    let _ = try_with_heap_cell(|cell| {
        if let Ok(mut heap) = cell.try_borrow_mut() {
            heap.obj_cols.insert(key, ObjColRef::IMap(weak));
        }
    });
    Box::into_raw(Box::new(CuneIMap { inner, val_size }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_heap_attach(m: *mut CuneIMap) {
    if !m.is_null() {
        let mut st = unsafe { (*m).inner.borrow_mut() };
        st.heap_owners = st.heap_owners.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_heap_detach(m: *mut CuneIMap) {
    if !m.is_null() {
        let mut st = unsafe { (*m).inner.borrow_mut() };
        st.heap_owners = st.heap_owners.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_clone(m: *mut CuneIMap) -> *mut CuneIMap {
    if m.is_null() {
        return ptr::null_mut();
    }
    let r = unsafe { &*m };
    Box::into_raw(Box::new(CuneIMap {
        inner: Rc::clone(&r.inner),
        val_size: r.val_size,
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_free(m: *mut CuneIMap) {
    if !m.is_null() {
        unsafe {
            let b = Box::from_raw(m);
            if Rc::strong_count(&b.inner) == 1 && b.inner.borrow().is_obj {
                let key = Rc::as_ptr(&b.inner) as usize;
                let _ = try_with_heap_cell(|cell| {
                    if let Ok(mut heap) = cell.try_borrow_mut() {
                        heap.obj_cols.remove(&key);
                    }
                });
            }
            drop(b);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_iter_enter(m: *mut CuneIMap) {
    if m.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*m).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_iter_exit(m: *mut CuneIMap) {
    if m.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*m).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_set_raw(m: *mut CuneIMap, key: i64, val: *const u8) {
    unsafe {
        let r = &*m;
        let v = read_inline_val(val, r.val_size);
        let st = &mut *r.inner.as_ptr();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        if !st.is_obj {
            st.items.insert(key, v);
        } else {
            imap_set_entry(&r.inner, key, v);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_add_i64(m: *mut CuneIMap, key: i64, def: i64, delta: i64) -> i64 {
    unsafe {
        let r = &*m;
        let st = &mut *r.inner.as_ptr();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        if let Some(slot) = st.items.get_mut(key) {
            let old = i64::from_ne_bytes(*slot);
            *slot = old.wrapping_add(delta).to_ne_bytes();
            old
        } else {
            st.items.insert(key, def.wrapping_add(delta).to_ne_bytes());
            def
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_add_f64(m: *mut CuneIMap, key: i64, def: f64, delta: f64) -> f64 {
    unsafe {
        let r = &*m;
        let st = &mut *r.inner.as_ptr();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        if let Some(slot) = st.items.get_mut(key) {
            let old = f64::from_ne_bytes(*slot);
            *slot = (old + delta).to_ne_bytes();
            old
        } else {
            st.items.insert(key, (def + delta).to_ne_bytes());
            def
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_get_raw(m: *mut CuneIMap, key: i64, out: *mut u8) -> bool {
    unsafe {
        let r = &*m;
        let st = &*r.inner.as_ptr();
        if let Some(v) = st.items.get(key) {
            if r.val_size == 8 {
                (out as *mut u64).write_unaligned(u64::from_ne_bytes(*v));
            } else {
                write_inline_val(out, v, r.val_size);
            }
            true
        } else {
            false
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_get_i64(m: *mut CuneIMap, key: i64) -> i64 {
    unsafe {
        let r = &*m;
        let st = &*r.inner.as_ptr();
        if let Some(slot) = st.items.find_slot(key) {
            let v = st.items.slots.get_unchecked(slot).val;
            i64::from_ne_bytes(v)
        } else {
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_set_i64(m: *mut CuneIMap, key: i64, val: i64) {
    unsafe {
        let r = &*m;
        let st = &mut *r.inner.as_ptr();
        if st.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let v = val.to_ne_bytes();
        if !st.is_obj {
            st.items.insert(key, v);
        } else {
            imap_set_entry(&r.inner, key, v);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_has(m: *mut CuneIMap, key: i64) -> bool {
    unsafe { (&*(*m).inner.as_ptr()).items.find_slot(key).is_some() }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_remove(m: *mut CuneIMap, key: i64) -> bool {
    unsafe { imap_remove_entry(&(*m).inner, key) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_clear(m: *mut CuneIMap) {
    if !m.is_null() {
        unsafe { imap_clear_entries(&(*m).inner) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_len(m: *mut CuneIMap) -> i64 {
    unsafe { (&*(*m).inner.as_ptr()).items.len() as i64 }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_keys(m: *mut CuneIMap) -> *mut CuneArr {
    let arr = cune_arr_new(std::mem::size_of::<i64>());
    unsafe {
        let st = &*(*m).inner.as_ptr();
        for (slot, &c) in st.items.slots.iter().zip(st.items.ctrl.iter()) {
            if c == I64Map::FULL {
                let k = slot.key;
                cune_arr_push_raw(arr, (&k as *const i64).cast());
            }
        }
    }
    arr
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_values(m: *mut CuneIMap) -> *mut CuneArr {
    if m.is_null() {
        return cune_arr_new(8);
    }
    unsafe { imap_values_arr(&(*m).inner, (*m).val_size) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_visit(
    m: *mut CuneIMap,
    cb: extern "C" fn(*mut CuneObjHeader, *mut c_void),
    ctx: *mut c_void,
) {
    if !m.is_null() {
        unsafe { imap_visit_entries(&(*m).inner, cb, ctx) };
    }
}

// ── Reference HashSet (no CoW) ──────────────────────────────────────────────

struct SetInner<T> {
    items: HashSet<T, FastBuildHasher>,
    iter_count: u32,
}

pub struct CuneSet {
    inner: Rc<RefCell<SetInner<SsoKey>>>,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_new() -> *mut CuneSet {
    Box::into_raw(Box::new(CuneSet {
        inner: Rc::new(RefCell::new(SetInner {
            items: HashSet::default(),
            iter_count: 0,
        })),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_clone(s: *mut CuneSet) -> *mut CuneSet {
    if s.is_null() {
        return ptr::null_mut();
    }
    let r = unsafe { &*s };
    Box::into_raw(Box::new(CuneSet {
        inner: Rc::clone(&r.inner),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_free(s: *mut CuneSet) {
    if !s.is_null() {
        unsafe { drop(Box::from_raw(s)) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_iter_enter(s: *mut CuneSet) {
    if s.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_iter_exit(s: *mut CuneSet) {
    if s.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_add(s: *mut CuneSet, val: *const c_char) {
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let k = cstr_to_str(val);
        if !inner.items.contains(k) {
            inner.items.insert(SsoKey::from_str(k));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_remove(s: *mut CuneSet, val: *const c_char) -> bool {
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.remove(cstr_to_str(val))
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_contains(s: *mut CuneSet, val: *const c_char) -> bool {
    unsafe { (*s).inner.borrow().items.contains(cstr_to_str(val)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_len(s: *mut CuneSet) -> i64 {
    unsafe { (*s).inner.borrow().items.len() as i64 }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_clear(s: *mut CuneSet) {
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.clear();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_union(a: *mut CuneSet, b: *mut CuneSet) -> *mut CuneSet {
    let items: HashSet<SsoKey, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.union(&(*b).inner.borrow().items).cloned().collect()
    };
    Box::into_raw(Box::new(CuneSet { inner: Rc::new(RefCell::new(SetInner { items, iter_count: 0 })) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_intersect(a: *mut CuneSet, b: *mut CuneSet) -> *mut CuneSet {
    let items: HashSet<SsoKey, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.intersection(&(*b).inner.borrow().items).cloned().collect()
    };
    Box::into_raw(Box::new(CuneSet { inner: Rc::new(RefCell::new(SetInner { items, iter_count: 0 })) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_diff(a: *mut CuneSet, b: *mut CuneSet) -> *mut CuneSet {
    let items: HashSet<SsoKey, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.difference(&(*b).inner.borrow().items).cloned().collect()
    };
    Box::into_raw(Box::new(CuneSet { inner: Rc::new(RefCell::new(SetInner { items, iter_count: 0 })) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_values(s: *mut CuneSet) -> *mut CuneArr {
    let arr = cune_arr_new(std::mem::size_of::<*const c_char>());
    unsafe {
        for v in (*s).inner.borrow().items.iter() {
            let p = track_cstr_bytes(v.as_str().as_bytes());
            cune_arr_push_raw(arr, (&p as *const *const c_char).cast());
        }
    }
    arr
}

pub struct CuneISet {
    inner: Rc<RefCell<SetInner<i64>>>,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_new() -> *mut CuneISet {
    Box::into_raw(Box::new(CuneISet {
        inner: Rc::new(RefCell::new(SetInner {
            items: HashSet::default(),
            iter_count: 0,
        })),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_clone(s: *mut CuneISet) -> *mut CuneISet {
    if s.is_null() {
        return ptr::null_mut();
    }
    let r = unsafe { &*s };
    Box::into_raw(Box::new(CuneISet {
        inner: Rc::clone(&r.inner),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_free(s: *mut CuneISet) {
    if !s.is_null() {
        unsafe { drop(Box::from_raw(s)) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_iter_enter(s: *mut CuneISet) {
    if s.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_iter_exit(s: *mut CuneISet) {
    if s.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_add(s: *mut CuneISet, val: i64) {
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.insert(val);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_remove(s: *mut CuneISet, val: i64) -> bool {
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.remove(&val)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_contains(s: *mut CuneISet, val: i64) -> bool {
    unsafe { (*s).inner.borrow().items.contains(&val) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_len(s: *mut CuneISet) -> i64 {
    unsafe { (*s).inner.borrow().items.len() as i64 }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_clear(s: *mut CuneISet) {
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.clear();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_union(a: *mut CuneISet, b: *mut CuneISet) -> *mut CuneISet {
    let items: HashSet<i64, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.union(&(*b).inner.borrow().items).copied().collect()
    };
    Box::into_raw(Box::new(CuneISet { inner: Rc::new(RefCell::new(SetInner { items, iter_count: 0 })) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_intersect(a: *mut CuneISet, b: *mut CuneISet) -> *mut CuneISet {
    let items: HashSet<i64, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.intersection(&(*b).inner.borrow().items).copied().collect()
    };
    Box::into_raw(Box::new(CuneISet { inner: Rc::new(RefCell::new(SetInner { items, iter_count: 0 })) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_diff(a: *mut CuneISet, b: *mut CuneISet) -> *mut CuneISet {
    let items: HashSet<i64, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.difference(&(*b).inner.borrow().items).copied().collect()
    };
    Box::into_raw(Box::new(CuneISet { inner: Rc::new(RefCell::new(SetInner { items, iter_count: 0 })) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_iset_values(s: *mut CuneISet) -> *mut CuneArr {
    let arr = cune_arr_new(std::mem::size_of::<i64>());
    unsafe {
        for &v in (*s).inner.borrow().items.iter() {
            cune_arr_push_raw(arr, (&v as *const i64).cast());
        }
    }
    arr
}

fn canon_f64_bits(v: f64) -> u64 {
    if v.is_nan() {
        f64::NAN.to_bits()
    } else if v == 0.0 {
        0.0f64.to_bits() // normalizes -0.0
    } else {
        v.to_bits()
    }
}

pub struct CuneFSet {
    inner: Rc<RefCell<SetInner<u64>>>,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_new() -> *mut CuneFSet {
    Box::into_raw(Box::new(CuneFSet {
        inner: Rc::new(RefCell::new(SetInner {
            items: HashSet::default(),
            iter_count: 0,
        })),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_clone(s: *mut CuneFSet) -> *mut CuneFSet {
    if s.is_null() {
        return ptr::null_mut();
    }
    let r = unsafe { &*s };
    Box::into_raw(Box::new(CuneFSet {
        inner: Rc::clone(&r.inner),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_free(s: *mut CuneFSet) {
    if !s.is_null() {
        unsafe { drop(Box::from_raw(s)) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_iter_enter(s: *mut CuneFSet) {
    if s.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_iter_exit(s: *mut CuneFSet) {
    if s.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_add(s: *mut CuneFSet, val: f64) {
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.insert(canon_f64_bits(val));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_remove(s: *mut CuneFSet, val: f64) -> bool {
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.remove(&canon_f64_bits(val))
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_contains(s: *mut CuneFSet, val: f64) -> bool {
    unsafe { (*s).inner.borrow().items.contains(&canon_f64_bits(val)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_len(s: *mut CuneFSet) -> i64 {
    unsafe { (*s).inner.borrow().items.len() as i64 }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_clear(s: *mut CuneFSet) {
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.clear();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_union(a: *mut CuneFSet, b: *mut CuneFSet) -> *mut CuneFSet {
    let items: HashSet<u64, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.union(&(*b).inner.borrow().items).copied().collect()
    };
    Box::into_raw(Box::new(CuneFSet { inner: Rc::new(RefCell::new(SetInner { items, iter_count: 0 })) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_intersect(a: *mut CuneFSet, b: *mut CuneFSet) -> *mut CuneFSet {
    let items: HashSet<u64, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.intersection(&(*b).inner.borrow().items).copied().collect()
    };
    Box::into_raw(Box::new(CuneFSet { inner: Rc::new(RefCell::new(SetInner { items, iter_count: 0 })) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_diff(a: *mut CuneFSet, b: *mut CuneFSet) -> *mut CuneFSet {
    let items: HashSet<u64, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.difference(&(*b).inner.borrow().items).copied().collect()
    };
    Box::into_raw(Box::new(CuneFSet { inner: Rc::new(RefCell::new(SetInner { items, iter_count: 0 })) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_fset_values(s: *mut CuneFSet) -> *mut CuneArr {
    let arr = cune_arr_new(std::mem::size_of::<f64>());
    unsafe {
        for &bits in (*s).inner.borrow().items.iter() {
            let v = f64::from_bits(bits);
            cune_arr_push_raw(arr, (&v as *const f64).cast());
        }
    }
    arr
}

struct OSetInner {
    items: HashSet<usize, FastBuildHasher>,
    iter_count: u32,
    heap_owners: u32,
}

impl Drop for OSetInner {
    fn drop(&mut self) {
        let old: Vec<usize> = self.items.drain().collect();
        for p in old {
            unsafe { release_header(p as *mut c_void, true) };
        }
    }
}

pub struct CuneOSet {
    inner: Rc<RefCell<OSetInner>>,
}

fn register_oset(inner: &Rc<RefCell<OSetInner>>) {
    let key = Rc::as_ptr(inner) as usize;
    let weak = Rc::downgrade(inner);
    let _ = try_with_heap_cell(|cell| {
        if let Ok(mut heap) = cell.try_borrow_mut() {
            heap.obj_cols.insert(key, ObjColRef::OSet(weak));
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_new() -> *mut CuneOSet {
    let inner = Rc::new(RefCell::new(OSetInner {
        items: HashSet::default(),
        iter_count: 0,
        heap_owners: 0,
    }));
    register_oset(&inner);
    Box::into_raw(Box::new(CuneOSet { inner }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_heap_attach(s: *mut CuneOSet) {
    if !s.is_null() {
        let mut st = unsafe { (*s).inner.borrow_mut() };
        st.heap_owners = st.heap_owners.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_heap_detach(s: *mut CuneOSet) {
    if !s.is_null() {
        let mut st = unsafe { (*s).inner.borrow_mut() };
        st.heap_owners = st.heap_owners.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_clone(s: *mut CuneOSet) -> *mut CuneOSet {
    if s.is_null() {
        return ptr::null_mut();
    }
    let r = unsafe { &*s };
    Box::into_raw(Box::new(CuneOSet {
        inner: Rc::clone(&r.inner),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_free(s: *mut CuneOSet) {
    if !s.is_null() {
        unsafe {
            let b = Box::from_raw(s);
            if Rc::strong_count(&b.inner) == 1 {
                let key = Rc::as_ptr(&b.inner) as usize;
                let _ = try_with_heap_cell(|cell| {
                    if let Ok(mut heap) = cell.try_borrow_mut() {
                        heap.obj_cols.remove(&key);
                    }
                });
            }
            drop(b);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_iter_enter(s: *mut CuneOSet) {
    if s.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_add(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_iter_exit(s: *mut CuneOSet) {
    if s.is_null() {
        return;
    }
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        inner.iter_count = inner.iter_count.saturating_sub(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_add(s: *mut CuneOSet, val: *mut c_void) {
    let dup = unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let key = val as usize;
        if inner.items.insert(key) {
            if !val.is_null() && ((*(val as *mut CuneObjHeader)).icnt_flags & FLAG_SHARED) == 0 {
                icnt_inc(val as *mut CuneObjHeader);
                gc_write_barrier(val as *mut CuneObjHeader);
            }
            false
        } else {
            true
        }
    };
    if dup {
        cune_release(val);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_remove(s: *mut CuneOSet, val: *mut c_void) -> bool {
    let removed = unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.remove(&(val as usize))
    };
    if removed {
        unsafe { release_header(val, true) };
    }
    removed
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_clear(s: *mut CuneOSet) {
    let old: Vec<usize> = unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.drain().collect()
    };
    for p in old {
        unsafe { release_header(p as *mut c_void, true) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_visit(
    s: *mut CuneOSet,
    cb: extern "C" fn(*mut CuneObjHeader, *mut c_void),
    ctx: *mut c_void,
) {
    if s.is_null() {
        return;
    }
    unsafe {
        let inner = (*s).inner.borrow();
        for &p in inner.items.iter() {
            let h = p as *mut CuneObjHeader;
            if !h.is_null() {
                cb(h, ctx);
            }
        }
    }
}

fn oset_build_from(keys: HashSet<usize, FastBuildHasher>) -> *mut CuneOSet {
    for &p in &keys {
        let ptrv = p as *mut c_void;
        if !ptrv.is_null() {
            cune_retain(ptrv);
            unsafe {
                if ((*(ptrv as *mut CuneObjHeader)).icnt_flags & FLAG_SHARED) == 0 {
                    icnt_inc(ptrv as *mut CuneObjHeader);
                }
            }
        }
    }
    let inner = Rc::new(RefCell::new(OSetInner { items: keys, iter_count: 0, heap_owners: 0 }));
    register_oset(&inner);
    Box::into_raw(Box::new(CuneOSet { inner }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_union(a: *mut CuneOSet, b: *mut CuneOSet) -> *mut CuneOSet {
    let keys: HashSet<usize, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.union(&(*b).inner.borrow().items).copied().collect()
    };
    oset_build_from(keys)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_intersect(a: *mut CuneOSet, b: *mut CuneOSet) -> *mut CuneOSet {
    let keys: HashSet<usize, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.intersection(&(*b).inner.borrow().items).copied().collect()
    };
    oset_build_from(keys)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_diff(a: *mut CuneOSet, b: *mut CuneOSet) -> *mut CuneOSet {
    let keys: HashSet<usize, FastBuildHasher> = unsafe {
        (*a).inner.borrow().items.difference(&(*b).inner.borrow().items).copied().collect()
    };
    oset_build_from(keys)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_contains(s: *mut CuneOSet, val: *mut c_void) -> bool {
    unsafe { (*s).inner.borrow().items.contains(&(val as usize)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_len(s: *mut CuneOSet) -> i64 {
    unsafe { (*s).inner.borrow().items.len() as i64 }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_values(s: *mut CuneOSet) -> *mut CuneArr {
    let arr = cune_arr_new_obj();
    unsafe {
        let inner = (*s).inner.borrow();
        for &p in inner.items.iter() {
            let ptrv = p as *mut c_void;
            cune_retain(ptrv);
            cune_arr_push_raw(arr, (&ptrv as *const *mut c_void).cast());
        }
    }
    arr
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
    static STDIN_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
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

fn fs_read_direct(p: &str) -> std::io::Result<*const c_char> {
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
fn fs_lines_read_chunk(it: &mut CuneFileLines) -> Option<(*const u8, usize)> {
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

const CHAN_SLOT_MASK: u32 = 3;
const CHAN_SLOT_EMPTY: u32 = 0;
const CHAN_SLOT_WRITING: u32 = 1;
const CHAN_SLOT_FULL: u32 = 2;
const CHAN_SLOT_READING: u32 = 3;
const CHAN_SLOW_NONEMPTY: u32 = 4;
const CHAN_CLOSED: u32 = 8;
const CHAN_SLOW_ONLY: u32 = 16;
const CHAN_WAITER_ONE: u32 = 32;
const CHAN_FAST_SEND_BLOCK_MASK: u32 =
    CHAN_SLOT_MASK | CHAN_SLOW_NONEMPTY | CHAN_CLOSED | CHAN_SLOW_ONLY;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[inline]
fn futex_wait_private(atom: &AtomicU32, expected: u32) {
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
fn futex_wake_private(atom: &AtomicU32, count: i32) {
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
fn futex_wait_private(_atom: &AtomicU32, _expected: u32) {
    thread::yield_now();
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
#[inline]
fn futex_wake_private(_atom: &AtomicU32, _count: i32) {}

struct ChanSlow {
    /// Small scalar elements (<= 8 bytes) when spilling past the inline baton slot or in SLOW_ONLY mode.
    inline: VecDeque<u64>,
    queue: VecDeque<Vec<u8>>,
    closed: bool,
    /// 0 = unbounded; otherwise a bounded queue with this capacity (implies `CHAN_SLOW_ONLY`).
    cap: usize,
    /// Updated and checked only while holding `mu` so skips of `notify_*` never miss a sleeping waiter.
    recv_waiters: usize,
    send_waiters: usize,
}

/// Lock-free single-word Linux futex baton channel (`cap == 0`, `elem_size <= 8`, non-str),
/// spilling bursty depth (`len > 1`), bounded (`cap > 0`), wide (`elem_size > 8`), and string
/// channels into `mu` + `Condvar`.
#[repr(C, align(64))]
struct ChanInner {
    state: AtomicU32,
    slot: std::cell::UnsafeCell<u64>,
    mu: Mutex<ChanSlow>,
    not_empty: Condvar,
    not_full: Condvar,
    elem_size: usize,
    is_obj: bool,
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
fn chan_sync_token(inner: &ChanInner) -> *const c_void {
    (inner as *const ChanInner) as *const c_void
}

/// Distinct TSan token modeling happens-before of the uninstrumented Rust `Mutex<ChanSlow>`.
#[inline]
fn chan_mu_token(inner: &ChanInner) -> *const c_void {
    ((inner as *const ChanInner) as usize).wrapping_add(1) as *const c_void
}

#[inline]
fn lock_chan_mu(inner: &ChanInner) -> std::sync::MutexGuard<'_, ChanSlow> {
    let g = inner.mu.lock().unwrap();
    if tsan_hooks().0.is_some() {
        tsan_acquire(chan_mu_token(inner));
    }
    g
}

#[inline]
fn unlock_chan_mu(inner: &ChanInner, g: std::sync::MutexGuard<'_, ChanSlow>) {
    if tsan_hooks().1.is_some() {
        tsan_release(chan_mu_token(inner));
    }
    drop(g);
}

#[inline]
fn wait_not_empty<'a>(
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
fn wait_not_full<'a>(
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
fn chan_len(st: &ChanSlow) -> usize {
    st.inline.len() + st.queue.len()
}

/// Permanently transitions a channel to `CHAN_SLOW_ONLY` (caller must hold `mu`).
/// Moves any in-flight `slot` value to the front of `st.inline` to preserve strict FIFO.
/// Returns `true` if the caller should call `futex_wake_private(&inner.state, i32::MAX)` after unlocking.
fn transition_to_slow_only(inner: &ChanInner, st: &mut ChanSlow) -> bool {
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
fn chan_new_impl(elem_size: usize, is_obj: bool, cap: usize) -> *mut CuneChan {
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
fn chan_send_u64(inner: &ChanInner, val: u64) {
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

fn chan_send_u64_slow(inner: &ChanInner, val: u64) {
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

fn chan_recv_u64_slow_only(inner: &ChanInner) -> Option<u64> {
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
fn chan_recv_u64(inner: &ChanInner) -> Option<u64> {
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

fn par_workers(len: usize) -> usize {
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

fn read_str_arr(a: *mut CuneArr) -> Vec<String> {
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

static MONO_ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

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
    static RNG_STATE: std::cell::Cell<u64> = std::cell::Cell::new({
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

fn next_u64() -> u64 {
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
const RTLD_LAZY: i32 = 1;

static FFI_LIBS: std::sync::OnceLock<Mutex<HashMap<String, usize>>> = std::sync::OnceLock::new();

#[cfg(unix)]
fn ffi_dlopen_candidates(lib: &str) -> Vec<String> {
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
fn ffi_resolve_sym_result(lib: &str, sym: &str) -> Result<*mut c_void, String> {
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
fn ffi_resolve_sym_result(lib: &str, sym: &str) -> Result<*mut c_void, String> {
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
