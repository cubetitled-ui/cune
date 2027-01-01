//! Bound checking and binary operation methods for LlvmCodegen.

use super::*;

impl LlvmCodegen {
    /// Enter a loop scope that may reset the temporary string arena.
    pub(in crate::llvm_codegen) fn push_loop_pool_scope(&mut self, mark: Option<String>) {
        if mark.is_some() {
            self.str_persist_scopes.push(self.env.len().saturating_sub(1));
        }
        self.loop_pool_marks.push(mark);
    }

    pub(in crate::llvm_codegen) fn pop_loop_pool_scope(&mut self) {
        if let Some(mark) = self.loop_pool_marks.pop() {
            if mark.is_some() {
                self.str_persist_scopes.pop();
            }
        }
    }

    /// True when `obj` is an array declared outside the innermost resetting
    /// loop, so a `str` appended to it must survive that loop's arena rewind.
    pub(in crate::llvm_codegen) fn str_escape_needs_persist(&self, obj: &Expr) -> bool {
        let Some(&scope_depth) = self.str_persist_scopes.last() else {
            return false;
        };
        match obj {
            Expr::Ident(an, _) => self
                .env
                .iter()
                .rposition(|sc| sc.contains_key(an))
                .is_none_or(|d| d < scope_depth),
            _ => true,
        }
    }

    pub(in crate::llvm_codegen) fn emit_bin_val(&mut self, op: BinOp, ty: &LTy, lv: &str, rv: &str) -> String {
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
                if is_f {
                    let _ = writeln!(self.body, "  {r} = fdiv double {lv}, {rv}");
                } else {
                    self.emit_int_div_guard(lv, rv);
                    let _ = writeln!(self.body, "  {r} = sdiv i64 {lv}, {rv}");
                }
            }
            BinOp::Mod => {
                if is_f {
                    let _ = writeln!(self.body, "  {r} = frem double {lv}, {rv}");
                } else {
                    self.emit_int_div_guard(lv, rv);
                    let _ = writeln!(self.body, "  {r} = srem i64 {lv}, {rv}");
                }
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

    /// Guard integer division/remainder against zero and the `MIN / -1`
    /// overflow trap. For constant divisors LLVM removes these checks.
    pub(in crate::llvm_codegen) fn emit_int_div_guard(&mut self, lv: &str, rv: &str) {
        let zero_l = self.lbl("div_zero");
        let ovf_l = self.lbl("div_ovf");
        let ok_l = self.lbl("div_ok");
        let panic_ovf_l = self.lbl("div_ovf_panic");
        let is_zero = self.reg();
        let is_min = self.reg();
        let is_m1 = self.reg();
        let ovf = self.reg();
        let _ = writeln!(self.body, "  {is_zero} = icmp eq i64 {rv}, 0");
        let _ = writeln!(self.body, "  br i1 {is_zero}, label %{zero_l}, label %{ovf_l}");
        let _ = writeln!(self.body, "{zero_l}:");
        let zmsg = self.emit_str_ptr("division by zero");
        let _ = writeln!(self.body, "  call void @cune_panic(ptr {zmsg})");
        let _ = writeln!(self.body, "  unreachable");
        let _ = writeln!(self.body, "{ovf_l}:");
        let _ = writeln!(self.body, "  {is_min} = icmp eq i64 {lv}, -9223372036854775808");
        let _ = writeln!(self.body, "  {is_m1} = icmp eq i64 {rv}, -1");
        let _ = writeln!(self.body, "  {ovf} = and i1 {is_min}, {is_m1}");
        let _ = writeln!(self.body, "  br i1 {ovf}, label %{panic_ovf_l}, label %{ok_l}");
        let _ = writeln!(self.body, "{panic_ovf_l}:");
        let omsg = self.emit_str_ptr("integer overflow");
        let _ = writeln!(self.body, "  call void @cune_panic(ptr {omsg})");
        let _ = writeln!(self.body, "  unreachable");
        let _ = writeln!(self.body, "{ok_l}:");
    }

    pub(in crate::llvm_codegen) fn push_in_bounds_for_var(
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

    pub(in crate::llvm_codegen) fn pop_in_bounds_for_var(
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

    pub(in crate::llvm_codegen) fn emit_bounded_cursor_body(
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
