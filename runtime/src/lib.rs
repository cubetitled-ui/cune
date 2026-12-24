//! Pure-Rust micro-runtime (`libcune_rt.a`) for LLVM-compiled cune programs.
//! Zero C code. Exports a stable C ABI invoked from generated LLVM 21 IR.

pub mod serde_rt;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, CString, c_char, c_void};
use std::fs;
use std::io::Write as _;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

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

unsafe fn cstr_to_str<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(p).to_str().unwrap_or("") }
}

// ── Thread-local tracked string pool ───────────────────────────────────────

thread_local! {
    static STR_POOL: RefCell<Vec<CString>> = const { RefCell::new(Vec::new()) };
    static ARGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn track_string(s: String) -> *const c_char {
    let cs = CString::new(s.replace('\0', "")).unwrap_or_else(|_| CString::new("").unwrap());
    let ptr = cs.as_ptr();
    STR_POOL.with(|pool| pool.borrow_mut().push(cs));
    ptr
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_pool_free_all() {
    STR_POOL.with(|pool| pool.borrow_mut().clear());
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_pool_mark() -> usize {
    STR_POOL.with(|pool| pool.borrow().len())
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_pool_reset(mark: usize) {
    STR_POOL.with(|pool| {
        let mut p = pool.borrow_mut();
        if mark < p.len() {
            p.truncate(mark);
        }
    });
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

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_cat(a: *const c_char, b: *const c_char) -> *const c_char {
    let sa = unsafe { cstr_to_str(a) };
    let sb = unsafe { cstr_to_str(b) };
    let mut out = String::with_capacity(sa.len() + sb.len());
    out.push_str(sa);
    out.push_str(sb);
    track_string(out)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_eq(a: *const c_char, b: *const c_char) -> bool {
    unsafe { cstr_to_str(a) == cstr_to_str(b) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_len(s: *const c_char) -> i64 {
    unsafe { cstr_to_str(s).len() as i64 }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_trim(s: *const c_char) -> *const c_char {
    track_string(unsafe { cstr_to_str(s).trim().to_string() })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_upper(s: *const c_char) -> *const c_char {
    track_string(unsafe { cstr_to_str(s).to_uppercase() })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_lower(s: *const c_char) -> *const c_char {
    track_string(unsafe { cstr_to_str(s).to_lowercase() })
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_contains(s: *const c_char, sub: *const c_char) -> bool {
    unsafe { cstr_to_str(s).contains(cstr_to_str(sub)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_starts_with(s: *const c_char, p: *const c_char) -> bool {
    unsafe { cstr_to_str(s).starts_with(cstr_to_str(p)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_ends_with(s: *const c_char, suf: *const c_char) -> bool {
    unsafe { cstr_to_str(s).ends_with(cstr_to_str(suf)) }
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
    track_string(rs.replace(rf, rt))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_str_split(s: *const c_char, sep: *const c_char) -> *mut CuneArr {
    let rs = unsafe { cstr_to_str(s) };
    let rsep = unsafe { cstr_to_str(sep) };
    let arr = cune_arr_new(std::mem::size_of::<*const c_char>());
    if rsep.is_empty() {
        let p = track_string(rs.to_string());
        cune_arr_push_raw(arr, (&p as *const *const c_char).cast());
    } else {
        for part in rs.split(rsep) {
            let p = track_string(part.to_string());
            cune_arr_push_raw(arr, (&p as *const *const c_char).cast());
        }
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

#[unsafe(no_mangle)]
pub extern "C" fn cune_parse_float_raw(s: *const c_char, ok: *mut bool) -> f64 {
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

// ── 8-byte object header + per-task slab + RC/icnt incremental sweep ───────

const FLAG_MARKED: u32 = 0x8000_0000;
const FLAG_FREED: u32 = 0x4000_0000;
const FLAG_SHARED: u32 = 0x2000_0000;
const ICNT_MASK: u32 = 0x1FFF_FFFF;

type VisitFn = extern "C" fn(*mut CuneObjHeader, extern "C" fn(*mut CuneObjHeader, *mut c_void), *mut c_void);
type DropFn = extern "C" fn(*mut CuneObjHeader);

#[repr(C)]
pub struct CuneTypeDesc {
    pub name: *const c_char,
    pub visit: Option<VisitFn>,
    pub drop: Option<DropFn>,
    pub is_sendable: bool,
    pub obj_size: usize,
}

unsafe impl Sync for CuneTypeDesc {}

#[repr(C)]
pub struct CuneObjHeader {
    pub rc: u32,
    pub icnt_flags: u32,
}

const MAX_TYPES: usize = 1024;
static TYPE_REGISTRY: [AtomicUsize; MAX_TYPES] = {
    const ZERO: AtomicUsize = AtomicUsize::new(0);
    [ZERO; MAX_TYPES]
};
static TYPE_COUNT: AtomicU32 = AtomicU32::new(0);

fn register_type(desc: *const CuneTypeDesc) -> u32 {
    let count = TYPE_COUNT.load(Ordering::Acquire) as usize;
    for i in 0..count.min(MAX_TYPES) {
        if TYPE_REGISTRY[i].load(Ordering::Relaxed) == desc as usize {
            return i as u32;
        }
    }
    let slot = TYPE_COUNT.fetch_add(1, Ordering::AcqRel);
    if (slot as usize) < MAX_TYPES {
        TYPE_REGISTRY[slot as usize].store(desc as usize, Ordering::Release);
    }
    slot
}

const SLAB_PAGE_SIZE: usize = 65536;
const SLAB_CLASSES: usize = 16;

struct SlabAlloc {
    pages: Vec<Box<[u8; SLAB_PAGE_SIZE]>>,
    used: usize,
    freelists: [Vec<*mut u8>; SLAB_CLASSES],
}

impl SlabAlloc {
    fn new() -> Self {
        Self {
            pages: Vec::new(),
            used: SLAB_PAGE_SIZE,
            freelists: std::array::from_fn(|_| Vec::new()),
        }
    }

    fn bucket(size: usize) -> Option<usize> {
        let aligned = (size.max(1) + 15) & !15;
        let b = (aligned / 16) - 1;
        if b < SLAB_CLASSES { Some(b) } else { None }
    }

    fn alloc(&mut self, size: usize) -> *mut u8 {
        let aligned = (size.max(1) + 15) & !15;
        if let Some(b) = Self::bucket(aligned) {
            if let Some(p) = self.freelists[b].pop() {
                unsafe { ptr::write_bytes(p, 0, aligned) };
                return p;
            }
            if self.used + aligned > SLAB_PAGE_SIZE {
                self.pages.push(Box::new([0u8; SLAB_PAGE_SIZE]));
                self.used = 0;
            }
            let base = self.pages.last_mut().unwrap().as_mut_ptr();
            let p = unsafe { base.add(self.used) };
            self.used += aligned;
            unsafe { ptr::write_bytes(p, 0, aligned) };
            return p;
        }
        unsafe { std::alloc::alloc_zeroed(std::alloc::Layout::from_size_align(aligned, 16).unwrap()) }
    }

    fn free(&mut self, ptr: *mut u8, size: usize) {
        if ptr.is_null() {
            return;
        }
        let aligned = (size.max(1) + 15) & !15;
        if let Some(b) = Self::bucket(aligned) {
            self.freelists[b].push(ptr);
        } else {
            unsafe {
                std::alloc::dealloc(ptr, std::alloc::Layout::from_size_align(aligned, 16).unwrap());
            }
        }
    }

    fn clear(&mut self) {
        self.pages.clear();
        self.used = SLAB_PAGE_SIZE;
        for fl in &mut self.freelists {
            fl.clear();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SweepPhase {
    Idle,
    Mark,
    Reclaim,
}

struct Heap {
    slots: Vec<(*mut CuneObjHeader, *const CuneTypeDesc)>,
    slot_of: HashMap<usize, usize>,
    descs: HashMap<usize, *const CuneTypeDesc>,
    slab: SlabAlloc,
    live_count: usize,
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
            slot_of: HashMap::new(),
            descs: HashMap::new(),
            slab: SlabAlloc::new(),
            live_count: 0,
            sweep_cursor: 0,
            phase: SweepPhase::Idle,
            mark_stack: Vec::new(),
            allocs_since_sweep: 0,
            pending_drops: Vec::new(),
        }
    }

    fn insert_slot(&mut self, obj: *mut CuneObjHeader, desc: *const CuneTypeDesc) {
        let idx = self.slots.len();
        self.slots.push((obj, desc));
        self.slot_of.insert(obj as usize, idx);
        self.descs.insert(obj as usize, desc);
        self.live_count += 1;
    }

    /// O(1) removal: move the last slot into the hole and fix its index.
    fn remove_slot(&mut self, obj: *mut CuneObjHeader) -> Option<(*mut CuneObjHeader, *const CuneTypeDesc)> {
        let key = obj as usize;
        let idx = self.slot_of.remove(&key)?;
        let last_idx = self.slots.len() - 1;
        let removed = self.slots.swap_remove(idx);
        if idx != last_idx {
            let moved = self.slots[idx].0 as usize;
            self.slot_of.insert(moved, idx);
        }
        self.descs.remove(&key);
        self.live_count = self.live_count.saturating_sub(1);
        Some(removed)
    }
}

thread_local! {
    static HEAP: RefCell<Heap> = RefCell::new(Heap::new());
}

#[inline]
fn icnt(h: *const CuneObjHeader) -> u32 {
    unsafe { (*h).icnt_flags & ICNT_MASK }
}

#[inline]
fn icnt_inc(h: *mut CuneObjHeader) {
    unsafe {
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
        if ((*h).icnt_flags & FLAG_SHARED) != 0 {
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

#[unsafe(no_mangle)]
pub extern "C" fn cune_alloc_obj(size: usize, desc: *const CuneTypeDesc) -> *mut c_void {
    let is_send = if desc.is_null() {
        false
    } else {
        unsafe { (*desc).is_sendable }
    };
    if is_send {
        let tid = register_type(desc);
        let aligned = (size.max(8) + 15) & !15;
        let layout = std::alloc::Layout::from_size_align(aligned, 16).unwrap();
        let raw = unsafe { std::alloc::alloc_zeroed(layout) as *mut CuneObjHeader };
        unsafe {
            (*raw).rc = 1;
            (*raw).icnt_flags = FLAG_SHARED | (tid & ICNT_MASK);
        }
        return raw.cast();
    }

        let raw = HEAP.with(|cell| {
            let raw = {
                let mut heap = cell.borrow_mut();
                if heap.phase != SweepPhase::Idle {
                    heap_step_inner(&mut heap, 256);
                } else if heap.allocs_since_sweep >= heap.live_count / 2 + 16384 {
                    heap_start_sweep_inner(&mut heap);
                    heap_step_inner(&mut heap, 256);
                }
                let raw = heap.slab.alloc(size.max(8)) as *mut CuneObjHeader;
                unsafe {
                    (*raw).rc = 1;
                    (*raw).icnt_flags = if heap.phase != SweepPhase::Idle {
                        FLAG_MARKED
                    } else {
                        0
                    };
                }
                heap.insert_slot(raw, desc);
                heap.allocs_since_sweep += 1;
                raw
            };
            raw
        });
        run_pending_drops();
        raw.cast()
}

fn shared_free(h: *mut CuneObjHeader) {
    let tid = unsafe { (*h).icnt_flags & ICNT_MASK } as usize;
    let mut size = std::mem::size_of::<CuneObjHeader>();
    if tid < MAX_TYPES {
        let desc = TYPE_REGISTRY[tid].load(Ordering::Acquire) as *const CuneTypeDesc;
        if !desc.is_null() {
            unsafe {
                size = (*desc).obj_size;
                if let Some(drop_fn) = (*desc).drop {
                    drop_fn(h);
                }
            }
        }
    }
    let aligned = (size.max(8) + 15) & !15;
    let layout = std::alloc::Layout::from_size_align(aligned, 16).unwrap();
    unsafe { std::alloc::dealloc(h.cast(), layout) };
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_retain(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let h = ptr as *mut CuneObjHeader;
    unsafe {
        if ((*h).icnt_flags & FLAG_SHARED) != 0 {
            let rc = &(*h).rc as *const u32 as *const AtomicU32;
            (*rc).fetch_add(1, Ordering::Relaxed);
        } else {
            (*h).rc += 1;
            // Write barrier: a reference pulled into a local/argument while an
            // incremental sweep is active must stay reachable from the mark stack.
            HEAP.with(|cell| {
                let mut heap = cell.borrow_mut();
                if heap.phase != SweepPhase::Idle && heap.slot_of.contains_key(&(h as usize)) {
                    mark_push(&mut heap, h);
                }
            });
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
            if ((*nv).icnt_flags & FLAG_SHARED) != 0 {
                let rc = &(*nv).rc as *const u32 as *const AtomicU32;
                (*rc).fetch_add(1, Ordering::Relaxed);
            } else {
                (*nv).rc += 1;
                icnt_inc(nv);
                HEAP.with(|cell| {
                    let mut heap = cell.borrow_mut();
                    if heap.phase != SweepPhase::Idle {
                        mark_push(&mut heap, nv);
                    }
                });
            }
        }
    }
    unsafe { *slot = nv };
    if !old_val.is_null() {
        unsafe { release_header(old_val.cast(), true) };
    }
}

unsafe fn release_header(ptr: *mut c_void, dec_icnt: bool) {
    if ptr.is_null() {
        return;
    }
    let h = ptr as *mut CuneObjHeader;
    unsafe {
        if ((*h).icnt_flags & FLAG_SHARED) != 0 {
            let rc = &(*h).rc as *const u32 as *const AtomicU32;
            if (*rc).fetch_sub(1, Ordering::AcqRel) == 1 {
                shared_free(h);
            }
            return;
        }
        if ((*h).icnt_flags & FLAG_FREED) != 0 {
            return;
        }
        if dec_icnt {
            icnt_dec(h);
        }
        if (*h).rc > 0 {
            (*h).rc -= 1;
        }
        if (*h).rc == 0 && icnt(h) == 0 {
            let maybe_free = HEAP.with(|cell| {
                let heap = cell.borrow();
                if heap.phase != SweepPhase::Idle {
                    return None;
                }
                heap.descs.get(&(h as usize)).copied()
            });
            if let Some(desc) = maybe_free {
                if !desc.is_null() {
                    if let Some(drop_fn) = (*desc).drop {
                        drop_fn(h);
                    }
                }
                (*h).icnt_flags |= FLAG_FREED;
                HEAP.with(|cell| {
                    let mut heap = cell.borrow_mut();
                    let removed = heap.remove_slot(h);
                    if let Some((_, slot_desc)) = removed {
                        let d = if !slot_desc.is_null() { slot_desc } else { desc };
                        let sz = if d.is_null() { 8 } else { (*d).obj_size };
                        heap.slab.free(h.cast(), sz);
                    }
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
    heap.sweep_cursor = 0;
    heap.mark_stack.clear();
    for &(obj, _) in &heap.slots {
        unsafe { (*obj).icnt_flags &= !FLAG_MARKED };
    }
    let roots: Vec<*mut CuneObjHeader> = heap
        .slots
        .iter()
        .filter_map(|&(obj, _)| unsafe {
            if (*obj).rc > icnt(obj) { Some(obj) } else { None }
        })
        .collect();
    for r in roots {
        mark_push(heap, r);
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
        if let Some(&desc) = heap.descs.get(&(h as usize)) {
            if !desc.is_null() {
                if let Some(visit) = unsafe { (*desc).visit } {
                    // Release borrow around callback by collecting via local stack pointer:
                    let mut tmp = Vec::<*mut CuneObjHeader>::new();
                    extern "C" fn collect_cb(child: *mut CuneObjHeader, ctx: *mut c_void) {
                        let v = unsafe { &mut *(ctx as *mut Vec<*mut CuneObjHeader>) };
                        v.push(child);
                    }
                    visit(h, collect_cb, (&mut tmp as *mut Vec<*mut CuneObjHeader>).cast());
                    for child in tmp {
                        mark_push(heap, child);
                    }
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
            if let Some(&rdesc) = heap.descs.get(&(rh as usize)) {
                if !rdesc.is_null() {
                    if let Some(visit) = unsafe { (*rdesc).visit } {
                        let mut tmp = Vec::<*mut CuneObjHeader>::new();
                        extern "C" fn collect_cb(child: *mut CuneObjHeader, ctx: *mut c_void) {
                            let v = unsafe { &mut *(ctx as *mut Vec<*mut CuneObjHeader>) };
                            v.push(child);
                        }
                        visit(rh, collect_cb, (&mut tmp as *mut Vec<*mut CuneObjHeader>).cast());
                        for child in tmp {
                            mark_push(heap, child);
                        }
                    }
                }
            }
            work += 1;
        }
        if heap.sweep_cursor >= heap.slots.len() {
            let mut keep = Vec::with_capacity(heap.slots.len());
            let old = std::mem::take(&mut heap.slots);
            for (obj, desc) in old {
                unsafe {
                    if ((*obj).icnt_flags & FLAG_FREED) != 0 {
                        // Unreachable objects must run their generated drop hook while their
                        // memory is still valid: this releases owned collection buffers and
                        // decrements icnt/rc of still-live children. The actual drop runs
                        // outside the Heap borrow (see `run_pending_drops`).
                        heap.descs.remove(&(obj as usize));
                        heap.pending_drops.push((obj, desc));
                    } else {
                        (*obj).icnt_flags &= !FLAG_MARKED;
                        keep.push((obj, desc));
                    }
                }
            }
            heap.slots = keep;
            heap.slot_of.clear();
            for (i, (obj, _)) in heap.slots.iter().enumerate() {
                heap.slot_of.insert(*obj as usize, i);
            }
            heap.sweep_cursor = 0;
            heap.phase = SweepPhase::Idle;
            heap.allocs_since_sweep = 0;
            return true;
        }
        let (obj, _) = heap.slots[heap.sweep_cursor];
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

fn run_pending_drops() {
    loop {
        let batch = HEAP.with(|cell| {
            let mut heap = cell.borrow_mut();
            std::mem::take(&mut heap.pending_drops)
        });
        if batch.is_empty() {
            break;
        }
        for (obj, desc) in batch {
            if !desc.is_null() {
                unsafe {
                    if let Some(drop_fn) = (*desc).drop {
                        drop_fn(obj);
                    }
                }
            }
            HEAP.with(|cell| {
                let mut heap = cell.borrow_mut();
                let sz = if desc.is_null() { 8 } else { unsafe { (*desc).obj_size } };
                heap.slab.free(obj.cast(), sz);
                heap.live_count = heap.live_count.saturating_sub(1);
            });
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_heap_sweep_all() {
    HEAP.with(|cell| {
        let mut heap = cell.borrow_mut();
        heap_start_sweep_inner(&mut heap);
        while !heap_step_inner(&mut heap, 256) {}
    });
    run_pending_drops();
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_heap_live() -> i64 {
    HEAP.with(|cell| cell.borrow().live_count as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_heap_shutdown() {
    HEAP.with(|cell| {
        let mut heap = cell.borrow_mut();
        heap.slots.clear();
        heap.slot_of.clear();
        heap.descs.clear();
        heap.mark_stack.clear();
        heap.pending_drops.clear();
        heap.live_count = 0;
        heap.phase = SweepPhase::Idle;
        heap.slab.clear();
    });
    cune_str_pool_free_all();
}

// ── Copy-on-Write value arrays ─────────────────────────────────────────────

struct ArrBuf {
    rc: u32,
    len: usize,
    elem_size: usize,
    is_obj: bool,
    iter_count: u32,
    data: Vec<u8>,
}

pub struct CuneArr {
    buf: *mut ArrBuf,
    elem_size: usize,
    is_obj: bool,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_new(elem_size: usize) -> *mut CuneArr {
    let buf = Box::into_raw(Box::new(ArrBuf {
        rc: 1,
        len: 0,
        elem_size,
        is_obj: false,
        iter_count: 0,
        data: Vec::new(),
    }));
    Box::into_raw(Box::new(CuneArr { buf, elem_size, is_obj: false }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_new_obj() -> *mut CuneArr {
    let elem_size = std::mem::size_of::<*mut c_void>();
    let buf = Box::into_raw(Box::new(ArrBuf {
        rc: 1,
        len: 0,
        elem_size,
        is_obj: true,
        iter_count: 0,
        data: Vec::new(),
    }));
    Box::into_raw(Box::new(CuneArr { buf, elem_size, is_obj: true }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_clone(a: *mut CuneArr) -> *mut CuneArr {
    if a.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let r = &*a;
        if !r.buf.is_null() {
            (*r.buf).rc += 1;
        }
        Box::into_raw(Box::new(CuneArr {
            buf: r.buf,
            elem_size: r.elem_size,
            is_obj: r.is_obj,
        }))
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_free(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        let arr = Box::from_raw(a);
        if !arr.buf.is_null() {
            (*arr.buf).rc -= 1;
            if (*arr.buf).rc == 0 {
                let buf = Box::from_raw(arr.buf);
                if buf.is_obj {
                    for i in 0..buf.len {
                        let off = i * buf.elem_size;
                        let mut p: *mut c_void = ptr::null_mut();
                        ptr::copy_nonoverlapping(
                            buf.data.as_ptr().add(off),
                            (&mut p as *mut *mut c_void).cast(),
                            buf.elem_size,
                        );
                        // Array elements are graph edges: decrement icnt as well as
                        // the owned reference so class cycles through arrays are
                        // collectible.
                        release_header(p, true);
                    }
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_rc(a: *mut CuneArr) -> u32 {
    if a.is_null() {
        return 0;
    }
    unsafe {
        if (*a).buf.is_null() { 0 } else { (*(*a).buf).rc }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_len(a: *mut CuneArr) -> i64 {
    if a.is_null() {
        return 0;
    }
    unsafe { if (*a).buf.is_null() { 0 } else { (*(*a).buf).len as i64 } }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_data(a: *mut CuneArr) -> *mut u8 {
    if a.is_null() {
        return ptr::null_mut();
    }
    unsafe { if (*a).buf.is_null() { ptr::null_mut() } else { (*(*a).buf).data.as_mut_ptr() } }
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
        if !(*a).buf.is_null() {
            let buf = &mut *(*a).buf;
            buf.iter_count = buf.iter_count.saturating_add(1);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_iter_exit(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        if !(*a).buf.is_null() {
            let buf = &mut *(*a).buf;
            buf.iter_count = buf.iter_count.saturating_sub(1);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_push_raw(a: *mut CuneArr, elem: *const u8) {
    if a.is_null() || elem.is_null() {
        return;
    }
    unsafe {
        let arr = &mut *a;
        let buf = &mut *arr.buf;
        if buf.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let slice = std::slice::from_raw_parts(elem, buf.elem_size);
        buf.data.extend_from_slice(slice);
        buf.len += 1;
        if buf.is_obj {
            let mut p: *mut CuneObjHeader = ptr::null_mut();
            ptr::copy_nonoverlapping(elem, (&mut p as *mut *mut CuneObjHeader).cast(), buf.elem_size);
            if !p.is_null() && ((*p).icnt_flags & FLAG_SHARED) == 0 {
                icnt_inc(p);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_set_raw(a: *mut CuneArr, idx: i64, elem: *const u8) {
    let i = cune_arr_check_index(a, idx);
    unsafe {
        let arr = &mut *a;
        let buf = &mut *arr.buf;
        if buf.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let off = i * buf.elem_size;
        let mut old: *mut CuneObjHeader = ptr::null_mut();
        if buf.is_obj {
            ptr::copy_nonoverlapping(buf.data.as_ptr().add(off), (&mut old as *mut *mut CuneObjHeader).cast(), buf.elem_size);
        }
        ptr::copy_nonoverlapping(elem, buf.data.as_mut_ptr().add(off), buf.elem_size);
        if buf.is_obj {
            let mut newp: *mut CuneObjHeader = ptr::null_mut();
            ptr::copy_nonoverlapping(elem, (&mut newp as *mut *mut CuneObjHeader).cast(), buf.elem_size);
            if old != newp {
                if !old.is_null() {
                    release_header(old.cast(), true);
                }
                if !newp.is_null() && ((*newp).icnt_flags & FLAG_SHARED) == 0 {
                    icnt_inc(newp);
                }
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
        if !arr.is_obj || arr.buf.is_null() {
            return;
        }
        let buf = &*arr.buf;
        for i in 0..buf.len {
            let off = i * buf.elem_size;
            let mut p: *mut CuneObjHeader = ptr::null_mut();
            ptr::copy_nonoverlapping(buf.data.as_ptr().add(off), (&mut p as *mut *mut CuneObjHeader).cast(), buf.elem_size);
            if !p.is_null() {
                cb(p, ctx);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_swap(a: *mut CuneArr, i: i64, j: i64) {
    let ii = cune_arr_check_index(a, i);
    let jj = cune_arr_check_index(a, j);
    unsafe {
        let buf = &mut *(*a).buf;
        if buf.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        if ii == jj {
            return;
        }
        let es = buf.elem_size;
        let a_off = ii * es;
        let b_off = jj * es;
        let ptr_base = buf.data.as_mut_ptr();
        for k in 0..es {
            let tmp = *ptr_base.add(a_off + k);
            *ptr_base.add(a_off + k) = *ptr_base.add(b_off + k);
            *ptr_base.add(b_off + k) = tmp;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_join_str(a: *mut CuneArr, sep: *const c_char) -> *const c_char {
    if a.is_null() {
        return track_string(String::new());
    }
    let sep_s = unsafe { cstr_to_str(sep) };
    let mut out = String::new();
    unsafe {
        let buf = &*(*a).buf;
        let es = std::mem::size_of::<*const c_char>();
        for i in 0..buf.len {
            if i > 0 {
                out.push_str(sep_s);
            }
            let off = i * buf.elem_size;
            let mut p: *const c_char = ptr::null();
            ptr::copy_nonoverlapping(
                buf.data.as_ptr().add(off),
                (&mut p as *mut *const c_char).cast(),
                es.min(buf.elem_size),
            );
            out.push_str(cstr_to_str(p));
        }
    }
    track_string(out)
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sort_int(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        let buf = &mut *(*a).buf;
        if buf.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let es = std::mem::size_of::<i64>();
        if buf.elem_size != es || buf.len <= 1 {
            return;
        }
        let mut vals = Vec::with_capacity(buf.len);
        for i in 0..buf.len {
            let mut v = 0i64;
            ptr::copy_nonoverlapping(buf.data.as_ptr().add(i * es), (&mut v as *mut i64).cast(), es);
            vals.push(v);
        }
        vals.sort();
        for (i, v) in vals.into_iter().enumerate() {
            ptr::copy_nonoverlapping((&v as *const i64).cast(), buf.data.as_mut_ptr().add(i * es), es);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sort_float(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        let buf = &mut *(*a).buf;
        if buf.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let es = std::mem::size_of::<f64>();
        if buf.elem_size != es || buf.len <= 1 {
            return;
        }
        let mut vals = Vec::with_capacity(buf.len);
        for i in 0..buf.len {
            let mut v = 0f64;
            ptr::copy_nonoverlapping(buf.data.as_ptr().add(i * es), (&mut v as *mut f64).cast(), es);
            vals.push(v);
        }
        vals.sort_by(|x, y| x.total_cmp(y));
        for (i, v) in vals.into_iter().enumerate() {
            ptr::copy_nonoverlapping((&v as *const f64).cast(), buf.data.as_mut_ptr().add(i * es), es);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_sort_str(a: *mut CuneArr) {
    if a.is_null() {
        return;
    }
    unsafe {
        let buf = &mut *(*a).buf;
        if buf.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let es = std::mem::size_of::<*const c_char>();
        if buf.elem_size != es || buf.len <= 1 {
            return;
        }
        let mut vals = Vec::with_capacity(buf.len);
        for i in 0..buf.len {
            let mut p: *const c_char = ptr::null();
            ptr::copy_nonoverlapping(
                buf.data.as_ptr().add(i * es),
                (&mut p as *mut *const c_char).cast(),
                es,
            );
            vals.push(p);
        }
        vals.sort_by(|&x, &y| cstr_to_str(x).cmp(cstr_to_str(y)));
        for (i, p) in vals.into_iter().enumerate() {
            ptr::copy_nonoverlapping(
                (&p as *const *const c_char).cast(),
                buf.data.as_mut_ptr().add(i * es),
                es,
            );
        }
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
        let buf = &*(*a).buf;
        let off = (idx as usize) * buf.elem_size;
        ptr::copy_nonoverlapping(buf.data.as_ptr().add(off), out, buf.elem_size);
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_arr_slice(a: *mut CuneArr, mut start: i64, mut end: i64) -> *mut CuneArr {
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
    let elem_size = unsafe { (*a).elem_size };
    let is_obj = unsafe { (*a).is_obj };
    if start >= end {
        return if is_obj { cune_arr_new_obj() } else { cune_arr_new(elem_size) };
    }
    let count = (end - start) as usize;
    let s_off = (start as usize) * elem_size;
    let e_off = (end as usize) * elem_size;
    let data = unsafe { (&(*(*a).buf).data)[s_off..e_off].to_vec() };
    if is_obj {
        for i in 0..count {
            let off = i * elem_size;
            let mut p: *mut c_void = ptr::null_mut();
            unsafe {
                ptr::copy_nonoverlapping(
                    data.as_ptr().add(off),
                    (&mut p as *mut *mut c_void).cast(),
                    elem_size,
                );
            }
            cune_retain(p);
            unsafe {
                if ((*(p as *mut CuneObjHeader)).icnt_flags & FLAG_SHARED) == 0 {
                    icnt_inc(p as *mut CuneObjHeader);
                }
            }
        }
    }
    let buf = Box::into_raw(Box::new(ArrBuf {
        rc: 1,
        len: count,
        elem_size,
        is_obj,
        iter_count: 0,
        data,
    }));
    Box::into_raw(Box::new(CuneArr { buf, elem_size, is_obj }))
}

// ── Reference HashMaps (`Map<str, V>` & `Map<int, V>`, no CoW) ─────────────

struct MapInner<K> {
    items: HashMap<K, Vec<u8>>,
    iter_count: u32,
}

pub struct CuneMap {
    inner: Rc<RefCell<MapInner<String>>>,
    val_size: usize,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_new(val_size: usize) -> *mut CuneMap {
    Box::into_raw(Box::new(CuneMap {
        inner: Rc::new(RefCell::new(MapInner {
            items: HashMap::new(),
            iter_count: 0,
        })),
        val_size,
    }))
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
        unsafe { drop(Box::from_raw(m)) };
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
        let k = cstr_to_str(key).to_string();
        let v = std::slice::from_raw_parts(val, r.val_size).to_vec();
        let mut inner = r.inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.insert(k, v);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_get_raw(m: *mut CuneMap, key: *const c_char, out: *mut u8) -> bool {
    unsafe {
        let r = &*m;
        let k = cstr_to_str(key);
        if let Some(v) = r.inner.borrow().items.get(k) {
            ptr::copy_nonoverlapping(v.as_ptr(), out, r.val_size);
            true
        } else {
            false
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_has(m: *mut CuneMap, key: *const c_char) -> bool {
    unsafe { (*m).inner.borrow().items.contains_key(cstr_to_str(key)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_map_remove(m: *mut CuneMap, key: *const c_char) -> bool {
    unsafe {
        let mut inner = (*m).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.remove(cstr_to_str(key)).is_some()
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
            let p = track_string(k.clone());
            cune_arr_push_raw(arr, (&p as *const *const c_char).cast());
        }
    }
    arr
}

pub struct CuneIMap {
    inner: Rc<RefCell<MapInner<i64>>>,
    val_size: usize,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_new(val_size: usize) -> *mut CuneIMap {
    Box::into_raw(Box::new(CuneIMap {
        inner: Rc::new(RefCell::new(MapInner {
            items: HashMap::new(),
            iter_count: 0,
        })),
        val_size,
    }))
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
        unsafe { drop(Box::from_raw(m)) };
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
        let v = std::slice::from_raw_parts(val, r.val_size).to_vec();
        let mut inner = r.inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.insert(key, v);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_get_raw(m: *mut CuneIMap, key: i64, out: *mut u8) -> bool {
    unsafe {
        let r = &*m;
        if let Some(v) = r.inner.borrow().items.get(&key) {
            ptr::copy_nonoverlapping(v.as_ptr(), out, r.val_size);
            true
        } else {
            false
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_has(m: *mut CuneIMap, key: i64) -> bool {
    unsafe { (*m).inner.borrow().items.contains_key(&key) }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_remove(m: *mut CuneIMap, key: i64) -> bool {
    unsafe {
        let mut inner = (*m).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        inner.items.remove(&key).is_some()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_len(m: *mut CuneIMap) -> i64 {
    unsafe { (*m).inner.borrow().items.len() as i64 }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_imap_keys(m: *mut CuneIMap) -> *mut CuneArr {
    let arr = cune_arr_new(std::mem::size_of::<i64>());
    unsafe {
        for &k in (*m).inner.borrow().items.keys() {
            cune_arr_push_raw(arr, (&k as *const i64).cast());
        }
    }
    arr
}

// ── Reference HashSet (no CoW) ──────────────────────────────────────────────

struct SetInner<T> {
    items: HashSet<T>,
    iter_count: u32,
}

pub struct CuneSet {
    inner: Rc<RefCell<SetInner<String>>>,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_set_new() -> *mut CuneSet {
    Box::into_raw(Box::new(CuneSet {
        inner: Rc::new(RefCell::new(SetInner {
            items: HashSet::new(),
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
        inner.items.insert(cstr_to_str(val).to_string());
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
pub extern "C" fn cune_set_values(s: *mut CuneSet) -> *mut CuneArr {
    let arr = cune_arr_new(std::mem::size_of::<*const c_char>());
    unsafe {
        for v in (*s).inner.borrow().items.iter() {
            let p = track_string(v.clone());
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
            items: HashSet::new(),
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
            items: HashSet::new(),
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
    items: HashSet<usize>,
    iter_count: u32,
}

impl Drop for OSetInner {
    fn drop(&mut self) {
        for &p in self.items.iter() {
            cune_release(p as *mut c_void);
        }
    }
}

pub struct CuneOSet {
    inner: Rc<RefCell<OSetInner>>,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_new() -> *mut CuneOSet {
    Box::into_raw(Box::new(CuneOSet {
        inner: Rc::new(RefCell::new(OSetInner {
            items: HashSet::new(),
            iter_count: 0,
        })),
    }))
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
        unsafe { drop(Box::from_raw(s)) };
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
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let key = val as usize;
        if inner.items.insert(key) {
            // new element: set takes ownership of the caller-provided ref
        } else {
            // duplicate: release the extra owned ref passed by caller
            cune_release(val);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_oset_remove(s: *mut CuneOSet, val: *mut c_void) -> bool {
    unsafe {
        let mut inner = (*s).inner.borrow_mut();
        if inner.iter_count > 0 {
            cune_panic(c"cannot mutate collection while iterating".as_ptr());
        }
        let key = val as usize;
        if inner.items.remove(&key) {
            cune_release(val as *mut c_void);
            true
        } else {
            false
        }
    }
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

#[unsafe(no_mangle)]
pub extern "C" fn cune_io_read_line(ok: *mut bool) -> *const c_char {
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(n) if n > 0 => {
            if line.ends_with('\n') {
                line.pop();
                if line.ends_with('\r') {
                    line.pop();
                }
            }
            unsafe { *ok = true };
            track_string(line)
        }
        _ => {
            unsafe { *ok = false };
            track_string(String::new())
        }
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

#[unsafe(no_mangle)]
pub extern "C" fn cune_fs_read_raw(
    path: *const c_char,
    ok: *mut bool,
    err_out: *mut *const c_char,
) -> *const c_char {
    let p = unsafe { cstr_to_str(path) };
    match fs::read_to_string(p) {
        Ok(s) => {
            unsafe { *ok = true };
            track_string(s)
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
pub extern "C" fn cune_fs_write(path: *const c_char, content: *const c_char) -> CuneUnitRes {
    let p = unsafe { cstr_to_str(path) };
    let c = unsafe { cstr_to_str(content) };
    match fs::write(p, c) {
        Ok(()) => CuneUnitRes { ok: true, message: ptr::null() },
        Err(e) => CuneUnitRes { ok: false, message: track_string(e.to_string()) },
    }
}

// ── Thread-safe Channels & OS tasks (pure Rust Mutex + Condvar) ────────────

struct ChanState {
    queue: VecDeque<Vec<u8>>,
    closed: bool,
    elem_size: usize,
    is_obj: bool,
}

pub struct CuneChan {
    inner: Arc<(Mutex<ChanState>, Condvar)>,
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_new(elem_size: usize) -> *mut CuneChan {
    Box::into_raw(Box::new(CuneChan {
        inner: Arc::new((
            Mutex::new(ChanState {
                queue: VecDeque::new(),
                closed: false,
                elem_size,
                is_obj: false,
            }),
            Condvar::new(),
        )),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_new_obj() -> *mut CuneChan {
    Box::into_raw(Box::new(CuneChan {
        inner: Arc::new((
            Mutex::new(ChanState {
                queue: VecDeque::new(),
                closed: false,
                elem_size: std::mem::size_of::<*mut c_void>(),
                is_obj: true,
            }),
            Condvar::new(),
        )),
    }))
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
    Arc::as_ptr(unsafe { &(*c).inner }) as *const c_void
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_send_raw(c: *mut CuneChan, elem: *const u8) {
    if c.is_null() || elem.is_null() {
        return;
    }
    let (mu, cv) = unsafe { &*(*c).inner };
    let mut st = mu.lock().unwrap();
    if st.closed {
        return;
    }
    let v = unsafe { std::slice::from_raw_parts(elem, st.elem_size).to_vec() };
    st.queue.push_back(v);
    cv.notify_one();
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_recv_raw(c: *mut CuneChan, out: *mut u8) -> bool {
    if c.is_null() || out.is_null() {
        return false;
    }
    let (mu, cv) = unsafe { &*(*c).inner };
    let mut st = mu.lock().unwrap();
    while st.queue.is_empty() && !st.closed {
        st = cv.wait(st).unwrap();
    }
    if let Some(v) = st.queue.pop_front() {
        unsafe { ptr::copy_nonoverlapping(v.as_ptr(), out, st.elem_size) };
        true
    } else {
        false
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_send_str(c: *mut CuneChan, s: *const c_char) {
    if c.is_null() {
        return;
    }
    let (mu, cv) = unsafe { &*(*c).inner };
    let mut st = mu.lock().unwrap();
    if st.closed {
        return;
    }
    let bytes = unsafe { cstr_to_str(s).as_bytes().to_vec() };
    st.queue.push_back(bytes);
    cv.notify_one();
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_recv_str(c: *mut CuneChan, out: *mut *const c_char) -> bool {
    if c.is_null() || out.is_null() {
        return false;
    }
    let (mu, cv) = unsafe { &*(*c).inner };
    let mut st = mu.lock().unwrap();
    while st.queue.is_empty() && !st.closed {
        st = cv.wait(st).unwrap();
    }
    if let Some(bytes) = st.queue.pop_front() {
        let s = String::from_utf8_lossy(&bytes).into_owned();
        unsafe { *out = track_string(s) };
        true
    } else {
        false
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_close(c: *mut CuneChan) {
    if c.is_null() {
        return;
    }
    let (mu, cv) = unsafe { &*(*c).inner };
    let mut st = mu.lock().unwrap();
    st.closed = true;
    cv.notify_all();
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_chan_release(c: *mut CuneChan) {
    if c.is_null() {
        return;
    }
    let ch = unsafe { Box::from_raw(c) };
    if Arc::strong_count(&ch.inner) == 1 {
        let (mu, _) = &*ch.inner;
        let mut st = mu.lock().unwrap();
        if st.is_obj {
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

pub struct CuneTask {
    handle: Option<JoinHandle<()>>,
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
pub extern "C" fn cune_join(task: *mut CuneTask) {
    if task.is_null() {
        return;
    }
    let mut t = unsafe { Box::from_raw(task) };
    if let Some(h) = t.handle.take() {
        let _ = h.join();
    }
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
            c => out.push(c),
        }
    }
    out.push('"');
}

#[unsafe(no_mangle)]
pub extern "C" fn cune_sb_push_csv_field(sb: *mut CuneStrBuf, s: *const c_char) {
    let rs = unsafe { cstr_to_str(s) };
    let out = unsafe { &mut (*sb).buf };
    if rs.contains(',') || rs.contains('"') || rs.contains('\n') {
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
