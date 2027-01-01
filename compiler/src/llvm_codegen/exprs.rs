use super::*;

impl LlvmCodegen {
    pub(super) fn emit_expr(&mut self, expr: &Expr, hint: Option<&LTy>) -> String {
        if let Some(h @ LTy::Opt(_)) = hint {
            if !matches!(expr, Expr::Or { .. } | Expr::Switch { .. } | Expr::If { .. }) {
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
            Expr::Lambda { params, ret, ret_fallible, body, is_expr, .. } => {
                self.emit_closure_expr(params, ret.as_ref(), *ret_fallible, body, *is_expr)
            }
            Expr::InterpStr(segs, _) => {
                // Fast paths for tiny interpolations (no StrBuf/TLS round-trip).
                let parts: Vec<&InterpSegment> = segs
                    .iter()
                    .filter(|sg| !matches!(sg, InterpSegment::Text(t) if t.is_empty()))
                    .collect();
                if parts.len() == 1 {
                    match parts[0] {
                        InterpSegment::Expr { expr: e, debug: false } => {
                            let ty = self.infer_raw_lty(e);
                            if ty == LTy::Int {
                                let ev = self.emit_expr(e, None);
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call ptr @cune_str_from_int(i64 {ev})");
                                return r;
                            }
                            if ty == LTy::Str {
                                return self.emit_expr(e, None);
                            }
                        }
                        InterpSegment::Text(t) => return self.emit_str_ptr(t),
                        _ => {}
                    }
                } else if parts.len() == 2 {
                    match (parts[0], parts[1]) {
                        (InterpSegment::Text(t), InterpSegment::Expr { expr: e, debug: false }) => {
                            let ty = self.infer_raw_lty(e);
                            if ty == LTy::Int || ty == LTy::Str {
                                let ev = self.emit_expr(e, None);
                                let tp = self.emit_str_ptr(t);
                                let r = self.reg();
                                if ty == LTy::Int {
                                    let _ = writeln!(self.body, "  {r} = call ptr @cune_str_cat_int(ptr {tp}, i64 {ev})");
                                } else {
                                    let _ = writeln!(self.body, "  {r} = call ptr @cune_str_cat(ptr {tp}, ptr {ev})");
                                }
                                return r;
                            }
                        }
                        (InterpSegment::Expr { expr: e, debug: false }, InterpSegment::Text(t)) => {
                            let ty = self.infer_raw_lty(e);
                            if ty == LTy::Int || ty == LTy::Str {
                                let ev = self.emit_expr(e, None);
                                let tp = self.emit_str_ptr(t);
                                let r = self.reg();
                                if ty == LTy::Int {
                                    let _ = writeln!(self.body, "  {r} = call ptr @cune_str_int_cat(i64 {ev}, ptr {tp})");
                                } else {
                                    let _ = writeln!(self.body, "  {r} = call ptr @cune_str_cat(ptr {ev}, ptr {tp})");
                                }
                                return r;
                            }
                        }
                        _ => {}
                    }
                }
                let mut est_cap: usize = 0;
                for seg in segs {
                    match seg {
                        InterpSegment::Text(t) => est_cap += t.len(),
                        InterpSegment::Expr { .. } => est_cap += 16,
                    }
                }
                let buf = self.reg();
                let _ = writeln!(self.body, "  {buf} = call ptr @cune_str_buf_new(i64 {})", est_cap.max(32));
                for seg in segs {
                    match seg {
                        InterpSegment::Text(t) => {
                            if !t.is_empty() {
                                let gp = self.emit_str_ptr(t);
                                let n = t.len();
                                // Inline the StrBuf fast path for literal text. `StrBuf` is
                                // `#[repr(C)]`: ptr@0, cap@8, len@16, using_overflow@48.
                                let ovp = self.reg();
                                let ov = self.reg();
                                let notov = self.reg();
                                let lenp = self.reg();
                                let lenv = self.reg();
                                let newlen = self.reg();
                                let capp = self.reg();
                                let capv = self.reg();
                                let fit = self.reg();
                                let ok = self.reg();
                                let fast = self.lbl("sbpush_fast");
                                let slow = self.lbl("sbpush_slow");
                                let done = self.lbl("sbpush_done");
                                let _ = writeln!(self.body, "  {ovp} = getelementptr inbounds i8, ptr {buf}, i64 48");
                                let _ = writeln!(self.body, "  {ov} = load i8, ptr {ovp}");
                                let _ = writeln!(self.body, "  {notov} = icmp eq i8 {ov}, 0");
                                let _ = writeln!(self.body, "  {lenp} = getelementptr inbounds i8, ptr {buf}, i64 16");
                                let _ = writeln!(self.body, "  {lenv} = load i64, ptr {lenp}");
                                let _ = writeln!(self.body, "  {newlen} = add i64 {lenv}, {n}");
                                let _ = writeln!(self.body, "  {capp} = getelementptr inbounds i8, ptr {buf}, i64 8");
                                let _ = writeln!(self.body, "  {capv} = load i64, ptr {capp}");
                                let _ = writeln!(self.body, "  {fit} = icmp ult i64 {newlen}, {capv}");
                                let _ = writeln!(self.body, "  {ok} = and i1 {notov}, {fit}");
                                let _ = writeln!(self.body, "  br i1 {ok}, label %{fast}, label %{slow}");
                                let _ = writeln!(self.body, "{fast}:");
                                let data = self.reg();
                                let dst = self.reg();
                                let _ = writeln!(self.body, "  {data} = load ptr, ptr {buf}");
                                let _ = writeln!(self.body, "  {dst} = getelementptr inbounds i8, ptr {data}, i64 {lenv}");
                                let _ = writeln!(self.body, "  call void @llvm.memcpy.p0.p0.i64(ptr align 1 {dst}, ptr align 1 {gp}, i64 {n}, i1 false)");
                                let _ = writeln!(self.body, "  store i64 {newlen}, ptr {lenp}");
                                let _ = writeln!(self.body, "  br label %{done}");
                                let _ = writeln!(self.body, "{slow}:");
                                let _ = writeln!(self.body, "  call void @cune_str_buf_push_bytes(ptr {buf}, ptr {gp}, i64 {n})");
                                let _ = writeln!(self.body, "  br label %{done}");
                                let _ = writeln!(self.body, "{done}:");
                            }
                        }
                        InterpSegment::Expr { expr: e, debug } => {
                            let ty = self.infer_raw_lty(e);
                            let ev = self.emit_expr(e, None);
                            if *debug {
                                let label = self.expr_label(e);
                                let label_text = format!("{label}=");
                                let lp = self.emit_str_ptr(&label_text);
                                let _ = writeln!(self.body, "  call void @cune_str_buf_push_bytes(ptr {buf}, ptr {lp}, i64 {})", label_text.len());
                            }
                            if !*debug && ty == LTy::Int {
                                let _ = writeln!(self.body, "  call void @cune_str_buf_push_i64(ptr {buf}, i64 {ev})");
                            } else if !*debug && ty == LTy::Float {
                                let _ = writeln!(self.body, "  call void @cune_str_buf_push_f64(ptr {buf}, double {ev})");
                            } else if !*debug && ty == LTy::Bool {
                                let _ = writeln!(self.body, "  call void @cune_str_buf_push_bool(ptr {buf}, i1 {ev})");
                            } else if !*debug && ty == LTy::Str {
                                let _ = writeln!(self.body, "  call void @cune_str_buf_push_cstr(ptr {buf}, ptr {ev})");
                            } else {
                                let mut tmp_buf = String::new();
                                let fmted = self.fmt_value_into(&mut tmp_buf, &ev, &ty, *debug);
                                self.body.push_str(&tmp_buf);
                                let _ = writeln!(self.body, "  call void @cune_str_buf_push_cstr(ptr {buf}, ptr {fmted})");
                            }
                        }
                    }
                }
                let res = self.reg();
                let _ = writeln!(self.body, "  {res} = call ptr @cune_str_buf_finish(ptr {buf})");
                res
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
                    } else if let Some(cval) = self.consts.get(name).cloned() {
                        self.emit_expr(&cval, hint)
                    } else {
                        "0".into()
                    }
                } else if let Some(cval) = self.consts.get(name).cloned() {
                    self.emit_expr(&cval, hint)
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
                } else if matches!(&elem_ty, LTy::Array(_)) {
                    let _ = writeln!(self.body, "  {arr} = call ptr @cune_arr_new_arr()");
                } else {
                    let _ = writeln!(self.body, "  {arr} = call ptr @cune_arr_new(i64 {})", elem_ty.size_bytes());
                }
                for e in elems {
                    let mut ev = self.emit_expr(e, Some(&elem_ty));
                    if matches!(&elem_ty, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(e) {
                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {ev})");
                    } else if matches!(&elem_ty, LTy::Array(_))
                        && matches!(e, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. })
                    {
                        let c = self.reg();
                        let _ = writeln!(self.body, "  {c} = call ptr @cune_arr_clone(ptr {ev})");
                        ev = c;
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
                let mc = Self::map_new_call(&key_ty, &val_ty);
                let _ = writeln!(self.body, "  {m} = {mc}");
                for (k, v) in entries {
                    let kv = self.emit_expr(k, Some(&key_ty));
                    let vv = self.emit_expr(v, Some(&val_ty));
                    if matches!(&val_ty, LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(v) {
                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {vv})");
                    }
                    let tmp = self.reg();
                    let _ = writeln!(self.body, "  {tmp} = alloca {}", val_ty.ir_ty());
                    let _ = writeln!(self.body, "  store {} {vv}, ptr {tmp}", val_ty.ir_ty());
                    let _ = writeln!(self.body, "  call void @{pfx}_set_raw(ptr {m}, {k_ir} {kv}, ptr {tmp})");
                }
                m
            }
            Expr::Index { object, index, .. } => {
                let obj_ty = self.infer_lty(object);
                let self_field_view = if let Expr::Field { object: fo, field, .. } = object.as_ref() {
                    if matches!(fo.as_ref(), Expr::Ident(n, _) if n == "self") {
                        self.hoisted_self_field_views.get(field).cloned()
                    } else {
                        None
                    }
                } else {
                    None
                };
                let local_view = if let Expr::Ident(an, _) = object.as_ref() {
                    self.hoisted_local_arr_views.get(an).cloned()
                } else {
                    None
                };
                let arr_p = if let Some(vw) = &self_field_view {
                    vw.arr_ptr.clone()
                } else if let Some(vw) = &local_view {
                    vw.arr_ptr.clone()
                } else {
                    self.emit_expr(object, None)
                };
                let idx_v = self.emit_expr(index, Some(&LTy::Int));
                let arr_elem = match &obj_ty {
                    LTy::Array(e) => Some((false, e.clone())),
                    LTy::Bytes => Some((true, Box::new(LTy::Int))),
                    _ => None,
                };
                if let Some((is_bytes, elem_ty)) = arr_elem {
                    if let Some(vw) = self_field_view.as_ref() {
                        let tb_data = self.tbaa_arr_md(0);
                        let tb_elem = self.tbaa_arr_md(5);
                        let in_b = self.reg();
                        let fast_l = self.lbl("fvget_fast");
                        let slow_l = self.lbl("fvget_slow");
                        let done_l = self.lbl("fvget_done");
                        let _ = writeln!(self.body, "  {in_b} = icmp ult i64 {idx_v}, {}", vw.len);
                        let lp = self.likely_prof_meta();
                        let _ = writeln!(self.body, "  br i1 {in_b}, label %{fast_l}, label %{slow_l}{lp}");
                        let _ = writeln!(self.body, "{fast_l}:");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{slow_l}:");
                        let slow_idx = self.reg();
                        let slow_data = self.reg();
                        let _ = writeln!(self.body, "  {slow_idx} = call i64 @cune_arr_check_index(ptr {arr_p}, i64 {idx_v})");
                        let _ = writeln!(self.body, "  {slow_data} = load ptr, ptr {arr_p}{tb_data}");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{done_l}:");
                        let real = self.reg();
                        let real_data = self.reg();
                        let ep = self.reg();
                        let _ = writeln!(self.body, "  {real} = phi i64 [ {idx_v}, %{fast_l} ], [ {slow_idx}, %{slow_l} ]");
                        let _ = writeln!(self.body, "  {real_data} = phi ptr [ {}, %{fast_l} ], [ {slow_data}, %{slow_l} ]", vw.data);
                        if is_bytes {
                            let bv = self.reg();
                            let ev = self.reg();
                            let _ = writeln!(self.body, "  {ep} = getelementptr inbounds i8, ptr {real_data}, i64 {real}");
                            let _ = writeln!(self.body, "  {bv} = load i8, ptr {ep}{tb_elem}");
                            let _ = writeln!(self.body, "  {ev} = zext i8 {bv} to i64");
                            ev
                        } else {
                            let ev = self.reg();
                            let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {real_data}, i64 {real}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}{tb_elem}", elem_ty.ir_ty());
                            ev
                        }
                    } else {
                    let is_proven_in_bounds = match (object.as_ref(), index.as_ref()) {
                        (Expr::Ident(an, _), Expr::Ident(iv, _)) => self
                            .in_bounds_vars
                            .get(iv)
                            .map(|s| s.contains(an.as_str()))
                            .unwrap_or(false),
                        (
                            Expr::Ident(an, _),
                            Expr::Binary { op: BinOp::Add, lhs: _, rhs: _, .. },
                        ) => self.index_affine_proven(an, index),
                        (
                            Expr::Ident(an, _),
                            Expr::Binary { op: BinOp::Sub, lhs, rhs, .. },
                        ) => {
                            if let (Expr::Ident(iv, _), Expr::Int(k, _)) =
                                (lhs.as_ref(), rhs.as_ref())
                            {
                                *k >= 0
                                    && self
                                        .in_bounds_offset_vars
                                        .get(iv)
                                        .map(|s| s.contains(an.as_str()))
                                        .unwrap_or(false)
                                    && self
                                        .in_bounds_vars
                                        .get(iv)
                                        .map(|s| s.contains(an.as_str()))
                                        .unwrap_or(false)
                            } else if let (Expr::Ident(iv, _), Expr::Ident(ov, _)) =
                                (lhs.as_ref(), rhs.as_ref())
                            {
                                self.in_bounds_sub_vars
                                    .contains(&(an.clone(), iv.clone(), ov.clone()))
                            } else {
                                false
                            }
                        }
                        _ => false,
                    };
                    if is_proven_in_bounds {
                        let tb_data = self.tbaa_arr_md(0);
                        let tb_elem = self.tbaa_arr_md(5);
                        let ep = self.reg();
                        let ev = self.reg();
                        let data = if let Expr::Ident(an, _) = object.as_ref()
                            && let Some(vw) = local_view.as_ref()
                        {
                            let _ = an;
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
                        let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {idx_v}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                        if is_bytes {
                            let bv = self.reg();
                            let _ = writeln!(self.body, "  {bv} = load i8, ptr {ep}{alias_md}{tb_elem}");
                            let _ = writeln!(self.body, "  {ev} = zext i8 {bv} to i64");
                        } else {
                            let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}{alias_md}{tb_elem}", elem_ty.ir_ty());
                        }
                        ev
                    } else if let Some(vw) = local_view.as_ref() {
                        let tb_data = self.tbaa_arr_md(0);
                        let tb_elem = self.tbaa_arr_md(5);
                        let in_b = self.reg();
                        let fast_l = self.lbl("lvget_fast");
                        let slow_l = self.lbl("lvget_slow");
                        let done_l = self.lbl("lvget_done");
                        let _ = writeln!(self.body, "  {in_b} = icmp ult i64 {idx_v}, {}", vw.len);
                        let lp = self.likely_prof_meta();
                        let _ = writeln!(self.body, "  br i1 {in_b}, label %{fast_l}, label %{slow_l}{lp}");
                        let _ = writeln!(self.body, "{fast_l}:");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{slow_l}:");
                        let slow_idx = self.reg();
                        let slow_data = self.reg();
                        let _ = writeln!(self.body, "  {slow_idx} = call i64 @cune_arr_check_index(ptr {arr_p}, i64 {idx_v})");
                        let _ = writeln!(self.body, "  {slow_data} = load ptr, ptr {arr_p}{tb_data}");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{done_l}:");
                        let real = self.reg();
                        let real_data = self.reg();
                        let ep = self.reg();
                        let ev = self.reg();
                        let _ = writeln!(self.body, "  {real} = phi i64 [ {idx_v}, %{fast_l} ], [ {slow_idx}, %{slow_l} ]");
                        let _ = writeln!(self.body, "  {real_data} = phi ptr [ {}, %{fast_l} ], [ {slow_data}, %{slow_l} ]", vw.data);
                        let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {real_data}, i64 {real}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                        if is_bytes {
                            let bv = self.reg();
                            let _ = writeln!(self.body, "  {bv} = load i8, ptr {ep}{tb_elem}");
                            let _ = writeln!(self.body, "  {ev} = zext i8 {bv} to i64");
                        } else {
                            let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}{tb_elem}", elem_ty.ir_ty());
                        }
                        ev
                    } else {
                        let tb_data = self.tbaa_arr_md(0);
                        let tb_len = self.tbaa_arr_md(1);
                        let tb_elem = self.tbaa_arr_md(5);
                        let len_p = self.reg();
                        let len_v = self.reg();
                        let in_b = self.reg();
                        let fast_l = self.lbl("aget_fast");
                        let slow_l = self.lbl("aget_slow");
                        let done_l = self.lbl("aget_done");
                        let _ = writeln!(self.body, "  {len_p} = getelementptr inbounds i8, ptr {arr_p}, i64 8");
                        let _ = writeln!(self.body, "  {len_v} = load i64, ptr {len_p}{tb_len}");
                        let _ = writeln!(self.body, "  {in_b} = icmp ult i64 {idx_v}, {len_v}");
                        let lp = self.likely_prof_meta();
                        let _ = writeln!(self.body, "  br i1 {in_b}, label %{fast_l}, label %{slow_l}{lp}");
                        let _ = writeln!(self.body, "{fast_l}:");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{slow_l}:");
                        let slow_idx = self.reg();
                        let _ = writeln!(self.body, "  {slow_idx} = call i64 @cune_arr_check_index(ptr {arr_p}, i64 {idx_v})");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{done_l}:");
                        let real = self.reg();
                        let data = self.reg();
                        let ep = self.reg();
                        let ev = self.reg();
                        let _ = writeln!(self.body, "  {real} = phi i64 [ {idx_v}, %{fast_l} ], [ {slow_idx}, %{slow_l} ]");
                        let _ = writeln!(self.body, "  {data} = load ptr, ptr {arr_p}{tb_data}");
                        let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {real}", if is_bytes { "i8" } else { elem_ty.ir_ty() });
                        if is_bytes {
                            let bv = self.reg();
                            let _ = writeln!(self.body, "  {bv} = load i8, ptr {ep}{tb_elem}");
                            let _ = writeln!(self.body, "  {ev} = zext i8 {bv} to i64");
                        } else {
                            let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}{tb_elem}", elem_ty.ir_ty());
                        }
                        ev
                    }
                    }
                } else if obj_ty == LTy::Str {
                    if let Expr::Ident(sn, _) = object.as_ref()
                        && let Some(alen) = self.hoisted_ascii_lens.get(sn).cloned()
                    {
                        let ok = self.reg();
                        let fast_l = self.lbl("sat_fast");
                        let slow_l = self.lbl("sat_slow");
                        let done_l = self.lbl("sat_done");
                        let _ = writeln!(self.body, "  {ok} = icmp ult i64 {idx_v}, {alen}");
                        let _ = writeln!(self.body, "  br i1 {ok}, label %{fast_l}, label %{slow_l}");
                        let _ = writeln!(self.body, "{fast_l}:");
                        let bp = self.reg();
                        let bv = self.reg();
                        let bi = self.reg();
                        let cp = self.reg();
                        let _ = writeln!(self.body, "  {bp} = getelementptr inbounds i8, ptr {arr_p}, i64 {idx_v}");
                        let _ = writeln!(self.body, "  {bv} = load i8, ptr {bp}");
                        let _ = writeln!(self.body, "  {bi} = zext i8 {bv} to i64");
                        let _ = writeln!(self.body, "  {cp} = getelementptr inbounds [256 x [2 x i8]], ptr @CUNE_ASCII_CHARS, i64 0, i64 {bi}, i64 0");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{slow_l}:");
                        let sp = self.reg();
                        let _ = writeln!(self.body, "  {sp} = call ptr @cune_str_at(ptr {arr_p}, i64 {idx_v})");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{done_l}:");
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = phi ptr [ {cp}, %{fast_l} ], [ {sp}, %{slow_l} ]");
                        r
                    } else {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_str_at(ptr {arr_p}, i64 {idx_v})");
                        r
                    }
                } else if let LTy::Map(ref kty, ref vty) = obj_ty {
                    // `map[key]` read: returns the stored value or the type's zero value.
                    if **kty == LTy::Int && **vty == LTy::Int {
                        let v = self.reg();
                        let _ = writeln!(self.body, "  {v} = call i64 @cune_imap_get_i64(ptr {arr_p}, i64 {idx_v})");
                        return v;
                    }
                    let slot = self.reg();
                    let ok = self.reg();
                    let val = self.reg();
                    let gf = if **kty == LTy::Int { "cune_imap_get_raw" } else { "cune_map_get_raw" };
                    let kt = if **kty == LTy::Int { "i64" } else { "ptr" };
                    let _ = writeln!(self.body, "  {slot} = alloca {}", vty.ir_ty());
                    let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {slot}", vty.ir_ty());
                    let _ = writeln!(self.body, "  {ok} = call i1 @{gf}(ptr {arr_p}, {kt} {idx_v}, ptr {slot})");
                    let _ = writeln!(self.body, "  {val} = load {}, ptr {slot}", vty.ir_ty());
                    val
                } else {
                    "0".into()
                }
            }
            Expr::Slice { object, start, end, .. } => {
                let obj_ty = self.infer_lty(object);
                let arr_p = self.emit_expr(object, None);
                let sv = start.as_ref().map(|e| self.emit_expr(e, Some(&LTy::Int))).unwrap_or_else(|| "0".into());
                if obj_ty == LTy::Str {
                    let ev = end
                        .as_ref()
                        .map(|e| self.emit_expr(e, Some(&LTy::Int)))
                        .unwrap_or_else(|| i64::MAX.to_string());
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_str_slice(ptr {arr_p}, i64 {sv}, i64 {ev})");
                    return r;
                }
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
                            let actual = self.infer_lty(&a.value);
                            let raw = self.emit_expr(&a.value, Some(&fty));
                            let mut v = self.coerce_val_to_lty(raw, &actual, &fty);
                            // The constructor stores collection arguments into fields (the
                            // field owns them), so a borrowed array/set/map source must be
                            // cloned first or caller and object would double-free.
                            if matches!(&fty, LTy::Array(_) | LTy::Bytes | LTy::Set(_) | LTy::Map(_, _))
                                && matches!(a.value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. })
                            {
                                let cf = match &fty {
                                    LTy::Array(_) | LTy::Bytes => "cune_arr_clone".to_string(),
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
                                        let _ = writeln!(self.body, "  call void @cune_arr_heap_attach(ptr {r})");
                                    } else if matches!(elem.as_ref(), LTy::Array(_)) {
                                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_new_arr()");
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
                                (LTy::Map(k, v), Expr::Map(entries, _)) if entries.is_empty() => {
                                    let r = self.reg();
                                    let mc = Self::map_new_call(k, v);
                                    let _ = writeln!(self.body, "  {r} = {mc}");
                                    r
                                }
                                _ => self.emit_const_expr(def, &fty),
                            };
                            (v, false)
                        } else {
                            ("zeroinitializer".into(), false)
                        };
                        if is_fresh_arg
                            && (matches!(&fty, LTy::Class(_) | LTy::Fn { .. } | LTy::Trait(_) | LTy::Chan(_))
                                || matches!(&fty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. } | LTy::Trait(_))))
                        {
                            fresh_to_release.push((av.clone(), fty.clone()));
                        }
                        arg_strs.push(format!("{} {av}", fty.ir_ty()));
                    }
                }
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = call ptr @{class_name}_new({})", arg_strs.join(", "));
                for (val, fty) in fresh_to_release {
                    match &fty {
                        LTy::Class(_) | LTy::Fn { .. } => {
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {val})");
                        }
                        LTy::Trait(_) => {
                            let obj = self.reg();
                            let _ = writeln!(self.body, "  {obj} = extractvalue %CuneTrait {val}, 0");
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {obj})");
                        }
                        LTy::Opt(_) => self.emit_opt_release_val(&val, &fty),
                        LTy::Chan(_) => {
                            let _ = writeln!(self.body, "  call void @cune_chan_release(ptr {val})");
                        }
                        _ => {}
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
                        let tb = self.tbaa_class_md();
                        let _ = writeln!(self.body, "  {fv} = load {}, ptr {fp}{tb}", fty.ir_ty());
                        if self.has_concurrency && self.sendable_classes.contains(&cn) {
                            match &fty {
                                LTy::Str | LTy::Path => {
                                    let is_null = self.reg();
                                    let tl = self.lbl("sfld_ok");
                                    let nl = self.lbl("sfld_null");
                                    let dl = self.lbl("sfld_done");
                                    let cp = self.reg();
                                    let res = self.reg();
                                    let _ = writeln!(self.body, "  {is_null} = icmp eq ptr {fv}, null");
                                    let _ = writeln!(self.body, "  br i1 {is_null}, label %{nl}, label %{tl}");
                                    let _ = writeln!(self.body, "{tl}:");
                                    let _ = writeln!(self.body, "  {cp} = call ptr @cune_fmt_str(ptr {fv})");
                                    let _ = writeln!(self.body, "  br label %{dl}");
                                    let _ = writeln!(self.body, "{nl}:");
                                    let _ = writeln!(self.body, "  br label %{dl}");
                                    let _ = writeln!(self.body, "{dl}:");
                                    let _ = writeln!(self.body, "  {res} = phi ptr [ {cp}, %{tl} ], [ null, %{nl} ]");
                                    return res;
                                }
                                LTy::Error => {
                                    let msg = self.reg();
                                    let is_null = self.reg();
                                    let tl = self.lbl("sfld_eok");
                                    let nl = self.lbl("sfld_enull");
                                    let dl = self.lbl("sfld_edone");
                                    let cp = self.reg();
                                    let ev = self.reg();
                                    let res = self.reg();
                                    let _ = writeln!(self.body, "  {msg} = extractvalue %CuneError {fv}, 0");
                                    let _ = writeln!(self.body, "  {is_null} = icmp eq ptr {msg}, null");
                                    let _ = writeln!(self.body, "  br i1 {is_null}, label %{nl}, label %{tl}");
                                    let _ = writeln!(self.body, "{tl}:");
                                    let _ = writeln!(self.body, "  {cp} = call ptr @cune_fmt_str(ptr {msg})");
                                    let _ = writeln!(self.body, "  {ev} = insertvalue %CuneError {fv}, ptr {cp}, 0");
                                    let _ = writeln!(self.body, "  br label %{dl}");
                                    let _ = writeln!(self.body, "{nl}:");
                                    let _ = writeln!(self.body, "  br label %{dl}");
                                    let _ = writeln!(self.body, "{dl}:");
                                    let _ = writeln!(self.body, "  {res} = phi %CuneError [ {ev}, %{tl} ], [ {fv}, %{nl} ]");
                                    return res;
                                }
                                LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Str | LTy::Path) => {
                                    let has = self.reg();
                                    let raw = self.reg();
                                    let nn = self.reg();
                                    let need = self.reg();
                                    let tl = self.lbl("sfld_oy");
                                    let nl = self.lbl("sfld_on");
                                    let dl = self.lbl("sfld_od");
                                    let cp = self.reg();
                                    let ov = self.reg();
                                    let res = self.reg();
                                    let _ = writeln!(self.body, "  {has} = extractvalue %CuneOpt_ptr {fv}, 0");
                                    let _ = writeln!(self.body, "  {raw} = extractvalue %CuneOpt_ptr {fv}, 1");
                                    let _ = writeln!(self.body, "  {nn} = icmp ne ptr {raw}, null");
                                    let _ = writeln!(self.body, "  {need} = and i1 {has}, {nn}");
                                    let _ = writeln!(self.body, "  br i1 {need}, label %{tl}, label %{nl}");
                                    let _ = writeln!(self.body, "{tl}:");
                                    let _ = writeln!(self.body, "  {cp} = call ptr @cune_fmt_str(ptr {raw})");
                                    let _ = writeln!(self.body, "  {ov} = insertvalue %CuneOpt_ptr {fv}, ptr {cp}, 1");
                                    let _ = writeln!(self.body, "  br label %{dl}");
                                    let _ = writeln!(self.body, "{nl}:");
                                    let _ = writeln!(self.body, "  br label %{dl}");
                                    let _ = writeln!(self.body, "{dl}:");
                                    let _ = writeln!(self.body, "  {res} = phi %CuneOpt_ptr [ {ov}, %{tl} ], [ {fv}, %{nl} ]");
                                    return res;
                                }
                                _ => {}
                            }
                        }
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
            Expr::Unary { op, expr: inner, span: _ } => {
                let ty = self.infer_lty(inner);
                if matches!(op, UnaryOp::Neg) {
                    if let LTy::Class(ref cname) = ty {
                        if self
                            .classes
                            .get(cname)
                            .map(|cd| cd.methods.iter().any(|m| m.name == "__neg__"))
                            .unwrap_or(false)
                        {
                            let lv = self.emit_expr(inner, None);
                            let temp_recv = !Self::is_borrowed_class_expr(inner);
                            let fn_name = format!("{cname}___neg__");
                            let ret_ty = self
                                .classes
                                .get(cname)
                                .and_then(|cd| cd.methods.iter().find(|md| md.name == "__neg__"))
                                .map(|md| self.ret_lty(&md.ret))
                                .unwrap_or(LTy::Int);
                            let out = if ret_ty == LTy::Void {
                                let _ = writeln!(self.body, "  call void @{fn_name}(ptr {lv})");
                                "0".into()
                            } else {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call {} @{fn_name}(ptr {lv})", ret_ty.ir_ty());
                                r
                            };
                            if temp_recv {
                                let _ = writeln!(self.body, "  call void @cune_release(ptr {lv})");
                            }
                            return out;
                        }
                    }
                }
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
                    UnaryOp::BitNot => {
                        let _ = writeln!(self.body, "  {r} = xor i64 {iv}, -1");
                    }
                }
                r
            }
            Expr::Binary { op, lhs, rhs, span: _ } => {
                let lt_check = self.infer_lty(lhs);
                if let LTy::Class(ref cname) = lt_check {
                    let mname = match op {
                        BinOp::Add => Some("__add__"),
                        BinOp::Sub => Some("__sub__"),
                        BinOp::Mul => Some("__mul__"),
                        BinOp::Div => Some("__div__"),
                        BinOp::Mod => Some("__mod__"),
                        BinOp::Eq | BinOp::NotEq if !matches!(rhs.as_ref(), Expr::Null(_)) => Some("__eq__"),
                        _ => None,
                    };
                    if let Some(m) = mname {
                        let has_m = self
                            .classes
                            .get(cname)
                            .map(|cd| cd.methods.iter().any(|md| md.name == m))
                            .unwrap_or(false);
                        if has_m {
                            let lv = self.emit_expr(lhs, None);
                            let temp_recv = !Self::is_borrowed_class_expr(lhs);
                            let method_decl = self
                                .classes
                                .get(cname)
                                .and_then(|cd| cd.methods.iter().find(|md| md.name == m))
                                .cloned()
                                .unwrap();
                            let ret_ty = self.ret_lty(&method_decl.ret);
                            let arg_ty = method_decl
                                .params
                                .first()
                                .map(|p| self.lty(&p.ty))
                                .unwrap_or_else(|| self.infer_lty(rhs));
                            let rv_raw = self.emit_expr(rhs, Some(&arg_ty));
                            let r_actual = self.infer_lty(rhs);
                            let rv = self.coerce_val_to_lty(rv_raw, &r_actual, &arg_ty);
                            let temp_arg = !matches!(rhs.as_ref(), Expr::Null(_))
                                && !Self::is_borrowed_class_expr(rhs)
                                && Self::is_owned_temp_arg_ty(&arg_ty);
                            let fn_name = format!("{cname}_{m}");
                            let out = if ret_ty == LTy::Void {
                                let _ = writeln!(self.body, "  call void @{fn_name}(ptr {lv}, {} {rv})", arg_ty.ir_ty());
                                "0".into()
                            } else {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call {} @{fn_name}(ptr {lv}, {} {rv})", ret_ty.ir_ty(), arg_ty.ir_ty());
                                r
                            };
                            if temp_arg {
                                self.emit_release_temp_args(vec![(rv, arg_ty)]);
                            }
                            if temp_recv {
                                let _ = writeln!(self.body, "  call void @cune_release(ptr {lv})");
                            }
                            if matches!(op, BinOp::NotEq) {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = xor i1 {out}, true");
                                return r;
                            }
                            return out;
                        }
                    }
                }
                if matches!(op, BinOp::In) {
                    let rt = self.infer_lty(rhs);
                    match rt {
                        LTy::Set(ety) => {
                            let lv = self.emit_expr(lhs, Some(&ety));
                            let rv = self.emit_expr(rhs, None);
                            let (pfx, e_ir) = Self::set_kind(&ety);
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call i1 @{pfx}_contains(ptr {rv}, {e_ir} {lv})");
                            if matches!(rhs.as_ref(), Expr::Set(_, _)) {
                                let _ = writeln!(self.body, "  call void @{pfx}_free(ptr {rv})");
                            }
                            if matches!(ety.as_ref(), LTy::Class(_)) && !Self::is_borrowed_class_expr(lhs) {
                                let _ = writeln!(self.body, "  call void @cune_release(ptr {lv})");
                            }
                            return r;
                        }
                        LTy::Array(ety) => {
                            let lv = self.emit_expr(lhs, Some(&ety));
                            let rv = self.emit_expr(rhs, None);
                            let r = self.reg();
                            if *ety == LTy::Str {
                                let _ = writeln!(self.body, "  {r} = call i1 @cune_arr_contains_str(ptr {rv}, ptr {lv})");
                            } else if *ety == LTy::Float {
                                let _ = writeln!(self.body, "  {r} = call i1 @cune_arr_contains_float(ptr {rv}, double {lv})");
                            } else {
                                let tmp = self.reg();
                                let _ = writeln!(self.body, "  {tmp} = alloca {}", ety.ir_ty());
                                let _ = writeln!(self.body, "  store {} {lv}, ptr {tmp}", ety.ir_ty());
                                let _ = writeln!(self.body, "  {r} = call i1 @cune_arr_contains_bytes(ptr {rv}, ptr {tmp})");
                            }
                            if Self::is_fresh_arr_expr(rhs) {
                                let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {rv})");
                            }
                            if matches!(ety.as_ref(), LTy::Class(_) | LTy::Fn { .. }) && !Self::is_borrowed_class_expr(lhs) {
                                let _ = writeln!(self.body, "  call void @cune_release(ptr {lv})");
                            }
                            return r;
                        }
                        LTy::Map(kty, _) => {
                            let is_int = *kty == LTy::Int;
                            let lv = self.emit_expr(lhs, Some(&kty));
                            let rv = self.emit_expr(rhs, None);
                            let (hf, ff, k_ir) = if is_int {
                                ("cune_imap_has", "cune_imap_free", "i64")
                            } else {
                                ("cune_map_has", "cune_map_free", "ptr")
                            };
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call i1 @{hf}(ptr {rv}, {k_ir} {lv})");
                            if matches!(rhs.as_ref(), Expr::Map(_, _)) {
                                let _ = writeln!(self.body, "  call void @{ff}(ptr {rv})");
                            }
                            return r;
                        }
                        LTy::Str => {
                            let lv = self.emit_expr(lhs, Some(&LTy::Str));
                            let rv = self.emit_expr(rhs, Some(&LTy::Str));
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call i1 @cune_str_contains(ptr {rv}, ptr {lv})");
                            return r;
                        }
                        _ => {
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = icmp ne i1 0, 0");
                            return r;
                        }
                    }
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
                // Character equality fast path: `s[i] == b[j]` and `s[i] == "x"` compare
                // code points directly instead of materialising 1-char strings.
                if matches!(op, BinOp::Eq | BinOp::NotEq) {
                    let lit_code = |e: &Expr| -> Option<u32> {
                        if let Expr::Str(t, _) = e {
                            let mut it = t.chars();
                            if let Some(ch) = it.next() {
                                if it.next().is_none() {
                                    return Some(ch as u32);
                                }
                            }
                        }
                        None
                    };
                    if let Some((obj, idx)) = self.str_index_parts(lhs) {
                        if let Some(code) = lit_code(rhs) {
                            if code > 0 && code < 128 {
                                if let Some(b1) = self.try_emit_hoisted_ascii_byte(lhs) {
                                    let eq = self.reg();
                                    let _ = writeln!(self.body, "  {eq} = icmp eq i8 {b1}, {code}");
                                    if matches!(op, BinOp::NotEq) {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = xor i1 {eq}, true");
                                        return r;
                                    }
                                    return eq;
                                }
                            }
                            let sv = self.emit_expr(obj, Some(&LTy::Str));
                            let iv = self.emit_expr(idx, Some(&LTy::Int));
                            let eq = if code > 0 && code < 128
                                && let Expr::Ident(sn, _) = obj
                                && let Some(alen) = self.hoisted_ascii_lens.get(sn).cloned()
                            {
                                let ok = self.reg();
                                let fl = self.lbl("scl_fast");
                                let sl = self.lbl("scl_slow");
                                let dl = self.lbl("scl_done");
                                let _ = writeln!(self.body, "  {ok} = icmp ult i64 {iv}, {alen}");
                                let lp = self.likely_prof_meta();
                                let _ = writeln!(self.body, "  br i1 {ok}, label %{fl}, label %{sl}{lp}");
                                let _ = writeln!(self.body, "{fl}:");
                                let bp = self.reg();
                                let bv = self.reg();
                                let feq = self.reg();
                                let _ = writeln!(self.body, "  {bp} = getelementptr inbounds i8, ptr {sv}, i64 {iv}");
                                let _ = writeln!(self.body, "  {bv} = load i8, ptr {bp}");
                                let _ = writeln!(self.body, "  {feq} = icmp eq i8 {bv}, {code}");
                                let _ = writeln!(self.body, "  br label %{dl}");
                                let _ = writeln!(self.body, "{sl}:");
                                let seq = self.reg();
                                let _ = writeln!(self.body, "  {seq} = call i1 @cune_str_char_eq_lit(ptr {sv}, i64 {iv}, i32 {code})");
                                let _ = writeln!(self.body, "  br label %{dl}");
                                let _ = writeln!(self.body, "{dl}:");
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = phi i1 [ {feq}, %{fl} ], [ {seq}, %{sl} ]");
                                r
                            } else {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call i1 @cune_str_char_eq_lit(ptr {sv}, i64 {iv}, i32 {code})");
                                r
                            };
                            if matches!(op, BinOp::NotEq) {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = xor i1 {eq}, true");
                                return r;
                            }
                            return eq;
                        }
                        if let Some((obj2, idx2)) = self.str_index_parts(rhs) {
                            if let (Some(b1), Some(b2)) = (
                                self.try_emit_hoisted_ascii_byte(lhs),
                                self.try_emit_hoisted_ascii_byte(rhs),
                            ) {
                                let eq = self.reg();
                                let _ = writeln!(self.body, "  {eq} = icmp eq i8 {b1}, {b2}");
                                if matches!(op, BinOp::NotEq) {
                                    let r = self.reg();
                                    let _ = writeln!(self.body, "  {r} = xor i1 {eq}, true");
                                    return r;
                                }
                                return eq;
                            }
                            let sv = self.emit_expr(obj, Some(&LTy::Str));
                            let iv = self.emit_expr(idx, Some(&LTy::Int));
                            let sv2 = self.emit_expr(obj2, Some(&LTy::Str));
                            let iv2 = self.emit_expr(idx2, Some(&LTy::Int));
                            let eq = if let (Expr::Ident(sn, _), Expr::Ident(sn2, _)) = (obj, obj2)
                                && let (Some(alen), Some(alen2)) = (
                                    self.hoisted_ascii_lens.get(sn).cloned(),
                                    self.hoisted_ascii_lens.get(sn2).cloned(),
                                )
                            {
                                let ok1 = self.reg();
                                let ok2 = self.reg();
                                let ok = self.reg();
                                let fl = self.lbl("sc_fast");
                                let sl = self.lbl("sc_slow");
                                let dl = self.lbl("sc_done");
                                let _ = writeln!(self.body, "  {ok1} = icmp ult i64 {iv}, {alen}");
                                let _ = writeln!(self.body, "  {ok2} = icmp ult i64 {iv2}, {alen2}");
                                let _ = writeln!(self.body, "  {ok} = and i1 {ok1}, {ok2}");
                                let lp = self.likely_prof_meta();
                                let _ = writeln!(self.body, "  br i1 {ok}, label %{fl}, label %{sl}{lp}");
                                let _ = writeln!(self.body, "{fl}:");
                                let bp1 = self.reg();
                                let bv1 = self.reg();
                                let bp2 = self.reg();
                                let bv2 = self.reg();
                                let feq = self.reg();
                                let _ = writeln!(self.body, "  {bp1} = getelementptr inbounds i8, ptr {sv}, i64 {iv}");
                                let _ = writeln!(self.body, "  {bv1} = load i8, ptr {bp1}");
                                let _ = writeln!(self.body, "  {bp2} = getelementptr inbounds i8, ptr {sv2}, i64 {iv2}");
                                let _ = writeln!(self.body, "  {bv2} = load i8, ptr {bp2}");
                                let _ = writeln!(self.body, "  {feq} = icmp eq i8 {bv1}, {bv2}");
                                let _ = writeln!(self.body, "  br label %{dl}");
                                let _ = writeln!(self.body, "{sl}:");
                                let seq = self.reg();
                                let _ = writeln!(self.body, "  {seq} = call i1 @cune_str_char_eq(ptr {sv}, i64 {iv}, ptr {sv2}, i64 {iv2})");
                                let _ = writeln!(self.body, "  br label %{dl}");
                                let _ = writeln!(self.body, "{dl}:");
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = phi i1 [ {feq}, %{fl} ], [ {seq}, %{sl} ]");
                                r
                            } else {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call i1 @cune_str_char_eq(ptr {sv}, i64 {iv}, ptr {sv2}, i64 {iv2})");
                                r
                            };
                            if matches!(op, BinOp::NotEq) {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = xor i1 {eq}, true");
                                return r;
                            }
                            return eq;
                        }
                        if let Expr::Ident(cn, _) = rhs.as_ref() {
                            if let Some(cb) = self.hoisted_ascii_chars.get(cn).cloned() {
                                if let Some(b1) = self.try_emit_hoisted_ascii_byte(lhs) {
                                    let eq = self.reg();
                                    let _ = writeln!(self.body, "  {eq} = icmp eq i8 {b1}, {cb}");
                                    if matches!(op, BinOp::NotEq) {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = xor i1 {eq}, true");
                                        return r;
                                    }
                                    return eq;
                                }
                            }
                        }
                    } else if let Some((obj2, idx2)) = self.str_index_parts(rhs) {
                        if let Some(code) = lit_code(lhs) {
                            if code > 0 && code < 128 {
                                if let Some(b2) = self.try_emit_hoisted_ascii_byte(rhs) {
                                    let eq = self.reg();
                                    let _ = writeln!(self.body, "  {eq} = icmp eq i8 {b2}, {code}");
                                    if matches!(op, BinOp::NotEq) {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = xor i1 {eq}, true");
                                        return r;
                                    }
                                    return eq;
                                }
                            }
                            let sv = self.emit_expr(obj2, Some(&LTy::Str));
                            let iv = self.emit_expr(idx2, Some(&LTy::Int));
                            let eq = self.reg();
                            let _ = writeln!(self.body, "  {eq} = call i1 @cune_str_char_eq_lit(ptr {sv}, i64 {iv}, i32 {code})");
                            if matches!(op, BinOp::NotEq) {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = xor i1 {eq}, true");
                                return r;
                            }
                            return eq;
                        }
                        if let Expr::Ident(cn, _) = lhs.as_ref() {
                            if let Some(cb) = self.hoisted_ascii_chars.get(cn).cloned() {
                                if let Some(b2) = self.try_emit_hoisted_ascii_byte(rhs) {
                                    let eq = self.reg();
                                    let _ = writeln!(self.body, "  {eq} = icmp eq i8 {b2}, {cb}");
                                    if matches!(op, BinOp::NotEq) {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = xor i1 {eq}, true");
                                        return r;
                                    }
                                    return eq;
                                }
                            }
                        }
                    }
                }
                if matches!(op, BinOp::And | BinOp::Or) {
                    let res_p = self.reg();
                    let _ = writeln!(self.body, "  {res_p} = alloca i1");
                    let lv = self.emit_expr(lhs, Some(&LTy::Bool));
                    let rhs_lbl = self.lbl("sc_rhs");
                    let end_lbl = self.lbl("sc_end");
                    if matches!(op, BinOp::And) {
                        let _ = writeln!(self.body, "  store i1 false, ptr {res_p}");
                        let _ = writeln!(self.body, "  br i1 {lv}, label %{rhs_lbl}, label %{end_lbl}");
                    } else {
                        let _ = writeln!(self.body, "  store i1 true, ptr {res_p}");
                        let _ = writeln!(self.body, "  br i1 {lv}, label %{end_lbl}, label %{rhs_lbl}");
                    }
                    let _ = writeln!(self.body, "{rhs_lbl}:");
                    self.terminated = false;
                    let rv = self.emit_expr(rhs, Some(&LTy::Bool));
                    if !self.terminated {
                        let _ = writeln!(self.body, "  store i1 {rv}, ptr {res_p}");
                        let _ = writeln!(self.body, "  br label %{end_lbl}");
                    }
                    let _ = writeln!(self.body, "{end_lbl}:");
                    self.terminated = false;
                    let out = self.reg();
                    let _ = writeln!(self.body, "  {out} = load i1, ptr {res_p}");
                    return out;
                }
                let lt = self.infer_lty(lhs);
                let lv = self.emit_expr(lhs, None);
                let rv = self.emit_expr(rhs, Some(&lt));
                if lt == LTy::Str
                    && matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq)
                {
                    let lit_of = |e: &Expr| -> Option<u8> {
                        if let Expr::Str(t, _) = e {
                            let b = t.as_bytes();
                            if b.len() == 1 && b[0] > 0 && b[0] < 128 {
                                return Some(b[0]);
                            }
                        }
                        None
                    };
                    if let Some(lit) = lit_of(rhs) {
                        return self.emit_str_lit_cmp(*op, &lv, lit);
                    }
                    if let Some(lit) = lit_of(lhs) {
                        let eff = match op {
                            BinOp::Eq => BinOp::Eq,
                            BinOp::NotEq => BinOp::NotEq,
                            BinOp::Lt => BinOp::Gt,
                            BinOp::LtEq => BinOp::GtEq,
                            BinOp::Gt => BinOp::Lt,
                            BinOp::GtEq => BinOp::LtEq,
                            _ => *op,
                        };
                        return self.emit_str_lit_cmp(eff, &rv, lit);
                    }
                }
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
                        match &cur_ty {
                            LTy::Set(ety) => {
                                let (pfx, e_ir) = Self::set_kind(ety);
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call i1 @{pfx}_contains(ptr {cur_v}, {e_ir} {prev_v})");
                                r
                            }
                            LTy::Array(ety) => {
                                let r = self.reg();
                                if **ety == LTy::Str {
                                    let _ = writeln!(self.body, "  {r} = call i1 @cune_arr_contains_str(ptr {cur_v}, ptr {prev_v})");
                                } else if **ety == LTy::Float {
                                    let _ = writeln!(self.body, "  {r} = call i1 @cune_arr_contains_float(ptr {cur_v}, double {prev_v})");
                                } else {
                                    let tmp = self.reg();
                                    let _ = writeln!(self.body, "  {tmp} = alloca {}", ety.ir_ty());
                                    let _ = writeln!(self.body, "  store {} {prev_v}, ptr {tmp}", ety.ir_ty());
                                    let _ = writeln!(self.body, "  {r} = call i1 @cune_arr_contains_bytes(ptr {cur_v}, ptr {tmp})");
                                }
                                r
                            }
                            LTy::Map(kty, _) => {
                                let (hf, k_ir) = if **kty == LTy::Int { ("cune_imap_has", "i64") } else { ("cune_map_has", "ptr") };
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call i1 @{hf}(ptr {cur_v}, {k_ir} {prev_v})");
                                r
                            }
                            LTy::Str => {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = call i1 @cune_str_contains(ptr {cur_v}, ptr {prev_v})");
                                r
                            }
                            _ => {
                                let r = self.reg();
                                let _ = writeln!(self.body, "  {r} = icmp ne i1 0, 0");
                                r
                            }
                        }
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
                let res_ty = hint.cloned().unwrap_or_else(|| {
                    arms.iter()
                        .find(|a| !matches!(a.body, Expr::Null(_)))
                        .map(|a| self.infer_lty(&a.body))
                        .unwrap_or(LTy::Void)
                });
                let is_void = res_ty == LTy::Void;
                let res_ptr = if !is_void {
                    let rp = self.reg();
                    let _ = writeln!(self.body, "  {rp} = alloca {}", res_ty.ir_ty());
                    let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {rp}", res_ty.ir_ty());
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
                if st == LTy::Str {
                    for (i, arm) in arms.iter().enumerate() {
                        match &arm.pattern {
                            SwitchPattern::Str(lit) => {
                                let next_l = self.lbl("sw_cmp");
                                let lit_p = self.emit_str_ptr(lit);
                                let eq = self.reg();
                                let _ = writeln!(self.body, "  {eq} = call i1 @cune_str_eq(ptr {sv}, ptr {lit_p})");
                                let _ = writeln!(self.body, "  br i1 {eq}, label %{}, label %{next_l}", arm_lbls[i]);
                                let _ = writeln!(self.body, "{next_l}:");
                            }
                            SwitchPattern::Default => def_idx = Some(i),
                            _ => {}
                        }
                    }
                    let _ = writeln!(self.body, "  br label %{def_l}");
                } else if st == LTy::Bool {
                    let _ = writeln!(self.body, "  switch i1 {sv}, label %{def_l} [");
                    for (i, arm) in arms.iter().enumerate() {
                        match &arm.pattern {
                            SwitchPattern::Bool(b) => {
                                let lit = if *b { "true" } else { "false" };
                                let _ = writeln!(self.body, "    i1 {lit}, label %{}", arm_lbls[i]);
                            }
                            SwitchPattern::Default => def_idx = Some(i),
                            _ => {}
                        }
                    }
                    let _ = writeln!(self.body, "  ]");
                } else {
                    let sw_ty = if matches!(st, LTy::Enum(_)) { "i32" } else { "i64" };
                    let _ = writeln!(self.body, "  switch {sw_ty} {sv}, label %{def_l} [");
                    for (i, arm) in arms.iter().enumerate() {
                        match &arm.pattern {
                            SwitchPattern::Variant(v) => {
                                if let LTy::Enum(en) = &st {
                                    if let Some(pos) = self.enums.get(en).and_then(|vs| vs.iter().position(|x| x == v)) {
                                        let _ = writeln!(self.body, "    i32 {pos}, label %{}", arm_lbls[i]);
                                    }
                                }
                            }
                            SwitchPattern::Int(n) => {
                                let _ = writeln!(self.body, "    i64 {n}, label %{}", arm_lbls[i]);
                            }
                            SwitchPattern::Default => def_idx = Some(i),
                            _ => {}
                        }
                    }
                    let _ = writeln!(self.body, "  ]");
                }
                let emit_arm_store = |cg: &mut Self, body_e: &Expr, rp: &Option<String>| {
                    let bv = if matches!(&res_ty, LTy::Opt(_)) {
                        cg.emit_opt_wrap(body_e, &res_ty)
                    } else {
                        let actual = cg.infer_lty(body_e);
                        let raw = cg.emit_expr(body_e, if is_void { None } else { Some(&res_ty) });
                        if !is_void && !cg.terminated {
                            cg.coerce_val_to_lty(raw, &actual, &res_ty)
                        } else {
                            raw
                        }
                    };
                    if !cg.terminated {
                        if let Some(rp) = rp {
                            let stored = if Self::is_borrowed_class_expr(body_e) {
                                cg.emit_val_own_retain(&bv, &res_ty)
                            } else {
                                bv
                            };
                            let _ = writeln!(cg.body, "  store {} {stored}, ptr {rp}", res_ty.ir_ty());
                        }
                    }
                };
                let mut all_term = true;
                for (i, arm) in arms.iter().enumerate() {
                    if Some(i) == def_idx {
                        continue;
                    }
                    let _ = writeln!(self.body, "{}:", arm_lbls[i]);
                    self.terminated = false;
                    emit_arm_store(self, &arm.body, &res_ptr);
                    if !self.terminated {
                        all_term = false;
                        let _ = writeln!(self.body, "  br label %{end}");
                    }
                }
                let _ = writeln!(self.body, "{def_l}:");
                self.terminated = false;
                if let Some(di) = def_idx {
                    emit_arm_store(self, &arms[di].body, &res_ptr);
                }
                if !self.terminated {
                    all_term = false;
                    let _ = writeln!(self.body, "  br label %{end}");
                }
                self.terminated = all_term;
                if let Some(rp) = res_ptr {
                    if !self.terminated {
                        let _ = writeln!(self.body, "{end}:");
                        let out = self.reg();
                        let _ = writeln!(self.body, "  {out} = load {}, ptr {rp}", res_ty.ir_ty());
                        out
                    } else {
                        "zeroinitializer".into()
                    }
                } else {
                    if !self.terminated {
                        let _ = writeln!(self.body, "{end}:");
                    }
                    "0".into()
                }
            }
            Expr::If { cond, then_body, else_body, .. } => {
                let cv = self.emit_expr(cond, Some(&LTy::Bool));
                let inferred = self.infer_lty(expr);
                let res_ty = hint.cloned().unwrap_or(inferred);
                let is_void = res_ty == LTy::Void;
                let res_ptr = if !is_void {
                    let rp = self.reg();
                    let _ = writeln!(self.body, "  {rp} = alloca {}", res_ty.ir_ty());
                    let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {rp}", res_ty.ir_ty());
                    Some(rp)
                } else {
                    None
                };
                let tl = self.lbl("ife_t");
                let el = self.lbl("ife_e");
                let end = self.lbl("ife_end");
                let _ = writeln!(self.body, "  br i1 {cv}, label %{tl}, label %{el}");
                let mut emit_branch = |lbl: &str, stmts: &[Stmt]| -> bool {
                    let _ = writeln!(self.body, "{lbl}:");
                    self.terminated = false;
                    self.push_env();
                    for (i, s) in stmts.iter().enumerate() {
                        if self.terminated {
                            break;
                        }
                        if i + 1 == stmts.len() && !is_void {
                            if let Stmt::Expr(e, _) = s {
                                let actual = self.infer_lty(e);
                                let raw = if matches!(&res_ty, LTy::Opt(_)) {
                                    self.emit_opt_wrap(e, &res_ty)
                                } else {
                                    self.emit_expr(e, Some(&res_ty))
                                };
                                if !self.terminated {
                                    let mut stored = self.coerce_val_to_lty(raw, &actual, &res_ty);
                                    if Self::is_borrowed_class_expr(e) {
                                        match &res_ty {
                                            LTy::Class(_) | LTy::Fn { .. } | LTy::Trait(_) | LTy::Opt(_) => {
                                                self.emit_retain_owned_val(&stored, &res_ty);
                                            }
                                            LTy::Array(_) | LTy::Bytes => {
                                                let r = self.reg();
                                                let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_clone(ptr {stored})");
                                                stored = r;
                                            }
                                            LTy::Set(se) => {
                                                let r = self.reg();
                                                let _ = writeln!(self.body, "  {r} = call ptr @{}_clone(ptr {stored})", Self::set_kind(se.as_ref()).0);
                                                stored = r;
                                            }
                                            LTy::Map(k, _) => {
                                                let cf = if **k == LTy::Int { "cune_imap_clone" } else { "cune_map_clone" };
                                                let r = self.reg();
                                                let _ = writeln!(self.body, "  {r} = call ptr @{cf}(ptr {stored})");
                                                stored = r;
                                            }
                                            LTy::Chan(_) => {
                                                let r = self.reg();
                                                let _ = writeln!(self.body, "  {r} = call ptr @cune_chan_clone(ptr {stored})");
                                                stored = r;
                                            }
                                            _ => {}
                                        }
                                    }
                                    if let Some(rp) = &res_ptr {
                                        let _ = writeln!(self.body, "  store {} {stored}, ptr {rp}", res_ty.ir_ty());
                                    }
                                }
                                continue;
                            }
                        }
                        self.emit_stmt(s);
                    }
                    let branch_term = self.terminated;
                    if !branch_term {
                        self.emit_top_scope_releases();
                        let _ = writeln!(self.body, "  br label %{end}");
                    }
                    self.pop_env();
                    branch_term
                };
                let tt = emit_branch(&tl, then_body);
                let et = emit_branch(&el, else_body);
                self.terminated = tt && et;
                if let Some(rp) = res_ptr {
                    if !self.terminated {
                        let _ = writeln!(self.body, "{end}:");
                        let out = self.reg();
                        let _ = writeln!(self.body, "  {out} = load {}, ptr {rp}", res_ty.ir_ty());
                        return out;
                    }
                    "zeroinitializer".into()
                } else {
                    if !self.terminated {
                        let _ = writeln!(self.body, "{end}:");
                    }
                    "0".into()
                }
            }
            Expr::Call { callee, type_args, args, .. } => self.emit_call(callee, type_args, args, hint),
            _ => "0".into(),
        }
    }

    pub(super) fn emit_or_expr(&mut self, lhs: &Expr, rhs: &OrRhs, _hint: Option<&LTy>) -> String {
        let raw_ty = self.infer_raw_lty(lhs);
        let is_unit_res = matches!(raw_ty, LTy::UnitRes);
        let is_opt = matches!(raw_ty, LTy::Opt(_));
        let inner_ty = match &raw_ty {
            LTy::Opt(i) | LTy::Res(i) => (**i).clone(),
            other => other.clone(),
        };
        if let OrRhs::Retry(cnt_expr) = rhs {
            let cnt = self.emit_expr(cnt_expr, Some(&LTy::Int));
            let rem_p = self.reg();
            let _ = writeln!(self.body, "  {rem_p} = alloca i64");
            let _ = writeln!(self.body, "  store i64 {cnt}, ptr {rem_p}");
            let try_l = self.lbl("retry_try");
            let ok_l = self.lbl("retry_ok");
            let fail_l = self.lbl("retry_fail");
            let dec_l = self.lbl("retry_dec");
            let ex_l = self.lbl("retry_ex");
            let val_ptr = if !is_unit_res {
                let vp = self.reg();
                let _ = writeln!(self.body, "  {vp} = alloca {}", inner_ty.ir_ty());
                let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {vp}", inner_ty.ir_ty());
                Some(vp)
            } else {
                None
            };
            let _ = writeln!(self.body, "  br label %{try_l}");
            let _ = writeln!(self.body, "{try_l}:");
            let lv = self.emit_expr(lhs, None);
            let ok = self.reg();
            let _ = writeln!(self.body, "  {ok} = extractvalue {} {lv}, 0", raw_ty.ir_ty());
            let _ = writeln!(self.body, "  br i1 {ok}, label %{ok_l}, label %{fail_l}");
            let _ = writeln!(self.body, "{fail_l}:");
            let rem = self.reg();
            let more = self.reg();
            let _ = writeln!(self.body, "  {rem} = load i64, ptr {rem_p}");
            let _ = writeln!(self.body, "  {more} = icmp sgt i64 {rem}, 0");
            let _ = writeln!(self.body, "  br i1 {more}, label %{dec_l}, label %{ex_l}");
            let _ = writeln!(self.body, "{dec_l}:");
            let rem2 = self.reg();
            let _ = writeln!(self.body, "  {rem2} = sub i64 {rem}, 1");
            let _ = writeln!(self.body, "  store i64 {rem2}, ptr {rem_p}");
            let _ = writeln!(self.body, "  br label %{try_l}");
            let _ = writeln!(self.body, "{ex_l}:");
            let msg = if is_unit_res {
                let m = self.reg();
                let _ = writeln!(self.body, "  {m} = extractvalue %CuneUnitRes {lv}, 1");
                m
            } else if is_opt {
                self.emit_str_ptr("retry exhausted on null")
            } else {
                let e = self.reg();
                let m = self.reg();
                let _ = writeln!(self.body, "  {e} = extractvalue {} {lv}, 2", raw_ty.ir_ty());
                let _ = writeln!(self.body, "  {m} = extractvalue %CuneError {e}, 0");
                m
            };
            self.emit_fail_msg(&msg);
            let _ = writeln!(self.body, "{ok_l}:");
            self.terminated = false;
            if let Some(vp) = val_ptr {
                let iv = self.reg();
                let _ = writeln!(self.body, "  {iv} = extractvalue {} {lv}, 1", raw_ty.ir_ty());
                let mut out_v = iv;
                if Self::is_borrowed_class_expr(lhs) {
                    out_v = self.emit_val_own_retain(&out_v, &inner_ty);
                }
                let _ = writeln!(self.body, "  store {} {out_v}, ptr {vp}", inner_ty.ir_ty());
                let loaded = self.reg();
                let _ = writeln!(self.body, "  {loaded} = load {}, ptr {vp}", inner_ty.ir_ty());
                return loaded;
            }
            return "0".into();
        }
        let borrow_lhs = self.borrow_next_let
            && matches!(rhs, OrRhs::Return(_) | OrRhs::Fail(_) | OrRhs::Break | OrRhs::Continue);
        let saved_borrow = self.borrow_next_let;
        self.borrow_next_let = false;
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
            if Self::is_borrowed_class_expr(lhs) && !borrow_lhs {
                let iv_s = self.reg();
                let _ = writeln!(self.body, "  {iv_s} = load {}, ptr {vp}", inner_ty.ir_ty());
                let retained = self.emit_val_own_retain(&iv_s, &inner_ty);
                if retained != iv_s {
                    let _ = writeln!(self.body, "  store {} {retained}, ptr {vp}", inner_ty.ir_ty());
                }
            }
        }
        let _ = writeln!(self.body, "  br label %{ok_l}");
        let _ = writeln!(self.body, "{fail_l}:");
        self.terminated = false;
        match rhs {
            OrRhs::Value(v) => {
                let actual = self.infer_lty(v);
                let dv_raw = self.emit_expr(v, Some(&inner_ty));
                let mut dv = self.coerce_val_to_lty(dv_raw, &actual, &inner_ty);
                if Self::is_borrowed_class_expr(v) {
                    dv = self.emit_val_own_retain(&dv, &inner_ty);
                }
                if let Some(vp) = &val_ptr {
                    let _ = writeln!(self.body, "  store {} {dv}, ptr {vp}", inner_ty.ir_ty());
                }
                let _ = writeln!(self.body, "  br label %{ok_l}");
            }
            OrRhs::Retry(_) => unreachable!("handled above"),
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
                for (i, s) in stmts.iter().enumerate() {
                    if self.terminated {
                        break;
                    }
                    if i + 1 == stmts.len() {
                        if let (Some(vp), Stmt::Expr(e, _)) = (&val_ptr, s) {
                            let ety = self.infer_lty(e);
                            if ety != LTy::Void && ety != LTy::UnitRes {
                                let v_raw = self.emit_expr(e, Some(&inner_ty));
                                if !self.terminated {
                                    let mut v = self.coerce_val_to_lty(v_raw, &ety, &inner_ty);
                                    if matches!(&inner_ty, LTy::Array(_) | LTy::Bytes)
                                        && matches!(e, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. })
                                    {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_clone(ptr {v})");
                                        v = r;
                                    } else if matches!(&inner_ty, LTy::Class(_) | LTy::Fn { .. })
                                        && Self::is_borrowed_class_expr(e)
                                    {
                                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {v})");
                                    }
                                    let _ = writeln!(self.body, "  store {} {v}, ptr {vp}", inner_ty.ir_ty());
                                }
                                continue;
                            }
                        }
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
                for (i, s) in body.iter().enumerate() {
                    if self.terminated {
                        break;
                    }
                    if i + 1 == body.len() {
                        if let (Some(vp), Stmt::Expr(e, _)) = (&val_ptr, s) {
                            let ety = self.infer_lty(e);
                            if ety != LTy::Void && ety != LTy::UnitRes {
                                let v_raw = self.emit_expr(e, Some(&inner_ty));
                                if !self.terminated {
                                    let mut v = self.coerce_val_to_lty(v_raw, &ety, &inner_ty);
                                    if matches!(&inner_ty, LTy::Array(_) | LTy::Bytes)
                                        && matches!(e, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. })
                                    {
                                        let r = self.reg();
                                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_clone(ptr {v})");
                                        v = r;
                                    } else if matches!(&inner_ty, LTy::Class(_) | LTy::Fn { .. })
                                        && Self::is_borrowed_class_expr(e)
                                    {
                                        let _ = writeln!(self.body, "  call void @cune_retain(ptr {v})");
                                    }
                                    let _ = writeln!(self.body, "  store {} {v}, ptr {vp}", inner_ty.ir_ty());
                                }
                                continue;
                            }
                        }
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
        self.borrow_next_let = saved_borrow;
        if let Some(vp) = val_ptr {
            let out = self.reg();
            let _ = writeln!(self.body, "  {out} = load {}, ptr {vp}", inner_ty.ir_ty());
            out
        } else {
            "0".into()
        }
    }

}
