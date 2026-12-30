//! Real LLVM 21 IR backend for `cunec`.
//! Emits opaque-pointer LLVM IR (`.ll`) targeting the pure-Rust `libcune_rt.a` runtime.
//! Zero C11 code generation.

mod classes;
mod functions;
mod stmts;
mod exprs;
mod closures;
mod calls;
mod serde;
mod types;
mod analysis;

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::ast::*;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum LTy {
    Void,
    Int,
    Float,
    Bool,
    Str,
    Path,
    File,
    Error,
    Enum(String),
    Class(String),
    Trait(String),
    Array(Box<LTy>),
    Bytes,
    Set(Box<LTy>),
    Map(Box<LTy>, Box<LTy>),
    Chan(Box<LTy>),
    Task,
    Opt(Box<LTy>),
    Res(Box<LTy>),
    UnitRes,
    /// First-class closure: pointer to a heap closure object `{ header, fn_ptr, captures... }`.
    Fn {
        params: Vec<LTy>,
        ret: Box<LTy>,
    },
}

impl LTy {
    fn from_type_expr(
        te: &TypeExpr,
        enums: &HashSet<String>,
        classes: &HashSet<String>,
        traits: &HashSet<String>,
    ) -> Self {
        match te {
            TypeExpr::Optional(inner) => {
                LTy::Opt(Box::new(LTy::from_type_expr(inner, enums, classes, traits)))
            }
            TypeExpr::Array(inner) => {
                LTy::Array(Box::new(LTy::from_type_expr(inner, enums, classes, traits)))
            }
            TypeExpr::Set(inner) => {
                LTy::Set(Box::new(LTy::from_type_expr(inner, enums, classes, traits)))
            }
            TypeExpr::Fn { params, ret, fallible } => {
                let inner = ret
                    .as_ref()
                    .map(|r| LTy::from_type_expr(r, enums, classes, traits))
                    .unwrap_or(LTy::Void);
                let ret_ty = if *fallible {
                    if ret.is_none() {
                        LTy::UnitRes
                    } else {
                        LTy::Res(Box::new(inner))
                    }
                } else {
                    inner
                };
                LTy::Fn {
                    params: params
                        .iter()
                        .map(|p| LTy::from_type_expr(p, enums, classes, traits))
                        .collect(),
                    ret: Box::new(ret_ty),
                }
            }
            TypeExpr::Named(name, args) => match name.as_str() {
                "int" => LTy::Int,
                "float" => LTy::Float,
                "bool" => LTy::Bool,
                "str" => LTy::Str,
                "Bytes" => LTy::Bytes,
                "Path" => LTy::Path,
                "File" => LTy::File,
                "Error" => LTy::Error,
                "Task" if !classes.contains("Task") => LTy::Task,
                "Map" if args.len() == 2 => LTy::Map(
                    Box::new(LTy::from_type_expr(&args[0], enums, classes, traits)),
                    Box::new(LTy::from_type_expr(&args[1], enums, classes, traits)),
                ),
                "Channel" if args.len() == 1 => {
                    LTy::Chan(Box::new(LTy::from_type_expr(&args[0], enums, classes, traits)))
                }
                _ if enums.contains(name) => LTy::Enum(name.clone()),
                _ if classes.contains(name) => LTy::Class(name.clone()),
                _ if traits.contains(name) => LTy::Trait(name.clone()),
                _ => LTy::Int,
            },
        }
    }

    fn ir_ty(&self) -> &'static str {
        match self {
            LTy::Void => "void",
            LTy::Int => "i64",
            LTy::Enum(_) => "i32",
            LTy::Float => "double",
            LTy::Bool => "i1",
            LTy::Str
            | LTy::Path
            | LTy::File
            | LTy::Class(_)
            | LTy::Array(_)
            | LTy::Bytes
            | LTy::Set(_)
            | LTy::Map(_, _)
            | LTy::Chan(_)
            | LTy::Task
            | LTy::Fn { .. } => "ptr",
            LTy::Trait(_) => "%CuneTrait",
            LTy::Error => "%CuneError",
            LTy::UnitRes => "%CuneUnitRes",
            LTy::Opt(inner) => match inner.ir_ty() {
                "i64" => "%CuneOpt_i64",
                "i32" => "%CuneOpt_i32",
                "double" => "%CuneOpt_f64",
                "i1" => "%CuneOpt_i1",
                "%CuneTrait" => "%CuneOpt_trait",
                _ => "%CuneOpt_ptr",
            },
            LTy::Res(inner) => match inner.ir_ty() {
                "i64" => "%CuneRes_i64",
                "i32" => "%CuneRes_i32",
                "double" => "%CuneRes_f64",
                "i1" => "%CuneRes_i1",
                "%CuneTrait" => "%CuneRes_trait",
                "%CuneOpt_i64" => "%CuneRes_opt_i64",
                "%CuneOpt_i32" => "%CuneRes_opt_i32",
                "%CuneOpt_f64" => "%CuneRes_opt_f64",
                "%CuneOpt_i1" => "%CuneRes_opt_i1",
                "%CuneOpt_trait" => "%CuneRes_opt_trait",
                "%CuneOpt_ptr" => "%CuneRes_opt_ptr",
                _ => "%CuneRes_ptr",
            },
        }
    }

    fn size_bytes(&self) -> usize {
        match self {
            LTy::Bool => 1,
            LTy::Enum(_) => 4,
            LTy::Error => 8,
            LTy::UnitRes | LTy::Trait(_) => 16,
            LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Trait(_)) => 24,
            LTy::Opt(_) => 16,
            LTy::Res(inner) if matches!(inner.as_ref(), LTy::Trait(_)) => 32,
            LTy::Res(_) => 24,
            LTy::Fn { .. } => 8,
            _ => 8,
        }
    }
}

#[derive(Clone)]
struct LocalSlot {
    ptr: String,
    ty: LTy,
    borrowed: bool,
}

#[derive(Clone)]
pub(super) struct HoistedFieldArrView {
    arr_ptr: String,
    data: String,
    len: String,
    iter: String,
    rc: String,
    elem_ty: LTy,
}

pub struct LlvmCodegen {
    globals: String,
    defs: String,
    body: String,
    enum_names: HashSet<String>,
    class_names: HashSet<String>,
    trait_names: HashSet<String>,
    enums: HashMap<String, Vec<String>>,
    consts: HashMap<String, Expr>,
    classes: HashMap<String, ClassDecl>,
    traits: HashMap<String, TraitDecl>,
    class_field_idx: HashMap<String, HashMap<String, (usize, LTy)>>,
    class_sizes: HashMap<String, usize>,
    class_needs_gc: HashMap<String, bool>,
    fns: HashMap<String, FnDecl>,
    sendable_classes: HashSet<String>,
    has_concurrency: bool,
    str_lits: HashMap<String, String>,
    reg_counter: usize,
    lbl_counter: usize,
    str_counter: usize,
    env: Vec<HashMap<String, LocalSlot>>,
    loop_stack: Vec<(String /* break */, String /* continue */, usize /* env depth of loop body */)>,
    active_iter_guards: Vec<(String, &'static str, &'static str, String)>,
    in_bounds_vars: HashMap<String, HashSet<String>>,
    in_bounds_offset_vars: HashMap<String, HashSet<String>>,
    in_bounds_pos_offset: HashMap<String, HashMap<String, i64>>,
    in_bounds_affine: HashSet<(String /* arr */, String /* idx */, String /* base */)>,
    in_bounds_affine_exprs: Vec<(String /* arr */, String /* idx */, Expr /* base */)>,
    in_bounds_sub_vars: HashSet<(String /* arr */, String /* idx */, String /* off_var */)>,
    hoisted_arr_data: HashMap<String /* arr */, String /* %data_ptr */>,
    hoisted_self_field_views: HashMap<String, HoistedFieldArrView>,
    hoisted_local_arr_views: HashMap<String, HoistedFieldArrView>,
    /// Hoisted pure-ASCII strings proven in-bounds in the current fast range loop:
    /// `name -> (ptr_reg, idx_var, min_sub_off, max_sub_off)`.
    hoisted_ascii_strs: HashMap<String, (String, String, i64, i64)>,
    /// Hoisted single-byte ASCII char variables: `name -> i8_val`.
    hoisted_ascii_chars: HashMap<String, String>,
    /// Hoisted non-negative pure-ASCII byte lengths for immutable `str` variables
    /// (`0` if the string is non-ASCII, so `icmp ult idx, alen` is always false).
    hoisted_ascii_lens: HashMap<String, String>,
    /// Hoisted byte lengths for immutable `str` variables in loops:
    /// `name -> (s_ptr_reg, byte_len_reg)`.
    hoisted_str_byte_lens: HashMap<String, (String, String)>,
    arr_alias_meta: HashMap<String, String>,
    meta_counter: usize,
    meta_defs: String,
    likely_prof_id: Option<usize>,
    unlikely_prof_id: Option<usize>,
    arr_tbaa_ids: Option<[usize; 7]>,
    flat_write_safe: HashMap<String, HashSet<String>>,
    grow_str_vars: HashSet<String>,
    consume_lines_calls: HashSet<usize>,
    scratch_split_calls: HashSet<usize>,
    hoisted_len: Vec<HashMap<String, String>>,
    borrow_next_let: bool,
    cur_fn_name: String,
    cur_fn_ro_params: Vec<(String, usize)>,
    use_scratch_split: bool,
    /// Active loop bodies' STR_POOL marks (aligned with `loop_stack`), so
    /// `break`/`continue` can reset the pool for the iteration being left.
    loop_pool_marks: Vec<Option<String>>,
    /// Heap closure object created for the most recent raw C callback (passed as `ctx`).
    raw_cb_ctx: Option<String>,
    extra_types: std::cell::RefCell<Vec<(String, LTy)>>,
    lambda_ret_stack: Vec<(Option<String>, String, Option<LTy>, usize, usize)>,
    current_class: Option<String>,
    current_fn_ret: RetType,
    is_main: bool,
    terminated: bool,
    fn_defers: Vec<(String /* flag ptr */, Expr)>,
    fn_defer_total: usize,
    fn_defer_cursor: usize,
    need_json_write: HashSet<String>,
    need_json_read: HashSet<String>,
    need_toml_read: HashSet<String>,
    need_csv_read: HashSet<String>,
    need_csv_write: HashSet<String>,
    allow_internal_builtins: bool,
    closure_counter: usize,
    /// Guards recursive user-function body checks in `expr_may_alloc_str`.
    alloc_scan_depth: std::cell::Cell<u32>,
}

const RT_DECLS: &str = r#"target triple = "x86_64-pc-linux-gnu"
@.cune_empty2 = private unnamed_addr constant [2 x i8] zeroinitializer

%CuneNoGcHeader = type { i32, i32 }
%CuneObjHeader = type { i32, i32, i32, i32 }
%CuneClosure = type { %CuneObjHeader, ptr }
%CuneTypeDesc = type { ptr, ptr, ptr, i1, i1, i64 }
%CuneTrait = type { ptr, ptr }
%CuneError = type { ptr }
%CuneUnitRes = type { i1, ptr }
%CuneOpt_i64 = type { i1, i64 }
%CuneOpt_i32 = type { i1, i32 }
%CuneOpt_f64 = type { i1, double }
%CuneOpt_i1 = type { i1, i1 }
%CuneOpt_ptr = type { i1, ptr }
%CuneOpt_trait = type { i1, %CuneTrait }
%CuneRes_i64 = type { i1, i64, %CuneError }
%CuneRes_i32 = type { i1, i32, %CuneError }
%CuneRes_f64 = type { i1, double, %CuneError }
%CuneRes_i1 = type { i1, i1, %CuneError }
%CuneRes_ptr = type { i1, ptr, %CuneError }
%CuneRes_trait = type { i1, %CuneTrait, %CuneError }
%CuneRes_opt_i64 = type { i1, %CuneOpt_i64, %CuneError }
%CuneRes_opt_i32 = type { i1, %CuneOpt_i32, %CuneError }
%CuneRes_opt_f64 = type { i1, %CuneOpt_f64, %CuneError }
%CuneRes_opt_i1 = type { i1, %CuneOpt_i1, %CuneError }
%CuneRes_opt_ptr = type { i1, %CuneOpt_ptr, %CuneError }
%CuneRes_opt_trait = type { i1, %CuneOpt_trait, %CuneError }

declare void @cune_panic(ptr) noreturn
declare void @cune_eprintln(ptr)
declare ptr @cune_fmt_int(i64)
declare ptr @cune_fmt_float(double)
declare ptr @cune_float_to_fixed(double, i64)
declare ptr @cune_fmt_bool(i1 zeroext)
declare ptr @cune_fmt_str(ptr)
declare ptr @cune_fmt_str_debug(ptr)
declare void @cune_assert(i1 zeroext, ptr)
declare i64 @cune_str_pool_len() nounwind willreturn
declare ptr @cune_str_cat(ptr, ptr)
declare ptr @cune_str_cat_unique(ptr, ptr)
declare ptr @cune_str_cat_unique_lit_int(ptr, ptr, i64)
declare ptr @cune_str_cat_unique_int_lit(ptr, i64, ptr)
declare ptr @cune_str_from_int(i64)
declare ptr @cune_str_cat_int(ptr, i64)
declare ptr @cune_str_int_cat(i64, ptr)
declare i1 @cune_str_eq(ptr, ptr) memory(read) nounwind willreturn
declare i1 @cune_str_char_eq(ptr, i64, ptr, i64) nounwind willreturn
declare i1 @cune_str_char_eq_lit(ptr, i64, i32) nounwind willreturn
declare i64 @cune_str_cmp(ptr, ptr) memory(read) nounwind willreturn
declare i64 @cune_str_len(ptr) nounwind willreturn
declare i64 @cune_str_byte_len(ptr) memory(read) nounwind willreturn
declare i64 @cune_str_ascii_len(ptr) nounwind willreturn
declare ptr @cune_str_trim(ptr)
declare ptr @cune_str_dup_owned(ptr)
declare void @cune_str_free_owned(ptr)
@CUNE_GC_FAST_OK = external global i8
declare ptr @cune_str_upper(ptr)
declare ptr @cune_str_lower(ptr)
declare i1 @cune_str_contains(ptr, ptr) memory(read) nounwind willreturn
declare i1 @cune_str_starts_with(ptr, ptr) memory(read) nounwind willreturn
declare i1 @cune_str_ends_with(ptr, ptr) memory(read) nounwind willreturn
declare ptr @cune_str_replace(ptr, ptr, ptr)
declare ptr @cune_str_split(ptr, ptr)
declare ptr @cune_str_split_scratch_new(ptr, ptr)
declare i64 @cune_str_find(ptr, ptr, ptr) nounwind willreturn
declare i64 @cune_str_find_from(ptr, ptr, i64, ptr) nounwind willreturn
declare i64 @cune_str_byte_at(ptr, i64) memory(read) nounwind willreturn
declare ptr @cune_str_slice(ptr, i64, i64)
declare ptr @cune_str_byte_slice(ptr, i64, i64)
declare i64 @cune_str_u64_at(ptr, i64)
declare ptr @cune_str_at(ptr, i64)
declare ptr @cune_str_repeat(ptr, i64)
declare ptr @cune_str_reverse(ptr)
declare ptr @cune_str_pad_left(ptr, i64, ptr)
declare ptr @cune_str_pad_right(ptr, i64, ptr)
declare i64 @cune_str_count(ptr, ptr)
declare ptr @cune_str_chars(ptr)
declare ptr @cune_str_bytes(ptr)
declare noalias nonnull ptr @cune_str_to_bytes(ptr)
declare ptr @cune_bytes_to_str_raw(ptr, ptr, ptr)
declare ptr @cune_str_lines(ptr)
declare ptr @cune_str_lines_inplace(ptr)
declare i1 @cune_str_lines_inplace_init(ptr, ptr, ptr)
declare ptr @cune_str_lines_next(ptr, ptr)
declare i64 @cune_math_abs_int(i64) memory(none) nounwind willreturn
declare double @cune_math_abs_float(double) memory(none) nounwind willreturn
declare i64 @cune_math_min_int(i64, i64) memory(none) nounwind willreturn
declare i64 @cune_math_max_int(i64, i64) memory(none) nounwind willreturn
declare double @cune_math_min_float(double, double) memory(none) nounwind willreturn
declare double @cune_math_max_float(double, double) memory(none) nounwind willreturn
declare i64 @cune_math_clamp_int(i64, i64, i64) memory(none) nounwind willreturn
declare double @cune_math_clamp_float(double, double, double) memory(none) nounwind willreturn
declare double @cune_math_sqrt(double) memory(none) nounwind willreturn
declare double @cune_math_pow(double, double) memory(none) nounwind willreturn
declare double @cune_math_floor(double) memory(none) nounwind willreturn
declare double @cune_math_ceil(double) memory(none) nounwind willreturn
declare double @cune_math_round(double) memory(none) nounwind willreturn
declare double @cune_math_sin(double) memory(none) nounwind willreturn
declare double @cune_math_cos(double) memory(none) nounwind willreturn
declare double @cune_math_tan(double) memory(none) nounwind willreturn
declare double @cune_math_log(double) memory(none) nounwind willreturn
declare double @cune_math_exp(double) memory(none) nounwind willreturn
declare double @cune_math_log2(double) memory(none) nounwind willreturn
declare double @cune_math_log10(double) memory(none) nounwind willreturn
declare double @cune_math_asin(double) memory(none) nounwind willreturn
declare double @cune_math_acos(double) memory(none) nounwind willreturn
declare double @cune_math_atan(double) memory(none) nounwind willreturn
declare double @cune_math_atan2(double, double) memory(none) nounwind willreturn
declare double @cune_math_hypot(double, double) memory(none) nounwind willreturn
declare double @cune_math_trunc(double) memory(none) nounwind willreturn
declare i64 @cune_math_sign_int(i64) memory(none) nounwind willreturn
declare double @cune_math_sign_float(double) memory(none) nounwind willreturn
declare double @cune_math_deg(double) memory(none) nounwind willreturn
declare double @cune_math_rad(double) memory(none) nounwind willreturn
declare double @llvm.sqrt.f64(double)
declare double @llvm.fabs.f64(double)
declare double @llvm.floor.f64(double)
declare double @llvm.ceil.f64(double)
declare double @llvm.round.f64(double)
declare double @llvm.trunc.f64(double)
declare double @llvm.minnum.f64(double, double)
declare void @llvm.memcpy.p0.p0.i64(ptr noalias nocapture writeonly, ptr noalias nocapture readonly, i64, i1 immarg)
declare double @llvm.maxnum.f64(double, double)
declare double @llvm.exp.f64(double)
declare double @llvm.log.f64(double)
declare double @llvm.log2.f64(double)
declare double @llvm.log10.f64(double)
declare double @llvm.sin.f64(double)
declare double @llvm.cos.f64(double)
declare double @llvm.pow.f64(double, double)
declare i64 @llvm.ctlz.i64(i64, i1 immarg)
declare void @cune_println_str(ptr)
declare void @cune_println_int(i64)
declare void @cune_println_float(double)
declare void @cune_println_bool(i1 zeroext)
declare i64 @cune_parse_int_raw(ptr, ptr)
declare double @cune_parse_float_raw(ptr, ptr)
declare noalias nonnull ptr @cune_alloc_obj(i64, ptr)
declare noalias nonnull ptr @cune_alloc_obj_nogc_unzeroed(i64, ptr)
declare void @cune_retain(ptr) nounwind willreturn
declare void @cune_release(ptr) nounwind willreturn
declare void @cune_unlink_release(ptr) nounwind willreturn
declare void @cune_link_field(ptr, ptr) nounwind willreturn
declare i64 @cune_str_pool_mark() nounwind willreturn
declare void @cune_str_pool_reset(i64) nounwind willreturn
declare ptr @cune_str_buf_new(i64)
declare void @cune_str_buf_push_cstr(ptr, ptr)
declare void @cune_str_buf_push_bytes(ptr, ptr, i64)
declare void @cune_str_buf_push_i64(ptr, i64)
declare void @cune_str_buf_push_f64(ptr, double)
declare void @cune_str_buf_push_bool(ptr, i1 zeroext)
declare ptr @cune_str_buf_finish(ptr)
declare void @cune_heap_sweep_all()
declare i64 @cune_heap_live()
declare void @cune_heap_shutdown()
declare noalias nonnull ptr @cune_arr_new(i64)
declare noalias nonnull ptr @cune_arr_new_arr()
declare noalias nonnull ptr @cune_arr_new_obj()
declare noalias ptr @cune_arr_clone(ptr) nounwind willreturn
declare void @cune_arr_free(ptr) nounwind willreturn
declare void @cune_arr_visit(ptr, ptr, ptr)
declare i32 @cune_arr_rc(ptr) memory(read) nounwind willreturn
declare i64 @cune_arr_len(ptr) memory(read) nounwind willreturn
declare ptr @cune_arr_data(ptr) memory(read) nounwind willreturn
declare i64 @cune_arr_check_index(ptr, i64) memory(read)
declare void @cune_arr_iter_enter(ptr) nounwind willreturn
declare void @cune_arr_iter_exit(ptr) nounwind willreturn
declare void @cune_arr_push_raw(ptr, ptr)
declare void @cune_arr_push_i64(ptr, i64)
declare void @cune_arr_push_ptr(ptr, ptr)
declare void @cune_arr_push_f64(ptr, double)
declare void @cune_arr_push_bool(ptr, i1 zeroext)
declare void @cune_arr_set_raw(ptr, i64, ptr)
declare void @cune_arr_swap(ptr, i64, i64) memory(argmem: readwrite)
declare i64 @cune_arr_u64_at(ptr, i64)
declare void @cune_arr_sort_pairs_int(ptr, ptr)
declare void @cune_arr_reserve(ptr, i64)
declare void @cune_arr_append_u64(ptr, i64)
declare void @cune_arr_sort_int(ptr)
declare void @cune_arr_sort_float(ptr)
declare void @cune_arr_sort_str(ptr)
declare void @cune_arr_sort_cmp_i64(ptr, ptr, ptr)
declare ptr @cune_arr_sorted_int(ptr)
declare ptr @cune_arr_sorted_float(ptr)
declare ptr @cune_arr_sorted_str(ptr)
declare void @cune_arr_clear(ptr)
declare i1 @cune_arr_pop_raw(ptr, ptr)
declare void @cune_arr_reverse(ptr)
declare ptr @cune_arr_reversed(ptr)
declare void @cune_arr_heap_attach(ptr)
declare void @cune_arr_heap_detach(ptr)
declare i64 @cune_arr_index_of_bytes(ptr, ptr, ptr)
declare i64 @cune_arr_index_of_float(ptr, double, ptr)
declare i64 @cune_arr_index_of_str(ptr, ptr, ptr)
declare i1 @cune_arr_contains_bytes(ptr, ptr)
declare i1 @cune_arr_contains_float(ptr, double)
declare i1 @cune_arr_contains_str(ptr, ptr)
declare ptr @cune_arr_join_str(ptr, ptr)
declare ptr @cune_arr_join_int(ptr, ptr)
declare ptr @cune_arr_join_float(ptr, ptr)
declare ptr @cune_arr_join_bool(ptr, ptr)
declare i1 @cune_arr_get_raw(ptr, i64, ptr)
declare ptr @cune_arr_slice(ptr, i64, i64)
declare ptr @cune_arr_par_map_raw(ptr, i64, ptr, ptr)
declare ptr @cune_arr_par_map_str_out(ptr, ptr, ptr)
declare void @cune_map_heap_attach(ptr)
declare void @cune_map_heap_detach(ptr)
declare void @cune_imap_heap_attach(ptr)
declare void @cune_imap_heap_detach(ptr)
declare void @cune_oset_heap_attach(ptr)
declare void @cune_oset_heap_detach(ptr)
declare noalias nonnull ptr @cune_map_new(i64)
declare noalias nonnull ptr @cune_map_new_obj()
declare noalias ptr @cune_map_clone(ptr) nounwind willreturn
declare void @cune_map_free(ptr)
declare void @cune_map_set_raw(ptr, ptr, ptr)
declare i1 @cune_map_get_raw(ptr, ptr, ptr)
declare i64 @cune_map_add_i64(ptr, ptr, i64, i64)
declare double @cune_map_add_f64(ptr, ptr, double, double)
declare i1 @cune_map_has(ptr, ptr) memory(read) nounwind willreturn
declare i1 @cune_map_remove(ptr, ptr)
declare void @cune_map_clear(ptr)
declare i64 @cune_map_len(ptr) memory(read) nounwind willreturn
declare ptr @cune_map_keys(ptr)
declare ptr @cune_map_values(ptr)
declare void @cune_map_visit(ptr, ptr, ptr)
declare void @cune_map_iter_enter(ptr) nounwind willreturn
declare void @cune_map_iter_exit(ptr) nounwind willreturn
declare noalias nonnull ptr @cune_imap_new(i64)
declare noalias nonnull ptr @cune_imap_new_obj()
declare noalias ptr @cune_imap_clone(ptr) nounwind willreturn
declare void @cune_imap_free(ptr)
declare void @cune_imap_set_raw(ptr, i64, ptr)
declare i1 @cune_imap_get_raw(ptr, i64, ptr)
declare i64 @cune_imap_get_i64(ptr, i64)
declare void @cune_imap_set_i64(ptr, i64, i64)
declare i64 @cune_imap_add_i64(ptr, i64, i64, i64)
declare double @cune_imap_add_f64(ptr, i64, double, double)
declare i1 @cune_imap_has(ptr, i64) memory(read) nounwind willreturn
declare i1 @cune_imap_remove(ptr, i64)
declare void @cune_imap_clear(ptr)
declare i64 @cune_imap_len(ptr) memory(read) nounwind willreturn
declare ptr @cune_imap_keys(ptr)
declare ptr @cune_imap_values(ptr)
declare void @cune_imap_visit(ptr, ptr, ptr)
declare void @cune_imap_iter_enter(ptr) nounwind willreturn
declare void @cune_imap_iter_exit(ptr) nounwind willreturn
declare noalias nonnull ptr @cune_set_new() nounwind willreturn
declare noalias ptr @cune_set_clone(ptr) nounwind willreturn
declare void @cune_set_free(ptr)
declare void @cune_set_add(ptr, ptr)
declare i1 @cune_set_remove(ptr, ptr)
declare void @cune_set_clear(ptr)
declare ptr @cune_set_union(ptr, ptr)
declare ptr @cune_set_intersect(ptr, ptr)
declare ptr @cune_set_diff(ptr, ptr)
declare i1 @cune_set_contains(ptr, ptr)
declare i64 @cune_set_len(ptr) nounwind willreturn
declare ptr @cune_set_values(ptr)
declare void @cune_set_iter_enter(ptr) nounwind willreturn
declare void @cune_set_iter_exit(ptr) nounwind willreturn
declare noalias nonnull ptr @cune_iset_new() nounwind willreturn
declare noalias ptr @cune_iset_clone(ptr) nounwind willreturn
declare void @cune_iset_free(ptr)
declare void @cune_iset_add(ptr, i64)
declare i1 @cune_iset_remove(ptr, i64)
declare void @cune_iset_clear(ptr)
declare ptr @cune_iset_union(ptr, ptr)
declare ptr @cune_iset_intersect(ptr, ptr)
declare ptr @cune_iset_diff(ptr, ptr)
declare i1 @cune_iset_contains(ptr, i64)
declare i64 @cune_iset_len(ptr) nounwind willreturn
declare ptr @cune_iset_values(ptr)
declare void @cune_iset_iter_enter(ptr) nounwind willreturn
declare void @cune_iset_iter_exit(ptr) nounwind willreturn
declare noalias nonnull ptr @cune_fset_new() nounwind willreturn
declare noalias ptr @cune_fset_clone(ptr) nounwind willreturn
declare void @cune_fset_free(ptr)
declare void @cune_fset_add(ptr, double)
declare i1 @cune_fset_remove(ptr, double)
declare void @cune_fset_clear(ptr)
declare ptr @cune_fset_union(ptr, ptr)
declare ptr @cune_fset_intersect(ptr, ptr)
declare ptr @cune_fset_diff(ptr, ptr)
declare i1 @cune_fset_contains(ptr, double)
declare i64 @cune_fset_len(ptr) nounwind willreturn
declare ptr @cune_fset_values(ptr)
declare void @cune_fset_iter_enter(ptr) nounwind willreturn
declare void @cune_fset_iter_exit(ptr) nounwind willreturn
declare noalias nonnull ptr @cune_oset_new() nounwind willreturn
declare noalias ptr @cune_oset_clone(ptr) nounwind willreturn
declare void @cune_oset_free(ptr)
declare void @cune_oset_add(ptr, ptr)
declare i1 @cune_oset_remove(ptr, ptr)
declare void @cune_oset_clear(ptr)
declare ptr @cune_oset_union(ptr, ptr)
declare ptr @cune_oset_intersect(ptr, ptr)
declare ptr @cune_oset_diff(ptr, ptr)
declare void @cune_oset_visit(ptr, ptr, ptr)
declare i1 @cune_oset_contains(ptr, ptr)
declare i64 @cune_oset_len(ptr) nounwind willreturn
declare ptr @cune_oset_values(ptr)
declare void @cune_oset_iter_enter(ptr) nounwind willreturn
declare void @cune_oset_iter_exit(ptr) nounwind willreturn
declare void @cune_sys_init(i32, ptr)
declare void @cune_set_single_threaded()
declare ptr @cune_sys_args()
declare ptr @cune_sys_env_raw(ptr, ptr)
declare ptr @cune_sys_cwd_raw(ptr, ptr)
declare %CuneUnitRes @cune_sys_chdir(ptr)
declare ptr @cune_sys_home_raw(ptr)
declare ptr @cune_sys_platform()
declare ptr @cune_sys_arch()
declare i64 @cune_sys_pid()
declare i64 @cune_sys_exec_raw(ptr, ptr, ptr, ptr)
declare ptr @cune_sys_capture_raw(ptr, ptr, ptr, ptr)
declare ptr @cune_io_read_line(ptr)
declare ptr @cune_io_read_all_raw(ptr, ptr)
declare ptr @cune_io_read_all_bytes_raw(ptr, ptr)
declare void @cune_io_write(ptr)
declare void @cune_io_write_bytes(ptr)
declare void @cune_io_writeln(ptr)
declare void @cune_io_ewrite(ptr)
declare void @cune_io_flush()
declare void @cune_sys_exit(i64)
declare i1 @cune_fs_exists(ptr)
declare i1 @cune_fs_is_dir(ptr)
declare i1 @cune_fs_is_file(ptr)
declare ptr @cune_fs_read_raw(ptr, ptr, ptr)
declare ptr @cune_fs_read_raw_bytes(ptr, ptr, ptr)
declare ptr @cune_fs_read_bytes_raw(ptr, ptr, ptr)
declare %CuneUnitRes @cune_fs_write_bytes(ptr, ptr)
declare %CuneUnitRes @cune_fs_write_ints(ptr, ptr)
declare ptr @cune_fs_lines_open(ptr)
declare ptr @cune_fs_lines_next(ptr)
declare ptr @cune_fs_lines_next_copy(ptr)
declare void @cune_fs_lines_close(ptr)
declare void @cune_io_foreach_line_raw(ptr, ptr, ptr, ptr, ptr)
declare void @cune_str_split_scratch(ptr, ptr, ptr)
declare %CuneUnitRes @cune_fs_write(ptr, ptr)
declare %CuneUnitRes @cune_fs_append(ptr, ptr)
declare %CuneUnitRes @cune_fs_remove(ptr)
declare %CuneUnitRes @cune_fs_remove_all(ptr)
declare %CuneUnitRes @cune_fs_mkdir(ptr)
declare i64 @cune_fs_size_raw(ptr, ptr, ptr)
declare ptr @cune_fs_list_dir_raw(ptr, ptr, ptr)
declare %CuneUnitRes @cune_fs_copy(ptr, ptr)
declare %CuneUnitRes @cune_fs_rename(ptr, ptr)
declare ptr @cune_path_join(ptr, ptr)
declare ptr @cune_path_dirname(ptr)
declare ptr @cune_path_basename(ptr)
declare ptr @cune_path_stem(ptr)
declare ptr @cune_path_ext(ptr)
declare ptr @cune_path_normalize(ptr)
declare i1 @cune_path_is_abs(ptr)
declare ptr @cune_path_abs_raw(ptr, ptr, ptr)
declare i64 @cune_time_now_ms()
declare i64 @cune_time_now_secs()
declare i64 @cune_time_monotonic_ns()
declare void @cune_time_sleep_ms(i64)
declare void @cune_rand_seed(i64)
declare i64 @cune_rand_int(i64, i64)
declare double @cune_rand_float()
declare i1 @cune_rand_bool()
declare ptr @cune_ffi_sym(ptr, ptr)
declare i64 @cune_ffi_sym_raw(ptr, ptr, ptr, ptr)
declare i64 @cune_ffi_alloc(i64)
declare void @cune_ffi_free(i64)
declare i64 @cune_ffi_read_u8(i64, i64)
declare void @cune_ffi_write_u8(i64, i64, i64)
declare i64 @cune_ffi_read_i32(i64, i64)
declare void @cune_ffi_write_i32(i64, i64, i64)
declare i64 @cune_ffi_read_u32(i64, i64)
declare void @cune_ffi_write_u32(i64, i64, i64)
declare i64 @cune_ffi_read_i64(i64, i64)
declare void @cune_ffi_write_i64(i64, i64, i64)
declare double @cune_ffi_read_f32(i64, i64)
declare void @cune_ffi_write_f32(i64, i64, double)
declare double @cune_ffi_read_f64(i64, i64)
declare void @cune_ffi_write_f64(i64, i64, double)
declare ptr @cune_ffi_read_cstr(i64)
declare void @cune_ffi_write_f64_buf(i64, ptr)
declare ptr @cune_ffi_read_f64_buf(i64, i64)
declare void @cune_ffi_write_u32_buf(i64, ptr)
declare ptr @cune_file_open_write(ptr, ptr, ptr)
declare %CuneUnitRes @cune_file_write(ptr, ptr)
declare void @cune_file_close(ptr)
declare void @cune_file_free(ptr)
declare ptr @cune_csv_resolve_input(ptr, ptr, ptr)
declare ptr @cune_json_prettify(ptr)
declare ptr @cune_chan_new(i64)
declare void @cune_chan_set_capacity(ptr, i64)
declare ptr @cune_chan_new_obj()
declare noalias ptr @cune_chan_clone(ptr) nounwind willreturn
declare void @cune_chan_send_raw(ptr, ptr)
declare i1 @cune_chan_recv_raw(ptr, ptr)
declare void @cune_chan_send_i64(ptr, i64)
declare i64 @cune_chan_recv_i64(ptr, ptr)
declare void @cune_chan_send_str(ptr, ptr)
declare i1 @cune_chan_recv_str(ptr, ptr)
declare void @cune_chan_close(ptr)
declare void @cune_chan_release(ptr)
declare ptr @cune_spawn_chan(ptr, ptr)
declare ptr @cune_spawn_chan2(ptr, ptr, ptr)
declare void @cune_join(ptr)
declare noalias nonnull ptr @cune_sb_new() nounwind willreturn
declare void @cune_sb_push(ptr, ptr)
declare void @cune_sb_push_json_str(ptr, ptr)
declare void @cune_sb_push_csv_field(ptr, ptr)
declare ptr @cune_sb_take(ptr)
declare i1 @cune_cycle_stack_has(ptr, i32, ptr)
declare ptr @cune_parser_new(ptr)
declare void @cune_parser_free(ptr)
declare i1 @cune_parser_had_error(ptr)
declare i1 @cune_json_expect_obj_start(ptr)
declare i1 @cune_json_at_obj_end(ptr)
declare i1 @cune_json_expect_colon(ptr)
declare ptr @cune_json_parse_str(ptr, ptr)
declare i64 @cune_json_parse_int(ptr, ptr)
declare double @cune_json_parse_float(ptr, ptr)
declare i1 @cune_json_parse_bool(ptr, ptr)
declare i1 @cune_json_consume_null(ptr)
declare ptr @cune_json_skip_value(ptr, ptr)
declare i1 @cune_json_expect_arr_start(ptr)
declare i1 @cune_json_at_arr_end(ptr)
declare ptr @cune_csv_parse_row(ptr, ptr)
declare ptr @cune_toml_next_key(ptr, ptr)
declare void @cune_toml_skip_line(ptr)
declare i1 @cune_ptr_is_null(ptr)
"#;

impl LlvmCodegen {
    pub fn new(sendable_classes: HashSet<String>) -> Self {
        Self {
            globals: String::new(),
            defs: String::new(),
            body: String::new(),
            enum_names: HashSet::new(),
            consts: HashMap::new(),
            class_names: HashSet::new(),
            trait_names: HashSet::new(),
            enums: HashMap::new(),
            classes: HashMap::new(),
            traits: HashMap::new(),
            class_field_idx: HashMap::new(),
            class_sizes: HashMap::new(),
            class_needs_gc: HashMap::new(),
            fns: HashMap::new(),
            sendable_classes,
            has_concurrency: true,
            str_lits: HashMap::new(),
            reg_counter: 0,
            lbl_counter: 0,
            str_counter: 0,
            env: Vec::new(),
            loop_stack: Vec::new(),
            active_iter_guards: Vec::new(),
            in_bounds_vars: HashMap::new(),
            in_bounds_offset_vars: HashMap::new(),
            in_bounds_pos_offset: HashMap::new(),
            in_bounds_affine: HashSet::new(),
            in_bounds_affine_exprs: Vec::new(),
            in_bounds_sub_vars: HashSet::new(),
            hoisted_arr_data: HashMap::new(),
            hoisted_self_field_views: HashMap::new(),
            hoisted_local_arr_views: HashMap::new(),
            hoisted_ascii_strs: HashMap::new(),
            hoisted_ascii_chars: HashMap::new(),
            hoisted_ascii_lens: HashMap::new(),
            hoisted_str_byte_lens: HashMap::new(),
            arr_alias_meta: HashMap::new(),
            meta_counter: 0,
            meta_defs: String::new(),
            likely_prof_id: None,
            unlikely_prof_id: None,
            arr_tbaa_ids: None,
            flat_write_safe: HashMap::new(),
            grow_str_vars: HashSet::new(),
            consume_lines_calls: HashSet::new(),
            scratch_split_calls: HashSet::new(),
            hoisted_len: Vec::new(),
            borrow_next_let: false,
            cur_fn_name: String::new(),
            cur_fn_ro_params: Vec::new(),
            use_scratch_split: false,
            loop_pool_marks: Vec::new(),
            raw_cb_ctx: None,
            extra_types: std::cell::RefCell::new(Vec::new()),
            lambda_ret_stack: Vec::new(),
            current_class: None,
            current_fn_ret: RetType::Unit,
            is_main: false,
            terminated: false,
            fn_defers: Vec::new(),
            fn_defer_total: 0,
            fn_defer_cursor: 0,
            need_json_write: HashSet::new(),
            need_json_read: HashSet::new(),
            need_toml_read: HashSet::new(),
            need_csv_read: HashSet::new(),
            need_csv_write: HashSet::new(),
            allow_internal_builtins: false,
            closure_counter: 0,
            alloc_scan_depth: std::cell::Cell::new(0),
        }
    }

    /// Enable test-only builtins (`gc.live`, `gc.sweep`) for internal memory tests.
    pub fn with_internal_builtins(mut self, enable: bool) -> Self {
        self.allow_internal_builtins = enable;
        self
    }

    fn reg(&mut self) -> String {
        self.reg_counter += 1;
        format!("%r{}", self.reg_counter)
    }

    fn lbl(&mut self, prefix: &str) -> String {
        self.lbl_counter += 1;
        format!("{prefix}_{}", self.lbl_counter)
    }

    fn str_global(&mut self, s: &str) -> String {
        if let Some(name) = self.str_lits.get(s) {
            return name.clone();
        }
        self.str_counter += 1;
        let name = format!("@.str.{}", self.str_counter);
        let bytes = s.as_bytes();
        let mut esc = String::new();
        for &b in bytes {
            if (0x20..=0x7E).contains(&b) && b != b'"' && b != b'\\' {
                esc.push(b as char);
            } else {
                let _ = write!(esc, "\\{b:02X}");
            }
        }
        // Two terminating NULs: the inline str comparisons may peek at [1]
        // even when the literal is empty.
        let len = bytes.len() + 2;
        let _ = writeln!(
            self.globals,
            "{name} = private unnamed_addr constant [{len} x i8] c\"{esc}\\00\\00\""
        );
        self.str_lits.insert(s.to_string(), name.clone());
        name
    }

    fn emit_str_ptr(&mut self, s: &str) -> String {
        self.str_global(s)
    }

    fn push_env(&mut self) {
        self.env.push(HashMap::new());
    }

    fn pop_env(&mut self) {
        self.env.pop();
    }

    fn bind_slot(&mut self, name: String, ptr: String, ty: LTy) {
        if let Some(s) = self.env.last_mut() {
            s.insert(name, LocalSlot { ptr, ty, borrowed: false });
        }
    }

    fn bind_slot_borrowed(&mut self, name: String, ptr: String, ty: LTy) {
        if let Some(s) = self.env.last_mut() {
            s.insert(name, LocalSlot { ptr, ty, borrowed: true });
        }
    }

    fn emit_stmts(&mut self, stmts: &[Stmt]) {
        let mut i = 0;
        while i < stmts.len() {
            if self.terminated {
                break;
            }
            let s = &stmts[i];
            if i + 1 < stmts.len() && self.try_emit_fused_map_update(s, &stmts[i + 1]) {
                i += 2;
                continue;
            }
            if let Some(consumed) = self.try_emit_fused_pipeline_stmts(&stmts[i..]) {
                i += consumed;
                continue;
            }
            let can_borrow = match s {
                Stmt::Let { is_var: false, name, init: Expr::Index { object, index, .. }, .. } => {
                    if let Expr::Ident(arr_n, _) = object.as_ref() {
                        let ro_self = if !self.cur_fn_name.is_empty() {
                            self.cur_fn_ro_params
                                .iter()
                                .find(|(n, _)| n == arr_n)
                                .map(|(_, idx)| (self.cur_fn_name.as_str(), *idx))
                        } else {
                            None
                        };
                        matches!(self.lookup_slot(arr_n).map(|sl| sl.ty), Some(LTy::Array(_)))
                            && !Self::expr_mutates_var(index, arr_n)
                            && Self::stmts_safe_borrow(&stmts[i + 1..], name, arr_n, ro_self)
                    } else {
                        false
                    }
                }
                Stmt::Let { is_var: false, name, init: Expr::Field { object, .. }, .. } => {
                    if let Expr::Ident(obj_n, _) = object.as_ref() {
                        let is_class = matches!(
                            self.lookup_slot(obj_n).map(|sl| sl.ty),
                            Some(LTy::Class(_))
                        );
                        if is_class {
                            let ro_self = if !self.cur_fn_name.is_empty() {
                                self.cur_fn_ro_params
                                    .iter()
                                    .find(|(n, _)| n == obj_n)
                                    .map(|(_, idx)| (self.cur_fn_name.as_str(), *idx))
                            } else {
                                None
                            };
                            Self::stmts_safe_borrow(&stmts[i + 1..], name, obj_n, ro_self)
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                Stmt::Let { is_var: false, name, init: Expr::Or { lhs, rhs, .. }, .. } => {
                    let diverges = matches!(
                        rhs,
                        OrRhs::Return(_) | OrRhs::Fail(_) | OrRhs::Break | OrRhs::Continue
                    );
                    if !diverges {
                        false
                    } else if let Expr::Ident(opt_n, _) = lhs.as_ref() {
                        let is_opt_rc = matches!(
                            self.lookup_slot(opt_n).map(|sl| sl.ty),
                            Some(LTy::Opt(inner))
                                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. })
                        );
                        if is_opt_rc {
                            let ro_self = if !self.cur_fn_name.is_empty() {
                                self.cur_fn_ro_params
                                    .iter()
                                    .find(|(n, _)| n == opt_n)
                                    .map(|(_, idx)| (self.cur_fn_name.as_str(), *idx))
                            } else {
                                None
                            };
                            Self::stmts_safe_borrow(&stmts[i + 1..], name, opt_n, ro_self)
                        } else {
                            false
                        }
                    } else if let Expr::Field { object, .. } = lhs.as_ref()
                        && let Expr::Ident(obj_n, _) = object.as_ref()
                    {
                        let is_class = matches!(
                            self.lookup_slot(obj_n).map(|sl| sl.ty),
                            Some(LTy::Class(_))
                        );
                        let is_opt_rc = matches!(
                            self.infer_raw_lty(lhs),
                            LTy::Opt(inner)
                                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. })
                        );
                        if is_class && is_opt_rc {
                            let ro_self = if !self.cur_fn_name.is_empty() {
                                self.cur_fn_ro_params
                                    .iter()
                                    .find(|(n, _)| n == obj_n)
                                    .map(|(_, idx)| (self.cur_fn_name.as_str(), *idx))
                            } else {
                                None
                            };
                            Self::stmts_safe_borrow(&stmts[i + 1..], name, obj_n, ro_self)
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                Stmt::IfLet { name, expr, then_body, .. } => {
                    let src_name = match expr {
                        Expr::Field { object, .. } => match object.as_ref() {
                            Expr::Ident(obj_n, _)
                                if matches!(
                                    self.lookup_slot(obj_n).map(|sl| sl.ty),
                                    Some(LTy::Class(_))
                                ) =>
                            {
                                Some(obj_n.as_str())
                            }
                            _ => None,
                        },
                        Expr::Index { object, index, .. } => match object.as_ref() {
                            Expr::Ident(arr_n, _)
                                if matches!(
                                    self.lookup_slot(arr_n).map(|sl| sl.ty),
                                    Some(LTy::Array(_))
                                ) && !Self::expr_mutates_var(index, arr_n) =>
                            {
                                Some(arr_n.as_str())
                            }
                            _ => None,
                        },
                        Expr::Ident(opt_n, _)
                            if matches!(
                                self.lookup_slot(opt_n).map(|sl| sl.ty),
                                Some(LTy::Opt(inner))
                                    if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. })
                            ) =>
                        {
                            Some(opt_n.as_str())
                        }
                        _ => None,
                    };
                    if let Some(src_n) = src_name {
                        let ro_self = if !self.cur_fn_name.is_empty() {
                            self.cur_fn_ro_params
                                .iter()
                                .find(|(n, _)| n == src_n)
                                .map(|(_, idx)| (self.cur_fn_name.as_str(), *idx))
                        } else {
                            None
                        };
                        Self::stmts_safe_borrow(then_body, name, src_n, ro_self)
                    } else {
                        false
                    }
                }
                _ => false,
            };
            let prev = self.borrow_next_let;
            self.borrow_next_let = can_borrow;
            self.emit_stmt(s);
            self.borrow_next_let = prev;
            i += 1;
        }
    }

    fn likely_prof_meta(&mut self) -> String {
        let id = match self.likely_prof_id {
            Some(id) => id,
            None => {
                let id = self.meta_counter;
                self.meta_counter += 1;
                let _ = writeln!(self.meta_defs, "!{id} = !{{!\"branch_weights\", i32 2000, i32 1}}");
                self.likely_prof_id = Some(id);
                id
            }
        };
        format!(", !prof !{id}")
    }

    /// Lazily emit TBAA metadata tags separating each `CuneArr` header field
    /// and array element storage (`[raw_data, len, iter, rc, cap, elem, class_field]`).
    fn arr_tbaa_ids(&mut self) -> [usize; 7] {
        if let Some(ids) = self.arr_tbaa_ids {
            return ids;
        }
        let root = self.meta_counter;
        self.meta_counter += 1;
        let _ = writeln!(self.meta_defs, "!{root} = !{{!\"cune_tbaa\"}}");
        let names = [
            "arr_raw_data",
            "arr_len",
            "arr_iter",
            "arr_rc",
            "arr_cap",
            "arr_elem",
            "class_field",
        ];
        let mut ids = [0usize; 7];
        for (i, nm) in names.iter().enumerate() {
            let ty_id = self.meta_counter;
            let tag_id = self.meta_counter + 1;
            self.meta_counter += 2;
            let _ = writeln!(self.meta_defs, "!{ty_id} = !{{!\"{nm}\", !{root}, i64 0}}");
            let _ = writeln!(self.meta_defs, "!{tag_id} = !{{!{ty_id}, !{ty_id}, i64 0}}");
            ids[i] = tag_id;
        }
        self.arr_tbaa_ids = Some(ids);
        ids
    }

    fn tbaa_arr_md(&mut self, slot: usize) -> String {
        let id = self.arr_tbaa_ids()[slot];
        format!(", !tbaa !{id}")
    }

    /// TBAA tag for primitive class-field loads/stores. Distinct from the
    /// CuneArr/array-element tags so LLVM can hoist field array pointers/lengths
    /// out of loops that write array elements through the same class.
    fn tbaa_class_md(&mut self) -> String {
        let id = self.arr_tbaa_ids()[6];
        format!(", !tbaa !{id}")
    }

    fn expr_is_neg_of(e: &Expr, d: &Expr) -> bool {
        match (e, d) {
            (Expr::Unary { op: UnaryOp::Neg, expr: inner, .. }, _) => {
                Self::expr_is_pure_key_match(inner, d)
            }
            (Expr::Int(a, _), Expr::Int(b, _)) => b.checked_neg() == Some(*a),
            (Expr::Float(a, _), Expr::Float(b, _)) => *a == -*b,
            _ => false,
        }
    }

    fn extract_single_map_assign<'a>(
        stmts: &'a [Stmt],
        map_n: &str,
        key_e: &Expr,
    ) -> Option<(AssignOp, &'a Expr)> {
        if stmts.len() != 1 {
            return None;
        }
        let Stmt::Assign {
            target: Expr::Index { object, index, .. },
            op,
            value,
            ..
        } = &stmts[0]
        else {
            return None;
        };
        if !matches!(object.as_ref(), Expr::Ident(n, _) if n == map_n)
            || !Self::expr_is_pure_key_match(index, key_e)
        {
            return None;
        }
        Some((*op, value))
    }

    fn try_emit_fused_if_map_update(
        &mut self,
        cond: &Expr,
        then_body: &[Stmt],
        else_body: Option<&[Stmt]>,
    ) -> bool {
        let Some(eb) = else_body else { return false };
        let Expr::Call { callee, args, .. } = cond else { return false };
        if args.len() != 1 { return false; }
        let Expr::Field { object, field, .. } = callee.as_ref() else { return false };
        if field != "has" { return false; }
        let Expr::Ident(map_n, _) = object.as_ref() else { return false };
        let key_e = &args[0].value;
        let Some((t_op, t_val)) = Self::extract_single_map_assign(then_body, map_n, key_e) else {
            return false;
        };
        let Some((AssignOp::Assign, e_val)) = Self::extract_single_map_assign(eb, map_n, key_e) else {
            return false;
        };
        let is_same_map_idx = |e: &Expr| -> bool {
            matches!(
                e,
                Expr::Index { object: o, index: idx, .. }
                    if matches!(o.as_ref(), Expr::Ident(n, _) if n == map_n)
                        && Self::expr_is_pure_key_match(idx, key_e)
            )
        };
        let (delta_e, neg) = match t_op {
            AssignOp::PlusEq if Self::expr_is_pure_key_match(t_val, e_val) => (t_val, false),
            AssignOp::MinusEq if Self::expr_is_neg_of(e_val, t_val) => (t_val, true),
            AssignOp::Assign => match t_val {
                Expr::Binary { op: BinOp::Add, lhs, rhs, .. }
                    if is_same_map_idx(lhs) && Self::expr_is_pure_key_match(rhs, e_val) =>
                {
                    (rhs.as_ref(), false)
                }
                Expr::Binary { op: BinOp::Add, lhs, rhs, .. }
                    if is_same_map_idx(rhs) && Self::expr_is_pure_key_match(lhs, e_val) =>
                {
                    (lhs.as_ref(), false)
                }
                Expr::Binary { op: BinOp::Sub, lhs, rhs, .. }
                    if is_same_map_idx(lhs) && Self::expr_is_neg_of(e_val, rhs) =>
                {
                    (rhs.as_ref(), true)
                }
                _ => return false,
            },
            _ => return false,
        };
        if Self::expr_refs_var(delta_e, map_n) {
            return false;
        }
        self.emit_map_add_call(map_n, key_e, None, delta_e, neg).is_some()
    }

    fn try_emit_fused_iflet_map_update(
        &mut self,
        name: &str,
        expr: &Expr,
        then_body: &[Stmt],
        else_body: Option<&[Stmt]>,
    ) -> bool {
        let Some(eb) = else_body else { return false };
        let Expr::Call { callee, args, .. } = expr else { return false };
        if args.len() != 1 { return false; }
        let Expr::Field { object, field, .. } = callee.as_ref() else { return false };
        if field != "get" { return false; }
        let Expr::Ident(map_n, _) = object.as_ref() else { return false };
        let key_e = &args[0].value;
        let Some((AssignOp::Assign, t_val)) = Self::extract_single_map_assign(then_body, map_n, key_e) else {
            return false;
        };
        let Some((AssignOp::Assign, e_val)) = Self::extract_single_map_assign(eb, map_n, key_e) else {
            return false;
        };
        let Expr::Binary { op, lhs, rhs, .. } = t_val else { return false };
        let (delta_e, neg) = match op {
            BinOp::Add
                if matches!(lhs.as_ref(), Expr::Ident(n, _) if n == name)
                    && Self::expr_is_pure_key_match(rhs, e_val) =>
            {
                (rhs.as_ref(), false)
            }
            BinOp::Add
                if matches!(rhs.as_ref(), Expr::Ident(n, _) if n == name)
                    && Self::expr_is_pure_key_match(lhs, e_val) =>
            {
                (lhs.as_ref(), false)
            }
            BinOp::Sub
                if matches!(lhs.as_ref(), Expr::Ident(n, _) if n == name)
                    && Self::expr_is_neg_of(e_val, rhs) =>
            {
                (rhs.as_ref(), true)
            }
            _ => return false,
        };
        if Self::expr_refs_var(delta_e, name) || Self::expr_refs_var(delta_e, map_n) {
            return false;
        }
        self.emit_map_add_call(map_n, key_e, None, delta_e, neg).is_some()
    }

    fn unlikely_prof_meta(&mut self) -> String {
        let id = match self.unlikely_prof_id {
            Some(id) => id,
            None => {
                let id = self.meta_counter;
                self.meta_counter += 1;
                let _ = writeln!(self.meta_defs, "!{id} = !{{!\"branch_weights\", i32 1, i32 2000}}");
                self.unlikely_prof_id = Some(id);
                id
            }
        };
        format!(", !prof !{id}")
    }

    fn match_map_get_or(e: &Expr) -> Option<(&str, &Expr, &Expr)> {
        let Expr::Or { lhs, rhs: OrRhs::Value(def), .. } = e else {
            return None;
        };
        let Expr::Call { callee, args, .. } = lhs.as_ref() else {
            return None;
        };
        if args.len() != 1 {
            return None;
        }
        let Expr::Field { object, field, .. } = callee.as_ref() else {
            return None;
        };
        if field != "get" {
            return None;
        }
        let Expr::Ident(map_n, _) = object.as_ref() else {
            return None;
        };
        Some((map_n.as_str(), &args[0].value, def.as_ref()))
    }

    fn expr_is_pure_key_match(a: &Expr, b: &Expr) -> bool {
        match (a, b) {
            (Expr::Ident(x, _), Expr::Ident(y, _)) => x == y,
            (Expr::Int(x, _), Expr::Int(y, _)) => x == y,
            (Expr::Str(x, _), Expr::Str(y, _)) => x == y,
            _ => false,
        }
    }

    fn expr_refs_var(e: &Expr, name: &str) -> bool {
        match e {
            Expr::Ident(n, _) => n == name,
            Expr::Binary { lhs, rhs, .. } => {
                Self::expr_refs_var(lhs, name) || Self::expr_refs_var(rhs, name)
            }
            Expr::Unary { expr: i, .. } | Expr::Field { object: i, .. } => {
                Self::expr_refs_var(i, name)
            }
            Expr::Index { object, index, .. } => {
                Self::expr_refs_var(object, name) || Self::expr_refs_var(index, name)
            }
            Expr::Call { callee, args, .. } => {
                Self::expr_refs_var(callee, name)
                    || args.iter().any(|a| Self::expr_refs_var(&a.value, name))
            }
            _ => false,
        }
    }

    fn emit_map_add_call(
        &mut self,
        map_name: &str,
        key_expr: &Expr,
        def_expr: Option<&Expr>,
        delta_expr: &Expr,
        negate: bool,
    ) -> Option<(String, LTy)> {
        if let Some(de) = def_expr {
            if !matches!(de, Expr::Int(..) | Expr::Float(..)) {
                return None;
            }
        }
        let mslot = self.lookup_slot(map_name)?;
        let LTy::Map(kty, vty) = mslot.ty.clone() else {
            return None;
        };
        if !matches!(*kty, LTy::Str | LTy::Int) || !matches!(*vty, LTy::Int | LTy::Float) {
            return None;
        }
        let map_p = self.load_slot(&mslot);
        let kv = self.emit_expr(key_expr, Some(&kty));
        let dv = if let Some(de) = def_expr {
            let dv_raw = self.emit_expr(de, Some(&vty));
            let def_ty = self.infer_lty(de);
            self.coerce_val_to_lty(dv_raw, &def_ty, &vty)
        } else if *vty == LTy::Int {
            "0".to_string()
        } else {
            "0.0".to_string()
        };
        let delta_raw = self.emit_expr(delta_expr, Some(&vty));
        let dt_ty = self.infer_lty(delta_expr);
        let mut delta = self.coerce_val_to_lty(delta_raw, &dt_ty, &vty);
        if negate {
            let neg = self.reg();
            if *vty == LTy::Int {
                let _ = writeln!(self.body, "  {neg} = sub i64 0, {delta}");
            } else {
                let _ = writeln!(self.body, "  {neg} = fneg double {delta}");
            }
            delta = neg;
        }
        let k_ir = if *kty == LTy::Int { "i64" } else { "ptr" };
        let v_ir = vty.ir_ty();
        let fname = match (*kty == LTy::Int, *vty == LTy::Float) {
            (false, false) => "cune_map_add_i64",
            (false, true) => "cune_map_add_f64",
            (true, false) => "cune_imap_add_i64",
            (true, true) => "cune_imap_add_f64",
        };
        let old = self.reg();
        let _ = writeln!(
            self.body,
            "  {old} = call {v_ir} @{fname}(ptr {map_p}, {k_ir} {kv}, {v_ir} {dv}, {v_ir} {delta})"
        );
        Some((old, *vty))
    }

    fn try_emit_fused_map_update(&mut self, s1: &Stmt, s2: &Stmt) -> bool {
        let Stmt::Let { is_var: false, name: prev_name, init, .. } = s1 else {
            return false;
        };
        let Some((map_n, key_e, def_e)) = Self::match_map_get_or(init) else {
            return false;
        };
        let Stmt::Assign {
            target: Expr::Index { object, index, .. },
            op: AssignOp::Assign,
            value,
            ..
        } = s2
        else {
            return false;
        };
        if !matches!(object.as_ref(), Expr::Ident(n, _) if n == map_n)
            || !Self::expr_is_pure_key_match(index, key_e)
        {
            return false;
        }
        let Expr::Binary { op, lhs, rhs, .. } = value else {
            return false;
        };
        let (delta_e, negate) = match op {
            BinOp::Add if matches!(lhs.as_ref(), Expr::Ident(n, _) if n == prev_name) => {
                (rhs.as_ref(), false)
            }
            BinOp::Add if matches!(rhs.as_ref(), Expr::Ident(n, _) if n == prev_name) => {
                (lhs.as_ref(), false)
            }
            BinOp::Sub if matches!(lhs.as_ref(), Expr::Ident(n, _) if n == prev_name) => {
                (rhs.as_ref(), true)
            }
            _ => return false,
        };
        if Self::expr_refs_var(delta_e, prev_name) || Self::expr_refs_var(delta_e, map_n) {
            return false;
        }
        if let Some((old_v, vty)) = self.emit_map_add_call(map_n, key_e, Some(def_e), delta_e, negate) {
            let ap = self.reg();
            let _ = writeln!(self.body, "  {ap} = alloca {}", vty.ir_ty());
            let _ = writeln!(self.body, "  store {} {old_v}, ptr {ap}", vty.ir_ty());
            self.bind_slot(prev_name.clone(), ap, vty);
            return true;
        }
        false
    }

    fn expr_mutates_var(e: &Expr, var: &str) -> bool {
        match e {
            Expr::Call { callee, args, .. } => {
                if let Expr::Field { object, field, .. } = callee.as_ref() {
                    if matches!(object.as_ref(), Expr::Ident(n, _) if n == var)
                        && matches!(
                            field.as_str(),
                            "append" | "pop" | "clear" | "remove" | "insert" | "swap"
                                | "resize" | "sort" | "reverse" | "extend"
                        )
                    {
                        return true;
                    }
                    if Self::expr_mutates_var(object, var) {
                        return true;
                    }
                } else if Self::expr_mutates_var(callee, var) {
                    return true;
                }
                args.iter().any(|a| {
                    matches!(&a.value, Expr::Ident(n, _) if n == var)
                        || Self::expr_mutates_var(&a.value, var)
                })
            }
            Expr::Binary { lhs, rhs, .. } => {
                Self::expr_mutates_var(lhs, var) || Self::expr_mutates_var(rhs, var)
            }
            Expr::Unary { expr: inner, .. } => Self::expr_mutates_var(inner, var),
            Expr::Field { object, .. } => Self::expr_mutates_var(object, var),
            Expr::Index { object, index, .. } => {
                Self::expr_mutates_var(object, var) || Self::expr_mutates_var(index, var)
            }
            Expr::InterpStr(segs, _) => segs.iter().any(|sg| match sg {
                InterpSegment::Expr { expr: ie, .. } => Self::expr_mutates_var(ie, var),
                _ => false,
            }),
            _ => false,
        }
    }

    fn expr_safe_borrow(e: &Expr, local: &str, arr: &str, ro_self: Option<(&str, usize)>) -> bool {
        match e {
            Expr::Ident(n, _) => n != local,
            Expr::Field { object, .. } => {
                if matches!(object.as_ref(), Expr::Ident(n, _) if n == local) {
                    return true;
                }
                Self::expr_safe_borrow(object, local, arr, ro_self)
            }
            Expr::Call { callee, args, .. } => {
                let is_ro_self_call = ro_self
                    .is_some_and(|(fn_n, _)| matches!(callee.as_ref(), Expr::Ident(c, _) if c == fn_n));
                if let Expr::Field { object, field, .. } = callee.as_ref() {
                    if matches!(object.as_ref(), Expr::Ident(n, _) if n == local) {
                        return false;
                    }
                    // Reject mutating methods on ANY variable (could alias `arr`)
                    // and arbitrary user methods that could mutate via aliases/globals.
                    if matches!(
                        field.as_str(),
                        "append" | "pop" | "clear" | "remove" | "insert" | "push" | "swap"
                            | "resize" | "sort" | "reverse" | "extend" | "set" | "add"
                    ) {
                        return false;
                    }
                    if !matches!(
                        field.as_str(),
                        "len" | "isEmpty" | "get" | "has" | "contains" | "startsWith"
                            | "endsWith" | "find" | "findFrom" | "indexOf" | "count"
                            | "trim" | "trimStart" | "trimEnd" | "strip" | "upper" | "lower"
                            | "slice" | "byteAt" | "charAt" | "parseInt" | "parseFloat"
                            | "sqrt" | "sin" | "cos" | "tan" | "abs" | "min" | "max"
                            | "floor" | "ceil" | "round" | "clamp"
                    ) {
                        return false;
                    }
                    if !Self::expr_safe_borrow(object, local, arr, ro_self) {
                        return false;
                    }
                } else if is_ro_self_call {
                    // verified by caller's ro_self param check
                } else if matches!(
                    callee.as_ref(),
                    Expr::Ident(fname, _)
                        if matches!(
                            fname.as_str(),
                            "len" | "int" | "float" | "bool" | "str" | "print" | "println"
                                | "eprint" | "eprintln" | "assert" | "abs" | "min" | "max"
                                | "parseInt" | "parseFloat"
                        )
                ) {
                    // pure / non-mutating builtin
                } else {
                    return false;
                }
                args.iter().enumerate().all(|(ai, a)| {
                    if let Expr::Ident(n, _) = &a.value {
                        if n == local {
                            return is_ro_self_call && ro_self.is_some_and(|(_, idx)| ai == idx);
                        }
                        if n == arr {
                            return is_ro_self_call && ro_self.is_some_and(|(_, idx)| ai == idx);
                        }
                    }
                    Self::expr_safe_borrow(&a.value, local, arr, ro_self)
                })
            }
            Expr::Binary { lhs, rhs, .. } => {
                Self::expr_safe_borrow(lhs, local, arr, ro_self)
                    && Self::expr_safe_borrow(rhs, local, arr, ro_self)
            }
            Expr::Unary { expr: inner, .. } => Self::expr_safe_borrow(inner, local, arr, ro_self),
            Expr::Index { object, index, .. } => {
                Self::expr_safe_borrow(object, local, arr, ro_self)
                    && Self::expr_safe_borrow(index, local, arr, ro_self)
            }
            Expr::InterpStr(segs, _) => segs.iter().all(|sg| match sg {
                InterpSegment::Expr { expr: ie, .. } => {
                    Self::expr_safe_borrow(ie, local, arr, ro_self)
                }
                _ => true,
            }),
            Expr::Or { lhs, rhs, .. } => {
                if !Self::expr_safe_borrow(lhs, local, arr, ro_self) {
                    return false;
                }
                match rhs {
                    OrRhs::Value(d) | OrRhs::Retry(d) => {
                        Self::expr_safe_borrow(d, local, arr, ro_self)
                    }
                    OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                        Self::stmts_safe_borrow(b, local, arr, ro_self)
                    }
                    OrRhs::Return(Some(e)) | OrRhs::Fail(e) => {
                        Self::expr_safe_borrow(e, local, arr, ro_self)
                    }
                    OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => true,
                }
            }
            Expr::Array(items, _) => {
                items.iter().all(|it| Self::expr_safe_borrow(it, local, arr, ro_self))
            }
            Expr::Int(..) | Expr::Float(..) | Expr::Bool(..) | Expr::Str(..) | Expr::Null(..) => true,
            _ => false,
        }
    }

    fn stmts_safe_borrow(stmts: &[Stmt], local: &str, arr: &str, ro_self: Option<(&str, usize)>) -> bool {
        for s in stmts {
            match s {
                Stmt::Let { name, init, .. } => {
                    if name == local
                        || name == arr
                        || !Self::expr_safe_borrow(init, local, arr, ro_self)
                    {
                        return false;
                    }
                }
                Stmt::Assign { target, value, .. } => {
                    match target {
                        Expr::Ident(n, _) if n == local || n == arr => return false,
                        Expr::Ident(_, _) => {}
                        Expr::Index { .. } | Expr::Field { .. } => return false,
                        _ => return false,
                    }
                    if !Self::expr_safe_borrow(value, local, arr, ro_self) {
                        return false;
                    }
                }
                Stmt::Expr(e, _) | Stmt::Fail(e, _) => {
                    if !Self::expr_safe_borrow(e, local, arr, ro_self) {
                        return false;
                    }
                }
                Stmt::Return(Some(e), _) => {
                    if !Self::expr_safe_borrow(e, local, arr, ro_self) {
                        return false;
                    }
                }
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
                Stmt::If { cond, then_body, else_body, .. } => {
                    if !Self::expr_safe_borrow(cond, local, arr, ro_self)
                        || !Self::stmts_safe_borrow(then_body, local, arr, ro_self)
                        || else_body
                            .as_ref()
                            .is_some_and(|eb| !Self::stmts_safe_borrow(eb, local, arr, ro_self))
                    {
                        return false;
                    }
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    if !Self::expr_safe_borrow(expr, local, arr, ro_self)
                        || !Self::stmts_safe_borrow(then_body, local, arr, ro_self)
                        || else_body
                            .as_ref()
                            .is_some_and(|eb| !Self::stmts_safe_borrow(eb, local, arr, ro_self))
                    {
                        return false;
                    }
                }
                Stmt::ForWhile { cond, body, .. } => {
                    if !Self::expr_safe_borrow(cond, local, arr, ro_self)
                        || !Self::stmts_safe_borrow(body, local, arr, ro_self)
                    {
                        return false;
                    }
                }
                Stmt::ForIn { iter, body, .. } => {
                    let iter_ok = match iter {
                        Expr::Range { start, end, .. } => {
                            Self::expr_safe_borrow(start, local, arr, ro_self)
                                && Self::expr_safe_borrow(end, local, arr, ro_self)
                        }
                        _ => Self::expr_safe_borrow(iter, local, arr, ro_self),
                    };
                    if !iter_ok || !Self::stmts_safe_borrow(body, local, arr, ro_self) {
                        return false;
                    }
                }
                Stmt::Arena(body, _) => {
                    if !Self::stmts_safe_borrow(body, local, arr, ro_self) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }

    fn lookup_slot(&self, name: &str) -> Option<LocalSlot> {
        for s in self.env.iter().rev() {
            if let Some(slot) = s.get(name) {
                return Some(slot.clone());
            }
        }
        None
    }

    fn lty(&self, te: &TypeExpr) -> LTy {
        LTy::from_type_expr(te, &self.enum_names, &self.class_names, &self.trait_names)
    }

    fn coerce_val_to_lty(&mut self, val: String, actual: &LTy, expected: &LTy) -> String {
        if let (LTy::Class(cn), LTy::Trait(tn)) = (actual, expected) {
            let r1 = self.reg();
            let r2 = self.reg();
            let _ = writeln!(self.body, "  {r1} = insertvalue %CuneTrait zeroinitializer, ptr {val}, 0");
            let _ = writeln!(self.body, "  {r2} = insertvalue %CuneTrait {r1}, ptr @__vtable_{tn}_{cn}, 1");
            return r2;
        }
        val
    }

    fn emit_read_path_to_res(&mut self, path_val: &str) -> (String, String, String) {
        let okp = self.reg();
        let errp = self.reg();
        let content = self.reg();
        let ok = self.reg();
        let err = self.reg();
        let _ = writeln!(self.body, "  {okp} = alloca i1");
        let _ = writeln!(self.body, "  {errp} = alloca ptr");
        let _ = writeln!(self.body, "  store ptr null, ptr {errp}");
        let _ = writeln!(self.body, "  {content} = call ptr @cune_fs_read_raw(ptr {path_val}, ptr {okp}, ptr {errp})");
        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
        (ok, content, err)
    }

    pub fn emit_program(mut self, prog: &Program) -> String {
        self.has_concurrency = Self::program_has_concurrency(prog);
        let mut trait_pairs: HashSet<(String, String)> = HashSet::new();
        for item in &prog.items {
            match item {
                Item::Const(c) => {
                    self.consts.insert(c.name.clone(), c.value.clone());
                }
                Item::Enum(e) => {
                    self.enum_names.insert(e.name.clone());
                    self.enums.insert(e.name.clone(), e.variants.clone());
                }
                Item::Class(c) => {
                    self.class_names.insert(c.name.clone());
                    self.classes.insert(c.name.clone(), c.clone());
                    for tn in &c.traits {
                        trait_pairs.insert((tn.clone(), c.name.clone()));
                    }
                }
                Item::Trait(t) => {
                    self.trait_names.insert(t.name.clone());
                    self.traits.insert(t.name.clone(), t.clone());
                }
                Item::Impl(imp) => {
                    trait_pairs.insert((imp.trait_name.clone(), imp.class_name.clone()));
                }
                Item::Fn(f) => {
                    self.fns.insert(f.name.clone(), f.clone());
                }
                Item::ExternFn(ef) => {
                    self.fns.insert(
                        ef.name.clone(),
                        FnDecl {
                            is_pub: ef.is_pub,
                            is_var: false,
                            name: ef.name.clone(),
                            type_params: Vec::new(),
                            params: ef.params.clone(),
                            ret: ef.ret.clone(),
                            body: Vec::new(),
                            span: ef.span,
                        },
                    );
                }
            }
        }

        // Emit enum name helpers.
        for item in &prog.items {
            if let Item::Enum(e) = item {
                self.emit_enum_helpers(e);
            }
        }

        // Emit class struct types & field indices:
        // 16-byte %CuneObjHeader for GC-tracked classes (needs_gc && !is_send),
        // 8-byte %CuneNoGcHeader for !needs_gc || is_send classes.
        let class_list: Vec<ClassDecl> = prog
            .items
            .iter()
            .filter_map(|it| if let Item::Class(c) = it { Some(c.clone()) } else { None })
            .collect();
        self.compute_class_needs_gc(&class_list);
        for item in &prog.items {
            if let Item::Class(c) = item {
                let is_send = self.has_concurrency && self.sendable_classes.contains(&c.name);
                let needs_gc = self.class_needs_gc.get(&c.name).copied().unwrap_or(true);
                let (hdr_ty, hdr_size) = if needs_gc && !is_send {
                    ("%CuneObjHeader", 16usize)
                } else {
                    ("%CuneNoGcHeader", 8usize)
                };
                let mut ftypes = vec![hdr_ty.to_string()];
                let mut fmap = HashMap::new();
                let mut byte_off = hdr_size;
                for (i, f) in c.header_fields.iter().chain(c.body_fields.iter()).enumerate() {
                    let ty = self.lty(&f.ty);
                    let falign = match ty {
                        LTy::Bool => 1,
                        _ => 8,
                    };
                    byte_off = (byte_off + falign - 1) & !(falign - 1);
                    byte_off += ty.size_bytes();
                    ftypes.push(ty.ir_ty().to_string());
                    fmap.insert(f.name.clone(), (i + 1, ty));
                }
                let size = (byte_off + 7) & !7;
                self.class_sizes.insert(c.name.clone(), size.max(8));
                self.class_field_idx.insert(c.name.clone(), fmap);
                let _ = writeln!(self.globals, "%{} = type {{ {} }}", c.name, ftypes.join(", "));
            }
        }

        // Emit class runtime hooks (visit, drop, DESC, debug, ctor).
        for c in &class_list {
            self.emit_class_hooks(c);
            self.emit_class_debug(c);
            self.emit_class_ctor(c);
        }

        // Emit static vtables for all `(Trait, Class)` conformances (inline & `impl`).
        let mut sorted_pairs: Vec<(String, String)> = trait_pairs.into_iter().collect();
        sorted_pairs.sort();
        for (tn, cn) in sorted_pairs {
            if let Some(td) = self.traits.get(&tn) {
                let n = td.methods.len();
                if n == 0 {
                    let _ = writeln!(
                        self.globals,
                        "@__vtable_{tn}_{cn} = internal constant [0 x ptr] zeroinitializer"
                    );
                } else {
                    let entries: Vec<String> = td
                        .methods
                        .iter()
                        .map(|m| format!("ptr @{cn}_{}", m.name))
                        .collect();
                    let _ = writeln!(
                        self.globals,
                        "@__vtable_{tn}_{cn} = internal constant [{n} x ptr] [{}]",
                        entries.join(", ")
                    );
                }
            }
        }

        // Emit class methods and top-level functions.
        for c in &class_list {
            self.current_class = Some(c.name.clone());
            for m in &c.methods {
                self.emit_fn(m, Some(&c.name));
            }
            self.current_class = None;
        }
        for item in &prog.items {
            match item {
                Item::Fn(f) => {
                    self.current_class = None;
                    self.emit_fn(f, None);
                }
                Item::ExternFn(ef) => {
                    self.emit_extern_fn(ef);
                }
                _ => {}
            }
        }

        // Transitive JSON write/read, TOML read, CSV read/write helpers.
        let mut jw_done = HashSet::new();
        let mut jw_q: Vec<String> = self.need_json_write.iter().cloned().collect();
        while let Some(cn) = jw_q.pop() {
            if !jw_done.insert(cn.clone()) {
                continue;
            }
            if let Some(c) = self.classes.get(&cn).cloned() {
                for f in c.header_fields.iter().chain(c.body_fields.iter()) {
                    if !f.is_pub {
                        continue;
                    }
                    let ty = self.lty(&f.ty);
                    if let LTy::Class(sub) = ty {
                        jw_q.push(sub);
                    } else if let LTy::Array(inner) = ty {
                        if let LTy::Class(sub) = *inner {
                            jw_q.push(sub);
                        }
                    }
                }
                self.emit_json_write_helper(&c);
            }
        }

        fn queue_json_read_classes(ty: &LTy, q: &mut Vec<String>) {
            match ty {
                LTy::Class(sub) => q.push(sub.clone()),
                LTy::Array(inner) | LTy::Opt(inner) => queue_json_read_classes(inner, q),
                _ => {}
            }
        }
        let mut jr_done = HashSet::new();
        let mut jr_q: Vec<String> = self.need_json_read.iter().cloned().collect();
        while let Some(cn) = jr_q.pop() {
            if !jr_done.insert(cn.clone()) {
                continue;
            }
            if let Some(c) = self.classes.get(&cn).cloned() {
                for f in c.header_fields.iter().chain(c.body_fields.iter()) {
                    if !f.is_pub {
                        continue;
                    }
                    let ty = self.lty(&f.ty);
                    queue_json_read_classes(&ty, &mut jr_q);
                }
                self.emit_json_read_helper(&c);
            }
        }

        let tomls: Vec<String> = self.need_toml_read.iter().cloned().collect();
        for cn in tomls {
            if let Some(c) = self.classes.get(&cn).cloned() {
                self.emit_toml_read_helper(&c);
            }
        }
        let csv_rs: Vec<String> = self.need_csv_read.iter().cloned().collect();
        for cn in csv_rs {
            if let Some(c) = self.classes.get(&cn).cloned() {
                self.emit_csv_read_helper(&c);
            }
        }
        let csv_ws: Vec<String> = self.need_csv_write.iter().cloned().collect();
        for cn in csv_ws {
            if let Some(c) = self.classes.get(&cn).cloned() {
                self.emit_csv_write_helper(&c);
            }
        }

        let mut out = String::new();
        out.push_str(RT_DECLS);
        out.push_str("\n@.cune_ascii_chars = private unnamed_addr constant [256 x i16] [");
        for b in 0..256usize {
            if b > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("i16 {b}"));
        }
        out.push_str("]\n");
        let lp = self.likely_prof_meta();
        let _ = writeln!(
            out,
            "\ndefine internal void @cune_retain_fast(ptr %p) alwaysinline nounwind willreturn {{\n\
entry:\n\
  %nn = icmp ne ptr %p, null\n\
  br i1 %nn, label %chk, label %done{lp}\n\
chk:\n\
  %fp = getelementptr inbounds i8, ptr %p, i64 4\n\
  %fl = load i32, ptr %fp\n\
  %tm = and i32 %fl, 1879048192\n\
  %ok = icmp eq i32 %tm, 268435456\n\
  br i1 %ok, label %fast, label %chk_gc{lp}\n\
chk_gc:\n\
  %sf = and i32 %fl, 1610612736\n\
  %not_sf = icmp eq i32 %sf, 0\n\
  %gok = load i8, ptr @CUNE_GC_FAST_OK\n\
  %gok1 = icmp ne i8 %gok, 0\n\
  %gc_ok = and i1 %not_sf, %gok1\n\
  br i1 %gc_ok, label %fast, label %slow{lp}\n\
fast:\n\
  %rc = load i32, ptr %p\n\
  %n = add i32 %rc, 1\n\
  store i32 %n, ptr %p\n\
  ret void\n\
slow:\n\
  tail call void @cune_retain(ptr %p)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n\
define internal void @cune_release_fast(ptr %p) alwaysinline nounwind willreturn {{\n\
entry:\n\
  %nn = icmp ne ptr %p, null\n\
  br i1 %nn, label %chk, label %done{lp}\n\
chk:\n\
  %fp = getelementptr inbounds i8, ptr %p, i64 4\n\
  %fl = load i32, ptr %fp\n\
  %tm = and i32 %fl, 1879048192\n\
  %ok1 = icmp eq i32 %tm, 268435456\n\
  br i1 %ok1, label %chk_rc, label %chk_gc{lp}\n\
chk_gc:\n\
  %sf = and i32 %fl, 1610612736\n\
  %not_sf = icmp eq i32 %sf, 0\n\
  %gok = load i8, ptr @CUNE_GC_FAST_OK\n\
  %gok1 = icmp ne i8 %gok, 0\n\
  %gc_ok = and i1 %not_sf, %gok1\n\
  br i1 %gc_ok, label %chk_rc, label %slow{lp}\n\
chk_rc:\n\
  %rc = load i32, ptr %p\n\
  %gt1 = icmp ugt i32 %rc, 1\n\
  br i1 %gt1, label %fast, label %slow{lp}\n\
fast:\n\
  %n = sub i32 %rc, 1\n\
  store i32 %n, ptr %p\n\
  ret void\n\
slow:\n\
  tail call void @cune_release(ptr %p)\n\
  ret void\n\
done:\n\
  ret void\n\
}}\n\
define internal void @cune_unlink_release_fast(ptr %p) alwaysinline nounwind willreturn {{\n\
entry:\n\
  %nn = icmp ne ptr %p, null\n\
  br i1 %nn, label %chk, label %done{lp}\n\
chk:\n\
  %fp = getelementptr inbounds i8, ptr %p, i64 4\n\
  %fl = load i32, ptr %fp\n\
  %tm = and i32 %fl, 1879048192\n\
  %ok1 = icmp eq i32 %tm, 268435456\n\
  br i1 %ok1, label %chk_rc, label %slow{lp}\n\
chk_rc:\n\
  %rc = load i32, ptr %p\n\
  %gt1 = icmp ugt i32 %rc, 1\n\
  br i1 %gt1, label %fast, label %slow{lp}\n\
fast:\n\
  %n = sub i32 %rc, 1\n\
  store i32 %n, ptr %p\n\
  ret void\n\
slow:\n\
  tail call void @cune_unlink_release(ptr %p)\n\
  ret void\n\
done:\n\
  ret void\n\
}}"
        );
        out.push('\n');
        out.push_str(&self.globals);
        out.push('\n');
        let defs_h = Self::hoist_allocas_to_entry(&self.defs)
            .replace("call void @cune_retain(", "call void @cune_retain_fast(")
            .replace("call void @cune_release(", "call void @cune_release_fast(")
            .replace("call void @cune_unlink_release(", "call void @cune_unlink_release_fast(");
        out.push_str(&defs_h);
        out.push('\n');
        let body_h = Self::hoist_allocas_to_entry(&self.body)
            .replace("call void @cune_retain(", "call void @cune_retain_fast(")
            .replace("call void @cune_release(", "call void @cune_release_fast(")
            .replace("call void @cune_unlink_release(", "call void @cune_unlink_release_fast(");
        out.push_str(&body_h);
        if !self.meta_defs.is_empty() {
            out.push('\n');
            out.push_str(&self.meta_defs);
        }
        out
    }

    fn hoist_allocas_to_entry(ir: &str) -> String {
        let mut out = String::with_capacity(ir.len());
        let mut cur_fn_allocas: Vec<&str> = Vec::new();
        let mut cur_fn_lines: Vec<&str> = Vec::new();
        let mut in_fn = false;
        let flush = |out: &mut String, allocas: &mut Vec<&str>, lines: &mut Vec<&str>| {
            let mut inserted = false;
            for line in lines.drain(..) {
                out.push_str(line);
                out.push('\n');
                if !inserted && line == "entry:" {
                    for a in allocas.drain(..) {
                        out.push_str(a);
                        out.push('\n');
                    }
                    inserted = true;
                }
            }
            for a in allocas.drain(..) {
                out.push_str(a);
                out.push('\n');
            }
        };
        for line in ir.lines() {
            if !in_fn && line.starts_with("define ") {
                in_fn = true;
                cur_fn_lines.push(line);
            } else if in_fn && line == "}" {
                cur_fn_lines.push(line);
                flush(&mut out, &mut cur_fn_allocas, &mut cur_fn_lines);
                in_fn = false;
            } else if in_fn {
                if line.starts_with("  %") && line.contains(" = alloca ") {
                    cur_fn_allocas.push(line);
                } else {
                    cur_fn_lines.push(line);
                }
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
        if !cur_fn_lines.is_empty() {
            flush(&mut out, &mut cur_fn_allocas, &mut cur_fn_lines);
        }
        out
    }

}
