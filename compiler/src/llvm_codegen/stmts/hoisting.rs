//! Length hoisting optimization methods for LlvmCodegen.

use super::*;

impl LlvmCodegen {
    pub(in crate::llvm_codegen) fn lookup_hoisted_len(&self, key: &str) -> Option<String> {
        for m in self.hoisted_len.iter().rev() {
            if let Some(v) = m.get(key) {
                return Some(v.clone());
            }
        }
        None
    }

    pub(in crate::llvm_codegen) fn len_cache_key(&self, object: &Expr) -> Option<String> {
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

    pub(in crate::llvm_codegen) fn stmts_declares_name(stmts: &[Stmt], name: &str) -> bool {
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

    pub(in crate::llvm_codegen) fn collect_len_candidates(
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

    pub(in crate::llvm_codegen) fn stmts_passes_var_arg(stmts: &[Stmt], name: &str) -> bool {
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

    pub(in crate::llvm_codegen) fn emit_hoisted_len(&mut self, object: &Expr) -> Option<String> {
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
    pub(in crate::llvm_codegen) fn hoist_self_field_views(&mut self, body: &[Stmt]) -> Vec<String> {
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
    pub(in crate::llvm_codegen) fn hoist_local_arr_views(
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

    pub(in crate::llvm_codegen) fn push_len_hoist(&mut self, conds: &[&Expr], body: &[Stmt]) -> bool {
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

}
