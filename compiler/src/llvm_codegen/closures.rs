use super::*;

impl LlvmCodegen {
    pub(super) fn infer_lambda_body_ret(
        &self,
        params: &[LambdaParam],
        param_tys: &[LTy],
        body: &[Stmt],
        is_expr: bool,
    ) -> LTy {
        let base_len = self.extra_types.borrow().len();
        for (p, t) in params.iter().zip(param_tys.iter()) {
            self.extra_types.borrow_mut().push((p.name.clone(), t.clone()));
        }
        for s in body {
            if let Stmt::Let { name, ty, init, .. } = s {
                let lt = ty
                    .as_ref()
                    .map(|te| self.lty(te))
                    .unwrap_or_else(|| self.infer_raw_lty(init));
                self.extra_types.borrow_mut().push((name.clone(), lt));
            }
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
        self.extra_types.borrow_mut().truncate(base_len);
        r
    }

    pub(super) fn lty_to_type_expr(ty: &LTy) -> TypeExpr {
        match ty {
            LTy::Int => TypeExpr::Named("int".into(), vec![]),
            LTy::Float => TypeExpr::Named("float".into(), vec![]),
            LTy::Bool => TypeExpr::Named("bool".into(), vec![]),
            LTy::Str => TypeExpr::Named("str".into(), vec![]),
            LTy::Bytes => TypeExpr::Named("Bytes".into(), vec![]),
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
            LTy::Fn { params, ret } => {
                let (r, fallible) = match ret.as_ref() {
                    LTy::Void => (None, false),
                    LTy::UnitRes => (None, true),
                    LTy::Res(inner) => (Some(Box::new(Self::lty_to_type_expr(inner))), true),
                    other => (Some(Box::new(Self::lty_to_type_expr(other))), false),
                };
                TypeExpr::Fn {
                    params: params.iter().map(Self::lty_to_type_expr).collect(),
                    ret: r,
                    fallible,
                }
            }
            _ => TypeExpr::Named("int".into(), vec![]),
        }
    }

    pub(super) fn emit_capture_store(&mut self, out: &mut String, fp: &str, val: &str, ty: &LTy) {
        match ty {
            LTy::Array(_) | LTy::Bytes => {
                let r = self.reg();
                let _ = writeln!(out, "  {r} = call ptr @cune_arr_clone(ptr {val})");
                if let Some(af) = Self::col_heap_attach_fn(ty) {
                    let _ = writeln!(out, "  call void @{af}(ptr {r})");
                }
                let _ = writeln!(out, "  store ptr {r}, ptr {fp}");
            }
            LTy::Set(e) => {
                let pfx = Self::set_kind(e.as_ref()).0;
                let r = self.reg();
                let _ = writeln!(out, "  {r} = call ptr @{pfx}_clone(ptr {val})");
                if let Some(af) = Self::col_heap_attach_fn(ty) {
                    let _ = writeln!(out, "  call void @{af}(ptr {r})");
                }
                let _ = writeln!(out, "  store ptr {r}, ptr {fp}");
            }
            LTy::Map(k, _) => {
                let cf = if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" };
                let r = self.reg();
                let _ = writeln!(out, "  {r} = call ptr @{cf}(ptr {val})");
                if let Some(af) = Self::col_heap_attach_fn(ty) {
                    let _ = writeln!(out, "  call void @{af}(ptr {r})");
                }
                let _ = writeln!(out, "  store ptr {r}, ptr {fp}");
            }
            LTy::Chan(_) => {
                let r = self.reg();
                let _ = writeln!(out, "  {r} = call ptr @cune_chan_clone(ptr {val})");
                let _ = writeln!(out, "  store ptr {r}, ptr {fp}");
            }
            LTy::Class(_) | LTy::Fn { .. } => {
                let _ = writeln!(out, "  call void @cune_link_field(ptr {fp}, ptr {val})");
            }
            LTy::Trait(_) => {
                let obj = self.reg();
                let vt = self.reg();
                let f0 = self.reg();
                let f1 = self.reg();
                let _ = writeln!(out, "  {obj} = extractvalue %CuneTrait {val}, 0");
                let _ = writeln!(out, "  {vt} = extractvalue %CuneTrait {val}, 1");
                let _ = writeln!(out, "  {f0} = getelementptr inbounds %CuneTrait, ptr {fp}, i32 0, i32 0");
                let _ = writeln!(out, "  {f1} = getelementptr inbounds %CuneTrait, ptr {fp}, i32 0, i32 1");
                let _ = writeln!(out, "  store ptr {vt}, ptr {f1}");
                let _ = writeln!(out, "  call void @cune_link_field(ptr {f0}, ptr {obj})");
            }
            LTy::Opt(inner)
                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. }) =>
            {
                let has = self.reg();
                let payload = self.reg();
                let np = self.reg();
                let has_p = self.reg();
                let ptr_p = self.reg();
                let _ = writeln!(out, "  {has} = extractvalue %CuneOpt_ptr {val}, 0");
                let _ = writeln!(out, "  {payload} = extractvalue %CuneOpt_ptr {val}, 1");
                let _ = writeln!(out, "  {np} = select i1 {has}, ptr {payload}, ptr null");
                let _ = writeln!(out, "  {has_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 0");
                let _ = writeln!(out, "  {ptr_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 1");
                let _ = writeln!(out, "  store i1 {has}, ptr {has_p}");
                let _ = writeln!(out, "  call void @cune_link_field(ptr {ptr_p}, ptr {np})");
            }
            LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Trait(_)) => {
                let has = self.reg();
                let tr = self.reg();
                let obj = self.reg();
                let vt = self.reg();
                let np = self.reg();
                let has_p = self.reg();
                let tr_p = self.reg();
                let f0 = self.reg();
                let f1 = self.reg();
                let _ = writeln!(out, "  {has} = extractvalue %CuneOpt_trait {val}, 0");
                let _ = writeln!(out, "  {tr} = extractvalue %CuneOpt_trait {val}, 1");
                let _ = writeln!(out, "  {obj} = extractvalue %CuneTrait {tr}, 0");
                let _ = writeln!(out, "  {vt} = extractvalue %CuneTrait {tr}, 1");
                let _ = writeln!(out, "  {np} = select i1 {has}, ptr {obj}, ptr null");
                let _ = writeln!(out, "  {has_p} = getelementptr inbounds %CuneOpt_trait, ptr {fp}, i32 0, i32 0");
                let _ = writeln!(out, "  {tr_p} = getelementptr inbounds %CuneOpt_trait, ptr {fp}, i32 0, i32 1");
                let _ = writeln!(out, "  {f0} = getelementptr inbounds %CuneTrait, ptr {tr_p}, i32 0, i32 0");
                let _ = writeln!(out, "  {f1} = getelementptr inbounds %CuneTrait, ptr {tr_p}, i32 0, i32 1");
                let _ = writeln!(out, "  store i1 {has}, ptr {has_p}");
                let _ = writeln!(out, "  store ptr {vt}, ptr {f1}");
                let _ = writeln!(out, "  call void @cune_link_field(ptr {f0}, ptr {np})");
            }
            _ => {
                let _ = writeln!(out, "  store {} {val}, ptr {fp}", ty.ir_ty());
            }
        }
    }

    /// Release a captured value when the closure object is dropped.
    pub(super) fn emit_capture_release(&mut self, out: &mut String, val: &str, ty: &LTy) {
        match ty {
            LTy::Class(_) | LTy::Fn { .. } => {
                let _ = writeln!(out, "  call void @cune_unlink_release(ptr {val})");
            }
            LTy::Trait(_) => {
                let p = self.reg();
                let _ = writeln!(out, "  {p} = extractvalue %CuneTrait {val}, 0");
                let _ = writeln!(out, "  call void @cune_unlink_release(ptr {p})");
            }
            LTy::Array(_) | LTy::Bytes => {
                if let Some(df) = Self::col_heap_detach_fn(ty) {
                    let _ = writeln!(out, "  call void @{df}(ptr {val})");
                }
                let _ = writeln!(out, "  call void @cune_arr_free(ptr {val})");
            }
            LTy::Set(e) => {
                if let Some(df) = Self::col_heap_detach_fn(ty) {
                    let _ = writeln!(out, "  call void @{df}(ptr {val})");
                }
                let pfx = Self::set_kind(e.as_ref()).0;
                let _ = writeln!(out, "  call void @{pfx}_free(ptr {val})");
            }
            LTy::Map(k, _) => {
                if let Some(df) = Self::col_heap_detach_fn(ty) {
                    let _ = writeln!(out, "  call void @{df}(ptr {val})");
                }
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
                let _ = writeln!(out, "  call void @cune_unlink_release(ptr {obj})");
                let _ = writeln!(out, "  br label %{nl}");
                let _ = writeln!(out, "{nl}:");
            }
            _ => {}
        }
    }

    pub(super) fn emit_closure_expr(
        &mut self,
        params: &[LambdaParam],
        ret: Option<&TypeExpr>,
        ret_fallible: bool,
        body: &[Stmt],
        is_expr: bool,
    ) -> String {
        self.emit_closure_expr_with_ctx(params, ret, ret_fallible, body, is_expr, false, "%env")
    }

    pub(super) fn emit_closure_expr_with_ctx(
        &mut self,
        params: &[LambdaParam],
        ret: Option<&TypeExpr>,
        ret_fallible: bool,
        body: &[Stmt],
        is_expr: bool,
        raw_c_callback: bool,
        env_name: &str,
    ) -> String {
        let mut free = crate::ast::lambda_free_vars(params, body);
        if let Some(cls) = &self.current_class {
            if self.lookup_slot("self").is_some() && !free.iter().any(|n| n == "self") {
                let uses_bare_field = self.class_field_idx.get(cls).map(|fields| {
                    free.iter().any(|n| self.lookup_slot(n).is_none() && fields.contains_key(n))
                }).unwrap_or(false);
                if uses_bare_field {
                    free.insert(0, "self".to_string());
                }
            }
        }
        let captures: Vec<(String, LocalSlot)> = {
            let mut caps = Vec::new();
            for name in free {
                if let Some(slot) = self.lookup_slot(&name) {
                    if !caps.iter().any(|(n, _)| n == &name) {
                        caps.push((name, slot));
                    }
                }
            }
            caps
        };
        let mut param_tys: Vec<LTy> = params
            .iter()
            .map(|p| p.ty.as_ref().map(|t| self.lty(t)).unwrap_or(LTy::Int))
            .collect();
        if raw_c_callback {
            for pt in &mut param_tys {
                *pt = LTy::Str;
            }
        }
        let ret_ty = if raw_c_callback {
            LTy::Void
        } else if ret_fallible {
            if let Some(r) = ret {
                LTy::Res(Box::new(self.lty(r)))
            } else {
                LTy::UnitRes
            }
        } else if let Some(r) = ret {
            self.lty(r)
        } else {
            self.infer_lambda_body_ret(params, &param_tys, body, is_expr)
        };

        self.closure_counter += 1;
        let id = self.closure_counter;
        let struct_name = format!("%__closure_{id}");
        let result_name = format!("@__closure_{id}");
        let desc_name = format!("@__closure_{id}_DESC");

        // Struct layout: header (16) + fn ptr (8) + captures (8-byte aligned each).
        let mut ftypes = vec!["%CuneObjHeader".to_string(), "ptr".to_string()];
        let mut byte_off = 24usize;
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
                LTy::Trait(_) => {
                    let fp = self.reg();
                    let op = self.reg();
                    let ch = self.reg();
                    let nn = self.reg();
                    let tl = self.lbl("cvist_y");
                    let nl = self.lbl("cvist_n");
                    let _ = writeln!(hooks, "  {fp} = getelementptr inbounds {struct_name}, ptr %obj, i32 0, i32 {fidx}");
                    let _ = writeln!(hooks, "  {op} = getelementptr inbounds %CuneTrait, ptr {fp}, i32 0, i32 0");
                    let _ = writeln!(hooks, "  {ch} = load ptr, ptr {op}");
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
                        let _ = writeln!(hooks, "  {p} = extractvalue %CuneOpt_trait {optv}, 1");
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
                LTy::Array(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. } | LTy::Trait(_)) => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(hooks, "  {fp} = getelementptr inbounds {struct_name}, ptr %obj, i32 0, i32 {fidx}");
                    let _ = writeln!(hooks, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(hooks, "  call void @cune_arr_visit(ptr {ch}, ptr %cb, ptr %ctx)");
                }
                LTy::Set(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. } | LTy::Trait(_)) => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(hooks, "  {fp} = getelementptr inbounds {struct_name}, ptr %obj, i32 0, i32 {fidx}");
                    let _ = writeln!(hooks, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(hooks, "  call void @cune_oset_visit(ptr {ch}, ptr %cb, ptr %ctx)");
                }
                LTy::Map(k, val_t) if matches!(val_t.as_ref(), LTy::Class(_) | LTy::Fn { .. }) => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let vf = if **k == LTy::Int { "cune_imap_visit" } else { "cune_map_visit" };
                    let _ = writeln!(hooks, "  {fp} = getelementptr inbounds {struct_name}, ptr %obj, i32 0, i32 {fidx}");
                    let _ = writeln!(hooks, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(hooks, "  call void @{vf}(ptr {ch}, ptr %cb, ptr %ctx)");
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

        let closure_needs_gc = captures.iter().any(|(_, slot)| {
            let mut edges = HashSet::new();
            let always_gc = self.ty_gc_edges(&slot.ty, &mut edges);
            always_gc || edges.iter().any(|cn| self.class_needs_gc.get(cn).copied().unwrap_or(true))
        });
        let closure_unzeroed_ok = !closure_needs_gc
            && captures.iter().all(|(_, s)| {
                !matches!(s.ty, LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. } | LTy::Opt(_))
            });
        let name_ptr = self.emit_str_ptr(&format!("__closure_{id}"));
        let _ = writeln!(
            hooks,
            "{desc_name} = constant %CuneTypeDesc {{ ptr {name_ptr}, ptr @__closure_{id}_visit, ptr @__closure_{id}_drop, i1 false, i1 {}, i64 {size} }}",
            if closure_needs_gc { "true" } else { "false" }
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
        let saved_scratch_split = self.use_scratch_split;
        if raw_c_callback {
            self.use_scratch_split = true;
        }

        self.current_fn_ret = if raw_c_callback {
            RetType::Unit
        } else if ret_fallible {
            if let Some(r) = ret {
                RetType::FallibleValue(r.clone())
            } else {
                RetType::FallibleUnit
            }
        } else if ret_ty == LTy::Void {
            RetType::Unit
        } else {
            RetType::Value(Self::lty_to_type_expr(&ret_ty))
        };
        self.is_main = false;
        self.terminated = false;
        self.env.clear();
        self.loop_stack.clear();
        self.active_iter_guards.clear();
        self.grow_str_vars.clear();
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
                "  {fp} = getelementptr inbounds {struct_name}, ptr {env_name}, i32 0, i32 {}",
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
                    if ret_ty == LTy::Void || ret_ty == LTy::UnitRes {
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
            } else if ret_ty == LTy::UnitRes {
                let _ = writeln!(self.body, "  ret %CuneUnitRes {{ i1 true, ptr null }}");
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
        self.use_scratch_split = saved_scratch_split;

        self.defs.push_str(&fn_text);
        self.defs.push_str(&hooks);

        // Allocate the closure object in the enclosing function and capture values.
        let obj = self.reg();
        let alloc_fn = if closure_unzeroed_ok {
            "cune_alloc_obj_nogc_unzeroed"
        } else {
            "cune_alloc_obj"
        };
        let _ = writeln!(
            self.body,
            "  {obj} = call ptr @{alloc_fn}(i64 {size}, ptr {desc_name})"
        );
        let fnptr_slot = self.reg();
        let _ = writeln!(
            self.body,
            "  {fnptr_slot} = getelementptr inbounds {struct_name}, ptr {obj}, i32 0, i32 1"
        );
        let _ = writeln!(self.body, "  store ptr {result_name}, ptr {fnptr_slot}");
        for (ci, (_, slot)) in captures.iter().enumerate() {
            let raw = self.load_slot(slot);
            let fp = self.reg();
            let _ = writeln!(
                self.body,
                "  {fp} = getelementptr inbounds {struct_name}, ptr {obj}, i32 0, i32 {}",
                ci + 2
            );
            let mut piece = String::new();
            self.emit_capture_store(&mut piece, &fp, &raw, &slot.ty);
            self.body.push_str(&piece);
        }
        if raw_c_callback {
            // The C callback API expects a bare function pointer plus a `ctx`
            // pointer; hand it the closure object as `ctx` so captures work.
            self.raw_cb_ctx = Some(obj);
            return result_name;
        }
        obj
    }

    /// Emit a standalone internal function for a zero-capture lambda (no closure
    /// struct, no `%env` pointer, no heap allocation).
    pub(super) fn emit_zero_cap_lambda_fn(
        &mut self,
        fn_name: &str,
        linkage_prefix: &str,
        fn_attrs: &str,
        params: &[LambdaParam],
        param_tys: &[LTy],
        ret_ty: &LTy,
        ret: Option<&TypeExpr>,
        ret_fallible: bool,
        body: &[Stmt],
        is_expr: bool,
    ) {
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
        let saved_scratch_split = self.use_scratch_split;
        let saved_grow_str = std::mem::take(&mut self.grow_str_vars);

        self.current_fn_ret = if ret_fallible {
            if let Some(r) = ret {
                RetType::FallibleValue(r.clone())
            } else {
                RetType::FallibleUnit
            }
        } else if *ret_ty == LTy::Void {
            RetType::Unit
        } else {
            RetType::Value(Self::lty_to_type_expr(ret_ty))
        };
        self.is_main = false;
        self.terminated = false;
        self.env.clear();
        self.loop_stack.clear();
        self.active_iter_guards.clear();
        self.lambda_ret_stack.clear();

        let sig_params: Vec<String> = param_tys
            .iter()
            .enumerate()
            .map(|(i, pt)| format!("{} %param_{i}", pt.ir_ty()))
            .collect();
        let attrs = if fn_attrs.is_empty() {
            String::new()
        } else {
            format!(" {fn_attrs}")
        };
        let _ = writeln!(
            self.body,
            "define {linkage_prefix} {} {fn_name}({}){attrs} {{",
            ret_ty.ir_ty(),
            sig_params.join(", ")
        );
        let _ = writeln!(self.body, "entry:");
        self.push_env();
        for (i, (p, pt)) in params.iter().zip(param_tys.iter()).enumerate() {
            let ap = self.reg();
            let _ = writeln!(self.body, "  {ap} = alloca {}", pt.ir_ty());
            let _ = writeln!(self.body, "  store {} %param_{i}, ptr {ap}", pt.ir_ty());
            self.bind_slot(p.name.clone(), ap, pt.clone());
        }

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

        self.push_env();
        for (i, s) in body.iter().enumerate() {
            if self.terminated {
                break;
            }
            if is_expr && i + 1 == body.len() {
                if let Stmt::Expr(e, _) = s {
                    if *ret_ty == LTy::Void || *ret_ty == LTy::UnitRes {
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
            if *ret_ty == LTy::Void {
                let _ = writeln!(self.body, "  ret void");
            } else if *ret_ty == LTy::UnitRes {
                let _ = writeln!(self.body, "  ret %CuneUnitRes {{ i1 true, ptr null }}");
            } else {
                let _ = writeln!(self.body, "  ret {} zeroinitializer", ret_ty.ir_ty());
            }
        }
        self.pop_env();
        self.pop_env();
        let _ = writeln!(self.body, "}}\n");

        let fn_text = std::mem::take(&mut self.body);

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
        self.use_scratch_split = saved_scratch_split;
        self.grow_str_vars = saved_grow_str;

        self.defs.push_str(&fn_text);
    }

    /// `expr?`: unwrap a fallible/optional value; on failure return early from the
    /// enclosing function (propagating the error message or `null`).
    pub(super) fn emit_try_expr(&mut self, e: &Expr) -> String {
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
            if let Some((res_ptr, done_lbl, _ret_ty, env_depth, guard_depth)) = self.lambda_ret_stack.last().cloned() {
                if let Some(rp) = res_ptr {
                    let rty = _ret_ty.unwrap_or_else(|| LTy::Opt(Box::new(LTy::Int)));
                    let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {rp}", rty.ir_ty());
                }
                self.emit_exit_guards_down_to(guard_depth);
                self.emit_scope_releases_down_to(env_depth);
                let _ = writeln!(self.body, "  br label %{done_lbl}");
                self.terminated = true;
            } else {
                self.emit_return(Some(&Expr::Null(e.span())));
            }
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

    pub(super) fn emit_arr_hof_closure(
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
            } else if matches!(&out_elem, LTy::Array(_)) {
                let _ = writeln!(self.body, "  {oa} = call ptr @cune_arr_new_arr()");
            } else {
                let _ = writeln!(self.body, "  {oa} = call ptr @cune_arr_new(i64 {})", out_elem.size_bytes());
            }
            Some(oa)
        } else {
            None
        };
        let scalar_res: Option<(String, LTy)> = match field {
            "any" => {
                let rp = self.reg();
                let _ = writeln!(self.body, "  {rp} = alloca i1");
                let _ = writeln!(self.body, "  store i1 false, ptr {rp}");
                Some((rp, LTy::Bool))
            }
            "all" => {
                let rp = self.reg();
                let _ = writeln!(self.body, "  {rp} = alloca i1");
                let _ = writeln!(self.body, "  store i1 true, ptr {rp}");
                Some((rp, LTy::Bool))
            }
            "count" => {
                let rp = self.reg();
                let _ = writeln!(self.body, "  {rp} = alloca i64");
                let _ = writeln!(self.body, "  store i64 0, ptr {rp}");
                Some((rp, LTy::Int))
            }
            "find" => {
                let opt_ty = LTy::Opt(Box::new(elem_ty.clone()));
                let rp = self.reg();
                let _ = writeln!(self.body, "  {rp} = alloca {}", opt_ty.ir_ty());
                let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {rp}", opt_ty.ir_ty());
                Some((rp, opt_ty))
            }
            _ => None,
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
                    let ev_k = self.emit_val_own_retain(&ev, elem_ty);
                    let tmp = self.reg();
                    let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                    let _ = writeln!(self.body, "  store {} {ev_k}, ptr {tmp}", elem_ty.ir_ty());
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
            "any" => {
                if let (Some((rp, _)), Some(pred)) = (&scalar_res, &call_res) {
                    let hit = self.lbl("chof_hit");
                    let _ = writeln!(self.body, "  br i1 {pred}, label %{hit}, label %{step}");
                    let _ = writeln!(self.body, "{hit}:");
                    let _ = writeln!(self.body, "  store i1 true, ptr {rp}");
                    let _ = writeln!(self.body, "  br label %{end_l}");
                } else {
                    let _ = writeln!(self.body, "  br label %{step}");
                }
            }
            "all" => {
                if let (Some((rp, _)), Some(pred)) = (&scalar_res, &call_res) {
                    let miss = self.lbl("chof_miss");
                    let _ = writeln!(self.body, "  br i1 {pred}, label %{step}, label %{miss}");
                    let _ = writeln!(self.body, "{miss}:");
                    let _ = writeln!(self.body, "  store i1 false, ptr {rp}");
                    let _ = writeln!(self.body, "  br label %{end_l}");
                } else {
                    let _ = writeln!(self.body, "  br label %{step}");
                }
            }
            "count" => {
                if let (Some((rp, _)), Some(pred)) = (&scalar_res, &call_res) {
                    let inc_l = self.lbl("chof_inc");
                    let _ = writeln!(self.body, "  br i1 {pred}, label %{inc_l}, label %{step}");
                    let _ = writeln!(self.body, "{inc_l}:");
                    let c0 = self.reg();
                    let c1 = self.reg();
                    let _ = writeln!(self.body, "  {c0} = load i64, ptr {rp}");
                    let _ = writeln!(self.body, "  {c1} = add i64 {c0}, 1");
                    let _ = writeln!(self.body, "  store i64 {c1}, ptr {rp}");
                    let _ = writeln!(self.body, "  br label %{step}");
                } else {
                    let _ = writeln!(self.body, "  br label %{step}");
                }
            }
            "find" => {
                if let (Some((rp, opt_ty)), Some(pred)) = (&scalar_res, &call_res) {
                    let hit = self.lbl("chof_find");
                    let _ = writeln!(self.body, "  br i1 {pred}, label %{hit}, label %{step}");
                    let _ = writeln!(self.body, "{hit}:");
                    let ev_f = self.emit_val_own_retain(&ev, elem_ty);
                    let w1 = self.reg();
                    let w2 = self.reg();
                    let _ = writeln!(self.body, "  {w1} = insertvalue {} zeroinitializer, i1 true, 0", opt_ty.ir_ty());
                    let _ = writeln!(self.body, "  {w2} = insertvalue {} {w1}, {} {ev_f}, 1", opt_ty.ir_ty(), elem_ty.ir_ty());
                    let _ = writeln!(self.body, "  store {} {w2}, ptr {rp}", opt_ty.ir_ty());
                    let _ = writeln!(self.body, "  br label %{end_l}");
                } else {
                    let _ = writeln!(self.body, "  br label %{step}");
                }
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
        if let Some(oa) = out_arr {
            oa
        } else if let Some((rp, rty)) = scalar_res {
            let out = self.reg();
            let _ = writeln!(self.body, "  {out} = load {}, ptr {rp}", rty.ir_ty());
            out
        } else {
            "0".into()
        }
    }

    pub(super) fn emit_arr_reduce(
        &mut self,
        object: &Expr,
        obj_v: &str,
        elem_ty: &LTy,
        init_expr: &Expr,
        fn_expr: &Expr,
    ) -> String {
        let acc_ty = self.infer_lty(init_expr);
        let init_raw = self.emit_expr(init_expr, Some(&acc_ty));
        let init_v = if matches!(init_expr, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. })
            || Self::is_borrowed_class_expr(init_expr)
        {
            self.emit_val_own_retain(&init_raw, &acc_ty)
        } else {
            init_raw
        };
        let acc_p = self.reg();
        let _ = writeln!(self.body, "  {acc_p} = alloca {}", acc_ty.ir_ty());
        let _ = writeln!(self.body, "  store {} {init_v}, ptr {acc_p}", acc_ty.ir_ty());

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

        let mut closure_info: Option<(String, String, bool)> = None;
        if !matches!(fn_expr, Expr::Lambda { .. }) {
            let cv = self.emit_expr(fn_expr, None);
            let temp_c = !Self::is_borrowed_class_expr(fn_expr);
            let fnp_slot = self.reg();
            let fnp = self.reg();
            let _ = writeln!(
                self.body,
                "  {fnp_slot} = getelementptr inbounds %CuneClosure, ptr {cv}, i32 0, i32 1"
            );
            let _ = writeln!(self.body, "  {fnp} = load ptr, ptr {fnp_slot}");
            closure_info = Some((cv, fnp, temp_c));
        }

        let len = self.reg();
        let data = self.reg();
        let tb_elem = self.tbaa_arr_md(5);
        let _ = writeln!(self.body, "  {len} = call i64 @cune_arr_len(ptr {guard_arr})");
        let _ = writeln!(self.body, "  {data} = call ptr @cune_arr_data(ptr {guard_arr})");
        let iptr = self.reg();
        let _ = writeln!(self.body, "  {iptr} = alloca i64");
        let _ = writeln!(self.body, "  store i64 0, ptr {iptr}");
        let hdr = self.lbl("red_cond");
        let bd = self.lbl("red_body");
        let step = self.lbl("red_step");
        let end_l = self.lbl("red_end");
        let _ = writeln!(self.body, "  br label %{hdr}");
        let _ = writeln!(self.body, "{hdr}:");
        let cur = self.reg();
        let cmp = self.reg();
        let _ = writeln!(self.body, "  {cur} = load i64, ptr {iptr}");
        let _ = writeln!(self.body, "  {cmp} = icmp slt i64 {cur}, {len}");
        let _ = writeln!(self.body, "  br i1 {cmp}, label %{bd}, label %{end_l}");
        let _ = writeln!(self.body, "{bd}:");
        self.terminated = false;
        let ep = self.reg();
        let ev = self.reg();
        let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {cur}", elem_ty.ir_ty());
        let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}{tb_elem}", elem_ty.ir_ty());
        let old_acc = self.reg();
        let _ = writeln!(self.body, "  {old_acc} = load {}, ptr {acc_p}", acc_ty.ir_ty());

        if let Some((cv, fnp, _)) = &closure_info {
            let new_acc = self.reg();
            let _ = writeln!(
                self.body,
                "  {new_acc} = call {} {fnp}(ptr {cv}, {} {old_acc}, {} {ev})",
                acc_ty.ir_ty(),
                acc_ty.ir_ty(),
                elem_ty.ir_ty()
            );
            self.emit_val_own_release(&old_acc, &acc_ty);
            let _ = writeln!(self.body, "  store {} {new_acc}, ptr {acc_p}", acc_ty.ir_ty());
        } else if let Expr::Lambda { params, body, is_expr, .. } = fn_expr {
            let p_acc_name = params.first().map(|p| p.name.clone()).unwrap_or_else(|| "_acc".into());
            let p_el_name = params.get(1).map(|p| p.name.clone()).unwrap_or_else(|| "_el".into());
            let ap = self.reg();
            let vp = self.reg();
            let old_acc_owned = self.emit_val_own_retain(&old_acc, &acc_ty);
            let ev_owned = self.emit_val_own_retain(&ev, elem_ty);
            let _ = writeln!(self.body, "  {ap} = alloca {}", acc_ty.ir_ty());
            let _ = writeln!(self.body, "  store {} {old_acc_owned}, ptr {ap}", acc_ty.ir_ty());
            let _ = writeln!(self.body, "  {vp} = alloca {}", elem_ty.ir_ty());
            let _ = writeln!(self.body, "  store {} {ev_owned}, ptr {vp}", elem_ty.ir_ty());
            let res_slot = self.reg();
            let _ = writeln!(self.body, "  {res_slot} = alloca {}", acc_ty.ir_ty());
            let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {res_slot}", acc_ty.ir_ty());
            let lam_done = self.lbl("red_done");
            let env_depth = self.env.len();
            self.push_env();
            self.bind_slot(p_acc_name.clone(), ap, acc_ty.clone());
            self.bind_slot(p_el_name.clone(), vp, elem_ty.clone());
            self.extra_types.borrow_mut().push((p_acc_name, acc_ty.clone()));
            self.extra_types.borrow_mut().push((p_el_name, elem_ty.clone()));
            let guard_depth = self.active_iter_guards.len();
            self.lambda_ret_stack.push((
                Some(res_slot.clone()),
                lam_done.clone(),
                Some(acc_ty.clone()),
                env_depth,
                guard_depth,
            ));
            for (i, s) in body.iter().enumerate() {
                if self.terminated {
                    break;
                }
                if *is_expr && i + 1 == body.len() {
                    if let Stmt::Expr(e, _) = s {
                        let raw = self.emit_expr(e, Some(&acc_ty));
                        if !self.terminated {
                            let stored = if matches!(e, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. })
                                || Self::is_borrowed_class_expr(e)
                            {
                                self.emit_val_own_retain(&raw, &acc_ty)
                            } else {
                                raw
                            };
                            let _ = writeln!(self.body, "  store {} {stored}, ptr {res_slot}", acc_ty.ir_ty());
                        }
                        continue;
                    }
                }
                self.emit_stmt(s);
            }
            self.lambda_ret_stack.pop();
            if !self.terminated {
                if !*is_expr {
                    let ft = self.emit_val_own_retain(&old_acc, &acc_ty);
                    let _ = writeln!(self.body, "  store {} {ft}, ptr {res_slot}", acc_ty.ir_ty());
                }
                self.emit_top_scope_releases();
                let _ = writeln!(self.body, "  br label %{lam_done}");
            }
            self.extra_types.borrow_mut().pop();
            self.extra_types.borrow_mut().pop();
            self.pop_env();
            let _ = writeln!(self.body, "{lam_done}:");
            self.terminated = false;
            let new_acc = self.reg();
            let _ = writeln!(self.body, "  {new_acc} = load {}, ptr {res_slot}", acc_ty.ir_ty());
            self.emit_val_own_release(&old_acc, &acc_ty);
            let _ = writeln!(self.body, "  store {} {new_acc}, ptr {acc_p}", acc_ty.ir_ty());
        }
        let _ = writeln!(self.body, "  br label %{step}");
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
        if let Some((cv, _, true)) = closure_info {
            let _ = writeln!(self.body, "  call void @cune_release(ptr {cv})");
        }
        self.terminated = false;
        let out = self.reg();
        let _ = writeln!(self.body, "  {out} = load {}, ptr {acc_p}", acc_ty.ir_ty());
        out
    }

    // ── Pipeline loop fusion (.map / .filter -> .reduce / .count / ...) ────

    fn is_pipe_copy_scalar(ty: &LTy) -> bool {
        matches!(ty, LTy::Int | LTy::Float | LTy::Bool | LTy::Enum(_))
    }

    fn pipe_is_pure_math_call(callee: &Expr, has_math_shadow: bool) -> bool {
        if has_math_shadow {
            return false;
        }
        let Expr::Field { object, field, .. } = callee else {
            return false;
        };
        matches!(object.as_ref(), Expr::Ident(m, _) if m == "math")
            && matches!(
                field.as_str(),
                "abs"
                    | "min"
                    | "max"
                    | "clamp"
                    | "sqrt"
                    | "floor"
                    | "ceil"
                    | "round"
                    | "trunc"
                    | "exp"
                    | "log"
                    | "log2"
                    | "log10"
                    | "sin"
                    | "cos"
                    | "tan"
                    | "asin"
                    | "acos"
                    | "atan"
                    | "atan2"
                    | "hypot"
                    | "pow"
                    | "sign"
                    | "deg"
                    | "rad"
            )
    }

    fn pipe_expr_is_pure(
        e: &Expr,
        local_lets: &HashSet<String>,
        allow_div_mod: bool,
        has_math_shadow: bool,
    ) -> bool {
        match e {
            Expr::Int(..)
            | Expr::Float(..)
            | Expr::Bool(..)
            | Expr::Null(..)
            | Expr::Str(..)
            | Expr::Ident(..)
            | Expr::EnumShorthand(..) => true,
            Expr::InterpStr(segs, _) => segs.iter().all(|sg| match sg {
                InterpSegment::Text(_) => true,
                InterpSegment::Expr { expr, .. } => {
                    Self::pipe_expr_is_pure(expr, local_lets, allow_div_mod, has_math_shadow)
                }
            }),
            Expr::Unary { expr, .. } => {
                Self::pipe_expr_is_pure(expr, local_lets, allow_div_mod, has_math_shadow)
            }
            Expr::Binary { op, lhs, rhs, .. } => {
                if !allow_div_mod && matches!(op, BinOp::Div | BinOp::Mod) {
                    let safe_rhs = match rhs.as_ref() {
                        Expr::Int(d, _) => *d != 0 && *d != -1,
                        Expr::Float(f, _) => *f != 0.0,
                        _ => false,
                    };
                    if !safe_rhs {
                        return false;
                    }
                }
                Self::pipe_expr_is_pure(lhs, local_lets, allow_div_mod, has_math_shadow)
                    && Self::pipe_expr_is_pure(rhs, local_lets, allow_div_mod, has_math_shadow)
            }
            Expr::ChainedCmp { first, ops, .. } => {
                Self::pipe_expr_is_pure(first, local_lets, allow_div_mod, has_math_shadow)
                    && ops.iter().all(|(_, x)| {
                        Self::pipe_expr_is_pure(x, local_lets, allow_div_mod, has_math_shadow)
                    })
            }
            Expr::Field { object, .. } => {
                Self::pipe_expr_is_pure(object, local_lets, allow_div_mod, has_math_shadow)
            }
            Expr::Index { object, index, .. } => {
                Self::pipe_expr_is_pure(object, local_lets, allow_div_mod, has_math_shadow)
                    && Self::pipe_expr_is_pure(index, local_lets, allow_div_mod, has_math_shadow)
            }
            Expr::Range { start, end, .. } => {
                Self::pipe_expr_is_pure(start, local_lets, allow_div_mod, has_math_shadow)
                    && Self::pipe_expr_is_pure(end, local_lets, allow_div_mod, has_math_shadow)
            }
            Expr::Call { callee, args, .. } => {
                Self::pipe_is_pure_math_call(callee, has_math_shadow)
                    && args.iter().all(|a| {
                        Self::pipe_expr_is_pure(&a.value, local_lets, allow_div_mod, has_math_shadow)
                    })
            }
            Expr::Switch { scrutinee, arms, .. } => {
                Self::pipe_expr_is_pure(scrutinee, local_lets, allow_div_mod, has_math_shadow)
                    && arms.iter().all(|arm| {
                        Self::pipe_expr_is_pure(&arm.body, local_lets, allow_div_mod, has_math_shadow)
                    })
            }
            Expr::If { cond, then_body, else_body, .. } => {
                if !Self::pipe_expr_is_pure(cond, local_lets, allow_div_mod, has_math_shadow) {
                    return false;
                }
                let mut t_locals = local_lets.clone();
                let mut e_locals = local_lets.clone();
                Self::pipe_stmts_are_pure(then_body, &mut t_locals, allow_div_mod, has_math_shadow)
                    && Self::pipe_stmts_are_pure(else_body, &mut e_locals, allow_div_mod, has_math_shadow)
            }
            // Reject Or/Try/New/Lambda/Array/Set/Map/Slice conservatively.
            Expr::Or { .. }
            | Expr::Try { .. }
            | Expr::New { .. }
            | Expr::Lambda { .. }
            | Expr::Array(..)
            | Expr::Set(..)
            | Expr::Map(..)
            | Expr::Slice { .. } => false,
        }
    }

    fn pipe_stmts_are_pure(
        stmts: &[Stmt],
        local_lets: &mut HashSet<String>,
        allow_div_mod: bool,
        has_math_shadow: bool,
    ) -> bool {
        for s in stmts {
            match s {
                Stmt::Let { name, init, .. } => {
                    if !Self::pipe_expr_is_pure(init, local_lets, allow_div_mod, has_math_shadow) {
                        return false;
                    }
                    local_lets.insert(name.clone());
                }
                Stmt::Assign { target, value, .. } => {
                    let Expr::Ident(n, _) = target else {
                        return false;
                    };
                    if !local_lets.contains(n)
                        || !Self::pipe_expr_is_pure(value, local_lets, allow_div_mod, has_math_shadow)
                    {
                        return false;
                    }
                }
                Stmt::Expr(e, _) => {
                    if !Self::pipe_expr_is_pure(e, local_lets, allow_div_mod, has_math_shadow) {
                        return false;
                    }
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    if !Self::pipe_expr_is_pure(cond, local_lets, allow_div_mod, has_math_shadow) {
                        return false;
                    }
                    let mut tl = local_lets.clone();
                    if !Self::pipe_stmts_are_pure(then_body, &mut tl, allow_div_mod, has_math_shadow) {
                        return false;
                    }
                    if let Some(eb) = else_body {
                        let mut el = local_lets.clone();
                        if !Self::pipe_stmts_are_pure(eb, &mut el, allow_div_mod, has_math_shadow) {
                            return false;
                        }
                    }
                }
                Stmt::IfLet { name, expr, then_body, else_body, .. } => {
                    if !Self::pipe_expr_is_pure(expr, local_lets, allow_div_mod, has_math_shadow) {
                        return false;
                    }
                    let mut tl = local_lets.clone();
                    tl.insert(name.clone());
                    if !Self::pipe_stmts_are_pure(then_body, &mut tl, allow_div_mod, has_math_shadow) {
                        return false;
                    }
                    if let Some(eb) = else_body {
                        let mut el = local_lets.clone();
                        if !Self::pipe_stmts_are_pure(eb, &mut el, allow_div_mod, has_math_shadow) {
                            return false;
                        }
                    }
                }
                // Reject Return, Fail, Defer, Arena, Break, Continue, ForWhile, ForIn.
                Stmt::Return(..)
                | Stmt::Fail(..)
                | Stmt::Defer(..)
                | Stmt::Arena(..)
                | Stmt::Break(..)
                | Stmt::Continue(..)
                | Stmt::ForWhile { .. }
                | Stmt::ForIn { .. } => return false,
            }
        }
        true
    }

    fn pipe_lambda_is_pure(
        lam: &Expr,
        expected_params: usize,
        allow_div_mod: bool,
        has_math_shadow: bool,
    ) -> bool {
        let Expr::Lambda { params, ret_fallible, body, is_expr, .. } = lam else {
            return false;
        };
        if *ret_fallible || params.len() != expected_params {
            return false;
        }
        if !*is_expr && expected_params == 1 && !body.is_empty() {
            // Only non-forEach sinks require `is_expr` (checked by caller).
        }
        let mut locals: HashSet<String> = params.iter().map(|p| p.name.clone()).collect();
        let has_math = has_math_shadow || params.iter().any(|p| p.name == "math");
        Self::pipe_stmts_are_pure(body, &mut locals, allow_div_mod, has_math)
    }

    /// Peel nested `.map(lambda)` / `.filter(lambda)` stages off `expr`.
    fn extract_pipe_stages<'a>(mut expr: &'a Expr) -> (&'a Expr, Vec<(bool, &'a Expr)>) {
        // bool: true = map, false = filter
        let mut rev = Vec::new();
        while let Expr::Call { callee, args, .. } = expr {
            let Expr::Field { object, field, .. } = callee.as_ref() else {
                break;
            };
            if args.len() != 1 || !matches!(args[0].value, Expr::Lambda { .. }) {
                break;
            }
            match field.as_str() {
                "map" => rev.push((true, &args[0].value)),
                "filter" => rev.push((false, &args[0].value)),
                _ => break,
            }
            expr = object.as_ref();
        }
        rev.reverse();
        (expr, rev)
    }

    fn emit_pipe_stage_body(
        &mut self,
        params: &[LambdaParam],
        param_vals: &[(String, LTy)],
        body: &[Stmt],
        is_expr: bool,
        out_ty: Option<&LTy>,
    ) -> Option<String> {
        let mut bound_slots = Vec::with_capacity(param_vals.len());
        self.push_env();
        let base_extra = self.extra_types.borrow().len();
        for (p, (val, ty)) in params.iter().zip(param_vals.iter()) {
            let ap = self.reg();
            let owned = self.emit_val_own_retain(val, ty);
            let _ = writeln!(self.body, "  {ap} = alloca {}", ty.ir_ty());
            let _ = writeln!(self.body, "  store {} {owned}, ptr {ap}", ty.ir_ty());
            self.bind_slot(p.name.clone(), ap, ty.clone());
            self.extra_types.borrow_mut().push((p.name.clone(), ty.clone()));
            bound_slots.push(p.name.clone());
        }
        let _ = bound_slots;

        let res = if let Some(rt) = out_ty {
            if is_expr && body.len() == 1 {
                if let Stmt::Expr(e, _) = &body[0] {
                    let actual = self.infer_lty(e);
                    let raw = if matches!(rt, LTy::Opt(_)) {
                        self.emit_opt_wrap(e, rt)
                    } else {
                        self.emit_expr(e, Some(rt))
                    };
                    let mut v = self.coerce_val_to_lty(raw, &actual, rt);
                    if Self::is_borrowed_class_expr(e) {
                        v = self.emit_val_own_retain(&v, rt);
                    }
                    Some(v)
                } else {
                    None
                }
            } else {
                let res_slot = self.reg();
                let _ = writeln!(self.body, "  {res_slot} = alloca {}", rt.ir_ty());
                let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {res_slot}", rt.ir_ty());
                for (i, s) in body.iter().enumerate() {
                    if self.terminated {
                        break;
                    }
                    if is_expr && i + 1 == body.len() {
                        if let Stmt::Expr(e, _) = s {
                            let actual = self.infer_lty(e);
                            let raw = if matches!(rt, LTy::Opt(_)) {
                                self.emit_opt_wrap(e, rt)
                            } else {
                                self.emit_expr(e, Some(rt))
                            };
                            if !self.terminated {
                                let mut v = self.coerce_val_to_lty(raw, &actual, rt);
                                if Self::is_borrowed_class_expr(e) {
                                    v = self.emit_val_own_retain(&v, rt);
                                }
                                let _ = writeln!(self.body, "  store {} {v}, ptr {res_slot}", rt.ir_ty());
                            }
                            continue;
                        }
                    }
                    self.emit_stmt(s);
                }
                let v = self.reg();
                let _ = writeln!(self.body, "  {v} = load {}, ptr {res_slot}", rt.ir_ty());
                Some(v)
            }
        } else {
            for s in body {
                if self.terminated {
                    break;
                }
                self.emit_stmt(s);
            }
            None
        };

        self.emit_top_scope_releases();
        self.extra_types.borrow_mut().truncate(base_extra);
        self.pop_env();
        res
    }

    fn emit_fused_pipeline(
        &mut self,
        root_expr: &Expr,
        root_elem: &LTy,
        inter_stages: &[(bool, &Expr)], // (is_map, lam)
        sink_field: &str,
        sink_args: &[CallArg],
    ) -> Option<(String, LTy)> {
        if !Self::is_pipe_copy_scalar(root_elem) {
            return None;
        }
        let has_math_shadow = self.lookup_slot("math").is_some();
        let is_short_circuit = matches!(sink_field, "any" | "all" | "find");
        let allow_div_mod = !is_short_circuit;

        // Validate sink first.
        let (sink_lam, reduce_init): (&Expr, Option<&Expr>) = match sink_field {
            "reduce" if sink_args.len() == 2 => (&sink_args[1].value, Some(&sink_args[0].value)),
            "count" | "any" | "all" | "find" | "map" | "filter" | "forEach"
                if sink_args.len() == 1 =>
            {
                (&sink_args[0].value, None)
            }
            _ => return None,
        };
        let sink_params_expected = if reduce_init.is_some() { 2 } else { 1 };
        let Expr::Lambda {
            params: sink_params,
            ret: sink_ret_ann,
            body: sink_body,
            is_expr: sink_is_expr,
            ..
        } = sink_lam
        else {
            return None;
        };
        if !Self::pipe_lambda_is_pure(sink_lam, sink_params_expected, allow_div_mod, has_math_shadow) {
            return None;
        }
        if sink_field != "forEach" && !*sink_is_expr {
            return None;
        }

        // Validate all intermediate stages and compute element types before emitting any IR.
        let mut stage_plans: Vec<(bool, &Expr, LTy, LTy)> = Vec::with_capacity(inter_stages.len());
        let mut cur_ty = root_elem.clone();
        for &(is_map, lam) in inter_stages {
            if !Self::pipe_lambda_is_pure(lam, 1, allow_div_mod, has_math_shadow) {
                return None;
            }
            let Expr::Lambda { params, ret, body, is_expr, .. } = lam else {
                return None;
            };
            if !*is_expr {
                return None;
            }
            let p_ty = params
                .first()
                .and_then(|p| p.ty.as_ref())
                .map(|t| self.lty(t))
                .unwrap_or_else(|| cur_ty.clone());
            if !Self::is_pipe_copy_scalar(&p_ty) {
                return None;
            }
            let out_ty = if is_map {
                let ot = ret
                    .as_ref()
                    .map(|t| self.lty(t))
                    .unwrap_or_else(|| self.infer_lambda_body_ret(params, &[p_ty.clone()], body, *is_expr));
                if !Self::is_pipe_copy_scalar(&ot) {
                    return None;
                }
                ot
            } else {
                let pt = ret
                    .as_ref()
                    .map(|t| self.lty(t))
                    .unwrap_or_else(|| self.infer_lambda_body_ret(params, &[p_ty.clone()], body, *is_expr));
                if pt != LTy::Bool {
                    return None;
                }
                cur_ty.clone()
            };
            stage_plans.push((is_map, lam, p_ty, out_ty.clone()));
            cur_ty = out_ty;
        }

        // Must have at least 2 total stages (inter_stages + sink).
        if stage_plans.is_empty() {
            return None;
        }

        let sink_p_ty = sink_params
            .get(if reduce_init.is_some() { 1 } else { 0 })
            .and_then(|p| p.ty.as_ref())
            .map(|t| self.lty(t))
            .unwrap_or_else(|| cur_ty.clone());
        let acc_ty_opt = reduce_init.map(|init_e| self.infer_lty(init_e));
        let sink_out_ty = match sink_field {
            "reduce" => acc_ty_opt.clone().unwrap(),
            "count" => LTy::Int,
            "any" | "all" => {
                let pt = sink_ret_ann
                    .as_ref()
                    .map(|t| self.lty(t))
                    .unwrap_or_else(|| self.infer_lambda_body_ret(sink_params, &[sink_p_ty.clone()], sink_body, *sink_is_expr));
                if pt != LTy::Bool {
                    return None;
                }
                LTy::Bool
            }
            "find" => {
                let pt = sink_ret_ann
                    .as_ref()
                    .map(|t| self.lty(t))
                    .unwrap_or_else(|| self.infer_lambda_body_ret(sink_params, &[sink_p_ty.clone()], sink_body, *sink_is_expr));
                if pt != LTy::Bool {
                    return None;
                }
                LTy::Opt(Box::new(cur_ty.clone()))
            }
            "filter" => {
                let pt = sink_ret_ann
                    .as_ref()
                    .map(|t| self.lty(t))
                    .unwrap_or_else(|| self.infer_lambda_body_ret(sink_params, &[sink_p_ty.clone()], sink_body, *sink_is_expr));
                if pt != LTy::Bool {
                    return None;
                }
                LTy::Array(Box::new(cur_ty.clone()))
            }
            "map" => {
                let ot = sink_ret_ann
                    .as_ref()
                    .map(|t| self.lty(t))
                    .unwrap_or_else(|| self.infer_lambda_body_ret(sink_params, &[sink_p_ty.clone()], sink_body, *sink_is_expr));
                LTy::Array(Box::new(ot))
            }
            "forEach" => LTy::Void,
            _ => return None,
        };

        // ── All gates passed! Emit fused loop IR atomically. ──
        let acc_p = if let (Some(init_e), Some(acc_ty)) = (reduce_init, &acc_ty_opt) {
            let init_raw = self.emit_expr(init_e, Some(acc_ty));
            let init_v = if matches!(init_e, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. })
                || Self::is_borrowed_class_expr(init_e)
            {
                self.emit_val_own_retain(&init_raw, acc_ty)
            } else {
                init_raw
            };
            let ap = self.reg();
            let _ = writeln!(self.body, "  {ap} = alloca {}", acc_ty.ir_ty());
            let _ = writeln!(self.body, "  store {} {init_v}, ptr {ap}", acc_ty.ir_ty());
            Some(ap)
        } else {
            None
        };

        let obj_v = self.emit_expr(root_expr, None);
        let is_fresh = Self::is_fresh_arr_expr(root_expr);
        let guard_arr = if is_fresh {
            obj_v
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

        let out_arr = if let LTy::Array(ref out_elem) = sink_out_ty {
            let oa = self.reg();
            if matches!(out_elem.as_ref(), LTy::Class(_) | LTy::Fn { .. }) {
                let _ = writeln!(self.body, "  {oa} = call ptr @cune_arr_new_obj()");
            } else if matches!(out_elem.as_ref(), LTy::Array(_)) {
                let _ = writeln!(self.body, "  {oa} = call ptr @cune_arr_new_arr()");
            } else {
                let _ = writeln!(self.body, "  {oa} = call ptr @cune_arr_new(i64 {})", out_elem.size_bytes());
            }
            Some(oa)
        } else {
            None
        };
        let scalar_res: Option<String> = match sink_field {
            "any" => {
                let rp = self.reg();
                let _ = writeln!(self.body, "  {rp} = alloca i1");
                let _ = writeln!(self.body, "  store i1 false, ptr {rp}");
                Some(rp)
            }
            "all" => {
                let rp = self.reg();
                let _ = writeln!(self.body, "  {rp} = alloca i1");
                let _ = writeln!(self.body, "  store i1 true, ptr {rp}");
                Some(rp)
            }
            "count" => {
                let rp = self.reg();
                let _ = writeln!(self.body, "  {rp} = alloca i64");
                let _ = writeln!(self.body, "  store i64 0, ptr {rp}");
                Some(rp)
            }
            "find" => {
                let rp = self.reg();
                let _ = writeln!(self.body, "  {rp} = alloca {}", sink_out_ty.ir_ty());
                let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {rp}", sink_out_ty.ir_ty());
                Some(rp)
            }
            _ => None,
        };

        let len = self.reg();
        let data = self.reg();
        let tb_elem = self.tbaa_arr_md(5);
        let _ = writeln!(self.body, "  {len} = call i64 @cune_arr_len(ptr {guard_arr})");
        let _ = writeln!(self.body, "  {data} = call ptr @cune_arr_data(ptr {guard_arr})");
        let iptr = self.reg();
        let _ = writeln!(self.body, "  {iptr} = alloca i64");
        let _ = writeln!(self.body, "  store i64 0, ptr {iptr}");

        let hdr = self.lbl("pf_cond");
        let bd = self.lbl("pf_body");
        let step = self.lbl("pf_step");
        let end_l = self.lbl("pf_end");
        let _ = writeln!(self.body, "  br label %{hdr}");
        let _ = writeln!(self.body, "{hdr}:");
        let cur = self.reg();
        let cmp = self.reg();
        let _ = writeln!(self.body, "  {cur} = load i64, ptr {iptr}");
        let _ = writeln!(self.body, "  {cmp} = icmp slt i64 {cur}, {len}");
        let _ = writeln!(self.body, "  br i1 {cmp}, label %{bd}, label %{end_l}");
        let _ = writeln!(self.body, "{bd}:");
        self.terminated = false;

        let slot_ty = if *root_elem == LTy::Bool { "i8" } else { root_elem.ir_ty() };
        let ep = self.reg();
        let ev_raw = self.reg();
        let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {slot_ty}, ptr {data}, i64 {cur}");
        let _ = writeln!(self.body, "  {ev_raw} = load {slot_ty}, ptr {ep}{tb_elem}");
        let mut cur_val = if *root_elem == LTy::Bool {
            let b = self.reg();
            let _ = writeln!(self.body, "  {b} = trunc i8 {ev_raw} to i1");
            b
        } else {
            ev_raw
        };
        let mut cur_ty = root_elem.clone();

        for (is_map, lam, p_ty, out_ty) in stage_plans {
            let Expr::Lambda { params, body, is_expr, .. } = lam else {
                unreachable!();
            };
            let av = self.coerce_val_to_lty(cur_val.clone(), &cur_ty, &p_ty);
            if is_map {
                cur_val = self.emit_pipe_stage_body(params, &[(av, p_ty)], body, *is_expr, Some(&out_ty))?;
                cur_ty = out_ty;
            } else {
                let pred = self.emit_pipe_stage_body(params, &[(av, p_ty)], body, *is_expr, Some(&LTy::Bool))?;
                let keep_l = self.lbl("pf_keep");
                let _ = writeln!(self.body, "  br i1 {pred}, label %{keep_l}, label %{step}");
                let _ = writeln!(self.body, "{keep_l}:");
                self.terminated = false;
            }
        }

        // Emit sink.
        match sink_field {
            "reduce" => {
                let acc_ty = acc_ty_opt.as_ref().unwrap();
                let ap = acc_p.as_ref().unwrap();
                let old_acc = self.reg();
                let _ = writeln!(self.body, "  {old_acc} = load {}, ptr {ap}", acc_ty.ir_ty());
                let el_av = self.coerce_val_to_lty(cur_val, &cur_ty, &sink_p_ty);
                let new_acc = self.emit_pipe_stage_body(
                    sink_params,
                    &[(old_acc.clone(), acc_ty.clone()), (el_av, sink_p_ty)],
                    sink_body,
                    *sink_is_expr,
                    Some(acc_ty),
                )?;
                self.emit_val_own_release(&old_acc, acc_ty);
                let _ = writeln!(self.body, "  store {} {new_acc}, ptr {ap}", acc_ty.ir_ty());
                let _ = writeln!(self.body, "  br label %{step}");
            }
            "count" => {
                let srp = scalar_res.as_ref().unwrap();
                let av = self.coerce_val_to_lty(cur_val, &cur_ty, &sink_p_ty);
                let pred = self.emit_pipe_stage_body(sink_params, &[(av, sink_p_ty)], sink_body, *sink_is_expr, Some(&LTy::Bool))?;
                let inc_l = self.lbl("pf_cnt");
                let _ = writeln!(self.body, "  br i1 {pred}, label %{inc_l}, label %{step}");
                let _ = writeln!(self.body, "{inc_l}:");
                let c0 = self.reg();
                let c1 = self.reg();
                let _ = writeln!(self.body, "  {c0} = load i64, ptr {srp}");
                let _ = writeln!(self.body, "  {c1} = add nsw i64 {c0}, 1");
                let _ = writeln!(self.body, "  store i64 {c1}, ptr {srp}");
                let _ = writeln!(self.body, "  br label %{step}");
            }
            "any" => {
                let srp = scalar_res.as_ref().unwrap();
                let av = self.coerce_val_to_lty(cur_val, &cur_ty, &sink_p_ty);
                let pred = self.emit_pipe_stage_body(sink_params, &[(av, sink_p_ty)], sink_body, *sink_is_expr, Some(&LTy::Bool))?;
                let hit = self.lbl("pf_any");
                let _ = writeln!(self.body, "  br i1 {pred}, label %{hit}, label %{step}");
                let _ = writeln!(self.body, "{hit}:");
                let _ = writeln!(self.body, "  store i1 true, ptr {srp}");
                let _ = writeln!(self.body, "  br label %{end_l}");
            }
            "all" => {
                let srp = scalar_res.as_ref().unwrap();
                let av = self.coerce_val_to_lty(cur_val, &cur_ty, &sink_p_ty);
                let pred = self.emit_pipe_stage_body(sink_params, &[(av, sink_p_ty)], sink_body, *sink_is_expr, Some(&LTy::Bool))?;
                let miss = self.lbl("pf_all");
                let _ = writeln!(self.body, "  br i1 {pred}, label %{step}, label %{miss}");
                let _ = writeln!(self.body, "{miss}:");
                let _ = writeln!(self.body, "  store i1 false, ptr {srp}");
                let _ = writeln!(self.body, "  br label %{end_l}");
            }
            "find" => {
                let srp = scalar_res.as_ref().unwrap();
                let av = self.coerce_val_to_lty(cur_val.clone(), &cur_ty, &sink_p_ty);
                let pred = self.emit_pipe_stage_body(sink_params, &[(av, sink_p_ty)], sink_body, *sink_is_expr, Some(&LTy::Bool))?;
                let hit = self.lbl("pf_find");
                let _ = writeln!(self.body, "  br i1 {pred}, label %{hit}, label %{step}");
                let _ = writeln!(self.body, "{hit}:");
                let w1 = self.reg();
                let w2 = self.reg();
                let _ = writeln!(self.body, "  {w1} = insertvalue {} zeroinitializer, i1 true, 0", sink_out_ty.ir_ty());
                let _ = writeln!(self.body, "  {w2} = insertvalue {} {w1}, {} {cur_val}, 1", sink_out_ty.ir_ty(), cur_ty.ir_ty());
                let _ = writeln!(self.body, "  store {} {w2}, ptr {srp}", sink_out_ty.ir_ty());
                let _ = writeln!(self.body, "  br label %{end_l}");
            }
            "filter" => {
                let oa = out_arr.as_ref().unwrap();
                let av = self.coerce_val_to_lty(cur_val.clone(), &cur_ty, &sink_p_ty);
                let pred = self.emit_pipe_stage_body(sink_params, &[(av, sink_p_ty)], sink_body, *sink_is_expr, Some(&LTy::Bool))?;
                let keep_l = self.lbl("pf_fkeep");
                let _ = writeln!(self.body, "  br i1 {pred}, label %{keep_l}, label %{step}");
                let _ = writeln!(self.body, "{keep_l}:");
                if matches!(cur_ty, LTy::Int | LTy::Float | LTy::Bool) {
                    self.emit_arr_push_fast(oa, &cur_val, &cur_ty);
                } else {
                    let tmp = self.reg();
                    let _ = writeln!(self.body, "  {tmp} = alloca {}", cur_ty.ir_ty());
                    let _ = writeln!(self.body, "  store {} {cur_val}, ptr {tmp}", cur_ty.ir_ty());
                    let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {oa}, ptr {tmp})");
                }
                let _ = writeln!(self.body, "  br label %{step}");
            }
            "map" => {
                let oa = out_arr.as_ref().unwrap();
                let LTy::Array(ref out_elem) = sink_out_ty else {
                    unreachable!();
                };
                let av = self.coerce_val_to_lty(cur_val, &cur_ty, &sink_p_ty);
                let rv = self.emit_pipe_stage_body(sink_params, &[(av, sink_p_ty)], sink_body, *sink_is_expr, Some(out_elem))?;
                if matches!(
                    out_elem.as_ref(),
                    LTy::Int | LTy::Float | LTy::Bool | LTy::Str | LTy::Path | LTy::File
                ) {
                    self.emit_arr_push_fast(oa, &rv, out_elem.as_ref());
                } else {
                    let tmp = self.reg();
                    let _ = writeln!(self.body, "  {tmp} = alloca {}", out_elem.ir_ty());
                    let _ = writeln!(self.body, "  store {} {rv}, ptr {tmp}", out_elem.ir_ty());
                    let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {oa}, ptr {tmp})");
                }
                let _ = writeln!(self.body, "  br label %{step}");
            }
            "forEach" => {
                let av = self.coerce_val_to_lty(cur_val, &cur_ty, &sink_p_ty);
                let _ = self.emit_pipe_stage_body(sink_params, &[(av, sink_p_ty)], sink_body, *sink_is_expr, None);
                let _ = writeln!(self.body, "  br label %{step}");
            }
            _ => unreachable!(),
        }

        let _ = writeln!(self.body, "{step}:");
        let cur2 = self.reg();
        let nxt = self.reg();
        let _ = writeln!(self.body, "  {cur2} = load i64, ptr {iptr}");
        let _ = writeln!(self.body, "  {nxt} = add nsw i64 {cur2}, 1");
        let _ = writeln!(self.body, "  store i64 {nxt}, ptr {iptr}");
        let _ = writeln!(self.body, "  br label %{hdr}");
        let _ = writeln!(self.body, "{end_l}:");
        self.active_iter_guards.pop();
        let _ = writeln!(self.body, "  call void @cune_arr_iter_exit(ptr {guard_arr})");
        let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {guard_arr})");
        self.terminated = false;

        let res_v = if let Some(oa) = out_arr {
            oa
        } else if let Some(srp) = scalar_res {
            let out = self.reg();
            let _ = writeln!(self.body, "  {out} = load {}, ptr {srp}", sink_out_ty.ir_ty());
            out
        } else if let Some(ap) = acc_p {
            let out = self.reg();
            let _ = writeln!(self.body, "  {out} = load {}, ptr {ap}", sink_out_ty.ir_ty());
            out
        } else {
            "0".into()
        };
        Some((res_v, sink_out_ty))
    }

    /// Try to fuse a nested `.map`/`.filter` chain ending in `field(args)`.
    pub(super) fn try_emit_fused_pipeline_call(
        &mut self,
        object: &Expr,
        field: &str,
        args: &[CallArg],
    ) -> Option<(String, LTy)> {
        let (root_expr, stages) = Self::extract_pipe_stages(object);
        if stages.is_empty() {
            return None;
        }
        let LTy::Array(root_elem) = self.infer_lty(root_expr) else {
            return None;
        };
        self.emit_fused_pipeline(root_expr, root_elem.as_ref(), &stages, field, args)
    }

    /// Try to fuse consecutive single-use immutable `let` pipeline bindings
    /// (e.g. `let s1 = xs.map(...); let s2 = s1.filter(...); let acc = s2.reduce(...);`).
    pub(super) fn try_emit_fused_pipeline_stmts(&mut self, stmts: &[Stmt]) -> Option<usize> {
        if stmts.len() < 2 {
            return None;
        }
        let Stmt::Let { is_var: false, name: first_name, ty: first_ty, init: first_init, .. } =
            &stmts[0]
        else {
            return None;
        };
        let (root_expr, first_stages) = Self::extract_pipe_stages(first_init);
        if first_stages.is_empty() {
            return None;
        }
        let LTy::Array(root_elem) = self.infer_lty(root_expr) else {
            return None;
        };
        if !Self::is_pipe_copy_scalar(&root_elem) {
            return None;
        }
        if first_ty.is_some() {
            return None;
        }
        if Self::count_ident_in_stmts(&stmts[1..], first_name) != 1 {
            return None;
        }
        if Self::count_ident_in_expr(root_expr, first_name) != 0
            || first_stages.iter().any(|(_, l)| Self::count_ident_in_expr(l, first_name) != 0)
        {
            return None;
        }

        let mut all_stages: Vec<(bool, &Expr)> = first_stages;
        let mut prev_name: &str = first_name.as_str();
        let mut j = 1usize;

        while j < stmts.len() {
            match &stmts[j] {
                Stmt::Let { is_var, name, ty, init, .. } => {
                    // Check if this statement is another intermediate `.map`/`.filter` stage
                    // that is itself strictly single-use in the next statement.
                    let (sub_root, sub_stages) = Self::extract_pipe_stages(init);
                    if !is_var
                        && ty.is_none()
                        && !sub_stages.is_empty()
                        && matches!(sub_root, Expr::Ident(n, _) if n == prev_name)
                        && j + 1 < stmts.len()
                        && Self::count_ident_in_stmts(&stmts[j + 1..], name) == 1
                        && Self::count_ident_in_expr(root_expr, name) == 0
                        && all_stages.iter().all(|(_, l)| Self::count_ident_in_expr(l, name) == 0)
                        && sub_stages.iter().all(|(_, l)| Self::count_ident_in_expr(l, name) == 0)
                    {
                        // Check if the next statement actually consumes `name` as a pipeline receiver.
                        let next_consumes = match &stmts[j + 1] {
                            Stmt::Let { init: ni, .. } | Stmt::Expr(ni, _) => {
                                if let Expr::Call { callee, .. } = ni {
                                    if let Expr::Field { object, field, .. } = callee.as_ref() {
                                        let (nr, _) = Self::extract_pipe_stages(object);
                                        matches!(nr, Expr::Ident(nn, _) if nn == name)
                                            && matches!(
                                                field.as_str(),
                                                "map"
                                                    | "filter"
                                                    | "reduce"
                                                    | "count"
                                                    | "any"
                                                    | "all"
                                                    | "find"
                                                    | "forEach"
                                            )
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            }
                            _ => false,
                        };
                        if next_consumes {
                            all_stages.extend(sub_stages);
                            prev_name = name.as_str();
                            j += 1;
                            continue;
                        }
                    }

                    // Otherwise try to treat `stmts[j]` as the final sink statement.
                    let Expr::Call { callee, args, .. } = init else {
                        return None;
                    };
                    let Expr::Field { object, field, .. } = callee.as_ref() else {
                        return None;
                    };
                    if !matches!(
                        field.as_str(),
                        "reduce" | "count" | "any" | "all" | "find" | "map" | "filter" | "forEach"
                    ) || field == "forEach"
                    {
                        return None;
                    }
                    let (sink_root, extra_stages) = Self::extract_pipe_stages(object);
                    if !matches!(sink_root, Expr::Ident(n, _) if n == prev_name) {
                        return None;
                    }
                    all_stages.extend(extra_stages);
                    let (res_v, out_ty) = self.emit_fused_pipeline(
                        root_expr,
                        root_elem.as_ref(),
                        &all_stages,
                        field,
                        args,
                    )?;
                    if let Some(t) = ty {
                        // Type annotation mismatch shouldn't happen after sema, but guard anyway.
                        let ann = self.lty(t);
                        let coerced = self.coerce_val_to_lty(res_v, &out_ty, &ann);
                        let ap = self.reg();
                        let _ = writeln!(self.body, "  {ap} = alloca {}", ann.ir_ty());
                        let _ = writeln!(self.body, "  store {} {coerced}, ptr {ap}", ann.ir_ty());
                        self.bind_slot(name.clone(), ap, ann);
                    } else {
                        let ap = self.reg();
                        let _ = writeln!(self.body, "  {ap} = alloca {}", out_ty.ir_ty());
                        let _ = writeln!(self.body, "  store {} {res_v}, ptr {ap}", out_ty.ir_ty());
                        self.bind_slot(name.clone(), ap, out_ty);
                    }
                    return Some(j + 1);
                }
                Stmt::Expr(e, _) => {
                    let Expr::Call { callee, args, .. } = e else {
                        return None;
                    };
                    let Expr::Field { object, field, .. } = callee.as_ref() else {
                        return None;
                    };
                    if !matches!(
                        field.as_str(),
                        "reduce" | "count" | "any" | "all" | "find" | "map" | "filter" | "forEach"
                    ) {
                        return None;
                    }
                    let (sink_root, extra_stages) = Self::extract_pipe_stages(object);
                    if !matches!(sink_root, Expr::Ident(n, _) if n == prev_name) {
                        return None;
                    }
                    all_stages.extend(extra_stages);
                    let (res_v, out_ty) = self.emit_fused_pipeline(
                        root_expr,
                        root_elem.as_ref(),
                        &all_stages,
                        field,
                        args,
                    )?;
                    self.emit_val_own_release(&res_v, &out_ty);
                    return Some(j + 1);
                }
                _ => return None,
            }
        }
        None
    }

}
