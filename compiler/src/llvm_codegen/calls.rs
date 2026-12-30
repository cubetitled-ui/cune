use super::*;

impl LlvmCodegen {
    pub(super) fn is_owned_temp_arg_ty(ty: &LTy) -> bool {
        match ty {
            LTy::Class(_)
            | LTy::Trait(_)
            | LTy::Fn { .. }
            | LTy::Array(_)
            | LTy::Bytes
            | LTy::Set(_)
            | LTy::Map(_, _)
            | LTy::Chan(_) => true,
            LTy::Opt(inner) => Self::is_owned_temp_arg_ty(inner),
            _ => false,
        }
    }

    pub(super) fn emit_release_temp_args(&mut self, temp_args: Vec<(String, LTy)>) {
        for (tv, tty) in temp_args {
            self.emit_val_own_release(&tv, &tty);
        }
    }

    /// Release a temporary collection literal produced only for formatting
    /// (`print({1})`, `str([1])`, `format("%s", ["k": v])`).
    fn release_fresh_format_temp(&mut self, expr: &Expr, val: &str, ty: &LTy) {
        if Self::is_fresh_arr_expr(expr) && matches!(ty, LTy::Array(_) | LTy::Bytes) {
            let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {val})");
        } else if matches!(expr, Expr::Set(_, _)) {
            if let LTy::Set(inner) = ty {
                let kind = Self::set_kind(inner).0;
                let _ = writeln!(self.body, "  call void @{kind}_free(ptr {val})");
            }
        } else if matches!(expr, Expr::Map(_, _)) {
            if let LTy::Map(k, _) = ty {
                let ff = if **k == LTy::Int { "cune_imap_free" } else { "cune_map_free" };
                let _ = writeln!(self.body, "  call void @{ff}(ptr {val})");
            }
        }
    }

    pub(super) fn emit_closure_call(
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
                    && Self::is_owned_temp_arg_ty(pt);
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
        self.emit_release_temp_args(temp_args);
        if temp_closure {
            let _ = writeln!(self.body, "  call void @cune_release(ptr {cv})");
        }
        out
    }

    fn format_push_part(&mut self, acc: &mut Option<String>, part: String) {
        match acc.take() {
            None => *acc = Some(part),
            Some(a) => {
                let r = self.reg();
                let _ = writeln!(self.body, "  {r} = call ptr @cune_str_cat(ptr {a}, ptr {part})");
                *acc = Some(r);
            }
        }
    }

    fn emit_format_call(&mut self, args: &[CallArg]) -> String {
        let template = match &args[0].value {
            Expr::Str(t, _) => t.clone(),
            _ => String::new(),
        };
        let parts = crate::parse_format_template(&template).unwrap_or_default();
        let mut acc: Option<String> = None;
        let mut ai = 1usize;
        for part in parts {
            match part {
                crate::FormatPart::Lit(t) => {
                    if !t.is_empty() {
                        let p = self.emit_str_ptr(&t);
                        self.format_push_part(&mut acc, p);
                    }
                }
                crate::FormatPart::Int => {
                    let v = self.emit_expr(&args[ai].value, Some(&LTy::Int));
                    let p = self.reg();
                    let _ = writeln!(self.body, "  {p} = call ptr @cune_fmt_int(i64 {v})");
                    self.format_push_part(&mut acc, p);
                    ai += 1;
                }
                crate::FormatPart::Float => {
                    let v = self.emit_expr(&args[ai].value, Some(&LTy::Float));
                    let p = self.reg();
                    let _ = writeln!(self.body, "  {p} = call ptr @cune_fmt_float(double {v})");
                    self.format_push_part(&mut acc, p);
                    ai += 1;
                }
                crate::FormatPart::FixedFloat(n) => {
                    let v = self.emit_expr(&args[ai].value, Some(&LTy::Float));
                    let p = self.reg();
                    let _ = writeln!(self.body, "  {p} = call ptr @cune_float_to_fixed(double {v}, i64 {n})");
                    self.format_push_part(&mut acc, p);
                    ai += 1;
                }
                crate::FormatPart::Str => {
                    let a = &args[ai];
                    let ty = self.infer_raw_lty(&a.value);
                    let p = if ty == LTy::Str || ty == LTy::Path {
                        self.emit_expr(&a.value, None)
                    } else {
                        let v = self.emit_expr(&a.value, None);
                        let mut tmp = String::new();
                        let fp = self.fmt_value_into(&mut tmp, &v, &ty, false);
                        self.body.push_str(&tmp);
                        self.release_fresh_format_temp(&a.value, &v, &ty);
                        fp
                    };
                    self.format_push_part(&mut acc, p);
                    ai += 1;
                }
            }
        }
        acc.unwrap_or_else(|| self.emit_str_ptr(""))
    }

    /// Inline fast path for appending a primitive element to an array:
    /// when the array is non-null, not being iterated and has spare capacity,
    /// write the element and bump `len` directly. CuneArr layout:
    /// data@0, len@8, cap@16, rc@24, iter_count@28, heap_owners@32, flags_elem@36.
    pub(super) fn emit_arr_push_fast(&mut self, obj_v: &str, val: &str, elem_ty: &LTy) {
        let tb_data = self.tbaa_arr_md(0);
        let tb_len = self.tbaa_arr_md(1);
        let tb_iter = self.tbaa_arr_md(2);
        let tb_cap = self.tbaa_arr_md(4);
        let tb_elem = self.tbaa_arr_md(5);
        let (ir, gep_ty, slow_fn, slow_val) = match elem_ty {
            LTy::Int => ("i64", "i64", "cune_arr_push_i64", format!("i64 {val}")),
            LTy::Float => ("double", "double", "cune_arr_push_f64", format!("double {val}")),
            LTy::Bool => ("i8", "i8", "cune_arr_push_bool", format!("i1 zeroext {val}")),
            LTy::Bytes => ("i8", "i8", "cune_arr_push_raw", String::new()),
            LTy::Str | LTy::Path | LTy::File => {
                ("ptr", "ptr", "cune_arr_push_ptr", format!("ptr {val}"))
            }
            _ => return,
        };
        let slow_l = self.lbl("app_slow");
        let chk_l = self.lbl("app_chk");
        let fast_l = self.lbl("app_fast");
        let done_l = self.lbl("app_done");
        let is_null = self.reg();
        let up = self.unlikely_prof_meta();
        let lp = self.likely_prof_meta();
        let _ = writeln!(self.body, "  {is_null} = icmp eq ptr {obj_v}, null");
        let _ = writeln!(self.body, "  br i1 {is_null}, label %{slow_l}, label %{chk_l}{up}");
        let _ = writeln!(self.body, "{chk_l}:");
        let lenp = self.reg();
        let lenv = self.reg();
        let itp = self.reg();
        let itv = self.reg();
        let capp = self.reg();
        let capv = self.reg();
        let has_cap = self.reg();
        let no_it = self.reg();
        let ok = self.reg();
        let _ = writeln!(self.body, "  {lenp} = getelementptr inbounds i8, ptr {obj_v}, i64 8");
        let _ = writeln!(self.body, "  {lenv} = load i64, ptr {lenp}{tb_len}");
        let _ = writeln!(self.body, "  {capp} = getelementptr inbounds i8, ptr {obj_v}, i64 16");
        let _ = writeln!(self.body, "  {capv} = load i64, ptr {capp}{tb_cap}");
        let _ = writeln!(self.body, "  {itp} = getelementptr inbounds i8, ptr {obj_v}, i64 28");
        let _ = writeln!(self.body, "  {itv} = load i32, ptr {itp}{tb_iter}");
        let _ = writeln!(self.body, "  {has_cap} = icmp ult i64 {lenv}, {capv}");
        let _ = writeln!(self.body, "  {no_it} = icmp eq i32 {itv}, 0");
        let _ = writeln!(self.body, "  {ok} = and i1 {has_cap}, {no_it}");
        let _ = writeln!(self.body, "  br i1 {ok}, label %{fast_l}, label %{slow_l}{lp}");
        let _ = writeln!(self.body, "{fast_l}:");
        let datap = self.reg();
        let ep = self.reg();
        let newlen = self.reg();
        let store_val = if *elem_ty == LTy::Bool {
            let z = self.reg();
            let _ = writeln!(self.body, "  {z} = zext i1 {val} to i8");
            z
        } else if *elem_ty == LTy::Bytes {
            let t = self.reg();
            let _ = writeln!(self.body, "  {t} = trunc i64 {val} to i8");
            t
        } else {
            val.to_string()
        };
        let _ = writeln!(self.body, "  {datap} = load ptr, ptr {obj_v}{tb_data}");
        let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {gep_ty}, ptr {datap}, i64 {lenv}");
        let _ = writeln!(self.body, "  store {ir} {store_val}, ptr {ep}{tb_elem}");
        let _ = writeln!(self.body, "  {newlen} = add nsw i64 {lenv}, 1");
        let _ = writeln!(self.body, "  store i64 {newlen}, ptr {lenp}{tb_len}");
        let _ = writeln!(self.body, "  br label %{done_l}");
        let _ = writeln!(self.body, "{slow_l}:");
        if *elem_ty == LTy::Bytes {
            let t = self.reg();
            let tmp = self.reg();
            let _ = writeln!(self.body, "  {t} = trunc i64 {val} to i8");
            let _ = writeln!(self.body, "  {tmp} = alloca i8");
            let _ = writeln!(self.body, "  store i8 {t}, ptr {tmp}");
            let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {obj_v}, ptr {tmp})");
        } else {
            let _ = writeln!(self.body, "  call void @{slow_fn}(ptr {obj_v}, {slow_val})");
        }
        let _ = writeln!(self.body, "  br label %{done_l}");
        let _ = writeln!(self.body, "{done_l}:");
    }

    /// Monomorphized inline-IR introsort for `Array.sort(cmp)` / `Array.sorted(cmp)`.
    /// Supports inline lambdas (zero-capture with no closure allocation and
    /// `alwaysinline`, or capturing with direct `@__closure_{cid}` call) and
    /// function variables (`LTy::Fn` called directly via `%fnp` without a Rust
    /// FFI trampoline), for every concrete element type/size.
    fn emit_arr_sort_inline(
        &mut self,
        obj_v: &str,
        elem_ty: &LTy,
        cmp_expr: &Expr,
        is_sorted: bool,
        free_temp_arr: bool,
    ) -> Option<String> {
        enum SortCmpMode {
            ZeroCap { lt_fn: String },
            Capturing { cv: String, cmp_fn: String },
            FnVar { cv: String, fnp: String, temp_cv: bool },
        }

        let arg_ty = elem_ty.ir_ty();
        let is_bool = *elem_ty == LTy::Bool;
        let slot_ty = if is_bool { "i8" } else { arg_ty };
        let elem_size = elem_ty.size_bytes();
        let use_byte_stride = matches!(elem_ty, LTy::Opt(_) | LTy::Res(_) | LTy::UnitRes);

        let cmp_mode = if let Expr::Lambda {
            params,
            ret,
            ret_fallible,
            body,
            is_expr,
            ..
        } = cmp_expr
        {
            if params.len() != 2 || *ret_fallible {
                return None;
            }
            let mut typed_params = params.clone();
            for p in &mut typed_params {
                if p.ty.is_none() {
                    p.ty = Some(Self::lty_to_type_expr(elem_ty));
                }
            }
            let mut free = crate::ast::lambda_free_vars(&typed_params, body);
            if let Some(cls) = &self.current_class {
                if self.lookup_slot("self").is_some() && !free.iter().any(|n| n == "self") {
                    let uses_bare_field = self
                        .class_field_idx
                        .get(cls)
                        .map(|fields| {
                            free.iter()
                                .any(|n| self.lookup_slot(n).is_none() && fields.contains_key(n))
                        })
                        .unwrap_or(false);
                    if uses_bare_field {
                        free.insert(0, "self".to_string());
                    }
                }
            }
            let has_captures = free.iter().any(|n| self.lookup_slot(n).is_some());
            if !has_captures {
                self.closure_counter += 1;
                let id = self.closure_counter;
                let cmp_fn = format!("@__cune_sort_cmp_{id}");
                let lt_fn = format!("@__cune_sort_lt_{id}");
                let param_tys = [elem_ty.clone(), elem_ty.clone()];
                let ret_ty = ret
                    .as_ref()
                    .map(|t| self.lty(t))
                    .unwrap_or_else(|| {
                        self.infer_lambda_body_ret(&typed_params, &param_tys, body, *is_expr)
                    });
                self.emit_zero_cap_lambda_fn(
                    &cmp_fn,
                    "internal",
                    "alwaysinline",
                    &typed_params,
                    &param_tys,
                    &ret_ty,
                    ret.as_ref(),
                    false,
                    body,
                    *is_expr,
                );
                let mut wd = String::new();
                let _ = writeln!(
                    wd,
                    "define internal i1 {lt_fn}({arg_ty} %a, {arg_ty} %b) alwaysinline {{"
                );
                let _ = writeln!(wd, "entry:");
                if ret_ty == LTy::Bool {
                    let _ = writeln!(wd, "  %rv = call i1 {cmp_fn}({arg_ty} %a, {arg_ty} %b)");
                    let _ = writeln!(wd, "  ret i1 %rv");
                } else {
                    let _ = writeln!(
                        wd,
                        "  %rv = call {} {cmp_fn}({arg_ty} %a, {arg_ty} %b)",
                        ret_ty.ir_ty()
                    );
                    if ret_ty == LTy::Int {
                        let _ = writeln!(wd, "  %lt = icmp slt i64 %rv, 0");
                        let _ = writeln!(wd, "  ret i1 %lt");
                    } else {
                        let _ = writeln!(wd, "  ret i1 false");
                    }
                }
                let _ = writeln!(wd, "}}\n");
                self.defs.push_str(&wd);
                SortCmpMode::ZeroCap { lt_fn }
            } else {
                // `emit_closure_expr_with_ctx` increments `closure_counter` once
                // before emitting the body, so `closure_counter + 1` is this
                // closure's exact function ID even if the body nests lambdas.
                let cid = self.closure_counter + 1;
                let cv = self.emit_closure_expr(
                    &typed_params,
                    ret.as_ref(),
                    *ret_fallible,
                    body,
                    *is_expr,
                );
                let cmp_fn = format!("@__closure_{cid}");
                SortCmpMode::Capturing { cv, cmp_fn }
            }
        } else if matches!(self.infer_lty(cmp_expr), LTy::Fn { .. }) {
            let cv = self.emit_expr(cmp_expr, None);
            let temp_cv = !Self::is_borrowed_class_expr(cmp_expr);
            let fnp_s = self.reg();
            let fnp = self.reg();
            let _ = writeln!(
                self.body,
                "  {fnp_s} = getelementptr inbounds %CuneClosure, ptr {cv}, i32 0, i32 1"
            );
            let _ = writeln!(self.body, "  {fnp} = load ptr, ptr {fnp_s}");
            SortCmpMode::FnVar { cv, fnp, temp_cv }
        } else {
            return None;
        };

        self.closure_counter += 1;
        let sort_id = self.closure_counter;
        let sort_fn = format!("@__cune_sort_{sort_id}");
        let rec_fn = format!("@__cune_sort_rec_{sort_id}");
        let heap_fn = format!("@__cune_sort_heap_{sort_id}");
        let sift_fn = format!("@__cune_sort_sift_{sort_id}");

        let (noalias_attr, extra_sig, extra_pass, caller_extra, release_cv): (
            &str,
            &str,
            &str,
            String,
            Option<String>,
        ) = match &cmp_mode {
            SortCmpMode::ZeroCap { .. } => (" noalias", "", "", String::new(), None),
            SortCmpMode::Capturing { cv, .. } => {
                ("", ", ptr %cv", ", ptr %cv", format!(", ptr {cv}"), Some(cv.clone()))
            }
            SortCmpMode::FnVar { cv, fnp, temp_cv } => (
                "",
                ", ptr %cv, ptr %fnp",
                ", ptr %cv, ptr %fnp",
                format!(", ptr {cv}, ptr {fnp}"),
                if *temp_cv { Some(cv.clone()) } else { None },
            ),
        };

        let emit_ep = |out: &mut String, r: &mut usize, data: &str, idx: &str| -> String {
            if use_byte_stride {
                let off = format!("%t{}", *r);
                *r += 1;
                let ep = format!("%t{}", *r);
                *r += 1;
                let _ = writeln!(out, "  {off} = mul i64 {idx}, {elem_size}");
                let _ = writeln!(out, "  {ep} = getelementptr inbounds i8, ptr {data}, i64 {off}");
                ep
            } else {
                let ep = format!("%t{}", *r);
                *r += 1;
                let _ = writeln!(
                    out,
                    "  {ep} = getelementptr inbounds {slot_ty}, ptr {data}, i64 {idx}"
                );
                ep
            }
        };
        let emit_ld = |out: &mut String, r: &mut usize, data: &str, idx: &str| -> String {
            let ep = emit_ep(out, r, data, idx);
            let v = format!("%t{}", *r);
            *r += 1;
            let _ = writeln!(out, "  {v} = load {slot_ty}, ptr {ep}");
            v
        };
        let emit_st = |out: &mut String, r: &mut usize, data: &str, idx: &str, val: &str| {
            let ep = emit_ep(out, r, data, idx);
            let _ = writeln!(out, "  store {slot_ty} {val}, ptr {ep}");
        };
        let emit_swap = |out: &mut String, r: &mut usize, data: &str, ia: &str, ib: &str| {
            let ea = emit_ep(out, r, data, ia);
            let eb = emit_ep(out, r, data, ib);
            let va = format!("%t{}", *r);
            *r += 1;
            let vb = format!("%t{}", *r);
            *r += 1;
            let _ = writeln!(out, "  {va} = load {slot_ty}, ptr {ea}");
            let _ = writeln!(out, "  {vb} = load {slot_ty}, ptr {eb}");
            let _ = writeln!(out, "  store {slot_ty} {vb}, ptr {ea}");
            let _ = writeln!(out, "  store {slot_ty} {va}, ptr {eb}");
        };
        let emit_lt = |out: &mut String, r: &mut usize, va: &str, vb: &str| -> String {
            let (aa, ab) = if is_bool {
                let ba = format!("%t{}", *r);
                *r += 1;
                let bb = format!("%t{}", *r);
                *r += 1;
                let _ = writeln!(out, "  {ba} = trunc i8 {va} to i1");
                let _ = writeln!(out, "  {bb} = trunc i8 {vb} to i1");
                (ba, bb)
            } else {
                (va.to_string(), vb.to_string())
            };
            match &cmp_mode {
                SortCmpMode::ZeroCap { lt_fn } => {
                    let res = format!("%t{}", *r);
                    *r += 1;
                    let _ = writeln!(
                        out,
                        "  {res} = call i1 {lt_fn}({arg_ty} {aa}, {arg_ty} {ab})"
                    );
                    res
                }
                SortCmpMode::Capturing { cmp_fn, .. } => {
                    let rv = format!("%t{}", *r);
                    *r += 1;
                    let res = format!("%t{}", *r);
                    *r += 1;
                    let _ = writeln!(
                        out,
                        "  {rv} = call i64 {cmp_fn}(ptr %cv, {arg_ty} {aa}, {arg_ty} {ab})"
                    );
                    let _ = writeln!(out, "  {res} = icmp slt i64 {rv}, 0");
                    res
                }
                SortCmpMode::FnVar { .. } => {
                    let rv = format!("%t{}", *r);
                    *r += 1;
                    let res = format!("%t{}", *r);
                    *r += 1;
                    let _ = writeln!(
                        out,
                        "  {rv} = call i64 %fnp(ptr %cv, {arg_ty} {aa}, {arg_ty} {ab})"
                    );
                    let _ = writeln!(out, "  {res} = icmp slt i64 {rv}, 0");
                    res
                }
            }
        };

        let mut sd = String::new();

        // 1. sift_down(data, lo, heap_len, root, ...)
        {
            let mut r = 0usize;
            let _ = writeln!(
                sd,
                "define internal void {sift_fn}(ptr{noalias_attr} %data, i64 %lo, i64 %heap_len, i64 %root{extra_sig}) alwaysinline {{"
            );
            let _ = writeln!(sd, "entry:");
            let _ = writeln!(sd, "  %cur_p = alloca i64");
            let _ = writeln!(sd, "  %best_p = alloca i64");
            let _ = writeln!(sd, "  store i64 %root, ptr %cur_p");
            let _ = writeln!(sd, "  br label %loop");
            let _ = writeln!(sd, "loop:");
            let _ = writeln!(sd, "  %cur = load i64, ptr %cur_p");
            let _ = writeln!(sd, "  %c2 = shl i64 %cur, 1");
            let _ = writeln!(sd, "  %child = add i64 %c2, 1");
            let _ = writeln!(sd, "  %has_left = icmp slt i64 %child, %heap_len");
            let _ = writeln!(sd, "  br i1 %has_left, label %chk_r, label %done");
            let _ = writeln!(sd, "chk_r:");
            let _ = writeln!(sd, "  store i64 %child, ptr %best_p");
            let _ = writeln!(sd, "  %right = add i64 %child, 1");
            let _ = writeln!(sd, "  %has_r = icmp slt i64 %right, %heap_len");
            let _ = writeln!(sd, "  br i1 %has_r, label %cmp_ch, label %cmp_par");
            let _ = writeln!(sd, "cmp_ch:");
            let _ = writeln!(sd, "  %lc = add i64 %lo, %child");
            let _ = writeln!(sd, "  %lr = add i64 %lo, %right");
            let lv = emit_ld(&mut sd, &mut r, "%data", "%lc");
            let rv = emit_ld(&mut sd, &mut r, "%data", "%lr");
            let rgt = emit_lt(&mut sd, &mut r, &lv, &rv);
            let _ = writeln!(sd, "  %best_ch = select i1 {rgt}, i64 %right, i64 %child");
            let _ = writeln!(sd, "  store i64 %best_ch, ptr %best_p");
            let _ = writeln!(sd, "  br label %cmp_par");
            let _ = writeln!(sd, "cmp_par:");
            let _ = writeln!(sd, "  %best = load i64, ptr %best_p");
            let _ = writeln!(sd, "  %pidx = add i64 %lo, %cur");
            let _ = writeln!(sd, "  %bidx = add i64 %lo, %best");
            let pv = emit_ld(&mut sd, &mut r, "%data", "%pidx");
            let bv = emit_ld(&mut sd, &mut r, "%data", "%bidx");
            let need = emit_lt(&mut sd, &mut r, &pv, &bv);
            let _ = writeln!(sd, "  br i1 {need}, label %do_sift, label %done");
            let _ = writeln!(sd, "do_sift:");
            emit_st(&mut sd, &mut r, "%data", "%pidx", &bv);
            emit_st(&mut sd, &mut r, "%data", "%bidx", &pv);
            let _ = writeln!(sd, "  store i64 %best, ptr %cur_p");
            let _ = writeln!(sd, "  br label %loop");
            let _ = writeln!(sd, "done:");
            let _ = writeln!(sd, "  ret void");
            let _ = writeln!(sd, "}}\n");
        }

        // 2. heapsort(data, lo, n, ...)
        {
            let mut r = 0usize;
            let _ = writeln!(
                sd,
                "define internal void {heap_fn}(ptr{noalias_attr} %data, i64 %lo, i64 %n{extra_sig}) {{"
            );
            let _ = writeln!(sd, "entry:");
            let _ = writeln!(sd, "  %i_p = alloca i64");
            let _ = writeln!(sd, "  %end_p = alloca i64");
            let _ = writeln!(sd, "  %half = lshr i64 %n, 1");
            let _ = writeln!(sd, "  store i64 %half, ptr %i_p");
            let _ = writeln!(sd, "  br label %build_hdr");
            let _ = writeln!(sd, "build_hdr:");
            let _ = writeln!(sd, "  %bi = load i64, ptr %i_p");
            let _ = writeln!(sd, "  %bmore = icmp sgt i64 %bi, 0");
            let _ = writeln!(sd, "  br i1 %bmore, label %build_bd, label %ext_init");
            let _ = writeln!(sd, "build_bd:");
            let _ = writeln!(sd, "  %bi1 = sub i64 %bi, 1");
            let _ = writeln!(sd, "  store i64 %bi1, ptr %i_p");
            let _ = writeln!(
                sd,
                "  call void {sift_fn}(ptr %data, i64 %lo, i64 %n, i64 %bi1{extra_pass})"
            );
            let _ = writeln!(sd, "  br label %build_hdr");
            let _ = writeln!(sd, "ext_init:");
            let _ = writeln!(sd, "  store i64 %n, ptr %end_p");
            let _ = writeln!(sd, "  br label %ext_hdr");
            let _ = writeln!(sd, "ext_hdr:");
            let _ = writeln!(sd, "  %en = load i64, ptr %end_p");
            let _ = writeln!(sd, "  %emore = icmp sgt i64 %en, 1");
            let _ = writeln!(sd, "  br i1 %emore, label %ext_bd, label %done");
            let _ = writeln!(sd, "ext_bd:");
            let _ = writeln!(sd, "  %en1 = sub i64 %en, 1");
            let _ = writeln!(sd, "  store i64 %en1, ptr %end_p");
            let _ = writeln!(sd, "  %last_i = add i64 %lo, %en1");
            emit_swap(&mut sd, &mut r, "%data", "%lo", "%last_i");
            let _ = writeln!(
                sd,
                "  call void {sift_fn}(ptr %data, i64 %lo, i64 %en1, i64 0{extra_pass})"
            );
            let _ = writeln!(sd, "  br label %ext_hdr");
            let _ = writeln!(sd, "done:");
            let _ = writeln!(sd, "  ret void");
            let _ = writeln!(sd, "}}\n");
        }

        // 3. introsort recursive core with insertion sort <= 24, Tukey ninther
        //    (median-of-3 for len <= 64), branchless BlockQuicksort (BLOCK=64)
        //    with bounds-guarded Hoare tail cleanup, heapsort fallback, and
        //    tail-loop on the larger partition for O(log n) stack depth.
        {
            let mut r = 0usize;
            let emit_med3 = |out: &mut String, r: &mut usize, pfx: &str, a: &str, b: &str, c: &str| {
                let m1a = emit_ld(out, r, "%data", b);
                let m1b = emit_ld(out, r, "%data", a);
                let c1 = emit_lt(out, r, &m1a, &m1b);
                let _ = writeln!(out, "  br i1 {c1}, label %{pfx}_s1, label %{pfx}_c2");
                let _ = writeln!(out, "{pfx}_s1:");
                emit_swap(out, r, "%data", a, b);
                let _ = writeln!(out, "  br label %{pfx}_c2");
                let _ = writeln!(out, "{pfx}_c2:");
                let m2a = emit_ld(out, r, "%data", c);
                let m2b = emit_ld(out, r, "%data", b);
                let c2 = emit_lt(out, r, &m2a, &m2b);
                let _ = writeln!(out, "  br i1 {c2}, label %{pfx}_s2, label %{pfx}_c3");
                let _ = writeln!(out, "{pfx}_s2:");
                emit_swap(out, r, "%data", b, c);
                let _ = writeln!(out, "  br label %{pfx}_c3");
                let _ = writeln!(out, "{pfx}_c3:");
                let m3a = emit_ld(out, r, "%data", b);
                let m3b = emit_ld(out, r, "%data", a);
                let c3 = emit_lt(out, r, &m3a, &m3b);
                let _ = writeln!(out, "  br i1 {c3}, label %{pfx}_s3, label %{pfx}_done");
                let _ = writeln!(out, "{pfx}_s3:");
                emit_swap(out, r, "%data", a, b);
                let _ = writeln!(out, "  br label %{pfx}_done");
                let _ = writeln!(out, "{pfx}_done:");
            };

            let _ = writeln!(
                sd,
                "define internal void {rec_fn}(ptr{noalias_attr} %data, i64 %lo0, i64 %hi0, i64 %depth0{extra_sig}) {{"
            );
            let _ = writeln!(sd, "entry:");
            let _ = writeln!(sd, "  %lo_p = alloca i64");
            let _ = writeln!(sd, "  %hi_p = alloca i64");
            let _ = writeln!(sd, "  %depth_p = alloca i64");
            let _ = writeln!(sd, "  %lp = alloca i64");
            let _ = writeln!(sd, "  %rp = alloca i64");
            let _ = writeln!(sd, "  %ip = alloca i64");
            let _ = writeln!(sd, "  %jp = alloca i64");
            let _ = writeln!(sd, "  %nl_p = alloca i64");
            let _ = writeln!(sd, "  %nr_p = alloca i64");
            let _ = writeln!(sd, "  %sl_p = alloca i64");
            let _ = writeln!(sd, "  %sr_p = alloca i64");
            let _ = writeln!(sd, "  %k_p = alloca i64");
            let _ = writeln!(sd, "  %off_l = alloca [64 x i8]");
            let _ = writeln!(sd, "  %off_r = alloca [64 x i8]");
            let _ = writeln!(sd, "  %ins_i = alloca i64");
            let _ = writeln!(sd, "  %ins_j = alloca i64");
            let _ = writeln!(sd, "  store i64 %lo0, ptr %lo_p");
            let _ = writeln!(sd, "  store i64 %hi0, ptr %hi_p");
            let _ = writeln!(sd, "  store i64 %depth0, ptr %depth_p");
            let _ = writeln!(sd, "  br label %loop_hdr");

            let _ = writeln!(sd, "loop_hdr:");
            let _ = writeln!(sd, "  %lo = load i64, ptr %lo_p");
            let _ = writeln!(sd, "  %hi = load i64, ptr %hi_p");
            let _ = writeln!(sd, "  %depth = load i64, ptr %depth_p");
            let _ = writeln!(sd, "  %len = sub i64 %hi, %lo");
            let _ = writeln!(sd, "  %is_small = icmp sle i64 %len, 24");
            let _ = writeln!(sd, "  br i1 %is_small, label %ins_init, label %chk_depth");

            let _ = writeln!(sd, "ins_init:");
            let _ = writeln!(sd, "  %i0 = add i64 %lo, 1");
            let _ = writeln!(sd, "  store i64 %i0, ptr %ins_i");
            let _ = writeln!(sd, "  br label %ins_hdr");
            let _ = writeln!(sd, "ins_hdr:");
            let _ = writeln!(sd, "  %ii = load i64, ptr %ins_i");
            let _ = writeln!(sd, "  %ic = icmp slt i64 %ii, %hi");
            let _ = writeln!(sd, "  br i1 %ic, label %ins_bd, label %done");
            let _ = writeln!(sd, "ins_bd:");
            let kv = emit_ld(&mut sd, &mut r, "%data", "%ii");
            let _ = writeln!(sd, "  store i64 %ii, ptr %ins_j");
            let _ = writeln!(sd, "  br label %ins_in_hdr");
            let _ = writeln!(sd, "ins_in_hdr:");
            let _ = writeln!(sd, "  %ij = load i64, ptr %ins_j");
            let _ = writeln!(sd, "  %jgt = icmp sgt i64 %ij, %lo");
            let _ = writeln!(sd, "  br i1 %jgt, label %ins_in_cmp, label %ins_put");
            let _ = writeln!(sd, "ins_in_cmp:");
            let _ = writeln!(sd, "  %jm1 = sub i64 %ij, 1");
            let pvv = emit_ld(&mut sd, &mut r, "%data", "%jm1");
            let ilt = emit_lt(&mut sd, &mut r, &kv, &pvv);
            let _ = writeln!(sd, "  br i1 {ilt}, label %ins_shift, label %ins_put");
            let _ = writeln!(sd, "ins_shift:");
            emit_st(&mut sd, &mut r, "%data", "%ij", &pvv);
            let _ = writeln!(sd, "  store i64 %jm1, ptr %ins_j");
            let _ = writeln!(sd, "  br label %ins_in_hdr");
            let _ = writeln!(sd, "ins_put:");
            let _ = writeln!(sd, "  %ij_f = load i64, ptr %ins_j");
            emit_st(&mut sd, &mut r, "%data", "%ij_f", &kv);
            let _ = writeln!(sd, "  %ii1 = add i64 %ii, 1");
            let _ = writeln!(sd, "  store i64 %ii1, ptr %ins_i");
            let _ = writeln!(sd, "  br label %ins_hdr");

            let _ = writeln!(sd, "chk_depth:");
            let _ = writeln!(sd, "  %d0 = icmp sle i64 %depth, 0");
            let _ = writeln!(sd, "  br i1 %d0, label %do_heap, label %part_init");
            let _ = writeln!(sd, "do_heap:");
            let _ = writeln!(
                sd,
                "  call void {heap_fn}(ptr %data, i64 %lo, i64 %len{extra_pass})"
            );
            let _ = writeln!(sd, "  ret void");

            let _ = writeln!(sd, "part_init:");
            let _ = writeln!(sd, "  %depth1 = sub i64 %depth, 1");
            let _ = writeln!(sd, "  %half_l = lshr i64 %len, 1");
            let _ = writeln!(sd, "  %mid = add i64 %lo, %half_l");
            let _ = writeln!(sd, "  %last = sub i64 %hi, 1");

            // Pivot: Tukey ninther for len > 64, median-of-3 otherwise.
            let _ = writeln!(sd, "  %use_n9 = icmp sgt i64 %len, 64");
            let _ = writeln!(sd, "  br i1 %use_n9, label %piv_n9, label %piv_m3");
            let _ = writeln!(sd, "piv_n9:");
            let _ = writeln!(sd, "  %step = lshr i64 %len, 3");
            let _ = writeln!(sd, "  %n_l1 = add i64 %lo, %step");
            let _ = writeln!(sd, "  %n_l2 = add i64 %n_l1, %step");
            let _ = writeln!(sd, "  %n_m0 = sub i64 %mid, %step");
            let _ = writeln!(sd, "  %n_m2 = add i64 %mid, %step");
            let _ = writeln!(sd, "  %n_r1 = sub i64 %last, %step");
            let _ = writeln!(sd, "  %n_r0 = sub i64 %n_r1, %step");
            emit_med3(&mut sd, &mut r, "n1", "%lo", "%n_l1", "%n_l2");
            emit_med3(&mut sd, &mut r, "n2", "%n_m0", "%mid", "%n_m2");
            emit_med3(&mut sd, &mut r, "n3", "%n_r0", "%n_r1", "%last");
            emit_med3(&mut sd, &mut r, "n4", "%n_l1", "%mid", "%n_r1");
            let _ = writeln!(sd, "  br label %piv_done");
            let _ = writeln!(sd, "piv_m3:");
            emit_med3(&mut sd, &mut r, "m3", "%lo", "%mid", "%last");
            let _ = writeln!(sd, "  br label %piv_done");
            let _ = writeln!(sd, "piv_done:");
            let piv = emit_ld(&mut sd, &mut r, "%data", "%mid");
            let _ = writeln!(sd, "  store i64 %lo, ptr %lp");
            let _ = writeln!(sd, "  store i64 %last, ptr %rp");
            let _ = writeln!(sd, "  store i64 0, ptr %nl_p");
            let _ = writeln!(sd, "  store i64 0, ptr %nr_p");
            let _ = writeln!(sd, "  store i64 0, ptr %sl_p");
            let _ = writeln!(sd, "  store i64 0, ptr %sr_p");
            let _ = writeln!(sd, "  br label %blk_hdr");

            // Branchless BlockQuicksort main loop (BLOCK = 64, 4x unrolled fill).
            // Runs while r - l + 1 >= 128 so [l, l+64) and (r-64, r] are disjoint.
            let _ = writeln!(sd, "blk_hdr:");
            let _ = writeln!(sd, "  %bl = load i64, ptr %lp");
            let _ = writeln!(sd, "  %br = load i64, ptr %rp");
            let _ = writeln!(sd, "  %span0 = sub i64 %br, %bl");
            let _ = writeln!(sd, "  %span = add i64 %span0, 1");
            let _ = writeln!(sd, "  %blk_go = icmp sge i64 %span, 128");
            let _ = writeln!(sd, "  br i1 %blk_go, label %blk_chk_l, label %p_tail");

            let _ = writeln!(sd, "blk_chk_l:");
            let _ = writeln!(sd, "  %nl0 = load i64, ptr %nl_p");
            let _ = writeln!(sd, "  %need_l = icmp eq i64 %nl0, 0");
            let _ = writeln!(sd, "  br i1 %need_l, label %bfl_init, label %blk_chk_r");
            let _ = writeln!(sd, "bfl_init:");
            let _ = writeln!(sd, "  store i64 0, ptr %sl_p");
            let _ = writeln!(sd, "  store i64 0, ptr %k_p");
            let _ = writeln!(sd, "  br label %bfl_hdr");
            let _ = writeln!(sd, "bfl_hdr:");
            let _ = writeln!(sd, "  %kl = load i64, ptr %k_p");
            let _ = writeln!(sd, "  %kl_ok = icmp slt i64 %kl, 64");
            let _ = writeln!(sd, "  br i1 %kl_ok, label %bfl_bd, label %blk_chk_r");
            let _ = writeln!(sd, "bfl_bd:");
            let _ = writeln!(sd, "  %kl_b0 = trunc i64 %kl to i8");
            let _ = writeln!(sd, "  %idx_l0 = add i64 %bl, %kl");
            let mut l_vals = Vec::with_capacity(4);
            for u in 0..4 {
                let idx = if u == 0 {
                    "%idx_l0".to_string()
                } else {
                    let name = format!("%idx_l{u}");
                    let _ = writeln!(sd, "  {name} = add i64 %idx_l0, {u}");
                    name
                };
                l_vals.push(emit_ld(&mut sd, &mut r, "%data", &idx));
            }
            let mut l_lts = Vec::with_capacity(4);
            for v in &l_vals {
                l_lts.push(emit_lt(&mut sd, &mut r, v, &piv));
            }
            let mut nl_cur = format!("%t{}", r);
            r += 1;
            let _ = writeln!(sd, "  {nl_cur} = load i64, ptr %nl_p");
            for (u, lt_l) in l_lts.iter().enumerate() {
                let kb = if u == 0 {
                    "%kl_b0".to_string()
                } else {
                    let name = format!("%kl_b{u}");
                    let _ = writeln!(sd, "  {name} = add i8 %kl_b0, {u}");
                    name
                };
                let ge_l = format!("%t{}", r);
                r += 1;
                let inc_l = format!("%t{}", r);
                r += 1;
                let ol_ep = format!("%t{}", r);
                r += 1;
                let nl_nxt = format!("%t{}", r);
                r += 1;
                let _ = writeln!(sd, "  {ge_l} = xor i1 {lt_l}, true");
                let _ = writeln!(sd, "  {inc_l} = zext i1 {ge_l} to i64");
                let _ = writeln!(
                    sd,
                    "  {ol_ep} = getelementptr inbounds [64 x i8], ptr %off_l, i64 0, i64 {nl_cur}"
                );
                let _ = writeln!(sd, "  store i8 {kb}, ptr {ol_ep}");
                let _ = writeln!(sd, "  {nl_nxt} = add i64 {nl_cur}, {inc_l}");
                nl_cur = nl_nxt;
            }
            let _ = writeln!(sd, "  store i64 {nl_cur}, ptr %nl_p");
            let _ = writeln!(sd, "  %kl4 = add i64 %kl, 4");
            let _ = writeln!(sd, "  store i64 %kl4, ptr %k_p");
            let _ = writeln!(sd, "  br label %bfl_hdr");

            let _ = writeln!(sd, "blk_chk_r:");
            let _ = writeln!(sd, "  %nr0 = load i64, ptr %nr_p");
            let _ = writeln!(sd, "  %need_r = icmp eq i64 %nr0, 0");
            let _ = writeln!(sd, "  br i1 %need_r, label %bfr_init, label %blk_swap_init");
            let _ = writeln!(sd, "bfr_init:");
            let _ = writeln!(sd, "  store i64 0, ptr %sr_p");
            let _ = writeln!(sd, "  store i64 0, ptr %k_p");
            let _ = writeln!(sd, "  br label %bfr_hdr");
            let _ = writeln!(sd, "bfr_hdr:");
            let _ = writeln!(sd, "  %kr = load i64, ptr %k_p");
            let _ = writeln!(sd, "  %kr_ok = icmp slt i64 %kr, 64");
            let _ = writeln!(sd, "  br i1 %kr_ok, label %bfr_bd, label %blk_swap_init");
            let _ = writeln!(sd, "bfr_bd:");
            let _ = writeln!(sd, "  %kr_b0 = trunc i64 %kr to i8");
            let _ = writeln!(sd, "  %idx_r0 = sub i64 %br, %kr");
            let mut r_vals = Vec::with_capacity(4);
            for u in 0..4 {
                let idx = if u == 0 {
                    "%idx_r0".to_string()
                } else {
                    let name = format!("%idx_r{u}");
                    let _ = writeln!(sd, "  {name} = sub i64 %idx_r0, {u}");
                    name
                };
                r_vals.push(emit_ld(&mut sd, &mut r, "%data", &idx));
            }
            let mut r_gts = Vec::with_capacity(4);
            for v in &r_vals {
                r_gts.push(emit_lt(&mut sd, &mut r, &piv, v));
            }
            let mut nr_cur = format!("%t{}", r);
            r += 1;
            let _ = writeln!(sd, "  {nr_cur} = load i64, ptr %nr_p");
            for (u, gt_r) in r_gts.iter().enumerate() {
                let kb = if u == 0 {
                    "%kr_b0".to_string()
                } else {
                    let name = format!("%kr_b{u}");
                    let _ = writeln!(sd, "  {name} = add i8 %kr_b0, {u}");
                    name
                };
                let le_r = format!("%t{}", r);
                r += 1;
                let inc_r = format!("%t{}", r);
                r += 1;
                let or_ep = format!("%t{}", r);
                r += 1;
                let nr_nxt = format!("%t{}", r);
                r += 1;
                let _ = writeln!(sd, "  {le_r} = xor i1 {gt_r}, true");
                let _ = writeln!(sd, "  {inc_r} = zext i1 {le_r} to i64");
                let _ = writeln!(
                    sd,
                    "  {or_ep} = getelementptr inbounds [64 x i8], ptr %off_r, i64 0, i64 {nr_cur}"
                );
                let _ = writeln!(sd, "  store i8 {kb}, ptr {or_ep}");
                let _ = writeln!(sd, "  {nr_nxt} = add i64 {nr_cur}, {inc_r}");
                nr_cur = nr_nxt;
            }
            let _ = writeln!(sd, "  store i64 {nr_cur}, ptr %nr_p");
            let _ = writeln!(sd, "  %kr4 = add i64 %kr, 4");
            let _ = writeln!(sd, "  store i64 %kr4, ptr %k_p");
            let _ = writeln!(sd, "  br label %bfr_hdr");

            let _ = writeln!(sd, "blk_swap_init:");
            let _ = writeln!(sd, "  %nl_s = load i64, ptr %nl_p");
            let _ = writeln!(sd, "  %nr_s = load i64, ptr %nr_p");
            let _ = writeln!(sd, "  %sl_s = load i64, ptr %sl_p");
            let _ = writeln!(sd, "  %sr_s = load i64, ptr %sr_p");
            let _ = writeln!(sd, "  %nl_lt_nr = icmp slt i64 %nl_s, %nr_s");
            let _ = writeln!(sd, "  %num = select i1 %nl_lt_nr, i64 %nl_s, i64 %nr_s");
            let _ = writeln!(sd, "  store i64 0, ptr %k_p");
            let _ = writeln!(sd, "  br label %bsw_hdr");
            let _ = writeln!(sd, "bsw_hdr:");
            let _ = writeln!(sd, "  %sk = load i64, ptr %k_p");
            let _ = writeln!(sd, "  %sk_ok = icmp slt i64 %sk, %num");
            let _ = writeln!(sd, "  br i1 %sk_ok, label %bsw_bd, label %blk_adv");
            let _ = writeln!(sd, "bsw_bd:");
            let _ = writeln!(sd, "  %oli = add i64 %sl_s, %sk");
            let _ = writeln!(sd, "  %ori = add i64 %sr_s, %sk");
            let _ = writeln!(sd, "  %olp = getelementptr inbounds [64 x i8], ptr %off_l, i64 0, i64 %oli");
            let _ = writeln!(sd, "  %orp = getelementptr inbounds [64 x i8], ptr %off_r, i64 0, i64 %ori");
            let _ = writeln!(sd, "  %olo_b = load i8, ptr %olp");
            let _ = writeln!(sd, "  %oro_b = load i8, ptr %orp");
            let _ = writeln!(sd, "  %olo = zext i8 %olo_b to i64");
            let _ = writeln!(sd, "  %oro = zext i8 %oro_b to i64");
            let _ = writeln!(sd, "  %swi = add i64 %bl, %olo");
            let _ = writeln!(sd, "  %swj = sub i64 %br, %oro");
            emit_swap(&mut sd, &mut r, "%data", "%swi", "%swj");
            let _ = writeln!(sd, "  %sk1 = add i64 %sk, 1");
            let _ = writeln!(sd, "  store i64 %sk1, ptr %k_p");
            let _ = writeln!(sd, "  br label %bsw_hdr");

            let _ = writeln!(sd, "blk_adv:");
            let _ = writeln!(sd, "  %sl2 = add i64 %sl_s, %num");
            let _ = writeln!(sd, "  %sr2 = add i64 %sr_s, %num");
            let _ = writeln!(sd, "  %nl2 = sub i64 %nl_s, %num");
            let _ = writeln!(sd, "  %nr2 = sub i64 %nr_s, %num");
            let _ = writeln!(sd, "  store i64 %nl2, ptr %nl_p");
            let _ = writeln!(sd, "  store i64 %nr2, ptr %nr_p");
            let _ = writeln!(sd, "  %l_adv = icmp eq i64 %nl2, 0");
            let _ = writeln!(sd, "  %l_stp = select i1 %l_adv, i64 64, i64 0");
            let _ = writeln!(sd, "  %l_nxt = add i64 %bl, %l_stp");
            let _ = writeln!(sd, "  %sl_nxt = select i1 %l_adv, i64 0, i64 %sl2");
            let _ = writeln!(sd, "  store i64 %l_nxt, ptr %lp");
            let _ = writeln!(sd, "  store i64 %sl_nxt, ptr %sl_p");
            let _ = writeln!(sd, "  %r_adv = icmp eq i64 %nr2, 0");
            let _ = writeln!(sd, "  %r_stp = select i1 %r_adv, i64 64, i64 0");
            let _ = writeln!(sd, "  %r_nxt = sub i64 %br, %r_stp");
            let _ = writeln!(sd, "  %sr_nxt = select i1 %r_adv, i64 0, i64 %sr2");
            let _ = writeln!(sd, "  store i64 %r_nxt, ptr %rp");
            let _ = writeln!(sd, "  store i64 %sr_nxt, ptr %sr_p");
            let _ = writeln!(sd, "  br label %blk_hdr");

            // Scalar bounds-guarded Hoare cleanup on remaining [l_bnd, r_bnd].
            let _ = writeln!(sd, "p_tail:");
            let _ = writeln!(sd, "  %l_bnd = load i64, ptr %lp");
            let _ = writeln!(sd, "  %r_bnd = load i64, ptr %rp");
            let _ = writeln!(sd, "  store i64 %l_bnd, ptr %ip");
            let _ = writeln!(sd, "  store i64 %r_bnd, ptr %jp");
            let _ = writeln!(sd, "  br label %p_scan_i");

            let _ = writeln!(sd, "p_scan_i:");
            let _ = writeln!(sd, "  %pi = load i64, ptr %ip");
            let _ = writeln!(sd, "  %pi_ok = icmp sle i64 %pi, %r_bnd");
            let _ = writeln!(sd, "  br i1 %pi_ok, label %p_scan_i_cmp, label %p_scan_j");
            let _ = writeln!(sd, "p_scan_i_cmp:");
            let vi = emit_ld(&mut sd, &mut r, "%data", "%pi");
            let ilt_p = emit_lt(&mut sd, &mut r, &vi, &piv);
            let _ = writeln!(sd, "  br i1 {ilt_p}, label %p_inc_i, label %p_scan_j");
            let _ = writeln!(sd, "p_inc_i:");
            let _ = writeln!(sd, "  %pi1 = add i64 %pi, 1");
            let _ = writeln!(sd, "  store i64 %pi1, ptr %ip");
            let _ = writeln!(sd, "  br label %p_scan_i");

            let _ = writeln!(sd, "p_scan_j:");
            let _ = writeln!(sd, "  %pj = load i64, ptr %jp");
            let _ = writeln!(sd, "  %pj_ok = icmp sge i64 %pj, %l_bnd");
            let _ = writeln!(sd, "  br i1 %pj_ok, label %p_scan_j_cmp, label %p_chk");
            let _ = writeln!(sd, "p_scan_j_cmp:");
            let vj = emit_ld(&mut sd, &mut r, "%data", "%pj");
            let plt_j = emit_lt(&mut sd, &mut r, &piv, &vj);
            let _ = writeln!(sd, "  br i1 {plt_j}, label %p_dec_j, label %p_chk");
            let _ = writeln!(sd, "p_dec_j:");
            let _ = writeln!(sd, "  %pj1 = sub i64 %pj, 1");
            let _ = writeln!(sd, "  store i64 %pj1, ptr %jp");
            let _ = writeln!(sd, "  br label %p_scan_j");

            let _ = writeln!(sd, "p_chk:");
            let _ = writeln!(sd, "  %ci = load i64, ptr %ip");
            let _ = writeln!(sd, "  %cj = load i64, ptr %jp");
            let _ = writeln!(sd, "  %ilej = icmp sle i64 %ci, %cj");
            let _ = writeln!(sd, "  br i1 %ilej, label %p_swap_chk, label %p_split");
            let _ = writeln!(sd, "p_swap_chk:");
            let _ = writeln!(sd, "  %iltj = icmp slt i64 %ci, %cj");
            let _ = writeln!(sd, "  br i1 %iltj, label %p_do_swap, label %p_step");
            let _ = writeln!(sd, "p_do_swap:");
            emit_swap(&mut sd, &mut r, "%data", "%ci", "%cj");
            let _ = writeln!(sd, "  br label %p_step");
            let _ = writeln!(sd, "p_step:");
            let _ = writeln!(sd, "  %ni = add i64 %ci, 1");
            let _ = writeln!(sd, "  %nj = sub i64 %cj, 1");
            let _ = writeln!(sd, "  store i64 %ni, ptr %ip");
            let _ = writeln!(sd, "  store i64 %nj, ptr %jp");
            let _ = writeln!(sd, "  br label %p_scan_i");

            let _ = writeln!(sd, "p_split:");
            let _ = writeln!(sd, "  %rlo = load i64, ptr %ip");
            let _ = writeln!(sd, "  %jfin = load i64, ptr %jp");
            let _ = writeln!(sd, "  %lhi = add i64 %jfin, 1");
            let _ = writeln!(sd, "  %llen = sub i64 %lhi, %lo");
            let _ = writeln!(sd, "  %rlen = sub i64 %hi, %rlo");
            let _ = writeln!(sd, "  %l_smaller = icmp slt i64 %llen, %rlen");
            let _ = writeln!(sd, "  br i1 %l_smaller, label %rec_left, label %rec_right");

            let _ = writeln!(sd, "rec_left:");
            let _ = writeln!(sd, "  %l_gt1 = icmp sgt i64 %llen, 1");
            let _ = writeln!(sd, "  br i1 %l_gt1, label %rec_left_call, label %tail_right");
            let _ = writeln!(sd, "rec_left_call:");
            let _ = writeln!(
                sd,
                "  call void {rec_fn}(ptr %data, i64 %lo, i64 %lhi, i64 %depth1{extra_pass})"
            );
            let _ = writeln!(sd, "  br label %tail_right");
            let _ = writeln!(sd, "tail_right:");
            let _ = writeln!(sd, "  store i64 %rlo, ptr %lo_p");
            let _ = writeln!(sd, "  store i64 %depth1, ptr %depth_p");
            let _ = writeln!(sd, "  br label %loop_hdr");

            let _ = writeln!(sd, "rec_right:");
            let _ = writeln!(sd, "  %r_gt1 = icmp sgt i64 %rlen, 1");
            let _ = writeln!(sd, "  br i1 %r_gt1, label %rec_right_call, label %tail_left");
            let _ = writeln!(sd, "rec_right_call:");
            let _ = writeln!(
                sd,
                "  call void {rec_fn}(ptr %data, i64 %rlo, i64 %hi, i64 %depth1{extra_pass})"
            );
            let _ = writeln!(sd, "  br label %tail_left");
            let _ = writeln!(sd, "tail_left:");
            let _ = writeln!(sd, "  store i64 %lhi, ptr %hi_p");
            let _ = writeln!(sd, "  store i64 %depth1, ptr %depth_p");
            let _ = writeln!(sd, "  br label %loop_hdr");

            let _ = writeln!(sd, "done:");
            let _ = writeln!(sd, "  ret void");
            let _ = writeln!(sd, "}}\n");
        }

        // 4. Entrypoint wrapper computing depth limit = 2 * (63 - ctlz(len)).
        {
            let _ = writeln!(
                sd,
                "define internal void {sort_fn}(ptr{noalias_attr} %data, i64 %len{extra_sig}) {{"
            );
            let _ = writeln!(sd, "entry:");
            let _ = writeln!(sd, "  %gt1 = icmp sgt i64 %len, 1");
            let _ = writeln!(sd, "  br i1 %gt1, label %go, label %done");
            let _ = writeln!(sd, "go:");
            let _ = writeln!(sd, "  %lz = call i64 @llvm.ctlz.i64(i64 %len, i1 true)");
            let _ = writeln!(sd, "  %lg = sub i64 63, %lz");
            let _ = writeln!(sd, "  %depth = shl i64 %lg, 1");
            let _ = writeln!(
                sd,
                "  call void {rec_fn}(ptr %data, i64 0, i64 %len, i64 %depth{extra_pass})"
            );
            let _ = writeln!(sd, "  br label %done");
            let _ = writeln!(sd, "done:");
            let _ = writeln!(sd, "  ret void");
            let _ = writeln!(sd, "}}\n");
        }

        self.defs.push_str(&sd);

        let target = if is_sorted {
            let len_v = self.reg();
            let cp = self.reg();
            let _ = writeln!(self.body, "  {len_v} = call i64 @cune_arr_len(ptr {obj_v})");
            let _ = writeln!(
                self.body,
                "  {cp} = call ptr @cune_arr_slice(ptr {obj_v}, i64 0, i64 {len_v})"
            );
            if free_temp_arr {
                let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})");
            }
            cp
        } else {
            obj_v.to_string()
        };

        let tb_data = self.tbaa_arr_md(0);
        let tb_len = self.tbaa_arr_md(1);
        let tb_iter = self.tbaa_arr_md(2);
        let lp = self.likely_prof_meta();
        let iter_chk_l = self.lbl("srt_iter_chk");
        let iter_panic_l = self.lbl("srt_iter_panic");
        let go_l = self.lbl("srt_go");
        let run_l = self.lbl("srt_run");
        let done_l = self.lbl("srt_done");

        let is_null = self.reg();
        let _ = writeln!(self.body, "  {is_null} = icmp eq ptr {target}, null");
        let _ = writeln!(self.body, "  br i1 {is_null}, label %{done_l}, label %{iter_chk_l}");
        let _ = writeln!(self.body, "{iter_chk_l}:");
        let itp = self.reg();
        let itv = self.reg();
        let no_it = self.reg();
        let _ = writeln!(self.body, "  {itp} = getelementptr inbounds i8, ptr {target}, i64 28");
        let _ = writeln!(self.body, "  {itv} = load i32, ptr {itp}{tb_iter}");
        let _ = writeln!(self.body, "  {no_it} = icmp eq i32 {itv}, 0");
        let _ = writeln!(self.body, "  br i1 {no_it}, label %{go_l}, label %{iter_panic_l}{lp}");
        let _ = writeln!(self.body, "{iter_panic_l}:");
        let iter_msg = self.emit_str_ptr("cannot mutate collection while iterating");
        let _ = writeln!(self.body, "  call void @cune_panic(ptr {iter_msg})");
        let _ = writeln!(self.body, "  unreachable");
        let _ = writeln!(self.body, "{go_l}:");
        let lenp = self.reg();
        let lenv = self.reg();
        let len_gt1 = self.reg();
        let _ = writeln!(self.body, "  {lenp} = getelementptr inbounds i8, ptr {target}, i64 8");
        let _ = writeln!(self.body, "  {lenv} = load i64, ptr {lenp}{tb_len}");
        let _ = writeln!(self.body, "  {len_gt1} = icmp sgt i64 {lenv}, 1");
        let _ = writeln!(self.body, "  br i1 {len_gt1}, label %{run_l}, label %{done_l}");
        let _ = writeln!(self.body, "{run_l}:");
        let datap = self.reg();
        let it_inc = self.reg();
        let _ = writeln!(self.body, "  {datap} = load ptr, ptr {target}{tb_data}");
        let _ = writeln!(self.body, "  {it_inc} = add i32 {itv}, 1");
        let _ = writeln!(self.body, "  store i32 {it_inc}, ptr {itp}{tb_iter}");
        let _ = writeln!(
            self.body,
            "  call void {sort_fn}(ptr {datap}, i64 {lenv}{caller_extra})"
        );
        let _ = writeln!(self.body, "  store i32 {itv}, ptr {itp}{tb_iter}");
        let _ = writeln!(self.body, "  br label %{done_l}");
        let _ = writeln!(self.body, "{done_l}:");
        if let Some(cv) = release_cv {
            let _ = writeln!(self.body, "  call void @cune_release(ptr {cv})");
        }
        if is_sorted {
            Some(target)
        } else {
            Some("0".into())
        }
    }

    pub(super) fn emit_call(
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
            if name == "format" && !args.is_empty() {
                return self.emit_format_call(args);
            }
            if name == "assert" && (args.len() == 1 || args.len() == 2) {
                let cond = self.emit_expr(&args[0].value, Some(&LTy::Bool));
                let msg = if let Some(ma) = args.get(1) {
                    self.emit_expr(&ma.value, Some(&LTy::Str))
                } else {
                    self.emit_str_ptr("assertion failed")
                };
                let _ = writeln!(self.body, "  call void @cune_assert(i1 zeroext {cond}, ptr {msg})");
                return "0".into();
            }
            if name == "eprint" && args.len() == 1 {
                let a = &args[0].value;
                let ty = self.infer_raw_lty(a);
                let av = self.emit_expr(a, None);
                if ty == LTy::Str || ty == LTy::Path {
                    let _ = writeln!(self.body, "  call void @cune_eprintln(ptr {av})");
                } else {
                    let mut tmp = String::new();
                    let s = self.fmt_value_into(&mut tmp, &av, &ty, false);
                    self.body.push_str(&tmp);
                    let _ = writeln!(self.body, "  call void @cune_eprintln(ptr {s})");
                    self.release_fresh_format_temp(a, &av, &ty);
                }
                return "0".into();
            }
            if name == "print" && args.len() == 1 {
                let a = &args[0].value;
                let ty = self.infer_raw_lty(a);
                let av = self.emit_expr(a, None);
                match ty {
                    LTy::Int => { let _ = writeln!(self.body, "  call void @cune_println_int(i64 {av})"); }
                    LTy::Float => { let _ = writeln!(self.body, "  call void @cune_println_float(double {av})"); }
                    LTy::Bool => { let _ = writeln!(self.body, "  call void @cune_println_bool(i1 zeroext {av})"); }
                    LTy::Str | LTy::Path => { let _ = writeln!(self.body, "  call void @cune_println_str(ptr {av})"); }
                    LTy::Enum(en) => {
                        let s = self.reg();
                        let _ = writeln!(self.body, "  {s} = call ptr @{en}_name(i32 {av})");
                        let _ = writeln!(self.body, "  call void @cune_println_str(ptr {s})");
                    }
                    LTy::Class(cn) => {
                        let s = self.reg();
                        let _ = writeln!(self.body, "  {s} = call ptr @{cn}_debug(ptr {av})");
                        let _ = writeln!(self.body, "  call void @cune_println_str(ptr {s})");
                    }
                    LTy::Fn { .. } => {
                        let s = self.emit_str_ptr("<fun>");
                        let _ = writeln!(self.body, "  call void @cune_println_str(ptr {s})");
                    }
                    _ => {
                        let mut tmp = String::new();
                        let s = self.fmt_value_into(&mut tmp, &av, &ty, false);
                        self.body.push_str(&tmp);
                        let _ = writeln!(self.body, "  call void @cune_println_str(ptr {s})");
                        self.release_fresh_format_temp(a, &av, &ty);
                    }
                }
                return "0".into();
            }
            if name == "str" && args.len() == 1 {
                let a = &args[0].value;
                let ty = self.infer_raw_lty(a);
                let av = self.emit_expr(a, None);
                if ty == LTy::Str {
                    return av;
                }
                let mut tmp = String::new();
                let r = self.fmt_value_into(&mut tmp, &av, &ty, false);
                self.body.push_str(&tmp);
                // A fresh temporary collection passed to str(...) is not bound to
                // any variable, so release it right after formatting.
                self.release_fresh_format_temp(a, &av, &ty);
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
            if name == "Path" && args.len() == 1 {
                return self.emit_expr(&args[0].value, Some(&LTy::Str));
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
            if name == "spawn" && args.len() == 3 {
                if let Expr::Ident(fn_name, _) = &args[0].value {
                    let ch1 = self.emit_expr(&args[1].value, None);
                    let ch2 = self.emit_expr(&args[2].value, None);
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_spawn_chan2(ptr @{fn_name}, ptr {ch1}, ptr {ch2})");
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
                            && Self::is_owned_temp_arg_ty(&pt);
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
                self.emit_release_temp_args(temp_args);
                return ret_val;
            }
            return "0".into();
        }

        if let Expr::Field { object, field, .. } = callee {
            if let Expr::Ident(mod_name, _) = object.as_ref() {
                if self.lookup_slot(mod_name).is_none() {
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
                        let mc = match hint {
                            Some(LTy::Map(k, v)) => Self::map_new_call(k, v),
                            _ => "call ptr @cune_map_new(i64 8)".into(),
                        };
                        let _ = writeln!(self.body, "  {r} = {mc}");
                        return r;
                    }
                    ("math", fn_name) => {
                        let emit_f64 = |cg: &mut Self, e: &Expr| -> String {
                            let ty = cg.infer_lty(e);
                            let v = cg.emit_expr(e, if ty == LTy::Int { Some(&LTy::Int) } else { Some(&LTy::Float) });
                            if ty == LTy::Int {
                                let fv = cg.reg();
                                let _ = writeln!(cg.body, "  {fv} = sitofp i64 {v} to double");
                                fv
                            } else {
                                v
                            }
                        };
                        match fn_name {
                            "pi" => return format!("{:.17e}", std::f64::consts::PI),
                            "e" => return format!("{:.17e}", std::f64::consts::E),
                            "tau" => return format!("{:.17e}", std::f64::consts::TAU),
                            "abs" | "sign" if args.len() == 1 => {
                                let t = self.infer_lty(&args[0].value);
                                let v = self.emit_expr(&args[0].value, Some(&t));
                                let r = self.reg();
                                if t == LTy::Float {
                                    let cf = if fn_name == "abs" { "llvm.fabs.f64" } else { "cune_math_sign_float" };
                                    let _ = writeln!(self.body, "  {r} = call double @{cf}(double {v})");
                                } else if fn_name == "abs" {
                                    let neg = self.reg();
                                    let is_neg = self.reg();
                                    let _ = writeln!(self.body, "  {neg} = sub i64 0, {v}");
                                    let _ = writeln!(self.body, "  {is_neg} = icmp slt i64 {v}, 0");
                                    let _ = writeln!(self.body, "  {r} = select i1 {is_neg}, i64 {neg}, i64 {v}");
                                } else {
                                    let gt = self.reg();
                                    let lt = self.reg();
                                    let p = self.reg();
                                    let n = self.reg();
                                    let _ = writeln!(self.body, "  {gt} = icmp sgt i64 {v}, 0");
                                    let _ = writeln!(self.body, "  {lt} = icmp slt i64 {v}, 0");
                                    let _ = writeln!(self.body, "  {p} = zext i1 {gt} to i64");
                                    let _ = writeln!(self.body, "  {n} = zext i1 {lt} to i64");
                                    let _ = writeln!(self.body, "  {r} = sub i64 {p}, {n}");
                                }
                                return r;
                            }
                            "min" | "max" if args.len() == 2 => {
                                let t0 = self.infer_lty(&args[0].value);
                                let t1 = self.infer_lty(&args[1].value);
                                let is_f = t0 == LTy::Float || t1 == LTy::Float;
                                let r = self.reg();
                                if is_f {
                                    let a = emit_f64(self, &args[0].value);
                                    let b = emit_f64(self, &args[1].value);
                                    let cf = if fn_name == "min" { "llvm.minnum.f64" } else { "llvm.maxnum.f64" };
                                    let _ = writeln!(self.body, "  {r} = call double @{cf}(double {a}, double {b})");
                                } else {
                                    let a = self.emit_expr(&args[0].value, Some(&LTy::Int));
                                    let b = self.emit_expr(&args[1].value, Some(&LTy::Int));
                                    let cmp = self.reg();
                                    let pred = if fn_name == "min" { "slt" } else { "sgt" };
                                    let _ = writeln!(self.body, "  {cmp} = icmp {pred} i64 {a}, {b}");
                                    let _ = writeln!(self.body, "  {r} = select i1 {cmp}, i64 {a}, i64 {b}");
                                }
                                return r;
                            }
                            "clamp" if args.len() == 3 => {
                                let is_f = args.iter().any(|a| self.infer_lty(&a.value) == LTy::Float);
                                let r = self.reg();
                                if is_f {
                                    let x = emit_f64(self, &args[0].value);
                                    let lo = emit_f64(self, &args[1].value);
                                    let hi = emit_f64(self, &args[2].value);
                                    let u1 = self.reg();
                                    let u2 = self.reg();
                                    let u3 = self.reg();
                                    let u12 = self.reg();
                                    let any_nan = self.reg();
                                    let ord = self.reg();
                                    let a = self.reg();
                                    let b = self.reg();
                                    let t = self.reg();
                                    let clamped = self.reg();
                                    let _ = writeln!(self.body, "  {u1} = fcmp uno double {x}, {x}");
                                    let _ = writeln!(self.body, "  {u2} = fcmp uno double {lo}, {lo}");
                                    let _ = writeln!(self.body, "  {u3} = fcmp uno double {hi}, {hi}");
                                    let _ = writeln!(self.body, "  {u12} = or i1 {u1}, {u2}");
                                    let _ = writeln!(self.body, "  {any_nan} = or i1 {u12}, {u3}");
                                    let _ = writeln!(self.body, "  {ord} = fcmp ole double {lo}, {hi}");
                                    let _ = writeln!(self.body, "  {a} = select i1 {ord}, double {lo}, double {hi}");
                                    let _ = writeln!(self.body, "  {b} = select i1 {ord}, double {hi}, double {lo}");
                                    let _ = writeln!(self.body, "  {t} = call double @llvm.maxnum.f64(double {x}, double {a})");
                                    let _ = writeln!(self.body, "  {clamped} = call double @llvm.minnum.f64(double {t}, double {b})");
                                    let _ = writeln!(self.body, "  {r} = select i1 {any_nan}, double 0x7FF8000000000000, double {clamped}");
                                } else {
                                    let x = self.emit_expr(&args[0].value, Some(&LTy::Int));
                                    let lo = self.emit_expr(&args[1].value, Some(&LTy::Int));
                                    let hi = self.emit_expr(&args[2].value, Some(&LTy::Int));
                                    let ord = self.reg();
                                    let a = self.reg();
                                    let b = self.reg();
                                    let c1 = self.reg();
                                    let t = self.reg();
                                    let c2 = self.reg();
                                    let _ = writeln!(self.body, "  {ord} = icmp sle i64 {lo}, {hi}");
                                    let _ = writeln!(self.body, "  {a} = select i1 {ord}, i64 {lo}, i64 {hi}");
                                    let _ = writeln!(self.body, "  {b} = select i1 {ord}, i64 {hi}, i64 {lo}");
                                    let _ = writeln!(self.body, "  {c1} = icmp slt i64 {x}, {a}");
                                    let _ = writeln!(self.body, "  {t} = select i1 {c1}, i64 {a}, i64 {x}");
                                    let _ = writeln!(self.body, "  {c2} = icmp sgt i64 {t}, {b}");
                                    let _ = writeln!(self.body, "  {r} = select i1 {c2}, i64 {b}, i64 {t}");
                                }
                                return r;
                            }
                            "sqrt" | "floor" | "ceil" | "round" | "sin" | "cos" | "tan" | "log"
                            | "exp" | "log2" | "log10" | "asin" | "acos" | "atan" | "trunc"
                            | "deg" | "rad" if args.len() == 1 => {
                                let x = emit_f64(self, &args[0].value);
                                let r = self.reg();
                                let target = match fn_name {
                                    "sqrt" => "llvm.sqrt.f64",
                                    "floor" => "llvm.floor.f64",
                                    "ceil" => "llvm.ceil.f64",
                                    "round" => "llvm.round.f64",
                                    "trunc" => "llvm.trunc.f64",
                                    "exp" => "llvm.exp.f64",
                                    "log" => "llvm.log.f64",
                                    "log2" => "llvm.log2.f64",
                                    "log10" => "llvm.log10.f64",
                                    "sin" => "llvm.sin.f64",
                                    "cos" => "llvm.cos.f64",
                                    _ => {
                                        let _ = writeln!(self.body, "  {r} = call double @cune_math_{fn_name}(double {x})");
                                        return r;
                                    }
                                };
                                let _ = writeln!(self.body, "  {r} = call double @{target}(double {x})");
                                return r;
                            }
                            "pow" | "atan2" | "hypot" if args.len() == 2 => {
                                let x = emit_f64(self, &args[0].value);
                                let y = emit_f64(self, &args[1].value);
                                let r = self.reg();
                                if fn_name == "pow" {
                                    let _ = writeln!(self.body, "  {r} = call double @llvm.pow.f64(double {x}, double {y})");
                                } else {
                                    let _ = writeln!(self.body, "  {r} = call double @cune_math_{fn_name}(double {x}, double {y})");
                                }
                                return r;
                            }
                            _ => return "0".into(),
                        }
                    }
                    ("Channel", "new") => {
                        let cap = if args.len() == 1 {
                            Some(self.emit_expr(&args[0].value, Some(&LTy::Int)))
                        } else {
                            None
                        };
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
                        if let Some(c) = cap {
                            let _ = writeln!(self.body, "  call void @cune_chan_set_capacity(ptr {r}, i64 {c})");
                        }
                        return r;
                    }
                    ("fs", "exists") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @cune_fs_exists(ptr {p})");
                        return r;
                    }
                    ("fs", "isDir") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @cune_fs_is_dir(ptr {p})");
                        return r;
                    }
                    ("fs", "isFile") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @cune_fs_is_file(ptr {p})");
                        return r;
                    }
                    ("fs", "write") | ("fs", "writeText") if args.len() == 2 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let c = self.emit_expr(&args[1].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call %CuneUnitRes @cune_fs_write(ptr {p}, ptr {c})");
                        return r;
                    }
                    ("fs", "append") | ("fs", "appendText") if args.len() == 2 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let c = self.emit_expr(&args[1].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call %CuneUnitRes @cune_fs_append(ptr {p}, ptr {c})");
                        return r;
                    }
                    ("fs", "copy") if args.len() == 2 => {
                        let s = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let d = self.emit_expr(&args[1].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call %CuneUnitRes @cune_fs_copy(ptr {s}, ptr {d})");
                        return r;
                    }
                    ("fs", "rename") if args.len() == 2 => {
                        let s = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let d = self.emit_expr(&args[1].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call %CuneUnitRes @cune_fs_rename(ptr {s}, ptr {d})");
                        return r;
                    }
                    ("fs", "remove") | ("fs", "removeAll") | ("fs", "mkdir") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let cf = match field.as_str() {
                            "remove" => "cune_fs_remove",
                            "removeAll" => "cune_fs_remove_all",
                            _ => "cune_fs_mkdir",
                        };
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call %CuneUnitRes @{cf}(ptr {p})");
                        return r;
                    }
                    ("fs", "size") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let okp = self.reg();
                        let errp = self.reg();
                        let v = self.reg();
                        let ok = self.reg();
                        let err = self.reg();
                        let e = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let r3 = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  {errp} = alloca ptr");
                        let _ = writeln!(self.body, "  store ptr null, ptr {errp}");
                        let _ = writeln!(self.body, "  {v} = call i64 @cune_fs_size_raw(ptr {p}, ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_i64 zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_i64 {r1}, i64 {v}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_i64 {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("fs", "forEachLine") if args.len() == 2 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let cb_ptr = if let Expr::Lambda {
                            params,
                            ret,
                            ret_fallible,
                            body,
                            is_expr,
                            ..
                        } = &args[1].value
                        {
                            self.emit_closure_expr_with_ctx(
                                params, ret.as_ref(), *ret_fallible, body, *is_expr, true, "%env",
                            )
                        } else {
                            self.emit_expr(&args[1].value, None)
                        };
                        let ctx_ptr = self.raw_cb_ctx.take().unwrap_or_else(|| "null".to_string());
                        let okp = self.reg();
                        let errp = self.reg();
                        let ok = self.reg();
                        let err = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  {errp} = alloca ptr");
                        let _ = writeln!(self.body, "  store ptr null, ptr {errp}");
                        let _ = writeln!(self.body, "  call void @cune_io_foreach_line_raw(ptr {p}, ptr {cb_ptr}, ptr {ctx_ptr}, ptr {okp}, ptr {errp})");
                        if ctx_ptr != "null" {
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {ctx_ptr})");
                        }
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneUnitRes zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneUnitRes {r1}, ptr {err}, 1");
                        return r2;
                    }
                    ("fs", "listDir") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let okp = self.reg();
                        let errp = self.reg();
                        let v = self.reg();
                        let ok = self.reg();
                        let err = self.reg();
                        let e = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let r3 = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  {errp} = alloca ptr");
                        let _ = writeln!(self.body, "  store ptr null, ptr {errp}");
                        let _ = writeln!(self.body, "  {v} = call ptr @cune_fs_list_dir_raw(ptr {p}, ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {v}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("sys", "cwd") => {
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
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_sys_cwd_raw(ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {s}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("sys", "chdir") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call %CuneUnitRes @cune_sys_chdir(ptr {p})");
                        return r;
                    }
                    ("sys", "home") => {
                        let hp = self.reg();
                        let v = self.reg();
                        let has = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let _ = writeln!(self.body, "  {hp} = alloca i1");
                        let _ = writeln!(self.body, "  {v} = call ptr @cune_sys_home_raw(ptr {hp})");
                        let _ = writeln!(self.body, "  {has} = load i1, ptr {hp}");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneOpt_ptr zeroinitializer, i1 {has}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneOpt_ptr {r1}, ptr {v}, 1");
                        return r2;
                    }
                    ("sys", "platform") => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_sys_platform()");
                        return r;
                    }
                    ("sys", "arch") => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_sys_arch()");
                        return r;
                    }
                    ("sys", "pid") => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_sys_pid()");
                        return r;
                    }
                    ("sys", "exec") if args.len() == 2 => {
                        let cmd = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let av = self.emit_expr(&args[1].value, None);
                        let okp = self.reg();
                        let errp = self.reg();
                        let code = self.reg();
                        let ok = self.reg();
                        let err = self.reg();
                        let e = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let r3 = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  {errp} = alloca ptr");
                        let _ = writeln!(self.body, "  store ptr null, ptr {errp}");
                        let _ = writeln!(self.body, "  {code} = call i64 @cune_sys_exec_raw(ptr {cmd}, ptr {av}, ptr {okp}, ptr {errp})");
                        if !Self::is_borrowed_class_expr(&args[1].value) {
                            let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {av})");
                        }
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_i64 zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_i64 {r1}, i64 {code}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_i64 {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("sys", "capture") if args.len() == 2 => {
                        let cmd = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let av = self.emit_expr(&args[1].value, None);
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
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_sys_capture_raw(ptr {cmd}, ptr {av}, ptr {okp}, ptr {errp})");
                        if !Self::is_borrowed_class_expr(&args[1].value) {
                            let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {av})");
                        }
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {s}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("io", "readBytes") => {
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
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_io_read_all_bytes_raw(ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {s}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("io", "readAll") => {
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
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_io_read_all_raw(ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {s}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("io", "write") | ("io", "writeln") | ("io", "ewrite") if args.len() == 1 => {
                        let s = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let cf = match field.as_str() {
                            "write" => "cune_io_write",
                            "writeln" => "cune_io_writeln",
                            _ => "cune_io_ewrite",
                        };
                        let _ = writeln!(self.body, "  call void @{cf}(ptr {s})");
                        return "0".into();
                    }
                    ("io", "writeBytes") if args.len() == 1 => {
                        let a = self.emit_expr(&args[0].value, Some(&LTy::Array(Box::new(LTy::Int))));
                        let _ = writeln!(self.body, "  call void @cune_io_write_bytes(ptr {a})");
                        if Self::is_fresh_arr_expr(&args[0].value) {
                            let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {a})");
                        }
                        return "0".into();
                    }
                    ("io", "flush") => {
                        let _ = writeln!(self.body, "  call void @cune_io_flush()");
                        return "0".into();
                    }
                    ("time", "nowMs") => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_time_now_ms()");
                        return r;
                    }
                    ("time", "nowSecs") => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_time_now_secs()");
                        return r;
                    }
                    ("time", "monotonicNs") => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_time_monotonic_ns()");
                        return r;
                    }
                    ("time", "sleepMs") if args.len() == 1 => {
                        let ms = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  call void @cune_time_sleep_ms(i64 {ms})");
                        return "0".into();
                    }
                    ("rand", "seed") if args.len() == 1 => {
                        let s = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  call void @cune_rand_seed(i64 {s})");
                        return "0".into();
                    }
                    ("rand", "int") if args.len() == 2 => {
                        let lo = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let hi = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_rand_int(i64 {lo}, i64 {hi})");
                        return r;
                    }
                    ("rand", "float") => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call double @cune_rand_float()");
                        return r;
                    }
                    ("rand", "bool") => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @cune_rand_bool()");
                        return r;
                    }
                    ("ffi", "alloc") if args.len() == 1 => {
                        let n = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_ffi_alloc(i64 {n})");
                        return r;
                    }
                    ("ffi", "free") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  call void @cune_ffi_free(i64 {p})");
                        return "0".into();
                    }
                    ("ffi", "readU8") | ("ffi", "readI32") | ("ffi", "readU32") | ("ffi", "readI64") if args.len() == 2 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let o = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let cf = match field.as_str() {
                            "readU8" => "cune_ffi_read_u8",
                            "readI32" => "cune_ffi_read_i32",
                            "readU32" => "cune_ffi_read_u32",
                            _ => "cune_ffi_read_i64",
                        };
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @{cf}(i64 {p}, i64 {o})");
                        return r;
                    }
                    ("ffi", "writeU8") | ("ffi", "writeI32") | ("ffi", "writeU32") | ("ffi", "writeI64") if args.len() == 3 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let o = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let v = self.emit_expr(&args[2].value, Some(&LTy::Int));
                        let cf = match field.as_str() {
                            "writeU8" => "cune_ffi_write_u8",
                            "writeI32" => "cune_ffi_write_i32",
                            "writeU32" => "cune_ffi_write_u32",
                            _ => "cune_ffi_write_i64",
                        };
                        let _ = writeln!(self.body, "  call void @{cf}(i64 {p}, i64 {o}, i64 {v})");
                        return "0".into();
                    }
                    ("ffi", "readF32") | ("ffi", "readF64") if args.len() == 2 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let o = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let cf = if field == "readF32" { "cune_ffi_read_f32" } else { "cune_ffi_read_f64" };
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call double @{cf}(i64 {p}, i64 {o})");
                        return r;
                    }
                    ("ffi", "writeF32") | ("ffi", "writeF64") if args.len() == 3 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let o = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let t = self.infer_lty(&args[2].value);
                        let raw = self.emit_expr(&args[2].value, Some(&LTy::Float));
                        let v = if t == LTy::Int {
                            let fv = self.reg();
                            let _ = writeln!(self.body, "  {fv} = sitofp i64 {raw} to double");
                            fv
                        } else {
                            raw
                        };
                        let cf = if field == "writeF32" { "cune_ffi_write_f32" } else { "cune_ffi_write_f64" };
                        let _ = writeln!(self.body, "  call void @{cf}(i64 {p}, i64 {o}, double {v})");
                        return "0".into();
                    }
                    ("ffi", "readCStr") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_ffi_read_cstr(i64 {p})");
                        return r;
                    }
                    ("ffi", "writeF64Buf") if args.len() == 2 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let av = self.emit_expr(&args[1].value, None);
                        let _ = writeln!(self.body, "  call void @cune_ffi_write_f64_buf(i64 {p}, ptr {av})");
                        if !Self::is_borrowed_class_expr(&args[1].value) {
                            let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {av})");
                        }
                        return "0".into();
                    }
                    ("ffi", "readF64Buf") if args.len() == 2 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let n = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_ffi_read_f64_buf(i64 {p}, i64 {n})");
                        return r;
                    }
                    ("ffi", "writeU32Buf") if args.len() == 2 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let av = self.emit_expr(&args[1].value, None);
                        let _ = writeln!(self.body, "  call void @cune_ffi_write_u32_buf(i64 {p}, ptr {av})");
                        if !Self::is_borrowed_class_expr(&args[1].value) {
                            let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {av})");
                        }
                        return "0".into();
                    }
                    ("ffi", "sym") if args.len() == 2 => {
                        let lib = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let sym = self.emit_expr(&args[1].value, Some(&LTy::Str));
                        let okp = self.reg();
                        let errp = self.reg();
                        let v = self.reg();
                        let ok = self.reg();
                        let err = self.reg();
                        let e = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let r3 = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  {errp} = alloca ptr");
                        let _ = writeln!(self.body, "  store ptr null, ptr {errp}");
                        let _ = writeln!(self.body, "  {v} = call i64 @cune_ffi_sym_raw(ptr {lib}, ptr {sym}, ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_i64 zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_i64 {r1}, i64 {v}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_i64 {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("Bytes", "new") if args.is_empty() => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_new(i64 1)");
                        return r;
                    }
                    ("Bytes", "withCap") if args.len() == 1 => {
                        let nv = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_new(i64 1)");
                        let _ = writeln!(self.body, "  call void @cune_arr_reserve(ptr {r}, i64 {nv})");
                        return r;
                    }
                    ("path", "join") if args.len() == 2 => {
                        let a = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let b = self.emit_expr(&args[1].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_path_join(ptr {a}, ptr {b})");
                        return r;
                    }
                    ("path", "dirname") | ("path", "basename") | ("path", "stem") | ("path", "ext") | ("path", "normalize") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_path_{field}(ptr {p})");
                        return r;
                    }
                    ("path", "isAbs") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i1 @cune_path_is_abs(ptr {p})");
                        return r;
                    }
                    ("path", "abs") if args.len() == 1 => {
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
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_path_abs_raw(ptr {p}, ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {s}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("fs", "lines") if args.len() == 1 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let okp = self.reg();
                        let errp = self.reg();
                        let s = self.reg();
                        let ok = self.reg();
                        let err = self.reg();
                        let rp = self.reg();
                        let tl = self.lbl("fsl_ok");
                        let fl = self.lbl("fsl_err");
                        let dl = self.lbl("fsl_done");
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  {errp} = alloca ptr");
                        let _ = writeln!(self.body, "  store ptr null, ptr {errp}");
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_fs_read_raw(ptr {p}, ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {rp} = alloca %CuneRes_ptr");
                        let _ = writeln!(self.body, "  br i1 {ok}, label %{tl}, label %{fl}");
                        let _ = writeln!(self.body, "{tl}:");
                        let arr = self.reg();
                        let e0 = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let r3 = self.reg();
                        let _ = writeln!(self.body, "  {arr} = call ptr @cune_str_lines(ptr {s})");
                        let _ = writeln!(self.body, "  {e0} = insertvalue %CuneError zeroinitializer, ptr null, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {arr}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e0}, 2");
                        let _ = writeln!(self.body, "  store %CuneRes_ptr {r3}, ptr {rp}");
                        let _ = writeln!(self.body, "  br label %{dl}");
                        let _ = writeln!(self.body, "{fl}:");
                        let e = self.reg();
                        let f1 = self.reg();
                        let f2 = self.reg();
                        let f3 = self.reg();
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {f1} = insertvalue %CuneRes_ptr zeroinitializer, i1 false, 0");
                        let _ = writeln!(self.body, "  {f2} = insertvalue %CuneRes_ptr {f1}, ptr null, 1");
                        let _ = writeln!(self.body, "  {f3} = insertvalue %CuneRes_ptr {f2}, %CuneError {e}, 2");
                        let _ = writeln!(self.body, "  store %CuneRes_ptr {f3}, ptr {rp}");
                        let _ = writeln!(self.body, "  br label %{dl}");
                        let _ = writeln!(self.body, "{dl}:");
                        let out = self.reg();
                        let _ = writeln!(self.body, "  {out} = load %CuneRes_ptr, ptr {rp}");
                        return out;
                    }
                    ("fs", "readBytes") if args.len() == 1 => {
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
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_fs_read_bytes_raw(ptr {p}, ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {s}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("fs", "writeBytes") | ("fs", "writeInts") if args.len() == 2 => {
                        let p = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let arr = self.emit_expr(&args[1].value, Some(&LTy::Array(Box::new(LTy::Int))));
                        let r = self.reg();
                        let f = if field == "writeBytes" { "cune_fs_write_bytes" } else { "cune_fs_write_ints" };
                        let _ = writeln!(self.body, "  {r} = call %CuneUnitRes @{f}(ptr {p}, ptr {arr})");
                        return r;
                    }
                    ("fs", "readRaw") if args.len() == 1 => {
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
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_fs_read_raw_bytes(ptr {p}, ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {s}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        return r3;
                    }
                    ("fs", "read") | ("fs", "readText") if args.len() == 1 => {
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
                        let mut handled = false;
                        if let LTy::Class(cn) = val_ty {
                            handled = true;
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
                                handled = true;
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
                                let _discard = self.reg();
                                let _ = writeln!(self.body, "  {_discard} = call ptr @cune_sb_take(ptr {sb})");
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
                        if !handled {
                            let em = self.emit_str_ptr("json.write expects a class or [class]");
                            let e1 = self.reg();
                            let e2 = self.reg();
                            let _ = writeln!(self.body, "  {e1} = insertvalue %CuneUnitRes zeroinitializer, i1 false, 0");
                            let _ = writeln!(self.body, "  {e2} = insertvalue %CuneUnitRes {e1}, ptr {em}, 1");
                            let _ = writeln!(self.body, "  store %CuneUnitRes {e2}, ptr {res_slot}");
                            let _ = writeln!(self.body, "  br label %{done_l}");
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
            }

            let obj_ty = self.infer_lty(object);
            if matches!(obj_ty, LTy::Array(_))
                && matches!(
                    field.as_str(),
                    "map" | "filter" | "reduce" | "count" | "any" | "all" | "find" | "forEach"
                )
            {
                if let Some((fused, _)) = self.try_emit_fused_pipeline_call(object, field, args) {
                    return fused;
                }
            }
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
                        let mut ac = vec![format!("ptr {self_p}")];
                        let mut temp_args: Vec<(String, LTy)> = Vec::new();
                        for (i, p) in m.params.iter().enumerate() {
                            let pt = self.lty(&p.ty);
                            let av = if let Some(a) = ordered.get(i).and_then(|x| *x) {
                                let actual = self.infer_lty(&a.value);
                                let raw = self.emit_expr(&a.value, Some(&pt));
                                let coerced = self.coerce_val_to_lty(raw, &actual, &pt);
                                if !matches!(&a.value, Expr::Null(_))
                                    && !Self::is_borrowed_class_expr(&a.value)
                                    && Self::is_owned_temp_arg_ty(&pt)
                                {
                                    temp_args.push((coerced.clone(), pt.clone()));
                                }
                                coerced
                            } else {
                                "zeroinitializer".into()
                            };
                            ac.push(format!("{} {av}", pt.ir_ty()));
                        }
                        let rt = self.ret_lty(&m.ret);
                        let ret_val = if rt == LTy::Void {
                            let _ = writeln!(self.body, "  call void {fn_p}({})", ac.join(", "));
                            "0".into()
                        } else {
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call {} {fn_p}({})", rt.ir_ty(), ac.join(", "));
                            r
                        };
                        self.emit_release_temp_args(temp_args);
                        return ret_val;
                    }
                }
                return "0".into();
            }
            if obj_ty == LTy::Float {
                if field == "toFixed" && args.len() == 1 {
                    let p = self.emit_expr(&args[0].value, Some(&LTy::Int));
                    let r = self.reg();
                    let _ = writeln!(self.body, "  {r} = call ptr @cune_float_to_fixed(double {obj_v}, i64 {p})");
                    return r;
                }
                return "0".into();
            }
            if obj_ty == LTy::Str {
                let r = self.reg();
                match field.as_str() {
                    "len" => {
                        if let Some(v) = self.len_cache_key(object).and_then(|k| self.lookup_hoisted_len(&k)) {
                            return v;
                        }
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_str_len(ptr {obj_v})");
                    }
                    "isEmpty" => {
                        if let Some(v) = self.len_cache_key(object).and_then(|k| self.lookup_hoisted_len(&k)) {
                            let _ = writeln!(self.body, "  {r} = icmp eq i64 {v}, 0");
                            return r;
                        }
                        let ln = self.reg();
                        let _ = writeln!(self.body, "  {ln} = call i64 @cune_str_len(ptr {obj_v})");
                        let _ = writeln!(self.body, "  {r} = icmp eq i64 {ln}, 0");
                    }
                    "trim" | "strip" => { let _ = writeln!(self.body, "  {r} = call ptr @cune_str_trim(ptr {obj_v})"); }
                    "upper" => { let _ = writeln!(self.body, "  {r} = call ptr @cune_str_upper(ptr {obj_v})"); }
                    "lower" => { let _ = writeln!(self.body, "  {r} = call ptr @cune_str_lower(ptr {obj_v})"); }
                    "reverse" => { let _ = writeln!(self.body, "  {r} = call ptr @cune_str_reverse(ptr {obj_v})"); }
                    "chars" => { let _ = writeln!(self.body, "  {r} = call ptr @cune_str_chars(ptr {obj_v})"); }
                    "lines" => {
                        if args.is_empty()
                            && matches!(object.as_ref(), Expr::Ident(_, _))
                            && self.consume_lines_calls.contains(&(callee as *const Expr as usize))
                        {
                            let _ = writeln!(self.body, "  {r} = call ptr @cune_str_lines_inplace(ptr {obj_v})");
                        } else {
                            let _ = writeln!(self.body, "  {r} = call ptr @cune_str_lines(ptr {obj_v})");
                        }
                    }
                    "repeat" if args.len() == 1 => {
                        let n = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_str_repeat(ptr {obj_v}, i64 {n})");
                    }
                    "padLeft" if args.len() == 2 => {
                        let w = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let pad = self.emit_expr(&args[1].value, Some(&LTy::Str));
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_str_pad_left(ptr {obj_v}, i64 {w}, ptr {pad})");
                    }
                    "padRight" if args.len() == 2 => {
                        let w = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let pad = self.emit_expr(&args[1].value, Some(&LTy::Str));
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_str_pad_right(ptr {obj_v}, i64 {w}, ptr {pad})");
                    }
                    "count" if args.len() == 1 => {
                        let sub = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_str_count(ptr {obj_v}, ptr {sub})");
                    }
                    "slice" if args.len() == 2 => {
                        let s = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let e = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_str_slice(ptr {obj_v}, i64 {s}, i64 {e})");
                    }
                    "find" if args.len() == 1 => {
                        let sub = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let okp = self.reg();
                        let idx = self.reg();
                        let ok = self.reg();
                        let w1 = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  store i1 false, ptr {okp}");
                        let _ = writeln!(self.body, "  {idx} = call i64 @cune_str_find(ptr {obj_v}, ptr {sub}, ptr {okp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {w1} = insertvalue %CuneOpt_i64 zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r} = insertvalue %CuneOpt_i64 {w1}, i64 {idx}, 1");
                    }
                    "findFrom" if args.len() == 2 => {
                        let sub = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let start = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let okp = self.reg();
                        let idx = self.reg();
                        let ok = self.reg();
                        let w1 = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  store i1 false, ptr {okp}");
                        let _ = writeln!(self.body, "  {idx} = call i64 @cune_str_find_from(ptr {obj_v}, ptr {sub}, i64 {start}, ptr {okp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {w1} = insertvalue %CuneOpt_i64 zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r} = insertvalue %CuneOpt_i64 {w1}, i64 {idx}, 1");
                    }
                    "byteAt" if args.len() == 1 => {
                        let idx = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        if let Expr::Ident(sn, _) = object.as_ref()
                            && let Some((s_ptr, slen)) = self.hoisted_str_byte_lens.get(sn).cloned()
                        {
                            let ok = self.reg();
                            let fast_l = self.lbl("bat_fast");
                            let slow_l = self.lbl("bat_slow");
                            let done_l = self.lbl("bat_done");
                            let lp = self.likely_prof_meta();
                            let _ = writeln!(self.body, "  {ok} = icmp ult i64 {idx}, {slen}");
                            let _ = writeln!(self.body, "  br i1 {ok}, label %{fast_l}, label %{slow_l}{lp}");
                            let _ = writeln!(self.body, "{fast_l}:");
                            let bp = self.reg();
                            let bv = self.reg();
                            let bz = self.reg();
                            let _ = writeln!(self.body, "  {bp} = getelementptr inbounds i8, ptr {s_ptr}, i64 {idx}");
                            let _ = writeln!(self.body, "  {bv} = load i8, ptr {bp}");
                            let _ = writeln!(self.body, "  {bz} = zext i8 {bv} to i64");
                            let _ = writeln!(self.body, "  br label %{done_l}");
                            let _ = writeln!(self.body, "{slow_l}:");
                            let sv = self.reg();
                            let _ = writeln!(self.body, "  {sv} = call i64 @cune_str_byte_at(ptr {s_ptr}, i64 {idx})");
                            let _ = writeln!(self.body, "  br label %{done_l}");
                            let _ = writeln!(self.body, "{done_l}:");
                            let _ = writeln!(self.body, "  {r} = phi i64 [ {bz}, %{fast_l} ], [ {sv}, %{slow_l} ]");
                        } else {
                            let _ = writeln!(self.body, "  {r} = call i64 @cune_str_byte_at(ptr {obj_v}, i64 {idx})");
                        }
                    }
                    "u64At" if args.len() == 1 => {
                        let idx = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_str_u64_at(ptr {obj_v}, i64 {idx})");
                    }
                    "byteLen" if args.is_empty() => {
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_str_byte_len(ptr {obj_v})");
                    }
                    "bytes" if args.is_empty() => {
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_str_bytes(ptr {obj_v})");
                    }
                    "toBytes" if args.is_empty() => {
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_str_to_bytes(ptr {obj_v})");
                    }
                    "byteSlice" if args.len() == 2 => {
                        let a = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let b = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_str_byte_slice(ptr {obj_v}, i64 {a}, i64 {b})");
                    }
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
                        if self.use_scratch_split
                            || self.scratch_split_calls.contains(&(callee as *const Expr as usize))
                        {
                            let _ = writeln!(self.body, "  {r} = call ptr @cune_str_split_scratch_new(ptr {obj_v}, ptr {s})");
                        } else {
                            let _ = writeln!(self.body, "  {r} = call ptr @cune_str_split(ptr {obj_v}, ptr {s})");
                        }
                    }
                    _ => return "0".into(),
                }
                return r;
            }
            if obj_ty == LTy::Bytes {
                let free_temp_arr = Self::is_fresh_arr_expr(object);
                match field.as_str() {
                    "len" => {
                        if let Some(v) = self.len_cache_key(object).and_then(|k| self.lookup_hoisted_len(&k)) {
                            if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                            return v;
                        }
                        let tb_len = self.tbaa_arr_md(1);
                        let r = self.reg();
                        let lp = self.reg();
                        let _ = writeln!(self.body, "  {lp} = getelementptr inbounds i8, ptr {obj_v}, i64 8");
                        let _ = writeln!(self.body, "  {r} = load i64, ptr {lp}{tb_len}");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r;
                    }
                    "isEmpty" => {
                        if let Some(v) = self.len_cache_key(object).and_then(|k| self.lookup_hoisted_len(&k)) {
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = icmp eq i64 {v}, 0");
                            if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                            return r;
                        }
                        let tb_len = self.tbaa_arr_md(1);
                        let ln = self.reg();
                        let r = self.reg();
                        let lp = self.reg();
                        let _ = writeln!(self.body, "  {lp} = getelementptr inbounds i8, ptr {obj_v}, i64 8");
                        let _ = writeln!(self.body, "  {ln} = load i64, ptr {lp}{tb_len}");
                        let _ = writeln!(self.body, "  {r} = icmp eq i64 {ln}, 0");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r;
                    }
                    "clear" => {
                        let _ = writeln!(self.body, "  call void @cune_arr_clear(ptr {obj_v})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return "0".into();
                    }
                    "reserve" if args.len() == 1 => {
                        let nv = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  call void @cune_arr_reserve(ptr {obj_v}, i64 {nv})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return "0".into();
                    }
                    "append" if args.len() == 1 => {
                        let val = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        self.emit_arr_push_fast(&obj_v, &val, &LTy::Bytes);
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return "0".into();
                    }
                    "pop" => {
                        let tb_data = self.tbaa_arr_md(0);
                        let tb_len = self.tbaa_arr_md(1);
                        let tb_iter = self.tbaa_arr_md(2);
                        let tb_elem = self.tbaa_arr_md(5);
                        let res_ptr = self.reg();
                        let _ = writeln!(self.body, "  {res_ptr} = alloca %CuneOpt_i64");
                        let slow_l = self.lbl("bpop_slow");
                        let chk_l = self.lbl("bpop_chk");
                        let fast_l = self.lbl("bpop_fast");
                        let done_l = self.lbl("bpop_done");
                        let is_null = self.reg();
                        let up = self.unlikely_prof_meta();
                        let lp = self.likely_prof_meta();
                        let _ = writeln!(self.body, "  {is_null} = icmp eq ptr {obj_v}, null");
                        let _ = writeln!(self.body, "  br i1 {is_null}, label %{slow_l}, label %{chk_l}{up}");
                        let _ = writeln!(self.body, "{chk_l}:");
                        let lenp = self.reg();
                        let lenv = self.reg();
                        let itp = self.reg();
                        let itv = self.reg();
                        let has_el = self.reg();
                        let no_it = self.reg();
                        let ok_f = self.reg();
                        let _ = writeln!(self.body, "  {lenp} = getelementptr inbounds i8, ptr {obj_v}, i64 8");
                        let _ = writeln!(self.body, "  {lenv} = load i64, ptr {lenp}{tb_len}");
                        let _ = writeln!(self.body, "  {itp} = getelementptr inbounds i8, ptr {obj_v}, i64 28");
                        let _ = writeln!(self.body, "  {itv} = load i32, ptr {itp}{tb_iter}");
                        let _ = writeln!(self.body, "  {has_el} = icmp sgt i64 {lenv}, 0");
                        let _ = writeln!(self.body, "  {no_it} = icmp eq i32 {itv}, 0");
                        let _ = writeln!(self.body, "  {ok_f} = and i1 {has_el}, {no_it}");
                        let _ = writeln!(self.body, "  br i1 {ok_f}, label %{fast_l}, label %{slow_l}{lp}");
                        let _ = writeln!(self.body, "{fast_l}:");
                        let newlen = self.reg();
                        let datap = self.reg();
                        let ep = self.reg();
                        let raw_v = self.reg();
                        let fv = self.reg();
                        let f1 = self.reg();
                        let f2 = self.reg();
                        let _ = writeln!(self.body, "  {newlen} = sub i64 {lenv}, 1");
                        let _ = writeln!(self.body, "  store i64 {newlen}, ptr {lenp}{tb_len}");
                        let _ = writeln!(self.body, "  {datap} = load ptr, ptr {obj_v}{tb_data}");
                        let _ = writeln!(self.body, "  {ep} = getelementptr inbounds i8, ptr {datap}, i64 {newlen}");
                        let _ = writeln!(self.body, "  {raw_v} = load i8, ptr {ep}{tb_elem}");
                        let _ = writeln!(self.body, "  {fv} = zext i8 {raw_v} to i64");
                        let _ = writeln!(self.body, "  {f1} = insertvalue %CuneOpt_i64 zeroinitializer, i1 true, 0");
                        let _ = writeln!(self.body, "  {f2} = insertvalue %CuneOpt_i64 {f1}, i64 {fv}, 1");
                        let _ = writeln!(self.body, "  store %CuneOpt_i64 {f2}, ptr {res_ptr}");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{slow_l}:");
                        let tmp = self.reg();
                        let ok = self.reg();
                        let bv = self.reg();
                        let v = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let _ = writeln!(self.body, "  {tmp} = alloca i8");
                        let _ = writeln!(self.body, "  store i8 0, ptr {tmp}");
                        let _ = writeln!(self.body, "  {ok} = call i1 @cune_arr_pop_raw(ptr {obj_v}, ptr {tmp})");
                        let _ = writeln!(self.body, "  {bv} = load i8, ptr {tmp}");
                        let _ = writeln!(self.body, "  {v} = zext i8 {bv} to i64");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneOpt_i64 zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneOpt_i64 {r1}, i64 {v}, 1");
                        let _ = writeln!(self.body, "  store %CuneOpt_i64 {r2}, ptr {res_ptr}");
                        let _ = writeln!(self.body, "  br label %{done_l}");
                        let _ = writeln!(self.body, "{done_l}:");
                        let out_v = self.reg();
                        let _ = writeln!(self.body, "  {out_v} = load %CuneOpt_i64, ptr {res_ptr}");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return out_v;
                    }
                    "slice" if args.len() == 2 => {
                        let s = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let e = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_slice(ptr {obj_v}, i64 {s}, i64 {e})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r;
                    }
                    "toStr" => {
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
                        let _ = writeln!(self.body, "  {s} = call ptr @cune_bytes_to_str_raw(ptr {obj_v}, ptr {okp}, ptr {errp})");
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {err} = load ptr, ptr {errp}");
                        let _ = writeln!(self.body, "  {e} = insertvalue %CuneError zeroinitializer, ptr {err}, 0");
                        let _ = writeln!(self.body, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {s}, 1");
                        let _ = writeln!(self.body, "  {r3} = insertvalue %CuneRes_ptr {r2}, %CuneError {e}, 2");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r3;
                    }
                    _ => {
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return "0".into();
                    }
                }
            }
            if let LTy::Array(ref elem_ty) = obj_ty {
                let free_temp_arr = Self::is_fresh_arr_expr(object);
                match field.as_str() {
                    "len" => {
                        if let Some(v) = self.len_cache_key(object).and_then(|k| self.lookup_hoisted_len(&k)) {
                            if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                            return v;
                        }
                        let tb_len = self.tbaa_arr_md(1);
                        let r = self.reg();
                        let lp = self.reg();
                        // CuneArr.len@8
                        let _ = writeln!(self.body, "  {lp} = getelementptr inbounds i8, ptr {obj_v}, i64 8");
                        let _ = writeln!(self.body, "  {r} = load i64, ptr {lp}{tb_len}");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r;
                    }
                    "isEmpty" => {
                        if let Some(v) = self.len_cache_key(object).and_then(|k| self.lookup_hoisted_len(&k)) {
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = icmp eq i64 {v}, 0");
                            if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                            return r;
                        }
                        let tb_len = self.tbaa_arr_md(1);
                        let ln = self.reg();
                        let r = self.reg();
                        let lp = self.reg();
                        let _ = writeln!(self.body, "  {lp} = getelementptr inbounds i8, ptr {obj_v}, i64 8");
                        let _ = writeln!(self.body, "  {ln} = load i64, ptr {lp}{tb_len}");
                        let _ = writeln!(self.body, "  {r} = icmp eq i64 {ln}, 0");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r;
                    }
                    "clear" => {
                        let _ = writeln!(self.body, "  call void @cune_arr_clear(ptr {obj_v})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return "0".into();
                    }
                    "reverse" => {
                        let _ = writeln!(self.body, "  call void @cune_arr_reverse(ptr {obj_v})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return "0".into();
                    }
                    "reversed" => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @cune_arr_reversed(ptr {obj_v})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r;
                    }
                    "pop" => {
                        let opt_ty = LTy::Opt(elem_ty.clone());
                        if matches!(elem_ty.as_ref(), LTy::Int | LTy::Float | LTy::Bool | LTy::Str) {
                            let tb_data = self.tbaa_arr_md(0);
                            let tb_len = self.tbaa_arr_md(1);
                            let tb_iter = self.tbaa_arr_md(2);
                            let tb_elem = self.tbaa_arr_md(5);
                            let (ir, gep_ty) = match elem_ty.as_ref() {
                                LTy::Int => ("i64", "i64"),
                                LTy::Float => ("double", "double"),
                                LTy::Bool => ("i8", "i8"),
                                _ => ("ptr", "ptr"),
                            };
                            let res_ptr = self.reg();
                            let _ = writeln!(self.body, "  {res_ptr} = alloca {}", opt_ty.ir_ty());
                            let slow_l = self.lbl("pop_slow");
                            let chk_l = self.lbl("pop_chk");
                            let fast_l = self.lbl("pop_fast");
                            let done_l = self.lbl("pop_done");
                            let is_null = self.reg();
                            let up = self.unlikely_prof_meta();
                            let lp = self.likely_prof_meta();
                            let _ = writeln!(self.body, "  {is_null} = icmp eq ptr {obj_v}, null");
                            let _ = writeln!(self.body, "  br i1 {is_null}, label %{slow_l}, label %{chk_l}{up}");
                            let _ = writeln!(self.body, "{chk_l}:");
                            let lenp = self.reg();
                            let lenv = self.reg();
                            let itp = self.reg();
                            let itv = self.reg();
                            let has_el = self.reg();
                            let no_it = self.reg();
                            let ok_f = self.reg();
                            let _ = writeln!(self.body, "  {lenp} = getelementptr inbounds i8, ptr {obj_v}, i64 8");
                            let _ = writeln!(self.body, "  {lenv} = load i64, ptr {lenp}{tb_len}");
                            let _ = writeln!(self.body, "  {itp} = getelementptr inbounds i8, ptr {obj_v}, i64 28");
                            let _ = writeln!(self.body, "  {itv} = load i32, ptr {itp}{tb_iter}");
                            let _ = writeln!(self.body, "  {has_el} = icmp sgt i64 {lenv}, 0");
                            let _ = writeln!(self.body, "  {no_it} = icmp eq i32 {itv}, 0");
                            let _ = writeln!(self.body, "  {ok_f} = and i1 {has_el}, {no_it}");
                            let _ = writeln!(self.body, "  br i1 {ok_f}, label %{fast_l}, label %{slow_l}{lp}");
                            let _ = writeln!(self.body, "{fast_l}:");
                            let newlen = self.reg();
                            let datap = self.reg();
                            let ep = self.reg();
                            let raw_v = self.reg();
                            let _ = writeln!(self.body, "  {newlen} = sub i64 {lenv}, 1");
                            let _ = writeln!(self.body, "  store i64 {newlen}, ptr {lenp}{tb_len}");
                            let _ = writeln!(self.body, "  {datap} = load ptr, ptr {obj_v}{tb_data}");
                            let _ = writeln!(self.body, "  {ep} = getelementptr inbounds {gep_ty}, ptr {datap}, i64 {newlen}");
                            let _ = writeln!(self.body, "  {raw_v} = load {ir}, ptr {ep}{tb_elem}");
                            let fv = if *elem_ty.as_ref() == LTy::Bool {
                                let b = self.reg();
                                let _ = writeln!(self.body, "  {b} = trunc i8 {raw_v} to i1");
                                b
                            } else {
                                raw_v
                            };
                            let f1 = self.reg();
                            let f2 = self.reg();
                            let _ = writeln!(self.body, "  {f1} = insertvalue {} zeroinitializer, i1 true, 0", opt_ty.ir_ty());
                            let _ = writeln!(self.body, "  {f2} = insertvalue {} {f1}, {} {fv}, 1", opt_ty.ir_ty(), elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  store {} {f2}, ptr {res_ptr}", opt_ty.ir_ty());
                            let _ = writeln!(self.body, "  br label %{done_l}");
                            let _ = writeln!(self.body, "{slow_l}:");
                            let tmp = self.reg();
                            let ok = self.reg();
                            let v = self.reg();
                            let r1 = self.reg();
                            let r2 = self.reg();
                            let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {tmp}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  {ok} = call i1 @cune_arr_pop_raw(ptr {obj_v}, ptr {tmp})");
                            let _ = writeln!(self.body, "  {v} = load {}, ptr {tmp}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  {r1} = insertvalue {} zeroinitializer, i1 {ok}, 0", opt_ty.ir_ty());
                            let _ = writeln!(self.body, "  {r2} = insertvalue {} {r1}, {} {v}, 1", opt_ty.ir_ty(), elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  store {} {r2}, ptr {res_ptr}", opt_ty.ir_ty());
                            let _ = writeln!(self.body, "  br label %{done_l}");
                            let _ = writeln!(self.body, "{done_l}:");
                            let out_v = self.reg();
                            let _ = writeln!(self.body, "  {out_v} = load {}, ptr {res_ptr}", opt_ty.ir_ty());
                            if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                            return out_v;
                        }
                        let tmp = self.reg();
                        let ok = self.reg();
                        let v = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {tmp}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  {ok} = call i1 @cune_arr_pop_raw(ptr {obj_v}, ptr {tmp})");
                        let _ = writeln!(self.body, "  {v} = load {}, ptr {tmp}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  {r1} = insertvalue {} zeroinitializer, i1 {ok}, 0", opt_ty.ir_ty());
                        let _ = writeln!(self.body, "  {r2} = insertvalue {} {r1}, {} {v}, 1", opt_ty.ir_ty(), elem_ty.ir_ty());
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r2;
                    }
                    "first" | "last" => {
                        let opt_ty = LTy::Opt(elem_ty.clone());
                        let idx = if field == "first" {
                            "0".to_string()
                        } else {
                            let ln = self.reg();
                            let i = self.reg();
                            let _ = writeln!(self.body, "  {ln} = call i64 @cune_arr_len(ptr {obj_v})");
                            let _ = writeln!(self.body, "  {i} = sub i64 {ln}, 1");
                            i
                        };
                        let tmp = self.reg();
                        let ok = self.reg();
                        let v = self.reg();
                        let r1 = self.reg();
                        let r2 = self.reg();
                        let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {tmp}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  {ok} = call i1 @cune_arr_get_raw(ptr {obj_v}, i64 {idx}, ptr {tmp})");
                        let _ = writeln!(self.body, "  {v} = load {}, ptr {tmp}", elem_ty.ir_ty());
                        let mut ret_v = v.clone();
                        if matches!(elem_ty.as_ref(), LTy::Class(_) | LTy::Fn { .. } | LTy::Array(_)) {
                            let vp = self.reg();
                            let tl = self.lbl("fl_ret");
                            let nl = self.lbl("fl_end");
                            let _ = writeln!(self.body, "  {vp} = alloca {}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  store {} {v}, ptr {vp}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  br i1 {ok}, label %{tl}, label %{nl}");
                            let _ = writeln!(self.body, "{tl}:");
                            let owned = self.emit_val_own_retain(&v, elem_ty.as_ref());
                            let _ = writeln!(self.body, "  store {} {owned}, ptr {vp}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  br label %{nl}");
                            let _ = writeln!(self.body, "{nl}:");
                            let loaded = self.reg();
                            let _ = writeln!(self.body, "  {loaded} = load {}, ptr {vp}", elem_ty.ir_ty());
                            ret_v = loaded;
                        }
                        let _ = writeln!(self.body, "  {r1} = insertvalue {} zeroinitializer, i1 {ok}, 0", opt_ty.ir_ty());
                        let _ = writeln!(self.body, "  {r2} = insertvalue {} {r1}, {} {ret_v}, 1", opt_ty.ir_ty(), elem_ty.ir_ty());
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r2;
                    }
                    "contains" if args.len() == 1 => {
                        let lv = self.emit_expr(&args[0].value, Some(elem_ty));
                        let r = self.reg();
                        if *elem_ty.as_ref() == LTy::Str {
                            let _ = writeln!(self.body, "  {r} = call i1 @cune_arr_contains_str(ptr {obj_v}, ptr {lv})");
                        } else if *elem_ty.as_ref() == LTy::Float {
                            let _ = writeln!(self.body, "  {r} = call i1 @cune_arr_contains_float(ptr {obj_v}, double {lv})");
                        } else {
                            let tmp = self.reg();
                            let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  store {} {lv}, ptr {tmp}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  {r} = call i1 @cune_arr_contains_bytes(ptr {obj_v}, ptr {tmp})");
                        }
                        if matches!(elem_ty.as_ref(), LTy::Class(_) | LTy::Fn { .. }) && !Self::is_borrowed_class_expr(&args[0].value) {
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {lv})");
                        }
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r;
                    }
                    "indexOf" if args.len() == 1 => {
                        let lv = self.emit_expr(&args[0].value, Some(elem_ty));
                        let okp = self.reg();
                        let idx = self.reg();
                        let ok = self.reg();
                        let w1 = self.reg();
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {okp} = alloca i1");
                        let _ = writeln!(self.body, "  store i1 false, ptr {okp}");
                        if *elem_ty.as_ref() == LTy::Str {
                            let _ = writeln!(self.body, "  {idx} = call i64 @cune_arr_index_of_str(ptr {obj_v}, ptr {lv}, ptr {okp})");
                        } else if *elem_ty.as_ref() == LTy::Float {
                            let _ = writeln!(self.body, "  {idx} = call i64 @cune_arr_index_of_float(ptr {obj_v}, double {lv}, ptr {okp})");
                        } else {
                            let tmp = self.reg();
                            let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  store {} {lv}, ptr {tmp}", elem_ty.ir_ty());
                            let _ = writeln!(self.body, "  {idx} = call i64 @cune_arr_index_of_bytes(ptr {obj_v}, ptr {tmp}, ptr {okp})");
                        }
                        if matches!(elem_ty.as_ref(), LTy::Class(_) | LTy::Fn { .. }) && !Self::is_borrowed_class_expr(&args[0].value) {
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {lv})");
                        }
                        let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                        let _ = writeln!(self.body, "  {w1} = insertvalue %CuneOpt_i64 zeroinitializer, i1 {ok}, 0");
                        let _ = writeln!(self.body, "  {r} = insertvalue %CuneOpt_i64 {w1}, i64 {idx}, 1");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r;
                    }
                    "parMap" if args.len() == 1 => {
                        if let Expr::Lambda { params, ret, ret_fallible, body, is_expr, .. } = &args[0].value {
                            let mut typed_params = params.clone();
                            for p in &mut typed_params {
                                if p.ty.is_none() {
                                    p.ty = Some(Self::lty_to_type_expr(elem_ty.as_ref()));
                                }
                            }
                            let out_ty = ret
                                .as_ref()
                                .map(|r| self.lty(r))
                                .unwrap_or_else(|| self.infer_lambda_ret_lty(object, &args[0].value));
                            let cv = self.emit_closure_expr(&typed_params, ret.as_ref(), *ret_fallible, body, *is_expr);
                            self.closure_counter += 1;
                            let tid = self.closure_counter;
                            let tramp = format!("@__parmap_tramp_{tid}");
                            let mut td = String::new();
                            if out_ty == LTy::Str {
                                let _ = writeln!(td, "define ptr {tramp}(ptr %cv, ptr %elem_p) {{");
                                let _ = writeln!(td, "entry:");
                                let _ = writeln!(td, "  %fnp_s = getelementptr inbounds %CuneClosure, ptr %cv, i32 0, i32 1");
                                let _ = writeln!(td, "  %fnp = load ptr, ptr %fnp_s");
                                let _ = writeln!(td, "  %ev = load {}, ptr %elem_p", elem_ty.ir_ty());
                                let _ = writeln!(td, "  %rv = call ptr %fnp(ptr %cv, {} %ev)", elem_ty.ir_ty());
                                let _ = writeln!(td, "  ret ptr %rv");
                                let _ = writeln!(td, "}}\n");
                            } else {
                                let _ = writeln!(td, "define void {tramp}(ptr %cv, ptr %elem_p, ptr %out_p) {{");
                                let _ = writeln!(td, "entry:");
                                let _ = writeln!(td, "  %fnp_s = getelementptr inbounds %CuneClosure, ptr %cv, i32 0, i32 1");
                                let _ = writeln!(td, "  %fnp = load ptr, ptr %fnp_s");
                                let _ = writeln!(td, "  %ev = load {}, ptr %elem_p", elem_ty.ir_ty());
                                let _ = writeln!(td, "  %rv = call {} %fnp(ptr %cv, {} %ev)", out_ty.ir_ty(), elem_ty.ir_ty());
                                let _ = writeln!(td, "  store {} %rv, ptr %out_p", out_ty.ir_ty());
                                let _ = writeln!(td, "  ret void");
                                let _ = writeln!(td, "}}\n");
                            }
                            self.defs.push_str(&td);
                            let res = self.reg();
                            if out_ty == LTy::Str {
                                let _ = writeln!(
                                    self.body,
                                    "  {res} = call ptr @cune_arr_par_map_str_out(ptr {obj_v}, ptr {cv}, ptr {tramp})"
                                );
                            } else {
                                let _ = writeln!(
                                    self.body,
                                    "  {res} = call ptr @cune_arr_par_map_raw(ptr {obj_v}, i64 {}, ptr {cv}, ptr {tramp})",
                                    out_ty.size_bytes()
                                );
                            }
                            let _ = writeln!(self.body, "  call void @cune_release(ptr {cv})");
                            if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                            return res;
                        }
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return "0".into();
                    }
                    "reduce" if args.len() == 2 => {
                        return self.emit_arr_reduce(
                            object,
                            &obj_v,
                            elem_ty.as_ref(),
                            &args[0].value,
                            &args[1].value,
                        );
                    }
                    "append" if args.len() == 1 => {
                        let mut val = self.emit_expr(&args[0].value, Some(elem_ty));
                        match elem_ty.as_ref() {
                            LTy::Int | LTy::Float | LTy::Bool | LTy::Str | LTy::Path | LTy::File => {
                                self.emit_arr_push_fast(&obj_v, &val, elem_ty.as_ref());
                            }
                            LTy::Class(_) | LTy::Fn { .. } => {
                                if Self::is_borrowed_class_expr(&args[0].value) {
                                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
                                }
                                let _ = writeln!(self.body, "  call void @cune_arr_push_ptr(ptr {obj_v}, ptr {val})");
                            }
                            LTy::Array(_) => {
                                if matches!(args[0].value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. }) {
                                    let c = self.reg();
                                    let _ = writeln!(self.body, "  {c} = call ptr @cune_arr_clone(ptr {val})");
                                    val = c;
                                }
                                let _ = writeln!(self.body, "  call void @cune_arr_push_ptr(ptr {obj_v}, ptr {val})");
                            }
                            _ => {
                                if matches!(elem_ty.as_ref(), LTy::Class(_) | LTy::Fn { .. })
                                    && Self::is_borrowed_class_expr(&args[0].value)
                                {
                                    let _ = writeln!(self.body, "  call void @cune_retain(ptr {val})");
                                } else if matches!(elem_ty.as_ref(), LTy::Array(_))
                                    && matches!(args[0].value, Expr::Ident(_, _) | Expr::Field { .. } | Expr::Index { .. })
                                {
                                    let c = self.reg();
                                    let _ = writeln!(self.body, "  {c} = call ptr @cune_arr_clone(ptr {val})");
                                    val = c;
                                }
                                let tmp = self.reg();
                                let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                                let _ = writeln!(self.body, "  store {} {val}, ptr {tmp}", elem_ty.ir_ty());
                                let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {obj_v}, ptr {tmp})");
                            }
                        }
                        return "0".into();
                    }
                    "reserve" if args.len() == 1 => {
                        let nv = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  call void @cune_arr_reserve(ptr {obj_v}, i64 {nv})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return "0".into();
                    }
                    "appendU64" if args.len() == 1 => {
                        let vv = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let _ = writeln!(self.body, "  call void @cune_arr_append_u64(ptr {obj_v}, i64 {vv})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return "0".into();
                    }
                    "sortPairs" if args.len() == 1 => {
                        let vv = self.emit_expr(&args[0].value, Some(&LTy::Array(Box::new(LTy::Int))));
                        let _ = writeln!(self.body, "  call void @cune_arr_sort_pairs_int(ptr {obj_v}, ptr {vv})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return "0".into();
                    }
                    "u64At" if args.len() == 1 => {
                        let idx = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call i64 @cune_arr_u64_at(ptr {obj_v}, i64 {idx})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                        return r;
                    }
                    "swap" if args.len() == 2 => {
                        let i = self.emit_expr(&args[0].value, Some(&LTy::Int));
                        let j = self.emit_expr(&args[1].value, Some(&LTy::Int));
                        if let Expr::Field { object: fo, field: fname, .. } = object.as_ref() {
                            if matches!(fo.as_ref(), Expr::Ident(n, _) if n == "self") {
                                if let Some(vw) = self.hoisted_self_field_views.get(fname).cloned() {
                                    if vw.elem_ty == *elem_ty.as_ref() && elem_ty.size_bytes() == 8 {
                                        let tb_elem = self.tbaa_arr_md(5);
                                        let slow_l = self.lbl("fvswap_slow");
                                        let slow_iter_l = self.lbl("fvswap_slow_iter");
                                        let do_l = self.lbl("fvswap_do");
                                        let act_l = self.lbl("fvswap_act");
                                        let done_l = self.lbl("fvswap_done");
                                        let up = self.unlikely_prof_meta();
                                        let no_it = self.reg();
                                        let ibad = self.reg();
                                        let jbad = self.reg();
                                        let bad = self.reg();
                                        let ok = self.reg();
                                        let _ = writeln!(self.body, "  {no_it} = icmp eq i32 {}, 0", vw.iter);
                                        let _ = writeln!(self.body, "  {ibad} = icmp uge i64 {i}, {}", vw.len);
                                        let _ = writeln!(self.body, "  {jbad} = icmp uge i64 {j}, {}", vw.len);
                                        let _ = writeln!(self.body, "  {bad} = or i1 {ibad}, {jbad}");
                                        let not_bad = self.reg();
                                        let _ = writeln!(self.body, "  {not_bad} = xor i1 {bad}, true");
                                        let _ = writeln!(self.body, "  {ok} = and i1 {not_bad}, {no_it}");
                                        let _ = writeln!(self.body, "  br i1 {ok}, label %{do_l}, label %{slow_l}{up}");
                                        let oob_msg = self.emit_str_ptr("array index out of bounds");
                                        let iter_msg = self.emit_str_ptr("cannot mutate collection while iterating");
                                        let _ = writeln!(self.body, "{slow_l}:");
                                        let _ = writeln!(self.body, "  call void @cune_panic(ptr {oob_msg})");
                                        let _ = writeln!(self.body, "  unreachable");
                                        let _ = writeln!(self.body, "{slow_iter_l}:");
                                        let _ = writeln!(self.body, "  call void @cune_panic(ptr {iter_msg})");
                                        let _ = writeln!(self.body, "  unreachable");
                                        let _ = writeln!(self.body, "{do_l}:");
                                        let same = self.reg();
                                        let _ = writeln!(self.body, "  {same} = icmp eq i64 {i}, {j}");
                                        let _ = writeln!(self.body, "  br i1 {same}, label %{done_l}, label %{act_l}");
                                        let _ = writeln!(self.body, "{act_l}:");
                                        let ea = self.reg();
                                        let eb = self.reg();
                                        let va = self.reg();
                                        let vb = self.reg();
                                        let _ = writeln!(self.body, "  {ea} = getelementptr inbounds i64, ptr {}, i64 {i}", vw.data);
                                        let _ = writeln!(self.body, "  {eb} = getelementptr inbounds i64, ptr {}, i64 {j}", vw.data);
                                        let _ = writeln!(self.body, "  {va} = load i64, ptr {ea}{tb_elem}");
                                        let _ = writeln!(self.body, "  {vb} = load i64, ptr {eb}{tb_elem}");
                                        let _ = writeln!(self.body, "  store i64 {vb}, ptr {ea}{tb_elem}");
                                        let _ = writeln!(self.body, "  store i64 {va}, ptr {eb}{tb_elem}");
                                        let _ = writeln!(self.body, "  br label %{done_l}");
                                        let _ = writeln!(self.body, "{done_l}:");
                                        return "0".into();
                                    }
                                }
                            }
                        }
                        if elem_ty.size_bytes() == 8 {
                            // Inline fast path for 8-byte elements; slow path checks bounds
                            // and iteration guards with exact panic messages.
                            let slow_l = self.lbl("swap_slow");
                            let slow_iter_l = self.lbl("swap_slow_iter");
                            let chk_l = self.lbl("swap_chk");
                            let chk2_l = self.lbl("swap_chk2");
                            let do_l = self.lbl("swap_do");
                            let act_l = self.lbl("swap_act");
                            let done_l = self.lbl("swap_done");
                            let tb_data = self.tbaa_arr_md(0);
                            let tb_len = self.tbaa_arr_md(1);
                            let tb_iter = self.tbaa_arr_md(2);
                            let tb_elem = self.tbaa_arr_md(5);
                            let up = self.unlikely_prof_meta();
                            let is_null = self.reg();
                            let _ = writeln!(self.body, "  {is_null} = icmp eq ptr {obj_v}, null");
                            let _ = writeln!(self.body, "  br i1 {is_null}, label %{slow_l}, label %{chk_l}{up}");
                            let _ = writeln!(self.body, "{chk_l}:");
                            let lenp = self.reg();
                            let lenv = self.reg();
                            let _ = writeln!(self.body, "  {lenp} = getelementptr inbounds i8, ptr {obj_v}, i64 8");
                            let _ = writeln!(self.body, "  {lenv} = load i64, ptr {lenp}{tb_len}");
                            let ibad = self.reg();
                            let jbad = self.reg();
                            let bad = self.reg();
                            // Fast path handles non-negative indices directly; negative or OOB
                            // indices go through `cune_arr_swap`, which normalizes negatives.
                            let _ = writeln!(self.body, "  {ibad} = icmp uge i64 {i}, {lenv}");
                            let _ = writeln!(self.body, "  {jbad} = icmp uge i64 {j}, {lenv}");
                            let _ = writeln!(self.body, "  {bad} = or i1 {ibad}, {jbad}");
                            let _ = writeln!(self.body, "  br i1 {bad}, label %{slow_l}, label %{chk2_l}{up}");
                            let _ = writeln!(self.body, "{chk2_l}:");
                            let itp = self.reg();
                            let itv = self.reg();
                            let it_non = self.reg();
                            let _ = writeln!(self.body, "  {itp} = getelementptr inbounds i8, ptr {obj_v}, i64 28");
                            let _ = writeln!(self.body, "  {itv} = load i32, ptr {itp}{tb_iter}");
                            let _ = writeln!(self.body, "  {it_non} = icmp ne i32 {itv}, 0");
                            let _ = writeln!(self.body, "  br i1 {it_non}, label %{slow_iter_l}, label %{do_l}{up}");
                            let _ = writeln!(self.body, "{do_l}:");
                            let same = self.reg();
                            let _ = writeln!(self.body, "  {same} = icmp eq i64 {i}, {j}");
                            let _ = writeln!(self.body, "  br i1 {same}, label %{done_l}, label %{act_l}");
                            let _ = writeln!(self.body, "{act_l}:");
                            let datap = self.reg();
                            let ea = self.reg();
                            let eb = self.reg();
                            let va = self.reg();
                            let vb = self.reg();
                            let _ = writeln!(self.body, "  {datap} = load ptr, ptr {obj_v}{tb_data}");
                            let _ = writeln!(self.body, "  {ea} = getelementptr inbounds i64, ptr {datap}, i64 {i}");
                            let _ = writeln!(self.body, "  {eb} = getelementptr inbounds i64, ptr {datap}, i64 {j}");
                            let _ = writeln!(self.body, "  {va} = load i64, ptr {ea}{tb_elem}");
                            let _ = writeln!(self.body, "  {vb} = load i64, ptr {eb}{tb_elem}");
                            let _ = writeln!(self.body, "  store i64 {vb}, ptr {ea}{tb_elem}");
                            let _ = writeln!(self.body, "  store i64 {va}, ptr {eb}{tb_elem}");
                            let _ = writeln!(self.body, "  br label %{done_l}");
                            let oob_msg = self.emit_str_ptr("array index out of bounds");
                            let iter_msg = self.emit_str_ptr("cannot mutate collection while iterating");
                            let _ = writeln!(self.body, "{slow_l}:");
                            let _ = writeln!(self.body, "  call void @cune_panic(ptr {oob_msg})");
                            let _ = writeln!(self.body, "  unreachable");
                            let _ = writeln!(self.body, "{slow_iter_l}:");
                            let _ = writeln!(self.body, "  call void @cune_panic(ptr {iter_msg})");
                            let _ = writeln!(self.body, "  unreachable");
                            let _ = writeln!(self.body, "{done_l}:");
                        } else {
                            let _ = writeln!(self.body, "  call void @cune_arr_swap(ptr {obj_v}, i64 {i}, i64 {j})");
                        }
                        return "0".into();
                    }
                    "sort" | "sorted" => {
                        let is_sorted = field == "sorted";
                        if args.len() == 1 {
                            if let Some(res) = self.emit_arr_sort_inline(
                                &obj_v,
                                elem_ty.as_ref(),
                                &args[0].value,
                                is_sorted,
                                free_temp_arr,
                            ) {
                                return res;
                            }
                        }
                        if is_sorted {
                            let fn_n = match elem_ty.as_ref() {
                                LTy::Float => "cune_arr_sorted_float",
                                LTy::Str => "cune_arr_sorted_str",
                                _ => "cune_arr_sorted_int",
                            };
                            let r = self.reg();
                            let _ = writeln!(self.body, "  {r} = call ptr @{fn_n}(ptr {obj_v})");
                            if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
                            return r;
                        } else {
                            let fn_n = match elem_ty.as_ref() {
                                LTy::Float => "cune_arr_sort_float",
                                LTy::Str => "cune_arr_sort_str",
                                _ => "cune_arr_sort_int",
                            };
                            let _ = writeln!(self.body, "  call void @{fn_n}(ptr {obj_v})");
                            return "0".into();
                        }
                    }
                    "join" if args.len() == 1 => {
                        let sep = self.emit_expr(&args[0].value, Some(&LTy::Str));
                        let r = self.reg();
                        let join_fn = match elem_ty.as_ref() {
                            LTy::Int => "cune_arr_join_int",
                            LTy::Float => "cune_arr_join_float",
                            LTy::Bool => "cune_arr_join_bool",
                            _ => "cune_arr_join_str",
                        };
                        let _ = writeln!(self.body, "  {r} = call ptr @{join_fn}(ptr {obj_v}, ptr {sep})");
                        if free_temp_arr { let _ = writeln!(self.body, "  call void @cune_arr_free(ptr {obj_v})"); }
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
                    "filter" | "map" | "forEach" | "any" | "all" | "find" | "count" if args.len() == 1 => {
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
                                } else if matches!(&out_elem, LTy::Array(_)) {
                                    let _ = writeln!(self.body, "  {oa} = call ptr @cune_arr_new_arr()");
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
                            let scalar_res: Option<(String, LTy)> = match field.as_str() {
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
                                    let opt_ty = LTy::Opt(elem_ty.clone());
                                    let rp = self.reg();
                                    let _ = writeln!(self.body, "  {rp} = alloca {}", opt_ty.ir_ty());
                                    let _ = writeln!(self.body, "  store {} zeroinitializer, ptr {rp}", opt_ty.ir_ty());
                                    Some((rp, opt_ty))
                                }
                                _ => None,
                            };
                            let len = self.reg();
                            let _ = writeln!(self.body, "  {len} = call i64 @cune_arr_len(ptr {guard_arr})");
                            let data = self.reg();
                            let _ = writeln!(self.body, "  {data} = call ptr @cune_arr_data(ptr {guard_arr})");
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
                            let ep = self.reg();
                            let ev = self.reg();
                            let vp = self.reg();
                            let _ = writeln!(
                                self.body,
                                "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {cur}",
                                elem_ty.ir_ty()
                            );
                            let _ = writeln!(self.body, "  {ev} = load {}, ptr {ep}", elem_ty.ir_ty());
                            let ev_p = self.emit_val_own_retain(&ev, elem_ty.as_ref());
                            let _ = writeln!(self.body, "  {vp} = alloca {}", p_ty.ir_ty());
                            let _ = writeln!(self.body, "  store {} {ev_p}, ptr {vp}", p_ty.ir_ty());
                            let lam_ret_ty = match field.as_str() {
                                "filter" | "any" | "all" | "find" | "count" => Some(LTy::Bool),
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
                            let guard_depth = self.active_iter_guards.len();
                            self.lambda_ret_stack.push((
                                lam_res_ptr.clone(),
                                lam_done.clone(),
                                lam_ret_ty.clone(),
                                env_depth,
                                guard_depth,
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
                                                let mut v = self.coerce_val_to_lty(raw, &actual, rt);
                                                if Self::is_borrowed_class_expr(e) {
                                                    v = self.emit_val_own_retain(&v, rt);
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
                                        let ev_k = self.emit_val_own_retain(&ev, elem_ty.as_ref());
                                        if matches!(
                                            elem_ty.as_ref(),
                                            LTy::Int | LTy::Float | LTy::Bool | LTy::Str | LTy::Path | LTy::File
                                        ) {
                                            self.emit_arr_push_fast(oa, &ev_k, elem_ty.as_ref());
                                        } else {
                                            let tmp = self.reg();
                                            let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                                            let _ = writeln!(self.body, "  store {} {ev_k}, ptr {tmp}", elem_ty.ir_ty());
                                            let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {oa}, ptr {tmp})");
                                        }
                                        let _ = writeln!(self.body, "  br label %{step}");
                                    } else {
                                        let _ = writeln!(self.body, "  br label %{step}");
                                    }
                                }
                                "map" | "parMap" => {
                                    if let (Some(oa), Some(rp)) = (&out_arr, &lam_res_ptr) {
                                        if matches!(
                                            out_elem,
                                            LTy::Int | LTy::Float | LTy::Bool | LTy::Str | LTy::Path | LTy::File
                                        ) {
                                            let rv = self.reg();
                                            let _ = writeln!(self.body, "  {rv} = load {}, ptr {rp}", out_elem.ir_ty());
                                            self.emit_arr_push_fast(oa, &rv, &out_elem);
                                        } else {
                                            let _ = writeln!(self.body, "  call void @cune_arr_push_raw(ptr {oa}, ptr {rp})");
                                        }
                                    }
                                    let _ = writeln!(self.body, "  br label %{step}");
                                }
                                "any" => {
                                    if let (Some((srp, _)), Some(rp)) = (&scalar_res, &lam_res_ptr) {
                                        let pred = self.reg();
                                        let hit = self.lbl("lam_any");
                                        let _ = writeln!(self.body, "  {pred} = load i1, ptr {rp}");
                                        let _ = writeln!(self.body, "  br i1 {pred}, label %{hit}, label %{step}");
                                        let _ = writeln!(self.body, "{hit}:");
                                        let _ = writeln!(self.body, "  store i1 true, ptr {srp}");
                                        let _ = writeln!(self.body, "  br label %{end_l}");
                                    } else {
                                        let _ = writeln!(self.body, "  br label %{step}");
                                    }
                                }
                                "all" => {
                                    if let (Some((srp, _)), Some(rp)) = (&scalar_res, &lam_res_ptr) {
                                        let pred = self.reg();
                                        let miss = self.lbl("lam_all");
                                        let _ = writeln!(self.body, "  {pred} = load i1, ptr {rp}");
                                        let _ = writeln!(self.body, "  br i1 {pred}, label %{step}, label %{miss}");
                                        let _ = writeln!(self.body, "{miss}:");
                                        let _ = writeln!(self.body, "  store i1 false, ptr {srp}");
                                        let _ = writeln!(self.body, "  br label %{end_l}");
                                    } else {
                                        let _ = writeln!(self.body, "  br label %{step}");
                                    }
                                }
                                "count" => {
                                    if let (Some((srp, _)), Some(rp)) = (&scalar_res, &lam_res_ptr) {
                                        let pred = self.reg();
                                        let inc_l = self.lbl("lam_cnt");
                                        let _ = writeln!(self.body, "  {pred} = load i1, ptr {rp}");
                                        let _ = writeln!(self.body, "  br i1 {pred}, label %{inc_l}, label %{step}");
                                        let _ = writeln!(self.body, "{inc_l}:");
                                        let c0 = self.reg();
                                        let c1 = self.reg();
                                        let _ = writeln!(self.body, "  {c0} = load i64, ptr {srp}");
                                        let _ = writeln!(self.body, "  {c1} = add i64 {c0}, 1");
                                        let _ = writeln!(self.body, "  store i64 {c1}, ptr {srp}");
                                        let _ = writeln!(self.body, "  br label %{step}");
                                    } else {
                                        let _ = writeln!(self.body, "  br label %{step}");
                                    }
                                }
                                "find" => {
                                    if let (Some((srp, opt_ty)), Some(rp)) = (&scalar_res, &lam_res_ptr) {
                                        let pred = self.reg();
                                        let hit = self.lbl("lam_find");
                                        let _ = writeln!(self.body, "  {pred} = load i1, ptr {rp}");
                                        let _ = writeln!(self.body, "  br i1 {pred}, label %{hit}, label %{step}");
                                        let _ = writeln!(self.body, "{hit}:");
                                        let ev_f = self.emit_val_own_retain(&ev, elem_ty.as_ref());
                                        let w1 = self.reg();
                                        let w2 = self.reg();
                                        let _ = writeln!(self.body, "  {w1} = insertvalue {} zeroinitializer, i1 true, 0", opt_ty.ir_ty());
                                        let _ = writeln!(self.body, "  {w2} = insertvalue {} {w1}, {} {ev_f}, 1", opt_ty.ir_ty(), elem_ty.ir_ty());
                                        let _ = writeln!(self.body, "  store {} {w2}, ptr {srp}", opt_ty.ir_ty());
                                        let _ = writeln!(self.body, "  br label %{end_l}");
                                    } else {
                                        let _ = writeln!(self.body, "  br label %{step}");
                                    }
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
                            return if let Some(oa) = out_arr {
                                oa
                            } else if let Some((srp, rty)) = scalar_res {
                                let out = self.reg();
                                let _ = writeln!(self.body, "  {out} = load {}, ptr {srp}", rty.ir_ty());
                                out
                            } else {
                                "0".into()
                            };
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
                    "isEmpty" => {
                        let ln = self.reg();
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {ln} = call i64 @{pfx}_len(ptr {obj_v})");
                        let _ = writeln!(self.body, "  {r} = icmp eq i64 {ln}, 0");
                        return r;
                    }
                    "clear" => {
                        let _ = writeln!(self.body, "  call void @{pfx}_clear(ptr {obj_v})");
                        return "0".into();
                    }
                    "union" | "intersect" | "diff" if args.len() == 1 => {
                        let other = self.emit_expr(&args[0].value, Some(&obj_ty));
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @{pfx}_{field}(ptr {obj_v}, ptr {other})");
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
                    "isEmpty" => {
                        let ln = self.reg();
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {ln} = call i64 @{pfx}_len(ptr {obj_v})");
                        let _ = writeln!(self.body, "  {r} = icmp eq i64 {ln}, 0");
                        return r;
                    }
                    "clear" => {
                        let _ = writeln!(self.body, "  call void @{pfx}_clear(ptr {obj_v})");
                        return "0".into();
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
                    "values" => {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call ptr @{pfx}_values(ptr {obj_v})");
                        return r;
                    }
                    "set" if args.len() == 2 => {
                        let k = self.emit_expr(&args[0].value, Some(kty));
                        let v = self.emit_expr(&args[1].value, Some(vty));
                        if matches!(vty.as_ref(), LTy::Class(_) | LTy::Fn { .. }) && Self::is_borrowed_class_expr(&args[1].value) {
                            let _ = writeln!(self.body, "  call void @cune_retain(ptr {v})");
                        }
                        if **kty == LTy::Int && **vty == LTy::Int {
                            let _ = writeln!(self.body, "  call void @cune_imap_set_i64(ptr {obj_v}, i64 {k}, i64 {v})");
                            return "0".into();
                        }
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
                        if *elem_ty.as_ref() == LTy::Int {
                            let _ = writeln!(self.body, "  call void @cune_chan_send_i64(ptr {obj_v}, i64 {v})");
                            return "0".into();
                        }
                        if *elem_ty.as_ref() == LTy::Str {
                            let _ = writeln!(self.body, "  call void @cune_chan_send_str(ptr {obj_v}, ptr {v})");
                            return "0".into();
                        }
                        if matches!(elem_ty.as_ref(), LTy::Class(_))
                            && Self::is_borrowed_class_expr(&args[0].value)
                        {
                            let _ = writeln!(self.body, "  call void @cune_retain(ptr {v})");
                        } else if matches!(elem_ty.as_ref(), LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_)))
                            && Self::is_borrowed_class_expr(&args[0].value)
                        {
                            self.emit_opt_retain_val(&v, elem_ty);
                        }
                        let v = if matches!(elem_ty.as_ref(), LTy::Chan(_))
                            && Self::is_borrowed_class_expr(&args[0].value)
                        {
                            let c = self.reg();
                            let _ = writeln!(self.body, "  {c} = call ptr @cune_chan_clone(ptr {v})");
                            c
                        } else {
                            v
                        };
                        let tmp = self.reg();
                        let _ = writeln!(self.body, "  {tmp} = alloca {}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  store {} {v}, ptr {tmp}", elem_ty.ir_ty());
                        let _ = writeln!(self.body, "  call void @cune_chan_send_raw(ptr {obj_v}, ptr {tmp})");
                        return "0".into();
                    }
                    "recv" => {
                        let opt_ty = LTy::Opt(elem_ty.clone());
                        if *elem_ty.as_ref() == LTy::Int {
                            let okp = self.reg();
                            let ok = self.reg();
                            let v = self.reg();
                            let r1 = self.reg();
                            let r2 = self.reg();
                            let _ = writeln!(self.body, "  {okp} = alloca i1");
                            let _ = writeln!(self.body, "  {v} = call i64 @cune_chan_recv_i64(ptr {obj_v}, ptr {okp})");
                            let _ = writeln!(self.body, "  {ok} = load i1, ptr {okp}");
                            let _ = writeln!(self.body, "  {r1} = insertvalue %CuneOpt_i64 zeroinitializer, i1 {ok}, 0");
                            let _ = writeln!(self.body, "  {r2} = insertvalue %CuneOpt_i64 {r1}, i64 {v}, 1");
                            return r2;
                        }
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
                    let mut temp_args: Vec<(String, LTy)> = Vec::new();
                    for (i, p) in m.params.iter().enumerate() {
                        let pt = self.lty(&p.ty);
                        let av = if let Some(a) = ordered.get(i).and_then(|x| *x) {
                            let actual = self.infer_lty(&a.value);
                            let raw = self.emit_expr(&a.value, Some(&pt));
                            let coerced = self.coerce_val_to_lty(raw, &actual, &pt);
                            if !matches!(&a.value, Expr::Null(_))
                                && !Self::is_borrowed_class_expr(&a.value)
                                && Self::is_owned_temp_arg_ty(&pt)
                            {
                                temp_args.push((coerced.clone(), pt.clone()));
                            }
                            coerced
                        } else {
                            "zeroinitializer".into()
                        };
                        ac.push(format!("{} {av}", pt.ir_ty()));
                    }
                    let rt = self.ret_lty(&m.ret);
                    let ret_val = if rt == LTy::Void {
                        let _ = writeln!(self.body, "  call void @{cn}_{field}({})", ac.join(", "));
                        "0".into()
                    } else {
                        let r = self.reg();
                        let _ = writeln!(self.body, "  {r} = call {} @{cn}_{field}({})", rt.ir_ty(), ac.join(", "));
                        r
                    };
                    self.emit_release_temp_args(temp_args);
                    return ret_val;
                }
            }
        }
        "0".into()
    }

}
