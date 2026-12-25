//! Real LLVM 21 IR backend for `cunec`.
//! Emits opaque-pointer LLVM IR (`.ll`) targeting the pure-Rust `libcune_rt.a` runtime.
//! Zero C11 code generation.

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
            TypeExpr::Fn { params, ret } => LTy::Fn {
                params: params
                    .iter()
                    .map(|p| LTy::from_type_expr(p, enums, classes, traits))
                    .collect(),
                ret: Box::new(
                    ret.as_ref()
                        .map(|r| LTy::from_type_expr(r, enums, classes, traits))
                        .unwrap_or(LTy::Void),
                ),
            },
            TypeExpr::Named(name, args) => match name.as_str() {
                "int" => LTy::Int,
                "float" => LTy::Float,
                "bool" => LTy::Bool,
                "str" => LTy::Str,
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
            LTy::Int | LTy::Enum(_) => "i64",
            LTy::Float => "double",
            LTy::Bool => "i1",
            LTy::Str
            | LTy::Path
            | LTy::File
            | LTy::Class(_)
            | LTy::Array(_)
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
                "double" => "%CuneOpt_f64",
                "i1" => "%CuneOpt_i1",
                "%CuneTrait" => "%CuneOpt_trait",
                _ => "%CuneOpt_ptr",
            },
            LTy::Res(inner) => match inner.ir_ty() {
                "i64" => "%CuneRes_i64",
                "double" => "%CuneRes_f64",
                "i1" => "%CuneRes_i1",
                "%CuneTrait" => "%CuneRes_trait",
                "%CuneOpt_i64" => "%CuneRes_opt_i64",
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
}

pub struct LlvmCodegen {
    globals: String,
    defs: String,
    body: String,
    enum_names: HashSet<String>,
    class_names: HashSet<String>,
    trait_names: HashSet<String>,
    enums: HashMap<String, Vec<String>>,
    classes: HashMap<String, ClassDecl>,
    traits: HashMap<String, TraitDecl>,
    class_field_idx: HashMap<String, HashMap<String, (usize, LTy)>>,
    class_sizes: HashMap<String, usize>,
    fns: HashMap<String, FnDecl>,
    sendable_classes: HashSet<String>,
    str_lits: HashMap<String, String>,
    reg_counter: usize,
    lbl_counter: usize,
    str_counter: usize,
    env: Vec<HashMap<String, LocalSlot>>,
    loop_stack: Vec<(String /* break */, String /* continue */, usize /* env depth of loop body */)>,
    active_iter_guards: Vec<(String, &'static str, &'static str, String)>,
    extra_types: std::cell::RefCell<Vec<(String, LTy)>>,
    lambda_ret_stack: Vec<(Option<String>, String, Option<LTy>, usize)>,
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
}

const RT_DECLS: &str = r#"target triple = "x86_64-pc-linux-gnu"

%CuneObjHeader = type { i32, i32 }
%CuneClosure = type { %CuneObjHeader, ptr }
%CuneTypeDesc = type { ptr, ptr, ptr, i1, i64 }
%CuneTrait = type { ptr, ptr }
%CuneError = type { ptr }
%CuneUnitRes = type { i1, ptr }
%CuneOpt_i64 = type { i1, i64 }
%CuneOpt_f64 = type { i1, double }
%CuneOpt_i1 = type { i1, i1 }
%CuneOpt_ptr = type { i1, ptr }
%CuneOpt_trait = type { i1, %CuneTrait }
%CuneRes_i64 = type { i1, i64, %CuneError }
%CuneRes_f64 = type { i1, double, %CuneError }
%CuneRes_i1 = type { i1, i1, %CuneError }
%CuneRes_ptr = type { i1, ptr, %CuneError }
%CuneRes_trait = type { i1, %CuneTrait, %CuneError }
%CuneRes_opt_i64 = type { i1, %CuneOpt_i64, %CuneError }
%CuneRes_opt_f64 = type { i1, %CuneOpt_f64, %CuneError }
%CuneRes_opt_i1 = type { i1, %CuneOpt_i1, %CuneError }
%CuneRes_opt_ptr = type { i1, %CuneOpt_ptr, %CuneError }
%CuneRes_opt_trait = type { i1, %CuneOpt_trait, %CuneError }

declare void @cune_panic(ptr)
declare void @cune_eprintln(ptr)
declare ptr @cune_fmt_int(i64)
declare ptr @cune_fmt_float(double)
declare ptr @cune_fmt_bool(i1 zeroext)
declare ptr @cune_fmt_str(ptr)
declare ptr @cune_fmt_str_debug(ptr)
declare ptr @cune_str_cat(ptr, ptr)
declare i1 @cune_str_eq(ptr, ptr)
declare i64 @cune_str_len(ptr)
declare ptr @cune_str_trim(ptr)
declare ptr @cune_str_upper(ptr)
declare ptr @cune_str_lower(ptr)
declare i1 @cune_str_contains(ptr, ptr)
declare i1 @cune_str_starts_with(ptr, ptr)
declare i1 @cune_str_ends_with(ptr, ptr)
declare ptr @cune_str_replace(ptr, ptr, ptr)
declare ptr @cune_str_split(ptr, ptr)
declare void @cune_println_str(ptr)
declare void @cune_println_int(i64)
declare void @cune_println_float(double)
declare void @cune_println_bool(i1 zeroext)
declare i64 @cune_parse_int_raw(ptr, ptr)
declare double @cune_parse_float_raw(ptr, ptr)
declare ptr @cune_alloc_obj(i64, ptr)
declare void @cune_retain(ptr)
declare void @cune_release(ptr)
declare void @cune_unlink_release(ptr)
declare void @cune_link_field(ptr, ptr)
declare i64 @cune_str_pool_mark()
declare void @cune_str_pool_reset(i64)
declare void @cune_heap_sweep_all()
declare i64 @cune_heap_live()
declare void @cune_heap_shutdown()
declare ptr @cune_arr_new(i64)
declare ptr @cune_arr_new_obj()
declare ptr @cune_arr_clone(ptr)
declare void @cune_arr_free(ptr)
declare void @cune_arr_visit(ptr, ptr, ptr)
declare i32 @cune_arr_rc(ptr)
declare i64 @cune_arr_len(ptr)
declare ptr @cune_arr_data(ptr)
declare i64 @cune_arr_check_index(ptr, i64)
declare void @cune_arr_iter_enter(ptr)
declare void @cune_arr_iter_exit(ptr)
declare void @cune_arr_push_raw(ptr, ptr)
declare void @cune_arr_set_raw(ptr, i64, ptr)
declare void @cune_arr_swap(ptr, i64, i64)
declare void @cune_arr_sort_int(ptr)
declare void @cune_arr_sort_float(ptr)
declare void @cune_arr_sort_str(ptr)
declare ptr @cune_arr_sorted_int(ptr)
declare ptr @cune_arr_sorted_float(ptr)
declare ptr @cune_arr_sorted_str(ptr)
declare ptr @cune_arr_join_str(ptr, ptr)
declare i1 @cune_arr_get_raw(ptr, i64, ptr)
declare ptr @cune_arr_slice(ptr, i64, i64)
declare ptr @cune_map_new(i64)
declare ptr @cune_map_clone(ptr)
declare void @cune_map_free(ptr)
declare void @cune_map_set_raw(ptr, ptr, ptr)
declare i1 @cune_map_get_raw(ptr, ptr, ptr)
declare i1 @cune_map_has(ptr, ptr)
declare i1 @cune_map_remove(ptr, ptr)
declare i64 @cune_map_len(ptr)
declare ptr @cune_map_keys(ptr)
declare void @cune_map_iter_enter(ptr)
declare void @cune_map_iter_exit(ptr)
declare ptr @cune_imap_new(i64)
declare ptr @cune_imap_clone(ptr)
declare void @cune_imap_free(ptr)
declare void @cune_imap_set_raw(ptr, i64, ptr)
declare i1 @cune_imap_get_raw(ptr, i64, ptr)
declare i1 @cune_imap_has(ptr, i64)
declare i1 @cune_imap_remove(ptr, i64)
declare i64 @cune_imap_len(ptr)
declare ptr @cune_imap_keys(ptr)
declare void @cune_imap_iter_enter(ptr)
declare void @cune_imap_iter_exit(ptr)
declare ptr @cune_set_new()
declare ptr @cune_set_clone(ptr)
declare void @cune_set_free(ptr)
declare void @cune_set_add(ptr, ptr)
declare i1 @cune_set_remove(ptr, ptr)
declare i1 @cune_set_contains(ptr, ptr)
declare i64 @cune_set_len(ptr)
declare ptr @cune_set_values(ptr)
declare void @cune_set_iter_enter(ptr)
declare void @cune_set_iter_exit(ptr)
declare ptr @cune_iset_new()
declare ptr @cune_iset_clone(ptr)
declare void @cune_iset_free(ptr)
declare void @cune_iset_add(ptr, i64)
declare i1 @cune_iset_remove(ptr, i64)
declare i1 @cune_iset_contains(ptr, i64)
declare i64 @cune_iset_len(ptr)
declare ptr @cune_iset_values(ptr)
declare void @cune_iset_iter_enter(ptr)
declare void @cune_iset_iter_exit(ptr)
declare ptr @cune_fset_new()
declare ptr @cune_fset_clone(ptr)
declare void @cune_fset_free(ptr)
declare void @cune_fset_add(ptr, double)
declare i1 @cune_fset_remove(ptr, double)
declare i1 @cune_fset_contains(ptr, double)
declare i64 @cune_fset_len(ptr)
declare ptr @cune_fset_values(ptr)
declare void @cune_fset_iter_enter(ptr)
declare void @cune_fset_iter_exit(ptr)
declare ptr @cune_oset_new()
declare ptr @cune_oset_clone(ptr)
declare void @cune_oset_free(ptr)
declare void @cune_oset_add(ptr, ptr)
declare i1 @cune_oset_remove(ptr, ptr)
declare i1 @cune_oset_contains(ptr, ptr)
declare i64 @cune_oset_len(ptr)
declare ptr @cune_oset_values(ptr)
declare void @cune_oset_iter_enter(ptr)
declare void @cune_oset_iter_exit(ptr)
declare void @cune_sys_init(i32, ptr)
declare ptr @cune_sys_args()
declare ptr @cune_sys_env_raw(ptr, ptr)
declare ptr @cune_io_read_line(ptr)
declare void @cune_sys_exit(i64)
declare i1 @cune_fs_exists(ptr)
declare ptr @cune_fs_read_raw(ptr, ptr, ptr)
declare %CuneUnitRes @cune_fs_write(ptr, ptr)
declare ptr @cune_path_join(ptr, ptr)
declare ptr @cune_file_open_write(ptr, ptr, ptr)
declare %CuneUnitRes @cune_file_write(ptr, ptr)
declare void @cune_file_close(ptr)
declare void @cune_file_free(ptr)
declare ptr @cune_csv_resolve_input(ptr, ptr, ptr)
declare ptr @cune_json_prettify(ptr)
declare ptr @cune_chan_new(i64)
declare ptr @cune_chan_new_obj()
declare ptr @cune_chan_clone(ptr)
declare void @cune_chan_send_raw(ptr, ptr)
declare i1 @cune_chan_recv_raw(ptr, ptr)
declare void @cune_chan_send_str(ptr, ptr)
declare i1 @cune_chan_recv_str(ptr, ptr)
declare void @cune_chan_close(ptr)
declare void @cune_chan_release(ptr)
declare ptr @cune_spawn_chan(ptr, ptr)
declare void @cune_join(ptr)
declare ptr @cune_sb_new()
declare void @cune_sb_push(ptr, ptr)
declare void @cune_sb_push_json_str(ptr, ptr)
declare void @cune_sb_push_csv_field(ptr, ptr)
declare ptr @cune_sb_take(ptr)
declare i1 @cune_cycle_stack_has(ptr, i32, ptr)
declare ptr @cune_parser_new(ptr)
declare void @cune_parser_free(ptr)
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
            class_names: HashSet::new(),
            trait_names: HashSet::new(),
            enums: HashMap::new(),
            classes: HashMap::new(),
            traits: HashMap::new(),
            class_field_idx: HashMap::new(),
            class_sizes: HashMap::new(),
            fns: HashMap::new(),
            sendable_classes,
            str_lits: HashMap::new(),
            reg_counter: 0,
            lbl_counter: 0,
            str_counter: 0,
            env: Vec::new(),
            loop_stack: Vec::new(),
            active_iter_guards: Vec::new(),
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
        let len = bytes.len() + 1;
        let _ = writeln!(
            self.globals,
            "{name} = private unnamed_addr constant [{len} x i8] c\"{esc}\\00\""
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
            s.insert(name, LocalSlot { ptr, ty });
        }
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
        let mut trait_pairs: HashSet<(String, String)> = HashSet::new();
        for item in &prog.items {
            match item {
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
            }
        }

        // Emit enum name helpers.
        for item in &prog.items {
            if let Item::Enum(e) = item {
                self.emit_enum_helpers(e);
            }
        }

        // Emit class struct types & field indices (8-byte header at index 0).
        for item in &prog.items {
            if let Item::Class(c) = item {
                let mut ftypes = vec!["%CuneObjHeader".to_string()];
                let mut fmap = HashMap::new();
                let mut byte_off = 8usize;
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
        let class_list: Vec<ClassDecl> = prog
            .items
            .iter()
            .filter_map(|it| if let Item::Class(c) = it { Some(c.clone()) } else { None })
            .collect();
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
            if let Item::Fn(f) = item {
                self.current_class = None;
                self.emit_fn(f, None);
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
                    if let LTy::Class(sub) = ty {
                        jr_q.push(sub);
                    }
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
        out.push('\n');
        out.push_str(&self.globals);
        out.push('\n');
        out.push_str(&self.defs);
        out.push('\n');
        out.push_str(&self.body);
        out
    }

    fn emit_enum_helpers(&mut self, e: &EnumDecl) {
        let mut s = String::new();
        let _ = writeln!(s, "define ptr @{}_name(i64 %v) {{", e.name);
        let _ = writeln!(s, "entry:");
        let _ = writeln!(s, "  switch i64 %v, label %def [");
        for (i, v) in e.variants.iter().enumerate() {
            let _ = writeln!(s, "    i64 {i}, label %v_{i}");
            let _ = v;
        }
        let _ = writeln!(s, "  ]");
        for (i, v) in e.variants.iter().enumerate() {
            let gp = self.emit_str_ptr(v);
            let _ = writeln!(s, "v_{i}:");
            let _ = writeln!(s, "  ret ptr {gp}");
        }
        let q = self.emit_str_ptr("?");
        let _ = writeln!(s, "def:");
        let _ = writeln!(s, "  ret ptr {q}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    fn emit_class_hooks(&mut self, c: &ClassDecl) {
        let cn = &c.name;
        let size = self.class_sizes[cn];
        let is_send = if self.sendable_classes.contains(cn) { "true" } else { "false" };
        let name_ptr = self.emit_str_ptr(cn);

        // visit
        let mut v = String::new();
        let _ = writeln!(v, "define void @{cn}_visit(ptr %obj, ptr %cb, ptr %ctx) {{");
        let _ = writeln!(v, "entry:");
        for f in c.header_fields.iter().chain(c.body_fields.iter()) {
            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            if matches!(ty, LTy::Class(_) | LTy::Fn { .. }) {
                let fp = self.reg();
                let ch = self.reg();
                let nn = self.reg();
                let tl = self.lbl("vis_y");
                let nl = self.lbl("vis_n");
                let _ = writeln!(v, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                let _ = writeln!(v, "  {ch} = load ptr, ptr {fp}");
                let _ = writeln!(v, "  {nn} = icmp ne ptr {ch}, null");
                let _ = writeln!(v, "  br i1 {nn}, label %{tl}, label %{nl}");
                let _ = writeln!(v, "{tl}:");
                let _ = writeln!(v, "  call void %cb(ptr {ch}, ptr %ctx)");
                let _ = writeln!(v, "  br label %{nl}");
                let _ = writeln!(v, "{nl}:");
            } else if let LTy::Array(inner) = &ty {
                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. }) {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(v, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(v, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(v, "  call void @cune_arr_visit(ptr {ch}, ptr %cb, ptr %ctx)");
                }
            } else if let LTy::Opt(inner) = ty {
                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. }) {
                    let fp = self.reg();
                    let optv = self.reg();
                    let has = self.reg();
                    let ch = self.reg();
                    let nn = self.reg();
                    let ok = self.reg();
                    let tl = self.lbl("viso_y");
                    let nl = self.lbl("viso_n");
                    let _ = writeln!(v, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(v, "  {optv} = load %CuneOpt_ptr, ptr {fp}");
                    let _ = writeln!(v, "  {has} = extractvalue %CuneOpt_ptr {optv}, 0");
                    let _ = writeln!(v, "  {ch} = extractvalue %CuneOpt_ptr {optv}, 1");
                    let _ = writeln!(v, "  {nn} = icmp ne ptr {ch}, null");
                    let _ = writeln!(v, "  {ok} = and i1 {has}, {nn}");
                    let _ = writeln!(v, "  br i1 {ok}, label %{tl}, label %{nl}");
                    let _ = writeln!(v, "{tl}:");
                    let _ = writeln!(v, "  call void %cb(ptr {ch}, ptr %ctx)");
                    let _ = writeln!(v, "  br label %{nl}");
                    let _ = writeln!(v, "{nl}:");
                }
            }
        }
        let _ = writeln!(v, "  ret void");
        let _ = writeln!(v, "}}\n");
        self.defs.push_str(&v);

        // drop
        let mut d = String::new();
        let _ = writeln!(d, "define void @{cn}_drop(ptr %obj) {{");
        let _ = writeln!(d, "entry:");
        for f in c.header_fields.iter().chain(c.body_fields.iter()) {
            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            match ty {
                LTy::Class(_) | LTy::Fn { .. } => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(d, "  call void @cune_unlink_release(ptr {ch})");
                }
                LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. }) => {
                    let fp = self.reg();
                    let optv = self.reg();
                    let has = self.reg();
                    let ch = self.reg();
                    let tl = self.lbl("drpo_y");
                    let nl = self.lbl("drpo_n");
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {optv} = load %CuneOpt_ptr, ptr {fp}");
                    let _ = writeln!(d, "  {has} = extractvalue %CuneOpt_ptr {optv}, 0");
                    let _ = writeln!(d, "  {ch} = extractvalue %CuneOpt_ptr {optv}, 1");
                    let _ = writeln!(d, "  br i1 {has}, label %{tl}, label %{nl}");
                    let _ = writeln!(d, "{tl}:");
                    let _ = writeln!(d, "  call void @cune_unlink_release(ptr {ch})");
                    let _ = writeln!(d, "  br label %{nl}");
                    let _ = writeln!(d, "{nl}:");
                }
                LTy::Array(_) => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(d, "  call void @cune_arr_free(ptr {ch})");
                }
                LTy::Set(e) => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let fn_n = Self::set_kind(e.as_ref()).0.to_string() + "_free";
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(d, "  call void @{fn_n}(ptr {ch})");
                }
                LTy::Map(k, _) => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let fn_n = if *k == LTy::Int { "cune_imap_free" } else { "cune_map_free" };
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(d, "  call void @{fn_n}(ptr {ch})");
                }
                _ => {}
            }
        }
        let _ = writeln!(d, "  ret void");
        let _ = writeln!(d, "}}\n");
        self.defs.push_str(&d);

        let _ = writeln!(
            self.globals,
            "@{cn}_DESC = constant %CuneTypeDesc {{ ptr {name_ptr}, ptr @{cn}_visit, ptr @{cn}_drop, i1 {is_send}, i64 {size} }}"
        );
    }

    fn emit_class_debug(&mut self, c: &ClassDecl) {
        let cn = &c.name;
        let open_s = self.emit_str_ptr(&format!("{cn}("));
        let comma_s = self.emit_str_ptr(", ");
        let close_s = self.emit_str_ptr(")");
        let null_s = self.emit_str_ptr("null");

        let mut s = String::new();
        let _ = writeln!(s, "define ptr @{cn}_debug(ptr %obj) {{");
        let _ = writeln!(s, "entry:");
        let is_n = self.reg();
        let _ = writeln!(s, "  {is_n} = icmp eq ptr %obj, null");
        let _ = writeln!(s, "  br i1 {is_n}, label %ret_null, label %ok");
        let _ = writeln!(s, "ret_null:");
        let _ = writeln!(s, "  ret ptr {null_s}");
        let _ = writeln!(s, "ok:");
        let acc = self.reg();
        let _ = writeln!(s, "  {acc} = alloca ptr");
        let init = self.reg();
        let _ = writeln!(s, "  {init} = call ptr @cune_fmt_str(ptr {open_s})");
        let _ = writeln!(s, "  store ptr {init}, ptr {acc}");

        let mut first = true;
        for f in c.header_fields.iter().chain(c.body_fields.iter()) {
            if !f.is_pub {
                continue;
            }
            if !first {
                let a0 = self.reg();
                let a1 = self.reg();
                let _ = writeln!(s, "  {a0} = load ptr, ptr {acc}");
                let _ = writeln!(s, "  {a1} = call ptr @cune_str_cat(ptr {a0}, ptr {comma_s})");
                let _ = writeln!(s, "  store ptr {a1}, ptr {acc}");
            }
            first = false;
            let kstr = self.emit_str_ptr(&format!("{}=", f.name));
            let a0 = self.reg();
            let a1 = self.reg();
            let _ = writeln!(s, "  {a0} = load ptr, ptr {acc}");
            let _ = writeln!(s, "  {a1} = call ptr @cune_str_cat(ptr {a0}, ptr {kstr})");
            let _ = writeln!(s, "  store ptr {a1}, ptr {acc}");

            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            let fp = self.reg();
            let fv = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
            let _ = writeln!(s, "  {fv} = load {}, ptr {fp}", ty.ir_ty());
            let fmted = self.fmt_value_into(&mut s, &fv, &ty, true);
            let a2 = self.reg();
            let a3 = self.reg();
            let _ = writeln!(s, "  {a2} = load ptr, ptr {acc}");
            let _ = writeln!(s, "  {a3} = call ptr @cune_str_cat(ptr {a2}, ptr {fmted})");
            let _ = writeln!(s, "  store ptr {a3}, ptr {acc}");
        }
        let af0 = self.reg();
        let af1 = self.reg();
        let _ = writeln!(s, "  {af0} = load ptr, ptr {acc}");
        let _ = writeln!(s, "  {af1} = call ptr @cune_str_cat(ptr {af0}, ptr {close_s})");
        let _ = writeln!(s, "  ret ptr {af1}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    fn fmt_value_into(&mut self, buf: &mut String, val: &str, ty: &LTy, debug: bool) -> String {
        let r = self.reg();
        match ty {
            LTy::Int => {
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_int(i64 {val})");
            }
            LTy::Float => {
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_float(double {val})");
            }
            LTy::Bool => {
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_bool(i1 zeroext {val})");
            }
            LTy::Str | LTy::Path => {
                if debug && *ty == LTy::Str {
                    let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_str_debug(ptr {val})");
                } else {
                    let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_str(ptr {val})");
                }
            }
            LTy::Enum(en) => {
                let _ = writeln!(buf, "  {r} = call ptr @{en}_name(i64 {val})");
            }
            LTy::Class(cn) => {
                let _ = writeln!(buf, "  {r} = call ptr @{cn}_debug(ptr {val})");
            }
            LTy::Fn { .. } => {
                let s = self.emit_str_ptr("<fn>");
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_str(ptr {s})");
            }
            LTy::Array(elem_ty) => {
                let open_b = self.emit_str_ptr("[");
                let sep_b = self.emit_str_ptr(", ");
                let close_b = self.emit_str_ptr("]");
                let acc = self.reg();
                let init = self.reg();
                let len = self.reg();
                let ip = self.reg();
                let lp = self.lbl("afmt_lp");
                let bd = self.lbl("afmt_bd");
                let sep_y = self.lbl("afmt_sep");
                let sep_n = self.lbl("afmt_nosep");
                let end_l = self.lbl("afmt_end");
                let _ = writeln!(buf, "  {acc} = alloca ptr");
                let _ = writeln!(buf, "  {init} = call ptr @cune_fmt_str(ptr {open_b})");
                let _ = writeln!(buf, "  store ptr {init}, ptr {acc}");
                let _ = writeln!(buf, "  {len} = call i64 @cune_arr_len(ptr {val})");
                let _ = writeln!(buf, "  {ip} = alloca i64");
                let _ = writeln!(buf, "  store i64 0, ptr {ip}");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{lp}:");
                let iv = self.reg();
                let cmp = self.reg();
                let _ = writeln!(buf, "  {iv} = load i64, ptr {ip}");
                let _ = writeln!(buf, "  {cmp} = icmp slt i64 {iv}, {len}");
                let _ = writeln!(buf, "  br i1 {cmp}, label %{bd}, label %{end_l}");
                let _ = writeln!(buf, "{bd}:");
                let gt0 = self.reg();
                let _ = writeln!(buf, "  {gt0} = icmp sgt i64 {iv}, 0");
                let _ = writeln!(buf, "  br i1 {gt0}, label %{sep_y}, label %{sep_n}");
                let _ = writeln!(buf, "{sep_y}:");
                let a0 = self.reg();
                let a1 = self.reg();
                let _ = writeln!(buf, "  {a0} = load ptr, ptr {acc}");
                let _ = writeln!(buf, "  {a1} = call ptr @cune_str_cat(ptr {a0}, ptr {sep_b})");
                let _ = writeln!(buf, "  store ptr {a1}, ptr {acc}");
                let _ = writeln!(buf, "  br label %{sep_n}");
                let _ = writeln!(buf, "{sep_n}:");
                let data = self.reg();
                let ep = self.reg();
                let ev = self.reg();
                let _ = writeln!(buf, "  {data} = call ptr @cune_arr_data(ptr {val})");
                let _ = writeln!(buf, "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {iv}", elem_ty.ir_ty());
                let _ = writeln!(buf, "  {ev} = load {}, ptr {ep}", elem_ty.ir_ty());
                let ef = self.fmt_value_into(buf, &ev, elem_ty, debug);
                let a2 = self.reg();
                let a3 = self.reg();
                let _ = writeln!(buf, "  {a2} = load ptr, ptr {acc}");
                let _ = writeln!(buf, "  {a3} = call ptr @cune_str_cat(ptr {a2}, ptr {ef})");
                let _ = writeln!(buf, "  store ptr {a3}, ptr {acc}");
                let nxt = self.reg();
                let _ = writeln!(buf, "  {nxt} = add i64 {iv}, 1");
                let _ = writeln!(buf, "  store i64 {nxt}, ptr {ip}");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{end_l}:");
                let af = self.reg();
                let _ = writeln!(buf, "  {af} = load ptr, ptr {acc}");
                let _ = writeln!(buf, "  {r} = call ptr @cune_str_cat(ptr {af}, ptr {close_b})");
            }
            LTy::Error => {
                let msg = self.reg();
                let _ = writeln!(buf, "  {msg} = extractvalue %CuneError {val}, 0");
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_str(ptr {msg})");
            }
            _ => {
                let e = self.emit_str_ptr("");
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_str(ptr {e})");
            }
        }
        r
    }

    fn fmt_link_opt_class_field(&mut self, fp: &str, opt_val: &str) -> String {
        let mut out = String::new();
        let has = self.reg();
        let raw = self.reg();
        let np = self.reg();
        let has_p = self.reg();
        let ptr_p = self.reg();
        let _ = writeln!(out, "  {has} = extractvalue %CuneOpt_ptr {opt_val}, 0");
        let _ = writeln!(out, "  {raw} = extractvalue %CuneOpt_ptr {opt_val}, 1");
        let _ = writeln!(out, "  {np} = select i1 {has}, ptr {raw}, ptr null");
        let _ = writeln!(out, "  {has_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 0");
        let _ = writeln!(out, "  {ptr_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 1");
        let _ = writeln!(out, "  store i1 {has}, ptr {has_p}");
        let _ = writeln!(out, "  call void @cune_link_field(ptr {ptr_p}, ptr {np})");
        out
    }

    fn emit_class_ctor(&mut self, c: &ClassDecl) {
        let cn = &c.name;
        let size = self.class_sizes[cn];
        let mut params = Vec::new();
        for f in &c.header_fields {
            let ty = self.lty(&f.ty);
            params.push(format!("{} %p_{}", ty.ir_ty(), f.name));
        }
        let mut s = String::new();
        let _ = writeln!(s, "define ptr @{cn}_new({}) {{", params.join(", "));
        let _ = writeln!(s, "entry:");
        let obj = self.reg();
        let _ = writeln!(s, "  {obj} = call ptr @cune_alloc_obj(i64 {size}, ptr @{cn}_DESC)");
        for f in &c.header_fields {
            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            let fp = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
            if matches!(ty, LTy::Class(_) | LTy::Fn { .. }) {
                let _ = writeln!(s, "  call void @cune_link_field(ptr {fp}, ptr %p_{})", f.name);
            } else if matches!(&ty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. })) {
                let snippet = self.fmt_link_opt_class_field(&fp, &format!("%p_{}", f.name));
                s.push_str(&snippet);
            } else {
                let _ = writeln!(s, "  store {} %p_{}, ptr {fp}", ty.ir_ty(), f.name);
            }
        }
        for f in &c.body_fields {
            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            if let Some(def) = &f.default {
                let fp = self.reg();
                let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
                self.emit_default_value(&mut s, &fp, &ty, def);
            }
        }
        let _ = writeln!(s, "  ret ptr {obj}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    /// Store a field/struct default value. Handles the cases that need real
    /// initialization instructions (empty array/set literals, linked class fields)
    /// instead of a plain `store`, which would emit invalid IR for `[]`/`{}`.
    fn emit_default_value(&mut self, out: &mut String, fp: &str, ty: &LTy, def: &Expr) {
        match (ty, def) {
            (LTy::Array(elem), Expr::Array(elems, _)) if elems.is_empty() => {
                let r = self.reg();
                if matches!(elem.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) {
                    let _ = writeln!(out, "  {r} = call ptr @cune_arr_new_obj()");
                } else {
                    let _ = writeln!(out, "  {r} = call ptr @cune_arr_new(i64 {})", elem.size_bytes());
                }
                let _ = writeln!(out, "  store ptr {r}, ptr {fp}");
            }
            (LTy::Set(elem), Expr::Set(elems, _)) if elems.is_empty() => {
                let r = self.reg();
                let _ = writeln!(out, "  {r} = call ptr @{}_new()", Self::set_kind(elem.as_ref()).0);
                let _ = writeln!(out, "  store ptr {r}, ptr {fp}");
            }
            (LTy::Class(_), _) => {
                let val = self.emit_const_expr(def, ty);
                let _ = writeln!(out, "  call void @cune_link_field(ptr {fp}, ptr {val})");
            }
            (LTy::Opt(inner), _) if matches!(inner.as_ref(), LTy::Class(_)) => {
                let val = self.emit_const_expr(def, ty);
                let snippet = self.fmt_link_opt_class_field(fp, &val);
                out.push_str(&snippet);
            }
            _ => {
                let v = self.emit_const_expr(def, ty);
                let _ = writeln!(out, "  store {} {v}, ptr {fp}", ty.ir_ty());
            }
        }
    }

    fn emit_const_expr(&mut self, expr: &Expr, hint: &LTy) -> String {
        match expr {
            Expr::Int(v, _) => v.to_string(),
            Expr::Float(v, _) => format!("{v:.17e}"),
            Expr::Bool(b, _) => if *b { "true" } else { "false" }.to_string(),
            Expr::Null(_) => match hint {
                LTy::Opt(_) => "zeroinitializer".to_string(),
                _ => "null".to_string(),
            },
            Expr::Str(s, _) => self.emit_str_ptr(s),
            Expr::EnumShorthand(v, _) => {
                if let LTy::Enum(en) = hint {
                    if let Some(pos) = self.enums.get(en).and_then(|vs| vs.iter().position(|x| x == v)) {
                        return pos.to_string();
                    }
                }
                "0".to_string()
            }
            _ => "0".to_string(),
        }
    }

    fn ret_lty(&self, ret: &RetType) -> LTy {
        match ret {
            RetType::Unit => LTy::Void,
            RetType::FallibleUnit => LTy::UnitRes,
            RetType::Value(te) => self.lty(te),
            RetType::FallibleValue(te) => LTy::Res(Box::new(self.lty(te))),
        }
    }

    fn collect_defers(stmts: &[Stmt], out: &mut Vec<Expr>) {
        for s in stmts {
            match s {
                Stmt::Defer(e, _) => out.push(e.clone()),
                Stmt::If { then_body, else_body, .. } => {
                    Self::collect_defers(then_body, out);
                    if let Some(eb) = else_body {
                        Self::collect_defers(eb, out);
                    }
                }
                Stmt::ForWhile { body, .. } | Stmt::ForIn { body, .. } => {
                    Self::collect_defers(body, out);
                }
                _ => {}
            }
        }
    }

    fn emit_fn(&mut self, f: &FnDecl, owner: Option<&str>) {
        self.current_fn_ret = f.ret.clone();
        self.is_main = owner.is_none() && f.name == "main";
        self.terminated = false;
        self.env.clear();
        self.loop_stack.clear();
        self.push_env(); // scope 0: self + params

        let fn_name = match owner {
            Some(cls) => format!("{cls}_{}", f.name),
            None => f.name.clone(),
        };

        let mut fn_buf = String::new();
        std::mem::swap(&mut self.body, &mut fn_buf);

        if self.is_main {
            let _ = writeln!(self.body, "define i32 @main(i32 %argc, ptr %argv) {{");
            let _ = writeln!(self.body, "entry:");
            let _ = writeln!(self.body, "  call void @cune_sys_init(i32 %argc, ptr %argv)");
        } else {
            let ret_ty = self.ret_lty(&f.ret);
            let mut params = Vec::new();
            if owner.is_some() {
                params.push("ptr %param_self".to_string());
            }
            for p in &f.params {
                let pt = self.lty(&p.ty);
                params.push(format!("{} %param_{}", pt.ir_ty(), p.name));
            }
            let _ = writeln!(self.body, "define {} @{fn_name}({}) {{", ret_ty.ir_ty(), params.join(", "));
            let _ = writeln!(self.body, "entry:");
            if let Some(cls) = owner {
                let sp = self.reg();
                let _ = writeln!(self.body, "  {sp} = alloca ptr");
                let _ = writeln!(self.body, "  store ptr %param_self, ptr {sp}");
                self.bind_slot("self".into(), sp, LTy::Class(cls.to_string()));
            }
            for p in &f.params {
                let pt = self.lty(&p.ty);
                let ap = self.reg();
                let _ = writeln!(self.body, "  {ap} = alloca {}", pt.ir_ty());
                let _ = writeln!(self.body, "  store {} %param_{}, ptr {ap}", pt.ir_ty(), p.name);
                self.bind_slot(p.name.clone(), ap, pt);
            }
        }

        // Allocate defer active flags at function entry.
        let mut defer_exprs = Vec::new();
        Self::collect_defers(&f.body, &mut defer_exprs);
        self.fn_defers.clear();
        self.fn_defer_total = defer_exprs.len();
        self.fn_defer_cursor = 0;
        for _ in &defer_exprs {
            let fp = self.reg();
            let _ = writeln!(self.body, "  {fp} = alloca i1");
            let _ = writeln!(self.body, "  store i1 false, ptr {fp}");
            self.fn_defers.push((fp, Expr::Int(0, crate::lexer::Span { line: 0, col: 0 })));
        }

        // Scope 1: function-local variables.
        self.push_env();
        for s in &f.body {
            if self.terminated {
                break;
            }
            self.emit_stmt(s);
        }
        if !self.terminated {
            self.emit_run_defers();
            self.emit_all_local_releases();
            if self.is_main {
                let _ = writeln!(self.body, "  call void @cune_heap_shutdown()");
                let _ = writeln!(self.body, "  ret i32 0");
            } else {
                match self.ret_lty(&f.ret) {
                    LTy::Void => { let _ = writeln!(self.body, "  ret void"); }
                    LTy::UnitRes => {
                        let _ = writeln!(self.body, "  ret %CuneUnitRes {{ i1 true, ptr null }}");
                    }
                    other => {
                        let _ = writeln!(self.body, "  ret {} zeroinitializer", other.ir_ty());
                    }
                }
            }
        }
        self.pop_env();
        self.pop_env();
        let _ = writeln!(self.body, "}}\n");

        std::mem::swap(&mut self.body, &mut fn_buf);
        self.body.push_str(&fn_buf);
    }

    fn emit_run_defers(&mut self) {
        let active: Vec<(String, Expr)> = self.fn_defers[..self.fn_defer_cursor].to_vec();
        for (flag_ptr, expr) in active.into_iter().rev() {
            let fv = self.reg();
            let tl = self.lbl("def_run");
            let nl = self.lbl("def_end");
            let _ = writeln!(self.body, "  {fv} = load i1, ptr {flag_ptr}");
            let _ = writeln!(self.body, "  br i1 {fv}, label %{tl}, label %{nl}");
            let _ = writeln!(self.body, "{tl}:");
            let _ = self.emit_expr(&expr, None);
            let _ = writeln!(self.body, "  br label %{nl}");
            let _ = writeln!(self.body, "{nl}:");
        }
    }

    fn emit_opt_retain_val(&mut self, opt_val: &str, opt_ty: &LTy) {
        if let LTy::Opt(inner) = opt_ty {
            if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) {
                let has = self.reg();
                let payload = self.reg();
                let obj_p = if matches!(inner.as_ref(), LTy::Trait(_)) {
                    let p = self.reg();
                    let _ = writeln!(self.body, "  {has} = extractvalue {} {opt_val}, 0", opt_ty.ir_ty());
                    let _ = writeln!(self.body, "  {payload} = extractvalue {} {opt_val}, 1", opt_ty.ir_ty());
                    let _ = writeln!(self.body, "  {p} = extractvalue %CuneTrait {payload}, 0");
                    p
                } else {
                    let _ = writeln!(self.body, "  {has} = extractvalue {} {opt_val}, 0", opt_ty.ir_ty());
                    let _ = writeln!(self.body, "  {payload} = extractvalue {} {opt_val}, 1", opt_ty.ir_ty());
                    payload
                };
                let tl = self.lbl("optr_y");
                let nl = self.lbl("optr_n");
                let _ = writeln!(self.body, "  br i1 {has}, label %{tl}, label %{nl}");
                let _ = writeln!(self.body, "{tl}:");
                let _ = writeln!(self.body, "  call void @cune_retain(ptr {obj_p})");
                let _ = writeln!(self.body, "  br label %{nl}");
                let _ = writeln!(self.body, "{nl}:");
            }
        }
    }

    fn emit_opt_release_val(&mut self, opt_val: &str, opt_ty: &LTy) {
        if let LTy::Opt(inner) = opt_ty {
            if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) {
                let has = self.reg();
                let payload = self.reg();
                let obj_p = if matches!(inner.as_ref(), LTy::Trait(_)) {
                    let p = self.reg();
                    let _ = writeln!(self.body, "  {has} = extractvalue {} {opt_val}, 0", opt_ty.ir_ty());
                    let _ = writeln!(self.body, "  {payload} = extractvalue {} {opt_val}, 1", opt_ty.ir_ty());
                    let _ = writeln!(self.body, "  {p} = extractvalue %CuneTrait {payload}, 0");
                    p
                } else {
                    let _ = writeln!(self.body, "  {has} = extractvalue {} {opt_val}, 0", opt_ty.ir_ty());
                    let _ = writeln!(self.body, "  {payload} = extractvalue {} {opt_val}, 1", opt_ty.ir_ty());
                    payload
                };
                let tl = self.lbl("optd_y");
                let nl = self.lbl("optd_n");
                let _ = writeln!(self.body, "  br i1 {has}, label %{tl}, label %{nl}");
                let _ = writeln!(self.body, "{tl}:");
                let _ = writeln!(self.body, "  call void @cune_release(ptr {obj_p})");
                let _ = writeln!(self.body, "  br label %{nl}");
                let _ = writeln!(self.body, "{nl}:");
            }
        }
    }

    fn emit_release_slot(&mut self, slot: &LocalSlot) {
        match &slot.ty {
            LTy::Class(_) | LTy::Fn { .. } => {
                let v = self.reg();
                let _ = writeln!(self.body, "  {v} = load ptr, ptr {}", slot.ptr);
                let _ = writeln!(self.body, "  call void @cune_release(ptr {v})");
            }
            LTy::Trait(_) => {
                let tv = self.reg();
                let v = self.reg();
                let _ = writeln!(self.body, "  {tv} = load %CuneTrait, ptr {}", slot.ptr);
                let _ = writeln!(self.body, "  {v} = extractvalue %CuneTrait {tv}, 0");
                let _ = writeln!(self.body, "  call void @cune_release(ptr {v})");
            }
            LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) => {
                let ov = self.reg();
                let _ = writeln!(self.body, "  {ov} = load {}, ptr {}", slot.ty.ir_ty(), slot.ptr);
                self.emit_opt_release_val(&ov, &slot.ty);
            }
            LTy::Array(_) => {
                let v = self.reg();
                let _ = writeln!(self.body, "  {v} = load ptr, ptr {}", slot.ptr);
                let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {v})");
            }
            LTy::Set(e) => {
                let v = self.reg();
                let fn_n = format!("{}_free", Self::set_kind(e.as_ref()).0);
                let _ = writeln!(self.body, "  {v} = load ptr, ptr {}", slot.ptr);
                let _ = writeln!(self.body, "  call void @{fn_n}(ptr {v})");
            }
            LTy::Map(k, _) => {
                let v = self.reg();
                let fn_n = if **k == LTy::Int { "cune_imap_free" } else { "cune_map_free" };
                let _ = writeln!(self.body, "  {v} = load ptr, ptr {}", slot.ptr);
                let _ = writeln!(self.body, "  call void @{fn_n}(ptr {v})");
            }
            LTy::Chan(_) => {
                let v = self.reg();
                let _ = writeln!(self.body, "  {v} = load ptr, ptr {}", slot.ptr);
                let _ = writeln!(self.body, "  call void @cune_chan_release(ptr {v})");
            }
            LTy::File => {
                let v = self.reg();
                let _ = writeln!(self.body, "  {v} = load ptr, ptr {}", slot.ptr);
                let _ = writeln!(self.body, "  call void @cune_file_free(ptr {v})");
            }
            _ => {}
        }
    }

    fn emit_top_scope_releases(&mut self) {
        let slots: Vec<LocalSlot> = self
            .env
            .last()
            .map(|s| s.values().cloned().collect())
            .unwrap_or_default();
        for sl in slots {
            self.emit_release_slot(&sl);
        }
    }

    /// Release every scope from the innermost one down to (and including) `target`.
    /// Used by `break`/`continue`: the loop body and any nested block scopes are
    /// abandoned at once, so each of their locals must be released exactly once.
    fn emit_scope_releases_down_to(&mut self, target: usize) {
        let mut slots: Vec<LocalSlot> = Vec::new();
        for scope in self.env.iter().skip(target).rev() {
            slots.extend(scope.values().cloned());
        }
        for sl in slots {
            self.emit_release_slot(&sl);
        }
    }

    fn emit_all_local_releases(&mut self) {
        let guards: Vec<(String, &'static str, &'static str, String)> =
            self.active_iter_guards.iter().rev().cloned().collect();
        for (col_p, exit_fn, col_free_fn, snap_arr) in guards {
            let _ = writeln!(self.body, "  call void @{exit_fn}(ptr {col_p})");
            let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {snap_arr})");
            if !col_free_fn.is_empty() {
                let _ = writeln!(self.body, "  call void @{col_free_fn}(ptr {col_p})");
            }
        }
        let slots: Vec<LocalSlot> = self
            .env
            .iter()
            .skip(1)
            .rev()
            .flat_map(|s| s.values().cloned())
            .collect();
        for sl in slots {
            self.emit_release_slot(&sl);
        }
    }

    fn set_kind(elem: &LTy) -> (&'static str, &'static str) {
        match elem {
            LTy::Int => ("cune_iset", "i64"),
            LTy::Float => ("cune_fset", "double"),
            LTy::Class(_) | LTy::Trait(_) => ("cune_oset", "ptr"),
            _ => ("cune_set", "ptr"),
        }
    }

    fn is_borrowed_class_expr(e: &Expr) -> bool {
        match e {
            Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. } => true,
            Expr::Call { callee, .. } => matches!(
                callee.as_ref(),
                Expr::Field { field, .. } if field == "get"
            ),
            // `Or` expressions normalize ownership: the result is always an owned value
            // (borrowed payloads/defaults are retained in `emit_or_expr`), so callers must
            // not retain it again.
            _ => false,
        }
    }

    fn emit_retain_owned_val(&mut self, val: &str, ty: &LTy) {
        match ty {
            LTy::Class(_) | LTy::Fn { .. } => {
                let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
            }
            LTy::Trait(_) => {
                let objp = self.reg();
                let _ = writeln!(self.body, "  {objp} = extractvalue %CuneTrait {val}, 0");
                let _ = writeln!(self.body, "  call void @cune_retain(ptr {objp})");
            }
            LTy::Opt(_) => self.emit_opt_retain_val(val, ty),
            _ => {}
        }
    }

    /// Assign to a heap-owning field of a collection type (`[T]`, `{T}`, `Map<K,V>`).
    /// Clones borrowed sources, releases the previous field value, then stores.
    /// Returns `false` when the type is not an owning collection (caller handles it).
    fn emit_ref_field_assign(&mut self, fp: &str, fty: &LTy, value: &Expr, op: &AssignOp) -> bool {
        if !matches!(fty, LTy::Array(_) | LTy::Set(_) | LTy::Map(_, _)) {
            return false;
        }
        let mut rhs = self.emit_expr(value, Some(fty));
        if matches!(value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. }) {
            let cf = match fty {
                LTy::Array(_) => "cune_arr_clone".to_string(),
                LTy::Set(e) => format!("{}_clone", Self::set_kind(e.as_ref()).0),
                LTy::Map(k, _) => if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" }.to_string(),
                _ => unreachable!(),
            };
            let r = self.reg();
            let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {rhs})");
            rhs = r;
        }
        let final_v = match op {
            AssignOp::Assign => rhs,
            AssignOp::PlusEq => {
                let cur = self.reg();
                let _ = writeln!(self.body, "  {cur} = load {}, ptr {fp}", fty.ir_ty());
                self.emit_bin_val(BinOp::Add, fty, &cur, &rhs)
            }
            AssignOp::MinusEq => {
                let cur = self.reg();
                let _ = writeln!(self.body, "  {cur} = load {}, ptr {fp}", fty.ir_ty());
                self.emit_bin_val(BinOp::Sub, fty, &cur, &rhs)
            }
        };
        let old = self.reg();
        let ff = match fty {
            LTy::Array(_) => "cune_arr_free".to_string(),
            LTy::Set(e) => format!("{}_free", Self::set_kind(e.as_ref()).0),
            LTy::Map(k, _) => if **k == LTy::Int { "cune_imap_free" } else { "cune_map_free" }.to_string(),
            _ => unreachable!(),
        };
        let _ = writeln!(self.body, "  {old} = load ptr, ptr {fp}");
        let _ = writeln!(self.body, "  call void @{ff}(ptr {old})");
        let _ = writeln!(self.body, "  store ptr {final_v}, ptr {fp}");
        true
    }

    fn emit_stmt(&mut self, stmt: &Stmt) {
        if self.terminated {
            return;
        }
        match stmt {
            Stmt::Let { name, ty, init, .. } => {
                let hinted = ty.as_ref().map(|t| self.lty(t));
                // `infer_raw_lty` keeps the raw `Opt`/`Res` wrapper for direct calls, while an
                // `Or` expression is already unwrapped once by `infer_lty`; do not unwrap it again
                // (e.g. `passOpt(x) or fail` yields `Opt(Trait)`, not `Trait`).
                let init_ty = self.infer_raw_lty(init);
                let val_ty = hinted.clone().unwrap_or_else(|| init_ty.clone());
                let mut val = if matches!(&val_ty, LTy::Trait(_)) && matches!(&init_ty, LTy::Class(_)) {
                    let raw = self.emit_expr(init, Some(&init_ty));
                    self.coerce_val_to_lty(raw, &init_ty, &val_ty)
                } else if matches!(&val_ty, LTy::Opt(_)) {
                    self.emit_opt_wrap(init, &val_ty)
                } else {
                    self.emit_expr(init, Some(&val_ty))
                };
                // Reference / RC retain on binding from existing var, field, index, or `or` unwrap.
                if let (LTy::Array(_), Expr::Ident(_, _)) = (&val_ty, init) {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_clone(ptr {val})");
                    val = r;
                } else if let (LTy::Chan(_), Expr::Ident(_, _)) = (&val_ty, init) {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_clone(ptr {val})");
                    val = r;
                } else if let (LTy::Map(k, _), Expr::Ident(_, _)) = (&val_ty, init) {
                    let cf = if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" };
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                    val = r;
                } else if let (LTy::Set(e), Expr::Ident(_, _)) = (&val_ty, init) {
                    let cf = format!("{}_clone", Self::set_kind(e.as_ref()).0);
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                    val = r;
                } else if matches!(&val_ty, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(init) {
                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
                } else if matches!(&val_ty, LTy::Trait(_)) && Self::is_borrowed_class_expr(init) {
                    let obj_p = self.reg();
                    let _ = writeln!(self.body, "  {obj_p} = extractvalue %CuneTrait {val}, 0");
                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {obj_p})");
                } else if matches!(&val_ty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }))
                    && Self::is_borrowed_class_expr(init)
                {
                    self.emit_opt_retain_val(&val, &val_ty);
                }
                if self.terminated {
                    return;
                }
                let ap = self.reg();
                let _ = writeln!(self.body, "  {ap} = alloca {}", val_ty.ir_ty());
                let _ = writeln!(self.body, "  store {} {val}, ptr {ap}", val_ty.ir_ty());
                self.bind_slot(name.clone(), ap, val_ty);
            }
            Stmt::Assign { target, op, value, .. } => {
                match target {
                    Expr::Ident(name, _) => {
                        if let Some(slot) = self.lookup_slot(name) {
                            let val_ty = self.infer_lty(value);
                            let rhs_raw = if matches!(&slot.ty, LTy::Opt(_)) {
                                self.emit_opt_wrap(value, &slot.ty)
                            } else {
                                self.emit_expr(value, Some(&slot.ty))
                            };
                            let rhs = if matches!(&slot.ty, LTy::Opt(_)) {
                                rhs_raw
                            } else {
                                self.coerce_val_to_lty(rhs_raw, &val_ty, &slot.ty)
                            };
                            if self.terminated {
                                return;
                            }
                            let mut final_v = match op {
                                AssignOp::Assign => rhs,
                                AssignOp::PlusEq => {
                                    let cur = self.load_slot(&slot);
                                    self.emit_bin_val(BinOp::Add, &slot.ty, &cur, &rhs)
                                }
                                AssignOp::MinusEq => {
                                    let cur = self.load_slot(&slot);
                                    self.emit_bin_val(BinOp::Sub, &slot.ty, &cur, &rhs)
                                }
                            };
                            match &slot.ty {
                                LTy::Trait(_) => {
                                    if Self::is_borrowed_class_expr(value) {
                                        let new_obj = self.reg();
                                        let _ = writeln!(self.body, "  {new_obj} = extractvalue %CuneTrait {final_v}, 0");
                                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {new_obj})");
                                    }
                                    let old_tv = self.load_slot(&slot);
                                    let old_obj = self.reg();
                                    let _ = writeln!(self.body, "  {old_obj} = extractvalue %CuneTrait {old_tv}, 0");
                                    let _ = writeln!(self.body, "  call void @cune_release(ptr {old_obj})");
                                }
                                LTy::Class(_) | LTy::Fn { .. } => {
                                    if Self::is_borrowed_class_expr(value) {
                                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {final_v})");
                                    }
                                    let old_obj = self.load_slot(&slot);
                                    let _ = writeln!(self.body, "  call void @cune_release(ptr {old_obj})");
                                }
                                LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) => {
                                    if Self::is_borrowed_class_expr(value) {
                                        self.emit_opt_retain_val(&final_v, &slot.ty);
                                    }
                                    let old_ov = self.load_slot(&slot);
                                    self.emit_opt_release_val(&old_ov, &slot.ty);
                                }
                                LTy::Array(_) => {
                                    if matches!(value, Expr::Ident(_, _)) {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_clone(ptr {final_v})");
                                        final_v = r;
                                    }
                                    let old_v = self.load_slot(&slot);
                                    let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {old_v})");
                                }
                                LTy::Set(e) => {
                                    let pfx = Self::set_kind(e.as_ref()).0;
                                    let cf = format!("{pfx}_clone");
                                    let ff = format!("{pfx}_free");
                                    if matches!(value, Expr::Ident(_, _)) {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {final_v})");
                                        final_v = r;
                                    }
                                    let old_v = self.load_slot(&slot);
                                    let _ = writeln!(self.body, "  call void @{ff}(ptr {old_v})");
                                }
                                LTy::Map(k, _) => {
                                    let (cf, ff) = if **k == LTy::Int {
                                        ("cune_imap_clone", "cune_imap_free")
                                    } else {
                                        ("cune_map_clone", "cune_map_free")
                                    };
                                    if matches!(value, Expr::Ident(_, _)) {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {final_v})");
                                        final_v = r;
                                    }
                                    let old_v = self.load_slot(&slot);
                                    let _ = writeln!(self.body, "  call void @{ff}(ptr {old_v})");
                                }
                                _ => {}
                            }
                            let _ = writeln!(self.body, "  store {} {final_v}, ptr {}", slot.ty.ir_ty(), slot.ptr);
                        } else if let Some(cn) = self.current_class.clone() {
                            if let (Some(self_slot), Some((idx, fty))) = (
                                self.lookup_slot("self"),
                                self.class_field_idx.get(&cn).and_then(|m| m.get(name)).cloned(),
                            ) {
                                let obj_p = self.load_slot(&self_slot);
                                let fp = self.reg();
                                let _ = writeln!(self.body, "  {fp} = getelementptr inbounds %{cn}, ptr {obj_p}, i32 0, i32 {idx}");
                                if matches!(fty, LTy::Class(_) | LTy::Fn { .. }) {
                                    let rhs = self.emit_expr(value, Some(&fty));
                                    let _ = writeln!(self.body, "  call void @cune_link_field(ptr {fp}, ptr {rhs})");
                                    if !Self::is_borrowed_class_expr(value) {
                                        let _ = writeln!(self.body, "  call void @cune_release(ptr {rhs})");
                                    }
                                } else if matches!(&fty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. })) {
                                    let opt_v = self.emit_opt_wrap(value, &fty);
                                    let snippet = self.fmt_link_opt_class_field(&fp, &opt_v);
                                    self.body.push_str(&snippet);
                                    if !Self::is_borrowed_class_expr(value) {
                                        self.emit_opt_release_val(&opt_v, &fty);
                                    }
                                } else if !self.emit_ref_field_assign(&fp, &fty, value, op) {
                                    let rhs = self.emit_expr(value, Some(&fty));
                                    let final_v = match op {
                                        AssignOp::Assign => rhs,
                                        AssignOp::PlusEq => {
                                            let cur = self.reg();
                                            let _ = writeln!(self.body, "  {cur} = load {}, ptr {fp}", fty.ir_ty());
                                            self.emit_bin_val(BinOp::Add, &fty, &cur, &rhs)
                                        }
                                        AssignOp::MinusEq => {
                                            let cur = self.reg();
                                            let _ = writeln!(self.body, "  {cur} = load {}, ptr {fp}", fty.ir_ty());
                                            self.emit_bin_val(BinOp::Sub, &fty, &cur, &rhs)
                                        }
                                    };
                                    let _ = writeln!(self.body, "  store {} {final_v}, ptr {fp}", fty.ir_ty());
                                }
                            }
                        }
                    }
                    Expr::Field { object, field, .. } => {
                        let obj_ty = self.infer_lty(object);
                        if let LTy::Class(cn) = obj_ty {
                            let obj_p = self.emit_expr(object, None);
                            let (idx, fty) = self.class_field_idx[&cn][field].clone();
                            let fp = self.reg();
                            let _ = writeln!(self.body, "  {fp} = getelementptr inbounds %{cn}, ptr {obj_p}, i32 0, i32 {idx}");
                            if matches!(fty, LTy::Class(_) | LTy::Fn { .. }) {
                                let rhs = self.emit_expr(value, Some(&fty));
                                let _ = writeln!(self.body, "  call void @cune_link_field(ptr {fp}, ptr {rhs})");
                                if !Self::is_borrowed_class_expr(value) {
                                    let _ = writeln!(self.body, "  call void @cune_release(ptr {rhs})");
                                }
                            } else if matches!(&fty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. })) {
                                let opt_v = self.emit_opt_wrap(value, &fty);
                                let snippet = self.fmt_link_opt_class_field(&fp, &opt_v);
                                self.body.push_str(&snippet);
                                if !Self::is_borrowed_class_expr(value) {
                                    self.emit_opt_release_val(&opt_v, &fty);
                                }
                            } else if !self.emit_ref_field_assign(&fp, &fty, value, op) {
                                let rhs = self.emit_expr(value, Some(&fty));
                                let final_v = match op {
                                    AssignOp::Assign => rhs,
                                    AssignOp::PlusEq => {
                                        let cur = self.reg();
                                        let _ = writeln!(self.body, "  {cur} = load {}, ptr {fp}", fty.ir_ty());
                                        self.emit_bin_val(BinOp::Add, &fty, &cur, &rhs)
                                    }
                                    AssignOp::MinusEq => {
                                        let cur = self.reg();
                                        let _ = writeln!(self.body, "  {cur} = load {}, ptr {fp}", fty.ir_ty());
                                        self.emit_bin_val(BinOp::Sub, &fty, &cur, &rhs)
                                    }
                                };
                                let _ = writeln!(self.body, "  store {} {final_v}, ptr {fp}", fty.ir_ty());
                            }
                        }
                    }
                    Expr::Index { object, index, .. } => {
                        let obj_ty = self.infer_lty(object);
                        if let LTy::Array(elem_ty) = obj_ty {
                            let arr_p = self.emit_expr(object, None);
                            let idx_v = self.emit_expr(index, Some(&LTy::Int));
                            let val_v = self.emit_expr(value, Some(&elem_ty));
                            if matches!(elem_ty.as_ref(), LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(value) {
                                let _ = writeln!(self.body, "  call void @cune_retain(ptr {val_v})");
                            }
                            let tmp = self.reg();
                            let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  store {} {val_v}, ptr {tmp}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  call void @cune_arr_set_raw(ptr {arr_p}, i64 {idx_v}, ptr {tmp})");
                        }
                    }
                    _ => {}
                }
            }
            Stmt::Return(expr, _) => {
                if let Some((res_ptr, done_lbl, res_ty, env_depth)) = self.lambda_ret_stack.last().cloned() {
                    if let (Some(rp), Some(rty), Some(e)) = (res_ptr, res_ty, expr) {
                        let actual = self.infer_lty(e);
                        let raw = if matches!(&rty, LTy::Opt(_)) {
                            self.emit_opt_wrap(e, &rty)
                        } else {
                            self.emit_expr(e, Some(&rty))
                        };
                        if !self.terminated {
                            let val = self.coerce_val_to_lty(raw, &actual, &rty);
                            if matches!(&rty, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(e) {
                                let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
                            } else if matches!(&rty, LTy::Trait(_)) && Self::is_borrowed_class_expr(e) {
                                let op = self.reg();
                                let _ = writeln!(self.body, "  {op} = extractvalue %CuneTrait {val}, 0");
                                let _ = writeln!(self.body, "  call void @cune_retain(ptr {op})");
                            } else if matches!(&rty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_)))
                                && Self::is_borrowed_class_expr(e)
                            {
                                self.emit_opt_retain_val(&val, &rty);
                            }
                            let _ = writeln!(self.body, "  store {} {val}, ptr {rp}", rty.ir_ty());
                        }
                    } else if let Some(e) = expr {
                        let _ = self.emit_expr(e, None);
                    }
                    if !self.terminated {
                        let cur_depth = self.env.len();
                        let slots: Vec<LocalSlot> = self
                            .env
                            .iter()
                            .skip(env_depth)
                            .take(cur_depth.saturating_sub(env_depth))
                            .rev()
                            .flat_map(|s| s.values().cloned())
                            .collect();
                        for sl in slots {
                            self.emit_release_slot(&sl);
                        }
                        let _ = writeln!(self.body, "  br label %{done_lbl}");
                        self.terminated = true;
                    }
                } else {
                    self.emit_return(expr.as_ref());
                }
            }
            Stmt::Fail(expr, _) => {
                let msg = self.emit_expr(expr, Some(&LTy::Str));
                self.emit_fail_msg(&msg);
            }
            Stmt::Break(_) => {
                if let Some((brk, _, depth)) = self.loop_stack.last().cloned() {
                    self.emit_scope_releases_down_to(depth);
                    let _ = writeln!(self.body, "  br label %{brk}");
                    self.terminated = true;
                }
            }
            Stmt::Continue(_) => {
                if let Some((_, cont, depth)) = self.loop_stack.last().cloned() {
                    self.emit_scope_releases_down_to(depth);
                    let _ = writeln!(self.body, "  br label %{cont}");
                    self.terminated = true;
                }
            }
            Stmt::Defer(expr, _) => {
                let idx = self.fn_defer_cursor;
                self.fn_defer_cursor += 1;
                if let Some((flag_ptr, slot_expr)) = self.fn_defers.get_mut(idx) {
                    *slot_expr = expr.clone();
                    let fp = flag_ptr.clone();
                    let _ = writeln!(self.body, "  store i1 true, ptr {fp}");
                }
            }
            Stmt::If { cond, then_body, else_body, .. } => {
                let cv = self.emit_expr(cond, Some(&LTy::Bool));
                let tl = self.lbl("if_then");
                let el = self.lbl("if_else");
                let end = self.lbl("if_end");
                let target_else = if else_body.is_some() { el.clone() } else { end.clone() };
                let _ = writeln!(self.body, "  br i1 {cv}, label %{tl}, label %{target_else}");
                let _ = writeln!(self.body, "{tl}:");
                self.terminated = false;
                self.push_env();
                for s in then_body {
                    if self.terminated {
                        break;
                    }
                    self.emit_stmt(s);
                }
                if !self.terminated {
                    self.emit_top_scope_releases();
                    let _ = writeln!(self.body, "  br label %{end}");
                }
                let then_term = self.terminated;
                self.pop_env();

                let mut else_term = false;
                if let Some(eb) = else_body {
                    let _ = writeln!(self.body, "{el}:");
                    self.terminated = false;
                    self.push_env();
                    for s in eb {
                        if self.terminated {
                            break;
                        }
                        self.emit_stmt(s);
                    }
                    if !self.terminated {
                        self.emit_top_scope_releases();
                        let _ = writeln!(self.body, "  br label %{end}");
                    }
                    else_term = self.terminated;
                    self.pop_env();
                }

                if !(then_term && else_term && else_body.is_some()) {
                    let _ = writeln!(self.body, "{end}:");
                    self.terminated = false;
                } else {
                    self.terminated = true;
                }
            }
            Stmt::ForWhile { cond, body, .. } => {
                let hdr = self.lbl("wl_cond");
                let bd = self.lbl("wl_body");
                let end = self.lbl("wl_end");
                let _ = writeln!(self.body, "  br label %{hdr}");
                let _ = writeln!(self.body, "{hdr}:");
                self.terminated = false;
                let cv = self.emit_expr(cond, Some(&LTy::Bool));
                let _ = writeln!(self.body, "  br i1 {cv}, label %{bd}, label %{end}");
                let _ = writeln!(self.body, "{bd}:");
                self.loop_stack.push((end.clone(), hdr.clone(), self.env.len()));
                self.push_env();
                for s in body {
                    if self.terminated {
                        break;
                    }
                    self.emit_stmt(s);
                }
                if !self.terminated {
                    self.emit_top_scope_releases();
                    let _ = writeln!(self.body, "  br label %{hdr}");
                }
                self.pop_env();
                self.loop_stack.pop();
                let _ = writeln!(self.body, "{end}:");
                self.terminated = false;
            }
            Stmt::ForIn { var_name, iter, body, .. } => {
                if let Expr::Range { start, end, inclusive, .. } = iter {
                    let sv = self.emit_expr(start, Some(&LTy::Int));
                    let ev = self.emit_expr(end, Some(&LTy::Int));
                    let iptr = self.reg();
                    let _ = writeln!(self.body, "  {iptr} = alloca i64");
                    let _ = writeln!(self.body, "  store i64 {sv}, ptr {iptr}");
                    let hdr = self.lbl("fr_cond");
                    let bd = self.lbl("fr_body");
                    let step = self.lbl("fr_step");
                    let end_l = self.lbl("fr_end");
                    let _ = writeln!(self.body, "  br label %{hdr}");
                    let _ = writeln!(self.body, "{hdr}:");
                    let cur = self.reg();
                    let cmp = self.reg();
                    let pred = if *inclusive { "sle" } else { "slt" };
                    let _ = writeln!(self.body, "  {cur} = load i64, ptr {iptr}");
                    let _ = writeln!(self.body, "  {cmp} = icmp {pred} i64 {cur}, {ev}");
                    let _ = writeln!(self.body, "  br i1 {cmp}, label %{bd}, label %{end_l}");
                    let _ = writeln!(self.body, "{bd}:");
                    self.terminated = false;
                    self.loop_stack.push((end_l.clone(), step.clone(), self.env.len()));
                    self.push_env();
                    self.bind_slot(var_name.clone(), iptr.clone(), LTy::Int);
                    for s in body {
                        if self.terminated {
                            break;
                        }
                        self.emit_stmt(s);
                    }
                    if !self.terminated {
                        self.emit_top_scope_releases();
                        let _ = writeln!(self.body, "  br label %{step}");
                    }
                    self.pop_env();
                    self.loop_stack.pop();
                    let _ = writeln!(self.body, "{step}:");
                    let cur2 = self.reg();
                    let nxt = self.reg();
                    let _ = writeln!(self.body, "  {cur2} = load i64, ptr {iptr}");
                    let _ = writeln!(self.body, "  {nxt} = add i64 {cur2}, 1");
                    let _ = writeln!(self.body, "  store i64 {nxt}, ptr {iptr}");
                    let _ = writeln!(self.body, "  br label %{hdr}");
                    let _ = writeln!(self.body, "{end_l}:");
                    self.terminated = false;
                } else {
                    let iter_ty = self.infer_lty(iter);
                    let iter_spec: Option<(LTy, String, &'static str, &'static str, String)> = match iter_ty {
                        LTy::Array(elem_ty) => {
                            let raw_a = self.emit_expr(iter, None);
                            let arr_c = self.reg();
                            let _ = writeln!(self.body, "  {arr_c} = call ptr @cune_arr_clone(ptr {raw_a})");
                            let _ = writeln!(self.body, "  call void @cune_arr_iter_enter(ptr {arr_c})");
                            Some((*elem_ty, arr_c.clone(), "cune_arr_iter_exit", "", arr_c))
                        }
                        LTy::Set(elem_ty) => {
                            let pfx = Self::set_kind(elem_ty.as_ref()).0;
                            let clone_fn = format!("{pfx}_clone");
                            let enter_fn = format!("{pfx}_iter_enter");
                            let vals_fn = format!("{pfx}_values");
                            let raw_s = self.emit_expr(iter, None);
                            let set_c = self.reg();
                            let snap = self.reg();
                            let _ = writeln!(self.body, "  {set_c} = call ptr @{clone_fn}(ptr {raw_s})");
                            let _ = writeln!(self.body, "  call void @{enter_fn}(ptr {set_c})");
                            let _ = writeln!(self.body, "  {snap} = call ptr @{vals_fn}(ptr {set_c})");
                            // exit_fn must be &'static-like string; we leak small strings via Box? easier use match below
                            let exit_fn: &'static str = match pfx {
                                "cune_iset" => "cune_iset_iter_exit",
                                "cune_fset" => "cune_fset_iter_exit",
                                "cune_oset" => "cune_oset_iter_exit",
                                _ => "cune_set_iter_exit",
                            };
                            let free_fn_s: &'static str = match pfx {
                                "cune_iset" => "cune_iset_free",
                                "cune_fset" => "cune_fset_free",
                                "cune_oset" => "cune_oset_free",
                                _ => "cune_set_free",
                            };
                            Some((*elem_ty, set_c, exit_fn, free_fn_s, snap))
                        }
                        LTy::Map(key_ty, _) => {
                            let is_int = *key_ty == LTy::Int;
                            let (clone_fn, enter_fn, exit_fn, keys_fn) = if is_int {
                                ("cune_imap_clone", "cune_imap_iter_enter", "cune_imap_iter_exit", "cune_imap_keys")
                            } else {
                                ("cune_map_clone", "cune_map_iter_enter", "cune_map_iter_exit", "cune_map_keys")
                            };
                            let raw_m = self.emit_expr(iter, None);
                            let map_c = self.reg();
                            let snap = self.reg();
                            let _ = writeln!(self.body, "  {map_c} = call ptr @{clone_fn}(ptr {raw_m})");
                            let _ = writeln!(self.body, "  call void @{enter_fn}(ptr {map_c})");
                            let _ = writeln!(self.body, "  {snap} = call ptr @{keys_fn}(ptr {map_c})");
                            let free_fn = if is_int { "cune_imap_free" } else { "cune_map_free" };
                            Some((*key_ty, map_c, exit_fn, free_fn, snap))
                        }
                        _ => None,
                    };
                    if let Some((elem_ty, guard_p, exit_fn, col_free_fn, snap_arr)) = iter_spec {
                        self.active_iter_guards.push((guard_p.clone(), exit_fn, col_free_fn, snap_arr.clone()));
                        let len = self.reg();
                        let _ = writeln!(self.body, "  {len} = call i64 @cune_arr_len(ptr {snap_arr})");
                        let iptr = self.reg();
                        let _ = writeln!(self.body, "  {iptr} = alloca i64");
                        let _ = writeln!(self.body, "  store i64 0, ptr {iptr}");
                        let hdr = self.lbl("fa_cond");
                        let bd = self.lbl("fa_body");
                        let step = self.lbl("fa_step");
                        let end_l = self.lbl("fa_end");
                        let _ = writeln!(self.body, "  br label %{hdr}");
                        let _ = writeln!(self.body, "{hdr}:");
                        let cur = self.reg();
                        let cmp = self.reg();
                        let _ = writeln!(self.body, "  {cur} = load i64, ptr {iptr}");
                        let _ = writeln!(self.body, "  {cmp} = icmp slt i64 {cur}, {len}");
                        let _ = writeln!(self.body, "  br i1 {cmp}, label %{bd}, label %{end_l}");
                        let _ = writeln!(self.body, "{bd}:");
                        self.terminated = false;
                        let data = self.reg();
                        let ep = self.reg();
                        let ev = self.reg();
                        let vp = self.reg();
                        let _ = writeln!(self.body, "  {data} = call ptr @cune_arr_data(ptr {snap_arr})");
                        let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {cur}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}", elem_ty.ir_ty());
                        if matches!(elem_ty, LTy::Class(_) | LTy::Fn { .. }) {
                            let _ = writeln!(self.body, "  call void @cune_retain(ptr {ev})");
                        }
                        let _ = writeln!(self.body, "  {vp} = alloca {}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  store {} {ev}, ptr {vp}", elem_ty.ir_ty());
                        self.loop_stack.push((end_l.clone(), step.clone(), self.env.len()));
                        self.push_env();
                        self.bind_slot(var_name.clone(), vp, elem_ty);
                        for s in body {
                            if self.terminated {
                                break;
                            }
                            self.emit_stmt(s);
                        }
                        if !self.terminated {
                            self.emit_top_scope_releases();
                            let _ = writeln!(self.body, "  br label %{step}");
                        }
                        self.pop_env();
                        self.loop_stack.pop();
                        let _ = writeln!(self.body, "{step}:");
                        let cur2 = self.reg();
                        let nxt = self.reg();
                        let _ = writeln!(self.body, "  {cur2} = load i64, ptr {iptr}");
                        let _ = writeln!(self.body, "  {nxt} = add i64 {cur2}, 1");
                        let _ = writeln!(self.body, "  store i64 {nxt}, ptr {iptr}");
                        let _ = writeln!(self.body, "  br label %{hdr}");
                        let _ = writeln!(self.body, "{end_l}:");
                        self.active_iter_guards.pop();
                        let _ = writeln!(self.body, "  call void @{exit_fn}(ptr {guard_p})");
                        let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {snap_arr})");
                        if !col_free_fn.is_empty() {
                            let _ = writeln!(self.body, "  call void @{col_free_fn}(ptr {guard_p})");
                        }
                        self.terminated = false;
                    }
                }
            }
            Stmt::Expr(expr, _) => {
                let wrap_pool = match expr {
                    Expr::Call { callee, args, .. } => {
                        matches!(callee.as_ref(), Expr::Ident(n, _) if n == "print")
                            && args.iter().all(|a| Self::is_pure_str_pool_expr(&a.value))
                    }
                    _ => false,
                };
                if wrap_pool {
                    let mark = self.reg();
                    let _ = writeln!(self.body, "  {mark} = call i64 @cune_str_pool_mark()");
                    let _ = self.emit_expr(expr, None);
                    let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {mark})");
                } else {
                    let _ = self.emit_expr(expr, None);
                }
            }
        }
    }

    fn load_slot(&mut self, slot: &LocalSlot) -> String {
        let r = self.reg();
        let _ = writeln!(self.body, "  {r} = load {}, ptr {}", slot.ty.ir_ty(), slot.ptr);
        r
    }

    fn emit_return(&mut self, expr: Option<&Expr>) {
        if self.is_main {
            self.emit_run_defers();
            self.emit_all_local_releases();
            let _ = writeln!(self.body, "  call void @cune_heap_shutdown()");
            let _ = writeln!(self.body, "  ret i32 0");
            self.terminated = true;
            return;
        }
        match (&self.current_fn_ret.clone(), expr) {
            (RetType::Unit, _) => {
                self.emit_run_defers();
                self.emit_all_local_releases();
                let _ = writeln!(self.body, "  ret void");
            }
            (RetType::FallibleUnit, _) => {
                self.emit_run_defers();
                self.emit_all_local_releases();
                let _ = writeln!(self.body, "  ret %CuneUnitRes {{ i1 true, ptr null }}");
            }
            (RetType::Value(te), Some(e)) => {
                let ty = self.lty(te);
                let actual = self.infer_lty(e);
                let val_raw = if matches!(&ty, LTy::Opt(_)) {
                    self.emit_opt_wrap(e, &ty)
                } else {
                    self.emit_expr(e, Some(&ty))
                };
                if self.terminated {
                    return;
                }
                let val = self.coerce_val_to_lty(val_raw, &actual, &ty);
                if matches!(&ty, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(e) {
                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
                } else if matches!(&ty, LTy::Trait(_)) && Self::is_borrowed_class_expr(e) {
                    let obj_p = self.reg();
                    let _ = writeln!(self.body, "  {obj_p} = extractvalue %CuneTrait {val}, 0");
                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {obj_p})");
                } else if matches!(&ty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }))
                    && Self::is_borrowed_class_expr(e)
                {
                    self.emit_opt_retain_val(&val, &ty);
                }
                self.emit_run_defers();
                self.emit_all_local_releases();
                let _ = writeln!(self.body, "  ret {} {val}", ty.ir_ty());
            }
            (RetType::FallibleValue(te), Some(e)) => {
                let inner = self.lty(te);
                let actual = self.infer_lty(e);
                let res_ty = LTy::Res(Box::new(inner.clone()));
                let val_raw = self.emit_expr(e, Some(&inner));
                if self.terminated {
                    return;
                }
                let val = self.coerce_val_to_lty(val_raw, &actual, &inner);
                if matches!(&inner, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(e) {
                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
                } else if matches!(&inner, LTy::Trait(_)) && Self::is_borrowed_class_expr(e) {
                    let obj_p = self.reg();
                    let _ = writeln!(self.body, "  {obj_p} = extractvalue %CuneTrait {val}, 0");
                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {obj_p})");
                } else if matches!(&inner, LTy::Opt(o) if matches!(o.as_ref(), LTy::Class(_) | LTy::Trait(_)))
                    && Self::is_borrowed_class_expr(e)
                {
                    self.emit_opt_retain_val(&val, &inner);
                }
                self.emit_run_defers();
                self.emit_all_local_releases();
                let r1 = self.reg();
                let r2 = self.reg();
                let _ = writeln!(self.body, "  {r1} = insertvalue {} zeroinitializer, i1 true, 0", res_ty.ir_ty());
                let _ = writeln!(self.body, "  {r2} = insertvalue {} {r1}, {} {val}, 1", res_ty.ir_ty(), inner.ir_ty());
                let _ = writeln!(self.body, "  ret {} {r2}", res_ty.ir_ty());
            }
            _ => {
                self.emit_run_defers();
                self.emit_all_local_releases();
                let _ = writeln!(self.body, "  ret void");
            }
        }
        self.terminated = true;
    }

    fn emit_fail_msg(&mut self, msg: &str) {
        self.emit_run_defers();
        self.emit_all_local_releases();
        if self.is_main {
            let _ = writeln!(self.body, "  call void @cune_eprintln(ptr {msg})");
            let _ = writeln!(self.body, "  call void @cune_heap_shutdown()");
            let _ = writeln!(self.body, "  ret i32 1");
            self.terminated = true;
            return;
        }
        match self.current_fn_ret.clone() {
            RetType::FallibleUnit => {
                let r1 = self.reg();
                let r2 = self.reg();
                let _ = writeln!(self.body, "  {r1} = insertvalue %CuneUnitRes zeroinitializer, i1 false, 0");
                let _ = writeln!(self.body, "  {r2} = insertvalue %CuneUnitRes {r1}, ptr {msg}, 1");
                let _ = writeln!(self.body, "  ret %CuneUnitRes {r2}");
            }
            RetType::FallibleValue(te) => {
                let inner = self.lty(&te);
                let res_ty = LTy::Res(Box::new(inner));
                let e1 = self.reg();
                let r1 = self.reg();
                let _ = writeln!(self.body, "  {e1} = insertvalue %CuneError zeroinitializer, ptr {msg}, 0");
                let _ = writeln!(self.body, "  {r1} = insertvalue {} zeroinitializer, %CuneError {e1}, 2", res_ty.ir_ty());
                let _ = writeln!(self.body, "  ret {} {r1}", res_ty.ir_ty());
            }
            _ => {
                let _ = writeln!(self.body, "  call void @cune_panic(ptr {msg})");
                let _ = writeln!(self.body, "  unreachable");
            }
        }
        self.terminated = true;
    }

    fn is_pure_str_pool_expr(e: &Expr) -> bool {
        match e {
            Expr::Int(..) | Expr::Float(..) | Expr::Bool(..) | Expr::Str(..) | Expr::Null(..) | Expr::Ident(..) => true,
            Expr::InterpStr(segs, _) => segs.iter().all(|seg| match seg {
                InterpSegment::Text(_) => true,
                InterpSegment::Expr { expr, .. } => Self::is_pure_str_pool_expr(expr),
            }),
            Expr::Unary { expr, .. } => Self::is_pure_str_pool_expr(expr),
            Expr::Binary { lhs, rhs, .. } => {
                Self::is_pure_str_pool_expr(lhs) && Self::is_pure_str_pool_expr(rhs)
            }
            Expr::ChainedCmp { first, ops, .. } => {
                Self::is_pure_str_pool_expr(first)
                    && ops.iter().all(|(_, r)| Self::is_pure_str_pool_expr(r))
            }
            Expr::Field { object, .. } => Self::is_pure_str_pool_expr(object),
            Expr::Index { object, index, .. } => {
                Self::is_pure_str_pool_expr(object) && Self::is_pure_str_pool_expr(index)
            }
            _ => false,
        }
    }

    fn emit_opt_wrap(&mut self, e: &Expr, opt_ty: &LTy) -> String {
        if matches!(e, Expr::Null(_)) {
            return "zeroinitializer".into();
        }
        if matches!(self.infer_raw_lty(e), LTy::Opt(_)) {
            return self.emit_expr(e, None);
        }
        if let LTy::Opt(inner) = opt_ty {
            let actual = self.infer_raw_lty(e);
            let raw_v = self.emit_expr(e, Some(inner));
            let v = self.coerce_val_to_lty(raw_v, &actual, inner);
            let r1 = self.reg();
            let r2 = self.reg();
            let _ = writeln!(self.body, "  {r1} = insertvalue {} zeroinitializer, i1 true, 0", opt_ty.ir_ty());
            let _ = writeln!(self.body, "  {r2} = insertvalue {} {r1}, {} {v}, 1", opt_ty.ir_ty(), inner.ir_ty());
            return r2;
        }
        self.emit_expr(e, Some(opt_ty))
    }

    fn emit_bin_val(&mut self, op: BinOp, ty: &LTy, lv: &str, rv: &str) -> String {
        let r = self.reg();
        let is_f = *ty == LTy::Float;
        match op {
            BinOp::Add if *ty == LTy::Str => {
                let _ = writeln!(self.body, "  {r} = call ptr @cune_str_cat(ptr {lv}, ptr {rv})");
            }
            BinOp::Add => {
                let ins = if is_f { "fadd double" } else { "add i64" };
                let _ = writeln!(self.body, "  {r} = {ins} {lv}, {rv}");
            }
            BinOp::Sub => {
                let ins = if is_f { "fsub double" } else { "sub i64" };
                let _ = writeln!(self.body, "  {r} = {ins} {lv}, {rv}");
            }
            BinOp::Mul => {
                let ins = if is_f { "fmul double" } else { "mul i64" };
                let _ = writeln!(self.body, "  {r} = {ins} {lv}, {rv}");
            }
            BinOp::Div if *ty == LTy::Path => {
                let _ = writeln!(self.body, "  {r} = call ptr @cune_path_join(ptr {lv}, ptr {rv})");
            }
            BinOp::Div => {
                let ins = if is_f { "fdiv double" } else { "sdiv i64" };
                let _ = writeln!(self.body, "  {r} = {ins} {lv}, {rv}");
            }
            BinOp::Mod => {
                let _ = writeln!(self.body, "  {r} = srem i64 {lv}, {rv}");
            }
            BinOp::Eq if matches!(ty, LTy::Str | LTy::Path) => {
                let _ = writeln!(self.body, "  {r} = call i1 @cune_str_eq(ptr {lv}, ptr {rv})");
            }
            BinOp::NotEq if matches!(ty, LTy::Str | LTy::Path) => {
                let eq = self.reg();
                let _ = writeln!(self.body, "  {eq} = call i1 @cune_str_eq(ptr {lv}, ptr {rv})");
                let _ = writeln!(self.body, "  {r} = xor i1 {eq}, true");
            }
            BinOp::Eq => {
                let ins = if is_f { "fcmp oeq double".to_string() } else { format!("icmp eq {}", ty.ir_ty()) };
                let _ = writeln!(self.body, "  {r} = {ins} {lv}, {rv}");
            }
            BinOp::NotEq => {
                let ins = if is_f { "fcmp one double".to_string() } else { format!("icmp ne {}", ty.ir_ty()) };
                let _ = writeln!(self.body, "  {r} = {ins} {lv}, {rv}");
            }
            BinOp::Lt => {
                let ins = if is_f { "fcmp olt double" } else { "icmp slt i64" };
                let _ = writeln!(self.body, "  {r} = {ins} {lv}, {rv}");
            }
            BinOp::LtEq => {
                let ins = if is_f { "fcmp ole double" } else { "icmp sle i64" };
                let _ = writeln!(self.body, "  {r} = {ins} {lv}, {rv}");
            }
            BinOp::Gt => {
                let ins = if is_f { "fcmp ogt double" } else { "icmp sgt i64" };
                let _ = writeln!(self.body, "  {r} = {ins} {lv}, {rv}");
            }
            BinOp::GtEq => {
                let ins = if is_f { "fcmp oge double" } else { "icmp sge i64" };
                let _ = writeln!(self.body, "  {r} = {ins} {lv}, {rv}");
            }
            BinOp::And => {
                let _ = writeln!(self.body, "  {r} = and i1 {lv}, {rv}");
            }
            BinOp::Or => {
                let _ = writeln!(self.body, "  {r} = or i1 {lv}, {rv}");
            }
            BinOp::In => {
                let _ = writeln!(self.body, "  {r} = icmp ne i1 0, 0");
            }
        }
        r
    }

    fn emit_expr(&mut self, expr: &Expr, hint: Option<&LTy>) -> String {
        if let Some(h @ LTy::Opt(_)) = hint {
            if !matches!(expr, Expr::Or { .. }) {
                return self.emit_opt_wrap(expr, h);
            }
        }
        match expr {
            Expr::Int(v, _) => v.to_string(),
            Expr::Float(v, _) => format!("{v:.17e}"),
            Expr::Bool(b, _) => if *b { "true" } else { "false" }.to_string(),
            Expr::Null(_) => match hint {
                Some(LTy::Opt(_)) => "zeroinitializer".to_string(),
                _ => "null".to_string(),
            },
            Expr::Str(s, _) => self.emit_str_ptr(s),
            Expr::Lambda { params, ret, body, is_expr, .. } => {
                self.emit_closure_expr(params, ret.as_ref(), body, *is_expr)
            }
            Expr::InterpStr(segs, _) => {
                let empty = self.emit_str_ptr("");
                let mut acc = self.reg();
                let _ = writeln!(self.body, "  {acc} = call ptr @cune_fmt_str(ptr {empty})");
                for seg in segs {
                    let piece = match seg {
                        InterpSegment::Text(t) => {
                            let gp = self.emit_str_ptr(t);
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call ptr @cune_fmt_str(ptr {gp})");
                            r
                        }
                        InterpSegment::Expr { expr: e, debug } => {
                            let ty = self.infer_lty(e);
                            let ev = self.emit_expr(e, None);
                            let mut tmp_buf = String::new();
                            let fmted = self.fmt_value_into(&mut tmp_buf, &ev, &ty, *debug);
                            self.body.push_str(&tmp_buf);
                            if *debug {
                                let label = self.expr_label(e);
                                let lp = self.emit_str_ptr(&format!("{label}="));
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call ptr @cune_str_cat(ptr {lp}, ptr {fmted})");
                                r
                            } else {
                                fmted
                            }
                        }
                    };
                    let nxt = self.reg();
                    let _ = writeln!(self.body, "  {nxt} = call ptr @cune_str_cat(ptr {acc}, ptr {piece})");
                    acc = nxt;
                }
                acc
            }
            Expr::Ident(name, _) => {
                if let Some(slot) = self.lookup_slot(name) {
                    self.load_slot(&slot)
                } else if let Some(cn) = self.current_class.clone() {
                    if let (Some(self_slot), Some((idx, fty))) = (
                        self.lookup_slot("self"),
                        self.class_field_idx.get(&cn).and_then(|m| m.get(name)).cloned(),
                    ) {
                        let obj_p = self.load_slot(&self_slot);
                        let fp = self.reg();
                        let fv = self.reg();
                        let _ = writeln!(self.body, "  {fp} = getelementptr inbounds %{cn}, ptr {obj_p}, i32 0, i32 {idx}");
                        let _ = writeln!(self.body, "  {fv} = load {}, ptr {fp}", fty.ir_ty());
                        fv
                    } else {
                        "0".into()
                    }
                } else {
                    "0".into()
                }
            }
            Expr::EnumShorthand(v, _) => {
                if let Some(LTy::Enum(en)) = hint {
                    if let Some(pos) = self.enums.get(en).and_then(|vs| vs.iter().position(|x| x == v)) {
                        return pos.to_string();
                    }
                }
                "0".into()
            }
            Expr::Array(elems, _) => {
                let elem_ty = match hint {
                    Some(LTy::Array(inner)) => (**inner).clone(),
                    _ => elems.first().map(|e| self.infer_lty(e)).unwrap_or(LTy::Int),
                };
                let arr = self.reg();
                if matches!(&elem_ty, LTy::Class(_) | LTy::Fn { .. }) {
                    let _ = writeln!(self.body, "  {arr} = call ptr @cune_arr_new_obj()");
                } else {
                    let _ = writeln!(self.body, "  {arr} = call ptr @cune_arr_new(i64 {})", elem_ty.size_bytes());
                }
                for e in elems {
                    let ev = self.emit_expr(e, Some(&elem_ty));
                    if matches!(&elem_ty, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(e) {
                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {ev})");
                    }
                    let tmp = self.reg();
                    let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                    let _ = writeln!(self.body, "  store {} {ev}, ptr {tmp}", elem_ty.ir_ty());
                    let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {arr}, ptr {tmp})");
                }
                arr
            }
            Expr::Set(elems, _) => {
                let elem_ty = match hint {
                    Some(LTy::Set(inner)) => (**inner).clone(),
                    _ => elems.first().map(|e| self.infer_lty(e)).unwrap_or(LTy::Int),
                };
                let (pfx, e_ir) = Self::set_kind(&elem_ty);
                let s = self.reg();
                let _ = writeln!(self.body, "  {s} = call ptr @{pfx}_new()");
                for e in elems {
                    let ev = self.emit_expr(e, Some(&elem_ty));
                    if matches!(&elem_ty, LTy::Class(_)) && Self::is_borrowed_class_expr(e) {
                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {ev})");
                    }
                    let _ = writeln!(self.body, "  call void @{pfx}_add(ptr {s}, {e_ir} {ev})");
                }
                s
            }
            Expr::Map(entries, _) => {
                let (key_ty, val_ty) = match hint {
                    Some(LTy::Map(k, v)) => ((**k).clone(), (**v).clone()),
                    _ => {
                        let kt = entries.first().map(|(k, _)| self.infer_lty(k)).unwrap_or(LTy::Int);
                        let vt = entries.first().map(|(_, v)| self.infer_lty(v)).unwrap_or(LTy::Int);
                        (kt, vt)
                    }
                };
                let is_int = key_ty == LTy::Int;
                let pfx = if is_int { "cune_imap" } else { "cune_map" };
                let k_ir = if is_int { "i64" } else { "ptr" };
                let m = self.reg();
                let _ = writeln!(self.body, "  {m} = call ptr @{pfx}_new(i64 {})", val_ty.size_bytes());
                for (k, v) in entries {
                    let kv = self.emit_expr(k, Some(&key_ty));
                    let vv = self.emit_expr(v, Some(&val_ty));
                    let tmp = self.reg();
                    let _ = writeln!(self.body, "  {tmp} = alloca {}", val_ty.ir_ty());
                    let _ = writeln!(self.body, "  store {} {vv}, ptr {tmp}", val_ty.ir_ty());
                    let _ = writeln!(self.body, "  call void @{pfx}_set_raw(ptr {m}, {k_ir} {kv}, ptr {tmp})");
                }
                m
            }
            Expr::Index { object, index, .. } => {
                let obj_ty = self.infer_lty(object);
                let arr_p = self.emit_expr(object, None);
                let idx_v = self.emit_expr(index, Some(&LTy::Int));
                if let LTy::Array(elem_ty) = obj_ty {
                    let real = self.reg();
                    let data = self.reg();
                    let ep = self.reg();
                    let ev = self.reg();
                    let _ = writeln!(self.body, "  {real} = call i64 @cune_arr_check_index(ptr {arr_p}, i64 {idx_v})");
                    let _ = writeln!(self.body, "  {data} = call ptr @cune_arr_data(ptr {arr_p})");
                    let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {real}", elem_ty.ir_ty());
                    let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}", elem_ty.ir_ty());
                    ev
                } else {
                    "0".into()
                }
            }
            Expr::Slice { object, start, end, .. } => {
                let arr_p = self.emit_expr(object, None);
                let sv = start.as_ref().map(|e| self.emit_expr(e, Some(&LTy::Int))).unwrap_or_else(|| "0".into());
                let ev = if let Some(e) = end {
                    self.emit_expr(e, Some(&LTy::Int))
                } else {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call i64 @cune_arr_len(ptr {arr_p})");
                    r
                };
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_slice(ptr {arr_p}, i64 {sv}, i64 {ev})");
                r
            }
            Expr::New { class_name, args, .. } => {
                if class_name == "Path" {
                    return args
                        .first()
                        .map(|a| self.emit_expr(&a.value, Some(&LTy::Str)))
                        .unwrap_or_else(|| self.emit_str_ptr(""));
                }
                let cls = self.classes.get(class_name).cloned();
                let mut arg_strs = Vec::new();
                let mut fresh_to_release: Vec<(String, LTy)> = Vec::new();
                if let Some(c) = cls {
                    let mut ordered: Vec<Option<&CallArg>> = vec![None; c.header_fields.len()];
                    let mut pos = 0usize;
                    for a in args {
                        if let Some(aname) = &a.name {
                            if let Some(idx) = c.header_fields.iter().position(|f| f.name == *aname) {
                                ordered[idx] = Some(a);
                            }
                        } else {
                            while pos < ordered.len() && ordered[pos].is_some() {
                                pos += 1;
                            }
                            if pos < ordered.len() {
                                ordered[pos] = Some(a);
                                pos += 1;
                            }
                        }
                    }
                    for (i, f) in c.header_fields.iter().enumerate() {
                        let fty = self.lty(&f.ty);
                        let (av, is_fresh_arg) = if let Some(a) = ordered.get(i).and_then(|x| *x) {
                            let mut v = self.emit_expr(&a.value, Some(&fty));
                            // The constructor stores collection arguments into fields (the
                            // field owns them), so a borrowed array/set/map source must be
                            // cloned first or caller and object would double-free.
                            if matches!(&fty, LTy::Array(_) | LTy::Set(_) | LTy::Map(_, _))
                                && matches!(a.value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. })
                            {
                                let cf = match &fty {
                                    LTy::Array(_) => "cune_arr_clone".to_string(),
                                    LTy::Set(e) => format!("{}_clone", Self::set_kind(e.as_ref()).0),
                                    LTy::Map(k, _) => if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" }.to_string(),
                                    _ => unreachable!(),
                                };
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {v})");
                                v = r;
                            }
                            (v, !Self::is_borrowed_class_expr(&a.value))
                        } else if let Some(def) = &f.default {
                            let v = match (&fty, def) {
                                (LTy::Array(elem), Expr::Array(elems, _)) if elems.is_empty() => {
                                    let r = self.reg();
                                    if matches!(elem.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) {
                                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_new_obj()");
                                    } else {
                                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_new(i64 {})", elem.size_bytes());
                                    }
                                    r
                                }
                                (LTy::Set(elem), Expr::Set(elems, _)) if elems.is_empty() => {
                                    let r = self.reg();
                                    let _ = writeln!(self.body, "  {r} = call ptr @{}_new()", Self::set_kind(elem.as_ref()).0);
                                    r
                                }
                                _ => self.emit_const_expr(def, &fty),
                            };
                            (v, false)
                        } else {
                            ("zeroinitializer".into(), false)
                        };
                        if is_fresh_arg
                            && (matches!(&fty, LTy::Class(_) | LTy::Fn { .. })
                                || matches!(&fty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. })))
                        {
                            fresh_to_release.push((av.clone(), fty.clone()));
                        }
                        arg_strs.push(format!("{} {av}", fty.ir_ty()));
                    }
                }
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = call ptr @{class_name}_new({})", arg_strs.join(", "));
                for (val, fty) in fresh_to_release {
                    if matches!(fty, LTy::Class(_) | LTy::Fn { .. }) {
                        let _ = writeln!(self.body, "  call void @cune_release(ptr {val})");
                    } else {
                        self.emit_opt_release_val(&val, &fty);
                    }
                }
                r
            }
            Expr::Field { object, field, .. } => {
                let obj_ty = self.infer_lty(object);
                if let LTy::Class(cn) = obj_ty {
                    let obj_p = self.emit_expr(object, None);
                    if let Some((idx, fty)) = self.class_field_idx.get(&cn).and_then(|m| m.get(field)).cloned() {
                        let fp = self.reg();
                        let fv = self.reg();
                        let _ = writeln!(self.body, "  {fp} = getelementptr inbounds %{cn}, ptr {obj_p}, i32 0, i32 {idx}");
                        let _ = writeln!(self.body, "  {fv} = load {}, ptr {fp}", fty.ir_ty());
                        return fv;
                    }
                }
                if field == "message" {
                    let ev = self.emit_expr(object, None);
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = extractvalue %CuneError {ev}, 0");
                    return r;
                }
                "0".into()
            }
            Expr::Unary { op, expr: inner, .. } => {
                let ty = self.infer_lty(inner);
                let iv = self.emit_expr(inner, None);
                let r = self.reg();
                match op {
                    UnaryOp::Neg => {
                        if ty == LTy::Float {
                            let _ = writeln!(self.body, "  {r} = fneg double {iv}");
                        } else {
                            let _ = writeln!(self.body, "  {r} = sub i64 0, {iv}");
                        }
                    }
                    UnaryOp::Not => {
                        let _ = writeln!(self.body, "  {r} = xor i1 {iv}, true");
                    }
                }
                r
            }
            Expr::Binary { op, lhs, rhs, .. } => {
                if matches!(op, BinOp::In) {
                    let rt = self.infer_lty(rhs);
                    let ety = match &rt {
                        LTy::Set(e) => (**e).clone(),
                        _ => LTy::Str,
                    };
                    let lv = self.emit_expr(lhs, Some(&ety));
                    let rv = self.emit_expr(rhs, None);
                    let (pfx, e_ir) = Self::set_kind(&ety);
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call i1 @{pfx}_contains(ptr {rv}, {e_ir} {lv})");
                    if matches!(&ety, LTy::Class(_)) && !Self::is_borrowed_class_expr(lhs) {
                        let _ = writeln!(self.body, "  call void @cune_release(ptr {lv})");
                    }
                    return r;
                }
                let raw_lt = self.infer_raw_lty(lhs);
                if matches!(raw_lt, LTy::Opt(_)) && matches!(rhs.as_ref(), Expr::Null(_)) {
                    let lv = self.emit_expr(lhs, None);
                    let has = self.reg();
                    let _ = writeln!(self.body, "  {has} = extractvalue {} {lv}, 0", raw_lt.ir_ty());
                    return if matches!(op, BinOp::Eq) {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = xor i1 {has}, true");
                        r
                    } else {
                        has
                    };
                }
                let lt = self.infer_lty(lhs);
                let lv = self.emit_expr(lhs, None);
                let rv = self.emit_expr(rhs, Some(&lt));
                self.emit_bin_val(*op, &lt, &lv, &rv)
            }
            Expr::ChainedCmp { first, ops, .. } => {
                let res_p = self.reg();
                let _ = writeln!(self.body, "  {res_p} = alloca i1");
                let _ = writeln!(self.body, "  store i1 false, ptr {res_p}");
                let end = self.lbl("chain_end");
                let mut prev_ty = self.infer_lty(first);
                let mut prev_v = self.emit_expr(first, None);
                for (op, rhs) in ops {
                    let cur_ty = self.infer_lty(rhs);
                    let cur_v = self.emit_expr(
                        rhs,
                        Some(if matches!(op, BinOp::In) { &cur_ty } else { &prev_ty }),
                    );
                    let ok = if matches!(op, BinOp::In) {
                        let ety = match &cur_ty { LTy::Set(e) => (**e).clone(), _ => LTy::Str };
                        let (pfx, e_ir) = Self::set_kind(&ety);
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @{pfx}_contains(ptr {cur_v}, {e_ir} {prev_v})");
                        // prev_v was emitted earlier as a value; if it's a fresh class expr we can't easily know here.
                        // Chained cmp is rare with class sets; skip extra release heuristic.
                        r
                    } else {
                        self.emit_bin_val(*op, &prev_ty, &prev_v, &cur_v)
                    };
                    let next = self.lbl("chain_next");
                    let _ = writeln!(self.body, "  br i1 {ok}, label %{next}, label %{end}");
                    let _ = writeln!(self.body, "{next}:");
                    prev_ty = cur_ty;
                    prev_v = cur_v;
                }
                let _ = writeln!(self.body, "  store i1 true, ptr {res_p}");
                let _ = writeln!(self.body, "  br label %{end}");
                let _ = writeln!(self.body, "{end}:");
                let out = self.reg();
                let _ = writeln!(self.body, "  {out} = load i1, ptr {res_p}");
                out
            }
            Expr::Or { lhs, rhs, .. } => self.emit_or_expr(lhs, rhs, hint),
            Expr::Try { expr, .. } => self.emit_try_expr(expr),
            Expr::Switch { scrutinee, arms, .. } => {
                let st = self.infer_lty(scrutinee);
                let sv = self.emit_expr(scrutinee, None);
                let res_ty = hint
                    .cloned()
                    .unwrap_or_else(|| arms.first().map(|a| self.infer_lty(&a.body)).unwrap_or(LTy::Void));
                let is_void = res_ty == LTy::Void;
                let res_ptr = if !is_void {
                    let rp = self.reg();
                    let _ = writeln!(self.body, "  {rp} = alloca {}", res_ty.ir_ty());
                    Some(rp)
                } else {
                    None
                };
                let end = self.lbl("sw_end");
                let def_l = self.lbl("sw_def");
                let mut arm_lbls = Vec::new();
                for _ in arms {
                    arm_lbls.push(self.lbl("sw_arm"));
                }
                let mut def_idx = None;
                let _ = writeln!(self.body, "  switch i64 {sv}, label %{def_l} [");
                for (i, arm) in arms.iter().enumerate() {
                    match &arm.pattern {
                        SwitchPattern::Variant(v) => {
                            if let LTy::Enum(en) = &st {
                                if let Some(pos) = self.enums.get(en).and_then(|vs| vs.iter().position(|x| x == v)) {
                                    let _ = writeln!(self.body, "    i64 {pos}, label %{}", arm_lbls[i]);
                                }
                            }
                        }
                        SwitchPattern::Default => def_idx = Some(i),
                    }
                }
                let _ = writeln!(self.body, "  ]");
                for (i, arm) in arms.iter().enumerate() {
                    if Some(i) == def_idx {
                        continue;
                    }
                    let _ = writeln!(self.body, "{}:", arm_lbls[i]);
                    let bv = self.emit_expr(&arm.body, if is_void { None } else { Some(&res_ty) });
                    if let Some(rp) = &res_ptr {
                        let _ = writeln!(self.body, "  store {} {bv}, ptr {rp}", res_ty.ir_ty());
                    }
                    let _ = writeln!(self.body, "  br label %{end}");
                }
                let _ = writeln!(self.body, "{def_l}:");
                if let Some(di) = def_idx {
                    let bv = self.emit_expr(&arms[di].body, if is_void { None } else { Some(&res_ty) });
                    if let Some(rp) = &res_ptr {
                        let _ = writeln!(self.body, "  store {} {bv}, ptr {rp}", res_ty.ir_ty());
                    }
                }
                let _ = writeln!(self.body, "  br label %{end}");
                let _ = writeln!(self.body, "{end}:");
                if let Some(rp) = res_ptr {
                    let out = self.reg();
                    let _ = writeln!(self.body, "  {out} = load {}, ptr {rp}", res_ty.ir_ty());
                    out
                } else {
                    "0".into()
                }
            }
            Expr::Call { callee, type_args, args, .. } => self.emit_call(callee, type_args, args, hint),
            _ => "0".into(),
        }
    }

    fn emit_or_expr(&mut self, lhs: &Expr, rhs: &OrRhs, _hint: Option<&LTy>) -> String {
        let raw_ty = self.infer_raw_lty(lhs);
        let is_unit_res = matches!(raw_ty, LTy::UnitRes);
        let is_opt = matches!(raw_ty, LTy::Opt(_));
        let inner_ty = match &raw_ty {
            LTy::Opt(i) | LTy::Res(i) => (**i).clone(),
            other => other.clone(),
        };
        let lv = self.emit_expr(lhs, None);
        let ok = self.reg();
        let _ = writeln!(self.body, "  {ok} = extractvalue {} {lv}, 0", raw_ty.ir_ty());
        let val_ptr = if !is_unit_res {
            let vp = self.reg();
            let iv = self.reg();
            let _ = writeln!(self.body, "  {vp} = alloca {}", inner_ty.ir_ty());
            let _ = writeln!(self.body, "  {iv} = extractvalue {} {lv}, 1", raw_ty.ir_ty());
            let _ = writeln!(self.body, "  store {} {iv}, ptr {vp}", inner_ty.ir_ty());
            Some(vp)
        } else {
            None
        };

        let succ_l = self.lbl("or_succ");
        let fail_l = self.lbl("or_fail");
        let ok_l = self.lbl("or_ok");
        let _ = writeln!(self.body, "  br i1 {ok}, label %{succ_l}, label %{fail_l}");
        let _ = writeln!(self.body, "{succ_l}:");
        if let Some(vp) = &val_ptr {
            if Self::is_borrowed_class_expr(lhs) {
                let iv_s = self.reg();
                let _ = writeln!(self.body, "  {iv_s} = load {}, ptr {vp}", inner_ty.ir_ty());
                self.emit_retain_owned_val(&iv_s, &inner_ty);
            }
        }
        let _ = writeln!(self.body, "  br label %{ok_l}");
        let _ = writeln!(self.body, "{fail_l}:");
        self.terminated = false;
        match rhs {
            OrRhs::Value(v) => {
                let actual = self.infer_lty(v);
                let dv_raw = self.emit_expr(v, Some(&inner_ty));
                let dv = self.coerce_val_to_lty(dv_raw, &actual, &inner_ty);
                if let Some(vp) = &val_ptr {
                    let _ = writeln!(self.body, "  store {} {dv}, ptr {vp}", inner_ty.ir_ty());
                    if Self::is_borrowed_class_expr(v) {
                        self.emit_retain_owned_val(&dv, &inner_ty);
                    }
                }
                let _ = writeln!(self.body, "  br label %{ok_l}");
            }
            OrRhs::Return(opt) => self.emit_return(opt.as_deref()),
            OrRhs::Fail(e) => {
                let msg = if is_opt {
                    self.emit_expr(e, Some(&LTy::Str))
                } else if is_unit_res {
                    let m = self.reg();
                    let _ = writeln!(self.body, "  {m} = extractvalue %CuneUnitRes {lv}, 1");
                    m
                } else {
                    let err_s = self.reg();
                    let m = self.reg();
                    let _ = writeln!(self.body, "  {err_s} = extractvalue {} {lv}, 2", raw_ty.ir_ty());
                    let _ = writeln!(self.body, "  {m} = extractvalue %CuneError {err_s}, 0");
                    m
                };
                self.emit_fail_msg(&msg);
            }
            OrRhs::Break => {
                if let Some((brk, _, depth)) = self.loop_stack.last().cloned() {
                    self.emit_scope_releases_down_to(depth);
                    let _ = writeln!(self.body, "  br label %{brk}");
                } else {
                    // Defensive: sema rejects this, but the IR block must still be terminated.
                    let _ = writeln!(self.body, "  unreachable");
                }
                self.terminated = true;
            }
            OrRhs::Continue => {
                if let Some((_, cont, depth)) = self.loop_stack.last().cloned() {
                    self.emit_scope_releases_down_to(depth);
                    let _ = writeln!(self.body, "  br label %{cont}");
                } else {
                    let _ = writeln!(self.body, "  unreachable");
                }
                self.terminated = true;
            }
            OrRhs::Block(stmts) => {
                self.push_env();
                for s in stmts {
                    if self.terminated {
                        break;
                    }
                    self.emit_stmt(s);
                }
                if !self.terminated {
                    self.emit_top_scope_releases();
                    let _ = writeln!(self.body, "  br label %{ok_l}");
                }
                self.pop_env();
            }
            OrRhs::ErrBlock { err_name, body } => {
                self.push_env();
                let ep = self.reg();
                let _ = writeln!(self.body, "  {ep} = alloca %CuneError");
                if is_unit_res {
                    let m = self.reg();
                    let e1 = self.reg();
                    let _ = writeln!(self.body, "  {m} = extractvalue %CuneUnitRes {lv}, 1");
                    let _ = writeln!(self.body, "  {e1} = insertvalue %CuneError zeroinitializer, ptr {m}, 0");
                    let _ = writeln!(self.body, "  store %CuneError {e1}, ptr {ep}");
                } else {
                    let e1 = self.reg();
                    let _ = writeln!(self.body, "  {e1} = extractvalue {} {lv}, 2", raw_ty.ir_ty());
                    let _ = writeln!(self.body, "  store %CuneError {e1}, ptr {ep}");
                }
                self.bind_slot(err_name.clone(), ep, LTy::Error);
                for s in body {
                    if self.terminated {
                        break;
                    }
                    self.emit_stmt(s);
                }
                if !self.terminated {
                    self.emit_top_scope_releases();
                    let _ = writeln!(self.body, "  br label %{ok_l}");
                }
                self.pop_env();
            }
        }
        let _ = writeln!(self.body, "{ok_l}:");
        self.terminated = false;
        if let Some(vp) = val_ptr {
            let out = self.reg();
            let _ = writeln!(self.body, "  {out} = load {}, ptr {vp}", inner_ty.ir_ty());
            out
        } else {
            "0".into()
        }
    }

    fn infer_lambda_body_ret(
        &self,
        params: &[LambdaParam],
        param_tys: &[LTy],
        body: &[Stmt],
        is_expr: bool,
    ) -> LTy {
        for (p, t) in params.iter().zip(param_tys.iter()) {
            self.extra_types.borrow_mut().push((p.name.clone(), t.clone()));
        }
        let r = if is_expr {
            if let Some(Stmt::Expr(e, _)) = body.last() {
                self.infer_lty(e)
            } else {
                LTy::Void
            }
        } else if let Some(e) = Self::find_first_return_expr(body) {
            self.infer_lty(e)
        } else {
            LTy::Void
        };
        for _ in params {
            self.extra_types.borrow_mut().pop();
        }
        r
    }

    fn lty_to_type_expr(ty: &LTy) -> TypeExpr {
        match ty {
            LTy::Int => TypeExpr::Named("int".into(), vec![]),
            LTy::Float => TypeExpr::Named("float".into(), vec![]),
            LTy::Bool => TypeExpr::Named("bool".into(), vec![]),
            LTy::Str => TypeExpr::Named("str".into(), vec![]),
            LTy::Path => TypeExpr::Named("Path".into(), vec![]),
            LTy::File => TypeExpr::Named("File".into(), vec![]),
            LTy::Error => TypeExpr::Named("Error".into(), vec![]),
            LTy::Enum(n) => TypeExpr::Named(n.clone(), vec![]),
            LTy::Class(n) => TypeExpr::Named(n.clone(), vec![]),
            LTy::Trait(n) => TypeExpr::Named(n.clone(), vec![]),
            LTy::Array(i) => TypeExpr::Array(Box::new(Self::lty_to_type_expr(i))),
            LTy::Set(i) => TypeExpr::Set(Box::new(Self::lty_to_type_expr(i))),
            LTy::Map(k, v) => TypeExpr::Named(
                "Map".into(),
                vec![Self::lty_to_type_expr(k), Self::lty_to_type_expr(v)],
            ),
            LTy::Chan(i) => TypeExpr::Named("Channel".into(), vec![Self::lty_to_type_expr(i)]),
            LTy::Opt(i) => TypeExpr::Optional(Box::new(Self::lty_to_type_expr(i))),
            LTy::Fn { params, ret } => TypeExpr::Fn {
                params: params.iter().map(Self::lty_to_type_expr).collect(),
                ret: if **ret == LTy::Void {
                    None
                } else {
                    Some(Box::new(Self::lty_to_type_expr(ret)))
                },
            },
            _ => TypeExpr::Named("int".into(), vec![]),
        }
    }

    fn emit_capture_acquire(&mut self, out: &mut String, val: &str, ty: &LTy) -> String {
        match ty {
            LTy::Array(_) => {
                let r = self.reg();
                let _ = writeln!(out, "  {r} = call ptr @cune_arr_clone(ptr {val})");
                r
            }
            LTy::Set(e) => {
                let pfx = Self::set_kind(e.as_ref()).0;
                let r = self.reg();
                let _ = writeln!(out, "  {r} = call ptr @{pfx}_clone(ptr {val})");
                r
            }
            LTy::Map(k, _) => {
                let cf = if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" };
                let r = self.reg();
                let _ = writeln!(out, "  {r} = call ptr @{cf}(ptr {val})");
                r
            }
            LTy::Chan(_) => {
                let r = self.reg();
                let _ = writeln!(out, "  {r} = call ptr @cune_chan_clone(ptr {val})");
                r
            }
            LTy::Class(_) | LTy::Fn { .. } => {
                let _ = writeln!(out, "  call void @cune_retain(ptr {val})");
                val.to_string()
            }
            LTy::Trait(_) => {
                let p = self.reg();
                let _ = writeln!(out, "  {p} = extractvalue %CuneTrait {val}, 0");
                let _ = writeln!(out, "  call void @cune_retain(ptr {p})");
                val.to_string()
            }
            LTy::Opt(inner)
                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) =>
            {
                let has = self.reg();
                let payload = self.reg();
                let _ = writeln!(out, "  {has} = extractvalue {} {val}, 0", ty.ir_ty());
                let _ = writeln!(out, "  {payload} = extractvalue {} {val}, 1", ty.ir_ty());
                let obj = if matches!(inner.as_ref(), LTy::Trait(_)) {
                    let p = self.reg();
                    let _ = writeln!(out, "  {p} = extractvalue %CuneTrait {payload}, 0");
                    p
                } else {
                    payload
                };
                let tl = self.lbl("capr_y");
                let nl = self.lbl("capr_n");
                let _ = writeln!(out, "  br i1 {has}, label %{tl}, label %{nl}");
                let _ = writeln!(out, "{tl}:");
                let _ = writeln!(out, "  call void @cune_retain(ptr {obj})");
                let _ = writeln!(out, "  br label %{nl}");
                let _ = writeln!(out, "{nl}:");
                val.to_string()
            }
            _ => val.to_string(),
        }
    }

    /// Release a captured value when the closure object is dropped.
    fn emit_capture_release(&mut self, out: &mut String, val: &str, ty: &LTy) {
        match ty {
            LTy::Class(_) | LTy::Fn { .. } => {
                let _ = writeln!(out, "  call void @cune_release(ptr {val})");
            }
            LTy::Trait(_) => {
                let p = self.reg();
                let _ = writeln!(out, "  {p} = extractvalue %CuneTrait {val}, 0");
                let _ = writeln!(out, "  call void @cune_release(ptr {p})");
            }
            LTy::Array(_) => {
                let _ = writeln!(out, "  call void @cune_arr_free(ptr {val})");
            }
            LTy::Set(e) => {
                let pfx = Self::set_kind(e.as_ref()).0;
                let _ = writeln!(out, "  call void @{pfx}_free(ptr {val})");
            }
            LTy::Map(k, _) => {
                let ff = if **k == LTy::Int { "cune_imap_free" } else { "cune_map_free" };
                let _ = writeln!(out, "  call void @{ff}(ptr {val})");
            }
            LTy::Chan(_) => {
                let _ = writeln!(out, "  call void @cune_chan_release(ptr {val})");
            }
            LTy::Opt(inner)
                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) =>
            {
                let has = self.reg();
                let payload = self.reg();
                let _ = writeln!(out, "  {has} = extractvalue {} {val}, 0", ty.ir_ty());
                let _ = writeln!(out, "  {payload} = extractvalue {} {val}, 1", ty.ir_ty());
                let obj = if matches!(inner.as_ref(), LTy::Trait(_)) {
                    let p = self.reg();
                    let _ = writeln!(out, "  {p} = extractvalue %CuneTrait {payload}, 0");
                    p
                } else {
                    payload
                };
                let tl = self.lbl("capd_y");
                let nl = self.lbl("capd_n");
                let _ = writeln!(out, "  br i1 {has}, label %{tl}, label %{nl}");
                let _ = writeln!(out, "{tl}:");
                let _ = writeln!(out, "  call void @cune_release(ptr {obj})");
                let _ = writeln!(out, "  br label %{nl}");
                let _ = writeln!(out, "{nl}:");
            }
            _ => {}
        }
    }

    fn emit_closure_expr(
        &mut self,
        params: &[LambdaParam],
        ret: Option<&TypeExpr>,
        body: &[Stmt],
        is_expr: bool,
    ) -> String {
        let mut free = crate::ast::lambda_free_vars(params, body);
        if self.current_class.is_some()
            && self.lookup_slot("self").is_some()
            && !free.iter().any(|n| n == "self")
        {
            free.insert(0, "self".to_string());
        }
        let mut captures: Vec<(String, LocalSlot)> = Vec::new();
        for name in free {
            if let Some(slot) = self.lookup_slot(&name) {
                if !captures.iter().any(|(n, _)| n == &name) {
                    captures.push((name, slot));
                }
            }
        }
        let param_tys: Vec<LTy> = params
            .iter()
            .map(|p| p.ty.as_ref().map(|t| self.lty(t)).unwrap_or(LTy::Int))
            .collect();
        let ret_ty = if let Some(r) = ret {
            self.lty(r)
        } else {
            self.infer_lambda_body_ret(params, &param_tys, body, is_expr)
        };

        self.closure_counter += 1;
        let id = self.closure_counter;
        let struct_name = format!("%__closure_{id}");
        let result_name = format!("@__closure_{id}");
        let desc_name = format!("@__closure_{id}_DESC");

        // Struct layout: header (8) + fn ptr (8) + captures (8-byte aligned each).
        let mut ftypes = vec!["%CuneObjHeader".to_string(), "ptr".to_string()];
        let mut byte_off = 16usize;
        for (_, slot) in &captures {
            let falign = match slot.ty {
                LTy::Bool => 1,
                _ => 8,
            };
            byte_off = (byte_off + falign - 1) & !(falign - 1);
            byte_off += slot.ty.size_bytes();
            ftypes.push(slot.ty.ir_ty().to_string());
        }
        let size = ((byte_off + 7) & !7).max(8);
        let _ = writeln!(
            self.globals,
            "%__closure_{id} = type {{ {} }}",
            ftypes.join(", ")
        );

        let mut hooks = String::new();
        // visit
        let _ = writeln!(hooks, "define void @__closure_{id}_visit(ptr %obj, ptr %cb, ptr %ctx) {{");
        let _ = writeln!(hooks, "entry:");
        for (ci, (_, slot)) in captures.iter().enumerate() {
            let fidx = ci + 2;
            match &slot.ty {
                LTy::Class(_) | LTy::Fn { .. } => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let nn = self.reg();
                    let tl = self.lbl("cvis_y");
                    let nl = self.lbl("cvis_n");
                    let _ = writeln!(hooks, "  {fp} = getelementptr inbounds {struct_name}, ptr %obj, i32 0, i32 {fidx}");
                    let _ = writeln!(hooks, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(hooks, "  {nn} = icmp ne ptr {ch}, null");
                    let _ = writeln!(hooks, "  br i1 {nn}, label %{tl}, label %{nl}");
                    let _ = writeln!(hooks, "{tl}:");
                    let _ = writeln!(hooks, "  call void %cb(ptr {ch}, ptr %ctx)");
                    let _ = writeln!(hooks, "  br label %{nl}");
                    let _ = writeln!(hooks, "{nl}:");
                }
                LTy::Opt(inner)
                    if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) =>
                {
                    let fp = self.reg();
                    let optv = self.reg();
                    let has = self.reg();
                    let ch = self.reg();
                    let nn = self.reg();
                    let ok = self.reg();
                    let tl = self.lbl("cviso_y");
                    let nl = self.lbl("cviso_n");
                    let _ = writeln!(hooks, "  {fp} = getelementptr inbounds {struct_name}, ptr %obj, i32 0, i32 {fidx}");
                    let _ = writeln!(hooks, "  {optv} = load {}, ptr {fp}", slot.ty.ir_ty());
                    let _ = writeln!(hooks, "  {has} = extractvalue {} {optv}, 0", slot.ty.ir_ty());
                    if matches!(inner.as_ref(), LTy::Trait(_)) {
                        let p = self.reg();
                        let _ = writeln!(hooks, "  {p} = extractvalue %CuneTrait {optv}, 1");
                        let _ = writeln!(hooks, "  {ch} = extractvalue %CuneTrait {p}, 0");
                    } else {
                        let _ = writeln!(hooks, "  {ch} = extractvalue {} {optv}, 1", slot.ty.ir_ty());
                    }
                    let _ = writeln!(hooks, "  {nn} = icmp ne ptr {ch}, null");
                    let _ = writeln!(hooks, "  {ok} = and i1 {has}, {nn}");
                    let _ = writeln!(hooks, "  br i1 {ok}, label %{tl}, label %{nl}");
                    let _ = writeln!(hooks, "{tl}:");
                    let _ = writeln!(hooks, "  call void %cb(ptr {ch}, ptr %ctx)");
                    let _ = writeln!(hooks, "  br label %{nl}");
                    let _ = writeln!(hooks, "{nl}:");
                }
                LTy::Array(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. }) => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(hooks, "  {fp} = getelementptr inbounds {struct_name}, ptr %obj, i32 0, i32 {fidx}");
                    let _ = writeln!(hooks, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(hooks, "  call void @cune_arr_visit(ptr {ch}, ptr %cb, ptr %ctx)");
                }
                _ => {}
            }
        }
        let _ = writeln!(hooks, "  ret void");
        let _ = writeln!(hooks, "}}\n");

        // drop
        let _ = writeln!(hooks, "define void @__closure_{id}_drop(ptr %obj) {{");
        let _ = writeln!(hooks, "entry:");
        for (ci, (_, slot)) in captures.iter().enumerate() {
            let fidx = ci + 2;
            let fp = self.reg();
            let cv = self.reg();
            let _ = writeln!(hooks, "  {fp} = getelementptr inbounds {struct_name}, ptr %obj, i32 0, i32 {fidx}");
            let _ = writeln!(hooks, "  {cv} = load {}, ptr {fp}", slot.ty.ir_ty());
            let mut piece = String::new();
            self.emit_capture_release(&mut piece, &cv, &slot.ty);
            hooks.push_str(&piece);
        }
        let _ = writeln!(hooks, "  ret void");
        let _ = writeln!(hooks, "}}\n");

        let name_ptr = self.emit_str_ptr(&format!("__closure_{id}"));
        let _ = writeln!(
            hooks,
            "{desc_name} = constant %CuneTypeDesc {{ ptr {name_ptr}, ptr @__closure_{id}_visit, ptr @__closure_{id}_drop, i1 false, i64 {size} }}"
        );

        // Save enclosing codegen state, emit the closure function separately.
        let outer_body = std::mem::take(&mut self.body);
        let saved_env = std::mem::take(&mut self.env);
        let saved_loops = std::mem::take(&mut self.loop_stack);
        let saved_guards = std::mem::take(&mut self.active_iter_guards);
        let saved_lambda_ret = std::mem::take(&mut self.lambda_ret_stack);
        let saved_ret = self.current_fn_ret.clone();
        let saved_is_main = self.is_main;
        let saved_terminated = self.terminated;
        let saved_extra = std::mem::take(&mut *self.extra_types.borrow_mut());
        let saved_defers = std::mem::take(&mut self.fn_defers);
        let saved_defer_total = self.fn_defer_total;
        let saved_defer_cursor = self.fn_defer_cursor;

        self.current_fn_ret = if ret_ty == LTy::Void {
            RetType::Unit
        } else {
            RetType::Value(Self::lty_to_type_expr(&ret_ty))
        };
        self.is_main = false;
        self.terminated = false;
        self.env.clear();
        self.loop_stack.clear();
        self.active_iter_guards.clear();
        self.lambda_ret_stack.clear();

        let mut sig_params = vec!["ptr %env".to_string()];
        for (p, pt) in params.iter().zip(param_tys.iter()) {
            sig_params.push(format!("{} %param_{}", pt.ir_ty(), p.name));
        }
        let _ = writeln!(
            self.body,
            "define {} @__closure_{id}({}) {{",
            ret_ty.ir_ty(),
            sig_params.join(", ")
        );
        let _ = writeln!(self.body, "entry:");

        // Scope 0: captures (borrowed from `%env`) + lambda params.
        self.push_env();
        for (ci, (cname, slot)) in captures.iter().enumerate() {
            let fp = self.reg();
            let _ = writeln!(
                self.body,
                "  {fp} = getelementptr inbounds {struct_name}, ptr %env, i32 0, i32 {}",
                ci + 2
            );
            self.bind_slot(cname.clone(), fp, slot.ty.clone());
        }
        for (p, pt) in params.iter().zip(param_tys.iter()) {
            let ap = self.reg();
            let _ = writeln!(self.body, "  {ap} = alloca {}", pt.ir_ty());
            let _ = writeln!(self.body, "  store {} %param_{}, ptr {ap}", pt.ir_ty(), p.name);
            self.bind_slot(p.name.clone(), ap, pt.clone());
        }

        // Lambda-local defers.
        let mut defer_exprs = Vec::new();
        Self::collect_defers(body, &mut defer_exprs);
        self.fn_defers.clear();
        self.fn_defer_total = defer_exprs.len();
        self.fn_defer_cursor = 0;
        for _ in &defer_exprs {
            let fp = self.reg();
            let _ = writeln!(self.body, "  {fp} = alloca i1");
            let _ = writeln!(self.body, "  store i1 false, ptr {fp}");
            self.fn_defers.push((fp, Expr::Int(0, crate::lexer::Span { line: 0, col: 0 })));
        }

        self.push_env(); // scope 1: lambda locals
        for (i, s) in body.iter().enumerate() {
            if self.terminated {
                break;
            }
            if is_expr && i + 1 == body.len() {
                if let Stmt::Expr(e, _) = s {
                    if ret_ty == LTy::Void {
                        self.emit_expr(e, None);
                    } else {
                        self.emit_return(Some(e));
                    }
                    continue;
                }
            }
            self.emit_stmt(s);
        }
        if !self.terminated {
            self.emit_run_defers();
            self.emit_all_local_releases();
            if ret_ty == LTy::Void {
                let _ = writeln!(self.body, "  ret void");
            } else {
                let _ = writeln!(self.body, "  ret {} zeroinitializer", ret_ty.ir_ty());
            }
        }
        self.pop_env();
        self.pop_env();
        let _ = writeln!(self.body, "}}\n");

        let fn_text = std::mem::take(&mut self.body);

        // Restore enclosing state.
        self.body = outer_body;
        self.env = saved_env;
        self.loop_stack = saved_loops;
        self.active_iter_guards = saved_guards;
        self.lambda_ret_stack = saved_lambda_ret;
        self.current_fn_ret = saved_ret;
        self.is_main = saved_is_main;
        self.terminated = saved_terminated;
        *self.extra_types.borrow_mut() = saved_extra;
        self.fn_defers = saved_defers;
        self.fn_defer_total = saved_defer_total;
        self.fn_defer_cursor = saved_defer_cursor;

        self.defs.push_str(&fn_text);
        self.defs.push_str(&hooks);

        // Allocate the closure object in the enclosing function and capture values.
        let obj = self.reg();
        let _ = writeln!(
            self.body,
            "  {obj} = call ptr @cune_alloc_obj(i64 {size}, ptr {desc_name})"
        );
        let fnptr_slot = self.reg();
        let _ = writeln!(
            self.body,
            "  {fnptr_slot} = getelementptr inbounds {struct_name}, ptr {obj}, i32 0, i32 1"
        );
        let _ = writeln!(self.body, "  store ptr {result_name}, ptr {fnptr_slot}");
        for (ci, (_, slot)) in captures.iter().enumerate() {
            let raw = self.load_slot(slot);
            let mut piece = String::new();
            let val = self.emit_capture_acquire(&mut piece, &raw, &slot.ty);
            self.body.push_str(&piece);
            let fp = self.reg();
            let _ = writeln!(
                self.body,
                "  {fp} = getelementptr inbounds {struct_name}, ptr {obj}, i32 0, i32 {}",
                ci + 2
            );
            let _ = writeln!(self.body, "  store {} {val}, ptr {fp}", slot.ty.ir_ty());
        }
        obj
    }

    /// `expr?`: unwrap a fallible/optional value; on failure return early from the
    /// enclosing function (propagating the error message or `null`).
    fn emit_try_expr(&mut self, e: &Expr) -> String {
        let raw_ty = self.infer_raw_lty(e);
        let is_opt = matches!(raw_ty, LTy::Opt(_));
        let is_unit_res = matches!(raw_ty, LTy::UnitRes);
        let inner_ty = match &raw_ty {
            LTy::Opt(i) | LTy::Res(i) => (**i).clone(),
            other => other.clone(),
        };
        let lv = self.emit_expr(e, None);
        let ok = self.reg();
        let _ = writeln!(self.body, "  {ok} = extractvalue {} {lv}, 0", raw_ty.ir_ty());
        let val_ptr = if !is_unit_res {
            let vp = self.reg();
            let iv = self.reg();
            let _ = writeln!(self.body, "  {vp} = alloca {}", inner_ty.ir_ty());
            let _ = writeln!(self.body, "  {iv} = extractvalue {} {lv}, 1", raw_ty.ir_ty());
            let _ = writeln!(self.body, "  store {} {iv}, ptr {vp}", inner_ty.ir_ty());
            Some(vp)
        } else {
            None
        };

        let succ_l = self.lbl("try_succ");
        let fail_l = self.lbl("try_fail");
        let ok_l = self.lbl("try_ok");
        let _ = writeln!(self.body, "  br i1 {ok}, label %{succ_l}, label %{fail_l}");
        let _ = writeln!(self.body, "{succ_l}:");
        if let Some(vp) = &val_ptr {
            if Self::is_borrowed_class_expr(e) {
                let iv_s = self.reg();
                let _ = writeln!(self.body, "  {iv_s} = load {}, ptr {vp}", inner_ty.ir_ty());
                self.emit_retain_owned_val(&iv_s, &inner_ty);
            }
        }
        let _ = writeln!(self.body, "  br label %{ok_l}");
        let _ = writeln!(self.body, "{fail_l}:");
        self.terminated = false;
        if is_opt {
            self.emit_return(Some(&Expr::Null(e.span())));
        } else if is_unit_res {
            let m = self.reg();
            let _ = writeln!(self.body, "  {m} = extractvalue %CuneUnitRes {lv}, 1");
            self.emit_fail_msg(&m);
        } else {
            let err_s = self.reg();
            let m = self.reg();
            let _ = writeln!(self.body, "  {err_s} = extractvalue {} {lv}, 2", raw_ty.ir_ty());
            let _ = writeln!(self.body, "  {m} = extractvalue %CuneError {err_s}, 0");
            self.emit_fail_msg(&m);
        }
        if !self.terminated {
            let _ = writeln!(self.body, "  unreachable");
            self.terminated = true;
        }
        let _ = writeln!(self.body, "{ok_l}:");
        self.terminated = false;
        if let Some(vp) = val_ptr {
            let out = self.reg();
            let _ = writeln!(self.body, "  {out} = load {}, ptr {vp}", inner_ty.ir_ty());
            out
        } else {
            "0".into()
        }
    }

    fn emit_arr_hof_closure(
        &mut self,
        object: &Expr,
        obj_v: &str,
        elem_ty: &LTy,
        field: &str,
        closure_expr: &Expr,
        params: &[LTy],
        ret_ty: &LTy,
    ) -> String {
        let cv = self.emit_expr(closure_expr, None);
        let temp_closure = !Self::is_borrowed_class_expr(closure_expr);
        let fnp_slot = self.reg();
        let fnp = self.reg();
        let _ = writeln!(
            self.body,
            "  {fnp_slot} = getelementptr inbounds %CuneClosure, ptr {cv}, i32 0, i32 1"
        );
        let _ = writeln!(self.body, "  {fnp} = load ptr, ptr {fnp_slot}");

        let out_elem = match field {
            "filter" => elem_ty.clone(),
            "map" => ret_ty.clone(),
            _ => LTy::Void,
        };
        let is_fresh = Self::is_fresh_arr_expr(object);
        let guard_arr = if is_fresh {
            obj_v.to_string()
        } else {
            let c = self.reg();
            let _ = writeln!(self.body, "  {c} = call ptr @cune_arr_clone(ptr {obj_v})");
            c
        };
        let _ = writeln!(self.body, "  call void @cune_arr_iter_enter(ptr {guard_arr})");
        self.active_iter_guards.push((
            guard_arr.clone(),
            "cune_arr_iter_exit",
            "",
            guard_arr.clone(),
        ));
        let out_arr = if field == "filter" || field == "map" {
            let oa = self.reg();
            if matches!(&out_elem, LTy::Class(_) | LTy::Fn { .. }) {
                let _ = writeln!(self.body, "  {oa} = call ptr @cune_arr_new_obj()");
            } else {
                let _ = writeln!(self.body, "  {oa} = call ptr @cune_arr_new(i64 {})", out_elem.size_bytes());
            }
            Some(oa)
        } else {
            None
        };

        let len = self.reg();
        let _ = writeln!(self.body, "  {len} = call i64 @cune_arr_len(ptr {guard_arr})");
        let iptr = self.reg();
        let _ = writeln!(self.body, "  {iptr} = alloca i64");
        let _ = writeln!(self.body, "  store i64 0, ptr {iptr}");
        let hdr = self.lbl("chof_cond");
        let bd = self.lbl("chof_body");
        let step = self.lbl("chof_step");
        let end_l = self.lbl("chof_end");
        let _ = writeln!(self.body, "  br label %{hdr}");
        let _ = writeln!(self.body, "{hdr}:");
        let cur = self.reg();
        let cmp = self.reg();
        let _ = writeln!(self.body, "  {cur} = load i64, ptr {iptr}");
        let _ = writeln!(self.body, "  {cmp} = icmp slt i64 {cur}, {len}");
        let _ = writeln!(self.body, "  br i1 {cmp}, label %{bd}, label %{end_l}");
        let _ = writeln!(self.body, "{bd}:");
        self.terminated = false;
        let data = self.reg();
        let ep = self.reg();
        let ev = self.reg();
        let _ = writeln!(self.body, "  {data} = call ptr @cune_arr_data(ptr {guard_arr})");
        let _ = writeln!(
            self.body,
            "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {cur}",
            elem_ty.ir_ty()
        );
        let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}", elem_ty.ir_ty());

        let pt = params.first().cloned().unwrap_or_else(|| elem_ty.clone());
        let av = self.coerce_val_to_lty(ev.clone(), elem_ty, &pt);
        let call_args = format!("ptr {cv}, {} {av}", pt.ir_ty());
        let call_res = if *ret_ty == LTy::Void {
            let _ = writeln!(self.body, "  call void {fnp}({call_args})");
            None
        } else {
            let r = self.reg();
            let _ = writeln!(self.body, "  {r} = call {} {fnp}({call_args})", ret_ty.ir_ty());
            Some(r)
        };
        match field {
            "filter" => {
                if let (Some(oa), Some(pred)) = (&out_arr, &call_res) {
                    let keep_l = self.lbl("chof_keep");
                    let _ = writeln!(self.body, "  br i1 {pred}, label %{keep_l}, label %{step}");
                    let _ = writeln!(self.body, "{keep_l}:");
                    if matches!(elem_ty, LTy::Class(_) | LTy::Fn { .. }) {
                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {ev})");
                    }
                    let tmp = self.reg();
                    let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                    let _ = writeln!(self.body, "  store {} {ev}, ptr {tmp}", elem_ty.ir_ty());
                    let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {oa}, ptr {tmp})");
                    let _ = writeln!(self.body, "  br label %{step}");
                } else {
                    let _ = writeln!(self.body, "  br label %{step}");
                }
            }
            "map" => {
                if let (Some(oa), Some(r)) = (&out_arr, &call_res) {
                    let tmp = self.reg();
                    let _ = writeln!(self.body, "  {tmp} = alloca {}", ret_ty.ir_ty());
                    let _ = writeln!(self.body, "  store {} {r}, ptr {tmp}", ret_ty.ir_ty());
                    let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {oa}, ptr {tmp})");
                }
                let _ = writeln!(self.body, "  br label %{step}");
            }
            _ => {
                if let Some(r) = &call_res {
                    match ret_ty {
                        LTy::Class(_) | LTy::Fn { .. } => {
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {r})");
                        }
                        LTy::Opt(_) => self.emit_opt_release_val(r, ret_ty),
                        _ => {}
                    }
                }
                let _ = writeln!(self.body, "  br label %{step}");
            }
        }
        let _ = writeln!(self.body, "{step}:");
        let cur2 = self.reg();
        let nxt = self.reg();
        let _ = writeln!(self.body, "  {cur2} = load i64, ptr {iptr}");
        let _ = writeln!(self.body, "  {nxt} = add i64 {cur2}, 1");
        let _ = writeln!(self.body, "  store i64 {nxt}, ptr {iptr}");
        let _ = writeln!(self.body, "  br label %{hdr}");
        let _ = writeln!(self.body, "{end_l}:");
        self.active_iter_guards.pop();
        let _ = writeln!(self.body, "  call void @cune_arr_iter_exit(ptr {guard_arr})");
        let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {guard_arr})");
        if temp_closure {
            let _ = writeln!(self.body, "  call void @cune_release(ptr {cv})");
        }
        self.terminated = false;
        out_arr.unwrap_or_else(|| "0".into())
    }

    fn emit_closure_call(
        &mut self,
        callee: &Expr,
        params: &[LTy],
        ret: &LTy,
        args: &[CallArg],
    ) -> String {
        let cv = self.emit_expr(callee, None);
        let temp_closure = !Self::is_borrowed_class_expr(callee);
        let mut ac = vec![format!("ptr {cv}")];
        let mut temp_args: Vec<(String, LTy)> = Vec::new();
        for (i, pt) in params.iter().enumerate() {
            let av = if let Some(a) = args.get(i) {
                let actual = self.infer_lty(&a.value);
                let raw = self.emit_expr(&a.value, Some(pt));
                let coerced = self.coerce_val_to_lty(raw, &actual, pt);
                let needs_release = !matches!(&a.value, Expr::Null(_))
                    && !Self::is_borrowed_class_expr(&a.value)
                    && match pt {
                        LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. } => true,
                        LTy::Opt(inner) => {
                            matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. })
                        }
                        _ => false,
                    };
                if needs_release {
                    temp_args.push((coerced.clone(), pt.clone()));
                }
                coerced
            } else {
                "zeroinitializer".into()
            };
            ac.push(format!("{} {av}", pt.ir_ty()));
        }
        let fnp_slot = self.reg();
        let fnp = self.reg();
        let _ = writeln!(
            self.body,
            "  {fnp_slot} = getelementptr inbounds %CuneClosure, ptr {cv}, i32 0, i32 1"
        );
        let _ = writeln!(self.body, "  {fnp} = load ptr, ptr {fnp_slot}");
        let out = if *ret == LTy::Void {
            let _ = writeln!(self.body, "  call void {fnp}({})", ac.join(", "));
            "0".into()
        } else {
            let r = self.reg();
            let _ = writeln!(self.body, "  {r} = call {} {fnp}({})", ret.ir_ty(), ac.join(", "));
            r
        };
        for (tv, tty) in temp_args {
            match &tty {
                LTy::Class(_) | LTy::Fn { .. } => {
                    let _ = writeln!(self.body, "  call void @cune_release(ptr {tv})");
                }
                LTy::Trait(_) => {
                    let op = self.reg();
                    let _ = writeln!(self.body, "  {op} = extractvalue %CuneTrait {tv}, 0");
                    let _ = writeln!(self.body, "  call void @cune_release(ptr {op})");
                }
                LTy::Opt(_) => self.emit_opt_release_val(&tv, &tty),
                _ => {}
            }
        }
        if temp_closure {
            let _ = writeln!(self.body, "  call void @cune_release(ptr {cv})");
        }
        out
    }

    fn emit_call(
        &mut self,
        callee: &Expr,
        type_args: &[TypeExpr],
        args: &[CallArg],
        hint: Option<&LTy>,
    ) -> String {
        if let Expr::Ident(name, _) = callee {
            if let Some(slot) = self.lookup_slot(name) {
                if let LTy::Fn { params, ret } = slot.ty.clone() {
                    return self.emit_closure_call(callee, &params, &ret, args);
                }
            }
        }
        if let LTy::Fn { params, ret } = self.infer_raw_lty(callee) {
            return self.emit_closure_call(callee, &params, &ret, args);
        }
        if let Expr::Ident(name, _) = callee {
            if name == "print" && args.len() == 1 {
                let a = &args[0].value;
                let ty = self.infer_lty(a);
                let av = self.emit_expr(a, None);
                match ty {
                    LTy::Int => { let _ = writeln!(self.body, "  call void @cune_println_int(i64 {av})"); }
                    LTy::Float => { let _ = writeln!(self.body, "  call void @cune_println_float(double {av})"); }
                    LTy::Bool => { let _ = writeln!(self.body, "  call void @cune_println_bool(i1 zeroext {av})"); }
                    LTy::Str | LTy::Path => { let _ = writeln!(self.body, "  call void @cune_println_str(ptr {av})"); }
                    LTy::Enum(en) => {
                        let s = self.reg();
                        let _ = writeln!(self.body, "  {s} = call ptr @{en}_name(i64 {av})");
                        let _ = writeln!(self.body, "  call void @cune_println_str(ptr {s})");
                    }
                    LTy::Class(cn) => {
                        let s = self.reg();
                        let _ = writeln!(self.body, "  {s} = call ptr @{cn}_debug(ptr {av})");
                        let _ = writeln!(self.body, "  call void @cune_println_str(ptr {s})");
                    }
                    LTy::Fn { .. } => {
                        let s = self.emit_str_ptr("<fn>");
                        let _ = writeln!(self.body, "  call void @cune_println_str(ptr {s})");
                    }
                    _ => { let _ = writeln!(self.body, "  call void @cune_println_int(i64 {av})"); }
                }
                return "0".into();
            }
            if name == "str" && args.len() == 1 {
                let a = &args[0].value;
                let ty = self.infer_lty(a);
                let av = self.emit_expr(a, None);
                if ty == LTy::Str {
                    return av;
                }
                let mut tmp = String::new();
                let r = self.fmt_value_into(&mut tmp, &av, &ty, false);
                self.body.push_str(&tmp);
                // A fresh temporary array/slice passed to str(...) is not bound to
                // any variable, so release it right after formatting.
                if Self::is_fresh_arr_expr(a) {
                    let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {av})");
                }
                return r;
            }
            if (name == "parseInt" || name == "int") && args.len() == 1 {
                let at = self.infer_lty(&args[0].value);
                if name == "int" && at == LTy::Int {
                    return self.emit_expr(&args[0].value, Some(&LTy::Int));
                }
                if name == "int" && at == LTy::Float {
                    let f = self.emit_expr(&args[0].value, Some(&LTy::Float));
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = fptosi double {f} to i64");
                    return r;
                }
                let s = self.emit_expr(&args[0].value, Some(&LTy::Str));
                let okp = self.reg();
                let v = self.reg();
                let ok = self.reg();
                let r1 = self.reg();
                let r2 = self.reg();
                let r3 = self.reg();
                let e = self.reg();
                let ep = self.emit_str_ptr("invalid integer");
                let _ = writeln!(self.body, "  {okp} = alloca i1");
                let _ = writeln!(self.body, "  {v} = call i64 @cune_parse_int_raw(ptr {s}, ptr {okp})");
                let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {ep}, 0");
                let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_i64 zeroinitializer, i1 {ok}, 0");
                let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_i64 {r1}, i64 {v}, 1");
                let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_i64 {r2}, %CuneError {e}, 2");
                return r3;
            }
            if (name == "parseFloat" || name == "float") && args.len() == 1 {
                let at = self.infer_lty(&args[0].value);
                if name == "float" && at == LTy::Float {
                    return self.emit_expr(&args[0].value, Some(&LTy::Float));
                }
                if name == "float" && at == LTy::Int {
                    let i = self.emit_expr(&args[0].value, Some(&LTy::Int));
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = sitofp i64 {i} to double");
                    return r;
                }
                let s = self.emit_expr(&args[0].value, Some(&LTy::Str));
                let okp = self.reg();
                let v = self.reg();
                let ok = self.reg();
                let r1 = self.reg();
                let r2 = self.reg();
                let r3 = self.reg();
                let e = self.reg();
                let ep = self.emit_str_ptr("invalid float");
                let _ = writeln!(self.body, "  {okp} = alloca i1");
                let _ = writeln!(self.body, "  {v} = call double @cune_parse_float_raw(ptr {s}, ptr {okp})");
                let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {ep}, 0");
                let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_f64 zeroinitializer, i1 {ok}, 0");
                let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_f64 {r1}, double {v}, 1");
                let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_f64 {r2}, %CuneError {e}, 2");
                return r3;
            }
            if name == "openFile" && args.len() == 1 {
                let p = self.emit_expr(&args[0].value, None);
                let okp = self.reg();
                let errp = self.reg();
                let f = self.reg();
                let ok = self.reg();
                let err = self.reg();
                let e = self.reg();
                let r1 = self.reg();
                let r2 = self.reg();
                let r3 = self.reg();
                let _ = writeln!(self.body, "  {okp} = alloca i1");
                let _ = writeln!(self.body, "  {errp} = alloca ptr");
                let _ = writeln!(self.body, "  store ptr null, ptr {errp}");
                let _ = writeln!(self.body, "  {f} = call ptr @cune_file_open_write(ptr {p}, ptr {okp}, ptr {errp})");
                let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {f}, 1");
                let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                return r3;
            }
            if name == "spawn" && args.len() == 2 {
                if let Expr::Ident(fn_name, _) = &args[0].value {
                    let ch = self.emit_expr(&args[1].value, None);
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_spawn_chan(ptr @{fn_name}, ptr {ch})");
                    return r;
                }
            }
            if name == "join" && args.len() == 1 {
                let t = self.emit_expr(&args[0].value, None);
                let _ = writeln!(self.body, "  call void @cune_join(ptr {t})");
                return "0".into();
            }
            if let Some(f) = self.fns.get(name).cloned() {
                let mut ordered: Vec<Option<&CallArg>> = vec![None; f.params.len()];
                let mut pos = 0usize;
                for a in args {
                    if let Some(aname) = &a.name {
                        if let Some(idx) = f.params.iter().position(|p| p.name == *aname) {
                            ordered[idx] = Some(a);
                        }
                    } else {
                        while pos < ordered.len() && ordered[pos].is_some() {
                            pos += 1;
                        }
                        if pos < ordered.len() {
                            ordered[pos] = Some(a);
                            pos += 1;
                        }
                    }
                }
                let mut ac = Vec::new();
                let mut temp_args: Vec<(String, LTy)> = Vec::new();
                for (i, p) in f.params.iter().enumerate() {
                    let pt = self.lty(&p.ty);
                    let av = if let Some(a) = ordered.get(i).and_then(|x| *x) {
                        let actual = self.infer_lty(&a.value);
                        let raw = self.emit_expr(&a.value, Some(&pt));
                        let coerced = self.coerce_val_to_lty(raw, &actual, &pt);
                        let needs_release = !matches!(&a.value, Expr::Null(_))
                            && !Self::is_borrowed_class_expr(&a.value)
                            && match &pt {
                                LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. } => true,
                                LTy::Opt(inner) => {
                                    matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. })
                                }
                                _ => false,
                            };
                        if needs_release {
                            temp_args.push((coerced.clone(), pt.clone()));
                        }
                        coerced
                    } else {
                        "zeroinitializer".into()
                    };
                    ac.push(format!("{} {av}", pt.ir_ty()));
                }
                let rt = self.ret_lty(&f.ret);
                let ret_val = if rt == LTy::Void {
                    let _ = writeln!(self.body, "  call void @{name}({})", ac.join(", "));
                    "0".into()
                } else {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call {} @{name}({})", rt.ir_ty(), ac.join(", "));
                    r
                };
                for (tv, tty) in temp_args {
                    match &tty {
                        LTy::Class(_) | LTy::Fn { .. } => {
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {tv})");
                        }
                        LTy::Trait(_) => {
                            let op = self.reg();
                            let _ = writeln!(self.body, "  {op} = extractvalue %CuneTrait {tv}, 0");
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {op})");
                        }
                        LTy::Opt(_) => {
                            self.emit_opt_release_val(&tv, &tty);
                        }
                        _ => {}
                    }
                }
                return ret_val;
            }
            return "0".into();
        }

        if let Expr::Field { object, field, .. } = callee {
            if let Expr::Ident(mod_name, _) = object.as_ref() {
                match (mod_name.as_str(), field.as_str()) {
                    ("gc", "sweep") if self.allow_internal_builtins => {
                        let _ = writeln!(self.body, "  call void @cune_heap_sweep_all()");
                        return "0".into();
                    }
                    ("gc", "live") if self.allow_internal_builtins => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_heap_live()");
                        return r;
                    }
                    ("Map", "new") => {
                        let r = self.reg();
                        let (cf, vs) = match hint {
                            Some(LTy::Map(k, v)) => (
                                if **k == LTy::Int { "cune_imap_new" } else { "cune_map_new" },
                                v.size_bytes(),
                            ),
                            _ => ("cune_map_new", 8),
                        };
                        let _ = writeln!(self.body, "  {r} = call ptr @{cf}(i64 {vs})");
                        return r;
                    }
                    ("Channel", "new") => {
                        let r = self.reg();
                        match hint {
                            Some(LTy::Chan(inner)) if matches!(inner.as_ref(), LTy::Class(_)) => {
                                let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_new_obj()");
                            }
                            Some(LTy::Chan(inner)) => {
                                let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_new(i64 {})", inner.size_bytes());
                            }
                            _ => {
                                let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_new(i64 8)");
                            }
                        }
                        return r;
                    }
                    ("fs", "exists") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @cune_fs_exists(ptr {p})");
                        return r;
                    }
                    ("fs", "write") if args.len() == 2 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let c = self.emit_expr(&args[1].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call %CuneUnitRes @cune_fs_write(ptr {p}, ptr {c})");
                        return r;
                    }
                    ("fs", "read") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let okp = self.reg();
                        let errp = self.reg();
                        let s = self.reg();
                        let ok = self.reg();
                        let err = self.reg();
                        let e = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let r3 = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  {errp} = alloca ptr");
                        let _ = writeln!(self.body, "  store ptr null, ptr {errp}");
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_fs_read_raw(ptr {p}, ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {s}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("sys", "args") => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_sys_args()");
                        return r;
                    }
                    ("io", "readLine") => {
                        let okp = self.reg();
                        let s = self.reg();
                        let ok = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  store i1 false, ptr {okp}");
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_io_read_line(ptr {okp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneOpt_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneOpt_ptr {r1}, ptr {s}, 1");
                        return r2;
                    }
                    ("sys", "env") if args.len() == 1 => {
                        let k = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let hp = self.reg();
                        let v = self.reg();
                        let has = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let _ = writeln!(self.body, "  {hp} = alloca i1");
                        let _ = writeln!(self.body, "  {v} = call ptr @cune_sys_env_raw(ptr {k}, ptr {hp})");
                        let _ = writeln!(self.body, "  {has} = load i1, ptr {hp}");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneOpt_ptr zeroinitializer, i1 {has}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneOpt_ptr {r1}, ptr {v}, 1");
                        return r2;
                    }
                    ("sys", "exit") if args.len() == 1 => {
                        let c = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  call void @cune_sys_exit(i64 {c})");
                        let _ = writeln!(self.body, "  unreachable");
                        self.terminated = true;
                        return "0".into();
                    }
                    ("json", "write") if args.len() == 1 => {
                        if let LTy::Class(cn) = self.infer_lty(&args[0].value) {
                            self.need_json_write.insert(cn.clone());
                            let av = self.emit_expr(&args[0].value, None);
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call %CuneRes_ptr @{cn}_json_write(ptr {av})");
                            return r;
                        }
                    }
                    ("json", "write") if args.len() >= 2 => {
                        let path_v = self.emit_expr(&args[0].value, None);
                        let val_ty = self.infer_lty(&args[1].value);
                        let pretty_arg = args.iter().skip(2).find(|a| {
                            a.name.as_deref() == Some("pretty") || a.name.is_none()
                        });
                        let pretty_v = pretty_arg
                            .map(|a| self.emit_expr(&a.value, Some(&LTy::Bool)))
                            .unwrap_or_else(|| "false".into());
                        let okp = self.reg();
                        let res_slot = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca ptr");
                        let _ = writeln!(self.body, "  {res_slot} = alloca %CuneUnitRes");
                        let write_l = self.lbl("jw_ok");
                        let err_l = self.lbl("jw_err");
                        let done_l = self.lbl("jw_done");
                        if let LTy::Class(cn) = val_ty {
                            self.need_json_write.insert(cn.clone());
                            let av = self.emit_expr(&args[1].value, None);
                            let jres = self.reg();
                            let jok = self.reg();
                            let jstr = self.reg();
                            let jerr_s = self.reg();
                            let jerr = self.reg();
                            let _ = writeln!(self.body, "  {jres} = call %CuneRes_ptr @{cn}_json_write(ptr {av})");
                            let _ = writeln!(self.body, "  {jok} = extractvalue %CuneRes_ptr {jres}, 0");
                            let _ = writeln!(self.body, "  {jstr} = extractvalue %CuneRes_ptr {jres}, 1");
                            let _ = writeln!(self.body, "  {jerr_s} = extractvalue %CuneRes_ptr {jres}, 2");
                            let _ = writeln!(self.body, "  {jerr} = extractvalue %CuneError {jerr_s}, 0");
                            let _ = writeln!(self.body, "  store ptr {jstr}, ptr {okp}");
                            let _ = writeln!(self.body, "  br i1 {jok}, label %{write_l}, label %{err_l}");
                            let _ = writeln!(self.body, "{err_l}:");
                            let e1 = self.reg();
                            let e2 = self.reg();
                            let _ = writeln!(self.body, "  {e1} = insertvalue %CuneUnitRes zeroinitializer, i1 false, 0");
                            let _ = writeln!(self.body, "  {e2} = insertvalue %CuneUnitRes {e1}, ptr {jerr}, 1");
                            let _ = writeln!(self.body, "  store %CuneUnitRes {e2}, ptr {res_slot}");
                            let _ = writeln!(self.body, "  br label %{done_l}");
                        } else if let LTy::Array(inner) = val_ty {
                            if let LTy::Class(cn) = *inner {
                                self.need_json_write.insert(cn.clone());
                                let arr_v = self.emit_expr(&args[1].value, None);
                                let sb = self.reg();
                                let open_b = self.emit_str_ptr("[");
                                let sep_b = self.emit_str_ptr(",");
                                let close_b = self.emit_str_ptr("]");
                                let len = self.reg();
                                let ip = self.reg();
                                let lp = self.lbl("jwa_lp");
                                let bd = self.lbl("jwa_bd");
                                let sepy = self.lbl("jwa_sy");
                                let sepn = self.lbl("jwa_sn");
                                let elem_ok = self.lbl("jwa_eok");
                                let end_arr = self.lbl("jwa_end");
                                let _ = writeln!(self.body, "  {sb} = call ptr @cune_sb_new()");
                                let _ = writeln!(self.body, "  call void @cune_sb_push(ptr {sb}, ptr {open_b})");
                                let _ = writeln!(self.body, "  {len} = call i64 @cune_arr_len(ptr {arr_v})");
                                let _ = writeln!(self.body, "  {ip} = alloca i64");
                                let _ = writeln!(self.body, "  store i64 0, ptr {ip}");
                                let _ = writeln!(self.body, "  br label %{lp}");
                                let _ = writeln!(self.body, "{lp}:");
                                let iv = self.reg();
                                let cmp = self.reg();
                                let _ = writeln!(self.body, "  {iv} = load i64, ptr {ip}");
                                let _ = writeln!(self.body, "  {cmp} = icmp slt i64 {iv}, {len}");
                                let _ = writeln!(self.body, "  br i1 {cmp}, label %{bd}, label %{end_arr}");
                                let _ = writeln!(self.body, "{bd}:");
                                let gt0 = self.reg();
                                let _ = writeln!(self.body, "  {gt0} = icmp sgt i64 {iv}, 0");
                                let _ = writeln!(self.body, "  br i1 {gt0}, label %{sepy}, label %{sepn}");
                                let _ = writeln!(self.body, "{sepy}:");
                                let _ = writeln!(self.body, "  call void @cune_sb_push(ptr {sb}, ptr {sep_b})");
                                let _ = writeln!(self.body, "  br label %{sepn}");
                                let _ = writeln!(self.body, "{sepn}:");
                                let data = self.reg();
                                let ep = self.reg();
                                let ev = self.reg();
                                let jres = self.reg();
                                let jok = self.reg();
                                let jstr = self.reg();
                                let jerr_s = self.reg();
                                let jerr = self.reg();
                                let _ = writeln!(self.body, "  {data} = call ptr @cune_arr_data(ptr {arr_v})");
                                let _ = writeln!(self.body, "  {ep} = getelementptr inbounds ptr, ptr {data}, i64 {iv}");
                                let _ = writeln!(self.body, "  {ev} = load ptr, ptr {ep}");
                                let _ = writeln!(self.body, "  {jres} = call %CuneRes_ptr @{cn}_json_write(ptr {ev})");
                                let _ = writeln!(self.body, "  {jok} = extractvalue %CuneRes_ptr {jres}, 0");
                                let _ = writeln!(self.body, "  {jstr} = extractvalue %CuneRes_ptr {jres}, 1");
                                let _ = writeln!(self.body, "  {jerr_s} = extractvalue %CuneRes_ptr {jres}, 2");
                                let _ = writeln!(self.body, "  {jerr} = extractvalue %CuneError {jerr_s}, 0");
                                let _ = writeln!(self.body, "  br i1 {jok}, label %{elem_ok}, label %{err_l}");
                                let _ = writeln!(self.body, "{err_l}:");
                                let e1 = self.reg();
                                let e2 = self.reg();
                                let _ = writeln!(self.body, "  {e1} = insertvalue %CuneUnitRes zeroinitializer, i1 false, 0");
                                let _ = writeln!(self.body, "  {e2} = insertvalue %CuneUnitRes {e1}, ptr {jerr}, 1");
                                let _ = writeln!(self.body, "  store %CuneUnitRes {e2}, ptr {res_slot}");
                                let _ = writeln!(self.body, "  br label %{done_l}");
                                let _ = writeln!(self.body, "{elem_ok}:");
                                let _ = writeln!(self.body, "  call void @cune_sb_push(ptr {sb}, ptr {jstr})");
                                let nxt = self.reg();
                                let _ = writeln!(self.body, "  {nxt} = add i64 {iv}, 1");
                                let _ = writeln!(self.body, "  store i64 {nxt}, ptr {ip}");
                                let _ = writeln!(self.body, "  br label %{lp}");
                                let _ = writeln!(self.body, "{end_arr}:");
                                let _ = writeln!(self.body, "  call void @cune_sb_push(ptr {sb}, ptr {close_b})");
                                let arr_json = self.reg();
                                let _ = writeln!(self.body, "  {arr_json} = call ptr @cune_sb_take(ptr {sb})");
                                let _ = writeln!(self.body, "  store ptr {arr_json}, ptr {okp}");
                                let _ = writeln!(self.body, "  br label %{write_l}");
                            }
                        }
                        let _ = writeln!(self.body, "{write_l}:");
                        let raw_j = self.reg();
                        let pp_l = self.lbl("jw_pp");
                        let wr_l = self.lbl("jw_wr");
                        let _ = writeln!(self.body, "  {raw_j} = load ptr, ptr {okp}");
                        let _ = writeln!(self.body, "  br i1 {pretty_v}, label %{pp_l}, label %{wr_l}");
                        let _ = writeln!(self.body, "{pp_l}:");
                        let pp_j = self.reg();
                        let _ = writeln!(self.body, "  {pp_j} = call ptr @cune_json_prettify(ptr {raw_j})");
                        let _ = writeln!(self.body, "  store ptr {pp_j}, ptr {okp}");
                        let _ = writeln!(self.body, "  br label %{wr_l}");
                        let _ = writeln!(self.body, "{wr_l}:");
                        let fin_j = self.reg();
                        let wres = self.reg();
                        let _ = writeln!(self.body, "  {fin_j} = load ptr, ptr {okp}");
                        let _ = writeln!(self.body, "  {wres} = call %CuneUnitRes @cune_fs_write(ptr {path_v}, ptr {fin_j})");
                        let _ = writeln!(self.body, "  store %CuneUnitRes {wres}, ptr {res_slot}");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{done_l}:");
                        let out = self.reg();
                        let _ = writeln!(self.body, "  {out} = load %CuneUnitRes, ptr {res_slot}");
                        return out;
                    }
                    ("json", "read") if !args.is_empty() => {
                        if let Some(TypeExpr::Named(cn, _)) = type_args.first() {
                            self.need_json_read.insert(cn.clone());
                            let arg0_ty = self.infer_lty(&args[0].value);
                            let input = self.emit_expr(&args[0].value, None);
                            let strict = args.get(1).map(|a| self.emit_expr(&a.value, Some(&LTy::Bool))).unwrap_or_else(|| "false".into());
                            if arg0_ty == LTy::Path {
                                let (ok, content, err) = self.emit_read_path_to_res(&input);
                                let rp = self.reg();
                                let tl = self.lbl("jr_ok");
                                let fl = self.lbl("jr_err");
                                let dl = self.lbl("jr_done");
                                let _ = writeln!(self.body, "  {rp} = alloca %CuneRes_ptr");
                                let _ = writeln!(self.body, "  br i1 {ok}, label %{tl}, label %{fl}");
                                let _ = writeln!(self.body, "{tl}:");
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call %CuneRes_ptr @{cn}_json_read(ptr {content}, i1 {strict})");
                                let _ = writeln!(self.body, "  store %CuneRes_ptr {r}, ptr {rp}");
                                let _ = writeln!(self.body, "  br label %{dl}");
                                let _ = writeln!(self.body, "{fl}:");
                                let e = self.reg();
                                let r1 = self.reg();
                                let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                                let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, %CuneError {e}, 2");
                                let _ = writeln!(self.body, "  store %CuneRes_ptr {r1}, ptr {rp}");
                                let _ = writeln!(self.body, "  br label %{dl}");
                                let _ = writeln!(self.body, "{dl}:");
                                let out = self.reg();
                                let _ = writeln!(self.body, "  {out} = load %CuneRes_ptr, ptr {rp}");
                                return out;
                            }
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call %CuneRes_ptr @{cn}_json_read(ptr {input}, i1 {strict})");
                            return r;
                        }
                    }
                    ("toml", "read") if !args.is_empty() => {
                        if let Some(TypeExpr::Named(cn, _)) = type_args.first() {
                            self.need_toml_read.insert(cn.clone());
                            let arg0_ty = self.infer_lty(&args[0].value);
                            let input = self.emit_expr(&args[0].value, None);
                            let strict = args.get(1).map(|a| self.emit_expr(&a.value, Some(&LTy::Bool))).unwrap_or_else(|| "false".into());
                            if arg0_ty == LTy::Path {
                                let (ok, content, err) = self.emit_read_path_to_res(&input);
                                let rp = self.reg();
                                let tl = self.lbl("tr_ok");
                                let fl = self.lbl("tr_err");
                                let dl = self.lbl("tr_done");
                                let _ = writeln!(self.body, "  {rp} = alloca %CuneRes_ptr");
                                let _ = writeln!(self.body, "  br i1 {ok}, label %{tl}, label %{fl}");
                                let _ = writeln!(self.body, "{tl}:");
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call %CuneRes_ptr @{cn}_toml_read(ptr {content}, i1 {strict})");
                                let _ = writeln!(self.body, "  store %CuneRes_ptr {r}, ptr {rp}");
                                let _ = writeln!(self.body, "  br label %{dl}");
                                let _ = writeln!(self.body, "{fl}:");
                                let e = self.reg();
                                let r1 = self.reg();
                                let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                                let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, %CuneError {e}, 2");
                                let _ = writeln!(self.body, "  store %CuneRes_ptr {r1}, ptr {rp}");
                                let _ = writeln!(self.body, "  br label %{dl}");
                                let _ = writeln!(self.body, "{dl}:");
                                let out = self.reg();
                                let _ = writeln!(self.body, "  {out} = load %CuneRes_ptr, ptr {rp}");
                                return out;
                            }
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call %CuneRes_ptr @{cn}_toml_read(ptr {input}, i1 {strict})");
                            return r;
                        }
                    }
                    ("csv", "read") if !args.is_empty() => {
                        if let Some(TypeExpr::Named(cn, _)) = type_args.first() {
                            self.need_csv_read.insert(cn.clone());
                            let arg0_ty = self.infer_lty(&args[0].value);
                            let input = self.emit_expr(&args[0].value, None);
                            let (ok, content, err) = if arg0_ty == LTy::Path {
                                self.emit_read_path_to_res(&input)
                            } else {
                                let okp = self.reg();
                                let errp = self.reg();
                                let c = self.reg();
                                let o = self.reg();
                                let e = self.reg();
                                let _ = writeln!(self.body, "  {okp} = alloca i1");
                                let _ = writeln!(self.body, "  {errp} = alloca ptr");
                                let _ = writeln!(self.body, "  store ptr null, ptr {errp}");
                                let _ = writeln!(self.body, "  {c} = call ptr @cune_csv_resolve_input(ptr {input}, ptr {okp}, ptr {errp})");
                                let _ = writeln!(self.body, "  {o} = load i1, ptr {okp}");
                                let _ = writeln!(self.body, "  {e} = load ptr, ptr {errp}");
                                (o, c, e)
                            };
                            let rp = self.reg();
                            let tl = self.lbl("cr_ok");
                            let fl = self.lbl("cr_err");
                            let dl = self.lbl("cr_done");
                            let _ = writeln!(self.body, "  {rp} = alloca %CuneRes_ptr");
                            let _ = writeln!(self.body, "  br i1 {ok}, label %{tl}, label %{fl}");
                            let _ = writeln!(self.body, "{tl}:");
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call %CuneRes_ptr @{cn}_csv_read(ptr {content})");
                            let _ = writeln!(self.body, "  store %CuneRes_ptr {r}, ptr {rp}");
                            let _ = writeln!(self.body, "  br label %{dl}");
                            let _ = writeln!(self.body, "{fl}:");
                            let e = self.reg();
                            let r1 = self.reg();
                            let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                            let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, %CuneError {e}, 2");
                            let _ = writeln!(self.body, "  store %CuneRes_ptr {r1}, ptr {rp}");
                            let _ = writeln!(self.body, "  br label %{dl}");
                            let _ = writeln!(self.body, "{dl}:");
                            let out = self.reg();
                            let _ = writeln!(self.body, "  {out} = load %CuneRes_ptr, ptr {rp}");
                            return out;
                        }
                    }
                    ("csv", "write") if args.len() == 1 => {
                        if let LTy::Array(inner) = self.infer_lty(&args[0].value) {
                            if let LTy::Class(cn) = *inner {
                                self.need_csv_write.insert(cn.clone());
                                let av = self.emit_expr(&args[0].value, None);
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call %CuneRes_ptr @{cn}_csv_write(ptr {av})");
                                return r;
                            }
                        }
                    }
                    _ => {}
                }
            }

            let obj_ty = self.infer_lty(object);
            let obj_v = self.emit_expr(object, None);
            if obj_ty == LTy::Path {
                match field.as_str() {
                    "exists" => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @cune_fs_exists(ptr {obj_v})");
                        return r;
                    }
                    "readText" => {
                        let (ok, s, err) = self.emit_read_path_to_res(&obj_v);
                        let e = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let r3 = self.reg();
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {s}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    "writeText" if args.len() == 1 => {
                        let c = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call %CuneUnitRes @cune_fs_write(ptr {obj_v}, ptr {c})");
                        return r;
                    }
                    _ => return "0".into(),
                }
            }
            if obj_ty == LTy::File {
                match field.as_str() {
                    "write" if args.len() == 1 => {
                        let c = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call %CuneUnitRes @cune_file_write(ptr {obj_v}, ptr {c})");
                        return r;
                    }
                    "close" => {
                        let _ = writeln!(self.body, "  call void @cune_file_close(ptr {obj_v})");
                        return "0".into();
                    }
                    _ => return "0".into(),
                }
            }
            if let LTy::Trait(tn) = obj_ty {
                if let Some(td) = self.traits.get(&tn).cloned() {
                    if let Some((idx, m)) = td.methods.iter().enumerate().find(|(_, m)| m.name == *field) {
                        let self_p = self.reg();
                        let vt_p = self.reg();
                        let slot_p = self.reg();
                        let fn_p = self.reg();
                        let _ = writeln!(self.body, "  {self_p} = extractvalue %CuneTrait {obj_v}, 0");
                        let _ = writeln!(self.body, "  {vt_p} = extractvalue %CuneTrait {obj_v}, 1");
                        let _ = writeln!(self.body, "  {slot_p} = getelementptr inbounds ptr, ptr {vt_p}, i64 {idx}");
                        let _ = writeln!(self.body, "  {fn_p} = load ptr, ptr {slot_p}");
                        let mut ac = vec![format!("ptr {self_p}")];
                        for (i, a) in args.iter().enumerate() {
                            let pt = m.params.get(i).map(|p| self.lty(&p.ty)).unwrap_or_else(|| self.infer_lty(&a.value));
                            let actual = self.infer_lty(&a.value);
                            let raw = self.emit_expr(&a.value, Some(&pt));
                            let av = self.coerce_val_to_lty(raw, &actual, &pt);
                            ac.push(format!("{} {av}", pt.ir_ty()));
                        }
                        let rt = self.ret_lty(&m.ret);
                        if rt == LTy::Void {
                            let _ = writeln!(self.body, "  call void {fn_p}({})", ac.join(", "));
                            return "0".into();
                        } else {
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call {} {fn_p}({})", rt.ir_ty(), ac.join(", "));
                            return r;
                        }
                    }
                }
                return "0".into();
            }
            if obj_ty == LTy::Str {
                let r = self.reg();
                match field.as_str() {
                    "len" => { let _ = writeln!(self.body, "  {r} = call i64 @cune_str_len(ptr {obj_v})"); }
                    "trim" | "strip" => { let _ = writeln!(self.body, "  {r} = call ptr @cune_str_trim(ptr {obj_v})"); }
                    "upper" => { let _ = writeln!(self.body, "  {r} = call ptr @cune_str_upper(ptr {obj_v})"); }
                    "lower" => { let _ = writeln!(self.body, "  {r} = call ptr @cune_str_lower(ptr {obj_v})"); }
                    "contains" if args.len() == 1 => {
                        let a = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let _ = writeln!(self.body, "  {r} = call i1 @cune_str_contains(ptr {obj_v}, ptr {a})");
                    }
                    "startsWith" if args.len() == 1 => {
                        let a = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let _ = writeln!(self.body, "  {r} = call i1 @cune_str_starts_with(ptr {obj_v}, ptr {a})");
                    }
                    "endsWith" if args.len() == 1 => {
                        let a = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let _ = writeln!(self.body, "  {r} = call i1 @cune_str_ends_with(ptr {obj_v}, ptr {a})");
                    }
                    "replace" if args.len() == 2 => {
                        let f = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let t = self.emit_expr(&args[1].value, Some(&LTy::Str));
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_str_replace(ptr {obj_v}, ptr {f}, ptr {t})");
                    }
                    "split" if args.len() == 1 => {
                        let s = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_str_split(ptr {obj_v}, ptr {s})");
                    }
                    _ => return "0".into(),
                }
                return r;
            }
            if let LTy::Array(ref elem_ty) = obj_ty {
                match field.as_str() {
                    "len" => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_arr_len(ptr {obj_v})");
                        return r;
                    }
                    "append" if args.len() == 1 => {
                        let val = self.emit_expr(&args[0].value, Some(elem_ty));
                        if matches!(elem_ty.as_ref(), LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(&args[0].value) {
                            let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
                        }
                        let tmp = self.reg();
                        let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  store {} {val}, ptr {tmp}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {obj_v}, ptr {tmp})");
                        return "0".into();
                    }
                    "swap" if args.len() == 2 => {
                        let i = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let j = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  call void @cune_arr_swap(ptr {obj_v}, i64 {i}, i64 {j})");
                        return "0".into();
                    }
                    "sort" => {
                        let fn_n = match elem_ty.as_ref() {
                            LTy::Float => "cune_arr_sort_float",
                            LTy::Str => "cune_arr_sort_str",
                            _ => "cune_arr_sort_int",
                        };
                        let _ = writeln!(self.body, "  call void @{fn_n}(ptr {obj_v})");
                        return "0".into();
                    }
                    "sorted" => {
                        let fn_n = match elem_ty.as_ref() {
                            LTy::Float => "cune_arr_sorted_float",
                            LTy::Str => "cune_arr_sorted_str",
                            _ => "cune_arr_sorted_int",
                        };
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @{fn_n}(ptr {obj_v})");
                        return r;
                    }
                    "join" if args.len() == 1 => {
                        let sep = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_join_str(ptr {obj_v}, ptr {sep})");
                        return r;
                    }
                    "get" if args.len() == 1 => {
                        let idx = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let opt_ty = LTy::Opt(elem_ty.clone());
                        let tmp = self.reg();
                        let ok = self.reg();
                        let v = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {tmp}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  {ok} = call i1 @cune_arr_get_raw(ptr {obj_v}, i64 {idx}, ptr {tmp})");
                        let _ = writeln!(self.body, "  {v} = load {}, ptr {tmp}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  {r1} = insertvalue {} zeroinitializer, i1 {ok}, 0", opt_ty.ir_ty());
                        let _ = writeln!(self.body, "  {r2} = insertvalue {} {r1}, {} {v}, 1", opt_ty.ir_ty(), elem_ty.ir_ty());
                        return r2;
                    }
                    "filter" | "map" | "forEach" if args.len() == 1 => {
                        if let Expr::Lambda {
                            params,
                            ret,
                            body,
                            is_expr,
                            ..
                        } = &args[0].value
                        {
                            let p_name = params
                                .first()
                                .map(|p| p.name.clone())
                                .unwrap_or_else(|| "_".into());
                            let p_ty = params
                                .first()
                                .and_then(|p| p.ty.as_ref())
                                .map(|t| self.lty(t))
                                .unwrap_or_else(|| (**elem_ty).clone());
                            let out_elem = match field.as_str() {
                                "filter" => (**elem_ty).clone(),
                                "map" => self.infer_lambda_ret_lty(object, &args[0].value),
                                _ => LTy::Void,
                            };
                            let is_fresh = Self::is_fresh_arr_expr(object);
                            let guard_arr = if is_fresh {
                                obj_v.clone()
                            } else {
                                let c = self.reg();
                                let _ = writeln!(self.body, "  {c} = call ptr @cune_arr_clone(ptr {obj_v})");
                                c
                            };
                            let _ = writeln!(self.body, "  call void @cune_arr_iter_enter(ptr {guard_arr})");
                            self.active_iter_guards.push((
                                guard_arr.clone(),
                                "cune_arr_iter_exit",
                                "",
                                guard_arr.clone(),
                            ));
                            let out_arr = if field == "filter" || field == "map" {
                                let oa = self.reg();
                                if matches!(&out_elem, LTy::Class(_) | LTy::Fn { .. }) {
                                    let _ = writeln!(self.body, "  {oa} = call ptr @cune_arr_new_obj()");
                                } else {
                                    let _ = writeln!(
                                        self.body,
                                        "  {oa} = call ptr @cune_arr_new(i64 {})",
                                        out_elem.size_bytes()
                                    );
                                }
                                Some(oa)
                            } else {
                                None
                            };
                            let len = self.reg();
                            let _ = writeln!(self.body, "  {len} = call i64 @cune_arr_len(ptr {guard_arr})");
                            let iptr = self.reg();
                            let _ = writeln!(self.body, "  {iptr} = alloca i64");
                            let _ = writeln!(self.body, "  store i64 0, ptr {iptr}");
                            let hdr = self.lbl("lam_cond");
                            let bd = self.lbl("lam_body");
                            let step = self.lbl("lam_step");
                            let end_l = self.lbl("lam_end");
                            let _ = writeln!(self.body, "  br label %{hdr}");
                            let _ = writeln!(self.body, "{hdr}:");
                            let cur = self.reg();
                            let cmp = self.reg();
                            let _ = writeln!(self.body, "  {cur} = load i64, ptr {iptr}");
                            let _ = writeln!(self.body, "  {cmp} = icmp slt i64 {cur}, {len}");
                            let _ = writeln!(self.body, "  br i1 {cmp}, label %{bd}, label %{end_l}");
                            let _ = writeln!(self.body, "{bd}:");
                            self.terminated = false;
                            let data = self.reg();
                            let ep = self.reg();
                            let ev = self.reg();
                            let vp = self.reg();
                            let _ = writeln!(self.body, "  {data} = call ptr @cune_arr_data(ptr {guard_arr})");
                            let _ = writeln!(
                                self.body,
                                "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {cur}",
                                elem_ty.ir_ty()
                            );
                            let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}", elem_ty.ir_ty());
                            if matches!(elem_ty.as_ref(), LTy::Class(_) | LTy::Fn { .. }) {
                                let _ = writeln!(self.body, "  call void @cune_retain(ptr {ev})");
                            }
                            let _ = writeln!(self.body, "  {vp} = alloca {}", p_ty.ir_ty());
                            let _ = writeln!(self.body, "  store {} {ev}, ptr {vp}", p_ty.ir_ty());
                            let lam_ret_ty = match field.as_str() {
                                "filter" => Some(LTy::Bool),
                                "map" => Some(ret.as_ref().map(|t| self.lty(t)).unwrap_or_else(|| out_elem.clone())),
                                _ => None,
                            };
                            let lam_res_ptr = lam_ret_ty.as_ref().map(|rt| {
                                let rp = self.reg();
                                let _ = writeln!(self.body, "  {rp} = alloca {}", rt.ir_ty());
                                let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {rp}", rt.ir_ty());
                                rp
                            });
                            let lam_done = self.lbl("lam_done");
                            let env_depth = self.env.len();
                            self.push_env();
                            self.bind_slot(p_name.clone(), vp, p_ty.clone());
                            self.extra_types.borrow_mut().push((p_name, p_ty));
                            self.lambda_ret_stack.push((
                                lam_res_ptr.clone(),
                                lam_done.clone(),
                                lam_ret_ty.clone(),
                                env_depth,
                            ));
                            for (i, s) in body.iter().enumerate() {
                                if self.terminated {
                                    break;
                                }
                                if *is_expr && i + 1 == body.len() {
                                    if let Stmt::Expr(e, _) = s {
                                        if let (Some(rp), Some(rt)) = (&lam_res_ptr, &lam_ret_ty) {
                                            let actual = self.infer_lty(e);
                                            let raw = if matches!(rt, LTy::Opt(_)) {
                                                self.emit_opt_wrap(e, rt)
                                            } else {
                                                self.emit_expr(e, Some(rt))
                                            };
                                            if !self.terminated {
                                                let v = self.coerce_val_to_lty(raw, &actual, rt);
                                                if matches!(rt, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(e) {
                                                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {v})");
                                                }
                                                let _ = writeln!(self.body, "  store {} {v}, ptr {rp}", rt.ir_ty());
                                            }
                                        } else {
                                            let _ = self.emit_expr(e, None);
                                        }
                                        continue;
                                    }
                                }
                                self.emit_stmt(s);
                            }
                            self.lambda_ret_stack.pop();
                            if !self.terminated {
                                self.emit_top_scope_releases();
                                let _ = writeln!(self.body, "  br label %{lam_done}");
                            }
                            self.extra_types.borrow_mut().pop();
                            self.pop_env();
                            let _ = writeln!(self.body, "{lam_done}:");
                            self.terminated = false;
                            match field.as_str() {
                                "filter" => {
                                    if let (Some(oa), Some(rp)) = (&out_arr, &lam_res_ptr) {
                                        let pred = self.reg();
                                        let keep_l = self.lbl("lam_keep");
                                        let _ = writeln!(self.body, "  {pred} = load i1, ptr {rp}");
                                        let _ = writeln!(self.body, "  br i1 {pred}, label %{keep_l}, label %{step}");
                                        let _ = writeln!(self.body, "{keep_l}:");
                                        if matches!(elem_ty.as_ref(), LTy::Class(_) | LTy::Fn { .. }) {
                                            let _ = writeln!(self.body, "  call void @cune_retain(ptr {ev})");
                                        }
                                        let tmp = self.reg();
                                        let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                                        let _ = writeln!(self.body, "  store {} {ev}, ptr {tmp}", elem_ty.ir_ty());
                                        let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {oa}, ptr {tmp})");
                                        let _ = writeln!(self.body, "  br label %{step}");
                                    } else {
                                        let _ = writeln!(self.body, "  br label %{step}");
                                    }
                                }
                                "map" => {
                                    if let (Some(oa), Some(rp)) = (&out_arr, &lam_res_ptr) {
                                        let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {oa}, ptr {rp})");
                                    }
                                    let _ = writeln!(self.body, "  br label %{step}");
                                }
                                _ => {
                                    let _ = writeln!(self.body, "  br label %{step}");
                                }
                            }
                            let _ = writeln!(self.body, "{step}:");
                            let cur2 = self.reg();
                            let nxt = self.reg();
                            let _ = writeln!(self.body, "  {cur2} = load i64, ptr {iptr}");
                            let _ = writeln!(self.body, "  {nxt} = add i64 {cur2}, 1");
                            let _ = writeln!(self.body, "  store i64 {nxt}, ptr {iptr}");
                            let _ = writeln!(self.body, "  br label %{hdr}");
                            let _ = writeln!(self.body, "{end_l}:");
                            self.active_iter_guards.pop();
                            let _ = writeln!(self.body, "  call void @cune_arr_iter_exit(ptr {guard_arr})");
                            let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {guard_arr})");
                            self.terminated = false;
                            return out_arr.unwrap_or_else(|| "0".into());
                        } else {
                            let cty = self.infer_lty(&args[0].value);
                            if let LTy::Fn { params, ret } = cty {
                                return self.emit_arr_hof_closure(
                                    object,
                                    &obj_v,
                                    elem_ty.as_ref(),
                                    field,
                                    &args[0].value,
                                    &params,
                                    &ret,
                                );
                            }
                            return "0".into();
                        }
                    }
                    _ => {}
                }
            }
            if let LTy::Set(ref ety) = obj_ty {
                let (pfx, e_ir) = Self::set_kind(ety.as_ref());
                match field.as_str() {
                    "len" => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @{pfx}_len(ptr {obj_v})");
                        return r;
                    }
                    "add" if args.len() == 1 => {
                        let ev = self.emit_expr(&args[0].value, Some(ety));
                        if matches!(ety.as_ref(), LTy::Class(_)) && Self::is_borrowed_class_expr(&args[0].value) {
                            let _ = writeln!(self.body, "  call void @cune_retain(ptr {ev})");
                        }
                        let _ = writeln!(self.body, "  call void @{pfx}_add(ptr {obj_v}, {e_ir} {ev})");
                        return "0".into();
                    }
                    "remove" if args.len() == 1 => {
                        let ev = self.emit_expr(&args[0].value, Some(ety));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @{pfx}_remove(ptr {obj_v}, {e_ir} {ev})");
                        if matches!(ety.as_ref(), LTy::Class(_)) && !Self::is_borrowed_class_expr(&args[0].value) {
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {ev})");
                        }
                        return r;
                    }
                    "contains" if args.len() == 1 => {
                        let ev = self.emit_expr(&args[0].value, Some(ety));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @{pfx}_contains(ptr {obj_v}, {e_ir} {ev})");
                        if matches!(ety.as_ref(), LTy::Class(_)) && !Self::is_borrowed_class_expr(&args[0].value) {
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {ev})");
                        }
                        return r;
                    }
                    _ => {}
                }
            }
            if let LTy::Map(ref kty, ref vty) = obj_ty {
                let is_int = **kty == LTy::Int;
                let pfx = if is_int { "cune_imap" } else { "cune_map" };
                let k_ir = if is_int { "i64" } else { "ptr" };
                match field.as_str() {
                    "len" => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @{pfx}_len(ptr {obj_v})");
                        return r;
                    }
                    "has" if args.len() == 1 => {
                        let k = self.emit_expr(&args[0].value, Some(kty));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @{pfx}_has(ptr {obj_v}, {k_ir} {k})");
                        return r;
                    }
                    "remove" if args.len() == 1 => {
                        let k = self.emit_expr(&args[0].value, Some(kty));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @{pfx}_remove(ptr {obj_v}, {k_ir} {k})");
                        return r;
                    }
                    "keys" => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @{pfx}_keys(ptr {obj_v})");
                        return r;
                    }
                    "set" if args.len() == 2 => {
                        let k = self.emit_expr(&args[0].value, Some(kty));
                        let v = self.emit_expr(&args[1].value, Some(vty));
                        let tmp = self.reg();
                        let _ = writeln!(self.body, "  {tmp} = alloca {}", vty.ir_ty());
                        let _ = writeln!(self.body, "  store {} {v}, ptr {tmp}", vty.ir_ty());
                        let _ = writeln!(self.body, "  call void @{pfx}_set_raw(ptr {obj_v}, {k_ir} {k}, ptr {tmp})");
                        return "0".into();
                    }
                    "get" if args.len() == 1 => {
                        let k = self.emit_expr(&args[0].value, Some(kty));
                        let opt_ty = LTy::Opt(vty.clone());
                        let tmp = self.reg();
                        let ok = self.reg();
                        let v = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let _ = writeln!(self.body, "  {tmp} = alloca {}", vty.ir_ty());
                        let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {tmp}", vty.ir_ty());
                        let _ = writeln!(self.body, "  {ok} = call i1 @{pfx}_get_raw(ptr {obj_v}, {k_ir} {k}, ptr {tmp})");
                        let _ = writeln!(self.body, "  {v} = load {}, ptr {tmp}", vty.ir_ty());
                        let _ = writeln!(self.body, "  {r1} = insertvalue {} zeroinitializer, i1 {ok}, 0", opt_ty.ir_ty());
                        let _ = writeln!(self.body, "  {r2} = insertvalue {} {r1}, {} {v}, 1", opt_ty.ir_ty(), vty.ir_ty());
                        return r2;
                    }
                    _ => {}
                }
            }
            if let LTy::Chan(ref elem_ty) = obj_ty {
                match field.as_str() {
                    "send" if args.len() == 1 => {
                        let v = self.emit_expr(&args[0].value, Some(elem_ty));
                        if *elem_ty.as_ref() == LTy::Str {
                            let _ = writeln!(self.body, "  call void @cune_chan_send_str(ptr {obj_v}, ptr {v})");
                            return "0".into();
                        }
                        if matches!(elem_ty.as_ref(), LTy::Class(_)) {
                            let _ = writeln!(self.body, "  call void @cune_retain(ptr {v})");
                        }
                        let tmp = self.reg();
                        let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  store {} {v}, ptr {tmp}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  call void @cune_chan_send_raw(ptr {obj_v}, ptr {tmp})");
                        return "0".into();
                    }
                    "recv" => {
                        let opt_ty = LTy::Opt(elem_ty.clone());
                        let tmp = self.reg();
                        let ok = self.reg();
                        let v = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {tmp}", elem_ty.ir_ty());
                        if *elem_ty.as_ref() == LTy::Str {
                            let _ = writeln!(self.body, "  {ok} = call i1 @cune_chan_recv_str(ptr {obj_v}, ptr {tmp})");
                        } else {
                            let _ = writeln!(self.body, "  {ok} = call i1 @cune_chan_recv_raw(ptr {obj_v}, ptr {tmp})");
                        }
                        let _ = writeln!(self.body, "  {v} = load {}, ptr {tmp}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  {r1} = insertvalue {} zeroinitializer, i1 {ok}, 0", opt_ty.ir_ty());
                        let _ = writeln!(self.body, "  {r2} = insertvalue {} {r1}, {} {v}, 1", opt_ty.ir_ty(), elem_ty.ir_ty());
                        return r2;
                    }
                    "close" => {
                        let _ = writeln!(self.body, "  call void @cune_chan_close(ptr {obj_v})");
                        return "0".into();
                    }
                    _ => {}
                }
            }
            if let LTy::Class(cn) = obj_ty {
                if let Some(m) = self.classes.get(&cn).and_then(|c| c.methods.iter().find(|m| m.name == *field)).cloned() {
                    let mut ordered: Vec<Option<&CallArg>> = vec![None; m.params.len()];
                    let mut pos = 0usize;
                    for a in args {
                        if let Some(aname) = &a.name {
                            if let Some(idx) = m.params.iter().position(|p| p.name == *aname) {
                                ordered[idx] = Some(a);
                            }
                        } else {
                            while pos < ordered.len() && ordered[pos].is_some() {
                                pos += 1;
                            }
                            if pos < ordered.len() {
                                ordered[pos] = Some(a);
                                pos += 1;
                            }
                        }
                    }
                    let mut ac = vec![format!("ptr {obj_v}")];
                    for (i, p) in m.params.iter().enumerate() {
                        let pt = self.lty(&p.ty);
                        let av = if let Some(a) = ordered.get(i).and_then(|x| *x) {
                            let actual = self.infer_lty(&a.value);
                            let raw = self.emit_expr(&a.value, Some(&pt));
                            self.coerce_val_to_lty(raw, &actual, &pt)
                        } else {
                            "zeroinitializer".into()
                        };
                        ac.push(format!("{} {av}", pt.ir_ty()));
                    }
                    let rt = self.ret_lty(&m.ret);
                    if rt == LTy::Void {
                        let _ = writeln!(self.body, "  call void @{cn}_{field}({})", ac.join(", "));
                        return "0".into();
                    } else {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call {} @{cn}_{field}({})", rt.ir_ty(), ac.join(", "));
                        return r;
                    }
                }
            }
        }
        "0".into()
    }

    fn emit_json_write_helper(&mut self, c: &ClassDecl) {
        let cn = &c.name;
        let null_s = self.emit_str_ptr("null");
        let cyc_err = self.emit_str_ptr("cycle detected in pub field graph");
        let deep_err = self.emit_str_ptr("json nesting too deep");
        let lbrace = self.emit_str_ptr("{");
        let rbrace = self.emit_str_ptr("}");
        let comma = self.emit_str_ptr(",");
        let colon = self.emit_str_ptr(":");

        let mut s = String::new();
        let _ = writeln!(s, "define i1 @{cn}_json_write_inner(ptr %self, ptr %sb, ptr %stack, i32 %depth, ptr %err_out) {{");
        let _ = writeln!(s, "entry:");
        let isn = self.reg();
        let _ = writeln!(s, "  {isn} = icmp eq ptr %self, null");
        let _ = writeln!(s, "  br i1 {isn}, label %is_null, label %chk_cyc");
        let _ = writeln!(s, "is_null:");
        let _ = writeln!(s, "  call void @cune_sb_push(ptr %sb, ptr {null_s})");
        let _ = writeln!(s, "  ret i1 true");
        let _ = writeln!(s, "chk_cyc:");
        let has_c = self.reg();
        let _ = writeln!(s, "  {has_c} = call i1 @cune_cycle_stack_has(ptr %stack, i32 %depth, ptr %self)");
        let _ = writeln!(s, "  br i1 {has_c}, label %err_cyc, label %chk_deep");
        let _ = writeln!(s, "err_cyc:");
        let _ = writeln!(s, "  store ptr {cyc_err}, ptr %err_out");
        let _ = writeln!(s, "  ret i1 false");
        let _ = writeln!(s, "chk_deep:");
        let too_d = self.reg();
        let _ = writeln!(s, "  {too_d} = icmp sge i32 %depth, 64");
        let _ = writeln!(s, "  br i1 {too_d}, label %err_deep, label %go");
        let _ = writeln!(s, "err_deep:");
        let _ = writeln!(s, "  store ptr {deep_err}, ptr %err_out");
        let _ = writeln!(s, "  ret i1 false");
        let _ = writeln!(s, "go:");
        let sp = self.reg();
        let _ = writeln!(s, "  {sp} = getelementptr inbounds ptr, ptr %stack, i32 %depth");
        let _ = writeln!(s, "  store ptr %self, ptr {sp}");
        let _ = writeln!(s, "  call void @cune_sb_push(ptr %sb, ptr {lbrace})");
        let mut first = true;
        for f in c.header_fields.iter().chain(c.body_fields.iter()) {
            if !f.is_pub {
                continue;
            }
            if !first {
                let _ = writeln!(s, "  call void @cune_sb_push(ptr %sb, ptr {comma})");
            }
            first = false;
            let wire = self.emit_str_ptr(f.alias.as_deref().unwrap_or(&f.name));
            let _ = writeln!(s, "  call void @cune_sb_push_json_str(ptr %sb, ptr {wire})");
            let _ = writeln!(s, "  call void @cune_sb_push(ptr %sb, ptr {colon})");
            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            let fp = self.reg();
            let fv = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr %self, i32 0, i32 {idx}");
            let _ = writeln!(s, "  {fv} = load {}, ptr {fp}", ty.ir_ty());
            self.emit_json_write_val(&mut s, &fv, &ty);
        }
        let _ = writeln!(s, "  call void @cune_sb_push(ptr %sb, ptr {rbrace})");
        let _ = writeln!(s, "  ret i1 true");
        let _ = writeln!(s, "}}\n");

        let _ = writeln!(s, "define %CuneRes_ptr @{cn}_json_write(ptr %self) {{");
        let _ = writeln!(s, "entry:");
        let sb = self.reg();
        let st = self.reg();
        let eo = self.reg();
        let ok = self.reg();
        let _ = writeln!(s, "  {sb} = call ptr @cune_sb_new()");
        let _ = writeln!(s, "  {st} = alloca [64 x ptr]");
        let _ = writeln!(s, "  {eo} = alloca ptr");
        let _ = writeln!(s, "  store ptr null, ptr {eo}");
        let _ = writeln!(s, "  {ok} = call i1 @{cn}_json_write_inner(ptr %self, ptr {sb}, ptr {st}, i32 0, ptr {eo})");
        let _ = writeln!(s, "  br i1 {ok}, label %ok, label %fail");
        let _ = writeln!(s, "ok:");
        let res_s = self.reg();
        let r1 = self.reg();
        let r2 = self.reg();
        let _ = writeln!(s, "  {res_s} = call ptr @cune_sb_take(ptr {sb})");
        let _ = writeln!(s, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
        let _ = writeln!(s, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {res_s}, 1");
        let _ = writeln!(s, "  ret %CuneRes_ptr {r2}");
        let _ = writeln!(s, "fail:");
        let _ = writeln!(s, "  %disc = call ptr @cune_sb_take(ptr {sb})");
        let em = self.reg();
        let e1 = self.reg();
        let rf = self.reg();
        let _ = writeln!(s, "  {em} = load ptr, ptr {eo}");
        let _ = writeln!(s, "  {e1} = insertvalue %CuneError zeroinitializer, ptr {em}, 0");
        let _ = writeln!(s, "  {rf} = insertvalue %CuneRes_ptr zeroinitializer, %CuneError {e1}, 2");
        let _ = writeln!(s, "  ret %CuneRes_ptr {rf}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    fn emit_json_write_val(&mut self, buf: &mut String, val: &str, ty: &LTy) {
        match ty {
            LTy::Int => {
                let f = self.reg();
                let _ = writeln!(buf, "  {f} = call ptr @cune_fmt_int(i64 {val})");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {f})");
            }
            LTy::Float => {
                let f = self.reg();
                let _ = writeln!(buf, "  {f} = call ptr @cune_fmt_float(double {val})");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {f})");
            }
            LTy::Bool => {
                let f = self.reg();
                let _ = writeln!(buf, "  {f} = call ptr @cune_fmt_bool(i1 {val})");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {f})");
            }
            LTy::Str => {
                let _ = writeln!(buf, "  call void @cune_sb_push_json_str(ptr %sb, ptr {val})");
            }
            LTy::Enum(en) => {
                let f = self.reg();
                let _ = writeln!(buf, "  {f} = call ptr @{en}_name(i64 {val})");
                let _ = writeln!(buf, "  call void @cune_sb_push_json_str(ptr %sb, ptr {f})");
            }
            LTy::Class(sub) => {
                let nd = self.reg();
                let ok = self.reg();
                let tl = self.lbl("jwc_ok");
                let fl = self.lbl("jwc_fail");
                let _ = writeln!(buf, "  {nd} = add i32 %depth, 1");
                let _ = writeln!(buf, "  {ok} = call i1 @{sub}_json_write_inner(ptr {val}, ptr %sb, ptr %stack, i32 {nd}, ptr %err_out)");
                let _ = writeln!(buf, "  br i1 {ok}, label %{tl}, label %{fl}");
                let _ = writeln!(buf, "{fl}:");
                let _ = writeln!(buf, "  ret i1 false");
                let _ = writeln!(buf, "{tl}:");
            }
            LTy::Array(inner) => {
                let lb = self.emit_str_ptr("[");
                let rb = self.emit_str_ptr("]");
                let cm = self.emit_str_ptr(",");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {lb})");
                let len = self.reg();
                let ip = self.reg();
                let lp = self.lbl("jwa_lp");
                let bd = self.lbl("jwa_bd");
                let c_y = self.lbl("jwa_cm");
                let c_n = self.lbl("jwa_nc");
                let end = self.lbl("jwa_end");
                let _ = writeln!(buf, "  {len} = call i64 @cune_arr_len(ptr {val})");
                let _ = writeln!(buf, "  {ip} = alloca i64");
                let _ = writeln!(buf, "  store i64 0, ptr {ip}");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{lp}:");
                let iv = self.reg();
                let cmp = self.reg();
                let _ = writeln!(buf, "  {iv} = load i64, ptr {ip}");
                let _ = writeln!(buf, "  {cmp} = icmp slt i64 {iv}, {len}");
                let _ = writeln!(buf, "  br i1 {cmp}, label %{bd}, label %{end}");
                let _ = writeln!(buf, "{bd}:");
                let gt0 = self.reg();
                let _ = writeln!(buf, "  {gt0} = icmp sgt i64 {iv}, 0");
                let _ = writeln!(buf, "  br i1 {gt0}, label %{c_y}, label %{c_n}");
                let _ = writeln!(buf, "{c_y}:");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {cm})");
                let _ = writeln!(buf, "  br label %{c_n}");
                let _ = writeln!(buf, "{c_n}:");
                let data = self.reg();
                let ep = self.reg();
                let ev = self.reg();
                let _ = writeln!(buf, "  {data} = call ptr @cune_arr_data(ptr {val})");
                let _ = writeln!(buf, "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {iv}", inner.ir_ty());
                let _ = writeln!(buf, "  {ev} = load {}, ptr {ep}", inner.ir_ty());
                self.emit_json_write_val(buf, &ev, inner);
                let nxt = self.reg();
                let _ = writeln!(buf, "  {nxt} = add i64 {iv}, 1");
                let _ = writeln!(buf, "  store i64 {nxt}, ptr {ip}");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{end}:");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {rb})");
            }
            _ => {
                let ns = self.emit_str_ptr("null");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {ns})");
            }
        }
    }

    fn emit_res_err(&mut self, buf: &mut String, msg_ptr: &str, obj: Option<&str>, parser: Option<&str>) {
        if let Some(o) = obj {
            let _ = writeln!(buf, "  call void @cune_release(ptr {o})");
        }
        if let Some(p) = parser {
            let _ = writeln!(buf, "  call void @cune_parser_free(ptr {p})");
        }
        let e = self.reg();
        let r = self.reg();
        let _ = writeln!(buf, "  {e} = insertvalue %CuneError zeroinitializer, ptr {msg_ptr}, 0");
        let _ = writeln!(buf, "  {r} = insertvalue %CuneRes_ptr zeroinitializer, %CuneError {e}, 2");
        let _ = writeln!(buf, "  ret %CuneRes_ptr {r}");
    }

    fn emit_json_read_helper(&mut self, c: &ClassDecl) {
        let cn = c.name.clone();
        let size = self.class_sizes[&cn];
        let fields: Vec<FieldDecl> = c
            .header_fields
            .iter()
            .chain(c.body_fields.iter())
            .filter(|f| f.is_pub)
            .cloned()
            .collect();

        let mut s = String::new();
        let _ = writeln!(s, "define %CuneRes_ptr @{cn}_json_read(ptr %input, i1 %strict) {{");
        let _ = writeln!(s, "entry:");
        let p = self.reg();
        let okp = self.reg();
        let _ = writeln!(s, "  {p} = call ptr @cune_parser_new(ptr %input)");
        let _ = writeln!(s, "  {okp} = alloca i1");
        let st = self.reg();
        let _ = writeln!(s, "  {st} = call i1 @cune_json_expect_obj_start(ptr {p})");
        let _ = writeln!(s, "  br i1 {st}, label %init, label %bad_obj");
        let _ = writeln!(s, "bad_obj:");
        let msg_obj = self.emit_str_ptr("expected JSON object");
        self.emit_res_err(&mut s, &msg_obj, None, Some(&p));

        let _ = writeln!(s, "init:");
        let obj = self.reg();
        let _ = writeln!(s, "  {obj} = call ptr @cune_alloc_obj(i64 {size}, ptr @{cn}_DESC)");
        let mut seen = Vec::new();
        let mut seen_c = Vec::new();
        let mut seen_s = Vec::new();
        for f in &fields {
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let sp = self.reg();
            let scp = self.reg();
            let ssp = self.reg();
            let _ = writeln!(s, "  {sp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {sp}");
            let _ = writeln!(s, "  {scp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {scp}");
            let _ = writeln!(s, "  {ssp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {ssp}");
            seen.push(sp);
            seen_c.push(scp);
            seen_s.push(ssp);
            if let Some(def) = &f.default {
                let fp = self.reg();
                let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
                self.emit_default_value(&mut s, &fp, &ty, def);
            }
        }
        let _ = writeln!(s, "  br label %loop");
        let _ = writeln!(s, "loop:");
        let at_end = self.reg();
        let _ = writeln!(s, "  {at_end} = call i1 @cune_json_at_obj_end(ptr {p})");
        let _ = writeln!(s, "  br i1 {at_end}, label %done, label %read_key");
        let _ = writeln!(s, "read_key:");
        let key = self.reg();
        let kok = self.reg();
        let _ = writeln!(s, "  {key} = call ptr @cune_json_parse_str(ptr {p}, ptr {okp})");
        let _ = writeln!(s, "  {kok} = load i1, ptr {okp}");
        let _ = writeln!(s, "  br i1 {kok}, label %read_col, label %bad_key");
        let _ = writeln!(s, "bad_key:");
        let mk = self.emit_str_ptr("invalid JSON key");
        self.emit_res_err(&mut s, &mk, Some(&obj), Some(&p));
        let _ = writeln!(s, "read_col:");
        let cok = self.reg();
        let _ = writeln!(s, "  {cok} = call i1 @cune_json_expect_colon(ptr {p})");
        let _ = writeln!(s, "  br i1 {cok}, label %dispatch_0, label %bad_col");
        let _ = writeln!(s, "bad_col:");
        let mc = self.emit_str_ptr("expected ':'");
        self.emit_res_err(&mut s, &mc, Some(&obj), Some(&p));

        for (fi, f) in fields.iter().enumerate() {
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let _ = writeln!(s, "dispatch_{fi}:");
            let next_lbl = if fi + 1 < fields.len() { format!("dispatch_{}", fi + 1) } else { "unmatched".into() };
            let match_lbl = self.lbl("fmatch");
            if let Some(alias) = &f.alias {
                let ap = self.emit_str_ptr(alias);
                let eq = self.reg();
                let _ = writeln!(s, "  {eq} = call i1 @cune_str_eq(ptr {key}, ptr {ap})");
                let _ = writeln!(s, "  br i1 {eq}, label %{match_lbl}, label %{next_lbl}");
            } else {
                let snake = Self::camel_to_snake(&f.name);
                let cp = self.emit_str_ptr(&f.name);
                let eqc = self.reg();
                let _ = writeln!(s, "  {eqc} = call i1 @cune_str_eq(ptr {key}, ptr {cp})");
                if snake != f.name {
                    let sp = self.emit_str_ptr(&snake);
                    let eqs = self.reg();
                    let any = self.reg();
                    let dup_chk = self.lbl("dup_chk");
                    let dup_err = self.lbl("dup_err");
                    let _ = writeln!(s, "  {eqs} = call i1 @cune_str_eq(ptr {key}, ptr {sp})");
                    let _ = writeln!(s, "  {any} = or i1 {eqc}, {eqs}");
                    let _ = writeln!(s, "  br i1 {any}, label %{dup_chk}, label %{next_lbl}");
                    let _ = writeln!(s, "{dup_chk}:");
                    let sc_y = self.lbl("sc_y");
                    let sc_n = self.lbl("sc_n");
                    let sc_d = self.lbl("sc_d");
                    let _ = writeln!(s, "  br i1 {eqc}, label %{sc_y}, label %{sc_n}");
                    let _ = writeln!(s, "{sc_y}:");
                    let _ = writeln!(s, "  store i1 true, ptr {}", seen_c[fi]);
                    let _ = writeln!(s, "  br label %{sc_d}");
                    let _ = writeln!(s, "{sc_n}:");
                    let _ = writeln!(s, "  store i1 true, ptr {}", seen_s[fi]);
                    let _ = writeln!(s, "  br label %{sc_d}");
                    let _ = writeln!(s, "{sc_d}:");
                    let vc = self.reg();
                    let vs = self.reg();
                    let both = self.reg();
                    let _ = writeln!(s, "  {vc} = load i1, ptr {}", seen_c[fi]);
                    let _ = writeln!(s, "  {vs} = load i1, ptr {}", seen_s[fi]);
                    let _ = writeln!(s, "  {both} = and i1 {vc}, {vs}");
                    let _ = writeln!(s, "  br i1 {both}, label %{dup_err}, label %{match_lbl}");
                    let _ = writeln!(s, "{dup_err}:");
                    let md = self.emit_str_ptr("duplicate key: both camelCase and snake_case present");
                    self.emit_res_err(&mut s, &md, Some(&obj), Some(&p));
                } else {
                    let _ = writeln!(s, "  br i1 {eqc}, label %{match_lbl}, label %{next_lbl}");
                }
            }
            let _ = writeln!(s, "{match_lbl}:");
            let _ = writeln!(s, "  store i1 true, ptr {}", seen[fi]);
            let fp = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
            let is_null = self.reg();
            let _ = writeln!(s, "  {is_null} = call i1 @cune_json_consume_null(ptr {p})");
            match ty {
                LTy::Opt(inner) => {
                    let ny = self.lbl("opt_null");
                    let nn = self.lbl("opt_val");
                    let _ = writeln!(s, "  br i1 {is_null}, label %{ny}, label %{nn}");
                    let _ = writeln!(s, "{ny}:");
                    let _ = writeln!(s, "  store {} zeroinitializer, ptr {fp}", LTy::Opt(inner.clone()).ir_ty());
                    let _ = writeln!(s, "  br label %loop");
                    let _ = writeln!(s, "{nn}:");
                    let tmp = self.reg();
                    let _ = writeln!(s, "  {tmp} = alloca {}", inner.ir_ty());
                    self.emit_json_parse_into(&mut s, &p, &okp, &tmp, &inner, &obj);
                    let iv = self.reg();
                    let o1 = self.reg();
                    let o2 = self.reg();
                    let opt_ir = LTy::Opt(inner.clone()).ir_ty();
                    let _ = writeln!(s, "  {iv} = load {}, ptr {tmp}", inner.ir_ty());
                    let _ = writeln!(s, "  {o1} = insertvalue {opt_ir} zeroinitializer, i1 true, 0");
                    let _ = writeln!(s, "  {o2} = insertvalue {opt_ir} {o1}, {} {iv}, 1", inner.ir_ty());
                    let _ = writeln!(s, "  store {opt_ir} {o2}, ptr {fp}");
                }
                _ => {
                    let ny = self.lbl("nonnull_err");
                    let nn = self.lbl("nonnull_ok");
                    let _ = writeln!(s, "  br i1 {is_null}, label %{ny}, label %{nn}");
                    let _ = writeln!(s, "{ny}:");
                    let mn = self.emit_str_ptr(&format!("null not allowed for non-optional field '{}'", f.name));
                    self.emit_res_err(&mut s, &mn, Some(&obj), Some(&p));
                    let _ = writeln!(s, "{nn}:");
                    self.emit_json_parse_into(&mut s, &p, &okp, &fp, &ty, &obj);
                }
            }
            let _ = writeln!(s, "  br label %loop");
        }

        if fields.is_empty() {
            let _ = writeln!(s, "dispatch_0:");
            let _ = writeln!(s, "  br label %unmatched");
        }
        let _ = writeln!(s, "unmatched:");
        let _ = writeln!(s, "  br i1 %strict, label %strict_err, label %skip_val");
        let _ = writeln!(s, "strict_err:");
        let ms = self.emit_str_ptr("unexpected key in strict JSON mode");
        self.emit_res_err(&mut s, &ms, Some(&obj), Some(&p));
        let _ = writeln!(s, "skip_val:");
        let sv = self.reg();
        let sok = self.reg();
        let _ = writeln!(s, "  {sv} = call ptr @cune_json_skip_value(ptr {p}, ptr {okp})");
        let _ = writeln!(s, "  {sok} = load i1, ptr {okp}");
        let _ = writeln!(s, "  br i1 {sok}, label %loop, label %bad_val");
        let _ = writeln!(s, "bad_val:");
        let mv = self.emit_str_ptr("invalid JSON value");
        self.emit_res_err(&mut s, &mv, Some(&obj), Some(&p));

        let _ = writeln!(s, "done:");
        for (fi, f) in fields.iter().enumerate() {
            let (_, ty) = self.class_field_idx[&cn][&f.name].clone();
            if f.default.is_none() && !matches!(ty, LTy::Opt(_)) {
                let sv = self.reg();
                let ml = self.lbl("miss_err");
                let ok_l = self.lbl("miss_ok");
                let _ = writeln!(s, "  {sv} = load i1, ptr {}", seen[fi]);
                let _ = writeln!(s, "  br i1 {sv}, label %{ok_l}, label %{ml}");
                let _ = writeln!(s, "{ml}:");
                let mm = self.emit_str_ptr(&format!("missing required field '{}'", f.name));
                self.emit_res_err(&mut s, &mm, Some(&obj), Some(&p));
                let _ = writeln!(s, "{ok_l}:");
            }
        }
        let _ = writeln!(s, "  call void @cune_parser_free(ptr {p})");
        let r1 = self.reg();
        let r2 = self.reg();
        let _ = writeln!(s, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
        let _ = writeln!(s, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {obj}, 1");
        let _ = writeln!(s, "  ret %CuneRes_ptr {r2}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    fn emit_json_parse_into(
        &mut self,
        buf: &mut String,
        p: &str,
        okp: &str,
        dst: &str,
        ty: &LTy,
        obj: &str,
    ) {
        let ok_l = self.lbl("jp_ok");
        let fl_l = self.lbl("jp_fl");
        match ty {
            LTy::Int => {
                let v = self.reg();
                let ok = self.reg();
                let _ = writeln!(buf, "  {v} = call i64 @cune_json_parse_int(ptr {p}, ptr {okp})");
                let _ = writeln!(buf, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(buf, "  br i1 {ok}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("expected int");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let _ = writeln!(buf, "  store i64 {v}, ptr {dst}");
            }
            LTy::Float => {
                let v = self.reg();
                let ok = self.reg();
                let _ = writeln!(buf, "  {v} = call double @cune_json_parse_float(ptr {p}, ptr {okp})");
                let _ = writeln!(buf, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(buf, "  br i1 {ok}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("expected float");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let _ = writeln!(buf, "  store double {v}, ptr {dst}");
            }
            LTy::Bool => {
                let v = self.reg();
                let ok = self.reg();
                let _ = writeln!(buf, "  {v} = call i1 @cune_json_parse_bool(ptr {p}, ptr {okp})");
                let _ = writeln!(buf, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(buf, "  br i1 {ok}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("expected bool");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let _ = writeln!(buf, "  store i1 {v}, ptr {dst}");
            }
            LTy::Str => {
                let v = self.reg();
                let ok = self.reg();
                let _ = writeln!(buf, "  {v} = call ptr @cune_json_parse_str(ptr {p}, ptr {okp})");
                let _ = writeln!(buf, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(buf, "  br i1 {ok}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("expected string");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let _ = writeln!(buf, "  store ptr {v}, ptr {dst}");
            }
            LTy::Class(sub) => {
                let sub_s = self.reg();
                let sok = self.reg();
                let sr = self.reg();
                let rok = self.reg();
                let sv = self.reg();
                let fl2 = self.lbl("sub_fl");
                let ok2 = self.lbl("sub_ok");
                let _ = writeln!(buf, "  {sub_s} = call ptr @cune_json_skip_value(ptr {p}, ptr {okp})");
                let _ = writeln!(buf, "  {sok} = load i1, ptr {okp}");
                let _ = writeln!(buf, "  br i1 {sok}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("invalid nested object");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let _ = writeln!(buf, "  {sr} = call %CuneRes_ptr @{sub}_json_read(ptr {sub_s}, i1 false)");
                let _ = writeln!(buf, "  {rok} = extractvalue %CuneRes_ptr {sr}, 0");
                let _ = writeln!(buf, "  br i1 {rok}, label %{ok2}, label %{fl2}");
                let _ = writeln!(buf, "{fl2}:");
                let e = self.reg();
                let _ = writeln!(buf, "  {e} = extractvalue %CuneRes_ptr {sr}, 2");
                let _ = writeln!(buf, "  call void @cune_release(ptr {obj})");
                let _ = writeln!(buf, "  call void @cune_parser_free(ptr {p})");
                let rf = self.reg();
                let _ = writeln!(buf, "  {rf} = insertvalue %CuneRes_ptr zeroinitializer, %CuneError {e}, 2");
                let _ = writeln!(buf, "  ret %CuneRes_ptr {rf}");
                let _ = writeln!(buf, "{ok2}:");
                let _ = writeln!(buf, "  {sv} = extractvalue %CuneRes_ptr {sr}, 1");
                let _ = writeln!(buf, "  call void @cune_link_field(ptr {dst}, ptr {sv})");
                let _ = writeln!(buf, "  call void @cune_release(ptr {sv})");
            }
            LTy::Array(inner) => {
                let st = self.reg();
                let lp = self.lbl("ja_lp");
                let bd = self.lbl("ja_bd");
                let end = self.lbl("ja_end");
                let _ = writeln!(buf, "  {st} = call i1 @cune_json_expect_arr_start(ptr {p})");
                let _ = writeln!(buf, "  br i1 {st}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("expected array");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let arr = self.reg();
                let _ = writeln!(buf, "  {arr} = call ptr @cune_arr_new(i64 {})", inner.size_bytes());
                let _ = writeln!(buf, "  store ptr {arr}, ptr {dst}");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{lp}:");
                let ae = self.reg();
                let _ = writeln!(buf, "  {ae} = call i1 @cune_json_at_arr_end(ptr {p})");
                let _ = writeln!(buf, "  br i1 {ae}, label %{end}, label %{bd}");
                let _ = writeln!(buf, "{bd}:");
                let tmp = self.reg();
                let _ = writeln!(buf, "  {tmp} = alloca {}", inner.ir_ty());
                self.emit_json_parse_into(buf, p, okp, &tmp, inner, obj);
                let _ = writeln!(buf, "  call void @cune_arr_push_raw(ptr {arr}, ptr {tmp})");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{end}:");
            }
            _ => {
                let sv = self.reg();
                let _ = writeln!(buf, "  {sv} = call ptr @cune_json_skip_value(ptr {p}, ptr {okp})");
            }
        }
    }

    fn emit_toml_read_helper(&mut self, c: &ClassDecl) {
        let cn = c.name.clone();
        let size = self.class_sizes[&cn];
        let fields: Vec<FieldDecl> = c
            .header_fields
            .iter()
            .chain(c.body_fields.iter())
            .filter(|f| f.is_pub)
            .cloned()
            .collect();

        let mut s = String::new();
        let _ = writeln!(s, "define %CuneRes_ptr @{cn}_toml_read(ptr %input, i1 %strict) {{");
        let _ = writeln!(s, "entry:");
        let p = self.reg();
        let okp = self.reg();
        let obj = self.reg();
        let _ = writeln!(s, "  {p} = call ptr @cune_parser_new(ptr %input)");
        let _ = writeln!(s, "  {okp} = alloca i1");
        let _ = writeln!(s, "  {obj} = call ptr @cune_alloc_obj(i64 {size}, ptr @{cn}_DESC)");
        let mut seen = Vec::new();
        let mut seen_c = Vec::new();
        let mut seen_s = Vec::new();
        for f in &fields {
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let sp = self.reg();
            let scp = self.reg();
            let ssp = self.reg();
            let _ = writeln!(s, "  {sp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {sp}");
            let _ = writeln!(s, "  {scp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {scp}");
            let _ = writeln!(s, "  {ssp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {ssp}");
            seen.push(sp);
            seen_c.push(scp);
            seen_s.push(ssp);
            if let Some(def) = &f.default {
                let fp = self.reg();
                let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
                self.emit_default_value(&mut s, &fp, &ty, def);
            }
        }
        let _ = writeln!(s, "  br label %loop");
        let _ = writeln!(s, "loop:");
        let key = self.reg();
        let kok = self.reg();
        let _ = writeln!(s, "  {key} = call ptr @cune_toml_next_key(ptr {p}, ptr {okp})");
        let _ = writeln!(s, "  {kok} = load i1, ptr {okp}");
        let _ = writeln!(s, "  br i1 {kok}, label %chk_eof, label %bad_key");
        let _ = writeln!(s, "bad_key:");
        let mk = self.emit_str_ptr("invalid TOML key");
        self.emit_res_err(&mut s, &mk, Some(&obj), Some(&p));
        let _ = writeln!(s, "chk_eof:");
        let is_e = self.reg();
        let _ = writeln!(s, "  {is_e} = icmp eq ptr {key}, null");
        let _ = writeln!(s, "  br i1 {is_e}, label %done, label %dispatch_0");

        for (fi, f) in fields.iter().enumerate() {
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let _ = writeln!(s, "dispatch_{fi}:");
            let next_lbl = if fi + 1 < fields.len() { format!("dispatch_{}", fi + 1) } else { "unmatched".into() };
            let match_lbl = self.lbl("tmatch");
            if let Some(alias) = &f.alias {
                let ap = self.emit_str_ptr(alias);
                let eq = self.reg();
                let _ = writeln!(s, "  {eq} = call i1 @cune_str_eq(ptr {key}, ptr {ap})");
                let _ = writeln!(s, "  br i1 {eq}, label %{match_lbl}, label %{next_lbl}");
            } else {
                let snake = Self::camel_to_snake(&f.name);
                let cp = self.emit_str_ptr(&f.name);
                let eqc = self.reg();
                let _ = writeln!(s, "  {eqc} = call i1 @cune_str_eq(ptr {key}, ptr {cp})");
                if snake != f.name {
                    let sp = self.emit_str_ptr(&snake);
                    let eqs = self.reg();
                    let any = self.reg();
                    let _ = writeln!(s, "  {eqs} = call i1 @cune_str_eq(ptr {key}, ptr {sp})");
                    let _ = writeln!(s, "  {any} = or i1 {eqc}, {eqs}");
                    let _ = writeln!(s, "  br i1 {any}, label %{match_lbl}, label %{next_lbl}");
                } else {
                    let _ = writeln!(s, "  br i1 {eqc}, label %{match_lbl}, label %{next_lbl}");
                }
            }
            let _ = writeln!(s, "{match_lbl}:");
            let _ = writeln!(s, "  store i1 true, ptr {}", seen[fi]);
            let fp = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
            self.emit_json_parse_into(&mut s, &p, &okp, &fp, &ty, &obj);
            let _ = writeln!(s, "  call void @cune_toml_skip_line(ptr {p})");
            let _ = writeln!(s, "  br label %loop");
        }
        if fields.is_empty() {
            let _ = writeln!(s, "dispatch_0:");
            let _ = writeln!(s, "  br label %unmatched");
        }
        let _ = writeln!(s, "unmatched:");
        let _ = writeln!(s, "  br i1 %strict, label %strict_err, label %skip");
        let _ = writeln!(s, "strict_err:");
        let ms = self.emit_str_ptr("unexpected key in strict TOML mode");
        self.emit_res_err(&mut s, &ms, Some(&obj), Some(&p));
        let _ = writeln!(s, "skip:");
        let _ = writeln!(s, "  call void @cune_toml_skip_line(ptr {p})");
        let _ = writeln!(s, "  br label %loop");
        let _ = writeln!(s, "done:");
        for (fi, f) in fields.iter().enumerate() {
            let (_, ty) = self.class_field_idx[&cn][&f.name].clone();
            if f.default.is_none() && !matches!(ty, LTy::Opt(_)) {
                let sv = self.reg();
                let ml = self.lbl("tmiss");
                let ok_l = self.lbl("tok");
                let _ = writeln!(s, "  {sv} = load i1, ptr {}", seen[fi]);
                let _ = writeln!(s, "  br i1 {sv}, label %{ok_l}, label %{ml}");
                let _ = writeln!(s, "{ml}:");
                let mm = self.emit_str_ptr(&format!("missing required field '{}'", f.name));
                self.emit_res_err(&mut s, &mm, Some(&obj), Some(&p));
                let _ = writeln!(s, "{ok_l}:");
            }
        }
        let _ = writeln!(s, "  call void @cune_parser_free(ptr {p})");
        let r1 = self.reg();
        let r2 = self.reg();
        let _ = writeln!(s, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
        let _ = writeln!(s, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {obj}, 1");
        let _ = writeln!(s, "  ret %CuneRes_ptr {r2}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    fn emit_csv_read_helper(&mut self, c: &ClassDecl) {
        let cn = c.name.clone();
        let size = self.class_sizes[&cn];
        let fields: Vec<FieldDecl> = c
            .header_fields
            .iter()
            .chain(c.body_fields.iter())
            .filter(|f| f.is_pub)
            .cloned()
            .collect();

        let mut s = String::new();
        let _ = writeln!(s, "define %CuneRes_ptr @{cn}_csv_read(ptr %input) {{");
        let _ = writeln!(s, "entry:");
        let p = self.reg();
        let okp = self.reg();
        let rows = self.reg();
        let _ = writeln!(s, "  {p} = call ptr @cune_parser_new(ptr %input)");
        let _ = writeln!(s, "  {okp} = alloca i1");
        let _ = writeln!(s, "  {rows} = call ptr @cune_arr_new_obj()");
        let hdr = self.reg();
        let hok = self.reg();
        let _ = writeln!(s, "  {hdr} = call ptr @cune_csv_parse_row(ptr {p}, ptr {okp})");
        let _ = writeln!(s, "  {hok} = load i1, ptr {okp}");
        let _ = writeln!(s, "  br i1 {hok}, label %hdr_ok, label %bad_hdr");
        let _ = writeln!(s, "bad_hdr:");
        let _ = writeln!(s, "  call void @cune_arr_free(ptr {rows})");
        let mh = self.emit_str_ptr("invalid CSV header");
        self.emit_res_err(&mut s, &mh, None, Some(&p));
        let _ = writeln!(s, "hdr_ok:");
        let h_null = self.reg();
        let _ = writeln!(s, "  {h_null} = icmp eq ptr {hdr}, null");
        let _ = writeln!(s, "  br i1 {h_null}, label %ret_ok, label %map_hdr");

        let _ = writeln!(s, "map_hdr:");
        let cmap = self.reg();
        let hlen = self.reg();
        let hdata = self.reg();
        let _ = writeln!(s, "  {cmap} = alloca [64 x i64]");
        let _ = writeln!(s, "  {hlen} = call i64 @cune_arr_len(ptr {hdr})");
        let _ = writeln!(s, "  {hdata} = call ptr @cune_arr_data(ptr {hdr})");
        let mut col_idx = Vec::new();
        for _f in &fields {
            let cp = self.reg();
            let _ = writeln!(s, "  {cp} = alloca i64");
            let _ = writeln!(s, "  store i64 -1, ptr {cp}");
            col_idx.push(cp);
        }
        let hi = self.reg();
        let _ = writeln!(s, "  {hi} = alloca i64");
        let _ = writeln!(s, "  store i64 0, ptr {hi}");
        let _ = writeln!(s, "  br label %hlp");
        let _ = writeln!(s, "hlp:");
        let hiv = self.reg();
        let hcmp = self.reg();
        let _ = writeln!(s, "  {hiv} = load i64, ptr {hi}");
        let _ = writeln!(s, "  {hcmp} = icmp slt i64 {hiv}, {hlen}");
        let _ = writeln!(s, "  br i1 {hcmp}, label %hbd, label %hend");
        let _ = writeln!(s, "hbd:");
        let hep = self.reg();
        let hstr = self.reg();
        let _ = writeln!(s, "  {hep} = getelementptr inbounds ptr, ptr {hdata}, i64 {hiv}");
        let _ = writeln!(s, "  {hstr} = load ptr, ptr {hep}");
        for (fi, f) in fields.iter().enumerate() {
            let w = self.emit_str_ptr(f.alias.as_deref().unwrap_or(&f.name));
            let eq = self.reg();
            let my = self.lbl("hmatch");
            let mn = self.lbl("hnext");
            let _ = writeln!(s, "  {eq} = call i1 @cune_str_eq(ptr {hstr}, ptr {w})");
            let _ = writeln!(s, "  br i1 {eq}, label %{my}, label %{mn}");
            let _ = writeln!(s, "{my}:");
            let _ = writeln!(s, "  store i64 {hiv}, ptr {}", col_idx[fi]);
            let _ = writeln!(s, "  br label %{mn}");
            let _ = writeln!(s, "{mn}:");
        }
        let hn = self.reg();
        let _ = writeln!(s, "  {hn} = add i64 {hiv}, 1");
        let _ = writeln!(s, "  store i64 {hn}, ptr {hi}");
        let _ = writeln!(s, "  br label %hlp");
        let _ = writeln!(s, "hend:");
        let _ = writeln!(s, "  call void @cune_arr_free(ptr {hdr})");
        let _ = writeln!(s, "  br label %row_lp");

        let _ = writeln!(s, "row_lp:");
        let row = self.reg();
        let rok = self.reg();
        let _ = writeln!(s, "  {row} = call ptr @cune_csv_parse_row(ptr {p}, ptr {okp})");
        let _ = writeln!(s, "  {rok} = load i1, ptr {okp}");
        let _ = writeln!(s, "  br i1 {rok}, label %row_chk, label %bad_row");
        let _ = writeln!(s, "bad_row:");
        let _ = writeln!(s, "  call void @cune_arr_free(ptr {rows})");
        let mr = self.emit_str_ptr("invalid CSV row");
        self.emit_res_err(&mut s, &mr, None, Some(&p));
        let _ = writeln!(s, "row_chk:");
        let r_null = self.reg();
        let _ = writeln!(s, "  {r_null} = icmp eq ptr {row}, null");
        let _ = writeln!(s, "  br i1 {r_null}, label %ret_ok, label %row_bd");
        let _ = writeln!(s, "row_bd:");
        let obj = self.reg();
        let rlen = self.reg();
        let rdata = self.reg();
        let _ = writeln!(s, "  {obj} = call ptr @cune_alloc_obj(i64 {size}, ptr @{cn}_DESC)");
        let _ = writeln!(s, "  {rlen} = call i64 @cune_arr_len(ptr {row})");
        let _ = writeln!(s, "  {rdata} = call ptr @cune_arr_data(ptr {row})");
        for (fi, f) in fields.iter().enumerate() {
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let fp = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
            let ci = self.reg();
            let ge0 = self.reg();
            let ltr = self.reg();
            let inb = self.reg();
            let cy = self.lbl("cf_y");
            let cn_l = self.lbl("cf_n");
            let _ = writeln!(s, "  {ci} = load i64, ptr {}", col_idx[fi]);
            let _ = writeln!(s, "  {ge0} = icmp sge i64 {ci}, 0");
            let _ = writeln!(s, "  {ltr} = icmp slt i64 {ci}, {rlen}");
            let _ = writeln!(s, "  {inb} = and i1 {ge0}, {ltr}");
            let _ = writeln!(s, "  br i1 {inb}, label %{cy}, label %{cn_l}");
            let _ = writeln!(s, "{cy}:");
            let cep = self.reg();
            let cell = self.reg();
            let _ = writeln!(s, "  {cep} = getelementptr inbounds ptr, ptr {rdata}, i64 {ci}");
            let _ = writeln!(s, "  {cell} = load ptr, ptr {cep}");
            match ty {
                LTy::Int => {
                    let tp = self.reg();
                    let v = self.reg();
                    let _ = writeln!(s, "  {tp} = alloca i1");
                    let _ = writeln!(s, "  {v} = call i64 @cune_parse_int_raw(ptr {cell}, ptr {tp})");
                    let _ = writeln!(s, "  store i64 {v}, ptr {fp}");
                }
                LTy::Float => {
                    let tp = self.reg();
                    let v = self.reg();
                    let _ = writeln!(s, "  {tp} = alloca i1");
                    let _ = writeln!(s, "  {v} = call double @cune_parse_float_raw(ptr {cell}, ptr {tp})");
                    let _ = writeln!(s, "  store double {v}, ptr {fp}");
                }
                LTy::Bool => {
                    let ts = self.emit_str_ptr("true");
                    let v = self.reg();
                    let _ = writeln!(s, "  {v} = call i1 @cune_str_eq(ptr {cell}, ptr {ts})");
                    let _ = writeln!(s, "  store i1 {v}, ptr {fp}");
                }
                LTy::Str => {
                    let _ = writeln!(s, "  store ptr {cell}, ptr {fp}");
                }
                _ => {}
            }
            let _ = writeln!(s, "  br label %{cn_l}");
            let _ = writeln!(s, "{cn_l}:");
        }
        let otmp = self.reg();
        let _ = writeln!(s, "  {otmp} = alloca ptr");
        let _ = writeln!(s, "  store ptr {obj}, ptr {otmp}");
        let _ = writeln!(s, "  call void @cune_arr_push_raw(ptr {rows}, ptr {otmp})");
        let _ = writeln!(s, "  call void @cune_arr_free(ptr {row})");
        let _ = writeln!(s, "  br label %row_lp");

        let _ = writeln!(s, "ret_ok:");
        let _ = writeln!(s, "  call void @cune_parser_free(ptr {p})");
        let r1 = self.reg();
        let r2 = self.reg();
        let _ = writeln!(s, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
        let _ = writeln!(s, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {rows}, 1");
        let _ = writeln!(s, "  ret %CuneRes_ptr {r2}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    fn emit_csv_write_helper(&mut self, c: &ClassDecl) {
        let cn = c.name.clone();
        let fields: Vec<FieldDecl> = c
            .header_fields
            .iter()
            .chain(c.body_fields.iter())
            .filter(|f| f.is_pub)
            .cloned()
            .collect();
        let comma = self.emit_str_ptr(",");
        let nl = self.emit_str_ptr("\n");

        let mut s = String::new();
        let _ = writeln!(s, "define %CuneRes_ptr @{cn}_csv_write(ptr %rows) {{");
        let _ = writeln!(s, "entry:");
        let sb = self.reg();
        let _ = writeln!(s, "  {sb} = call ptr @cune_sb_new()");
        for (i, f) in fields.iter().enumerate() {
            if i > 0 {
                let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {comma})");
            }
            let w = self.emit_str_ptr(f.alias.as_deref().unwrap_or(&f.name));
            let _ = writeln!(s, "  call void @cune_sb_push_csv_field(ptr {sb}, ptr {w})");
        }
        let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {nl})");
        let len = self.reg();
        let data = self.reg();
        let ip = self.reg();
        let _ = writeln!(s, "  {len} = call i64 @cune_arr_len(ptr %rows)");
        let _ = writeln!(s, "  {data} = call ptr @cune_arr_data(ptr %rows)");
        let _ = writeln!(s, "  {ip} = alloca i64");
        let _ = writeln!(s, "  store i64 0, ptr {ip}");
        let _ = writeln!(s, "  br label %lp");
        let _ = writeln!(s, "lp:");
        let iv = self.reg();
        let cmp = self.reg();
        let _ = writeln!(s, "  {iv} = load i64, ptr {ip}");
        let _ = writeln!(s, "  {cmp} = icmp slt i64 {iv}, {len}");
        let _ = writeln!(s, "  br i1 {cmp}, label %bd, label %end");
        let _ = writeln!(s, "bd:");
        let rp = self.reg();
        let obj = self.reg();
        let _ = writeln!(s, "  {rp} = getelementptr inbounds ptr, ptr {data}, i64 {iv}");
        let _ = writeln!(s, "  {obj} = load ptr, ptr {rp}");
        for (i, f) in fields.iter().enumerate() {
            if i > 0 {
                let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {comma})");
            }
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let fp = self.reg();
            let fv = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
            let _ = writeln!(s, "  {fv} = load {}, ptr {fp}", ty.ir_ty());
            match ty {
                LTy::Int => {
                    let t = self.reg();
                    let _ = writeln!(s, "  {t} = call ptr @cune_fmt_int(i64 {fv})");
                    let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {t})");
                }
                LTy::Float => {
                    let t = self.reg();
                    let _ = writeln!(s, "  {t} = call ptr @cune_fmt_float(double {fv})");
                    let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {t})");
                }
                LTy::Bool => {
                    let t = self.reg();
                    let _ = writeln!(s, "  {t} = call ptr @cune_fmt_bool(i1 {fv})");
                    let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {t})");
                }
                LTy::Str => {
                    let _ = writeln!(s, "  call void @cune_sb_push_csv_field(ptr {sb}, ptr {fv})");
                }
                _ => {}
            }
        }
        let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {nl})");
        let nxt = self.reg();
        let _ = writeln!(s, "  {nxt} = add i64 {iv}, 1");
        let _ = writeln!(s, "  store i64 {nxt}, ptr {ip}");
        let _ = writeln!(s, "  br label %lp");
        let _ = writeln!(s, "end:");
        let out = self.reg();
        let r1 = self.reg();
        let r2 = self.reg();
        let _ = writeln!(s, "  {out} = call ptr @cune_sb_take(ptr {sb})");
        let _ = writeln!(s, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
        let _ = writeln!(s, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {out}, 1");
        let _ = writeln!(s, "  ret %CuneRes_ptr {r2}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    fn infer_raw_lty(&self, expr: &Expr) -> LTy {
        match expr {
            Expr::Call { .. } => self.infer_call_raw_lty(expr),
            _ => self.infer_lty(expr),
        }
    }

    fn infer_call_raw_lty(&self, expr: &Expr) -> LTy {
        let Expr::Call { callee, type_args, args, .. } = expr else {
            return LTy::Int;
        };
        // Calling a closure variable: `f(...)` where `f: fn(...) -> T`.
        if let Expr::Ident(n, _) = callee.as_ref() {
            if let Some(slot) = self.lookup_slot(n) {
                if let LTy::Fn { ret, .. } = slot.ty {
                    return *ret;
                }
            }
        }
        if let LTy::Fn { ret, .. } = self.infer_lty(callee) {
            return *ret;
        }
        if let Expr::Field { object, field, .. } = callee.as_ref() {
            if let Expr::Ident(m, _) = object.as_ref() {
                match (m.as_str(), field.as_str()) {
                    ("json", "write") if args.len() >= 2 => return LTy::UnitRes,
                    ("json", "write") | ("csv", "write") | ("fs", "read") => {
                        return LTy::Res(Box::new(LTy::Str));
                    }
                    ("fs", "write") => return LTy::UnitRes,
                    ("sys", "env") => return LTy::Opt(Box::new(LTy::Str)),
                    ("json", "read") | ("toml", "read") => {
                        let inner = type_args.first().map(|te| self.lty(te)).unwrap_or(LTy::Int);
                        return LTy::Res(Box::new(inner));
                    }
                    ("csv", "read") => {
                        let inner = type_args.first().map(|te| self.lty(te)).unwrap_or(LTy::Int);
                        return LTy::Res(Box::new(LTy::Array(Box::new(inner))));
                    }
                    ("gc", "live") if self.allow_internal_builtins => return LTy::Int,
                    ("gc", "sweep") if self.allow_internal_builtins => return LTy::Void,
                    ("sys", "exit") => return LTy::Void,
                    ("fs", "exists") => return LTy::Bool,
                    ("sys", "args") => return LTy::Array(Box::new(LTy::Str)),
                    ("io", "readLine") => return LTy::Opt(Box::new(LTy::Str)),
                    _ => {}
                }
            }
            let ot = self.infer_lty(object);
            if ot == LTy::Path {
                return match field.as_str() {
                    "exists" => LTy::Bool,
                    "readText" => LTy::Res(Box::new(LTy::Str)),
                    "writeText" => LTy::UnitRes,
                    _ => LTy::Void,
                };
            }
            if ot == LTy::File {
                return match field.as_str() {
                    "write" => LTy::UnitRes,
                    _ => LTy::Void,
                };
            }
            if let LTy::Trait(ref tn) = ot {
                if let Some(m) = self.traits.get(tn).and_then(|t| t.methods.iter().find(|m| m.name == *field)) {
                    return self.ret_lty(&m.ret);
                }
            }
            if ot == LTy::Str {
                return match field.as_str() {
                    "len" => LTy::Int,
                    "trim" | "strip" | "upper" | "lower" | "replace" => LTy::Str,
                    "split" => LTy::Array(Box::new(LTy::Str)),
                    _ => LTy::Bool,
                };
            }
            if let LTy::Array(inner) = ot {
                return match field.as_str() {
                    "get" => LTy::Opt(inner),
                    "len" => LTy::Int,
                    "join" => LTy::Str,
                    "sorted" | "filter" => LTy::Array(inner),
                    "map" => {
                        let r = args
                            .first()
                            .map(|a| self.infer_lambda_ret_lty(object, &a.value))
                            .unwrap_or(LTy::Int);
                        LTy::Array(Box::new(r))
                    }
                    "forEach" => LTy::Void,
                    _ => LTy::Void,
                };
            }
            if let LTy::Set(_) = ot {
                return match field.as_str() {
                    "len" => LTy::Int,
                    "remove" | "contains" => LTy::Bool,
                    _ => LTy::Void,
                };
            }
            if let LTy::Map(k, v) = ot {
                return match field.as_str() {
                    "get" => LTy::Opt(v),
                    "len" => LTy::Int,
                    "has" | "remove" => LTy::Bool,
                    "keys" => LTy::Array(k),
                    _ => LTy::Void,
                };
            }
            if let LTy::Chan(inner) = ot {
                return if field == "recv" { LTy::Opt(inner) } else { LTy::Void };
            }
            if let LTy::Class(cn) = ot {
                if let Some(m) = self.classes.get(&cn).and_then(|c| c.methods.iter().find(|m| m.name == *field)) {
                    return self.ret_lty(&m.ret);
                }
            }
        } else if let Expr::Ident(n, _) = callee.as_ref() {
            if let Some(slot) = self.lookup_slot(n) {
                if let LTy::Fn { ret, .. } = slot.ty {
                    return *ret;
                }
            }
            if n == "parseInt" { return LTy::Res(Box::new(LTy::Int)); }
            if n == "parseFloat" { return LTy::Res(Box::new(LTy::Float)); }
            if n == "int" {
                let at = args.first().map(|a| self.infer_lty(&a.value)).unwrap_or(LTy::Str);
                return if matches!(at, LTy::Int | LTy::Float) {
                    LTy::Int
                } else {
                    LTy::Res(Box::new(LTy::Int))
                };
            }
            if n == "float" {
                let at = args.first().map(|a| self.infer_lty(&a.value)).unwrap_or(LTy::Str);
                return if matches!(at, LTy::Int | LTy::Float) {
                    LTy::Float
                } else {
                    LTy::Res(Box::new(LTy::Float))
                };
            }
            if n == "str" { return LTy::Str; }
            if n == "openFile" { return LTy::Res(Box::new(LTy::File)); }
            if n == "spawn" { return LTy::Task; }
            if n == "join" || n == "print" { return LTy::Void; }
            if let Some(f) = self.fns.get(n) {
                return self.ret_lty(&f.ret);
            }
        }
        LTy::Int
    }

    fn infer_lty(&self, expr: &Expr) -> LTy {
        match expr {
            Expr::Int(_, _) => LTy::Int,
            Expr::Float(_, _) => LTy::Float,
            Expr::Bool(_, _) => LTy::Bool,
            Expr::Null(_) => LTy::Class("void".into()),
            Expr::Str(_, _) | Expr::InterpStr(_, _) => LTy::Str,
            Expr::Ident(n, _) => {
                if let Some((_, ty)) = self
                    .extra_types
                    .borrow()
                    .iter()
                    .rev()
                    .find(|(k, _)| k == n)
                {
                    return ty.clone();
                }
                if let Some(s) = self.lookup_slot(n) {
                    s.ty
                } else if let Some(cn) = &self.current_class {
                    self.class_field_idx
                        .get(cn)
                        .and_then(|m| m.get(n))
                        .map(|(_, ty)| ty.clone())
                        .unwrap_or(LTy::Int)
                } else {
                    LTy::Int
                }
            }
            Expr::Array(elems, _) => {
                let inner = elems.first().map(|e| self.infer_lty(e)).unwrap_or(LTy::Int);
                LTy::Array(Box::new(inner))
            }
            Expr::Set(elems, _) => {
                let inner = elems.first().map(|e| self.infer_lty(e)).unwrap_or(LTy::Int);
                LTy::Set(Box::new(inner))
            }
            Expr::Map(entries, _) => {
                let kt = entries.first().map(|(k, _)| self.infer_lty(k)).unwrap_or(LTy::Int);
                let vt = entries.first().map(|(_, v)| self.infer_lty(v)).unwrap_or(LTy::Int);
                LTy::Map(Box::new(kt), Box::new(vt))
            }
            Expr::Index { object, .. } => match self.infer_lty(object) {
                LTy::Array(inner) => *inner,
                _ => LTy::Int,
            },
            Expr::Slice { object, .. } => self.infer_lty(object),
            Expr::New { class_name, .. } if class_name == "Path" => LTy::Path,
            Expr::New { class_name, .. } => LTy::Class(class_name.clone()),
            Expr::Field { object, field, .. } => {
                if let LTy::Class(cn) = self.infer_lty(object) {
                    if let Some((_, ty)) = self.class_field_idx.get(&cn).and_then(|m| m.get(field)) {
                        return ty.clone();
                    }
                }
                if field == "message" {
                    return LTy::Str;
                }
                LTy::Int
            }
            Expr::Unary { op: UnaryOp::Not, .. } => LTy::Bool,
            Expr::Unary { expr: inner, .. } => self.infer_lty(inner),
            Expr::Binary { op, lhs, .. } => match op {
                BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq | BinOp::And | BinOp::Or | BinOp::In => LTy::Bool,
                _ => self.infer_lty(lhs),
            },
            Expr::ChainedCmp { .. } => LTy::Bool,
            Expr::Or { lhs, .. } => match self.infer_raw_lty(lhs) {
                LTy::Opt(i) | LTy::Res(i) => *i,
                other => other,
            },
            Expr::Try { expr, .. } => match self.infer_raw_lty(expr) {
                LTy::Opt(i) | LTy::Res(i) => *i,
                other => other,
            },
            Expr::Switch { arms, .. } => arms.first().map(|a| self.infer_lty(&a.body)).unwrap_or(LTy::Int),
            Expr::Call { .. } => match self.infer_call_raw_lty(expr) {
                LTy::Opt(i) | LTy::Res(i) => *i,
                other => other,
            },
            Expr::Lambda { params, ret, body, is_expr, .. } => {
                let pts: Vec<LTy> = params
                    .iter()
                    .map(|p| p.ty.as_ref().map(|t| self.lty(t)).unwrap_or(LTy::Int))
                    .collect();
                let rt = if let Some(r) = ret {
                    self.lty(r)
                } else {
                    self.infer_lambda_body_ret(params, &pts, body, *is_expr)
                };
                LTy::Fn { params: pts, ret: Box::new(rt) }
            }
            _ => LTy::Int,
        }
    }

    fn is_fresh_arr_expr(e: &Expr) -> bool {
        match e {
            Expr::Array(_, _) | Expr::Slice { .. } => true,
            Expr::Call { callee, .. } => {
                if let Expr::Field { field, .. } = callee.as_ref() {
                    matches!(field.as_str(), "filter" | "map" | "sorted" | "split" | "keys")
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn find_first_return_expr(stmts: &[Stmt]) -> Option<&Expr> {
        for s in stmts {
            match s {
                Stmt::Return(Some(e), _) => return Some(e),
                Stmt::If { then_body, else_body, .. } => {
                    if let Some(e) = Self::find_first_return_expr(then_body) {
                        return Some(e);
                    }
                    if let Some(eb) = else_body {
                        if let Some(e) = Self::find_first_return_expr(eb) {
                            return Some(e);
                        }
                    }
                }
                Stmt::ForIn { body, .. } | Stmt::ForWhile { body, .. } => {
                    if let Some(e) = Self::find_first_return_expr(body) {
                        return Some(e);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn infer_lambda_ret_lty(&self, arr_expr: &Expr, lam: &Expr) -> LTy {
        let elem_ty = match self.infer_lty(arr_expr) {
            LTy::Array(inner) => *inner,
            _ => LTy::Int,
        };
        if let Expr::Lambda {
            params,
            ret,
            body,
            is_expr,
            ..
        } = lam
        {
            if let Some(rt) = ret {
                return self.lty(rt);
            }
            let p_name = params
                .first()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "_".into());
            let p_ty = params
                .first()
                .and_then(|p| p.ty.as_ref())
                .map(|t| self.lty(t))
                .unwrap_or(elem_ty);
            self.extra_types.borrow_mut().push((p_name, p_ty));
            let r = if *is_expr {
                if let Some(Stmt::Expr(e, _)) = body.last() {
                    self.infer_lty(e)
                } else {
                    LTy::Void
                }
            } else if let Some(e) = Self::find_first_return_expr(body) {
                self.infer_lty(e)
            } else {
                LTy::Void
            };
            self.extra_types.borrow_mut().pop();
            r
        } else {
            LTy::Int
        }
    }

    fn camel_to_snake(s: &str) -> String {
        let mut out = String::new();
        for (i, c) in s.chars().enumerate() {
            if c.is_ascii_uppercase() {
                if i > 0 { out.push('_'); }
                out.push(c.to_ascii_lowercase());
            } else {
                out.push(c);
            }
        }
        out
    }

    fn expr_label(&self, e: &Expr) -> String {
        match e {
            Expr::Ident(n, _) => n.clone(),
            Expr::Field { object, field, .. } => format!("{}.{field}", self.expr_label(object)),
            _ => "expr".into(),
        }
    }
}

