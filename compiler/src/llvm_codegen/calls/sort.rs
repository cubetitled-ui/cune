//! Inline array sort implementation for LlvmCodegen.

use super::*;

impl LlvmCodegen {
    pub(in crate::llvm_codegen) fn emit_arr_sort_inline(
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

}
