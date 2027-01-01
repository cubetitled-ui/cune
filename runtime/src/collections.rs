//! Arrays, maps, and sets.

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
use crate::io::*;
use crate::ffi::*;

unsafe extern "C" {
    fn memchr(s: *const c_void, c: i32, n: usize) -> *const c_void;
}



// ── Reference arrays (no CoW) ──────────────────────────────────────────────

pub(crate) const ARR_FLAG_OBJ: u32 = 1 << 31;
pub(crate) const ARR_FLAG_ARR: u32 = 1 << 30;
pub(crate) const ARR_ELEM_MASK: u32 = (1 << 30) - 1;
pub(crate) const ARR_DATA_ALIGN: usize = 8;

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

pub(crate) const _: () = assert!(std::mem::size_of::<CuneArr>() == 40);

#[inline]
pub(crate) unsafe fn arr_alloc_bytes(bytes: usize) -> *mut u8 {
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
pub(crate) unsafe fn arr_dealloc_raw(data: *mut u8, cap: usize, elem_size: usize) {
    let old_bytes = cap.saturating_mul(elem_size);
    if old_bytes > 0 && !data.is_null() {
        let layout = unsafe { std::alloc::Layout::from_size_align_unchecked(old_bytes, ARR_DATA_ALIGN) };
        unsafe { std::alloc::dealloc(data, layout) };
    }
}

impl CuneArr {
    #[inline]
    pub(crate) fn elem_size(&self) -> usize {
        (self.flags_elem & ARR_ELEM_MASK) as usize
    }

    #[inline]
    pub(crate) fn is_obj(&self) -> bool {
        (self.flags_elem & ARR_FLAG_OBJ) != 0
    }

    #[inline]
    fn is_arr(&self) -> bool {
        (self.flags_elem & ARR_FLAG_ARR) != 0
    }

    #[inline]
    pub(crate) unsafe fn dealloc_data(&mut self) {
        unsafe { arr_dealloc_raw(self.data, self.cap, self.elem_size()) };
        self.data = ptr::null_mut();
        self.cap = 0;
    }

    #[inline]
    pub(crate) unsafe fn set_cap_elems(&mut self, new_cap: usize) {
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
    pub(crate) unsafe fn grow_for(&mut self, add_elems: usize) {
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
    pub(crate) static SMALL_ARR: std::cell::Cell<(usize, u32)> = const { std::cell::Cell::new((0, 0)) };
    pub(crate) static SMALL_OBJ_ARR: std::cell::Cell<(usize, u32)> = const { std::cell::Cell::new((0, 0)) };
}

#[inline]
pub(crate) fn cune_arr_new_cap(elem_size: usize, cap: usize) -> *mut CuneArr {
    debug_assert!(elem_size <= ARR_ELEM_MASK as usize);
    if elem_size == 8 && cap <= 64 {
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
    let (head, head_count) = SMALL_OBJ_ARR.with(|c| c.get());
    if head != 0 {
        let a = head as *mut CuneArr;
        unsafe {
            let arr = &mut *a;
            let next = if arr.cap > 0 {
                if arr.data.is_null() { 0 } else { *(arr.data as *const usize) }
            } else {
                arr.data as usize
            };
            SMALL_OBJ_ARR.with(|c| c.set((next, head_count.saturating_sub(1))));
            if arr.cap == 0 {
                arr.data = ptr::null_mut();
            }
            arr.len = 0;
            arr.iter_count = 0;
            arr.rc = 1;
            arr.heap_owners = 0;
            arr.flags_elem = ARR_FLAG_OBJ | (elem_size as u32);
        }
        return a;
    }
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
            if cap > 0 && cap <= 64 && !(*a).data.is_null() {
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
            let poolable = is_obj && cap <= 64 && (cap == 0 || !data.is_null())
                && SMALL_OBJ_ARR.with(|c| c.get().1 < 4096);
            if (is_obj || is_arr) && !poolable {
                let key = a as usize;
                let _ = try_with_heap_cell(|cell| {
                    if let Ok(mut heap) = cell.try_borrow_mut() {
                        heap.obj_cols.remove(&key);
                    }
                });
            }
            if is_obj {
                (*a).len = 0;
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
                if poolable {
                    let pushed = SMALL_OBJ_ARR.with(|c| {
                        let (head, cnt) = c.get();
                        if cnt < 4096 {
                            if (*a).cap > 0 {
                                *((*a).data as *mut usize) = head;
                            } else {
                                (*a).data = head as *mut u8;
                            }
                            (*a).iter_count = 0;
                            (*a).heap_owners = 0;
                            (*a).rc = 1;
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
                        copy_bytes(dst.add(off), sep_bytes.as_ptr(), sep_bytes.len());
                        off += sep_bytes.len();
                    }
                    let p = *ptrs.add(i);
                    if !p.is_null() {
                        let blen = cstr_len_fast(p);
                        if blen == 1 {
                            *dst.add(off) = *(p as *const u8);
                            off += 1;
                        } else if blen > 0 {
                            copy_bytes(dst.add(off), p as *const u8, blen);
                            off += blen;
                        }
                    }
                }
            } else {
                for i in 0..n {
                    if i > 0 && !sep_bytes.is_empty() {
                        copy_bytes(dst.add(off), sep_bytes.as_ptr(), sep_bytes.len());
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
                        if blen == 1 {
                            *dst.add(off) = *(p as *const u8);
                            off += 1;
                        } else if blen > 0 {
                            copy_bytes(dst.add(off), p as *const u8, blen);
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

pub(crate) fn arena_join_owned(items: &[String], sep: &[u8]) -> *const c_char {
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

pub(crate) fn read_obj_ptr(bytes: &[u8]) -> *mut CuneObjHeader {
    let mut p: *mut CuneObjHeader = ptr::null_mut();
    let n = std::mem::size_of::<*mut CuneObjHeader>().min(bytes.len());
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), (&mut p as *mut *mut CuneObjHeader).cast(), n);
    }
    p
}

pub(crate) static HASH_SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

#[inline]
pub(crate) fn hash_seed() -> u64 {
    *HASH_SEED.get_or_init(|| {
        use std::hash::{BuildHasher, Hasher};
        let rs = std::collections::hash_map::RandomState::new();
        let mut h = rs.build_hasher();
        h.write_u64(0x243f_6a88_85a3_08d3);
        h.finish()
    })
}

pub(crate) struct FastHasher {
    pub(crate) state: u64,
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
pub(crate) struct FastBuildHasher(u64);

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

pub(crate) type FastMap<K, V> = HashMap<K, V, FastBuildHasher>;

#[inline]
pub(crate) unsafe fn read_inline_val(val: *const u8, val_size: usize) -> [u8; 8] {
    if val_size == 8 {
        return unsafe { (val as *const u64).read_unaligned() }.to_ne_bytes();
    }
    let mut buf = [0u8; 8];
    let n = val_size.min(8);
    unsafe { ptr::copy_nonoverlapping(val, buf.as_mut_ptr(), n) };
    buf
}

#[inline]
pub(crate) unsafe fn write_inline_val(out: *mut u8, v: &[u8; 8], val_size: usize) {
    if val_size == 8 {
        unsafe { (out as *mut u64).write_unaligned(u64::from_ne_bytes(*v)) };
    } else {
        unsafe { ptr::copy_nonoverlapping(v.as_ptr(), out, val_size.min(8)) };
    }
}

pub(crate) struct MapInner<K> {
    pub(crate) items: FastMap<K, [u8; 8]>,
    pub(crate) iter_count: u32,
    pub(crate) is_obj: bool,
    pub(crate) heap_owners: u32,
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

pub(crate) fn map_set_entry<K: std::cmp::Eq + std::hash::Hash>(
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

pub(crate) fn map_remove_entry<K: std::cmp::Eq + std::hash::Hash, Q: ?Sized + std::hash::Hash + std::cmp::Eq>(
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

pub(crate) fn map_clear_entries<K>(inner: &Rc<RefCell<MapInner<K>>>) {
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

pub(crate) fn map_values_arr<K>(inner: &Rc<RefCell<MapInner<K>>>, val_size: usize) -> *mut CuneArr {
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

pub(crate) fn map_visit_entries<K>(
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

pub(crate) struct SsoKey {
    pub(crate) data: [u8; 24],
}

impl SsoKey {
    #[inline]
    pub(crate) fn from_str(s: &str) -> Self {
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
    pub(crate) static STREAM_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    pub(crate) static SCRATCH_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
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
pub(crate) struct I64Slot {
    pub(crate) key: i64,
    pub(crate) val: [u8; 8],
}

/// Compact open-addressing table for `Map<int, V>`.
/// Keys and 8-byte values live side by side; control bytes are kept separately.
pub(crate) struct I64Map {
    pub(crate) slots: Vec<I64Slot>,
    pub(crate) ctrl: Vec<u8>,
    pub(crate) len: usize,
    pub(crate) tombstones: usize,
}

impl I64Map {
    const EMPTY: u8 = 0;
    const FULL: u8 = 1;
    const TOMB: u8 = 2;

    #[inline]
    pub(crate) fn new() -> Self {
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
    pub(crate) fn values(&self) -> impl Iterator<Item = &[u8; 8]> {
        self.slots
            .iter()
            .zip(self.ctrl.iter())
            .filter_map(|(s, &c)| if c == Self::FULL { Some(&s.val) } else { None })
    }
}

pub(crate) struct IMapInner {
    pub(crate) items: I64Map,
    pub(crate) iter_count: u32,
    pub(crate) is_obj: bool,
    pub(crate) heap_owners: u32,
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

pub(crate) fn imap_set_entry(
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

pub(crate) fn imap_remove_entry(inner: &Rc<RefCell<IMapInner>>, key: i64) -> bool {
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

pub(crate) fn imap_clear_entries(inner: &Rc<RefCell<IMapInner>>) {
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

pub(crate) fn imap_values_arr(inner: &Rc<RefCell<IMapInner>>, val_size: usize) -> *mut CuneArr {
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

pub(crate) fn imap_visit_entries(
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

pub(crate) struct SetInner<T> {
    pub(crate) items: HashSet<T, FastBuildHasher>,
    pub(crate) iter_count: u32,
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

pub(crate) fn canon_f64_bits(v: f64) -> u64 {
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

pub(crate) struct OSetInner {
    pub(crate) items: HashSet<usize, FastBuildHasher>,
    pub(crate) iter_count: u32,
    pub(crate) heap_owners: u32,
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

pub(crate) fn register_oset(inner: &Rc<RefCell<OSetInner>>) {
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

pub(crate) fn oset_build_from(keys: HashSet<usize, FastBuildHasher>) -> *mut CuneOSet {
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

