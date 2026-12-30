use super::*;

impl LlvmCodegen {
    pub(super) fn emit_extern_fn(&mut self, ef: &ExternFnDecl) {
        let gname = format!("@__ffi_fn_{}", ef.name);
        let _ = writeln!(self.globals, "{gname} = internal global ptr null");
        let lib_p = self.emit_str_ptr(&ef.lib);
        let sym_p = self.emit_str_ptr(&ef.symbol);

        let rt = self.ret_lty(&ef.ret);
        let mut sig_params = Vec::new();
        for (p, _) in ef.params.iter().zip(ef.c_param_tys.iter()) {
            let pt = self.lty(&p.ty);
            sig_params.push(format!("{} %p_{}", pt.ir_ty(), p.name));
        }

        let mut s = String::new();
        let _ = writeln!(s, "define {} @{}({}) {{", rt.ir_ty(), ef.name, sig_params.join(", "));
        let _ = writeln!(s, "entry:");
        let cached = self.reg();
        let is_null = self.reg();
        let fnp_slot = self.reg();
        let _ = writeln!(s, "  {fnp_slot} = alloca ptr");
        let _ = writeln!(s, "  {cached} = load ptr, ptr {gname}");
        let _ = writeln!(s, "  store ptr {cached}, ptr {fnp_slot}");
        let _ = writeln!(s, "  {is_null} = icmp eq ptr {cached}, null");
        let rl = self.lbl("ffi_res");
        let cl = self.lbl("ffi_call");
        let _ = writeln!(s, "  br i1 {is_null}, label %{rl}, label %{cl}");
        let _ = writeln!(s, "{rl}:");
        let loaded = self.reg();
        let _ = writeln!(s, "  {loaded} = call ptr @cune_ffi_sym(ptr {lib_p}, ptr {sym_p})");
        let _ = writeln!(s, "  store ptr {loaded}, ptr {gname}");
        let _ = writeln!(s, "  store ptr {loaded}, ptr {fnp_slot}");
        let _ = writeln!(s, "  br label %{cl}");
        let _ = writeln!(s, "{cl}:");
        let fnp = self.reg();
        let _ = writeln!(s, "  {fnp} = load ptr, ptr {fnp_slot}");

        let mut call_args = Vec::new();
        for (p, cty) in ef.params.iter().zip(ef.c_param_tys.iter()) {
            let pname = format!("%p_{}", p.name);
            let arg_s = match cty.as_str() {
                "i8" | "u8" => {
                    let r = self.reg();
                    let _ = writeln!(s, "  {r} = trunc i64 {pname} to i8");
                    format!("i8 {r}")
                }
                "i16" | "u16" => {
                    let r = self.reg();
                    let _ = writeln!(s, "  {r} = trunc i64 {pname} to i16");
                    format!("i16 {r}")
                }
                "i32" | "u32" => {
                    let r = self.reg();
                    let _ = writeln!(s, "  {r} = trunc i64 {pname} to i32");
                    format!("i32 {r}")
                }
                "i64" => format!("i64 {pname}"),
                "ptr" => {
                    let r = self.reg();
                    let _ = writeln!(s, "  {r} = inttoptr i64 {pname} to ptr");
                    format!("ptr {r}")
                }
                "f32" => {
                    let r = self.reg();
                    let _ = writeln!(s, "  {r} = fptrunc double {pname} to float");
                    format!("float {r}")
                }
                "f64" => format!("double {pname}"),
                "bool" => format!("i1 zeroext {pname}"),
                "str" => format!("ptr {pname}"),
                _ => format!("i64 {pname}"),
            };
            call_args.push(arg_s);
        }

        match ef.c_ret_ty.as_deref() {
            None => {
                let _ = writeln!(s, "  call void {fnp}({})", call_args.join(", "));
                let _ = writeln!(s, "  ret void");
            }
            Some(cty) => {
                let raw = self.reg();
                match cty {
                    "i8" => {
                        let _ = writeln!(s, "  {raw} = call i8 {fnp}({})", call_args.join(", "));
                        let w = self.reg();
                        let _ = writeln!(s, "  {w} = sext i8 {raw} to i64");
                        let _ = writeln!(s, "  ret i64 {w}");
                    }
                    "u8" => {
                        let _ = writeln!(s, "  {raw} = call i8 {fnp}({})", call_args.join(", "));
                        let w = self.reg();
                        let _ = writeln!(s, "  {w} = zext i8 {raw} to i64");
                        let _ = writeln!(s, "  ret i64 {w}");
                    }
                    "i16" => {
                        let _ = writeln!(s, "  {raw} = call i16 {fnp}({})", call_args.join(", "));
                        let w = self.reg();
                        let _ = writeln!(s, "  {w} = sext i16 {raw} to i64");
                        let _ = writeln!(s, "  ret i64 {w}");
                    }
                    "u16" => {
                        let _ = writeln!(s, "  {raw} = call i16 {fnp}({})", call_args.join(", "));
                        let w = self.reg();
                        let _ = writeln!(s, "  {w} = zext i16 {raw} to i64");
                        let _ = writeln!(s, "  ret i64 {w}");
                    }
                    "i32" => {
                        let _ = writeln!(s, "  {raw} = call i32 {fnp}({})", call_args.join(", "));
                        let w = self.reg();
                        let _ = writeln!(s, "  {w} = sext i32 {raw} to i64");
                        let _ = writeln!(s, "  ret i64 {w}");
                    }
                    "u32" => {
                        let _ = writeln!(s, "  {raw} = call i32 {fnp}({})", call_args.join(", "));
                        let w = self.reg();
                        let _ = writeln!(s, "  {w} = zext i32 {raw} to i64");
                        let _ = writeln!(s, "  ret i64 {w}");
                    }
                    "i64" => {
                        let _ = writeln!(s, "  {raw} = call i64 {fnp}({})", call_args.join(", "));
                        let _ = writeln!(s, "  ret i64 {raw}");
                    }
                    "ptr" => {
                        let _ = writeln!(s, "  {raw} = call ptr {fnp}({})", call_args.join(", "));
                        let w = self.reg();
                        let _ = writeln!(s, "  {w} = ptrtoint ptr {raw} to i64");
                        let _ = writeln!(s, "  ret i64 {w}");
                    }
                    "f32" => {
                        let _ = writeln!(s, "  {raw} = call float {fnp}({})", call_args.join(", "));
                        let w = self.reg();
                        let _ = writeln!(s, "  {w} = fpext float {raw} to double");
                        let _ = writeln!(s, "  ret double {w}");
                    }
                    "f64" => {
                        let _ = writeln!(s, "  {raw} = call double {fnp}({})", call_args.join(", "));
                        let _ = writeln!(s, "  ret double {raw}");
                    }
                    "bool" => {
                        let _ = writeln!(s, "  {raw} = call i1 {fnp}({})", call_args.join(", "));
                        let _ = writeln!(s, "  ret i1 {raw}");
                    }
                    "str" => {
                        let _ = writeln!(s, "  {raw} = call ptr {fnp}({})", call_args.join(", "));
                        let addr = self.reg();
                        let copied = self.reg();
                        let _ = writeln!(s, "  {addr} = ptrtoint ptr {raw} to i64");
                        let _ = writeln!(s, "  {copied} = call ptr @cune_ffi_read_cstr(i64 {addr})");
                        let _ = writeln!(s, "  ret ptr {copied}");
                    }
                    _ => {
                        let _ = writeln!(s, "  {raw} = call i64 {fnp}({})", call_args.join(", "));
                        let _ = writeln!(s, "  ret i64 {raw}");
                    }
                }
            }
        }
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    pub(super) fn emit_fn(&mut self, f: &FnDecl, owner: Option<&str>) {
        self.current_fn_ret = f.ret.clone();
        self.is_main = owner.is_none() && f.name == "main";
        self.cur_fn_name = if owner.is_none() && !self.is_main {
            f.name.clone()
        } else {
            String::new()
        };
        self.cur_fn_ro_params = if !self.cur_fn_name.is_empty() {
            f.params
                .iter()
                .enumerate()
                .filter(|(_, p)| !p.is_var && !Self::stmts_mutate_arr_len_or_reassign(&f.body, &p.name))
                .map(|(idx, p)| (p.name.clone(), idx))
                .collect()
        } else {
            Vec::new()
        };
        self.terminated = false;
        self.env.clear();
        self.loop_stack.clear();
        self.grow_str_vars = Self::compute_grow_str_vars(&f.body);
        self.consume_lines_calls = Self::collect_consume_lines_calls(&f.body);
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
            if !self.has_concurrency {
                let _ = writeln!(self.body, "  call void @cune_set_single_threaded()");
            }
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
            let _ = writeln!(self.body, "define internal {} @{fn_name}({}) {{", ret_ty.ir_ty(), params.join(", "));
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

        // Run after params/self are bound so `infer_lty` sees their types.
        self.scratch_split_calls = self.collect_scratch_split_calls(&f.body);
        // Scope 1: function-local variables.
        self.push_env();
        self.emit_stmts(&f.body);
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

    pub(super) fn emit_run_defers(&mut self) {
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

    pub(super) fn emit_opt_retain_val(&mut self, opt_val: &str, opt_ty: &LTy) {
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

    pub(super) fn emit_opt_release_val(&mut self, opt_val: &str, opt_ty: &LTy) {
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

    pub(super) fn emit_release_slot(&mut self, slot: &LocalSlot) {
        if slot.borrowed {
            return;
        }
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
            LTy::Array(_) | LTy::Bytes => {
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

    pub(super) fn emit_top_scope_releases(&mut self) {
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
    pub(super) fn emit_scope_releases_down_to(&mut self, target: usize) {
        let mut slots: Vec<LocalSlot> = Vec::new();
        for scope in self.env.iter().skip(target).rev() {
            slots.extend(scope.values().cloned());
        }
        for sl in slots {
            self.emit_release_slot(&sl);
        }
    }

    pub(super) fn emit_exit_guards_down_to(&mut self, target: usize) {
        let guards: Vec<(String, &'static str, &'static str, String)> =
            self.active_iter_guards.iter().skip(target).rev().cloned().collect();
        for (col_p, exit_fn, col_free_fn, snap_arr) in guards {
            if exit_fn.is_empty() {
                if !snap_arr.is_empty() {
                    let loaded = self.reg();
                    let _ = writeln!(self.body, "  {loaded} = load ptr, ptr {snap_arr}");
                    let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {loaded})");
                }
                continue;
            }
            let _ = writeln!(self.body, "  call void @{exit_fn}(ptr {col_p})");
            if !snap_arr.is_empty() {
                let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {snap_arr})");
            }
            if !col_free_fn.is_empty() {
                let _ = writeln!(self.body, "  call void @{col_free_fn}(ptr {col_p})");
            }
        }
    }

    pub(super) fn emit_all_local_releases(&mut self) {
        self.emit_exit_guards_down_to(0);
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

    pub(super) fn set_kind(elem: &LTy) -> (&'static str, &'static str) {
        match elem {
            LTy::Int => ("cune_iset", "i64"),
            LTy::Float => ("cune_fset", "double"),
            LTy::Class(_) | LTy::Trait(_) => ("cune_oset", "ptr"),
            _ => ("cune_set", "ptr"),
        }
    }

    pub(super) fn is_borrowed_class_expr(e: &Expr) -> bool {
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

    pub(super) fn emit_retain_owned_val(&mut self, val: &str, ty: &LTy) {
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
    pub(super) fn emit_assign_op_val(&mut self, op: &AssignOp, ty: &LTy, cur: &str, rhs: &str) -> String {
        let bin = match op {
            AssignOp::Assign => return rhs.to_string(),
            AssignOp::PlusEq => BinOp::Add,
            AssignOp::MinusEq => BinOp::Sub,
            AssignOp::MulEq => BinOp::Mul,
            AssignOp::DivEq => BinOp::Div,
            AssignOp::ModEq => BinOp::Mod,
            AssignOp::AmpEq => BinOp::BitAnd,
            AssignOp::PipeEq => BinOp::BitOr,
            AssignOp::CaretEq => BinOp::BitXor,
            AssignOp::ShlEq => BinOp::Shl,
            AssignOp::ShrEq => BinOp::Shr,
            AssignOp::UShrEq => BinOp::UShr,
        };
        self.emit_bin_val(bin, ty, cur, rhs)
    }

    pub(super) fn col_heap_attach_fn(ty: &LTy) -> Option<&'static str> {
        match ty {
            LTy::Array(e) if matches!(e.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) => {
                Some("cune_arr_heap_attach")
            }
            LTy::Set(e) if matches!(e.as_ref(), LTy::Class(_) | LTy::Fn { .. } | LTy::Trait(_)) => {
                Some("cune_oset_heap_attach")
            }
            LTy::Map(k, v) if matches!(v.as_ref(), LTy::Class(_) | LTy::Fn { .. }) => Some(
                if **k == LTy::Int { "cune_imap_heap_attach" } else { "cune_map_heap_attach" },
            ),
            _ => None,
        }
    }

    pub(super) fn col_heap_detach_fn(ty: &LTy) -> Option<&'static str> {
        match ty {
            LTy::Array(e) if matches!(e.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) => {
                Some("cune_arr_heap_detach")
            }
            LTy::Set(e) if matches!(e.as_ref(), LTy::Class(_) | LTy::Fn { .. } | LTy::Trait(_)) => {
                Some("cune_oset_heap_detach")
            }
            LTy::Map(k, v) if matches!(v.as_ref(), LTy::Class(_) | LTy::Fn { .. }) => Some(
                if **k == LTy::Int { "cune_imap_heap_detach" } else { "cune_map_heap_detach" },
            ),
            _ => None,
        }
    }

    pub(super) fn emit_val_own_retain(&mut self, val: &str, ty: &LTy) -> String {
        match ty {
            LTy::Class(_) | LTy::Fn { .. } => {
                let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
                val.to_string()
            }
            LTy::Trait(_) => {
                let p = self.reg();
                let _ = writeln!(self.body, "  {p} = extractvalue %CuneTrait {val}, 0");
                let _ = writeln!(self.body, "  call void @cune_retain(ptr {p})");
                val.to_string()
            }
            LTy::Opt(_) => {
                self.emit_opt_retain_val(val, ty);
                val.to_string()
            }
            LTy::Array(_) | LTy::Bytes => {
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_clone(ptr {val})");
                r
            }
            LTy::Set(e) => {
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = call ptr @{}_clone(ptr {val})", Self::set_kind(e.as_ref()).0);
                r
            }
            LTy::Map(k, _) => {
                let cf = if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" };
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                r
            }
            LTy::Chan(_) => {
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_clone(ptr {val})");
                r
            }
            _ => val.to_string(),
        }
    }

    pub(super) fn emit_val_own_release(&mut self, val: &str, ty: &LTy) {
        match ty {
            LTy::Class(_) | LTy::Fn { .. } => {
                let _ = writeln!(self.body, "  call void @cune_release(ptr {val})");
            }
            LTy::Trait(_) => {
                let p = self.reg();
                let _ = writeln!(self.body, "  {p} = extractvalue %CuneTrait {val}, 0");
                let _ = writeln!(self.body, "  call void @cune_release(ptr {p})");
            }
            LTy::Opt(_) => self.emit_opt_release_val(val, ty),
            LTy::Array(_) | LTy::Bytes => {
                let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {val})");
            }
            LTy::Set(e) => {
                let _ = writeln!(self.body, "  call void @{}_free(ptr {val})", Self::set_kind(e.as_ref()).0);
            }
            LTy::Map(k, _) => {
                let ff = if **k == LTy::Int { "cune_imap_free" } else { "cune_map_free" };
                let _ = writeln!(self.body, "  call void @{ff}(ptr {val})");
            }
            LTy::Chan(_) => {
                let _ = writeln!(self.body, "  call void @cune_chan_release(ptr {val})");
            }
            _ => {}
        }
    }

    pub(super) fn emit_ref_field_assign(&mut self, fp: &str, fty: &LTy, value: &Expr, op: &AssignOp) -> bool {
        if !matches!(fty, LTy::Array(_) | LTy::Bytes | LTy::Set(_) | LTy::Map(_, _)) {
            return false;
        }
        let mut rhs = self.emit_expr(value, Some(fty));
        if matches!(value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. }) {
            let cf = match fty {
                LTy::Array(_) | LTy::Bytes => "cune_arr_clone".to_string(),
                LTy::Set(e) => format!("{}_clone", Self::set_kind(e.as_ref()).0),
                LTy::Map(k, _) => if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" }.to_string(),
                _ => unreachable!(),
            };
            let r = self.reg();
            let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {rhs})");
            rhs = r;
        }
        let final_v = if matches!(op, AssignOp::Assign) {
            rhs
        } else {
            let cur = self.reg();
            let _ = writeln!(self.body, "  {cur} = load {}, ptr {fp}", fty.ir_ty());
            self.emit_assign_op_val(op, fty, &cur, &rhs)
        };
        let old = self.reg();
        let ff = match fty {
            LTy::Array(_) | LTy::Bytes => "cune_arr_free".to_string(),
            LTy::Set(e) => format!("{}_free", Self::set_kind(e.as_ref()).0),
            LTy::Map(k, _) => if **k == LTy::Int { "cune_imap_free" } else { "cune_map_free" }.to_string(),
            _ => unreachable!(),
        };
        let _ = writeln!(self.body, "  {old} = load ptr, ptr {fp}");
        if let Some(af) = Self::col_heap_attach_fn(fty) {
            let _ = writeln!(self.body, "  call void @{af}(ptr {final_v})");
        }
        if let Some(df) = Self::col_heap_detach_fn(fty) {
            let _ = writeln!(self.body, "  call void @{df}(ptr {old})");
        }
        let _ = writeln!(self.body, "  call void @{ff}(ptr {old})");
        let _ = writeln!(self.body, "  store ptr {final_v}, ptr {fp}");
        true
    }

}
