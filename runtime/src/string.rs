//! String pool, strings, and formatting.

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

use crate::memory::*;
use crate::collections::*;
use crate::io::*;
use crate::ffi::*;


// ── Single-threaded fast path ──────────────────────────────────────────────
// Programs that never use `spawn`/`.parMap`/`Channel` mark themselves as
// single-threaded at startup; runtime state then lives in plain globals instead
// of thread-local storage (cheaper on every call). Multi-threaded programs keep
// using the thread-local paths below.
pub(crate) static SINGLE_THREADED: AtomicBool = AtomicBool::new(false);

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
pub(crate) unsafe fn cstr_ascii_finish<'a>(bytes: *const u8, len: usize, non_ascii: bool) -> (&'a str, bool) {
    let slice = unsafe { std::slice::from_raw_parts(bytes, len) };
    if !non_ascii {
        (unsafe { std::str::from_utf8_unchecked(slice) }, true)
    } else {
        (std::str::from_utf8(slice).unwrap_or(""), false)
    }
}

#[inline]
pub(crate) unsafe fn cstr_to_str_ascii<'a>(p: *const c_char) -> (&'a str, bool) {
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
pub(crate) unsafe fn cstr_to_str<'a>(p: *const c_char) -> &'a str {
    unsafe { cstr_to_str_ascii(p).0 }
}

/// Copy `len` bytes with an inline fixed-width ladder for short spans, avoiding
/// libc `memcpy` call overhead in hot string paths.
#[inline(always)]
pub(crate) unsafe fn copy_bytes(dst: *mut u8, src: *const u8, len: usize) {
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

pub(crate) const STR_ARENA_CHUNK: usize = 64 * 1024;
pub(crate) const STR_ARENA_MAX_SPARE: usize = 4;

pub(crate) struct StrArena {
    /// Fixed-capacity byte chunks. Never reallocated once handed out, so every
    /// returned `*const c_char` stays pinned until `reset` or `free_all`.
    pub(crate) chunks: Vec<Vec<u8>>,
    /// Retired `grow_buf` allocations that may still back live strings.
    /// Never rewound or reused by `reset`; freed only on `free_all`.
    pub(crate) pinned_chunks: Vec<Vec<u8>>,
    pub(crate) cur_chunk: usize,
    pub(crate) cur_off: usize,
    /// Conservative [lo, hi) address range of all arena chunks (O(1) membership test).
    pub(crate) lo: usize,
    pub(crate) hi: usize,
    /// Reusable `StrBuf` headers for string interpolation/builders.
    pub(crate) buf_spare: Vec<Box<StrBuf>>,
    /// Strings that escape a resetting loop are copied here; never rewound by `reset`.
    pub(crate) persist_chunks: Vec<Vec<u8>>,
    pub(crate) persist_off: usize,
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
            persist_chunks: Vec::new(),
            persist_off: 0,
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
    pub(crate) fn alloc_region(&mut self, total: usize) -> *mut u8 {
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
        self.persist_chunks.clear();
        self.persist_off = 0;
        self.cur_chunk = 0;
        self.cur_off = 0;
        self.lo = usize::MAX;
        self.hi = 0;
    }

    /// Allocate a null-terminated copy that survives `reset`.
    fn alloc_persist_bytes(&mut self, src: &[u8]) -> *const c_char {
        if src.is_empty() {
            return ascii_char_ptr(0);
        }
        let need = src.len() + 1;
        let aligned_need = (need + 15) & !15;
        let chunk_idx = loop {
            if let Some(chunk) = self.persist_chunks.last() {
                if chunk.capacity() - self.persist_off >= aligned_need {
                    break self.persist_chunks.len() - 1;
                }
            }
            let alloc_cap = aligned_need.max(STR_ARENA_CHUNK);
            self.persist_chunks.push(Vec::with_capacity(alloc_cap));
            self.persist_off = 0;
            break self.persist_chunks.len() - 1;
        };
        let chunk = &mut self.persist_chunks[chunk_idx];
        unsafe {
            let dst = chunk.as_mut_ptr().add(self.persist_off);
            if !src.is_empty() {
                copy_bytes(dst, src.as_ptr(), src.len());
            }
            *dst.add(src.len()) = 0;
            self.persist_off += aligned_need;
            dst as *const c_char
        }
    }

    #[inline(always)]
    fn contains_addr(&self, addr: usize) -> bool {
        addr >= self.lo && addr < self.hi
    }
}

pub(crate) const STR_CACHE_SLOTS: usize = 256;

pub(crate) struct StrState {
    pub(crate) arena: RefCell<StrArena>,
    /// Direct-mapped cache of `(ptr, meta)`; `meta` packs
    /// `(generation << 32) | (byte_len << 1) | is_ascii`.
    pub(crate) last_info: [std::cell::Cell<(usize, u64)>; STR_CACHE_SLOTS],
    pub(crate) arena_mask: [std::cell::Cell<u64>; STR_CACHE_SLOTS / 64],
    /// Lengths of binary strings from `fs.readRaw` (which may contain NUL bytes and
    /// therefore cannot be rescanned with C-string semantics after a cache eviction).
    pub(crate) raw_lens: std::cell::RefCell<Vec<(usize, usize)>>,
    pub(crate) cache_gen: std::cell::Cell<u32>,
    pub(crate) last_owned_epoch: std::cell::Cell<u32>,
    /// Last string produced by in-place concatenation (`cune_str_cat_unique`).
    pub(crate) grow_ptr: std::cell::Cell<usize>,
    pub(crate) grow_len: std::cell::Cell<usize>,
    pub(crate) grow_cap: std::cell::Cell<usize>,
    /// Dedicated `realloc`-backed buffer for the active growing string once it
    /// leaves the arena tail, avoiding dead power-of-two chunks pinned in the arena.
    pub(crate) grow_buf: RefCell<Option<Vec<u8>>>,
}

#[inline]
pub(crate) fn str_cache_slot(addr: usize) -> usize {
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
    pub(crate) fn cache_set(&self, addr: usize, len: usize, ascii: bool) {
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
    pub(crate) fn cache_set_arena(&self, addr: usize, len: usize, ascii: bool) {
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
    pub(crate) fn clear_str_cache(&self) {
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
    pub(crate) fn register_raw(&self, addr: usize, len: usize) {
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
    pub(crate) fn invalidate_str_cache(&self, addr: usize) {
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
    pub(crate) static STR_STATE: StrState = const { StrState::new() };
    pub(crate) static ARGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct SyncStrState(StrState);
unsafe impl Send for SyncStrState {}
unsafe impl Sync for SyncStrState {}
pub(crate) static SINGLE_STR_STATE: SyncStrState = SyncStrState(StrState::new());

#[inline(always)]
pub(crate) fn with_str_state<R>(f: impl FnOnce(&StrState) -> R) -> R {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        return f(&SINGLE_STR_STATE.0);
    }
    STR_STATE.with(f)
}

#[inline]
pub(crate) fn with_arena<R>(f: impl FnOnce(&mut StrArena) -> R) -> R {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        return f(unsafe { &mut *SINGLE_STR_STATE.0.arena.as_ptr() });
    }
    with_str_state(|st| f(&mut st.arena.borrow_mut()))
}

#[inline]
pub(crate) fn with_arena_ref<R>(f: impl FnOnce(&StrArena) -> R) -> R {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        return f(unsafe { &*SINGLE_STR_STATE.0.arena.as_ptr() });
    }
    with_str_state(|st| f(&st.arena.borrow()))
}

#[inline(always)]
pub(crate) fn with_str_arena<R>(f: impl FnOnce(&StrState, &mut StrArena) -> R) -> R {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        let st = &SINGLE_STR_STATE.0;
        return f(st, unsafe { &mut *st.arena.as_ptr() });
    }
    STR_STATE.with(|st| f(st, &mut st.arena.borrow_mut()))
}

#[cold]
#[inline(never)]
pub(crate) fn cstr_to_str_cache_miss(st: &StrState, addr: usize, ptr: *const c_char) -> (&'static str, bool) {
    let (s, ascii) = unsafe { cstr_to_str_ascii(ptr) };
    st.cache_set(addr, s.len(), ascii);
    (s, ascii)
}

#[inline]
pub(crate) unsafe fn cstr_info_in(st: &StrState, ptr: *const c_char) -> (usize, bool) {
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
pub(crate) unsafe fn cstr_to_str_cached(ptr: *const c_char) -> (&'static str, bool) {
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
pub(crate) fn str_char_code_slow(st: &StrState, ptr: *const c_char, idx: i64) -> u32 {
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
pub(crate) fn str_char_code_in(st: &StrState, ptr: *const c_char, idx: i64) -> u32 {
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
pub(crate) fn track_string(s: String) -> *const c_char {
    track_bytes(s.as_bytes())
}

#[inline]
pub(crate) fn track_bytes(src: &[u8]) -> *const c_char {
    with_arena(|arena| arena.alloc_bytes(src))
}

/// For byte slices known to come from a C string (never contain NUL).
#[inline]
pub(crate) fn track_cstr_bytes(src: &[u8]) -> *const c_char {
    with_arena(|arena| arena.alloc_bytes_no_nul(src))
}

/// Copy a string that lives in the resettable string arena into the persistent
/// arena, so an enclosing loop can rewind its temporary strings. Static strings,
/// owned strings and already-persistent strings are returned unchanged.
#[unsafe(no_mangle)]
pub extern "C" fn cune_str_persist(s: *const c_char) -> *const c_char {
    if s.is_null() {
        return s;
    }
    with_str_arena(|st, arena| {
        if !arena.owns_mut_ptr(s as *const u8) {
            return s;
        }
        let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
        let out = arena.alloc_persist_bytes(bytes);
        st.cache_set_arena(out as usize, bytes.len(), bytes.is_ascii());
        out
    })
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
    pub(crate) fn push_bytes_slow(&mut self, src: &[u8]) {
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

pub(crate) static DIGIT_PAIRS: [u8; 200] = {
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
pub(crate) fn cstr_len_fast(p: *const c_char) -> usize {
    if p.is_null() {
        return 0;
    }
    let start = std::ptr::addr_of!(CUNE_ASCII_CHARS) as usize;
    let addr = p as usize;
    let off = addr.wrapping_sub(start);
    if off < 128 * 2 && (off & 1) == 0 {
        return if off == 0 { 0 } else { 1 };
    }
    unsafe { strlen(p) }
}

#[inline(always)]
pub(crate) fn cat_unique_slices(a: *const c_char, b1: &[u8], b2: &[u8]) -> *const c_char {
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
pub(crate) fn fmt_i64_start(v: i64, out: &mut [u8; 20]) -> usize {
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
pub(crate) static OWNED_STR_EPOCH: AtomicU32 = AtomicU32::new(1);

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
pub(crate) unsafe fn cstr_eq_raw(a: *const c_char, b: *const c_char) -> bool {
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
pub(crate) unsafe fn cstr_cmp_raw(a: *const c_char, b: *const c_char) -> i32 {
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

#[unsafe(no_mangle)]
pub static CUNE_ASCII_CHARS: [[u8; 2]; 256] = {
    let mut t = [[0u8; 2]; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = [i as u8, 0];
        i += 1;
    }
    t
};

#[inline]
pub(crate) fn ascii_char_ptr(b: u8) -> *const c_char {
    CUNE_ASCII_CHARS[b as usize].as_ptr().cast()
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
pub(crate) unsafe fn split_single_byte_into_buf(base: *mut u8, len: usize, sep_b: u8, arr: &mut CuneArr) {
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

pub(crate) const POW10: [f64; 13] = [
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

