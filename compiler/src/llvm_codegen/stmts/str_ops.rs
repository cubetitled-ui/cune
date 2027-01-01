//! String operations methods for LlvmCodegen.

use super::*;

impl LlvmCodegen {
    pub(in crate::llvm_codegen) fn str_index_parts<'a>(&self, e: &'a Expr) -> Option<(&'a Expr, &'a Expr)> {
        if let Expr::Index { object, index, .. } = e {
            if self.infer_lty(object) == LTy::Str {
                return Some((object.as_ref(), index.as_ref()));
            }
        }
        None
    }

    pub(in crate::llvm_codegen) fn str_idx_var_off(idx: &Expr, var_name: &str) -> Option<i64> {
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

    pub(in crate::llvm_codegen) fn push_str_byte_lens(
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

    pub(in crate::llvm_codegen) fn pop_str_byte_lens(&mut self, saved: Vec<(String, Option<(String, String)>)>) {
        for (sn, prev) in saved {
            if let Some(p) = prev {
                self.hoisted_str_byte_lens.insert(sn, p);
            } else {
                self.hoisted_str_byte_lens.remove(&sn);
            }
        }
    }

    pub(in crate::llvm_codegen) fn stmts_has_lambda(stmts: &[Stmt], cond: Option<&Expr>) -> bool {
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

    pub(in crate::llvm_codegen) fn stmts_uses_lines_on(stmts: &[Stmt], cond: Option<&Expr>, name: &str) -> bool {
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

    pub(in crate::llvm_codegen) fn collect_byte_at_str_vars(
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

    pub(in crate::llvm_codegen) fn collect_indexed_str_vars(&self, stmts: &[Stmt], out: &mut HashSet<String>) {
        fn walk_expr(cg: &LlvmCodegen, e: &Expr, out: &mut HashSet<String>) {
            if let Some((Expr::Ident(sn, _), _)) = cg.str_index_parts(e) {
                out.insert(sn.clone());
            }
            match e {
                Expr::Index { object, index, .. } => {
                    walk_expr(cg, object, out);
                    walk_expr(cg, index, out);
                }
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

    pub(in crate::llvm_codegen) fn collect_ascii_str_eqs(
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

    pub(in crate::llvm_codegen) fn try_emit_hoisted_ascii_byte(&mut self, e: &Expr) -> Option<String> {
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
    pub(in crate::llvm_codegen) fn emit_str_lit_cmp(&mut self, op: BinOp, ptr: &str, lit: u8) -> String {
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

}
