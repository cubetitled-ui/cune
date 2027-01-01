//! Object headers, heap, RC/GC, slab allocator.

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
use crate::collections::*;
use crate::io::*;
use crate::ffi::*;


// ── 8 B / 16 B object headers + per-task slab + RC/icnt incremental sweep ──

pub(crate) const FLAG_MARKED: u32 = 0x8000_0000;
pub(crate) const FLAG_FREED: u32 = 0x4000_0000;
pub(crate) const FLAG_SHARED: u32 = 0x2000_0000;
/// Object type can never participate in a reference cycle; it is freed eagerly by RC
/// and skipped by the cycle collector (no heap slot bookkeeping).
pub(crate) const FLAG_NO_GC: u32 = 0x1000_0000;
pub(crate) const FLAGS_TYPE_MASK: u32 = FLAG_FREED | FLAG_SHARED | FLAG_NO_GC;
pub(crate) const ICNT_MASK: u32 = 0x0FFF_FFFF;
pub(crate) const TID_MASK: u32 = 0x0FFF_FFFF;

pub(crate) type VisitFn = extern "C" fn(*mut CuneObjHeader, extern "C" fn(*mut CuneObjHeader, *mut c_void), *mut c_void);
pub(crate) type DropFn = extern "C" fn(*mut CuneObjHeader);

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

pub(crate) const _: () = assert!(std::mem::size_of::<CuneNoGcHeader>() == 8);
pub(crate) const _: () = assert!(std::mem::size_of::<CuneObjHeader>() == 16);

pub(crate) const MAX_TYPES: usize = 65536;
pub(crate) static TYPE_REGISTRY: [AtomicUsize; MAX_TYPES] = {
    const ZERO: AtomicUsize = AtomicUsize::new(0);
    [ZERO; MAX_TYPES]
};
pub(crate) static TYPE_LOCK: Mutex<Option<FastUsizeMap<u32>>> = Mutex::new(None);
/// Slot 0 is reserved for null/missing descriptors.
pub(crate) static TYPE_COUNT: AtomicU32 = AtomicU32::new(1);

pub(crate) const TYPE_CACHE_SLOTS: usize = 64;
thread_local! {
    pub(crate) static TYPE_ID_CACHE: [std::cell::Cell<(usize, u32)>; TYPE_CACHE_SLOTS] =
        const { [const { std::cell::Cell::new((0, 0)) }; TYPE_CACHE_SLOTS] };
}

#[inline(always)]
pub(crate) fn desc_from_tid(tid: u32) -> *const CuneTypeDesc {
    let idx = tid as usize;
    if idx == 0 || idx >= MAX_TYPES {
        return ptr::null();
    }
    TYPE_REGISTRY[idx].load(Ordering::Acquire) as *const CuneTypeDesc
}

#[inline]
pub(crate) fn register_type(desc: *const CuneTypeDesc) -> u32 {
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
pub(crate) fn register_type_slow(desc: *const CuneTypeDesc, cache_idx: usize) -> u32 {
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

pub(crate) const SLAB_PAGE_SIZE: usize = 65536;
pub(crate) const SLAB_CLASSES: usize = 32;

#[repr(align(16))]
pub(crate) struct SlabAlloc {
    pub(crate) pages: Vec<*mut u8>,
    pub(crate) used: usize,
    pub(crate) freelists: [*mut u8; SLAB_CLASSES],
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
    pub(crate) fn new() -> Self {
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

pub(crate) static SHARED_SLAB: Mutex<Option<SlabAlloc>> = Mutex::new(None);

pub(crate) type TsanFn = unsafe extern "C" fn(*const c_void);
pub(crate) static TSAN_HOOKS: std::sync::OnceLock<(Option<TsanFn>, Option<TsanFn>)> = std::sync::OnceLock::new();

#[inline]
pub(crate) fn tsan_hooks() -> &'static (Option<TsanFn>, Option<TsanFn>) {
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
pub(crate) fn tsan_acquire(p: *const c_void) {
    if let Some(f) = tsan_hooks().0 {
        unsafe { f(p) };
    }
}

#[inline]
pub(crate) fn tsan_release(p: *const c_void) {
    if let Some(f) = tsan_hooks().1 {
        unsafe { f(p) };
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SweepPhase {
    Idle,
    Mark,
    Reclaim,
}

pub(crate) enum ObjColRef {
    Arr(usize),
    Map(std::rc::Weak<RefCell<MapInner<SsoKey>>>),
    IMap(std::rc::Weak<RefCell<IMapInner>>),
    OSet(std::rc::Weak<RefCell<OSetInner>>),
}

pub(crate) type FastUsizeMap<V> = HashMap<usize, V, FastBuildHasher>;

pub(crate) struct Heap {
    pub(crate) slots: Vec<*mut CuneObjHeader>,
    pub(crate) obj_cols: FastUsizeMap<ObjColRef>,
    pub(crate) slab: SlabAlloc,
    pub(crate) live_count: usize,
    pub(crate) live_nogc: usize,
    pub(crate) sweep_cursor: usize,
    pub(crate) phase: SweepPhase,
    pub(crate) mark_stack: Vec<*mut CuneObjHeader>,
    pub(crate) allocs_since_sweep: usize,
    pub(crate) pending_drops: Vec<(*mut CuneObjHeader, *const CuneTypeDesc)>,
}

impl Heap {
    pub(crate) fn new() -> Self {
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
    pub(crate) static HEAP: RefCell<Heap> = RefCell::new(Heap::new());
}

pub(crate) static HEAP_SWEEPING: AtomicBool = AtomicBool::new(false);

pub(crate) struct SyncHeap(RefCell<Heap>);
unsafe impl Send for SyncHeap {}
unsafe impl Sync for SyncHeap {}
pub(crate) static SINGLE_HEAP_PTR: std::sync::atomic::AtomicPtr<RefCell<Heap>> =
    std::sync::atomic::AtomicPtr::new(ptr::null_mut());
pub(crate) static SINGLE_HEAP_INIT: std::sync::OnceLock<SyncHeap> = std::sync::OnceLock::new();

#[cold]
pub(crate) fn init_single_heap_cell() -> &'static RefCell<Heap> {
    let cell = &SINGLE_HEAP_INIT.get_or_init(|| SyncHeap(RefCell::new(Heap::new()))).0;
    SINGLE_HEAP_PTR.store(cell as *const RefCell<Heap> as *mut RefCell<Heap>, Ordering::Release);
    cell
}

#[inline(always)]
pub(crate) fn single_heap_cell() -> &'static RefCell<Heap> {
    let p = SINGLE_HEAP_PTR.load(Ordering::Relaxed);
    if !p.is_null() {
        return unsafe { &*p };
    }
    init_single_heap_cell()
}

#[inline(always)]
pub(crate) fn with_heap_cell<R>(f: impl FnOnce(&RefCell<Heap>) -> R) -> R {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        return f(single_heap_cell());
    }
    HEAP.with(f)
}

#[inline(always)]
pub(crate) fn try_with_heap_cell<R>(f: impl FnOnce(&RefCell<Heap>) -> R) -> Option<R> {
    if SINGLE_THREADED.load(Ordering::Relaxed) {
        return Some(f(single_heap_cell()));
    }
    HEAP.try_with(f).ok()
}

#[inline(always)]
pub(crate) unsafe fn single_heap_mut() -> &'static mut Heap {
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
pub(crate) fn icnt(h: *const CuneObjHeader) -> u32 {
    unsafe {
        if ((*h).icnt_flags & (FLAG_NO_GC | FLAG_SHARED)) != 0 {
            0
        } else {
            (*h).icnt_flags & ICNT_MASK
        }
    }
}

#[inline]
pub(crate) fn icnt_inc(h: *mut CuneObjHeader) {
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
pub(crate) fn icnt_dec(h: *mut CuneObjHeader) {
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

pub(crate) fn mark_push(heap: &mut Heap, h: *mut CuneObjHeader) {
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
pub(crate) fn gc_write_barrier(h: *mut CuneObjHeader) {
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

pub(crate) fn shared_free(h: *mut CuneObjHeader) {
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
pub(crate) unsafe fn release_header(ptr: *mut c_void, dec_icnt: bool) {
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

pub(crate) fn heap_start_sweep_inner(heap: &mut Heap) {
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

pub(crate) fn heap_step_inner(heap: &mut Heap, budget: usize) -> bool {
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
pub(crate) fn free_heap_slot(heap: &mut Heap, h: *mut CuneObjHeader, fallback_desc: *const CuneTypeDesc) {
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

pub(crate) fn run_pending_drops_batch(mut batch: Vec<(*mut CuneObjHeader, *const CuneTypeDesc)>) {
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

pub(crate) fn run_pending_drops() {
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
        let (mut head, _) = SMALL_OBJ_ARR.with(|c| c.replace((0, 0)));
        while head != 0 {
            unsafe {
                let mut arr = Box::from_raw(head as *mut CuneArr);
                let next = if arr.cap > 0 {
                    if arr.data.is_null() { 0 } else { *(arr.data as *const usize) }
                } else {
                    arr.data as usize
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

