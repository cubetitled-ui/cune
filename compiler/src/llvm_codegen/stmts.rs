use super::*;

impl LlvmCodegen {
    pub(super) fn emit_stmt(&mut self, stmt: &Stmt) {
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
                if hinted.is_none()
                    && (init_ty == LTy::Void
                        || (matches!(init, Expr::Or { .. }) && init_ty == LTy::UnitRes))
                {
                    let _ = self.emit_expr(init, None);
                    return;
                }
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
                let is_borrowed_col = matches!(init, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. });
                let mut is_elided_borrow = false;
                if matches!(&val_ty, LTy::Array(_) | LTy::Bytes) && is_borrowed_col {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_clone(ptr {val})");
                    val = r;
                } else if matches!(&val_ty, LTy::Chan(_)) && is_borrowed_col {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_clone(ptr {val})");
                    val = r;
                } else if let LTy::Map(k, _) = &val_ty && is_borrowed_col {
                    let cf = if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" };
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                    val = r;
                } else if let LTy::Set(e) = &val_ty && is_borrowed_col {
                    let cf = format!("{}_clone", Self::set_kind(e.as_ref()).0);
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                    val = r;
                } else if matches!(&val_ty, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(init) {
                    if self.borrow_next_let
                        && matches!(init, Expr::Index { .. } | Expr::Field { .. })
                        && matches!(&val_ty, LTy::Class(_) | LTy::Fn { .. })
                    {
                        is_elided_borrow = true;
                    } else {
                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
                    }
                } else if matches!(&val_ty, LTy::Trait(_)) && Self::is_borrowed_class_expr(init) {
                    if self.borrow_next_let && matches!(init, Expr::Index { .. } | Expr::Field { .. }) {
                        is_elided_borrow = true;
                    } else {
                        let obj_p = self.reg();
                        let _ = writeln!(self.body, "  {obj_p} = extractvalue %CuneTrait {val}, 0");
                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {obj_p})");
                    }
                } else if matches!(&val_ty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }))
                    && Self::is_borrowed_class_expr(init)
                {
                    self.emit_opt_retain_val(&val, &val_ty);
                } else if self.borrow_next_let
                    && matches!(init, Expr::Or { .. })
                    && matches!(&val_ty, LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. })
                {
                    is_elided_borrow = true;
                }
                if self.terminated {
                    return;
                }
                let ap = self.reg();
                let _ = writeln!(self.body, "  {ap} = alloca {}", val_ty.ir_ty());
                let _ = writeln!(self.body, "  store {} {val}, ptr {ap}", val_ty.ir_ty());
                if is_elided_borrow {
                    self.bind_slot_borrowed(name.clone(), ap, val_ty);
                } else {
                    self.bind_slot(name.clone(), ap, val_ty);
                }
            }
            Stmt::Assign { target, op, value, .. } => {
                match target {
                    Expr::Ident(name, _) => {
                        if let Some(slot) = self.lookup_slot(name) {
                            // Fast-path: amortized O(1) in-place append for provably unaliased local `var` str.
                            if slot.ty == LTy::Str && self.grow_str_vars.contains(name) {
                                let rhs_opt = match (op, value) {
                                    (AssignOp::PlusEq, rhs) => Some(rhs),
                                    (
                                        AssignOp::Assign,
                                        Expr::Binary { op: BinOp::Add, lhs, rhs, .. },
                                    ) if matches!(lhs.as_ref(), Expr::Ident(ln, _) if ln == name) => {
                                        Some(rhs.as_ref())
                                    }
                                    _ => None,
                                };
                                if let Some(rhs_e) = rhs_opt {
                                    let cur = self.load_slot(&slot);
                                    if let Expr::InterpStr(segs, _) = rhs_e {
                                        if segs.len() == 2 {
                                            match (&segs[0], &segs[1]) {
                                                (
                                                    InterpSegment::Text(lit),
                                                    InterpSegment::Expr { expr: ie, debug: false },
                                                ) if self.infer_lty(ie) == LTy::Int => {
                                                    let lp = self.emit_str_ptr(lit);
                                                    let iv = self.emit_expr(ie, Some(&LTy::Int));
                                                    let next = self.reg();
                                                    let _ = writeln!(self.body, "  {next} = call ptr @cune_str_cat_unique_lit_int(ptr {cur}, ptr {lp}, i64 {iv})");
                                                    let _ = writeln!(self.body, "  store ptr {next}, ptr {}", slot.ptr);
                                                    return;
                                                }
                                                (
                                                    InterpSegment::Expr { expr: ie, debug: false },
                                                    InterpSegment::Text(lit),
                                                ) if self.infer_lty(ie) == LTy::Int => {
                                                    let iv = self.emit_expr(ie, Some(&LTy::Int));
                                                    let lp = self.emit_str_ptr(lit);
                                                    let next = self.reg();
                                                    let _ = writeln!(self.body, "  {next} = call ptr @cune_str_cat_unique_int_lit(ptr {cur}, i64 {iv}, ptr {lp})");
                                                    let _ = writeln!(self.body, "  store ptr {next}, ptr {}", slot.ptr);
                                                    return;
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                    let rv = self.emit_expr(rhs_e, Some(&LTy::Str));
                                    let next = self.reg();
                                    let _ = writeln!(self.body, "  {next} = call ptr @cune_str_cat_unique(ptr {cur}, ptr {rv})");
                                    let _ = writeln!(self.body, "  store ptr {next}, ptr {}", slot.ptr);
                                    return;
                                }
                            }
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
                            let mut final_v = if matches!(op, AssignOp::Assign) {
                                rhs
                            } else {
                                let cur = self.load_slot(&slot);
                                self.emit_assign_op_val(op, &slot.ty, &cur, &rhs)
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
                                LTy::Array(_) | LTy::Bytes => {
                                    if matches!(value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. }) {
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
                                    if matches!(value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. }) {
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
                                    if matches!(value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. }) {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {final_v})");
                                        final_v = r;
                                    }
                                    let old_v = self.load_slot(&slot);
                                    let _ = writeln!(self.body, "  call void @{ff}(ptr {old_v})");
                                }
                                LTy::Chan(_) => {
                                    if matches!(value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. }) {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_clone(ptr {final_v})");
                                        final_v = r;
                                    }
                                    let old_v = self.load_slot(&slot);
                                    let _ = writeln!(self.body, "  call void @cune_chan_release(ptr {old_v})");
                                }
                                LTy::File => {
                                    let old_v = self.load_slot(&slot);
                                    let _ = writeln!(self.body, "  call void @cune_file_free(ptr {old_v})");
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
                                } else if matches!(fty, LTy::Trait(_)) {
                                    let actual = self.infer_lty(value);
                                    let raw = self.emit_expr(value, Some(&fty));
                                    let tv = self.coerce_val_to_lty(raw, &actual, &fty);
                                    let snippet = self.fmt_link_trait_field(&fp, &tv);
                                    self.body.push_str(&snippet);
                                    if !Self::is_borrowed_class_expr(value) {
                                        let obj = self.reg();
                                        let _ = writeln!(self.body, "  {obj} = extractvalue %CuneTrait {tv}, 0");
                                        let _ = writeln!(self.body, "  call void @cune_release(ptr {obj})");
                                    }
                                } else if matches!(&fty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. })) {
                                    let opt_v = self.emit_opt_wrap(value, &fty);
                                    let snippet = self.fmt_link_opt_class_field(&fp, &opt_v);
                                    self.body.push_str(&snippet);
                                    if !Self::is_borrowed_class_expr(value) {
                                        self.emit_opt_release_val(&opt_v, &fty);
                                    }
                                } else if matches!(&fty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Trait(_))) {
                                    let opt_v = self.emit_opt_wrap(value, &fty);
                                    let snippet = self.fmt_link_opt_trait_field(&fp, &opt_v);
                                    self.body.push_str(&snippet);
                                    if !Self::is_borrowed_class_expr(value) {
                                        self.emit_opt_release_val(&opt_v, &fty);
                                    }
                                } else if matches!(fty, LTy::Chan(_)) {
                                    let rhs = self.emit_expr(value, Some(&fty));
                                    let cloned = self.reg();
                                    let old = self.reg();
                                    let _ = writeln!(self.body, "  {cloned} = call ptr @cune_chan_clone(ptr {rhs})");
                                    if !Self::is_borrowed_class_expr(value) {
                                        let _ = writeln!(self.body, "  call void @cune_chan_release(ptr {rhs})");
                                    }
                                    let _ = writeln!(self.body, "  {old} = load ptr, ptr {fp}");
                                    let _ = writeln!(self.body, "  call void @cune_chan_release(ptr {old})");
                                    let _ = writeln!(self.body, "  store ptr {cloned}, ptr {fp}");
                                } else if !self.emit_ref_field_assign(&fp, &fty, value, op) {
                                    let rhs = self.emit_expr(value, Some(&fty));
                                    let tb = self.tbaa_class_md();
                                    let final_v = if matches!(op, AssignOp::Assign) {
                                        rhs
                                    } else {
                                        let cur = self.reg();
                                        let _ = writeln!(self.body, "  {cur} = load {}, ptr {fp}{tb}", fty.ir_ty());
                                        self.emit_assign_op_val(op, &fty, &cur, &rhs)
                                    };
                                    let _ = writeln!(self.body, "  store {} {final_v}, ptr {fp}{tb}", fty.ir_ty());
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
                            } else if matches!(fty, LTy::Trait(_)) {
                                let actual = self.infer_lty(value);
                                let raw = self.emit_expr(value, Some(&fty));
                                let tv = self.coerce_val_to_lty(raw, &actual, &fty);
                                let snippet = self.fmt_link_trait_field(&fp, &tv);
                                self.body.push_str(&snippet);
                                if !Self::is_borrowed_class_expr(value) {
                                    let obj = self.reg();
                                    let _ = writeln!(self.body, "  {obj} = extractvalue %CuneTrait {tv}, 0");
                                    let _ = writeln!(self.body, "  call void @cune_release(ptr {obj})");
                                }
                            } else if matches!(&fty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. })) {
                                let opt_v = self.emit_opt_wrap(value, &fty);
                                let snippet = self.fmt_link_opt_class_field(&fp, &opt_v);
                                self.body.push_str(&snippet);
                                if !Self::is_borrowed_class_expr(value) {
                                    self.emit_opt_release_val(&opt_v, &fty);
                                }
                            } else if matches!(&fty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Trait(_))) {
                                let opt_v = self.emit_opt_wrap(value, &fty);
                                let snippet = self.fmt_link_opt_trait_field(&fp, &opt_v);
                                self.body.push_str(&snippet);
                                if !Self::is_borrowed_class_expr(value) {
                                    self.emit_opt_release_val(&opt_v, &fty);
                                }
                            } else if matches!(fty, LTy::Chan(_)) {
                                let rhs = self.emit_expr(value, Some(&fty));
                                let cloned = self.reg();
                                let old = self.reg();
                                let _ = writeln!(self.body, "  {cloned} = call ptr @cune_chan_clone(ptr {rhs})");
                                if !Self::is_borrowed_class_expr(value) {
                                    let _ = writeln!(self.body, "  call void @cune_chan_release(ptr {rhs})");
                                }
                                let _ = writeln!(self.body, "  {old} = load ptr, ptr {fp}");
                                let _ = writeln!(self.body, "  call void @cune_chan_release(ptr {old})");
                                let _ = writeln!(self.body, "  store ptr {cloned}, ptr {fp}");
                            } else if !self.emit_ref_field_assign(&fp, &fty, value, op) {
                                let rhs = self.emit_expr(value, Some(&fty));
                                let tb = self.tbaa_class_md();
                                let final_v = if matches!(op, AssignOp::Assign) {
                                    rhs
                                } else {
                                    let cur = self.reg();
                                    let _ = writeln!(self.body, "  {cur} = load {}, ptr {fp}{tb}", fty.ir_ty());
                                    self.emit_assign_op_val(op, &fty, &cur, &rhs)
                                };
                                let _ = writeln!(self.body, "  store {} {final_v}, ptr {fp}{tb}", fty.ir_ty());
                            }
                        }
                    }
                    Expr::Index { object, index, .. } => {
                        let obj_ty = self.infer_lty(object);
                        match obj_ty {
                            LTy::Array(_) | LTy::Bytes => {
                                let (is_bytes, elem_ty) = match obj_ty {
                                    LTy::Array(e) => (false, e),
                                    LTy::Bytes => (true, Box::new(LTy::Int)),
                                    _ => unreachable!(),
                                };
                                let local_view = if let Expr::Ident(an, _) = object.as_ref() {
                                    self.hoisted_local_arr_views.get(an).cloned()
                                } else {
                                    None
                                };
                                let arr_p = if let Some(vw) = &local_view {
                                    vw.arr_ptr.clone()
                                } else {
                                    self.emit_expr(object, None)
                                };
                                let idx_v = self.emit_expr(index, Some(&LTy::Int));
                                let rhs_v = self.emit_expr(value, Some(&elem_ty));
                                let is_flat = matches!(
                                    elem_ty.as_ref(),
                                    LTy::Int | LTy::Float | LTy::Bool | LTy::Enum(_)
                                );
                                if is_flat {
                                    let is_proven_write = match (object.as_ref(), index.as_ref()) {
                                        (Expr::Ident(an, _), Expr::Ident(iv, _)) => self
                                            .flat_write_safe
                                            .get(iv)
                                            .map(|s| s.contains(an.as_str()))
                                            .unwrap_or(false),
                                        (
                                            Expr::Ident(an, _),
                                            Expr::Binary { op: BinOp::Add, lhs, rhs, .. },
                                        ) => {
                                            (matches!(lhs.as_ref(), Expr::Ident(a, _)
                                                if self.flat_write_safe.get(a).is_some_and(|s| s.contains(an.as_str()))
                                                    && self.affine_proven_base(an, a, rhs)))
                                                || (matches!(rhs.as_ref(), Expr::Ident(b, _)
                                                    if self.flat_write_safe.get(b).is_some_and(|s| s.contains(an.as_str()))
                                                        && self.affine_proven_base(an, b, lhs)))
                                        },
                                        _ => false,
                                    };
                                    if is_proven_write {
                                        let tb_data = self.tbaa_arr_md(0);
                                        let tb_elem = self.tbaa_arr_md(5);
                                        let ep = self.reg();
                                        let data_p = if let Some(vw) = local_view.as_ref() {
                                            vw.data.clone()
                                        } else if let Expr::Ident(an, _) = object.as_ref()
                                            && let Some(hp) = self.hoisted_arr_data.get(an)
                                        {
                                            hp.clone()
                                        } else {
                                            let dp = self.reg();
                                            let _ = writeln!(self.body, "  {dp} = load ptr, ptr {arr_p}{tb_data}");
                                            dp
                                        };
                                        let alias_md = if let Expr::Ident(an, _) = object.as_ref()
                                            && self.hoisted_arr_data.contains_key(an)
                                        {
                                            self.arr_alias_meta.get(an).cloned().unwrap_or_default()
                                        } else {
                                            String::new()
                                        };
                                        let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {data_p}, i64 {idx_v}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                                        let fv = if matches!(op, AssignOp::Assign) {
                                            if is_bytes {
                                                let t = self.reg();
                                                let _ = writeln!(self.body, "  {t} = trunc i64 {rhs_v} to i8");
                                                t
                                            } else {
                                                rhs_v
                                            }
                                        } else if is_bytes {
                                            let bcur = self.reg();
                                            let cur = self.reg();
                                            let nv = self.reg();
                                            let _ = writeln!(self.body, "  {bcur} = load i8, ptr {ep}{alias_md}{tb_elem}");
                                            let _ = writeln!(self.body, "  {cur} = zext i8 {bcur} to i64");
                                            let fv64 = self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v);
                                            let _ = writeln!(self.body, "  {nv} = trunc i64 {fv64} to i8");
                                            nv
                                        } else {
                                            let cur = self.reg();
                                            let _ = writeln!(self.body, "  {cur} = load {}, ptr {ep}{alias_md}{tb_elem}", elem_ty.ir_ty());
                                            self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v)
                                        };
                                        let _ = writeln!(self.body, "  store {} {fv}, ptr {ep}{alias_md}{tb_elem}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                                    } else if let Some(vw) = local_view.as_ref() {
                                        let tb_elem = self.tbaa_arr_md(5);
                                        let in_b = self.reg();
                                        let no_it = self.reg();
                                        let fast_ok = self.reg();
                                        let fast_l = self.lbl("lvset_fast");
                                        let slow_l = self.lbl("lvset_slow");
                                        let done_l = self.lbl("lvset_done");
                                        let _ = writeln!(self.body, "  {in_b} = icmp ult i64 {idx_v}, {}", vw.len);
                                        let _ = writeln!(self.body, "  {no_it} = icmp eq i32 {}, 0", vw.iter);
                                        let _ = writeln!(self.body, "  {fast_ok} = and i1 {in_b}, {no_it}");
                                        let lp = self.likely_prof_meta();
                                        let _ = writeln!(self.body, "  br i1 {fast_ok}, label %{fast_l}, label %{slow_l}{lp}");
                                        let _ = writeln!(self.body, "{fast_l}:");
                                        let ep = self.reg();
                                        let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {}, i64 {idx_v}", if is_bytes { "i8" } else { elem_ty.ir_ty() }, vw.data);
                                        let fv = if matches!(op, AssignOp::Assign) {
                                            if is_bytes {
                                                let t = self.reg();
                                                let _ = writeln!(self.body, "  {t} = trunc i64 {rhs_v} to i8");
                                                t
                                            } else {
                                                rhs_v.clone()
                                            }
                                        } else if is_bytes {
                                            let bcur = self.reg();
                                            let cur = self.reg();
                                            let nv = self.reg();
                                            let _ = writeln!(self.body, "  {bcur} = load i8, ptr {ep}{tb_elem}");
                                            let _ = writeln!(self.body, "  {cur} = zext i8 {bcur} to i64");
                                            let fv64 = self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v);
                                            let _ = writeln!(self.body, "  {nv} = trunc i64 {fv64} to i8");
                                            nv
                                        } else {
                                            let cur = self.reg();
                                            let _ = writeln!(self.body, "  {cur} = load {}, ptr {ep}{tb_elem}", elem_ty.ir_ty());
                                            self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v)
                                        };
                                        let _ = writeln!(self.body, "  store {} {fv}, ptr {ep}{tb_elem}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                                        let _ = writeln!(self.body, "  br label %{done_l}");
                                        let _ = writeln!(self.body, "{slow_l}:");
                                        let sv = if matches!(op, AssignOp::Assign) {
                                            if is_bytes {
                                                let t = self.reg();
                                                let _ = writeln!(self.body, "  {t} = trunc i64 {rhs_v} to i8");
                                                t
                                            } else {
                                                rhs_v
                                            }
                                        } else if is_bytes {
                                            let ctmp = self.reg();
                                            let cok = self.reg();
                                            let bcur = self.reg();
                                            let cur = self.reg();
                                            let nv = self.reg();
                                            let _ = writeln!(self.body, "  {ctmp} = alloca i8");
                                            let _ = writeln!(self.body, "  store i8 0, ptr {ctmp}");
                                            let _ = writeln!(self.body, "  {cok} = call i1 @cune_arr_get_raw(ptr {arr_p}, i64 {idx_v}, ptr {ctmp})");
                                            let _ = writeln!(self.body, "  {bcur} = load i8, ptr {ctmp}");
                                            let _ = writeln!(self.body, "  {cur} = zext i8 {bcur} to i64");
                                            let fv64 = self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v);
                                            let _ = writeln!(self.body, "  {nv} = trunc i64 {fv64} to i8");
                                            nv
                                        } else {
                                            let ctmp = self.reg();
                                            let cok = self.reg();
                                            let cur = self.reg();
                                            let _ = writeln!(self.body, "  {ctmp} = alloca {}", elem_ty.ir_ty());
                                            let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {ctmp}", elem_ty.ir_ty());
                                            let _ = writeln!(self.body, "  {cok} = call i1 @cune_arr_get_raw(ptr {arr_p}, i64 {idx_v}, ptr {ctmp})");
                                            let _ = writeln!(self.body, "  {cur} = load {}, ptr {ctmp}", elem_ty.ir_ty());
                                            self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v)
                                        };
                                        let tmp = self.reg();
                                        let _ = writeln!(self.body, "  {tmp} = alloca {}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                                        let _ = writeln!(self.body, "  store {} {sv}, ptr {tmp}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                                        let _ = writeln!(self.body, "  call void @cune_arr_set_raw(ptr {arr_p}, i64 {idx_v}, ptr {tmp})");
                                        let _ = writeln!(self.body, "  br label %{done_l}");
                                        let _ = writeln!(self.body, "{done_l}:");
                                    } else {
                                    let tb_data = self.tbaa_arr_md(0);
                                    let tb_len = self.tbaa_arr_md(1);
                                    let tb_iter = self.tbaa_arr_md(2);
                                    let tb_elem = self.tbaa_arr_md(5);
                                    let len_p = self.reg();
                                    let len_v = self.reg();
                                    let iter_p = self.reg();
                                    let iter_v = self.reg();
                                    let in_b = self.reg();
                                    let no_it = self.reg();
                                    let fast_ok = self.reg();
                                    let fast_l = self.lbl("aset_fast");
                                    let slow_l = self.lbl("aset_slow");
                                    let done_l = self.lbl("aset_done");
                                    let _ = writeln!(self.body, "  {len_p} = getelementptr inbounds i8, ptr {arr_p}, i64 8");
                                    let _ = writeln!(self.body, "  {len_v} = load i64, ptr {len_p}{tb_len}");
                                    let _ = writeln!(self.body, "  {iter_p} = getelementptr inbounds i8, ptr {arr_p}, i64 28");
                                    let _ = writeln!(self.body, "  {iter_v} = load i32, ptr {iter_p}{tb_iter}");
                                    let _ = writeln!(self.body, "  {in_b} = icmp ult i64 {idx_v}, {len_v}");
                                    let _ = writeln!(self.body, "  {no_it} = icmp eq i32 {iter_v}, 0");
                                    let _ = writeln!(self.body, "  {fast_ok} = and i1 {in_b}, {no_it}");
                                    let lp = self.likely_prof_meta();
                                    let _ = writeln!(self.body, "  br i1 {fast_ok}, label %{fast_l}, label %{slow_l}{lp}");

                                    let _ = writeln!(self.body, "{fast_l}:");
                                    let data_p = self.reg();
                                    let ep = self.reg();
                                    let _ = writeln!(self.body, "  {data_p} = load ptr, ptr {arr_p}{tb_data}");
                                    let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {data_p}, i64 {idx_v}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                                    let fv = if matches!(op, AssignOp::Assign) {
                                        if is_bytes {
                                            let t = self.reg();
                                            let _ = writeln!(self.body, "  {t} = trunc i64 {rhs_v} to i8");
                                            t
                                        } else {
                                            rhs_v.clone()
                                        }
                                    } else if is_bytes {
                                        let bcur = self.reg();
                                        let cur = self.reg();
                                        let nv = self.reg();
                                        let _ = writeln!(self.body, "  {bcur} = load i8, ptr {ep}{tb_elem}");
                                        let _ = writeln!(self.body, "  {cur} = zext i8 {bcur} to i64");
                                        let fv64 = self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v);
                                        let _ = writeln!(self.body, "  {nv} = trunc i64 {fv64} to i8");
                                        nv
                                    } else {
                                        let cur = self.reg();
                                        let _ = writeln!(self.body, "  {cur} = load {}, ptr {ep}{tb_elem}", elem_ty.ir_ty());
                                        self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v)
                                    };
                                    let _ = writeln!(self.body, "  store {} {fv}, ptr {ep}{tb_elem}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                                    let _ = writeln!(self.body, "  br label %{done_l}");

                                    let _ = writeln!(self.body, "{slow_l}:");
                                    let sv = if matches!(op, AssignOp::Assign) {
                                        if is_bytes {
                                            let t = self.reg();
                                            let _ = writeln!(self.body, "  {t} = trunc i64 {rhs_v} to i8");
                                            t
                                        } else {
                                            rhs_v
                                        }
                                    } else if is_bytes {
                                        let ctmp = self.reg();
                                        let cok = self.reg();
                                        let bcur = self.reg();
                                        let cur = self.reg();
                                        let nv = self.reg();
                                        let _ = writeln!(self.body, "  {ctmp} = alloca i8");
                                        let _ = writeln!(self.body, "  store i8 0, ptr {ctmp}");
                                        let _ = writeln!(self.body, "  {cok} = call i1 @cune_arr_get_raw(ptr {arr_p}, i64 {idx_v}, ptr {ctmp})");
                                        let _ = writeln!(self.body, "  {bcur} = load i8, ptr {ctmp}");
                                        let _ = writeln!(self.body, "  {cur} = zext i8 {bcur} to i64");
                                        let fv64 = self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v);
                                        let _ = writeln!(self.body, "  {nv} = trunc i64 {fv64} to i8");
                                        nv
                                    } else {
                                        let ctmp = self.reg();
                                        let cok = self.reg();
                                        let cur = self.reg();
                                        let _ = writeln!(self.body, "  {ctmp} = alloca {}", elem_ty.ir_ty());
                                        let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {ctmp}", elem_ty.ir_ty());
                                        let _ = writeln!(self.body, "  {cok} = call i1 @cune_arr_get_raw(ptr {arr_p}, i64 {idx_v}, ptr {ctmp})");
                                        let _ = writeln!(self.body, "  {cur} = load {}, ptr {ctmp}", elem_ty.ir_ty());
                                        self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v)
                                    };
                                    let tmp = self.reg();
                                    let _ = writeln!(self.body, "  {tmp} = alloca {}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                                    let _ = writeln!(self.body, "  store {} {sv}, ptr {tmp}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                                    let _ = writeln!(self.body, "  call void @cune_arr_set_raw(ptr {arr_p}, i64 {idx_v}, ptr {tmp})");
                                    let _ = writeln!(self.body, "  br label %{done_l}");

                                    let _ = writeln!(self.body, "{done_l}:");
                                    }
                                } else {
                                    let mut val_v = if matches!(op, AssignOp::Assign) {
                                        rhs_v
                                    } else {
                                        let ctmp = self.reg();
                                        let cok = self.reg();
                                        let cur = self.reg();
                                        let _ = writeln!(self.body, "  {ctmp} = alloca {}", elem_ty.ir_ty());
                                        let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {ctmp}", elem_ty.ir_ty());
                                        let _ = writeln!(self.body, "  {cok} = call i1 @cune_arr_get_raw(ptr {arr_p}, i64 {idx_v}, ptr {ctmp})");
                                        let _ = writeln!(self.body, "  {cur} = load {}, ptr {ctmp}", elem_ty.ir_ty());
                                        self.emit_assign_op_val(op, &elem_ty, &cur, &rhs_v)
                                    };
                                    if matches!(elem_ty.as_ref(), LTy::Class(_) | LTy::Fn { .. })
                                        && matches!(op, AssignOp::Assign)
                                        && Self::is_borrowed_class_expr(value)
                                    {
                                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {val_v})");
                                    } else if matches!(elem_ty.as_ref(), LTy::Array(_))
                                        && matches!(op, AssignOp::Assign)
                                        && matches!(value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. })
                                    {
                                        let c = self.reg();
                                        let _ = writeln!(self.body, "  {c} = call ptr @cune_arr_clone(ptr {val_v})");
                                        val_v = c;
                                    }
                                    let tmp = self.reg();
                                    let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                                    let _ = writeln!(self.body, "  store {} {val_v}, ptr {tmp}", elem_ty.ir_ty());
                                    let _ = writeln!(self.body, "  call void @cune_arr_set_raw(ptr {arr_p}, i64 {idx_v}, ptr {tmp})");
                                }
                            }
                            LTy::Map(kty, vty) => {
                                if matches!(*kty, LTy::Str | LTy::Int)
                                    && matches!(*vty, LTy::Int | LTy::Float)
                                {
                                    if let Expr::Ident(map_n, _) = object.as_ref() {
                                        if matches!(op, AssignOp::PlusEq | AssignOp::MinusEq) {
                                            if self
                                                .emit_map_add_call(
                                                    map_n,
                                                    index,
                                                    None,
                                                    value,
                                                    matches!(op, AssignOp::MinusEq),
                                                )
                                                .is_some()
                                            {
                                                return;
                                            }
                                        } else if matches!(op, AssignOp::Assign) {
                                            if let Expr::Binary { op: bop, lhs, rhs, .. } = value {
                                                let matched = match bop {
                                                    BinOp::Add => {
                                                        if let Some((gm, gk, gd)) = Self::match_map_get_or(lhs) {
                                                            if gm == map_n && Self::expr_is_pure_key_match(index, gk) {
                                                                Some((gd, rhs.as_ref(), false))
                                                            } else { None }
                                                        } else if let Some((gm, gk, gd)) = Self::match_map_get_or(rhs) {
                                                            if gm == map_n && Self::expr_is_pure_key_match(index, gk) {
                                                                Some((gd, lhs.as_ref(), false))
                                                            } else { None }
                                                        } else { None }
                                                    }
                                                    BinOp::Sub => {
                                                        if let Some((gm, gk, gd)) = Self::match_map_get_or(lhs) {
                                                            if gm == map_n && Self::expr_is_pure_key_match(index, gk) {
                                                                Some((gd, rhs.as_ref(), true))
                                                            } else { None }
                                                        } else { None }
                                                    }
                                                    _ => None,
                                                };
                                                if let Some((def_e, delta_e, neg)) = matched {
                                                    if !Self::expr_refs_var(delta_e, map_n)
                                                        && self
                                                            .emit_map_add_call(map_n, index, Some(def_e), delta_e, neg)
                                                            .is_some()
                                                    {
                                                        return;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                let map_p = self.emit_expr(object, None);
                                let kv = self.emit_expr(index, Some(&kty));
                                let rhs_v = self.emit_expr(value, Some(&vty));
                                let val_v = if matches!(op, AssignOp::Assign) {
                                    rhs_v
                                } else {
                                    let ctmp = self.reg();
                                    let cok = self.reg();
                                    let cur = self.reg();
                                    let gf = if *kty == LTy::Int { "cune_imap_get_raw" } else { "cune_map_get_raw" };
                                    let kt = if *kty == LTy::Int { "i64" } else { "ptr" };
                                    let _ = writeln!(self.body, "  {ctmp} = alloca {}", vty.ir_ty());
                                    let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {ctmp}", vty.ir_ty());
                                    let _ = writeln!(self.body, "  {cok} = call i1 @{gf}(ptr {map_p}, {kt} {kv}, ptr {ctmp})");
                                    let _ = writeln!(self.body, "  {cur} = load {}, ptr {ctmp}", vty.ir_ty());
                                    self.emit_assign_op_val(op, &vty, &cur, &rhs_v)
                                };
                                if matches!(vty.as_ref(), LTy::Class(_) | LTy::Fn { .. })
                                    && matches!(op, AssignOp::Assign)
                                    && Self::is_borrowed_class_expr(value)
                                {
                                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {val_v})");
                                }
                                if *kty == LTy::Int && *vty == LTy::Int && matches!(op, AssignOp::Assign) {
                                    let _ = writeln!(self.body, "  call void @cune_imap_set_i64(ptr {map_p}, i64 {kv}, i64 {val_v})");
                                } else {
                                let tmp = self.reg();
                                let sf = if *kty == LTy::Int { "cune_imap_set_raw" } else { "cune_map_set_raw" };
                                let kt = if *kty == LTy::Int { "i64" } else { "ptr" };
                                let _ = writeln!(self.body, "  {tmp} = alloca {}", vty.ir_ty());
                                let _ = writeln!(self.body, "  store {} {val_v}, ptr {tmp}", vty.ir_ty());
                                let _ = writeln!(self.body, "  call void @{sf}(ptr {map_p}, {kt} {kv}, ptr {tmp})");
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            Stmt::Return(expr, _) => {
                if let Some((res_ptr, done_lbl, res_ty, env_depth, guard_depth)) = self.lambda_ret_stack.last().cloned() {
                    if let (Some(rp), Some(rty), Some(e)) = (res_ptr, res_ty, expr) {
                        let actual = self.infer_lty(e);
                        let raw = if matches!(&rty, LTy::Opt(_)) {
                            self.emit_opt_wrap(e, &rty)
                        } else {
                            self.emit_expr(e, Some(&rty))
                        };
                        if !self.terminated {
                            let mut val = self.coerce_val_to_lty(raw, &actual, &rty);
                            if Self::is_borrowed_class_expr(e) {
                                val = self.emit_val_own_retain(&val, &rty);
                            }
                            let _ = writeln!(self.body, "  store {} {val}, ptr {rp}", rty.ir_ty());
                        }
                    } else if let Some(e) = expr {
                        let _ = self.emit_expr(e, None);
                    }
                    if !self.terminated {
                        self.emit_exit_guards_down_to(guard_depth);
                        self.emit_scope_releases_down_to(env_depth);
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
                    if let Some(Some(m)) = self.loop_pool_marks.last().cloned() {
                        let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {m})");
                    }
                    let _ = writeln!(self.body, "  br label %{brk}");
                    self.terminated = true;
                }
            }
            Stmt::Continue(_) => {
                if let Some((_, cont, depth)) = self.loop_stack.last().cloned() {
                    self.emit_scope_releases_down_to(depth);
                    if let Some(Some(m)) = self.loop_pool_marks.last().cloned() {
                        let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {m})");
                    }
                    let _ = writeln!(self.body, "  br label %{cont}");
                    self.terminated = true;
                }
            }
            Stmt::Arena(body, _) => {
                let mark = self.reg();
                let _ = writeln!(self.body, "  {mark} = call i64 @cune_str_pool_mark()");
                self.push_env();
                self.emit_stmts(body);
                if !self.terminated {
                    self.emit_top_scope_releases();
                    let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {mark})");
                }
                self.pop_env();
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
                if self.try_emit_fused_if_map_update(cond, then_body, else_body.as_deref()) {
                    return;
                }
                let cv = self.emit_expr(cond, Some(&LTy::Bool));
                let tl = self.lbl("if_then");
                let el = self.lbl("if_else");
                let end = self.lbl("if_end");
                let target_else = if else_body.is_some() { el.clone() } else { end.clone() };
                let _ = writeln!(self.body, "  br i1 {cv}, label %{tl}, label %{target_else}");
                let _ = writeln!(self.body, "{tl}:");
                self.terminated = false;
                self.push_env();
                self.emit_stmts(then_body);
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
                    self.emit_stmts(eb);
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
            Stmt::IfLet { name, expr, then_body, else_body, .. } => {
                let borrow_iflet = self.borrow_next_let;
                if self.try_emit_fused_iflet_map_update(name, expr, then_body, else_body.as_deref()) {
                    return;
                }
                let raw_ty = self.infer_raw_lty(expr);
                let inner_ty = match &raw_ty {
                    LTy::Opt(inner) => inner.as_ref().clone(),
                    _ => raw_ty.clone(),
                };
                let opt_ir = raw_ty.ir_ty();
                let ov = self.emit_expr(expr, Some(&raw_ty));
                if self.terminated {
                    return;
                }
                let has = self.reg();
                let _ = writeln!(self.body, "  {has} = extractvalue {opt_ir} {ov}, 0");
                let tl = self.lbl("iflet_then");
                let el = self.lbl("iflet_else");
                let end = self.lbl("iflet_end");
                let target_else = if else_body.is_some() { el.clone() } else { end.clone() };
                let _ = writeln!(self.body, "  br i1 {has}, label %{tl}, label %{target_else}");

                let _ = writeln!(self.body, "{tl}:");
                self.terminated = false;
                self.push_env();
                let mut val = self.reg();
                let _ = writeln!(self.body, "  {val} = extractvalue {opt_ir} {ov}, 1");
                let is_borrowed_col = matches!(expr, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. });
                let mut is_elided_borrow = false;
                if matches!(&inner_ty, LTy::Array(_) | LTy::Bytes) && is_borrowed_col {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_clone(ptr {val})");
                    val = r;
                } else if matches!(&inner_ty, LTy::Chan(_)) && is_borrowed_col {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_clone(ptr {val})");
                    val = r;
                } else if let LTy::Map(k, _) = &inner_ty && is_borrowed_col {
                    let cf = if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" };
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                    val = r;
                } else if let LTy::Set(e) = &inner_ty && is_borrowed_col {
                    let cf = format!("{}_clone", Self::set_kind(e.as_ref()).0);
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                    val = r;
                } else if matches!(&inner_ty, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(expr) {
                    if borrow_iflet && matches!(expr, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. }) {
                        is_elided_borrow = true;
                    } else {
                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
                    }
                } else if matches!(&inner_ty, LTy::Trait(_)) && Self::is_borrowed_class_expr(expr) {
                    if borrow_iflet && matches!(expr, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. }) {
                        is_elided_borrow = true;
                    } else {
                        let obj_p = self.reg();
                        let _ = writeln!(self.body, "  {obj_p} = extractvalue %CuneTrait {val}, 0");
                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {obj_p})");
                    }
                }
                let ap = self.reg();
                let _ = writeln!(self.body, "  {ap} = alloca {}", inner_ty.ir_ty());
                let _ = writeln!(self.body, "  store {} {val}, ptr {ap}", inner_ty.ir_ty());
                if is_elided_borrow {
                    self.bind_slot_borrowed(name.clone(), ap, inner_ty);
                } else {
                    self.bind_slot(name.clone(), ap, inner_ty);
                }
                self.emit_stmts(then_body);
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
                    self.emit_stmts(eb);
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
                // Sound loop versioning for:
                //   ascending:  `for idx < limit { arr[idx] = ...; idx += step; }`
                //   descending: `for idx >= lo   { ... arr[idx - off] ... arr[idx] = ...; idx -= step; }`
                let fast_info = if let Expr::Binary {
                    op,
                    lhs,
                    rhs,
                    ..
                } = cond
                {
                    if let Expr::Ident(idx_n, _) = lhs.as_ref() {
                        let flat_written = self.collect_flat_written_arrs(body, idx_n);
                        let limit_ok = self.while_limit_ok(rhs, body);
                        let no_arr_mut = |arrs: &HashSet<String>| {
                            !arrs
                                .iter()
                                .any(|an| Self::stmts_mutate_arr_len_or_reassign(body, an))
                        };
                        let two_ptr = if matches!(op, BinOp::Lt)
                            && let Expr::Ident(lim_n, _) = rhs.as_ref()
                            && lim_n != idx_n
                            && self.lookup_slot(lim_n).is_some_and(|sl| sl.ty == LTy::Int)
                            && let Some(step_e) = Self::stmts_idx_step_expr(body, idx_n)
                            && let Some(lim_step_e) = Self::stmts_idx_dec_step_expr(body, lim_n)
                        {
                            let (read_i, off_i) =
                                self.collect_read_indexed_arrs(body, idx_n);
                            let (read_j, off_j) =
                                self.collect_read_indexed_arrs(body, lim_n);
                            let flat_j = self.collect_flat_written_arrs(body, lim_n);
                            let offsets_zero = off_i.values().all(|&v| v == 0)
                                && off_j.values().all(|&v| v == 0);
                            let mut arrs_set: HashSet<String> = flat_written.iter().cloned().collect();
                            arrs_set.extend(flat_j.iter().cloned());
                            for an in read_i.into_iter().chain(read_j.into_iter()) {
                                arrs_set.insert(an);
                            }
                            if offsets_zero && !arrs_set.is_empty() && no_arr_mut(&arrs_set) {
                                Some((
                                    idx_n.clone(),
                                    rhs.as_ref().clone(),
                                    step_e,
                                    arrs_set,
                                    false,
                                    true,
                                    Vec::new(),
                                    HashMap::new(),
                                    Some((lim_n.clone(), lim_step_e)),
                                ))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(tp) = two_ptr {
                            Some(tp)
                        } else if matches!(op, BinOp::Lt | BinOp::LtEq)
                            && limit_ok
                            && let Some(step_e) = Self::stmts_idx_step_expr(body, idx_n)
                        {
                            let (read_arrs, read_offsets) =
                                self.collect_read_indexed_arrs(body, idx_n);
                            let mut arrs_set: HashSet<String> = flat_written.iter().cloned().collect();
                            let mut pos_offsets: HashMap<String, i64> = HashMap::new();
                            for an in read_arrs {
                                let off = *read_offsets.get(&an).unwrap_or(&0);
                                arrs_set.insert(an.clone());
                                pos_offsets.insert(an, off);
                            }
                            if !arrs_set.is_empty() && no_arr_mut(&arrs_set) {
                                Some((
                                    idx_n.clone(),
                                    rhs.as_ref().clone(),
                                    step_e,
                                    arrs_set,
                                    false,
                                    matches!(op, BinOp::Lt),
                                    Vec::new(),
                                    pos_offsets,
                                    None,
                                ))
                            } else {
                                None
                            }
                        } else if matches!(op, BinOp::GtEq | BinOp::Gt)
                            && limit_ok
                            && let Some(step_e) = Self::stmts_idx_dec_step_expr(body, idx_n)
                        {
                            let arrs: HashSet<String> = flat_written.iter().cloned().collect();
                            let mut sub_pairs = Self::collect_sub_var_indexed_arrs(body, idx_n);
                            sub_pairs.retain(|(an, ov)| {
                                arrs.contains(an)
                                    && ov != idx_n
                                    && self.lookup_slot(ov).is_some_and(|sl| sl.ty == LTy::Int)
                                    && !Self::stmts_mutate_var(body, ov)
                                    && !Self::stmts_declares_name(body, ov)
                            });
                            if !arrs.is_empty() && no_arr_mut(&arrs) {
                                let is_strict = matches!(op, BinOp::Gt);
                                Some((
                                    idx_n.clone(),
                                    rhs.as_ref().clone(),
                                    step_e,
                                    arrs,
                                    true,
                                    is_strict,
                                    sub_pairs,
                                    HashMap::new(),
                                    None,
                                ))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some((idx_n, limit_e, step_e, arrs, is_desc, is_strict, sub_pairs, pos_offsets, two_ptr)) = fast_info {
                    let added_local_views = self.hoist_local_arr_views(body, Some(cond));
                    let saved_sbl = self.push_str_byte_lens(body, Some(cond));
                    let lim_v = self.emit_expr(&limit_e, Some(&LTy::Int));
                    let step_v = self.emit_expr(&step_e, Some(&LTy::Int));
                    let idx_slot = self.lookup_slot(&idx_n).unwrap();
                    let init_idx = self.load_slot(&idx_slot);
                    let ok_i = self.reg();
                    let ok_s = self.reg();
                    let mut ok_v = self.reg();
                    let eff_lo = if is_desc && is_strict {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = add i64 {lim_v}, 1");
                        r
                    } else {
                        lim_v.clone()
                    };
                    if is_desc {
                        // Descending: `eff_lo >= 0 && step > 0 && init_idx < arr.len() && (0 <= off <= eff_lo)`
                        let _ = writeln!(self.body, "  {ok_i} = icmp sge i64 {eff_lo}, 0");
                    } else {
                        let _ = writeln!(self.body, "  {ok_i} = icmp sge i64 {init_idx}, 0");
                    }
                    let _ = writeln!(self.body, "  {ok_s} = icmp sgt i64 {step_v}, 0");
                    let _ = writeln!(self.body, "  {ok_v} = and i1 {ok_i}, {ok_s}");
                    if !is_desc {
                        // Guard against signed i64 overflow in `cur += step_v`
                        // (`lim_v <= i64::MAX - step_v`).
                        let max_lim = self.reg();
                        let no_ovf = self.reg();
                        let next_ok = self.reg();
                        let _ = writeln!(self.body, "  {max_lim} = sub i64 9223372036854775807, {step_v}");
                        let _ = writeln!(self.body, "  {no_ovf} = icmp sle i64 {lim_v}, {max_lim}");
                        let _ = writeln!(self.body, "  {next_ok} = and i1 {ok_v}, {no_ovf}");
                        ok_v = next_ok;
                    }
                    if let Some((_, lim_step_e)) = &two_ptr {
                        let lim_step_v = self.emit_expr(lim_step_e, Some(&LTy::Int));
                        let ok_js = self.reg();
                        let next_ok = self.reg();
                        let _ = writeln!(self.body, "  {ok_js} = icmp sgt i64 {lim_step_v}, 0");
                        let _ = writeln!(self.body, "  {next_ok} = and i1 {ok_v}, {ok_js}");
                        ok_v = next_ok;
                    }
                    if is_desc {
                        for &(_, ref ov) in &sub_pairs {
                            let oslot = self.lookup_slot(ov).unwrap();
                            let ov_v = self.load_slot(&oslot);
                            let c0 = self.reg();
                            let c1 = self.reg();
                            let cob = self.reg();
                            let next_ok = self.reg();
                            let _ = writeln!(self.body, "  {c0} = icmp sge i64 {ov_v}, 0");
                            let _ = writeln!(self.body, "  {c1} = icmp sle i64 {ov_v}, {eff_lo}");
                            let _ = writeln!(self.body, "  {cob} = and i1 {c0}, {c1}");
                            let _ = writeln!(self.body, "  {next_ok} = and i1 {ok_v}, {cob}");
                            ok_v = next_ok;
                        }
                    }
                    let tb_data = self.tbaa_arr_md(0);
                    let tb_len = self.tbaa_arr_md(1);
                    let tb_iter = self.tbaa_arr_md(2);
                    let tb_rc = self.tbaa_arr_md(3);
                    for an in &arrs {
                        let c1 = self.reg();
                        let c2 = self.reg();
                        let both = self.reg();
                        let next_ok = self.reg();
                        let (lv, iv, rv) = if let Some(vw) = self.hoisted_local_arr_views.get(an) {
                            (vw.len.clone(), vw.iter.clone(), vw.rc.clone())
                        } else {
                            let a_slot = self.lookup_slot(an).unwrap();
                            let ap = self.load_slot(&a_slot);
                            let lp = self.reg();
                            let lv = self.reg();
                            let ip = self.reg();
                            let iv = self.reg();
                            let rp = self.reg();
                            let rv = self.reg();
                            let _ = writeln!(self.body, "  {lp} = getelementptr inbounds i8, ptr {ap}, i64 8");
                            let _ = writeln!(self.body, "  {lv} = load i64, ptr {lp}{tb_len}");
                            let _ = writeln!(self.body, "  {rp} = getelementptr inbounds i8, ptr {ap}, i64 24");
                            let _ = writeln!(self.body, "  {rv} = load i32, ptr {rp}{tb_rc}");
                            let _ = writeln!(self.body, "  {ip} = getelementptr inbounds i8, ptr {ap}, i64 28");
                            let _ = writeln!(self.body, "  {iv} = load i32, ptr {ip}{tb_iter}");
                            (lv, iv, rv)
                        };
                        if is_desc {
                            let _ = writeln!(self.body, "  {c1} = icmp slt i64 {init_idx}, {lv}");
                        } else {
                            let max_off = *pos_offsets.get(an).unwrap_or(&0);
                            let cmp = if two_ptr.is_some() {
                                "slt"
                            } else if is_strict {
                                "sle"
                            } else {
                                "slt"
                            };
                            if max_off > 0 {
                                let lim_off = self.reg();
                                let _ = writeln!(self.body, "  {lim_off} = sub i64 {lv}, {max_off}");
                                let _ = writeln!(self.body, "  {c1} = icmp {cmp} i64 {lim_v}, {lim_off}");
                            } else {
                                let _ = writeln!(self.body, "  {c1} = icmp {cmp} i64 {lim_v}, {lv}");
                            }
                        }
                        let _ = writeln!(self.body, "  {c2} = icmp eq i32 {iv}, 0");
                        let c3 = self.reg();
                        let c12 = self.reg();
                        let _ = writeln!(self.body, "  {c3} = icmp eq i32 {rv}, 1");
                        let _ = writeln!(self.body, "  {c12} = and i1 {c1}, {c2}");
                        let _ = writeln!(self.body, "  {both} = and i1 {c12}, {c3}");
                        let _ = writeln!(self.body, "  {next_ok} = and i1 {ok_v}, {both}");
                        ok_v = next_ok;
                    }
                    let fast_hdr = self.lbl("wl_fhdr");
                    let fast_bd = self.lbl("wl_fbody");
                    let slow_hdr = self.lbl("wl_shdr");
                    let two_ptr_slot = two_ptr
                        .as_ref()
                        .map(|(lim_n, _)| self.lookup_slot(lim_n).unwrap());
                    let slow_bd = self.lbl("wl_sbody");
                    let end = self.lbl("wl_end");
                    let fast_pre = self.lbl("wl_fpre");
                    let _ = writeln!(self.body, "  br i1 {ok_v}, label %{fast_pre}, label %{slow_hdr}");
                    let _ = writeln!(self.body, "{fast_pre}:");
                    let mut saved_w_hoisted: Vec<(String, Option<String>)> = Vec::new();
                    for an in &arrs {
                        let dp = if let Some(vw) = self.hoisted_local_arr_views.get(an) {
                            vw.data.clone()
                        } else {
                            let slot = self.lookup_slot(an).unwrap();
                            let ap = self.load_slot(&slot);
                            let dp = self.reg();
                            let _ = writeln!(self.body, "  {dp} = load ptr, ptr {ap}{tb_data}");
                            dp
                        };
                        let prev = self.hoisted_arr_data.insert(an.clone(), dp);
                        saved_w_hoisted.push((an.clone(), prev));
                    }
                    let _ = writeln!(self.body, "  br label %{fast_hdr}");

                    // Fast unchecked loop
                    let _ = writeln!(self.body, "{fast_hdr}:");
                    self.terminated = false;
                    let fcv = {
                        let cur = self.load_slot(&idx_slot);
                        let lim_cur = if let Some(slot) = &two_ptr_slot {
                            self.load_slot(slot)
                        } else {
                            lim_v.clone()
                        };
                        let r = self.reg();
                        let pred = if is_desc {
                            if is_strict { "sgt" } else { "sge" }
                        } else if is_strict {
                            "slt"
                        } else {
                            "sle"
                        };
                        let _ = writeln!(self.body, "  {r} = icmp {pred} i64 {cur}, {lim_cur}");
                        r
                    };
                    let _ = writeln!(self.body, "  br i1 {fcv}, label %{fast_bd}, label %{end}");
                    let _ = writeln!(self.body, "{fast_bd}:");
                    let prev_fw = self.flat_write_safe.insert(idx_n.clone(), arrs.iter().cloned().collect());
                    let prev_ib = self.in_bounds_vars.insert(idx_n.clone(), arrs.iter().cloned().collect());
                    let prev_lim_fw = two_ptr.as_ref().map(|(lim_n, _)| {
                        self.flat_write_safe
                            .insert(lim_n.clone(), arrs.iter().cloned().collect())
                    });
                    let prev_lim_ib = two_ptr.as_ref().map(|(lim_n, _)| {
                        self.in_bounds_vars
                            .insert(lim_n.clone(), arrs.iter().cloned().collect())
                    });
                    let mut prev_po: Option<Option<HashMap<String, i64>>> = None;
                    if !is_desc && pos_offsets.values().any(|&v| v > 0) {
                        let with_off: HashMap<String, i64> = pos_offsets
                            .iter()
                            .filter(|e| *e.1 > 0)
                            .map(|(k, &v)| (k.clone(), v))
                            .collect();
                        prev_po = Some(self.in_bounds_pos_offset.insert(idx_n.clone(), with_off));
                    }
                    let mut added_sub: Vec<(String, String, String)> = Vec::new();
                    for (an, ov) in &sub_pairs {
                        let k = (an.clone(), idx_n.clone(), ov.clone());
                        if self.in_bounds_sub_vars.insert(k.clone()) {
                            added_sub.push(k);
                        }
                    }
                    self.loop_stack.push((end.clone(), fast_hdr.clone(), self.env.len()));
                    self.push_env();
                    let w_pool_mark = if self.can_reset_str_pool_in_loop(body, &idx_n) {
                        let m = self.reg();
                        let _ = writeln!(self.body, "  {m} = call i64 @cune_str_pool_mark()");
                        Some(m)
                    } else {
                        None
                    };
                    self.loop_pool_marks.push(w_pool_mark.clone());
                    if !is_desc && two_ptr.is_none() && idx_slot.ty == LTy::Int {
                        let (_last, rest) = body.split_last().unwrap();
                        self.emit_stmts(rest);
                        if !self.terminated {
                            let cur = self.load_slot(&idx_slot);
                            let nxt = self.reg();
                            let _ = writeln!(self.body, "  {nxt} = add nsw i64 {cur}, {step_v}");
                            let _ = writeln!(self.body, "  store i64 {nxt}, ptr {}", idx_slot.ptr);
                        }
                    } else {
                        self.emit_stmts(body);
                    }
                    if !self.terminated {
                        self.emit_top_scope_releases();
                        if let Some(m) = w_pool_mark {
                            let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {m})");
                        }
                        let _ = writeln!(self.body, "  br label %{fast_hdr}");
                    }
                    self.loop_pool_marks.pop();
                    self.pop_env();
                    self.loop_stack.pop();
                    for k in added_sub {
                        self.in_bounds_sub_vars.remove(&k);
                    }
                    if let Some(old) = prev_po {
                        if let Some(m) = old {
                            self.in_bounds_pos_offset.insert(idx_n.clone(), m);
                        } else {
                            self.in_bounds_pos_offset.remove(&idx_n);
                        }
                    }
                    for (an, prev) in saved_w_hoisted {
                        if let Some(p) = prev {
                            self.hoisted_arr_data.insert(an, p);
                        } else {
                            self.hoisted_arr_data.remove(&an);
                        }
                    }
                    if let Some(p) = prev_fw { self.flat_write_safe.insert(idx_n.clone(), p); } else { self.flat_write_safe.remove(&idx_n); }
                    if let Some(p) = prev_ib { self.in_bounds_vars.insert(idx_n.clone(), p); } else { self.in_bounds_vars.remove(&idx_n); }
                    if let Some((lim_n, _)) = &two_ptr {
                        if let Some(Some(p)) = prev_lim_fw {
                            self.flat_write_safe.insert(lim_n.clone(), p);
                        } else {
                            self.flat_write_safe.remove(lim_n);
                        }
                        if let Some(Some(p)) = prev_lim_ib {
                            self.in_bounds_vars.insert(lim_n.clone(), p);
                        } else {
                            self.in_bounds_vars.remove(lim_n);
                        }
                    }

                    // Slow checked loop
                    let _ = writeln!(self.body, "{slow_hdr}:");
                    self.terminated = false;
                    let scv = self.emit_expr(cond, Some(&LTy::Bool));
                    let _ = writeln!(self.body, "  br i1 {scv}, label %{slow_bd}, label %{end}");
                    let _ = writeln!(self.body, "{slow_bd}:");
                    self.loop_stack.push((end.clone(), slow_hdr.clone(), self.env.len()));
                    self.push_env();
                    let sw_pool_mark = if self.can_reset_str_pool_in_loop(body, &idx_n) {
                        let m = self.reg();
                        let _ = writeln!(self.body, "  {m} = call i64 @cune_str_pool_mark()");
                        Some(m)
                    } else {
                        None
                    };
                    self.loop_pool_marks.push(sw_pool_mark.clone());
                    self.emit_stmts(body);
                    if !self.terminated {
                        self.emit_top_scope_releases();
                        if let Some(m) = sw_pool_mark {
                            let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {m})");
                        }
                        let _ = writeln!(self.body, "  br label %{slow_hdr}");
                    }
                    self.loop_pool_marks.pop();
                    self.pop_env();
                    self.loop_stack.pop();
                    let _ = writeln!(self.body, "{end}:");
                    self.terminated = false;
                    self.pop_str_byte_lens(saved_sbl);
                    for f in added_local_views {
                        self.hoisted_local_arr_views.remove(&f);
                    }
                } else if let Some(bc) = self.detect_bounded_cursor_loop(cond, body) {
                    let added_local_views = self.hoist_local_arr_views(body, Some(cond));
                    let cursor_slot = self.lookup_slot(&bc.init_cursor).unwrap();
                    let bound_slot = self.lookup_slot(&bc.bound_var).unwrap();
                    let init_c = self.load_slot(&cursor_slot);
                    let bound_v = self.load_slot(&bound_slot);
                    let c_nonneg = self.reg();
                    let c_lt_b = self.reg();
                    let b_le_max = self.reg();
                    let t0 = self.reg();
                    let mut ok_v = self.reg();
                    let _ = writeln!(self.body, "  {c_nonneg} = icmp sge i64 {init_c}, 0");
                    let _ = writeln!(self.body, "  {c_lt_b} = icmp slt i64 {init_c}, {bound_v}");
                    let _ = writeln!(self.body, "  {b_le_max} = icmp sle i64 {bound_v}, {}", bc.max_bound);
                    let _ = writeln!(self.body, "  {t0} = and i1 {c_nonneg}, {c_lt_b}");
                    let _ = writeln!(self.body, "  {ok_v} = and i1 {t0}, {b_le_max}");
                    let tb_data = self.tbaa_arr_md(0);
                    let tb_len = self.tbaa_arr_md(1);
                    let tb_iter = self.tbaa_arr_md(2);
                    let mut bc_data: Vec<(String, String)> = Vec::new();
                    for an in &bc.arrs {
                        let (lv, iv, dp) = if let Some(vw) = self.hoisted_local_arr_views.get(an) {
                            (vw.len.clone(), vw.iter.clone(), vw.data.clone())
                        } else {
                            let a_slot = self.lookup_slot(an).unwrap();
                            let ap = self.load_slot(&a_slot);
                            let lp = self.reg();
                            let lv = self.reg();
                            let ip = self.reg();
                            let iv = self.reg();
                            let dp = self.reg();
                            let _ = writeln!(self.body, "  {lp} = getelementptr inbounds i8, ptr {ap}, i64 8");
                            let _ = writeln!(self.body, "  {lv} = load i64, ptr {lp}{tb_len}");
                            let _ = writeln!(self.body, "  {ip} = getelementptr inbounds i8, ptr {ap}, i64 28");
                            let _ = writeln!(self.body, "  {iv} = load i32, ptr {ip}{tb_iter}");
                            let _ = writeln!(self.body, "  {dp} = load ptr, ptr {ap}{tb_data}");
                            (lv, iv, dp)
                        };
                        let c1 = self.reg();
                        let c2 = self.reg();
                        let both = self.reg();
                        let next_ok = self.reg();
                        let _ = writeln!(self.body, "  {c1} = icmp sle i64 {bound_v}, {lv}");
                        let _ = writeln!(self.body, "  {c2} = icmp eq i32 {iv}, 0");
                        let _ = writeln!(self.body, "  {both} = and i1 {c1}, {c2}");
                        let _ = writeln!(self.body, "  {next_ok} = and i1 {ok_v}, {both}");
                        ok_v = next_ok;
                        bc_data.push((an.clone(), dp));
                    }
                    let fast_hdr = self.lbl("bc_fhdr");
                    let fast_bd = self.lbl("bc_fbody");
                    let slow_hdr = self.lbl("bc_shdr");
                    let slow_bd = self.lbl("bc_sbody");
                    let end = self.lbl("bc_end");
                    let _ = writeln!(self.body, "  br i1 {ok_v}, label %{fast_hdr}, label %{slow_hdr}");

                    // Fast unchecked bounded-cursor loop.
                    let _ = writeln!(self.body, "{fast_hdr}:");
                    self.terminated = false;
                    if matches!(cond, Expr::Bool(true, _)) {
                        let _ = writeln!(self.body, "  br label %{fast_bd}");
                    } else {
                        let cur = self.load_slot(&cursor_slot);
                        let fcv = self.reg();
                        let _ = writeln!(self.body, "  {fcv} = icmp slt i64 {cur}, {bound_v}");
                        let _ = writeln!(self.body, "  br i1 {fcv}, label %{fast_bd}, label %{end}");
                    }
                    let _ = writeln!(self.body, "{fast_bd}:");
                    let mut saved_hoisted: Vec<(String, Option<String>)> = Vec::new();
                    for (an, dp) in bc_data {
                        let prev = self.hoisted_arr_data.insert(an.clone(), dp);
                        saved_hoisted.push((an, prev));
                    }
                    self.loop_stack.push((end.clone(), fast_hdr.clone(), self.env.len()));
                    self.push_env();
                    self.loop_pool_marks.push(None);
                    self.emit_bounded_cursor_body(body, &bc);
                    if !self.terminated {
                        self.emit_top_scope_releases();
                        let _ = writeln!(self.body, "  br label %{fast_hdr}");
                    }
                    self.loop_pool_marks.pop();
                    self.pop_env();
                    self.loop_stack.pop();
                    for (an, prev) in saved_hoisted {
                        if let Some(p) = prev {
                            self.hoisted_arr_data.insert(an, p);
                        } else {
                            self.hoisted_arr_data.remove(&an);
                        }
                    }

                    // Slow checked fallback loop.
                    let _ = writeln!(self.body, "{slow_hdr}:");
                    self.terminated = false;
                    let scv = self.emit_expr(cond, Some(&LTy::Bool));
                    let _ = writeln!(self.body, "  br i1 {scv}, label %{slow_bd}, label %{end}");
                    let _ = writeln!(self.body, "{slow_bd}:");
                    self.loop_stack.push((end.clone(), slow_hdr.clone(), self.env.len()));
                    self.push_env();
                    self.loop_pool_marks.push(None);
                    self.emit_stmts(body);
                    if !self.terminated {
                        self.emit_top_scope_releases();
                        let _ = writeln!(self.body, "  br label %{slow_hdr}");
                    }
                    self.loop_pool_marks.pop();
                    self.pop_env();
                    self.loop_stack.pop();
                    let _ = writeln!(self.body, "{end}:");
                    self.terminated = false;
                    for f in added_local_views {
                        self.hoisted_local_arr_views.remove(&f);
                    }
                } else {
                    let hdr = self.lbl("wl_cond");
                    let bd = self.lbl("wl_body");
                    let end = self.lbl("wl_end");
                    let added_views = self.hoist_self_field_views(body);
                    let added_local_views = self.hoist_local_arr_views(body, Some(cond));
                    let saved_sbl = self.push_str_byte_lens(body, Some(cond));
                    let hoisted = self.push_len_hoist(&[cond], body);
                    let mut astr_vars = HashSet::new();
                    self.collect_indexed_str_vars(body, &mut astr_vars);
                    let mut astr_list: Vec<String> = astr_vars
                        .into_iter()
                        .filter(|sn| {
                            !self.hoisted_ascii_lens.contains_key(sn)
                                && self.lookup_slot(sn).is_some_and(|sl| sl.ty == LTy::Str)
                                && !Self::stmts_mutate_var(body, sn)
                                && !Self::stmts_declares_name(body, sn)
                        })
                        .collect();
                    astr_list.sort();
                    let mut saved_alens: Vec<(String, Option<String>)> = Vec::new();
                    for sn in astr_list {
                        let slot = self.lookup_slot(&sn).unwrap();
                        let sp = self.load_slot(&slot);
                        let raw = self.reg();
                        let nonneg = self.reg();
                        let alen = self.reg();
                        let _ = writeln!(self.body, "  {raw} = call i64 @cune_str_ascii_len(ptr {sp})");
                        let _ = writeln!(self.body, "  {nonneg} = icmp sge i64 {raw}, 0");
                        let _ = writeln!(self.body, "  {alen} = select i1 {nonneg}, i64 {raw}, i64 0");
                        let prev = self.hoisted_ascii_lens.insert(sn.clone(), alen);
                        saved_alens.push((sn, prev));
                    }
                    let _ = writeln!(self.body, "  br label %{hdr}");
                    let _ = writeln!(self.body, "{hdr}:");
                    self.terminated = false;
                    let cv = self.emit_expr(cond, Some(&LTy::Bool));
                    let _ = writeln!(self.body, "  br i1 {cv}, label %{bd}, label %{end}");
                    let _ = writeln!(self.body, "{bd}:");
                    self.loop_stack.push((end.clone(), hdr.clone(), self.env.len()));
                    self.push_env();
                    let wl_pool_mark = if self.can_reset_str_pool_in_loop(body, "") {
                        let m = self.reg();
                        let _ = writeln!(self.body, "  {m} = call i64 @cune_str_pool_mark()");
                        Some(m)
                    } else {
                        None
                    };
                    self.loop_pool_marks.push(wl_pool_mark.clone());
                    self.emit_stmts(body);
                    if !self.terminated {
                        self.emit_top_scope_releases();
                        if let Some(m) = wl_pool_mark {
                            let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {m})");
                        }
                        let _ = writeln!(self.body, "  br label %{hdr}");
                    }
                    self.loop_pool_marks.pop();
                    self.pop_env();
                    self.loop_stack.pop();
                    let _ = writeln!(self.body, "{end}:");
                    self.terminated = false;
                    for (sn, prev) in saved_alens {
                        if let Some(p) = prev {
                            self.hoisted_ascii_lens.insert(sn, p);
                        } else {
                            self.hoisted_ascii_lens.remove(&sn);
                        }
                    }
                    if hoisted {
                        self.hoisted_len.pop();
                    }
                    for f in added_views {
                        self.hoisted_self_field_views.remove(&f);
                    }
                    self.pop_str_byte_lens(saved_sbl);
                    for f in added_local_views {
                        self.hoisted_local_arr_views.remove(&f);
                    }
                }
            }
            Stmt::ForIn { key_var, var_name, iter, body, .. } => {
                if let Expr::Range { start, end, inclusive, .. } = iter {
                    let added_local_views = self.hoist_local_arr_views(body, None);
                    let saved_sbl = self.push_str_byte_lens(body, None);
                    let sv = self.emit_expr(start, Some(&LTy::Int));
                    let ev = self.emit_expr(end, Some(&LTy::Int));
                    let iptr = self.reg();
                    let _ = writeln!(self.body, "  {iptr} = alloca i64");
                    let _ = writeln!(self.body, "  store i64 {sv}, ptr {iptr}");

                    // Identify arrays indexed directly by `var_name` inside `body` for safe BCE.
                    let static_arr: Option<String> =
                        if !*inclusive && matches!(start.as_ref(), Expr::Int(0, _)) {
                            match end.as_ref() {
                                Expr::Call { callee, args, .. } if args.is_empty() => {
                                    match callee.as_ref() {
                                        Expr::Field { object, field, .. } if field == "len" => {
                                            match object.as_ref() {
                                                Expr::Ident(arr_n, _)
                                                    if !Self::stmts_invalidate_bounds(body, arr_n, var_name)
                                                        && !Self::stmts_has_len_mut_or_call(body) =>
                                                {
                                                    Some(arr_n.clone())
                                                }
                                                _ => None,
                                            }
                                        }
                                        _ => None,
                                    }
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };

                    let mut all_indexed: HashSet<String> = HashSet::new();
                    let mut offset_indexed: HashMap<String, i64> = HashMap::new();
                    let mut affine_pairs: HashSet<(String, String)> = HashSet::new();
                    let mut affine_exprs: Vec<(String, Expr)> = Vec::new();
                    {
                        self.collect_direct_indexed_arrs(
                            body,
                            var_name,
                            &mut all_indexed,
                            &mut offset_indexed,
                        );
                        all_indexed.retain(|an| !Self::stmts_invalidate_bounds(body, an, var_name));
                        offset_indexed.retain(|an, _| all_indexed.contains(an));
                        self.collect_affine_indexed_arrs(body, var_name, &mut affine_pairs, &mut affine_exprs);
                        affine_pairs.retain(|(an, bn)| {
                            bn != var_name
                                && !Self::stmts_invalidate_bounds(body, an, var_name)
                                && !Self::stmts_mutate_var(body, bn)
                        });
                        affine_exprs.retain(|(an, base)| {
                            !Self::stmts_invalidate_bounds(body, an, var_name)
                                && !Self::base_expr_ident_mutated(body, base)
                        });
                    }
                    let mut checked_arrs: Vec<String> = all_indexed
                        .iter()
                        .filter(|an| static_arr.as_deref() != Some(an.as_str()))
                        .cloned()
                        .collect();
                    checked_arrs.sort();
                    let mut checked_affine: Vec<(String, String)> = affine_pairs.iter().cloned().collect();
                    checked_affine.sort();
                    let checked_affine_exprs: Vec<(String, Expr)> = affine_exprs;
                    let mut ascii_strs: HashMap<String, (i64, i64)> = HashMap::new();
                    let mut ascii_chars: HashSet<String> = HashSet::new();
                    if !*inclusive {
                        self.collect_ascii_str_eqs(body, var_name, &mut ascii_strs, &mut ascii_chars);
                        ascii_strs.retain(|sn, _| {
                            sn != var_name
                                && self.lookup_slot(sn).is_some_and(|sl| sl.ty == LTy::Str)
                                && !Self::stmts_mutate_var(body, sn)
                                && !Self::stmts_declares_name(body, sn)
                        });
                        ascii_chars.retain(|cn| {
                            cn != var_name
                                && !ascii_strs.contains_key(cn)
                                && self.lookup_slot(cn).is_some_and(|sl| sl.ty == LTy::Str)
                                && !Self::stmts_mutate_var(body, cn)
                                && !Self::stmts_declares_name(body, cn)
                        });
                        if ascii_strs.is_empty() {
                            ascii_chars.clear();
                        }
                    }
                    let mut ascii_str_list: Vec<(String, i64, i64)> = ascii_strs
                        .iter()
                        .map(|(k, &(mn, mx))| (k.clone(), mn, mx))
                        .collect();
                    ascii_str_list.sort_by(|a, b| a.0.cmp(&b.0));
                    let mut ascii_char_list: Vec<String> = ascii_chars.into_iter().collect();
                    ascii_char_list.sort();

                    let emit_range_loop = |cg: &mut Self,
                                           bce_set: Option<HashSet<String>>,
                                           off_set: Option<HashSet<String>>,
                                           aff_set: Option<HashSet<(String, String)>>,
                                           aff_exprs: Option<&[(String, Expr)]>,
                                           fw_set: Option<HashSet<String>>,
                                           end_l: &str| {
                        let hdr = cg.lbl("fr_cond");
                        let bd = cg.lbl("fr_body");
                        let step = cg.lbl("fr_step");
                        let _ = writeln!(cg.body, "  br label %{hdr}");
                        let _ = writeln!(cg.body, "{hdr}:");
                        let cur = cg.reg();
                        let cmp = cg.reg();
                        let pred = if *inclusive { "sle" } else { "slt" };
                        let _ = writeln!(cg.body, "  {cur} = load i64, ptr {iptr}");
                        let _ = writeln!(cg.body, "  {cmp} = icmp {pred} i64 {cur}, {ev}");
                        let _ = writeln!(cg.body, "  br i1 {cmp}, label %{bd}, label %{end_l}");
                        let _ = writeln!(cg.body, "{bd}:");
                        cg.terminated = false;
                        cg.loop_stack.push((end_l.to_string(), step.clone(), cg.env.len()));
                        cg.push_env();
                        cg.bind_slot(var_name.clone(), iptr.clone(), LTy::Int);
                        let prev_bound = bce_set.map(|s| cg.in_bounds_vars.insert(var_name.clone(), s));
                        let prev_off = off_set.map(|s| cg.in_bounds_offset_vars.insert(var_name.clone(), s));
                        let prev_fw = fw_set.map(|s| cg.flat_write_safe.insert(var_name.clone(), s));
                        let mut added_aff: Vec<(String, String, String)> = Vec::new();
                        if let Some(aset) = aff_set {
                            for (an, bn) in aset {
                                let k = (an, var_name.clone(), bn);
                                if cg.in_bounds_affine.insert(k.clone()) {
                                    added_aff.push(k);
                                }
                            }
                        }
                        let prev_aff_expr_len = cg.in_bounds_affine_exprs.len();
                        if let Some(aexprs) = aff_exprs {
                            for (an, base) in aexprs {
                                cg.in_bounds_affine_exprs.push((an.clone(), var_name.clone(), base.clone()));
                            }
                        }
                        let reset_pool = cg.can_reset_str_pool_in_loop(body, var_name);
                        let pool_mark = if reset_pool {
                            let m = cg.reg();
                            let _ = writeln!(cg.body, "  {m} = call i64 @cune_str_pool_mark()");
                            Some(m)
                        } else {
                            None
                        };
                        cg.loop_pool_marks.push(pool_mark.clone());
                        cg.emit_stmts(body);
                        cg.loop_pool_marks.pop();
                        for k in added_aff {
                            cg.in_bounds_affine.remove(&k);
                        }
                        cg.in_bounds_affine_exprs.truncate(prev_aff_expr_len);
                        if let Some(old) = prev_fw {
                            if let Some(v) = old {
                                cg.flat_write_safe.insert(var_name.clone(), v);
                            } else {
                                cg.flat_write_safe.remove(var_name);
                            }
                        }
                        if let Some(old) = prev_bound {
                            if let Some(v) = old {
                                cg.in_bounds_vars.insert(var_name.clone(), v);
                            } else {
                                cg.in_bounds_vars.remove(var_name);
                            }
                        }
                        if let Some(old) = prev_off {
                            if let Some(v) = old {
                                cg.in_bounds_offset_vars.insert(var_name.clone(), v);
                            } else {
                                cg.in_bounds_offset_vars.remove(var_name);
                            }
                        }
                        if !cg.terminated {
                            cg.emit_top_scope_releases();
                            if let Some(m) = pool_mark {
                                let _ = writeln!(cg.body, "  call void @cune_str_pool_reset(i64 {m})");
                            }
                            let _ = writeln!(cg.body, "  br label %{step}");
                        }
                        cg.pop_env();
                        cg.loop_stack.pop();
                        let _ = writeln!(cg.body, "{step}:");
                        let cur2 = cg.reg();
                        let nxt = cg.reg();
                        let _ = writeln!(cg.body, "  {cur2} = load i64, ptr {iptr}");
                        let add_op = if !*inclusive && !Self::stmts_mutate_var(body, var_name) {
                            "add nsw"
                        } else {
                            "add"
                        };
                        let _ = writeln!(cg.body, "  {nxt} = {add_op} i64 {cur2}, 1");
                        let _ = writeln!(cg.body, "  store i64 {nxt}, ptr {iptr}");
                        let _ = writeln!(cg.body, "  br label %{hdr}");
                    };

                    let hoisted_len = self.push_len_hoist(&[], body);
                    let mut fi_astr_vars = HashSet::new();
                    self.collect_indexed_str_vars(body, &mut fi_astr_vars);
                    let mut fi_astr_list: Vec<String> = fi_astr_vars
                        .into_iter()
                        .filter(|sn| {
                            !self.hoisted_ascii_lens.contains_key(sn)
                                && self.lookup_slot(sn).is_some_and(|sl| sl.ty == LTy::Str)
                                && !Self::stmts_mutate_var(body, sn)
                                && !Self::stmts_declares_name(body, sn)
                        })
                        .collect();
                    fi_astr_list.sort();
                    let mut saved_fi_alens: Vec<(String, Option<String>)> = Vec::new();
                    for sn in fi_astr_list {
                        let slot = self.lookup_slot(&sn).unwrap();
                        let sp = self.load_slot(&slot);
                        let raw = self.reg();
                        let nonneg = self.reg();
                        let alen = self.reg();
                        let _ = writeln!(self.body, "  {raw} = call i64 @cune_str_ascii_len(ptr {sp})");
                        let _ = writeln!(self.body, "  {nonneg} = icmp sge i64 {raw}, 0");
                        let _ = writeln!(self.body, "  {alen} = select i1 {nonneg}, i64 {raw}, i64 0");
                        let prev = self.hoisted_ascii_lens.insert(sn.clone(), alen);
                        saved_fi_alens.push((sn, prev));
                    }
                    let end_l = self.lbl("fr_end");
                    if !checked_arrs.is_empty() || !checked_affine.is_empty() || !checked_affine_exprs.is_empty() || !ascii_str_list.is_empty() {
                        // Loop versioning: verify `start >= 0`, `end <= arr.len()` (and affine `base >= 0 && base <= len && base + end <= arr.len()`) + `iter_count == 0` once before the hot loop.
                        let mut max_off = offset_indexed.values().copied().max().unwrap_or(0);
                        for &(_, _, mx) in &ascii_str_list {
                            if mx > max_off {
                                max_off = mx;
                            }
                        }
                        let start_nonneg = self.reg();
                        let _ = writeln!(self.body, "  {start_nonneg} = icmp sge i64 {sv}, {max_off}");
                        let mut ok_v: String = start_nonneg;
                        if checked_arrs.is_empty() && checked_affine.is_empty() {
                            // unreachable, but keep ok_v defined
                        }
                        let mut fw_all: HashSet<String> = all_indexed.clone();
                        for (an, _) in &checked_affine {
                            fw_all.insert(an.clone());
                        }
                        for (an, _) in &checked_affine_exprs {
                            fw_all.insert(an.clone());
                        }
                        let mut fw_check_list: Vec<String> = fw_all.iter().cloned().collect();
                        fw_check_list.sort();
                        let tb_data = self.tbaa_arr_md(0);
                        let tb_len = self.tbaa_arr_md(1);
                        let tb_iter = self.tbaa_arr_md(2);
                        let tb_rc = self.tbaa_arr_md(3);
                        for an in &checked_arrs {
                            let lv = if let Some(vw) = self.hoisted_local_arr_views.get(an) {
                                vw.len.clone()
                            } else {
                                let slot = self.lookup_slot(an).unwrap();
                                let ap = self.load_slot(&slot);
                                let lp = self.reg();
                                let lv = self.reg();
                                let _ = writeln!(self.body, "  {lp} = getelementptr inbounds i8, ptr {ap}, i64 8");
                                let _ = writeln!(self.body, "  {lv} = load i64, ptr {lp}{tb_len}");
                                lv
                            };
                            let c = self.reg();
                            let ev_cmp = if *inclusive { "slt" } else { "sle" };
                            let _ = writeln!(self.body, "  {c} = icmp {ev_cmp} i64 {ev}, {lv}");
                            let n_ok = self.reg();
                            let _ = writeln!(self.body, "  {n_ok} = and i1 {ok_v}, {c}");
                            ok_v = n_ok;
                        }
                        for (an, bn) in &checked_affine {
                            let aslot = self.lookup_slot(an).unwrap();
                            let bslot = self.lookup_slot(bn).unwrap();
                            let ap = if let Some(vw) = self.hoisted_local_arr_views.get(an) {
                                vw.arr_ptr.clone()
                            } else {
                                self.load_slot(&aslot)
                            };
                            let bv = self.load_slot(&bslot);
                            let lv = if let Some(vw) = self.hoisted_local_arr_views.get(an) {
                                vw.len.clone()
                            } else {
                                let lp = self.reg();
                                let lv = self.reg();
                                let _ = writeln!(self.body, "  {lp} = getelementptr inbounds i8, ptr {ap}, i64 8");
                                let _ = writeln!(self.body, "  {lv} = load i64, ptr {lp}{tb_len}");
                                lv
                            };
                            let bpos = self.reg();
                            let ble = self.reg();
                            let rem = self.reg();
                            let cb = self.reg();
                            let ok1 = self.reg();
                            let both = self.reg();
                            let n_ok = self.reg();
                            // Overflow-safe check: `0 <= base <= len && end <= len - base`.
                            let _ = writeln!(self.body, "  {bpos} = icmp sge i64 {bv}, 0");
                            let _ = writeln!(self.body, "  {ble} = icmp sle i64 {bv}, {lv}");
                            let _ = writeln!(self.body, "  {rem} = sub i64 {lv}, {bv}");
                            let ev_cmp = if *inclusive { "slt" } else { "sle" };
                            let _ = writeln!(self.body, "  {cb} = icmp {ev_cmp} i64 {ev}, {rem}");
                            let _ = writeln!(self.body, "  {ok1} = and i1 {bpos}, {ble}");
                            let _ = writeln!(self.body, "  {both} = and i1 {ok1}, {cb}");
                            let _ = writeln!(self.body, "  {n_ok} = and i1 {ok_v}, {both}");
                            ok_v = n_ok;
                        }
                        for (an, base) in &checked_affine_exprs {
                            let aslot = self.lookup_slot(an).unwrap();
                            let ap = if let Some(vw) = self.hoisted_local_arr_views.get(an) {
                                vw.arr_ptr.clone()
                            } else {
                                self.load_slot(&aslot)
                            };
                            let bv = self.emit_expr(base, Some(&LTy::Int));
                            let lv = if let Some(vw) = self.hoisted_local_arr_views.get(an) {
                                vw.len.clone()
                            } else {
                                let lp = self.reg();
                                let lv = self.reg();
                                let _ = writeln!(self.body, "  {lp} = getelementptr inbounds i8, ptr {ap}, i64 8");
                                let _ = writeln!(self.body, "  {lv} = load i64, ptr {lp}{tb_len}");
                                lv
                            };
                            let bpos = self.reg();
                            let ble = self.reg();
                            let rem = self.reg();
                            let cb = self.reg();
                            let ok1 = self.reg();
                            let both = self.reg();
                            let n_ok = self.reg();
                            let _ = writeln!(self.body, "  {bpos} = icmp sge i64 {bv}, 0");
                            let _ = writeln!(self.body, "  {ble} = icmp sle i64 {bv}, {lv}");
                            let _ = writeln!(self.body, "  {rem} = sub i64 {lv}, {bv}");
                            let ev_cmp = if *inclusive { "slt" } else { "sle" };
                            let _ = writeln!(self.body, "  {cb} = icmp {ev_cmp} i64 {ev}, {rem}");
                            let _ = writeln!(self.body, "  {ok1} = and i1 {bpos}, {ble}");
                            let _ = writeln!(self.body, "  {both} = and i1 {ok1}, {cb}");
                            let _ = writeln!(self.body, "  {n_ok} = and i1 {ok_v}, {both}");
                            ok_v = n_ok;
                        }
                        let mut fw_bp_regs: Vec<(String, String)> = Vec::new();
                        for an in &fw_check_list {
                            let (ap, iv_reg, rv_reg) = if let Some(vw) = self.hoisted_local_arr_views.get(an) {
                                (vw.arr_ptr.clone(), vw.iter.clone(), vw.rc.clone())
                            } else {
                                let slot = self.lookup_slot(an).unwrap();
                                let ap = self.load_slot(&slot);
                                let ip = self.reg();
                                let iv = self.reg();
                                let rp = self.reg();
                                let rv = self.reg();
                                let _ = writeln!(self.body, "  {rp} = getelementptr inbounds i8, ptr {ap}, i64 24");
                                let _ = writeln!(self.body, "  {rv} = load i32, ptr {rp}{tb_rc}");
                                let _ = writeln!(self.body, "  {ip} = getelementptr inbounds i8, ptr {ap}, i64 28");
                                let _ = writeln!(self.body, "  {iv} = load i32, ptr {ip}{tb_iter}");
                                (ap, iv, rv)
                            };
                            let ci = self.reg();
                            let n_ok = self.reg();
                            let _ = writeln!(self.body, "  {ci} = icmp eq i32 {iv_reg}, 0");
                            let cr = self.reg();
                            let cir = self.reg();
                            let _ = writeln!(self.body, "  {cr} = icmp eq i32 {rv_reg}, 1");
                            let _ = writeln!(self.body, "  {cir} = and i1 {ci}, {cr}");
                            let _ = writeln!(self.body, "  {n_ok} = and i1 {ok_v}, {cir}");
                            ok_v = n_ok;
                            fw_bp_regs.push((an.clone(), ap));
                        }
                        let mut written_hoisted: HashSet<String> = HashSet::new();
                        Self::collect_any_written_arrs(body, &mut written_hoisted);
                        written_hoisted.retain(|an| fw_all.contains(an));
                        let do_alias_md = !written_hoisted.is_empty()
                            && fw_bp_regs.len() >= 2
                            && fw_bp_regs.len() <= 6;
                        if do_alias_md {
                            for i in 0..fw_bp_regs.len() {
                                for j in (i + 1)..fw_bp_regs.len() {
                                    let (ref n1, ref b1) = fw_bp_regs[i];
                                    let (ref n2, ref b2) = fw_bp_regs[j];
                                    if written_hoisted.contains(n1) || written_hoisted.contains(n2) {
                                        let ne = self.reg();
                                        let n_ok = self.reg();
                                        let _ = writeln!(self.body, "  {ne} = icmp ne ptr {b1}, {b2}");
                                        let _ = writeln!(self.body, "  {n_ok} = and i1 {ok_v}, {ne}");
                                        ok_v = n_ok;
                                    }
                                }
                            }
                        }
                        let mut ascii_str_regs: Vec<(String, String, i64, i64)> = Vec::new();
                        for (sn, min_off, max_off) in &ascii_str_list {
                            let slot = self.lookup_slot(sn).unwrap();
                            let sp = self.load_slot(&slot);
                            let alen = self.reg();
                            let end_adj = if *min_off > 0 {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = sub i64 {ev}, {min_off}");
                                r
                            } else {
                                ev.clone()
                            };
                            let c = self.reg();
                            let n_ok = self.reg();
                            let _ = writeln!(self.body, "  {alen} = call i64 @cune_str_ascii_len(ptr {sp})");
                            let _ = writeln!(self.body, "  {c} = icmp sle i64 {end_adj}, {alen}");
                            let _ = writeln!(self.body, "  {n_ok} = and i1 {ok_v}, {c}");
                            ok_v = n_ok;
                            ascii_str_regs.push((sn.clone(), sp, *min_off, *max_off));
                        }
                        let mut ascii_char_regs: Vec<(String, String)> = Vec::new();
                        for cn in &ascii_char_list {
                            let slot = self.lookup_slot(cn).unwrap();
                            let cp = self.load_slot(&slot);
                            let b0 = self.reg();
                            let p1 = self.reg();
                            let b1 = self.reg();
                            let nn = self.reg();
                            let aok = self.reg();
                            let z1 = self.reg();
                            let c1 = self.reg();
                            let cok = self.reg();
                            let n_ok = self.reg();
                            let _ = writeln!(self.body, "  {b0} = load i8, ptr {cp}");
                            let _ = writeln!(self.body, "  {p1} = getelementptr inbounds i8, ptr {cp}, i64 1");
                            let _ = writeln!(self.body, "  {b1} = load i8, ptr {p1}");
                            let _ = writeln!(self.body, "  {nn} = icmp ne i8 {b0}, 0");
                            let _ = writeln!(self.body, "  {aok} = icmp ult i8 {b0}, 128");
                            let _ = writeln!(self.body, "  {z1} = icmp eq i8 {b1}, 0");
                            let _ = writeln!(self.body, "  {c1} = and i1 {nn}, {aok}");
                            let _ = writeln!(self.body, "  {cok} = and i1 {c1}, {z1}");
                            let _ = writeln!(self.body, "  {n_ok} = and i1 {ok_v}, {cok}");
                            ok_v = n_ok;
                            ascii_char_regs.push((cn.clone(), b0));
                        }
                        let fast_entry = self.lbl("fr_fast");
                        let slow_entry = self.lbl("fr_slow");
                        let _ = writeln!(self.body, "  br i1 {ok_v}, label %{fast_entry}, label %{slow_entry}");
                        let _ = writeln!(self.body, "{fast_entry}:");
                        // Hoist array data pointers once in the fast pre-header (arrays cannot reallocate/reassign in loop).
                        let mut saved_hoisted: Vec<(String, Option<String>)> = Vec::new();
                        for (an, bp) in &fw_bp_regs {
                            let dp = if let Some(vw) = self.hoisted_local_arr_views.get(an) {
                                vw.data.clone()
                            } else {
                                let dp = self.reg();
                                let _ = writeln!(self.body, "  {dp} = load ptr, ptr {bp}{tb_data}");
                                dp
                            };
                            let prev = self.hoisted_arr_data.insert(an.clone(), dp);
                            saved_hoisted.push((an.clone(), prev));
                        }
                        let saved_alias_md = std::mem::take(&mut self.arr_alias_meta);
                        if do_alias_md {
                            let dom_id = self.meta_counter;
                            self.meta_counter += 1;
                            let _ = writeln!(self.meta_defs, "!{dom_id} = distinct !{{!{dom_id}, !\"cune_arr_dom_{dom_id}\"}}");
                            let mut scope_ids: Vec<(String, usize)> = Vec::new();
                            for (an, _) in &fw_bp_regs {
                                let sid = self.meta_counter;
                                self.meta_counter += 1;
                                let _ = writeln!(self.meta_defs, "!{sid} = distinct !{{!{sid}, !{dom_id}, !\"arr_{an}\"}}");
                                scope_ids.push((an.clone(), sid));
                            }
                            let written_scope_list: Vec<usize> = scope_ids
                                .iter()
                                .filter(|(an, _)| written_hoisted.contains(an))
                                .map(|(_, sid)| *sid)
                                .collect();
                            for (an, sid) in &scope_ids {
                                let is_w = written_hoisted.contains(an);
                                let own_id = self.meta_counter;
                                self.meta_counter += 1;
                                let _ = writeln!(self.meta_defs, "!{own_id} = !{{!{sid}}}");
                                let others: Vec<String> = if is_w {
                                    scope_ids.iter().filter(|(_, s)| s != sid).map(|(_, s)| format!("!{s}")).collect()
                                } else {
                                    written_scope_list.iter().map(|s| format!("!{s}")).collect()
                                };
                                if !others.is_empty() {
                                    let noa_id = self.meta_counter;
                                    self.meta_counter += 1;
                                    let _ = writeln!(self.meta_defs, "!{noa_id} = !{{{}}}", others.join(", "));
                                    self.arr_alias_meta.insert(
                                        an.clone(),
                                        format!(", !alias.scope !{own_id}, !noalias !{noa_id}"),
                                    );
                                }
                            }
                        }
                        let mut saved_astr: Vec<(String, Option<(String, String, i64, i64)>)> = Vec::new();
                        for (sn, sp, mn, mx) in ascii_str_regs {
                            let prev = self.hoisted_ascii_strs.insert(sn.clone(), (sp, var_name.clone(), mn, mx));
                            saved_astr.push((sn, prev));
                        }
                        let mut saved_achar: Vec<(String, Option<String>)> = Vec::new();
                        for (cn, b0) in ascii_char_regs {
                            let prev = self.hoisted_ascii_chars.insert(cn.clone(), b0);
                            saved_achar.push((cn, prev));
                        }
                        let offset_names: HashSet<String> = offset_indexed.keys().cloned().collect();
                        emit_range_loop(self, Some(all_indexed), Some(offset_names), Some(affine_pairs), Some(&checked_affine_exprs), Some(fw_all), &end_l);
                        self.arr_alias_meta = saved_alias_md;
                        for (an, prev) in saved_hoisted {
                            if let Some(p) = prev {
                                self.hoisted_arr_data.insert(an, p);
                            } else {
                                self.hoisted_arr_data.remove(&an);
                            }
                        }
                        for (sn, prev) in saved_astr {
                            if let Some(p) = prev {
                                self.hoisted_ascii_strs.insert(sn, p);
                            } else {
                                self.hoisted_ascii_strs.remove(&sn);
                            }
                        }
                        for (cn, prev) in saved_achar {
                            if let Some(p) = prev {
                                self.hoisted_ascii_chars.insert(cn, p);
                            } else {
                                self.hoisted_ascii_chars.remove(&cn);
                            }
                        }
                        let _ = writeln!(self.body, "{slow_entry}:");
                        let slow_set = static_arr.map(|s| [s].into_iter().collect());
                        emit_range_loop(self, slow_set, None, None, None, None, &end_l);
                    } else {
                        let single_set = static_arr.map(|s| [s].into_iter().collect());
                        emit_range_loop(self, single_set, None, None, None, None, &end_l);
                    }
                    let _ = writeln!(self.body, "{end_l}:");
                    self.terminated = false;
                    for (sn, prev) in saved_fi_alens {
                        if let Some(p) = prev {
                            self.hoisted_ascii_lens.insert(sn, p);
                        } else {
                            self.hoisted_ascii_lens.remove(&sn);
                        }
                    }
                    if hoisted_len {
                        self.hoisted_len.pop();
                    }
                    self.pop_str_byte_lens(saved_sbl);
                    for f in added_local_views {
                        self.hoisted_local_arr_views.remove(&f);
                    }
                } else if let Expr::Call { callee, args, .. } = iter
                    && args.len() == 1
                    && let Expr::Field { object, field, .. } = callee.as_ref()
                    && field == "lines"
                    && matches!(object.as_ref(), Expr::Ident(m, _) if m == "fs")
                {
                    let path_v = self.emit_expr(&args[0].value, Some(&LTy::Str));
                    let it_p = self.reg();
                    let line_slot = self.reg();
                    let idx_slot = self.reg();
                    let _ = writeln!(self.body, "  {it_p} = call ptr @cune_fs_lines_open(ptr {path_v})");
                    let _ = writeln!(self.body, "  {line_slot} = alloca ptr");
                    let _ = writeln!(self.body, "  {idx_slot} = alloca i64");
                    let _ = writeln!(self.body, "  store i64 0, ptr {idx_slot}");
                    let hdr = self.lbl("fsl_cond");
                    let bd = self.lbl("fsl_body");
                    let step = self.lbl("fsl_step");
                    let end_l = self.lbl("fsl_end");
                    let _ = writeln!(self.body, "  br label %{hdr}");
                    let _ = writeln!(self.body, "{hdr}:");
                    let mut fsl_locals = std::collections::HashSet::new();
                    fsl_locals.insert(var_name.clone());
                    let line_safe = !self.stmts_has_non_scalar_return(body)
                        && self.stmts_str_pool_safe(body, &mut fsl_locals);
                    let next_fn = if line_safe { "@cune_fs_lines_next" } else { "@cune_fs_lines_next_copy" };
                    let next_l = self.reg();
                    let has_l = self.reg();
                    let _ = writeln!(self.body, "  {next_l} = call ptr {next_fn}(ptr {it_p})");
                    let _ = writeln!(self.body, "  store ptr {next_l}, ptr {line_slot}");
                    let _ = writeln!(self.body, "  {has_l} = icmp ne ptr {next_l}, null");
                    let _ = writeln!(self.body, "  br i1 {has_l}, label %{bd}, label %{end_l}");
                    let _ = writeln!(self.body, "{bd}:");
                    self.terminated = false;
                    self.active_iter_guards.push((it_p.clone(), "cune_fs_lines_close", "", String::new()));
                    self.loop_stack.push((end_l.clone(), step.clone(), self.env.len()));
                    self.push_env();
                    if let Some(kv) = key_var {
                        let ip = self.reg();
                        let kv_val = self.reg();
                        let _ = writeln!(self.body, "  {kv_val} = load i64, ptr {idx_slot}");
                        let _ = writeln!(self.body, "  {ip} = alloca i64");
                        let _ = writeln!(self.body, "  store i64 {kv_val}, ptr {ip}");
                        self.bind_slot(kv.clone(), ip, LTy::Int);
                    }
                    self.bind_slot(var_name.clone(), line_slot, LTy::Str);
                    let fsl_pool_mark = if line_safe && self.stmts_may_alloc_str(body) {
                        let m = self.reg();
                        let _ = writeln!(self.body, "  {m} = call i64 @cune_str_pool_mark()");
                        Some(m)
                    } else {
                        None
                    };
                    self.loop_pool_marks.push(fsl_pool_mark.clone());
                    self.emit_stmts(body);
                    self.loop_pool_marks.pop();
                    if !self.terminated {
                        self.emit_top_scope_releases();
                        if let Some(m) = fsl_pool_mark {
                            let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {m})");
                        }
                        let _ = writeln!(self.body, "  br label %{step}");
                    }
                    self.pop_env();
                    self.loop_stack.pop();
                    self.active_iter_guards.pop();
                    let _ = writeln!(self.body, "{step}:");
                    let cur_i = self.reg();
                    let nxt_i = self.reg();
                    let _ = writeln!(self.body, "  {cur_i} = load i64, ptr {idx_slot}");
                    let _ = writeln!(self.body, "  {nxt_i} = add i64 {cur_i}, 1");
                    let _ = writeln!(self.body, "  store i64 {nxt_i}, ptr {idx_slot}");
                    let _ = writeln!(self.body, "  br label %{hdr}");
                    let _ = writeln!(self.body, "{end_l}:");
                    let _ = writeln!(self.body, "  call void @cune_fs_lines_close(ptr {it_p})");
                    self.terminated = false;
                } else if let Expr::Call { callee, args, .. } = iter
                    && args.is_empty()
                    && let Expr::Field { object, field, .. } = callee.as_ref()
                    && field == "lines"
                    && matches!(object.as_ref(), Expr::Ident(_, _))
                    && self.consume_lines_calls.contains(&(callee.as_ref() as *const Expr as usize))
                {
                    let src_s = self.emit_expr(object, Some(&LTy::Str));
                    let cur_slot = self.reg();
                    let end_slot = self.reg();
                    let fb_arr_slot = self.reg();
                    let fb_len_slot = self.reg();
                    let idx_slot = self.reg();
                    let line_slot = self.reg();
                    let _ = writeln!(self.body, "  {cur_slot} = alloca ptr");
                    let _ = writeln!(self.body, "  {end_slot} = alloca ptr");
                    let _ = writeln!(self.body, "  {fb_arr_slot} = alloca ptr");
                    let _ = writeln!(self.body, "  {fb_len_slot} = alloca i64");
                    let _ = writeln!(self.body, "  {idx_slot} = alloca i64");
                    let _ = writeln!(self.body, "  {line_slot} = alloca ptr");
                    let _ = writeln!(self.body, "  store ptr null, ptr {fb_arr_slot}");
                    let _ = writeln!(self.body, "  store i64 0, ptr {fb_len_slot}");
                    let _ = writeln!(self.body, "  store i64 0, ptr {idx_slot}");
                    let ok_init = self.reg();
                    let _ = writeln!(self.body, "  {ok_init} = call i1 @cune_str_lines_inplace_init(ptr {src_s}, ptr {cur_slot}, ptr {end_slot})");
                    let init_fb = self.lbl("li_fb_init");
                    let hdr = self.lbl("li_cond");
                    let fast_next = self.lbl("li_fast");
                    let fb_next = self.lbl("li_fb");
                    let bd = self.lbl("li_body");
                    let step = self.lbl("li_step");
                    let end_l = self.lbl("li_end");
                    let _ = writeln!(self.body, "  br i1 {ok_init}, label %{hdr}, label %{init_fb}");
                    let _ = writeln!(self.body, "{init_fb}:");
                    let fb_arr = self.reg();
                    let fb_len = self.reg();
                    let _ = writeln!(self.body, "  {fb_arr} = call ptr @cune_str_lines(ptr {src_s})");
                    let _ = writeln!(self.body, "  {fb_len} = call i64 @cune_arr_len(ptr {fb_arr})");
                    let _ = writeln!(self.body, "  store ptr {fb_arr}, ptr {fb_arr_slot}");
                    let _ = writeln!(self.body, "  store i64 {fb_len}, ptr {fb_len_slot}");
                    let _ = writeln!(self.body, "  br label %{hdr}");
                    let _ = writeln!(self.body, "{hdr}:");
                    let _ = writeln!(self.body, "  br i1 {ok_init}, label %{fast_next}, label %{fb_next}");
                    let _ = writeln!(self.body, "{fast_next}:");
                    let end_p = self.reg();
                    let next_l = self.reg();
                    let has_fast = self.reg();
                    let _ = writeln!(self.body, "  {end_p} = load ptr, ptr {end_slot}");
                    let _ = writeln!(self.body, "  {next_l} = call ptr @cune_str_lines_next(ptr {cur_slot}, ptr {end_p})");
                    let _ = writeln!(self.body, "  store ptr {next_l}, ptr {line_slot}");
                    let _ = writeln!(self.body, "  {has_fast} = icmp ne ptr {next_l}, null");
                    let _ = writeln!(self.body, "  br i1 {has_fast}, label %{bd}, label %{end_l}");
                    let _ = writeln!(self.body, "{fb_next}:");
                    let fbi = self.reg();
                    let fbl = self.reg();
                    let has_fb = self.reg();
                    let _ = writeln!(self.body, "  {fbi} = load i64, ptr {idx_slot}");
                    let _ = writeln!(self.body, "  {fbl} = load i64, ptr {fb_len_slot}");
                    let _ = writeln!(self.body, "  {has_fb} = icmp slt i64 {fbi}, {fbl}");
                    let fb_load = self.lbl("li_fb_load");
                    let _ = writeln!(self.body, "  br i1 {has_fb}, label %{fb_load}, label %{end_l}");
                    let _ = writeln!(self.body, "{fb_load}:");
                    let fba = self.reg();
                    let fbd = self.reg();
                    let fbep = self.reg();
                    let fbev = self.reg();
                    let _ = writeln!(self.body, "  {fba} = load ptr, ptr {fb_arr_slot}");
                    let _ = writeln!(self.body, "  {fbd} = call ptr @cune_arr_data(ptr {fba})");
                    let _ = writeln!(self.body, "  {fbep} = getelementptr inbounds ptr, ptr {fbd}, i64 {fbi}");
                    let _ = writeln!(self.body, "  {fbev} = load ptr, ptr {fbep}");
                    let _ = writeln!(self.body, "  store ptr {fbev}, ptr {line_slot}");
                    let _ = writeln!(self.body, "  br label %{bd}");
                    let _ = writeln!(self.body, "{bd}:");
                    self.terminated = false;
                    self.active_iter_guards.push((String::new(), "", "", fb_arr_slot.clone()));
                    self.loop_stack.push((end_l.clone(), step.clone(), self.env.len()));
                    self.push_env();
                    if let Some(kv) = key_var {
                        let ip = self.reg();
                        let kv_val = self.reg();
                        let _ = writeln!(self.body, "  {kv_val} = load i64, ptr {idx_slot}");
                        let _ = writeln!(self.body, "  {ip} = alloca i64");
                        let _ = writeln!(self.body, "  store i64 {kv_val}, ptr {ip}");
                        self.bind_slot(kv.clone(), ip, LTy::Int);
                    }
                    self.bind_slot(var_name.clone(), line_slot, LTy::Str);
                    let li_pool_mark = if self.can_reset_str_pool_in_loop(body, var_name) {
                        let m = self.reg();
                        let _ = writeln!(self.body, "  {m} = call i64 @cune_str_pool_mark()");
                        Some(m)
                    } else {
                        None
                    };
                    self.loop_pool_marks.push(li_pool_mark.clone());
                    self.emit_stmts(body);
                    self.loop_pool_marks.pop();
                    if !self.terminated {
                        self.emit_top_scope_releases();
                        if let Some(m) = li_pool_mark {
                            let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {m})");
                        }
                        let _ = writeln!(self.body, "  br label %{step}");
                    }
                    self.pop_env();
                    self.loop_stack.pop();
                    self.active_iter_guards.pop();
                    let _ = writeln!(self.body, "{step}:");
                    let cur_i = self.reg();
                    let nxt_i = self.reg();
                    let _ = writeln!(self.body, "  {cur_i} = load i64, ptr {idx_slot}");
                    let _ = writeln!(self.body, "  {nxt_i} = add i64 {cur_i}, 1");
                    let _ = writeln!(self.body, "  store i64 {nxt_i}, ptr {idx_slot}");
                    let _ = writeln!(self.body, "  br label %{hdr}");
                    let _ = writeln!(self.body, "{end_l}:");
                    self.active_iter_guards.pop();
                    let end_fba = self.reg();
                    let _ = writeln!(self.body, "  {end_fba} = load ptr, ptr {fb_arr_slot}");
                    let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {end_fba})");
                    self.terminated = false;
                } else {
                    let added_local_views = self.hoist_local_arr_views(body, None);
                    let saved_sbl = self.push_str_byte_lens(body, None);
                    let iter_ty = self.infer_lty(iter);
                    let mut map_val_ty: Option<LTy> = None;
                    let mut map_is_int = false;
                    let mut borrowed_arr = false;
                    let mut borrowed_needs_guard = false;
                    let mut is_bytes_iter = false;
                    let iter_spec: Option<(LTy, String, &'static str, &'static str, String)> = match iter_ty {
                        LTy::Array(elem_ty) => {
                            let raw_a = self.emit_expr(iter, None);
                            if Self::can_borrow_for_in_arr(iter, body) {
                                borrowed_arr = true;
                                borrowed_needs_guard = Self::stmts_have_any_call(body);
                                if borrowed_needs_guard {
                                    let _ = writeln!(self.body, "  call void @cune_arr_iter_enter(ptr {raw_a})");
                                    Some((*elem_ty, raw_a.clone(), "cune_arr_iter_exit", "", raw_a))
                                } else {
                                    Some((*elem_ty, String::new(), "", "", raw_a))
                                }
                            } else {
                                let arr_c = self.reg();
                                let _ = writeln!(self.body, "  {arr_c} = call ptr @cune_arr_clone(ptr {raw_a})");
                                let _ = writeln!(self.body, "  call void @cune_arr_iter_enter(ptr {arr_c})");
                                Some((*elem_ty, arr_c.clone(), "cune_arr_iter_exit", "", arr_c))
                            }
                        }
                        LTy::Bytes => {
                            is_bytes_iter = true;
                            let raw_a = self.emit_expr(iter, None);
                            if Self::can_borrow_for_in_arr(iter, body) {
                                borrowed_arr = true;
                                borrowed_needs_guard = Self::stmts_have_any_call(body);
                                if borrowed_needs_guard {
                                    let _ = writeln!(self.body, "  call void @cune_arr_iter_enter(ptr {raw_a})");
                                    Some((LTy::Int, raw_a.clone(), "cune_arr_iter_exit", "", raw_a))
                                } else {
                                    Some((LTy::Int, String::new(), "", "", raw_a))
                                }
                            } else {
                                let arr_c = self.reg();
                                let _ = writeln!(self.body, "  {arr_c} = call ptr @cune_arr_clone(ptr {raw_a})");
                                let _ = writeln!(self.body, "  call void @cune_arr_iter_enter(ptr {arr_c})");
                                Some((LTy::Int, arr_c.clone(), "cune_arr_iter_exit", "", arr_c))
                            }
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
                        LTy::Map(key_ty, val_ty) => {
                            let is_int = *key_ty == LTy::Int;
                            map_is_int = is_int;
                            if key_var.is_some() {
                                map_val_ty = Some(*val_ty);
                            }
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
                        if !borrowed_arr {
                            self.active_iter_guards.push((guard_p.clone(), exit_fn, col_free_fn, snap_arr.clone()));
                        } else if borrowed_needs_guard {
                            self.active_iter_guards.push((guard_p.clone(), exit_fn, "", String::new()));
                        }
                        let len = self.reg();
                        let _ = writeln!(self.body, "  {len} = call i64 @cune_arr_len(ptr {snap_arr})");
                        let hoisted_data = if borrowed_arr {
                            let d = self.reg();
                            let _ = writeln!(self.body, "  {d} = call ptr @cune_arr_data(ptr {snap_arr})");
                            Some(d)
                        } else {
                            None
                        };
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
                        let data = if let Some(d) = &hoisted_data {
                            d.clone()
                        } else {
                            let d = self.reg();
                            let _ = writeln!(self.body, "  {d} = call ptr @cune_arr_data(ptr {snap_arr})");
                            d
                        };
                        let ep = self.reg();
                        let ev = self.reg();
                        if is_bytes_iter {
                            let bv = self.reg();
                            let _ = writeln!(self.body, "  {ep} = getelementptr inbounds i8, ptr {data}, i64 {cur}");
                            let _ = writeln!(self.body, "  {bv} = load i8, ptr {ep}");
                            let _ = writeln!(self.body, "  {ev} = zext i8 {bv} to i64");
                        } else {
                            let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {cur}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}", elem_ty.ir_ty());
                        }
                        self.loop_stack.push((end_l.clone(), step.clone(), self.env.len()));
                        self.push_env();
                        if let Some(kv) = key_var {
                            if let Some(vty) = &map_val_ty {
                                let kp = self.reg();
                                let _ = writeln!(self.body, "  {kp} = alloca {}", elem_ty.ir_ty());
                                let _ = writeln!(self.body, "  store {} {ev}, ptr {kp}", elem_ty.ir_ty());
                                self.bind_slot(kv.clone(), kp, elem_ty.clone());

                                let get_fn = if map_is_int { "cune_imap_get_raw" } else { "cune_map_get_raw" };
                                let k_ir = if map_is_int { "i64" } else { "ptr" };
                                let vp = self.reg();
                                let _ = writeln!(self.body, "  {vp} = alloca {}", vty.ir_ty());
                                let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {vp}", vty.ir_ty());
                                let _ok = self.reg();
                                let _ = writeln!(self.body, "  {_ok} = call i1 @{get_fn}(ptr {guard_p}, {k_ir} {ev}, ptr {vp})");
                                if matches!(vty, LTy::Class(_) | LTy::Fn { .. }) {
                                    let lv = self.reg();
                                    let _ = writeln!(self.body, "  {lv} = load ptr, ptr {vp}");
                                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {lv})");
                                }
                                self.bind_slot(var_name.clone(), vp, vty.clone());
                            } else {
                                let ip = self.reg();
                                let _ = writeln!(self.body, "  {ip} = alloca i64");
                                let _ = writeln!(self.body, "  store i64 {cur}, ptr {ip}");
                                self.bind_slot(kv.clone(), ip, LTy::Int);

                                let borrow_elem = borrowed_arr
                                    && matches!(&elem_ty, LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. })
                                    && Self::stmts_safe_borrow(body, var_name, "", None);
                                let ev_owned = if borrow_elem {
                                    ev.clone()
                                } else {
                                    self.emit_val_own_retain(&ev, &elem_ty)
                                };
                                let vp = self.reg();
                                let _ = writeln!(self.body, "  {vp} = alloca {}", elem_ty.ir_ty());
                                let _ = writeln!(self.body, "  store {} {ev_owned}, ptr {vp}", elem_ty.ir_ty());
                                if borrow_elem {
                                    self.bind_slot_borrowed(var_name.clone(), vp, elem_ty);
                                } else {
                                    self.bind_slot(var_name.clone(), vp, elem_ty);
                                }
                            }
                        } else {
                            let borrow_elem = borrowed_arr
                                && matches!(&elem_ty, LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. })
                                && Self::stmts_safe_borrow(body, var_name, "", None);
                            let ev_owned = if borrow_elem {
                                ev.clone()
                            } else {
                                self.emit_val_own_retain(&ev, &elem_ty)
                            };
                            let vp = self.reg();
                            let _ = writeln!(self.body, "  {vp} = alloca {}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  store {} {ev_owned}, ptr {vp}", elem_ty.ir_ty());
                            if borrow_elem {
                                self.bind_slot_borrowed(var_name.clone(), vp, elem_ty);
                            } else {
                                self.bind_slot(var_name.clone(), vp, elem_ty);
                            }
                        }
                        let col_pool_mark = if self.can_reset_str_pool_in_loop(body, var_name) {
                            let m = self.reg();
                            let _ = writeln!(self.body, "  {m} = call i64 @cune_str_pool_mark()");
                            Some(m)
                        } else {
                            None
                        };
                        self.loop_pool_marks.push(col_pool_mark.clone());
                        self.emit_stmts(body);
                        self.loop_pool_marks.pop();
                        if !self.terminated {
                            self.emit_top_scope_releases();
                            if let Some(m) = col_pool_mark {
                                let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {m})");
                            }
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
                        if !borrowed_arr {
                            self.active_iter_guards.pop();
                            let _ = writeln!(self.body, "  call void @{exit_fn}(ptr {guard_p})");
                            let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {snap_arr})");
                            if !col_free_fn.is_empty() {
                                let _ = writeln!(self.body, "  call void @{col_free_fn}(ptr {guard_p})");
                            }
                        } else if borrowed_needs_guard {
                            self.active_iter_guards.pop();
                            let _ = writeln!(self.body, "  call void @{exit_fn}(ptr {guard_p})");
                        }
                        self.terminated = false;
                    }
                    self.pop_str_byte_lens(saved_sbl);
                    for f in added_local_views {
                        self.hoisted_local_arr_views.remove(&f);
                    }
                }
            }
            Stmt::Expr(expr, _) => {
                let wrap_pool = match expr {
                    Expr::Call { callee, args, .. } => {
                        let is_sink = match callee.as_ref() {
                            Expr::Ident(n, _) => matches!(n.as_str(), "print" | "eprint" | "assert"),
                            Expr::Field { object, field, .. } => {
                                matches!(object.as_ref(), Expr::Ident(m, _) if m == "io")
                                    && matches!(field.as_str(), "write" | "writeln" | "ewrite")
                            }
                            _ => false,
                        };
                        is_sink && args.iter().all(|a| Self::is_pure_str_pool_expr(&a.value))
                    }
                    _ => false,
                };
                if wrap_pool {
                    let mark = self.reg();
                    let _ = writeln!(self.body, "  {mark} = call i64 @cune_str_pool_mark()");
                    let _ = self.emit_expr(expr, None);
                    let _ = writeln!(self.body, "  call void @cune_str_pool_reset(i64 {mark})");
                } else {
                    let val = self.emit_expr(expr, None);
                    if let Expr::Call { callee, .. } = expr {
                        if let Expr::Field { field, .. } = callee.as_ref() {
                            if field == "pop" {
                                let raw_ty = self.infer_raw_lty(expr);
                                if matches!(&raw_ty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. } | LTy::Trait(_))) {
                                    self.emit_opt_release_val(&val, &raw_ty);
                                } else if matches!(&raw_ty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Array(_))) {
                                    let has = self.reg();
                                    let payload = self.reg();
                                    let tl = self.lbl("pop_arr_y");
                                    let nl = self.lbl("pop_arr_n");
                                    let _ = writeln!(self.body, "  {has} = extractvalue %CuneOpt_ptr {val}, 0");
                                    let _ = writeln!(self.body, "  {payload} = extractvalue %CuneOpt_ptr {val}, 1");
                                    let _ = writeln!(self.body, "  br i1 {has}, label %{tl}, label %{nl}");
                                    let _ = writeln!(self.body, "{tl}:");
                                    let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {payload})");
                                    let _ = writeln!(self.body, "  br label %{nl}");
                                    let _ = writeln!(self.body, "{nl}:");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    pub(super) fn load_slot(&mut self, slot: &LocalSlot) -> String {
        let r = self.reg();
        let _ = writeln!(self.body, "  {r} = load {}, ptr {}", slot.ty.ir_ty(), slot.ptr);
        r
    }

    pub(super) fn emit_return(&mut self, expr: Option<&Expr>) {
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
            (RetType::FallibleUnit, Some(e)) if matches!(self.infer_raw_lty(e), LTy::UnitRes) => {
                let val = self.emit_expr(e, None);
                if self.terminated {
                    return;
                }
                self.emit_run_defers();
                self.emit_all_local_releases();
                let _ = writeln!(self.body, "  ret %CuneUnitRes {val}");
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
                let mut val = self.coerce_val_to_lty(val_raw, &actual, &ty);
                let is_borrowed_col = matches!(e, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. });
                if matches!(&ty, LTy::Array(_) | LTy::Bytes) && is_borrowed_col {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_clone(ptr {val})");
                    val = r;
                } else if matches!(&ty, LTy::Chan(_)) && is_borrowed_col {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_clone(ptr {val})");
                    val = r;
                } else if let LTy::Map(k, _) = &ty && is_borrowed_col {
                    let cf = if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" };
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                    val = r;
                } else if let LTy::Set(se) = &ty && is_borrowed_col {
                    let cf = format!("{}_clone", Self::set_kind(se.as_ref()).0);
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                    val = r;
                } else if matches!(&ty, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(e) {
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
                let raw_actual = self.infer_raw_lty(e);
                let res_ty = LTy::Res(Box::new(inner.clone()));
                if matches!(&raw_actual, LTy::Res(r) if r.as_ref() == &inner) {
                    let val = self.emit_expr(e, None);
                    if self.terminated {
                        return;
                    }
                    self.emit_run_defers();
                    self.emit_all_local_releases();
                    let _ = writeln!(self.body, "  ret {} {val}", res_ty.ir_ty());
                    self.terminated = true;
                    return;
                }
                let actual = self.infer_lty(e);
                let val_raw = self.emit_expr(e, Some(&inner));
                if self.terminated {
                    return;
                }
                let mut val = self.coerce_val_to_lty(val_raw, &actual, &inner);
                let is_borrowed_col = matches!(e, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. });
                if matches!(&inner, LTy::Array(_) | LTy::Bytes) && is_borrowed_col {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_clone(ptr {val})");
                    val = r;
                } else if matches!(&inner, LTy::Chan(_)) && is_borrowed_col {
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_clone(ptr {val})");
                    val = r;
                } else if let LTy::Map(k, _) = &inner && is_borrowed_col {
                    let cf = if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" };
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                    val = r;
                } else if let LTy::Set(se) = &inner && is_borrowed_col {
                    let cf = format!("{}_clone", Self::set_kind(se.as_ref()).0);
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {val})");
                    val = r;
                } else if matches!(&inner, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(e) {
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

    pub(super) fn emit_fail_msg(&mut self, msg: &str) {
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

    pub(super) fn is_pure_str_pool_expr(e: &Expr) -> bool {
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

    pub(super) fn emit_opt_wrap(&mut self, e: &Expr, opt_ty: &LTy) -> String {
        if matches!(e, Expr::Null(_)) {
            return "zeroinitializer".into();
        }
        if matches!(e, Expr::Switch { .. } | Expr::If { .. }) {
            return self.emit_expr(e, Some(opt_ty));
        }
        if matches!(self.infer_raw_lty(e), LTy::Opt(_)) {
            return self.emit_expr(e, None);
        }
        if let LTy::Opt(inner) = opt_ty {
            let actual = self.infer_raw_lty(e);
            let raw_v = self.emit_expr(e, Some(inner));
            if self.terminated {
                return "zeroinitializer".into();
            }
            let mut v = self.coerce_val_to_lty(raw_v, &actual, inner);
            if v == "0" && inner.ir_ty() == "ptr" {
                v = "null".into();
            }
            let r1 = self.reg();
            let r2 = self.reg();
            let _ = writeln!(self.body, "  {r1} = insertvalue {} zeroinitializer, i1 true, 0", opt_ty.ir_ty());
            let _ = writeln!(self.body, "  {r2} = insertvalue {} {r1}, {} {v}, 1", opt_ty.ir_ty(), inner.ir_ty());
            return r2;
        }
        self.emit_expr(e, Some(opt_ty))
    }

    pub(super) fn lookup_hoisted_len(&self, key: &str) -> Option<String> {
        for m in self.hoisted_len.iter().rev() {
            if let Some(v) = m.get(key) {
                return Some(v.clone());
            }
        }
        None
    }

    pub(super) fn len_cache_key(&self, object: &Expr) -> Option<String> {
        match object {
            Expr::Ident(n, _) => {
                if let Some(slot) = self.lookup_slot(n) {
                    if matches!(slot.ty, LTy::Str | LTy::Array(_) | LTy::Bytes) {
                        return Some(format!("id:{n}"));
                    }
                }
                None
            }
            Expr::Field { object: inner, field, .. } => {
                if let Expr::Ident(on, _) = inner.as_ref() {
                    if let Some(slot) = self.lookup_slot(on) {
                        if let LTy::Class(cn) = &slot.ty {
                            if let Some(cd) = self.classes.get(cn) {
                                if let Some(fl) = cd
                                    .header_fields
                                    .iter()
                                    .chain(cd.body_fields.iter())
                                    .find(|fl| &fl.name == field && !fl.is_var)
                                {
                                    let ty = self.lty(&fl.ty);
                                    if matches!(ty, LTy::Str | LTy::Array(_) | LTy::Bytes) {
                                        return Some(format!("fld:{on}.{field}"));
                                    }
                                }
                            }
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub(super) fn stmts_declares_name(stmts: &[Stmt], name: &str) -> bool {
        for s in stmts {
            match s {
                Stmt::Let { name: n, .. } if n == name => return true,
                Stmt::Let { init, .. } => {
                    // a lambda/if expression inside an initializer can declare it too
                    if let Expr::Lambda { body, .. } = init {
                        if Self::stmts_declares_name(body, name) { return true; }
                    }
                }
                Stmt::Assign { value, .. } => {
                    if let Expr::Lambda { body, .. } = value {
                        if Self::stmts_declares_name(body, name) { return true; }
                    }
                }
                Stmt::Arena(b, _) => { if Self::stmts_declares_name(b, name) { return true; } }
                Stmt::If { then_body, else_body, .. } => {
                    if Self::stmts_declares_name(then_body, name)
                        || else_body.as_ref().is_some_and(|eb| Self::stmts_declares_name(eb, name))
                    { return true; }
                }
                Stmt::IfLet { then_body, else_body, .. } => {
                    if Self::stmts_declares_name(then_body, name)
                        || else_body.as_ref().is_some_and(|eb| Self::stmts_declares_name(eb, name))
                    { return true; }
                }
                Stmt::ForWhile { body, .. } | Stmt::ForIn { body, .. } => {
                    if Self::stmts_declares_name(body, name) { return true; }
                }
                _ => {}
            }
        }
        false
    }

    pub(super) fn collect_len_candidates(
        &self,
        conds: &[&Expr],
        body: &[Stmt],
    ) -> Vec<(String, Expr)> {
        fn walk_expr(
            cg: &LlvmCodegen,
            e: &Expr,
            out: &mut Vec<(String, Expr)>,
        ) {
            match e {
                Expr::Call { callee, args, .. } => {
                    if args.is_empty() {
                        if let Expr::Field { object, field, .. } = callee.as_ref() {
                            if field == "len" || field == "isEmpty" {
                                if let Some(key) = cg.len_cache_key(object) {
                                    if !out.iter().any(|(k, _)| k == &key) {
                                        out.push((key, object.as_ref().clone()));
                                    }
                                }
                            }
                        }
                    }
                    walk_expr(cg, callee, out);
                    for a in args {
                        walk_expr(cg, &a.value, out);
                    }
                }
                Expr::Field { object, .. }
                | Expr::Unary { expr: object, .. }
                | Expr::Try { expr: object, .. } => walk_expr(cg, object, out),
                Expr::Index { object, index, .. } => {
                    walk_expr(cg, object, out);
                    walk_expr(cg, index, out);
                }
                Expr::Slice { object, start, end, .. } => {
                    walk_expr(cg, object, out);
                    if let Some(x) = start { walk_expr(cg, x, out); }
                    if let Some(x) = end { walk_expr(cg, x, out); }
                }
                Expr::Binary { lhs, rhs, .. } => {
                    walk_expr(cg, lhs, out);
                    walk_expr(cg, rhs, out);
                }
                Expr::InterpStr(segs, _) => {
                    for sg in segs {
                        if let InterpSegment::Expr { expr, .. } = sg {
                            walk_expr(cg, expr, out);
                        }
                    }
                }
                Expr::Array(es, _) | Expr::Set(es, _) => {
                    for x in es { walk_expr(cg, x, out); }
                }
                Expr::Map(entries, _) => {
                    for (k, v) in entries { walk_expr(cg, k, out); walk_expr(cg, v, out); }
                }
                Expr::New { args, .. } => {
                    for a in args { walk_expr(cg, &a.value, out); }
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    walk_expr(cg, first, out);
                    for (_, x) in ops { walk_expr(cg, x, out); }
                }
                Expr::Or { lhs, rhs, .. } => {
                    walk_expr(cg, lhs, out);
                    match rhs {
                        OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => walk_expr(cg, v, out),
                        OrRhs::Return(Some(v)) => walk_expr(cg, v, out),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            for st in b { walk_stmt(cg, st, out); }
                        }
                        _ => {}
                    }
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    walk_expr(cg, scrutinee, out);
                    for arm in arms { walk_expr(cg, &arm.body, out); }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    walk_expr(cg, cond, out);
                    for st in then_body { walk_stmt(cg, st, out); }
                    for st in else_body { walk_stmt(cg, st, out); }
                }
                Expr::Lambda { body, .. } => {
                    for st in body { walk_stmt(cg, st, out); }
                }
                _ => {}
            }
        }
        fn walk_stmt(cg: &LlvmCodegen, s: &Stmt, out: &mut Vec<(String, Expr)>) {
            match s {
                Stmt::Let { init, .. } => walk_expr(cg, init, out),
                Stmt::Assign { target, value, .. } => {
                    walk_expr(cg, target, out);
                    walk_expr(cg, value, out);
                }
                Stmt::Return(Some(e), _) | Stmt::Fail(e, _) | Stmt::Defer(e, _) | Stmt::Expr(e, _) => {
                    walk_expr(cg, e, out);
                }
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
                Stmt::Arena(b, _) => { for st in b { walk_stmt(cg, st, out); } }
                Stmt::If { cond, then_body, else_body, .. } => {
                    walk_expr(cg, cond, out);
                    for st in then_body { walk_stmt(cg, st, out); }
                    if let Some(eb) = else_body { for st in eb { walk_stmt(cg, st, out); } }
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    walk_expr(cg, expr, out);
                    for st in then_body { walk_stmt(cg, st, out); }
                    if let Some(eb) = else_body { for st in eb { walk_stmt(cg, st, out); } }
                }
                Stmt::ForWhile { cond, body, .. } => {
                    walk_expr(cg, cond, out);
                    for st in body { walk_stmt(cg, st, out); }
                }
                Stmt::ForIn { iter, body, .. } => {
                    walk_expr(cg, iter, out);
                    for st in body { walk_stmt(cg, st, out); }
                }
            }
        }
        let mut out = Vec::new();
        for c in conds {
            walk_expr(self, c, &mut out);
        }
        for st in body {
            walk_stmt(self, st, &mut out);
        }
        // Filter out variables that can change inside the loop body.
        let _ = conds;
        out.retain(|(_key, obj)| match obj {
            Expr::Ident(n, _) => {
                !Self::stmts_declares_name(body, n)
                    && !Self::stmts_mutate_var(body, n)
                    && !Self::stmts_mutate_arr_len_or_reassign(body, n)
                    && !Self::stmts_passes_var_arg(body, n)
            }
            Expr::Field { object, .. } => {
                if let Expr::Ident(on, _) = object.as_ref() {
                    !Self::stmts_declares_name(body, on)
                        && !Self::stmts_mutate_var(body, on)
                        && !Self::stmts_passes_var_arg(body, on)
                } else {
                    false
                }
            }
            _ => false,
        });
        let _ = &out;
        out
    }

    pub(super) fn stmts_passes_var_arg(stmts: &[Stmt], name: &str) -> bool {
        fn in_expr(e: &Expr, name: &str) -> bool {
            match e {
                Expr::Call { callee, args, .. } => {
                    args.iter().any(|a| {
                        (a.is_var && matches!(&a.value, Expr::Ident(n, _) if n == name))
                            || in_expr(&a.value, name)
                    }) || in_expr(callee, name)
                }
                Expr::Binary { lhs, rhs, .. } => in_expr(lhs, name) || in_expr(rhs, name),
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => in_expr(expr, name),
                Expr::Field { object, .. } => in_expr(object, name),
                Expr::Index { object, index, .. } => in_expr(object, name) || in_expr(index, name),
                Expr::Array(es, _) | Expr::Set(es, _) => es.iter().any(|x| in_expr(x, name)),
                Expr::Map(entries, _) => entries.iter().any(|(k, v)| in_expr(k, name) || in_expr(v, name)),
                Expr::New { args, .. } => args.iter().any(|a| in_expr(&a.value, name)),
                Expr::InterpStr(segs, _) => segs.iter().any(|sg| match sg {
                    InterpSegment::Expr { expr, .. } => in_expr(expr, name),
                    _ => false,
                }),
                Expr::Or { lhs, rhs, .. } => {
                    in_expr(lhs, name)
                        || match rhs {
                            OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => in_expr(v, name),
                            OrRhs::Return(Some(v)) => in_expr(v, name),
                            OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => b.iter().any(|st| in_stmt(st, name)),
                            _ => false,
                        }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    in_expr(cond, name)
                        || then_body.iter().any(|st| in_stmt(st, name))
                        || else_body.iter().any(|st| in_stmt(st, name))
                }
                Expr::Lambda { body, .. } => body.iter().any(|st| in_stmt(st, name)),
                Expr::Switch { scrutinee, arms, .. } => {
                    in_expr(scrutinee, name) || arms.iter().any(|a| in_expr(&a.body, name))
                }
                Expr::Slice { object, start, end, .. } => {
                    in_expr(object, name)
                        || start.as_ref().is_some_and(|x| in_expr(x, name))
                        || end.as_ref().is_some_and(|x| in_expr(x, name))
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    in_expr(first, name) || ops.iter().any(|(_, x)| in_expr(x, name))
                }
                _ => false,
            }
        }
        fn in_stmt(s: &Stmt, name: &str) -> bool {
            match s {
                Stmt::Let { init, .. } => in_expr(init, name),
                Stmt::Assign { target, value, .. } => in_expr(target, name) || in_expr(value, name),
                Stmt::Return(Some(e), _) | Stmt::Fail(e, _) | Stmt::Defer(e, _) | Stmt::Expr(e, _) => {
                    in_expr(e, name)
                }
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
                Stmt::Arena(b, _) => b.iter().any(|st| in_stmt(st, name)),
                Stmt::If { cond, then_body, else_body, .. } => {
                    in_expr(cond, name)
                        || then_body.iter().any(|st| in_stmt(st, name))
                        || else_body.as_ref().is_some_and(|eb| eb.iter().any(|st| in_stmt(st, name)))
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    in_expr(expr, name)
                        || then_body.iter().any(|st| in_stmt(st, name))
                        || else_body.as_ref().is_some_and(|eb| eb.iter().any(|st| in_stmt(st, name)))
                }
                Stmt::ForWhile { cond, body, .. } => {
                    in_expr(cond, name) || body.iter().any(|st| in_stmt(st, name))
                }
                Stmt::ForIn { iter, body, .. } => {
                    in_expr(iter, name) || body.iter().any(|st| in_stmt(st, name))
                }
            }
        }
        stmts.iter().any(|s| in_stmt(s, name))
    }

    pub(super) fn emit_hoisted_len(&mut self, object: &Expr) -> Option<String> {
        let obj_ty = self.infer_lty(object);
        let obj_v = self.emit_expr(object, None);
        match obj_ty {
            LTy::Str | LTy::Path | LTy::File => {
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = call i64 @cune_str_len(ptr {obj_v})");
                Some(r)
            }
            LTy::Array(_) | LTy::Bytes => {
                let tb_len = self.tbaa_arr_md(1);
                let r = self.reg();
                let lp = self.reg();
                let _ = writeln!(self.body, "  {lp} = getelementptr inbounds i8, ptr {obj_v}, i64 8");
                let _ = writeln!(self.body, "  {r} = load i64, ptr {lp}{tb_len}");
                Some(r)
            }
            _ => None,
        }
    }

    /// Hoist `self.<field>` array views (array ptr, data ptr, len, iter_count)
    /// for loops that don't mutate the array's length or reassign the field.
    /// Returns the list of fields that were newly added so the caller can restore.
    pub(super) fn hoist_self_field_views(&mut self, body: &[Stmt]) -> Vec<String> {
        let cands = self.collect_hoistable_self_field_arrays(body);
        let mut added = Vec::new();
        for (field, idx, fty) in cands {
            if self.hoisted_self_field_views.contains_key(&field) {
                continue;
            }
            let Some(self_slot) = self.lookup_slot("self") else { continue; };
            let LTy::Class(cn) = self_slot.ty.clone() else { continue; };
            let elem_ty = match &fty {
                LTy::Array(e) => (**e).clone(),
                LTy::Bytes => LTy::Int,
                _ => continue,
            };
            let self_p = self.load_slot(&self_slot);
            let fp = self.reg();
            let arr = self.reg();
            let tb = self.tbaa_class_md();
            let _ = writeln!(self.body, "  {fp} = getelementptr inbounds %{cn}, ptr {self_p}, i32 0, i32 {idx}");
            let _ = writeln!(self.body, "  {arr} = load ptr, ptr {fp}{tb}");
            let inv = self.lbl("fv_inv");
            let ok = self.lbl("fv_ok");
            let join = self.lbl("fv_join");
            let arr_null = self.reg();
            let _ = writeln!(self.body, "  {arr_null} = icmp eq ptr {arr}, null");
            let _ = writeln!(self.body, "  br i1 {arr_null}, label %{inv}, label %{ok}");
            let _ = writeln!(self.body, "{ok}:");
            let lenp = self.reg();
            let lenv = self.reg();
            let iterp = self.reg();
            let iterv = self.reg();
            let rcp = self.reg();
            let rcv = self.reg();
            let datav = self.reg();
            let _ = writeln!(self.body, "  {lenp} = getelementptr inbounds i8, ptr {arr}, i64 8");
            let _ = writeln!(self.body, "  {lenv} = load i64, ptr {lenp}");
            let _ = writeln!(self.body, "  {rcp} = getelementptr inbounds i8, ptr {arr}, i64 24");
            let _ = writeln!(self.body, "  {rcv} = load i32, ptr {rcp}");
            let _ = writeln!(self.body, "  {iterp} = getelementptr inbounds i8, ptr {arr}, i64 28");
            let _ = writeln!(self.body, "  {iterv} = load i32, ptr {iterp}");
            let _ = writeln!(self.body, "  {datav} = load ptr, ptr {arr}");
            let _ = writeln!(self.body, "  br label %{join}");
            let _ = writeln!(self.body, "{inv}:");
            let _ = writeln!(self.body, "  br label %{join}");
            let _ = writeln!(self.body, "{join}:");
            let len_phi = self.reg();
            let data_phi = self.reg();
            let iter_phi = self.reg();
            let rc_phi = self.reg();
            let _ = writeln!(self.body, "  {len_phi} = phi i64 [ 0, %{inv} ], [ {lenv}, %{ok} ]");
            let _ = writeln!(self.body, "  {data_phi} = phi ptr [ null, %{inv} ], [ {datav}, %{ok} ]");
            let _ = writeln!(self.body, "  {iter_phi} = phi i32 [ 1, %{inv} ], [ {iterv}, %{ok} ]");
            let _ = writeln!(self.body, "  {rc_phi} = phi i32 [ 0, %{inv} ], [ {rcv}, %{ok} ]");
            self.hoisted_self_field_views.insert(
                field.clone(),
                crate::llvm_codegen::HoistedFieldArrView {
                    arr_ptr: arr,
                    data: data_phi,
                    len: len_phi,
                    iter: iter_phi,
                    rc: rc_phi,
                    elem_ty,
                },
            );
            added.push(field);
        }
        added
    }

    /// Hoist local (and parameter) array views for loops whose bodies don't
    /// resize/reassign the arrays. Returns names newly added for later restore.
    pub(super) fn hoist_local_arr_views(
        &mut self,
        body: &[Stmt],
        cond: Option<&Expr>,
    ) -> Vec<String> {
        let (cands, mutated_arrs) = self.collect_hoistable_local_arrays(body, cond);
        let mut mut_arrs: Vec<String> = Vec::new();
        for mname in &mutated_arrs {
            let Some(mslot) = self.lookup_slot(mname) else { continue; };
            let marr = self.load_slot(&mslot);
            mut_arrs.push(marr);
        }
        let mut added = Vec::new();
        for (name, elem_ty) in cands {
            if self.hoisted_local_arr_views.contains_key(&name) {
                continue;
            }
            let Some(slot) = self.lookup_slot(&name) else { continue; };
            let arr = self.load_slot(&slot);
            let inv = self.lbl("lv_inv");
            let ok = self.lbl("lv_ok");
            let join = self.lbl("lv_join");
            let arr_null = self.reg();
            let _ = writeln!(self.body, "  {arr_null} = icmp eq ptr {arr}, null");
            let mut bad_v = arr_null;
            for marr in &mut_arrs {
                let eq = self.reg();
                let next_bad = self.reg();
                let _ = writeln!(self.body, "  {eq} = icmp eq ptr {arr}, {marr}");
                let _ = writeln!(self.body, "  {next_bad} = or i1 {bad_v}, {eq}");
                bad_v = next_bad;
            }
            let _ = writeln!(self.body, "  br i1 {bad_v}, label %{inv}, label %{ok}");
            let _ = writeln!(self.body, "{ok}:");
            let lenp = self.reg();
            let lenv = self.reg();
            let iterp = self.reg();
            let iterv = self.reg();
            let rcp = self.reg();
            let rcv = self.reg();
            let datav = self.reg();
            let _ = writeln!(self.body, "  {lenp} = getelementptr inbounds i8, ptr {arr}, i64 8");
            let _ = writeln!(self.body, "  {lenv} = load i64, ptr {lenp}");
            let _ = writeln!(self.body, "  {rcp} = getelementptr inbounds i8, ptr {arr}, i64 24");
            let _ = writeln!(self.body, "  {rcv} = load i32, ptr {rcp}");
            let _ = writeln!(self.body, "  {iterp} = getelementptr inbounds i8, ptr {arr}, i64 28");
            let _ = writeln!(self.body, "  {iterv} = load i32, ptr {iterp}");
            let _ = writeln!(self.body, "  {datav} = load ptr, ptr {arr}");
            let _ = writeln!(self.body, "  br label %{join}");
            let _ = writeln!(self.body, "{inv}:");
            let _ = writeln!(self.body, "  br label %{join}");
            let _ = writeln!(self.body, "{join}:");
            let len_phi = self.reg();
            let data_phi = self.reg();
            let iter_phi = self.reg();
            let rc_phi = self.reg();
            let _ = writeln!(self.body, "  {len_phi} = phi i64 [ 0, %{inv} ], [ {lenv}, %{ok} ]");
            let _ = writeln!(self.body, "  {data_phi} = phi ptr [ null, %{inv} ], [ {datav}, %{ok} ]");
            let _ = writeln!(self.body, "  {iter_phi} = phi i32 [ 1, %{inv} ], [ {iterv}, %{ok} ]");
            let _ = writeln!(self.body, "  {rc_phi} = phi i32 [ 0, %{inv} ], [ {rcv}, %{ok} ]");
            self.hoisted_local_arr_views.insert(
                name.clone(),
                crate::llvm_codegen::HoistedFieldArrView {
                    arr_ptr: arr,
                    data: data_phi,
                    len: len_phi,
                    iter: iter_phi,
                    rc: rc_phi,
                    elem_ty,
                },
            );
            added.push(name);
        }
        added
    }

    pub(super) fn push_len_hoist(&mut self, conds: &[&Expr], body: &[Stmt]) -> bool {
        let cands = self.collect_len_candidates(conds, body);
        if cands.is_empty() {
            return false;
        }
        let mut map = HashMap::new();
        for (key, obj) in cands {
            if let Some(v) = self.emit_hoisted_len(&obj) {
                map.insert(key, v);
            }
        }
        if map.is_empty() {
            return false;
        }
        self.hoisted_len.push(map);
        true
    }

    /// If `e` is `str_expr[index]`, return `(str_expr, index_expr)`.
    pub(super) fn str_index_parts<'a>(&self, e: &'a Expr) -> Option<(&'a Expr, &'a Expr)> {
        if let Expr::Index { object, index, .. } = e {
            if self.infer_lty(object) == LTy::Str {
                return Some((object.as_ref(), index.as_ref()));
            }
        }
        None
    }

    pub(super) fn str_idx_var_off(idx: &Expr, var_name: &str) -> Option<i64> {
        match idx {
            Expr::Ident(n, _) if n == var_name => Some(0),
            Expr::Binary { op: BinOp::Sub, lhs, rhs, .. }
                if matches!(lhs.as_ref(), Expr::Ident(n, _) if n == var_name) =>
            {
                if let Expr::Int(k, _) = rhs.as_ref() {
                    if *k >= 0 && *k <= 64 {
                        return Some(*k);
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub(super) fn push_str_byte_lens(
        &mut self,
        body: &[Stmt],
        cond: Option<&Expr>,
    ) -> Vec<(String, Option<(String, String)>)> {
        if Self::stmts_has_lambda(body, cond) {
            return Vec::new();
        }
        let mut cands = HashSet::new();
        Self::collect_byte_at_str_vars(body, cond, &mut cands);
        let mut list: Vec<String> = cands
            .into_iter()
            .filter(|sn| {
                !self.hoisted_str_byte_lens.contains_key(sn)
                    && self.lookup_slot(sn).is_some_and(|sl| sl.ty == LTy::Str)
                    && !self.grow_str_vars.contains(sn)
                    && !Self::stmts_mutate_var(body, sn)
                    && !Self::stmts_declares_name(body, sn)
                    && !Self::stmts_uses_lines_on(body, cond, sn)
            })
            .collect();
        list.sort();
        let mut saved = Vec::new();
        for sn in list {
            let slot = self.lookup_slot(&sn).unwrap();
            let sp = self.load_slot(&slot);
            let slen = self.reg();
            let _ = writeln!(self.body, "  {slen} = call i64 @cune_str_byte_len(ptr {sp})");
            let prev = self.hoisted_str_byte_lens.insert(sn.clone(), (sp, slen));
            saved.push((sn, prev));
        }
        saved
    }

    pub(super) fn pop_str_byte_lens(&mut self, saved: Vec<(String, Option<(String, String)>)>) {
        for (sn, prev) in saved {
            if let Some(p) = prev {
                self.hoisted_str_byte_lens.insert(sn, p);
            } else {
                self.hoisted_str_byte_lens.remove(&sn);
            }
        }
    }

    fn stmts_has_lambda(stmts: &[Stmt], cond: Option<&Expr>) -> bool {
        fn in_expr(e: &Expr) -> bool {
            match e {
                Expr::Lambda { .. } => true,
                Expr::Binary { lhs, rhs, .. } => in_expr(lhs) || in_expr(rhs),
                Expr::ChainedCmp { first, ops, .. } => {
                    in_expr(first) || ops.iter().any(|(_, ex)| in_expr(ex))
                }
                Expr::Unary { expr: i, .. }
                | Expr::Field { object: i, .. }
                | Expr::Try { expr: i, .. } => in_expr(i),
                Expr::Index { object, index, .. } => in_expr(object) || in_expr(index),
                Expr::Slice { object, start, end, .. } => {
                    in_expr(object)
                        || start.as_deref().is_some_and(in_expr)
                        || end.as_deref().is_some_and(in_expr)
                }
                Expr::New { args, .. } => args.iter().any(|a| in_expr(&a.value)),
                Expr::Call { callee, args, .. } => {
                    in_expr(callee) || args.iter().any(|a| in_expr(&a.value))
                }
                Expr::Array(es, _) | Expr::Set(es, _) => es.iter().any(in_expr),
                Expr::Map(ps, _) => ps.iter().any(|(k, v)| in_expr(k) || in_expr(v)),
                Expr::If { cond, then_body, else_body, .. } => {
                    in_expr(cond) || in_stmts(then_body) || in_stmts(else_body)
                }
                Expr::Or { lhs, rhs, .. } => {
                    in_expr(lhs)
                        || match rhs {
                            OrRhs::Value(d) | OrRhs::Retry(d) | OrRhs::Fail(d) => in_expr(d),
                            OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => in_stmts(b),
                            OrRhs::Return(Some(e)) => in_expr(e),
                            OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => false,
                        }
                }
                Expr::Range { start, end, .. } => in_expr(start) || in_expr(end),
                Expr::Switch { scrutinee, arms, .. } => {
                    in_expr(scrutinee) || arms.iter().any(|a| in_expr(&a.body))
                }
                Expr::InterpStr(parts, _) => parts.iter().any(|p| match p {
                    crate::ast::InterpSegment::Expr { expr: ex, .. } => in_expr(ex),
                    crate::ast::InterpSegment::Text(_) => false,
                }),
                Expr::Int(_, _)
                | Expr::Float(_, _)
                | Expr::Bool(_, _)
                | Expr::Null(_)
                | Expr::Str(_, _)
                | Expr::Ident(_, _)
                | Expr::EnumShorthand(_, _) => false,
            }
        }
        fn in_stmts(stmts: &[Stmt]) -> bool {
            stmts.iter().any(|s| match s {
                Stmt::Let { init, .. }
                | Stmt::Expr(init, _)
                | Stmt::Return(Some(init), _)
                | Stmt::Fail(init, _)
                | Stmt::Defer(init, _) => in_expr(init),
                Stmt::Assign { target, value, .. } => in_expr(target) || in_expr(value),
                Stmt::If { cond, then_body, else_body, .. } => {
                    in_expr(cond)
                        || in_stmts(then_body)
                        || else_body.as_deref().is_some_and(in_stmts)
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    in_expr(expr)
                        || in_stmts(then_body)
                        || else_body.as_deref().is_some_and(in_stmts)
                }
                Stmt::ForWhile { cond, body, .. } => in_expr(cond) || in_stmts(body),
                Stmt::ForIn { iter, body, .. } => in_expr(iter) || in_stmts(body),
                Stmt::Arena(b, _) => in_stmts(b),
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
            })
        }
        cond.is_some_and(in_expr) || in_stmts(stmts)
    }

    fn stmts_uses_lines_on(stmts: &[Stmt], cond: Option<&Expr>, name: &str) -> bool {
        fn in_expr(e: &Expr, name: &str) -> bool {
            match e {
                Expr::Field { object, field, .. } => {
                    (field == "lines" && matches!(object.as_ref(), Expr::Ident(n, _) if n == name))
                        || in_expr(object, name)
                }
                Expr::Binary { lhs, rhs, .. } => in_expr(lhs, name) || in_expr(rhs, name),
                Expr::ChainedCmp { first, ops, .. } => {
                    in_expr(first, name) || ops.iter().any(|(_, ex)| in_expr(ex, name))
                }
                Expr::Unary { expr: i, .. } | Expr::Try { expr: i, .. } => in_expr(i, name),
                Expr::Index { object, index, .. } => in_expr(object, name) || in_expr(index, name),
                Expr::Slice { object, start, end, .. } => {
                    in_expr(object, name)
                        || start.as_deref().is_some_and(|s| in_expr(s, name))
                        || end.as_deref().is_some_and(|e| in_expr(e, name))
                }
                Expr::New { args, .. } => args.iter().any(|a| in_expr(&a.value, name)),
                Expr::Call { callee, args, .. } => {
                    in_expr(callee, name) || args.iter().any(|a| in_expr(&a.value, name))
                }
                Expr::Array(es, _) | Expr::Set(es, _) => es.iter().any(|x| in_expr(x, name)),
                Expr::Map(ps, _) => ps.iter().any(|(k, v)| in_expr(k, name) || in_expr(v, name)),
                Expr::If { cond, then_body, else_body, .. } => {
                    in_expr(cond, name) || in_stmts(then_body, name) || in_stmts(else_body, name)
                }
                Expr::Or { lhs, rhs, .. } => {
                    in_expr(lhs, name)
                        || match rhs {
                            OrRhs::Value(d) | OrRhs::Retry(d) | OrRhs::Fail(d) => in_expr(d, name),
                            OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => in_stmts(b, name),
                            OrRhs::Return(Some(e)) => in_expr(e, name),
                            OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => false,
                        }
                }
                Expr::Range { start, end, .. } => in_expr(start, name) || in_expr(end, name),
                Expr::Switch { scrutinee, arms, .. } => {
                    in_expr(scrutinee, name) || arms.iter().any(|a| in_expr(&a.body, name))
                }
                Expr::InterpStr(parts, _) => parts.iter().any(|p| match p {
                    crate::ast::InterpSegment::Expr { expr: ex, .. } => in_expr(ex, name),
                    crate::ast::InterpSegment::Text(_) => false,
                }),
                Expr::Lambda { body, .. } => in_stmts(body, name),
                Expr::Int(_, _)
                | Expr::Float(_, _)
                | Expr::Bool(_, _)
                | Expr::Null(_)
                | Expr::Str(_, _)
                | Expr::Ident(_, _)
                | Expr::EnumShorthand(_, _) => false,
            }
        }
        fn in_stmts(stmts: &[Stmt], name: &str) -> bool {
            stmts.iter().any(|s| match s {
                Stmt::Let { init, .. }
                | Stmt::Expr(init, _)
                | Stmt::Return(Some(init), _)
                | Stmt::Fail(init, _)
                | Stmt::Defer(init, _) => in_expr(init, name),
                Stmt::Assign { target, value, .. } => in_expr(target, name) || in_expr(value, name),
                Stmt::If { cond, then_body, else_body, .. } => {
                    in_expr(cond, name)
                        || in_stmts(then_body, name)
                        || else_body.as_deref().is_some_and(|eb| in_stmts(eb, name))
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    in_expr(expr, name)
                        || in_stmts(then_body, name)
                        || else_body.as_deref().is_some_and(|eb| in_stmts(eb, name))
                }
                Stmt::ForWhile { cond, body, .. } => in_expr(cond, name) || in_stmts(body, name),
                Stmt::ForIn { iter, body, .. } => in_expr(iter, name) || in_stmts(body, name),
                Stmt::Arena(b, _) => in_stmts(b, name),
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
            })
        }
        cond.is_some_and(|c| in_expr(c, name)) || in_stmts(stmts, name)
    }

    fn collect_byte_at_str_vars(
        stmts: &[Stmt],
        cond: Option<&Expr>,
        out: &mut HashSet<String>,
    ) {
        fn walk_expr(e: &Expr, out: &mut HashSet<String>) {
            match e {
                Expr::Call { callee, args, .. } => {
                    if args.len() == 1
                        && let Expr::Field { object, field, .. } = callee.as_ref()
                        && field == "byteAt"
                        && let Expr::Ident(sn, _) = object.as_ref()
                    {
                        out.insert(sn.clone());
                    }
                    walk_expr(callee, out);
                    for a in args {
                        walk_expr(&a.value, out);
                    }
                }
                Expr::New { args, .. } => {
                    for a in args {
                        walk_expr(&a.value, out);
                    }
                }
                Expr::Binary { lhs, rhs, .. } => {
                    walk_expr(lhs, out);
                    walk_expr(rhs, out);
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    walk_expr(first, out);
                    for (_, ex) in ops {
                        walk_expr(ex, out);
                    }
                }
                Expr::Unary { expr: i, .. }
                | Expr::Field { object: i, .. }
                | Expr::Try { expr: i, .. } => walk_expr(i, out),
                Expr::Index { object, index, .. } => {
                    walk_expr(object, out);
                    walk_expr(index, out);
                }
                Expr::Slice { object, start, end, .. } => {
                    walk_expr(object, out);
                    if let Some(s) = start {
                        walk_expr(s, out);
                    }
                    if let Some(e) = end {
                        walk_expr(e, out);
                    }
                }
                Expr::Array(es, _) | Expr::Set(es, _) => {
                    for x in es {
                        walk_expr(x, out);
                    }
                }
                Expr::Map(ps, _) => {
                    for (k, v) in ps {
                        walk_expr(k, out);
                        walk_expr(v, out);
                    }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    walk_expr(cond, out);
                    walk_stmts(then_body, out);
                    walk_stmts(else_body, out);
                }
                Expr::Or { lhs, rhs, .. } => {
                    walk_expr(lhs, out);
                    match rhs {
                        OrRhs::Value(d) | OrRhs::Retry(d) | OrRhs::Fail(d) => walk_expr(d, out),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => walk_stmts(b, out),
                        OrRhs::Return(Some(e)) => walk_expr(e, out),
                        OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => {}
                    }
                }
                Expr::Range { start, end, .. } => {
                    walk_expr(start, out);
                    walk_expr(end, out);
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    walk_expr(scrutinee, out);
                    for a in arms {
                        walk_expr(&a.body, out);
                    }
                }
                Expr::InterpStr(parts, _) => {
                    for p in parts {
                        if let crate::ast::InterpSegment::Expr { expr: ex, .. } = p {
                            walk_expr(ex, out);
                        }
                    }
                }
                Expr::Lambda { .. }
                | Expr::Int(_, _)
                | Expr::Float(_, _)
                | Expr::Bool(_, _)
                | Expr::Null(_)
                | Expr::Str(_, _)
                | Expr::Ident(_, _)
                | Expr::EnumShorthand(_, _) => {}
            }
        }
        fn walk_stmts(stmts: &[Stmt], out: &mut HashSet<String>) {
            for s in stmts {
                match s {
                    Stmt::Let { init, .. }
                    | Stmt::Expr(init, _)
                    | Stmt::Return(Some(init), _)
                    | Stmt::Fail(init, _)
                    | Stmt::Defer(init, _) => walk_expr(init, out),
                    Stmt::Assign { target, value, .. } => {
                        walk_expr(target, out);
                        walk_expr(value, out);
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        walk_expr(cond, out);
                        walk_stmts(then_body, out);
                        if let Some(eb) = else_body {
                            walk_stmts(eb, out);
                        }
                    }
                    Stmt::IfLet { expr, then_body, else_body, .. } => {
                        walk_expr(expr, out);
                        walk_stmts(then_body, out);
                        if let Some(eb) = else_body {
                            walk_stmts(eb, out);
                        }
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        walk_expr(cond, out);
                        walk_stmts(body, out);
                    }
                    Stmt::ForIn { iter, body, .. } => {
                        walk_expr(iter, out);
                        walk_stmts(body, out);
                    }
                    Stmt::Arena(b, _) => walk_stmts(b, out),
                    Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
                }
            }
        }
        if let Some(c) = cond {
            walk_expr(c, out);
        }
        walk_stmts(stmts, out);
    }

    pub(super) fn collect_indexed_str_vars(&self, stmts: &[Stmt], out: &mut HashSet<String>) {
        fn walk_expr(cg: &LlvmCodegen, e: &Expr, out: &mut HashSet<String>) {
            match e {
                Expr::Binary { op: BinOp::Eq | BinOp::NotEq, lhs, rhs, .. } => {
                    if let Some((Expr::Ident(sn, _), _)) = cg.str_index_parts(lhs) {
                        out.insert(sn.clone());
                    }
                    if let Some((Expr::Ident(sn, _), _)) = cg.str_index_parts(rhs) {
                        out.insert(sn.clone());
                    }
                    walk_expr(cg, lhs, out);
                    walk_expr(cg, rhs, out);
                }
                Expr::Binary { lhs, rhs, .. } => {
                    walk_expr(cg, lhs, out);
                    walk_expr(cg, rhs, out);
                }
                Expr::Unary { expr: i, .. } | Expr::Field { object: i, .. } => {
                    walk_expr(cg, i, out);
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    walk_expr(cg, cond, out);
                    walk_stmts(cg, then_body, out);
                    walk_stmts(cg, else_body, out);
                }
                Expr::Or { lhs, rhs, .. } => {
                    walk_expr(cg, lhs, out);
                    match rhs {
                        OrRhs::Value(d) | OrRhs::Retry(d) => walk_expr(cg, d, out),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => walk_stmts(cg, b, out),
                        OrRhs::Return(Some(e)) | OrRhs::Fail(e) => walk_expr(cg, e, out),
                        _ => {}
                    }
                }
                Expr::Call { callee, args, .. } => {
                    walk_expr(cg, callee, out);
                    for a in args {
                        walk_expr(cg, &a.value, out);
                    }
                }
                _ => {}
            }
        }
        fn walk_stmts(cg: &LlvmCodegen, stmts: &[Stmt], out: &mut HashSet<String>) {
            for s in stmts {
                match s {
                    Stmt::Let { init, .. } | Stmt::Expr(init, _) | Stmt::Return(Some(init), _) => {
                        walk_expr(cg, init, out);
                    }
                    Stmt::Assign { target, value, .. } => {
                        walk_expr(cg, target, out);
                        walk_expr(cg, value, out);
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        walk_expr(cg, cond, out);
                        walk_stmts(cg, then_body, out);
                        if let Some(eb) = else_body {
                            walk_stmts(cg, eb, out);
                        }
                    }
                    Stmt::IfLet { expr, then_body, else_body, .. } => {
                        walk_expr(cg, expr, out);
                        walk_stmts(cg, then_body, out);
                        if let Some(eb) = else_body {
                            walk_stmts(cg, eb, out);
                        }
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        walk_expr(cg, cond, out);
                        walk_stmts(cg, body, out);
                    }
                    Stmt::ForIn { body, .. } | Stmt::Arena(body, _) => {
                        walk_stmts(cg, body, out);
                    }
                    _ => {}
                }
            }
        }
        walk_stmts(self, stmts, out);
    }

    pub(super) fn collect_ascii_str_eqs(
        &self,
        stmts: &[Stmt],
        var_name: &str,
        strs: &mut HashMap<String, (i64, i64)>,
        chars: &mut HashSet<String>,
    ) {
        fn rec_str(
            cg: &LlvmCodegen,
            e: &Expr,
            var_name: &str,
            strs: &mut HashMap<String, (i64, i64)>,
            chars: &mut HashSet<String>,
        ) {
            let note_str = |s: &str, off: i64, strs: &mut HashMap<String, (i64, i64)>| {
                strs.entry(s.to_string())
                    .and_modify(|(mn, mx)| {
                        if off < *mn { *mn = off; }
                        if off > *mx { *mx = off; }
                    })
                    .or_insert((off, off));
            };
            let match_str_idx = |ex: &Expr| -> Option<(String, i64)> {
                let (obj, idx) = cg.str_index_parts(ex)?;
                let Expr::Ident(sn, _) = obj else { return None };
                let off = LlvmCodegen::str_idx_var_off(idx, var_name)?;
                Some((sn.clone(), off))
            };
            let is_ascii_lit = |ex: &Expr| -> bool {
                if let Expr::Str(s, _) = ex {
                    let b = s.as_bytes();
                    return b.len() == 1 && b[0] > 0 && b[0] < 128;
                }
                false
            };
            match e {
                Expr::Binary { op: BinOp::Eq | BinOp::NotEq, lhs, rhs, .. } => {
                    if let Some((sn, off)) = match_str_idx(lhs) {
                        if is_ascii_lit(rhs) {
                            note_str(&sn, off, strs);
                        } else if let Some((sn2, off2)) = match_str_idx(rhs) {
                            note_str(&sn, off, strs);
                            note_str(&sn2, off2, strs);
                        } else if let Expr::Ident(cn, _) = rhs.as_ref() {
                            note_str(&sn, off, strs);
                            chars.insert(cn.clone());
                        }
                    } else if let Some((sn2, off2)) = match_str_idx(rhs) {
                        if is_ascii_lit(lhs) {
                            note_str(&sn2, off2, strs);
                        } else if let Expr::Ident(cn, _) = lhs.as_ref() {
                            note_str(&sn2, off2, strs);
                            chars.insert(cn.clone());
                        }
                    }
                    rec_str(cg, lhs, var_name, strs, chars);
                    rec_str(cg, rhs, var_name, strs, chars);
                }
                Expr::Binary { lhs, rhs, .. } => {
                    rec_str(cg, lhs, var_name, strs, chars);
                    rec_str(cg, rhs, var_name, strs, chars);
                }
                Expr::Unary { expr: i, .. } | Expr::Try { expr: i, .. } => {
                    rec_str(cg, i, var_name, strs, chars);
                }
                Expr::Index { object, index, .. } => {
                    rec_str(cg, object, var_name, strs, chars);
                    rec_str(cg, index, var_name, strs, chars);
                }
                Expr::Call { callee, args, .. } => {
                    rec_str(cg, callee, var_name, strs, chars);
                    for a in args {
                        rec_str(cg, &a.value, var_name, strs, chars);
                    }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    rec_str(cg, cond, var_name, strs, chars);
                    cg.collect_ascii_str_eqs(then_body, var_name, strs, chars);
                    cg.collect_ascii_str_eqs(else_body, var_name, strs, chars);
                }
                Expr::Or { lhs, rhs, .. } => {
                    rec_str(cg, lhs, var_name, strs, chars);
                    match rhs {
                        OrRhs::Value(d) | OrRhs::Retry(d) => rec_str(cg, d, var_name, strs, chars),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            cg.collect_ascii_str_eqs(b, var_name, strs, chars);
                        }
                        OrRhs::Return(Some(e)) | OrRhs::Fail(e) => rec_str(cg, e, var_name, strs, chars),
                        OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => {}
                    }
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    rec_str(cg, first, var_name, strs, chars);
                    for (_, e) in ops {
                        rec_str(cg, e, var_name, strs, chars);
                    }
                }
                _ => {}
            }
        }
        for s in stmts {
            match s {
                Stmt::Let { init, .. } | Stmt::Expr(init, _) | Stmt::Return(Some(init), _) => {
                    rec_str(self, init, var_name, strs, chars);
                }
                Stmt::Assign { target, value, .. } => {
                    rec_str(self, target, var_name, strs, chars);
                    rec_str(self, value, var_name, strs, chars);
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    rec_str(self, cond, var_name, strs, chars);
                    self.collect_ascii_str_eqs(then_body, var_name, strs, chars);
                    if let Some(eb) = else_body {
                        self.collect_ascii_str_eqs(eb, var_name, strs, chars);
                    }
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    rec_str(self, expr, var_name, strs, chars);
                    self.collect_ascii_str_eqs(then_body, var_name, strs, chars);
                    if let Some(eb) = else_body {
                        self.collect_ascii_str_eqs(eb, var_name, strs, chars);
                    }
                }
                Stmt::ForWhile { cond, body, .. } => {
                    rec_str(self, cond, var_name, strs, chars);
                    self.collect_ascii_str_eqs(body, var_name, strs, chars);
                }
                Stmt::ForIn { body, .. } | Stmt::Arena(body, _) => {
                    self.collect_ascii_str_eqs(body, var_name, strs, chars);
                }
                _ => {}
            }
        }
    }

    pub(super) fn try_emit_hoisted_ascii_byte(&mut self, e: &Expr) -> Option<String> {
        let (obj, idx) = self.str_index_parts(e)?;
        let Expr::Ident(sn, _) = obj else { return None };
        let (sp, idx_var, min_off, max_off) = self.hoisted_ascii_strs.get(sn)?.clone();
        let off = Self::str_idx_var_off(idx, &idx_var)?;
        if off < min_off || off > max_off {
            return None;
        }
        let islot = self.lookup_slot(&idx_var)?;
        let iv = self.load_slot(&islot);
        let eff = if off == 0 {
            iv
        } else {
            let r = self.reg();
            let _ = writeln!(self.body, "  {r} = sub i64 {iv}, {off}");
            r
        };
        let gp = self.reg();
        let bv = self.reg();
        let _ = writeln!(self.body, "  {gp} = getelementptr inbounds i8, ptr {sp}, i64 {eff}");
        let _ = writeln!(self.body, "  {bv} = load i8, ptr {gp}");
        Some(bv)
    }

    /// Compare a `str` value against a 1-byte ASCII string literal inline,
    /// matching C `strcmp` ordering (unsigned bytes, NUL-terminated).
    pub(super) fn emit_str_lit_cmp(&mut self, op: BinOp, ptr: &str, lit: u8) -> String {
        let isnull = self.reg();
        let s = self.reg();
        let c0 = self.reg();
        let p1 = self.reg();
        let c1 = self.reg();
        let _ = writeln!(self.body, "  {isnull} = icmp eq ptr {ptr}, null");
        let _ = writeln!(self.body, "  {s} = select i1 {isnull}, ptr @.cune_empty2, ptr {ptr}");
        let _ = writeln!(self.body, "  {c0} = load i8, ptr {s}");
        let _ = writeln!(self.body, "  {p1} = getelementptr inbounds i8, ptr {s}, i64 1");
        let _ = writeln!(self.body, "  {c1} = load i8, ptr {p1}");
        match op {
            BinOp::Eq => {
                let a = self.reg();
                let b = self.reg();
                let r = self.reg();
                let _ = writeln!(self.body, "  {a} = icmp eq i8 {c0}, {lit}");
                let _ = writeln!(self.body, "  {b} = icmp eq i8 {c1}, 0");
                let _ = writeln!(self.body, "  {r} = and i1 {a}, {b}");
                r
            }
            BinOp::NotEq => {
                let a = self.reg();
                let b = self.reg();
                let eq = self.reg();
                let r = self.reg();
                let _ = writeln!(self.body, "  {a} = icmp eq i8 {c0}, {lit}");
                let _ = writeln!(self.body, "  {b} = icmp eq i8 {c1}, 0");
                let _ = writeln!(self.body, "  {eq} = and i1 {a}, {b}");
                let _ = writeln!(self.body, "  {r} = xor i1 {eq}, true");
                r
            }
            BinOp::Lt => {
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = icmp ult i8 {c0}, {lit}");
                r
            }
            BinOp::GtEq => {
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = icmp uge i8 {c0}, {lit}");
                r
            }
            BinOp::Gt => {
                let a = self.reg();
                let b = self.reg();
                let d = self.reg();
                let e = self.reg();
                let r = self.reg();
                let _ = writeln!(self.body, "  {a} = icmp ugt i8 {c0}, {lit}");
                let _ = writeln!(self.body, "  {b} = icmp eq i8 {c0}, {lit}");
                let _ = writeln!(self.body, "  {d} = icmp ne i8 {c1}, 0");
                let _ = writeln!(self.body, "  {e} = and i1 {b}, {d}");
                let _ = writeln!(self.body, "  {r} = or i1 {a}, {e}");
                r
            }
            BinOp::LtEq => {
                let a = self.reg();
                let b = self.reg();
                let d = self.reg();
                let e = self.reg();
                let r = self.reg();
                let _ = writeln!(self.body, "  {a} = icmp ult i8 {c0}, {lit}");
                let _ = writeln!(self.body, "  {b} = icmp eq i8 {c0}, {lit}");
                let _ = writeln!(self.body, "  {d} = icmp eq i8 {c1}, 0");
                let _ = writeln!(self.body, "  {e} = and i1 {b}, {d}");
                let _ = writeln!(self.body, "  {r} = or i1 {a}, {e}");
                r
            }
            _ => "false".into(),
        }
    }

    pub(super) fn emit_bin_val(&mut self, op: BinOp, ty: &LTy, lv: &str, rv: &str) -> String {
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
            BinOp::Lt if matches!(ty, LTy::Str | LTy::Path) => {
                let cmp = self.reg();
                let _ = writeln!(self.body, "  {cmp} = call i64 @cune_str_cmp(ptr {lv}, ptr {rv})");
                let _ = writeln!(self.body, "  {r} = icmp slt i64 {cmp}, 0");
            }
            BinOp::LtEq if matches!(ty, LTy::Str | LTy::Path) => {
                let cmp = self.reg();
                let _ = writeln!(self.body, "  {cmp} = call i64 @cune_str_cmp(ptr {lv}, ptr {rv})");
                let _ = writeln!(self.body, "  {r} = icmp sle i64 {cmp}, 0");
            }
            BinOp::Gt if matches!(ty, LTy::Str | LTy::Path) => {
                let cmp = self.reg();
                let _ = writeln!(self.body, "  {cmp} = call i64 @cune_str_cmp(ptr {lv}, ptr {rv})");
                let _ = writeln!(self.body, "  {r} = icmp sgt i64 {cmp}, 0");
            }
            BinOp::GtEq if matches!(ty, LTy::Str | LTy::Path) => {
                let cmp = self.reg();
                let _ = writeln!(self.body, "  {cmp} = call i64 @cune_str_cmp(ptr {lv}, ptr {rv})");
                let _ = writeln!(self.body, "  {r} = icmp sge i64 {cmp}, 0");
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
            BinOp::BitAnd => {
                let _ = writeln!(self.body, "  {r} = and i64 {lv}, {rv}");
            }
            BinOp::BitOr => {
                let _ = writeln!(self.body, "  {r} = or i64 {lv}, {rv}");
            }
            BinOp::BitXor => {
                let _ = writeln!(self.body, "  {r} = xor i64 {lv}, {rv}");
            }
            BinOp::Shl => {
                let _ = writeln!(self.body, "  {r} = shl i64 {lv}, {rv}");
            }
            BinOp::Shr => {
                let _ = writeln!(self.body, "  {r} = ashr i64 {lv}, {rv}");
            }
            BinOp::UShr => {
                let _ = writeln!(self.body, "  {r} = lshr i64 {lv}, {rv}");
            }
            BinOp::In => {
                let _ = writeln!(self.body, "  {r} = icmp ne i1 0, 0");
            }
        }
        r
    }

    fn push_in_bounds_for_var(
        &mut self,
        var: &str,
        arrs: &[String],
    ) -> (Option<HashSet<String>>, Option<HashSet<String>>) {
        let mut ib_set = self.in_bounds_vars.get(var).cloned().unwrap_or_default();
        let mut fw_set = self.flat_write_safe.get(var).cloned().unwrap_or_default();
        for an in arrs {
            ib_set.insert(an.clone());
            fw_set.insert(an.clone());
        }
        (
            self.in_bounds_vars.insert(var.to_string(), ib_set),
            self.flat_write_safe.insert(var.to_string(), fw_set),
        )
    }

    fn pop_in_bounds_for_var(
        &mut self,
        var: &str,
        saved: (Option<HashSet<String>>, Option<HashSet<String>>),
    ) {
        if let Some(p) = saved.0 {
            self.in_bounds_vars.insert(var.to_string(), p);
        } else {
            self.in_bounds_vars.remove(var);
        }
        if let Some(p) = saved.1 {
            self.flat_write_safe.insert(var.to_string(), p);
        } else {
            self.flat_write_safe.remove(var);
        }
    }

    fn emit_bounded_cursor_body(
        &mut self,
        body: &[Stmt],
        info: &crate::llvm_codegen::analysis::BoundedCursorLoopInfo,
    ) {
        let mut proven_lt: HashSet<String> = HashSet::new();
        let mut nonneg: HashSet<String> = HashSet::new();
        let mut saved_vars: Vec<(String, (Option<HashSet<String>>, Option<HashSet<String>>))> =
            Vec::new();
        proven_lt.insert(info.init_cursor.clone());
        nonneg.insert(info.init_cursor.clone());
        let saved_cursor = self.push_in_bounds_for_var(&info.init_cursor, &info.arrs);
        saved_vars.push((info.init_cursor.clone(), saved_cursor));

        for s in body {
            if self.terminated {
                break;
            }
            match s {
                Stmt::Let { name, init, .. } => {
                    let is_copy_lt = matches!(init, Expr::Ident(src, _) if proven_lt.contains(src));
                    let is_nonneg = !is_copy_lt
                        && Self::match_nonneg_affine(init, &proven_lt).is_some();
                    self.emit_stmt(s);
                    if is_copy_lt {
                        proven_lt.insert(name.clone());
                        nonneg.insert(name.clone());
                        let prev = self.push_in_bounds_for_var(name, &info.arrs);
                        saved_vars.push((name.clone(), prev));
                    } else if is_nonneg {
                        nonneg.insert(name.clone());
                    }
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    if else_body.is_none()
                        && then_body.len() == 1
                        && matches!(then_body[0], Stmt::Break(_) | Stmt::Return(None, _))
                    {
                        self.emit_stmt(s);
                        if let Some(x) = Self::match_ge_bound(cond, &info.bound_var) {
                            if nonneg.contains(&x)
                                && !proven_lt.contains(&x)
                                && !Self::stmts_mutate_var(body, &x)
                            {
                                proven_lt.insert(x.clone());
                                let prev = self.push_in_bounds_for_var(&x, &info.arrs);
                                saved_vars.push((x, prev));
                            }
                        }
                        continue;
                    }
                    if let Expr::Binary { op: BinOp::And, lhs, rhs, .. } = cond
                        && let Some(z) = Self::match_lt_bound(lhs, &info.bound_var)
                        && nonneg.contains(&z)
                        && !proven_lt.contains(&z)
                        && !Self::stmts_mutate_var(body, &z)
                    {
                        let c1 = self.emit_expr(lhs, Some(&LTy::Bool));
                        let rhs_l = self.lbl("bc_and");
                        let tl = self.lbl("if_then");
                        let el = self.lbl("if_else");
                        let end = self.lbl("if_end");
                        let target_else = if else_body.is_some() { el.clone() } else { end.clone() };
                        let _ = writeln!(self.body, "  br i1 {c1}, label %{rhs_l}, label %{target_else}");
                        let _ = writeln!(self.body, "{rhs_l}:");
                        self.terminated = false;
                        let saved_z = self.push_in_bounds_for_var(&z, &info.arrs);
                        let c2 = self.emit_expr(rhs, Some(&LTy::Bool));
                        let _ = writeln!(self.body, "  br i1 {c2}, label %{tl}, label %{target_else}");
                        let _ = writeln!(self.body, "{tl}:");
                        self.terminated = false;
                        self.push_env();
                        self.emit_stmts(then_body);
                        if !self.terminated {
                            self.emit_top_scope_releases();
                            let _ = writeln!(self.body, "  br label %{end}");
                        }
                        let then_term = self.terminated;
                        self.pop_env();
                        self.pop_in_bounds_for_var(&z, saved_z);

                        let mut else_term = false;
                        if let Some(eb) = else_body {
                            let _ = writeln!(self.body, "{el}:");
                            self.terminated = false;
                            self.push_env();
                            self.emit_stmts(eb);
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
                        continue;
                    }
                    if let Some(z) = Self::match_lt_bound(cond, &info.bound_var)
                        && nonneg.contains(&z)
                        && !proven_lt.contains(&z)
                        && !Self::stmts_mutate_var(body, &z)
                    {
                        let cv = self.emit_expr(cond, Some(&LTy::Bool));
                        let tl = self.lbl("if_then");
                        let el = self.lbl("if_else");
                        let end = self.lbl("if_end");
                        let target_else = if else_body.is_some() { el.clone() } else { end.clone() };
                        let _ = writeln!(self.body, "  br i1 {cv}, label %{tl}, label %{target_else}");
                        let _ = writeln!(self.body, "{tl}:");
                        self.terminated = false;
                        let saved_z = self.push_in_bounds_for_var(&z, &info.arrs);
                        self.push_env();
                        self.emit_stmts(then_body);
                        if !self.terminated {
                            self.emit_top_scope_releases();
                            let _ = writeln!(self.body, "  br label %{end}");
                        }
                        let then_term = self.terminated;
                        self.pop_env();
                        self.pop_in_bounds_for_var(&z, saved_z);

                        let mut else_term = false;
                        if let Some(eb) = else_body {
                            let _ = writeln!(self.body, "{el}:");
                            self.terminated = false;
                            self.push_env();
                            self.emit_stmts(eb);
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
                        continue;
                    }
                    self.emit_stmt(s);
                }
                _ => self.emit_stmt(s),
            }
        }

        for (v, saved) in saved_vars.into_iter().rev() {
            self.pop_in_bounds_for_var(&v, saved);
        }
    }

}
