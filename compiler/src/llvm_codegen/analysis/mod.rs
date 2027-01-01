use super::*;

impl LlvmCodegen {
    pub(super) fn is_primitive_scalar(ty: &LTy) -> bool {
        matches!(ty, LTy::Int | LTy::Float | LTy::Bool | LTy::Enum(_))
    }

    pub(super) fn ty_cannot_hold_arena_str(&self, ty: &LTy) -> bool {
        let mut seen = HashSet::new();
        self.ty_cannot_hold_arena_str_rec(ty, &mut seen)
    }

    pub(super) fn ty_cannot_hold_arena_str_rec(&self, ty: &LTy, seen: &mut HashSet<String>) -> bool {
        match ty {
            LTy::Int | LTy::Float | LTy::Bool | LTy::Enum(_) | LTy::Void => true,
            LTy::Opt(inner) | LTy::Res(inner) => self.ty_cannot_hold_arena_str_rec(inner, seen),
            LTy::Class(cn) => {
                if !seen.insert(cn.clone()) {
                    return true;
                }
                let Some(cdecl) = self.classes.get(cn) else {
                    return false;
                };
                cdecl
                    .header_fields
                    .iter()
                    .chain(cdecl.body_fields.iter())
                    .all(|f| self.ty_cannot_hold_arena_str_rec(&self.lty(&f.ty), seen))
            }
            _ => false,
        }
    }

    /// A user function that takes only scalar/string values and returns a
    /// scalar/string/array-of-scalar-or-string/unit value cannot make
    /// loop-local temporary strings escape when its own body is pool-safe.
    pub(super) fn is_pool_safe_user_call(&self, name: &str) -> bool {
        let Some(f) = self.fns.get(name) else {
            return false;
        };
        let depth = self.alloc_scan_depth.get();
        if depth >= 4 {
            return false;
        }
        let scalar = |te: &TypeExpr| {
            matches!(
                self.lty(te),
                LTy::Int | LTy::Float | LTy::Bool | LTy::Str | LTy::Path | LTy::Enum(_)
            )
        };
        let ret_safe = |te: &TypeExpr| match self.lty(te) {
            LTy::Int | LTy::Float | LTy::Bool | LTy::Str | LTy::Path | LTy::Enum(_) => true,
            LTy::Array(el) => matches!(
                *el,
                LTy::Int | LTy::Float | LTy::Bool | LTy::Str | LTy::Path | LTy::Enum(_)
            ),
            LTy::Bytes => true,
            _ => false,
        };
        if !f.params.iter().all(|p| scalar(&p.ty)) {
            return false;
        }
        let ok_ret = match &f.ret {
            RetType::Unit | RetType::FallibleUnit => true,
            RetType::Value(te) | RetType::FallibleValue(te) => ret_safe(te),
        };
        if !ok_ret {
            return false;
        }
        let mut fn_locals: HashSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
        self.alloc_scan_depth.set(depth + 1);
        let ok_body = self.stmts_str_pool_safe(&f.body, &mut fn_locals);
        self.alloc_scan_depth.set(depth);
        ok_body
    }

    /// Whether a statement allocates strings on the loop's straight-line path.
    /// Allocations hidden only inside conditional/nested blocks (e.g. a print on a
    /// rare exit branch) must not force a pool mark/reset on every iteration.
    pub(super) fn stmts_has_direct_alloc(&self, stmts: &[Stmt]) -> bool {
        stmts.iter().any(|s| match s {
            Stmt::Let { init, .. }
            | Stmt::Expr(init, _)
            | Stmt::Return(Some(init), _)
            | Stmt::Fail(init, _)
            | Stmt::Defer(init, _) => self.expr_may_alloc_str(init),
            Stmt::Assign { target, value, .. } => {
                self.expr_may_alloc_str(target) || self.expr_may_alloc_str(value)
            }
            Stmt::Arena(body, _) => self.stmts_has_direct_alloc(body),
            _ => false,
        })
    }

    pub(super) fn can_reset_str_pool_in_loop(&self, body: &[Stmt], loop_var: &str) -> bool {
        if !self.stmts_has_direct_alloc(body) {
            return false;
        }
        let mut locals = HashSet::new();
        locals.insert(loop_var.to_string());
        self.stmts_str_pool_safe(body, &mut locals)
    }

    pub(super) fn expr_may_alloc_str(&self, e: &Expr) -> bool {
        match e {
            Expr::Str(..) => false,
            Expr::InterpStr(..) => true,
            Expr::Binary { op: BinOp::Add, lhs, rhs, .. } => {
                self.infer_lty(lhs) == LTy::Str
                    || self.expr_may_alloc_str(lhs)
                    || self.expr_may_alloc_str(rhs)
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.expr_may_alloc_str(lhs) || self.expr_may_alloc_str(rhs)
            }
            Expr::Unary { expr: inner, .. } => self.expr_may_alloc_str(inner),
            Expr::Field { object, .. } => self.expr_may_alloc_str(object),
            Expr::Index { object, index, .. } => {
                self.expr_may_alloc_str(object) || self.expr_may_alloc_str(index)
            }
            Expr::Or { lhs, rhs, .. } => {
                if self.expr_may_alloc_str(lhs) {
                    return true;
                }
                match rhs {
                    OrRhs::Value(d) | OrRhs::Retry(d) => self.expr_may_alloc_str(d),
                    OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => self.stmts_may_alloc_str(b),
                    OrRhs::Return(Some(e)) | OrRhs::Fail(e) => self.expr_may_alloc_str(e),
                    OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => false,
                }
            }
            Expr::Call { callee, args, .. } => {
                if args.iter().any(|a| self.expr_may_alloc_str(&a.value)) {
                    return true;
                }
                match callee.as_ref() {
                    Expr::Ident(name, _) => {
                        matches!(name.as_str(), "str" | "print" | "eprint" | "assert")
                            || self.fn_may_alloc_str(name)
                    }
                    Expr::Field { object, field, .. } => {
                        self.expr_may_alloc_str(object)
                            || matches!(
                                field.as_str(),
                                "split" | "lines" | "trim" | "strip" | "upper" | "lower"
                                    | "slice" | "replace" | "reverse" | "chars"
                                    | "padLeft" | "padRight" | "repeat"
                                    | "readLine" | "readAll" | "write" | "writeln" | "ewrite"
                            )
                    }
                    _ => true,
                }
            }
            _ => false,
        }
    }

    pub(super) fn fn_may_alloc_str(&self, name: &str) -> bool {
        let Some(f) = self.fns.get(name) else {
            return false;
        };
        let depth = self.alloc_scan_depth.get();
        if depth >= 4 {
            return true;
        }
        self.alloc_scan_depth.set(depth + 1);
        let r = self.stmts_may_alloc_str(&f.body);
        self.alloc_scan_depth.set(depth);
        r
    }

    pub(super) fn stmts_may_alloc_str(&self, stmts: &[Stmt]) -> bool {
        stmts.iter().any(|s| match s {
            Stmt::Let { init, .. } | Stmt::Expr(init, _) | Stmt::Return(Some(init), _) => {
                self.expr_may_alloc_str(init)
            }
            Stmt::Assign { target, value, .. } => {
                self.expr_may_alloc_str(target) || self.expr_may_alloc_str(value)
            }
            Stmt::If { cond, then_body, else_body, .. } => {
                self.expr_may_alloc_str(cond)
                    || self.stmts_may_alloc_str(then_body)
                    || else_body.as_ref().is_some_and(|eb| self.stmts_may_alloc_str(eb))
            }
            Stmt::IfLet { expr, then_body, else_body, .. } => {
                self.expr_may_alloc_str(expr)
                    || self.stmts_may_alloc_str(then_body)
                    || else_body.as_ref().is_some_and(|eb| self.stmts_may_alloc_str(eb))
            }
            Stmt::ForWhile { cond, body, .. } => {
                self.expr_may_alloc_str(cond) || self.stmts_may_alloc_str(body)
            }
            Stmt::ForIn { body, .. } | Stmt::Arena(body, _) => self.stmts_may_alloc_str(body),
            _ => false,
        })
    }

    pub(super) fn expr_str_pool_safe(&self, e: &Expr, locals: &HashSet<String>) -> bool {
        match e {
            Expr::Int(..) | Expr::Float(..) | Expr::Bool(..) | Expr::Str(..) | Expr::Null(..) => true,
            Expr::Ident(..) => true,
            Expr::Binary { lhs, rhs, .. } => {
                self.expr_str_pool_safe(lhs, locals) && self.expr_str_pool_safe(rhs, locals)
            }
            Expr::Unary { expr: inner, .. } => self.expr_str_pool_safe(inner, locals),
            Expr::Field { object, .. } => self.expr_str_pool_safe(object, locals),
            Expr::Index { object, index, .. } => {
                self.expr_str_pool_safe(object, locals) && self.expr_str_pool_safe(index, locals)
            }
            Expr::InterpStr(segs, _) => segs.iter().all(|sg| match sg {
                InterpSegment::Text(_) => true,
                InterpSegment::Expr { expr: ie, .. } => self.expr_str_pool_safe(ie, locals),
            }),
            Expr::Array(elems, _) | Expr::Set(elems, _) => {
                elems.iter().all(|e| self.expr_str_pool_safe(e, locals))
            }
            Expr::Map(entries, _) => entries.iter().all(|(k, v)| {
                self.expr_str_pool_safe(k, locals) && self.expr_str_pool_safe(v, locals)
            }),
            Expr::Slice { object, start, end, .. } => {
                self.expr_str_pool_safe(object, locals)
                    && start.as_ref().is_none_or(|e| self.expr_str_pool_safe(e, locals))
                    && end.as_ref().is_none_or(|e| self.expr_str_pool_safe(e, locals))
            }
            Expr::ChainedCmp { first, ops, .. } => {
                self.expr_str_pool_safe(first, locals)
                    && ops.iter().all(|(_, e)| self.expr_str_pool_safe(e, locals))
            }
            Expr::If { cond, then_body, else_body, .. } => {
                if !self.expr_str_pool_safe(cond, locals) {
                    return false;
                }
                let mut tb = locals.clone();
                if !self.stmts_str_pool_safe(then_body, &mut tb) {
                    return false;
                }
                let mut eb = locals.clone();
                self.stmts_str_pool_safe(else_body, &mut eb)
            }
            Expr::New { args, .. } => args
                .iter()
                .all(|a| self.expr_str_pool_safe(&a.value, locals)),
            Expr::Try { expr: ie, .. } => self.expr_str_pool_safe(ie, locals),
            Expr::Switch { scrutinee, arms, .. } => {
                if !self.expr_str_pool_safe(scrutinee, locals) {
                    return false;
                }
                arms.iter().all(|arm| self.expr_str_pool_safe(&arm.body, locals))
            }
            Expr::Or { lhs, rhs, .. } => {
                if !self.expr_str_pool_safe(lhs, locals) {
                    return false;
                }
                match rhs {
                    OrRhs::Value(d) | OrRhs::Retry(d) => self.expr_str_pool_safe(d, locals),
                    OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                        let mut sub = locals.clone();
                        self.stmts_str_pool_safe(b, &mut sub)
                    }
                    OrRhs::Return(Some(e)) | OrRhs::Fail(e) => self.expr_str_pool_safe(e, locals),
                    OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => true,
                }
            }
            Expr::Call { callee, args, .. } => {
                if !args.iter().all(|a| self.expr_str_pool_safe(&a.value, locals)) {
                    return false;
                }
                match callee.as_ref() {
                    Expr::Ident(name, _) => {
                        matches!(
                            name.as_str(),
                            "parseInt" | "parseFloat" | "int" | "float" | "bool" | "str"
                                | "print" | "eprint" | "assert" | "len" | "abs" | "min" | "max"
                        ) || self.is_pool_safe_user_call(name)
                    }
                    Expr::Field { object, field, .. } => {
                        if !self.expr_str_pool_safe(object, locals) {
                            return false;
                        }
                        match field.as_str() {
                            "split" | "splitOnce" | "len" | "isEmpty" | "get" | "has" | "contains"
                            | "startsWith" | "endsWith" | "find" | "findFrom" | "indexOf" | "count" | "trim"
                            | "trimStart" | "trimEnd" | "strip" | "upper" | "lower" | "toUpper"
                            | "toLower" | "slice" | "substring" | "byteAt" | "charAt" | "replace"
                            | "reverse" | "chars" | "lines" | "join" | "keys" | "values"
                            | "padLeft" | "padRight" | "repeat" | "parseInt" | "parseFloat"
                            | "write" | "writeln" | "ewrite" | "readLine" | "sqrt" | "sin"
                            | "cos" | "tan" | "asin" | "acos" | "atan" | "atan2" | "hypot"
                            | "pow" | "log" | "exp" | "log2" | "log10" | "min" | "max" | "clamp"
                            | "abs" | "floor" | "ceil" | "round" | "trunc" => true,
                            "add" => matches!(self.infer_lty(object), LTy::Set(_)),
                            "remove" => matches!(
                                self.infer_lty(object),
                                LTy::Set(_) | LTy::Map(_, _) | LTy::Array(_)
                            ),
                            "set" => matches!(
                                self.infer_lty(object),
                                LTy::Map(_, ref v) if self.ty_cannot_hold_arena_str(v)
                            ),
                            "append" => match object.as_ref() {
                                Expr::Ident(an, _) => {
                                    if locals.contains(an) {
                                        args.iter().all(|a| {
                                            self.expr_is_owned_pool_local(&a.value, locals)
                                                || self.expr_known_lty(&a.value).is_some_and(|t| {
                                                    Self::is_primitive_scalar(&t)
                                                        || matches!(t, LTy::Str | LTy::Path)
                                                })
                                        })
                                    } else {
                                        matches!(
                                            self.lookup_slot(an).map(|s| s.ty),
                                            Some(LTy::Array(ref el))
                                                if Self::is_primitive_scalar(el)
                                                    || matches!(
                                                        el.as_ref(),
                                                        LTy::Str | LTy::Path | LTy::File
                                                    )
                                        )
                                    }
                                }
                                _ => false,
                            },
                            _ => false,
                        }
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Resolve an expression's type only when genuinely known, returning `None`
    /// for unresolved identifiers/fields instead of `infer_lty`'s `LTy::Int` fallback.
    pub(super) fn expr_known_lty(&self, e: &Expr) -> Option<LTy> {
        match e {
            Expr::Int(..) => Some(LTy::Int),
            Expr::Float(..) => Some(LTy::Float),
            Expr::Bool(..) => Some(LTy::Bool),
            Expr::Str(..) | Expr::InterpStr(..) => Some(LTy::Str),
            Expr::Ident(n, _) => {
                if let Some((_, ty)) = self
                    .extra_types
                    .borrow()
                    .iter()
                    .rev()
                    .find(|(k, _)| k == n)
                {
                    return Some(ty.clone());
                }
                if let Some(s) = self.lookup_slot(n) {
                    return Some(s.ty);
                }
                if let Some(cn) = &self.current_class {
                    if let Some((_, ty)) = self.class_field_idx.get(cn).and_then(|m| m.get(n)) {
                        return Some(ty.clone());
                    }
                }
                if let Some(cv) = self.consts.get(n) {
                    return self.expr_known_lty(cv);
                }
                None
            }
            Expr::New { class_name, .. } if class_name == "Path" => Some(LTy::Path),
            Expr::New { class_name, .. } => Some(LTy::Class(class_name.clone())),
            Expr::Field { object, field, .. } => {
                if let LTy::Class(cn) = self.expr_known_lty(object)? {
                    return self
                        .class_field_idx
                        .get(&cn)
                        .and_then(|m| m.get(field))
                        .map(|(_, ty)| ty.clone());
                }
                if field == "message" {
                    return Some(LTy::Str);
                }
                None
            }
            Expr::Index { object, .. } => match self.expr_known_lty(object)? {
                LTy::Array(inner) => Some(*inner),
                LTy::Bytes => Some(LTy::Int),
                LTy::Map(_, val) => Some(*val),
                LTy::Str => Some(LTy::Str),
                _ => None,
            },
            Expr::Unary { op: UnaryOp::Not, .. } => Some(LTy::Bool),
            Expr::Unary { op: UnaryOp::BitNot, .. } => Some(LTy::Int),
            Expr::ChainedCmp { .. } => Some(LTy::Bool),
            Expr::Binary { op, .. }
                if matches!(
                    op,
                    BinOp::Eq
                        | BinOp::NotEq
                        | BinOp::Lt
                        | BinOp::LtEq
                        | BinOp::Gt
                        | BinOp::GtEq
                        | BinOp::And
                        | BinOp::Or
                        | BinOp::In
                ) =>
            {
                Some(LTy::Bool)
            }
            _ => None,
        }
    }

    pub(super) fn expr_is_owned_pool_local(&self, e: &Expr, locals: &HashSet<String>) -> bool {
        if self
            .expr_known_lty(e)
            .is_some_and(|t| Self::is_primitive_scalar(&t))
        {
            return true;
        }
        let elem_ok = |x: &Expr| {
            self.expr_is_owned_pool_local(x, locals)
                || self.expr_known_lty(x).is_some_and(|t| {
                    Self::is_primitive_scalar(&t) || matches!(t, LTy::Str | LTy::Path)
                })
        };
        match e {
            Expr::Int(..)
            | Expr::Float(..)
            | Expr::Bool(..)
            | Expr::Str(..)
            | Expr::Null(..)
            | Expr::InterpStr(..)
            | Expr::ChainedCmp { .. } => true,
            Expr::Array(elems, _) | Expr::Set(elems, _) => elems.iter().all(elem_ok),
            Expr::Map(entries, _) => entries.iter().all(|(k, v)| elem_ok(k) && elem_ok(v)),
            Expr::New { args, .. } => args.iter().all(|a| elem_ok(&a.value)),
            Expr::Slice { object, .. } => self.expr_is_owned_pool_local(object, locals),
            Expr::Ident(n, _) => {
                locals.contains(n)
                    || self
                        .lookup_slot(n)
                        .is_some_and(|sl| Self::is_primitive_scalar(&sl.ty))
            }
            Expr::Binary { op, lhs, rhs, .. } => {
                matches!(
                    op,
                    BinOp::Eq
                        | BinOp::NotEq
                        | BinOp::Lt
                        | BinOp::LtEq
                        | BinOp::Gt
                        | BinOp::GtEq
                        | BinOp::And
                        | BinOp::Or
                        | BinOp::In
                        | BinOp::BitAnd
                        | BinOp::BitOr
                        | BinOp::BitXor
                        | BinOp::Shl
                        | BinOp::Shr
                        | BinOp::UShr
                ) || (!matches!(self.expr_known_lty(lhs), Some(LTy::Class(_)))
                    && !matches!(self.expr_known_lty(rhs), Some(LTy::Class(_)))
                    && self.expr_is_owned_pool_local(lhs, locals)
                    && self.expr_is_owned_pool_local(rhs, locals))
            }
            Expr::Unary { op, expr, .. } => {
                matches!(op, UnaryOp::Not | UnaryOp::BitNot)
                    || (!matches!(self.expr_known_lty(expr), Some(LTy::Class(_)))
                        && self.expr_is_owned_pool_local(expr, locals))
            }
            Expr::Field { object, .. } => self.expr_is_owned_pool_local(object, locals),
            Expr::Index { object, .. } => self.expr_is_owned_pool_local(object, locals),
            Expr::Call { callee, .. } => match callee.as_ref() {
                Expr::Field { field, .. } => matches!(
                    field.as_str(),
                    "split" | "chars" | "lines" | "keys" | "values" | "upper" | "lower"
                        | "toUpper" | "toLower" | "replace" | "reverse" | "repeat"
                        | "padLeft" | "padRight" | "join" | "readAll" | "readLine"
                        | "slice" | "substring" | "byteSlice"
                ),
                Expr::Ident(n, _) => matches!(
                    n.as_str(),
                    "str" | "fmt" | "format" | "parseInt" | "parseFloat" | "int" | "float"
                        | "bool" | "len" | "abs" | "min" | "max"
                ),
                _ => false,
            },
            Expr::Or { lhs, rhs, .. } => {
                self.expr_is_owned_pool_local(lhs, locals)
                    && match rhs {
                        OrRhs::Value(d) | OrRhs::Retry(d) => {
                            self.expr_is_owned_pool_local(d, locals)
                        }
                        OrRhs::Return(_) | OrRhs::Fail(_) | OrRhs::Break | OrRhs::Continue => true,
                        OrRhs::Block(_) | OrRhs::ErrBlock { .. } => false,
                    }
            }
            Expr::Try { expr, .. } => self.expr_is_owned_pool_local(expr, locals),
            _ => false,
        }
    }

    pub(super) fn stmts_has_non_scalar_return(&self, stmts: &[Stmt]) -> bool {
        fn in_expr(cg: &LlvmCodegen, e: &Expr) -> bool {
            match e {
                Expr::Or { lhs, rhs, .. } => {
                    in_expr(cg, lhs)
                        || match rhs {
                            OrRhs::Return(Some(re)) | OrRhs::Fail(re) => {
                                !matches!(&**re, Expr::Str(..))
                                    && !cg.ty_cannot_hold_arena_str(&cg.infer_lty(re))
                            }
                            OrRhs::Value(v) | OrRhs::Retry(v) => in_expr(cg, v),
                            OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                                cg.stmts_has_non_scalar_return(b)
                            }
                            OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => false,
                        }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    in_expr(cg, cond)
                        || cg.stmts_has_non_scalar_return(then_body)
                        || cg.stmts_has_non_scalar_return(else_body)
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    in_expr(cg, scrutinee) || arms.iter().any(|a| in_expr(cg, &a.body))
                }
                Expr::Call { callee, args, .. } => {
                    in_expr(cg, callee) || args.iter().any(|a| in_expr(cg, &a.value))
                }
                Expr::Binary { lhs, rhs, .. } => in_expr(cg, lhs) || in_expr(cg, rhs),
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => in_expr(cg, expr),
                Expr::Field { object, .. } => in_expr(cg, object),
                Expr::Index { object, index, .. } => in_expr(cg, object) || in_expr(cg, index),
                _ => false,
            }
        }
        for s in stmts {
            let hit = match s {
                Stmt::Return(Some(e), _) | Stmt::Fail(e, _) => {
                    !matches!(e, Expr::Str(..)) && !self.ty_cannot_hold_arena_str(&self.infer_lty(e))
                }
                Stmt::Let { init, .. } | Stmt::Expr(init, _) | Stmt::Defer(init, _) => {
                    in_expr(self, init)
                }
                Stmt::Assign { target, value, .. } => in_expr(self, target) || in_expr(self, value),
                Stmt::If { cond, then_body, else_body, .. } => {
                    in_expr(self, cond)
                        || self.stmts_has_non_scalar_return(then_body)
                        || else_body
                            .as_ref()
                            .is_some_and(|eb| self.stmts_has_non_scalar_return(eb))
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    in_expr(self, expr)
                        || self.stmts_has_non_scalar_return(then_body)
                        || else_body
                            .as_ref()
                            .is_some_and(|eb| self.stmts_has_non_scalar_return(eb))
                }
                Stmt::ForWhile { cond, body, .. } => {
                    in_expr(self, cond) || self.stmts_has_non_scalar_return(body)
                }
                Stmt::ForIn { iter, body, .. } => {
                    in_expr(self, iter) || self.stmts_has_non_scalar_return(body)
                }
                Stmt::Arena(b, _) => self.stmts_has_non_scalar_return(b),
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
            };
            if hit {
                return true;
            }
        }
        false
    }

    pub(super) fn stmts_str_pool_safe(&self, stmts: &[Stmt], locals: &mut HashSet<String>) -> bool {
        for s in stmts {
            match s {
                Stmt::Let { name, init, .. } => {
                    if !self.expr_str_pool_safe(init, locals) {
                        return false;
                    }
                    if self.expr_is_owned_pool_local(init, locals) {
                        locals.insert(name.clone());
                    } else {
                        locals.remove(name);
                    }
                }
                Stmt::Assign { target, value, .. } => {
                    if !self.expr_str_pool_safe(value, locals) {
                        return false;
                    }
                    let val_owned_or_immut = self.expr_is_owned_pool_local(value, locals)
                        || self.expr_known_lty(value).is_some_and(|t| {
                            Self::is_primitive_scalar(&t) || matches!(t, LTy::Str | LTy::Path)
                        });
                    match target {
                        Expr::Ident(n, _) => {
                            if locals.contains(n) {
                                if !self.expr_is_owned_pool_local(value, locals) {
                                    locals.remove(n);
                                }
                            } else {
                                let ok = self
                                    .lookup_slot(n)
                                    .is_some_and(|sl| Self::is_primitive_scalar(&sl.ty));
                                if !ok {
                                    return false;
                                }
                            }
                        }
                        Expr::Field { object, .. } => {
                            if !self.expr_str_pool_safe(object, locals) {
                                return false;
                            }
                            let ok = match object.as_ref() {
                                Expr::Ident(n, _) if locals.contains(n) => {
                                    if !val_owned_or_immut {
                                        locals.remove(n);
                                    }
                                    true
                                }
                                _ => self
                                    .expr_known_lty(target)
                                    .is_some_and(|t| Self::is_primitive_scalar(&t)),
                            };
                            if !ok {
                                return false;
                            }
                        }
                        Expr::Index { object, index, .. } => {
                            if !self.expr_str_pool_safe(index, locals) {
                                return false;
                            }
                            let ok = match object.as_ref() {
                                Expr::Ident(cn, _) if locals.contains(cn) => {
                                    if !val_owned_or_immut {
                                        locals.remove(cn);
                                    }
                                    true
                                }
                                Expr::Ident(cn, _) => match self.lookup_slot(cn).map(|sl| sl.ty) {
                                    // `cune_map_set_raw` copies str keys to owned Rust Strings.
                                    Some(LTy::Map(_, v)) => self.ty_cannot_hold_arena_str(&v),
                                    Some(LTy::Array(el)) => Self::is_primitive_scalar(&el),
                                    _ => false,
                                },
                                _ => false,
                            };
                            if !ok {
                                return false;
                            }
                        }
                        _ => return false,
                    }
                }
                Stmt::Expr(e, _) => {
                    if !self.expr_str_pool_safe(e, locals) {
                        return false;
                    }
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    if !self.expr_str_pool_safe(cond, locals) {
                        return false;
                    }
                    let mut tb = locals.clone();
                    if !self.stmts_str_pool_safe(then_body, &mut tb) {
                        return false;
                    }
                    if let Some(eb) = else_body {
                        let mut elb = locals.clone();
                        if !self.stmts_str_pool_safe(eb, &mut elb) {
                            return false;
                        }
                        locals.retain(|k| tb.contains(k) && elb.contains(k));
                    } else {
                        locals.retain(|k| tb.contains(k));
                    }
                }
                Stmt::IfLet { name, expr, then_body, else_body, .. } => {
                    if !self.expr_str_pool_safe(expr, locals) {
                        return false;
                    }
                    let mut tb = locals.clone();
                    if self.expr_is_owned_pool_local(expr, locals) {
                        tb.insert(name.clone());
                    } else {
                        tb.remove(name);
                    }
                    if !self.stmts_str_pool_safe(then_body, &mut tb) {
                        return false;
                    }
                    if let Some(eb) = else_body {
                        let mut elb = locals.clone();
                        if !self.stmts_str_pool_safe(eb, &mut elb) {
                            return false;
                        }
                        locals.retain(|k| tb.contains(k) && elb.contains(k));
                    } else {
                        locals.retain(|k| tb.contains(k));
                    }
                }
                Stmt::Arena(inner, _) => {
                    let mut sub = locals.clone();
                    if !self.stmts_str_pool_safe(inner, &mut sub) {
                        return false;
                    }
                    locals.retain(|k| sub.contains(k));
                }
                Stmt::Return(e, _) => {
                    if let Some(expr) = e {
                        if !self.expr_str_pool_safe(expr, locals) {
                            return false;
                        }
                    }
                }
                Stmt::Fail(e, _) => {
                    if !self.expr_str_pool_safe(e, locals) {
                        return false;
                    }
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
                Stmt::ForWhile { cond, body, .. } => {
                    if !self.expr_str_pool_safe(cond, locals) {
                        return false;
                    }
                    let mut sub = locals.clone();
                    if !self.stmts_str_pool_safe(body, &mut sub) {
                        return false;
                    }
                    locals.retain(|k| sub.contains(k));
                }
                Stmt::ForIn { key_var, var_name, iter, body, .. } => {
                    let iter_ok = match iter {
                        Expr::Range { start, end, .. } => {
                            self.expr_str_pool_safe(start, locals)
                                && self.expr_str_pool_safe(end, locals)
                        }
                        _ => self.expr_str_pool_safe(iter, locals),
                    };
                    if !iter_ok {
                        return false;
                    }
                    let mut sub = locals.clone();
                    if matches!(iter, Expr::Range { .. })
                        || self.expr_is_owned_pool_local(iter, locals)
                    {
                        sub.insert(var_name.clone());
                    } else {
                        sub.remove(var_name);
                    }
                    if let Some(kv) = key_var {
                        if matches!(iter, Expr::Range { .. })
                            || matches!(self.infer_lty(iter), LTy::Array(_) | LTy::Bytes)
                            || self.expr_is_owned_pool_local(iter, locals)
                        {
                            sub.insert(kv.clone());
                        } else {
                            sub.remove(kv);
                        }
                    }
                    if !self.stmts_str_pool_safe(body, &mut sub) {
                        return false;
                    }
                    locals.retain(|k| {
                        k == var_name || key_var.as_deref() == Some(k.as_str()) || sub.contains(k)
                    });
                }
                _ => return false,
            }
        }
        true
    }

    pub(super) fn type_uses_channel(te: &TypeExpr) -> bool {
        match te {
            TypeExpr::Named(name, args) => {
                name == "Channel" || args.iter().any(Self::type_uses_channel)
            }
            TypeExpr::Array(inner)
            | TypeExpr::Set(inner)
            | TypeExpr::Optional(inner) => Self::type_uses_channel(inner),
            TypeExpr::Fn { params, ret, .. } => {
                params.iter().any(Self::type_uses_channel)
                    || ret.as_ref().is_some_and(|r| Self::type_uses_channel(r))
            }
        }
    }

    pub(super) fn ret_uses_channel(rt: &RetType) -> bool {
        match rt {
            RetType::Unit | RetType::FallibleUnit => false,
            RetType::Value(te) | RetType::FallibleValue(te) => Self::type_uses_channel(te),
        }
    }

    pub(super) fn expr_uses_concurrency(e: &Expr) -> bool {
        match e {
            Expr::Ident(n, _) => n == "spawn" || n == "Channel",
            Expr::InterpStr(segs, _) => segs.iter().any(|sg| match sg {
                InterpSegment::Expr { expr, .. } => Self::expr_uses_concurrency(expr),
                InterpSegment::Text(_) => false,
            }),
            Expr::Array(es, _) | Expr::Set(es, _) => es.iter().any(Self::expr_uses_concurrency),
            Expr::Map(entries, _) => entries
                .iter()
                .any(|(k, v)| Self::expr_uses_concurrency(k) || Self::expr_uses_concurrency(v)),
            Expr::New { args, .. } => args.iter().any(|a| Self::expr_uses_concurrency(&a.value)),
            Expr::Call { callee, args, .. } => {
                if let Expr::Ident(n, _) = callee.as_ref() {
                    if n == "spawn" {
                        return true;
                    }
                }
                if let Expr::Field { field, .. } = callee.as_ref() {
                    if field == "parMap" {
                        return true;
                    }
                }
                Self::expr_uses_concurrency(callee)
                    || args.iter().any(|a| Self::expr_uses_concurrency(&a.value))
            }
            Expr::Field { object, .. }
            | Expr::Unary { expr: object, .. }
            | Expr::Try { expr: object, .. } => Self::expr_uses_concurrency(object),
            Expr::Index { object, index, .. } => {
                Self::expr_uses_concurrency(object) || Self::expr_uses_concurrency(index)
            }
            Expr::Slice { object, start, end, .. } => {
                Self::expr_uses_concurrency(object)
                    || start.as_ref().is_some_and(|x| Self::expr_uses_concurrency(x))
                    || end.as_ref().is_some_and(|x| Self::expr_uses_concurrency(x))
            }
            Expr::Range { start, end, .. } => {
                Self::expr_uses_concurrency(start) || Self::expr_uses_concurrency(end)
            }
            Expr::Binary { lhs, rhs, .. } => {
                Self::expr_uses_concurrency(lhs) || Self::expr_uses_concurrency(rhs)
            }
            Expr::ChainedCmp { first, ops, .. } => {
                Self::expr_uses_concurrency(first)
                    || ops.iter().any(|(_, x)| Self::expr_uses_concurrency(x))
            }
            Expr::Or { lhs, rhs, .. } => {
                Self::expr_uses_concurrency(lhs)
                    || match rhs {
                        OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => {
                            Self::expr_uses_concurrency(v)
                        }
                        OrRhs::Return(Some(v)) => Self::expr_uses_concurrency(v),
                        OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => false,
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            Self::stmts_use_concurrency(b)
                        }
                    }
            }
            Expr::Switch { scrutinee, arms, .. } => {
                Self::expr_uses_concurrency(scrutinee)
                    || arms.iter().any(|a| Self::expr_uses_concurrency(&a.body))
            }
            Expr::If { cond, then_body, else_body, .. } => {
                Self::expr_uses_concurrency(cond)
                    || Self::stmts_use_concurrency(then_body)
                    || Self::stmts_use_concurrency(else_body)
            }
            Expr::Lambda { body, .. } => Self::stmts_use_concurrency(body),
            Expr::Int(..)
            | Expr::Float(..)
            | Expr::Bool(..)
            | Expr::Null(..)
            | Expr::Str(..)
            | Expr::EnumShorthand(..) => false,
        }
    }

    pub(super) fn stmts_use_concurrency(stmts: &[Stmt]) -> bool {
        for s in stmts {
            let hit = match s {
                Stmt::Let { ty, init, .. } => {
                    ty.as_ref().is_some_and(Self::type_uses_channel)
                        || Self::expr_uses_concurrency(init)
                }
                Stmt::Assign { target, value, .. } => {
                    Self::expr_uses_concurrency(target) || Self::expr_uses_concurrency(value)
                }
                Stmt::Return(Some(e), _)
                | Stmt::Fail(e, _)
                | Stmt::Defer(e, _)
                | Stmt::Expr(e, _) => Self::expr_uses_concurrency(e),
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
                Stmt::Arena(b, _) => Self::stmts_use_concurrency(b),
                Stmt::If { cond, then_body, else_body, .. } => {
                    Self::expr_uses_concurrency(cond)
                        || Self::stmts_use_concurrency(then_body)
                        || else_body.as_ref().is_some_and(|b| Self::stmts_use_concurrency(b))
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    Self::expr_uses_concurrency(expr)
                        || Self::stmts_use_concurrency(then_body)
                        || else_body.as_ref().is_some_and(|b| Self::stmts_use_concurrency(b))
                }
                Stmt::ForWhile { cond, body, .. } => {
                    Self::expr_uses_concurrency(cond) || Self::stmts_use_concurrency(body)
                }
                Stmt::ForIn { iter, body, .. } => {
                    Self::expr_uses_concurrency(iter) || Self::stmts_use_concurrency(body)
                }
            };
            if hit {
                return true;
            }
        }
        false
    }

    pub(super) fn program_has_concurrency(prog: &Program) -> bool {
        let fn_uses = |f: &FnDecl| -> bool {
            f.params.iter().any(|p| Self::type_uses_channel(&p.ty))
                || Self::ret_uses_channel(&f.ret)
                || Self::stmts_use_concurrency(&f.body)
        };
        for item in &prog.items {
            match item {
                Item::Fn(f) => {
                    if fn_uses(f) {
                        return true;
                    }
                }
                Item::Class(c) => {
                    if c.header_fields
                        .iter()
                        .chain(c.body_fields.iter())
                        .any(|fl| Self::type_uses_channel(&fl.ty) || fl.default.as_ref().is_some_and(Self::expr_uses_concurrency))
                        || c.methods.iter().any(fn_uses)
                    {
                        return true;
                    }
                }
                Item::Trait(t) => {
                    if t.methods
                        .iter()
                        .any(|m| m.params.iter().any(|p| Self::type_uses_channel(&p.ty)) || Self::ret_uses_channel(&m.ret))
                    {
                        return true;
                    }
                }
                Item::Impl(imp) => {
                    if imp.methods.iter().any(fn_uses) {
                        return true;
                    }
                }
                Item::ExternFn(ef) => {
                    if ef.params.iter().any(|p| Self::type_uses_channel(&p.ty))
                        || Self::ret_uses_channel(&ef.ret)
                    {
                        return true;
                    }
                }
                Item::Const(_) | Item::Enum(_) => {}
            }
        }
        false
    }

    pub(super) fn is_fresh_owned_str_expr(e: &Expr) -> bool {
        match e {
            Expr::InterpStr(..) => true,
            Expr::Binary { op: BinOp::Add, .. } => true,
            Expr::Call { callee, .. } => match callee.as_ref() {
                Expr::Ident(n, _) => matches!(n.as_str(), "str" | "fmt" | "format"),
                Expr::Field { field, .. } => matches!(
                    field.as_str(),
                    "upper" | "lower" | "toUpper" | "toLower" | "replace" | "reverse"
                        | "repeat" | "padLeft" | "padRight" | "join" | "readAll" | "readLine"
                ),
                _ => false,
            },
            Expr::Or { lhs, rhs, .. } => {
                Self::is_fresh_owned_str_expr(lhs)
                    && match rhs {
                        OrRhs::Value(d) | OrRhs::Retry(d) => Self::is_fresh_owned_str_expr(d),
                        OrRhs::Return(_) | OrRhs::Fail(_) | OrRhs::Break | OrRhs::Continue => true,
                        OrRhs::Block(_) | OrRhs::ErrBlock { .. } => false,
                    }
            }
            Expr::Try { expr, .. } => Self::is_fresh_owned_str_expr(expr),
            _ => false,
        }
    }

    pub(super) fn count_ident_in_expr(e: &Expr, name: &str) -> usize {
        match e {
            Expr::Ident(n, _) => usize::from(n == name),
            Expr::InterpStr(segs, _) => segs
                .iter()
                .map(|sg| match sg {
                    InterpSegment::Expr { expr, .. } => Self::count_ident_in_expr(expr, name),
                    InterpSegment::Text(_) => 0,
                })
                .sum(),
            Expr::Array(es, _) | Expr::Set(es, _) => {
                es.iter().map(|x| Self::count_ident_in_expr(x, name)).sum()
            }
            Expr::Map(entries, _) => entries
                .iter()
                .map(|(k, v)| {
                    Self::count_ident_in_expr(k, name) + Self::count_ident_in_expr(v, name)
                })
                .sum(),
            Expr::New { args, .. } => args
                .iter()
                .map(|a| Self::count_ident_in_expr(&a.value, name))
                .sum(),
            Expr::Call { callee, args, .. } => {
                Self::count_ident_in_expr(callee, name)
                    + args
                        .iter()
                        .map(|a| Self::count_ident_in_expr(&a.value, name))
                        .sum::<usize>()
            }
            Expr::Field { object, .. } | Expr::Unary { expr: object, .. } | Expr::Try { expr: object, .. } => {
                Self::count_ident_in_expr(object, name)
            }
            Expr::Index { object, index, .. } => {
                Self::count_ident_in_expr(object, name)
                    + Self::count_ident_in_expr(index, name)
            }
            Expr::Slice { object, start, end, .. } => {
                Self::count_ident_in_expr(object, name)
                    + start.as_ref().map_or(0, |x| Self::count_ident_in_expr(x, name))
                    + end.as_ref().map_or(0, |x| Self::count_ident_in_expr(x, name))
            }
            Expr::Range { start, end, .. } => {
                Self::count_ident_in_expr(start, name) + Self::count_ident_in_expr(end, name)
            }
            Expr::Binary { lhs, rhs, .. } => {
                Self::count_ident_in_expr(lhs, name) + Self::count_ident_in_expr(rhs, name)
            }
            Expr::ChainedCmp { first, ops, .. } => {
                Self::count_ident_in_expr(first, name)
                    + ops
                        .iter()
                        .map(|(_, x)| Self::count_ident_in_expr(x, name))
                        .sum::<usize>()
            }
            Expr::Or { lhs, rhs, .. } => {
                Self::count_ident_in_expr(lhs, name)
                    + match rhs {
                        OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => {
                            Self::count_ident_in_expr(v, name)
                        }
                        OrRhs::Return(Some(v)) => Self::count_ident_in_expr(v, name),
                        OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => 0,
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            Self::count_ident_in_stmts(b, name)
                        }
                    }
            }
            Expr::Switch { scrutinee, arms, .. } => {
                Self::count_ident_in_expr(scrutinee, name)
                    + arms
                        .iter()
                        .map(|a| Self::count_ident_in_expr(&a.body, name))
                        .sum::<usize>()
            }
            Expr::If { cond, then_body, else_body, .. } => {
                Self::count_ident_in_expr(cond, name)
                    + Self::count_ident_in_stmts(then_body, name)
                    + Self::count_ident_in_stmts(else_body, name)
            }
            Expr::Lambda { params, body, .. } => {
                if params.iter().any(|p| p.name == name) {
                    0
                } else {
                    Self::count_ident_in_stmts(body, name)
                }
            }
            _ => 0,
        }
    }

    pub(super) fn count_ident_in_stmts(stmts: &[Stmt], name: &str) -> usize {
        let mut n = 0;
        for s in stmts {
            match s {
                Stmt::Let { init, .. } => n += Self::count_ident_in_expr(init, name),
                Stmt::Assign { target, value, .. } => {
                    n += Self::count_ident_in_expr(target, name)
                        + Self::count_ident_in_expr(value, name);
                }
                Stmt::Return(Some(e), _)
                | Stmt::Fail(e, _)
                | Stmt::Defer(e, _)
                | Stmt::Expr(e, _) => n += Self::count_ident_in_expr(e, name),
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
                Stmt::Arena(b, _) => n += Self::count_ident_in_stmts(b, name),
                Stmt::If { cond, then_body, else_body, .. } => {
                    n += Self::count_ident_in_expr(cond, name);
                    n += Self::count_ident_in_stmts(then_body, name);
                    if let Some(eb) = else_body {
                        n += Self::count_ident_in_stmts(eb, name);
                    }
                }
                Stmt::IfLet { name: bound, expr, then_body, else_body, .. } => {
                    n += Self::count_ident_in_expr(expr, name);
                    if bound != name {
                        n += Self::count_ident_in_stmts(then_body, name);
                    }
                    if let Some(eb) = else_body {
                        n += Self::count_ident_in_stmts(eb, name);
                    }
                }
                Stmt::ForWhile { cond, body, .. } => {
                    n += Self::count_ident_in_expr(cond, name);
                    n += Self::count_ident_in_stmts(body, name);
                }
                Stmt::ForIn { key_var, var_name, iter, body, .. } => {
                    n += Self::count_ident_in_expr(iter, name);
                    if var_name != name && key_var.as_deref() != Some(name) {
                        n += Self::count_ident_in_stmts(body, name);
                    }
                }
            }
        }
        n
    }

    pub(super) fn stmt_root_expr(s: &Stmt) -> Option<&Expr> {
        match s {
            Stmt::Let { init, .. } => Some(init),
            Stmt::Assign { value, .. } => Some(value),
            Stmt::Return(Some(e), _)
            | Stmt::Fail(e, _)
            | Stmt::Defer(e, _)
            | Stmt::Expr(e, _) => Some(e),
            _ => None,
        }
    }

    pub(super) fn scan_consume_lines_block(stmts: &[Stmt], out: &mut HashSet<usize>) {
        for (i, s) in stmts.iter().enumerate() {
            if let Stmt::Let { name, init, .. } = s {
                if Self::is_fresh_owned_str_expr(init)
                    && Self::count_ident_in_stmts(stmts, name) == 1
                {
                    for s2 in &stmts[i + 1..] {
                        let root_opt = match s2 {
                            Stmt::ForIn { iter, .. } => Some(iter),
                            _ => Self::stmt_root_expr(s2),
                        };
                        if let Some(root) = root_opt {
                            if let Expr::Call { callee, args, .. } = root {
                                if args.is_empty() {
                                    if let Expr::Field { object, field, .. } = callee.as_ref() {
                                        if field == "lines"
                                            && matches!(object.as_ref(), Expr::Ident(n, _) if n == name)
                                        {
                                            out.insert(callee.as_ref() as *const Expr as usize);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            match s {
                Stmt::Arena(b, _) => Self::scan_consume_lines_block(b, out),
                Stmt::If { then_body, else_body, .. } => {
                    Self::scan_consume_lines_block(then_body, out);
                    if let Some(eb) = else_body {
                        Self::scan_consume_lines_block(eb, out);
                    }
                }
                Stmt::IfLet { then_body, else_body, .. } => {
                    Self::scan_consume_lines_block(then_body, out);
                    if let Some(eb) = else_body {
                        Self::scan_consume_lines_block(eb, out);
                    }
                }
                Stmt::ForWhile { body, .. } | Stmt::ForIn { body, .. } => {
                    Self::scan_consume_lines_block(body, out)
                }
                _ => {}
            }
        }
    }

    pub(super) fn collect_consume_lines_calls(body: &[Stmt]) -> HashSet<usize> {
        let mut out = HashSet::new();
        Self::scan_consume_lines_block(body, &mut out);
        out
    }

    /// Count `.split(...)` calls inside `stmts` (recursively, excluding lambdas).
    pub(super) fn count_split_calls_stmts(stmts: &[Stmt]) -> usize {
        fn in_expr(e: &Expr) -> usize {
            match e {
                Expr::Call { callee, args, .. } => {
                    let self_hit = matches!(
                        callee.as_ref(),
                        Expr::Field { field, .. } if field == "split"
                    ) as usize;
                    self_hit + in_expr(callee) + args.iter().map(|a| in_expr(&a.value)).sum::<usize>()
                }
                Expr::Field { object, .. }
                | Expr::Unary { expr: object, .. }
                | Expr::Try { expr: object, .. } => in_expr(object),
                Expr::Index { object, index, .. } => in_expr(object) + in_expr(index),
                Expr::Slice { object, start, end, .. } => {
                    in_expr(object)
                        + start.as_ref().map_or(0, |x| in_expr(x))
                        + end.as_ref().map_or(0, |x| in_expr(x))
                }
                Expr::Binary { lhs, rhs, .. } => in_expr(lhs) + in_expr(rhs),
                Expr::Or { lhs, rhs, .. } => {
                    let r = match rhs {
                        OrRhs::Value(e) | OrRhs::Retry(e) | OrRhs::Fail(e) => in_expr(e),
                        OrRhs::Return(Some(e)) => in_expr(e),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            LlvmCodegen::count_split_calls_stmts(b)
                        }
                        OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => 0,
                    };
                    in_expr(lhs) + r
                }
                Expr::InterpStr(segs, _) => segs
                    .iter()
                    .map(|sg| match sg {
                        InterpSegment::Expr { expr, .. } => in_expr(expr),
                        InterpSegment::Text(_) => 0,
                    })
                    .sum(),
                Expr::Array(es, _) | Expr::Set(es, _) => es.iter().map(in_expr).sum(),
                Expr::Map(entries, _) => entries.iter().map(|(k, v)| in_expr(k) + in_expr(v)).sum(),
                Expr::New { args, .. } => args.iter().map(|a| in_expr(&a.value)).sum(),
                Expr::If { cond, then_body, else_body, .. } => {
                    in_expr(cond)
                        + LlvmCodegen::count_split_calls_stmts(then_body)
                        + LlvmCodegen::count_split_calls_stmts(else_body)
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    in_expr(scrutinee) + arms.iter().map(|a| in_expr(&a.body)).sum::<usize>()
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    in_expr(first) + ops.iter().map(|(_, x)| in_expr(x)).sum::<usize>()
                }
                Expr::Range { start, end, .. } => in_expr(start) + in_expr(end),
                _ => 0,
            }
        }
        let mut n = 0usize;
        for s in stmts {
            match s {
                Stmt::Let { init, .. } => n += in_expr(init),
                Stmt::Assign { value, .. } => n += in_expr(value),
                Stmt::Return(Some(e), _)
                | Stmt::Fail(e, _)
                | Stmt::Defer(e, _)
                | Stmt::Expr(e, _) => n += in_expr(e),
                Stmt::If { cond, then_body, else_body, .. } => {
                    n += in_expr(cond) + Self::count_split_calls_stmts(then_body);
                    if let Some(eb) = else_body {
                        n += Self::count_split_calls_stmts(eb);
                    }
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    n += in_expr(expr) + Self::count_split_calls_stmts(then_body);
                    if let Some(eb) = else_body {
                        n += Self::count_split_calls_stmts(eb);
                    }
                }
                Stmt::ForWhile { cond, body, .. } => {
                    n += in_expr(cond) + Self::count_split_calls_stmts(body);
                }
                Stmt::ForIn { iter, body, .. } => {
                    n += in_expr(iter) + Self::count_split_calls_stmts(body);
                }
                Stmt::Arena(b, _) => n += Self::count_split_calls_stmts(b),
                _ => {}
            }
        }
        n
    }

    /// True if `name` (a scratch-split `[str]` array or a `str` element loaded from it)
    /// is used ONLY in ways that borrow it for the duration of the current loop iteration
    /// (never returned, assigned, stored in a collection value/field, or captured).
    pub(super) fn scratch_parts_do_not_escape(&self, stmts: &[Stmt], parts_name: &str) -> bool {
        fn is_safe_str_reader(field: &str) -> bool {
            // Do NOT include trim/trimStart/trimEnd/strip: they return non-copying
            // pointers into SCRATCH_BUF and would let scratch data escape.
            matches!(
                field,
                "len"
                    | "isEmpty"
                    | "contains"
                    | "startsWith"
                    | "endsWith"
                    | "find"
                    | "indexOf"
                    | "count"
                    | "eq"
                    | "byteAt"
                    | "charAt"
            )
        }

        fn is_user_class_receiver(
            cg: &LlvmCodegen,
            obj: &Expr,
            class_vars: &HashSet<String>,
        ) -> bool {
            match obj {
                Expr::New { .. } => true,
                Expr::Ident(n, _) if class_vars.contains(n) => true,
                _ => matches!(cg.infer_lty(obj), LTy::Class(_) | LTy::Trait(_)),
            }
        }

        fn is_safe_fn_consumer(name: &str) -> bool {
            matches!(
                name,
                "int" | "float" | "parseInt" | "parseFloat" | "len" | "print" | "println" | "eprintln"
            )
        }

        fn is_parts_elem(e: &Expr, parts: &HashSet<String>, elem_vars: &HashSet<String>) -> bool {
            match e {
                Expr::Ident(n, _) => elem_vars.contains(n),
                Expr::Index { object, .. } => {
                    matches!(object.as_ref(), Expr::Ident(n, _) if parts.contains(n))
                }
                _ => false,
            }
        }

        fn expr_ok(
            cg: &LlvmCodegen,
            e: &Expr,
            parts: &HashSet<String>,
            elem_vars: &HashSet<String>,
            class_vars: &HashSet<String>,
        ) -> bool {
            match e {
                Expr::Ident(n, _) => !parts.contains(n) && !elem_vars.contains(n),
                Expr::Index { object, index, .. } => {
                    if matches!(object.as_ref(), Expr::Ident(n, _) if parts.contains(n)) {
                        // A bare `parts[i]` used in a value position escapes unless handled
                        // by a parent caller below.
                        return false;
                    }
                    // Map lookup `m[k]` borrows the key as `&str`.
                    let idx_ok = is_parts_elem(index, parts, elem_vars)
                        || expr_ok(cg, index, parts, elem_vars, class_vars);
                    expr_ok(cg, object, parts, elem_vars, class_vars) && idx_ok
                }
                Expr::Field { object, field, .. } => {
                    if matches!(object.as_ref(), Expr::Ident(n, _) if parts.contains(n)) {
                        return matches!(field.as_str(), "len" | "isEmpty");
                    }
                    if is_parts_elem(object, parts, elem_vars) {
                        return is_safe_str_reader(field);
                    }
                    expr_ok(cg, object, parts, elem_vars, class_vars)
                }
                Expr::Call { callee, args, .. } => {
                    if let Expr::Ident(fname, _) = callee.as_ref() {
                        if is_safe_fn_consumer(fname) {
                            return args.iter().all(|a| {
                                is_parts_elem(&a.value, parts, elem_vars)
                                    || expr_ok(cg, &a.value, parts, elem_vars, class_vars)
                            });
                        }
                    }
                    if let Expr::Field { object, field, .. } = callee.as_ref() {
                        if is_parts_elem(object, parts, elem_vars)
                            && is_safe_str_reader(field)
                        {
                            return args
                                .iter()
                                .all(|a| expr_ok(cg, &a.value, parts, elem_vars, class_vars));
                        }
                        if matches!(
                            field.as_str(),
                            "get" | "has" | "remove" | "set" | "add" | "contains"
                        ) && !is_user_class_receiver(cg, object, class_vars)
                            && expr_ok(cg, object, parts, elem_vars, class_vars)
                        {
                            // First arg of map get/has/remove/set/add is the key (borrowed &str).
                            return args.iter().enumerate().all(|(i, a)| {
                                (i == 0 && is_parts_elem(&a.value, parts, elem_vars))
                                    || expr_ok(cg, &a.value, parts, elem_vars, class_vars)
                            });
                        }
                        if matches!(field.as_str(), "parseInt" | "parseFloat")
                            && is_parts_elem(object, parts, elem_vars)
                            && args.is_empty()
                        {
                            return true;
                        }
                        if matches!(object.as_ref(), Expr::Ident(n, _) if parts.contains(n)) {
                            return matches!(field.as_str(), "len" | "isEmpty") && args.is_empty();
                        }
                        if matches!(object.as_ref(), Expr::Ident(m, _) if matches!(m.as_str(), "strconv" | "math")) {
                            return args.iter().all(|a| {
                                is_parts_elem(&a.value, parts, elem_vars)
                                    || expr_ok(cg, &a.value, parts, elem_vars, class_vars)
                            });
                        }
                        if !is_user_class_receiver(cg, object, class_vars)
                            && matches!(
                                field.as_str(),
                                "len" | "isEmpty" | "append" | "push" | "pop" | "clear"
                                    | "get" | "has" | "remove" | "set" | "add" | "contains"
                                    | "startsWith" | "endsWith" | "find" | "indexOf" | "count"
                                    | "trim" | "trimStart" | "trimEnd" | "strip" | "upper" | "lower"
                                    | "byteAt" | "charAt" | "parseInt" | "parseFloat"
                            )
                        {
                            return expr_ok(cg, object, parts, elem_vars, class_vars)
                                && args
                                    .iter()
                                    .all(|a| expr_ok(cg, &a.value, parts, elem_vars, class_vars));
                        }
                        return false;
                    }
                    // Disallow arbitrary user calls while scratch buffer is live,
                    // since a callee could call `.split()` and clobber SCRATCH_BUF.
                    return false;
                }
                Expr::Binary { op, lhs, rhs, .. } => {
                    if matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq) {
                        let l_ok = is_parts_elem(lhs, parts, elem_vars)
                            || expr_ok(cg, lhs, parts, elem_vars, class_vars);
                        let r_ok = is_parts_elem(rhs, parts, elem_vars)
                            || expr_ok(cg, rhs, parts, elem_vars, class_vars);
                        return l_ok && r_ok;
                    }
                    expr_ok(cg, lhs, parts, elem_vars, class_vars)
                        && expr_ok(cg, rhs, parts, elem_vars, class_vars)
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => {
                    expr_ok(cg, expr, parts, elem_vars, class_vars)
                }
                Expr::Or { lhs, rhs, .. } => {
                    let r_ok = match rhs {
                        OrRhs::Value(e) | OrRhs::Retry(e) | OrRhs::Fail(e) => {
                            expr_ok(cg, e, parts, elem_vars, class_vars)
                        }
                        OrRhs::Return(Some(e)) => expr_ok(cg, e, parts, elem_vars, class_vars),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            let mut ev = elem_vars.clone();
                            let mut cv = class_vars.clone();
                            stmts_ok(cg, b, parts, &mut ev, &mut cv)
                        }
                        OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => true,
                    };
                    expr_ok(cg, lhs, parts, elem_vars, class_vars) && r_ok
                }
                Expr::Slice { object, start, end, .. } => {
                    expr_ok(cg, object, parts, elem_vars, class_vars)
                        && start
                            .as_ref()
                            .is_none_or(|e| expr_ok(cg, e, parts, elem_vars, class_vars))
                        && end
                            .as_ref()
                            .is_none_or(|e| expr_ok(cg, e, parts, elem_vars, class_vars))
                }
                Expr::InterpStr(segs, _) => segs.iter().all(|sg| match sg {
                    InterpSegment::Expr { expr, .. } => {
                        is_parts_elem(expr, parts, elem_vars)
                            || expr_ok(cg, expr, parts, elem_vars, class_vars)
                    }
                    InterpSegment::Text(_) => true,
                }),
                Expr::Array(es, _) | Expr::Set(es, _) => {
                    es.iter().all(|e| expr_ok(cg, e, parts, elem_vars, class_vars))
                }
                Expr::Map(entries, _) => entries.iter().all(|(k, v)| {
                    expr_ok(cg, k, parts, elem_vars, class_vars)
                        && expr_ok(cg, v, parts, elem_vars, class_vars)
                }),
                Expr::New { args, .. } => args
                    .iter()
                    .all(|a| expr_ok(cg, &a.value, parts, elem_vars, class_vars)),
                Expr::If { cond, then_body, else_body, .. } => {
                    let mut ev1 = elem_vars.clone();
                    let mut cv1 = class_vars.clone();
                    let mut ev2 = elem_vars.clone();
                    let mut cv2 = class_vars.clone();
                    expr_ok(cg, cond, parts, elem_vars, class_vars)
                        && stmts_ok(cg, then_body, parts, &mut ev1, &mut cv1)
                        && stmts_ok(cg, else_body, parts, &mut ev2, &mut cv2)
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    expr_ok(cg, scrutinee, parts, elem_vars, class_vars)
                        && arms
                            .iter()
                            .all(|a| expr_ok(cg, &a.body, parts, elem_vars, class_vars))
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    expr_ok(cg, first, parts, elem_vars, class_vars)
                        && ops
                            .iter()
                            .all(|(_, x)| expr_ok(cg, x, parts, elem_vars, class_vars))
                }
                Expr::Range { start, end, .. } => {
                    expr_ok(cg, start, parts, elem_vars, class_vars)
                        && expr_ok(cg, end, parts, elem_vars, class_vars)
                }
                Expr::Lambda { params, body, .. } => {
                    let fvs = crate::ast::lambda_free_vars(params, body);
                    !fvs.iter().any(|x| parts.contains(x) || elem_vars.contains(x))
                }
                Expr::Int(..)
                | Expr::Float(..)
                | Expr::Bool(..)
                | Expr::Str(..)
                | Expr::Null(..) => true,
                _ => false,
            }
        }

        fn stmts_ok(
            cg: &LlvmCodegen,
            stmts: &[Stmt],
            parts: &HashSet<String>,
            elem_vars: &mut HashSet<String>,
            class_vars: &mut HashSet<String>,
        ) -> bool {
            for s in stmts {
                match s {
                    Stmt::Let { name, is_var, init, .. } => {
                        if let Expr::Index { object, index, .. } = init {
                            if matches!(object.as_ref(), Expr::Ident(n, _) if parts.contains(n)) {
                                if *is_var || !expr_ok(cg, index, parts, elem_vars, class_vars) {
                                    return false;
                                }
                                elem_vars.insert(name.clone());
                                continue;
                            }
                        }
                        if !expr_ok(cg, init, parts, elem_vars, class_vars) {
                            return false;
                        }
                        if matches!(init, Expr::New { .. })
                            || matches!(cg.infer_lty(init), LTy::Class(_) | LTy::Trait(_))
                        {
                            class_vars.insert(name.clone());
                        }
                    }
                    Stmt::Assign { target, value, .. } => {
                        let target_ok = match target {
                            Expr::Index { object, index, .. } => {
                                expr_ok(cg, object, parts, elem_vars, class_vars)
                                    && (is_parts_elem(index, parts, elem_vars)
                                        || expr_ok(cg, index, parts, elem_vars, class_vars))
                            }
                            _ => expr_ok(cg, target, parts, elem_vars, class_vars),
                        };
                        if !target_ok || !expr_ok(cg, value, parts, elem_vars, class_vars) {
                            return false;
                        }
                    }
                    Stmt::Expr(e, _) => {
                        if !expr_ok(cg, e, parts, elem_vars, class_vars) {
                            return false;
                        }
                    }
                    Stmt::Return(opt, _) => {
                        if let Some(e) = opt {
                            if !expr_ok(cg, e, parts, elem_vars, class_vars) {
                                return false;
                            }
                        }
                    }
                    Stmt::Fail(e, _) | Stmt::Defer(e, _) => {
                        if !expr_ok(cg, e, parts, elem_vars, class_vars) {
                            return false;
                        }
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        if !expr_ok(cg, cond, parts, elem_vars, class_vars)
                            || !stmts_ok(cg, then_body, parts, elem_vars, class_vars)
                        {
                            return false;
                        }
                        if let Some(eb) = else_body {
                            if !stmts_ok(cg, eb, parts, elem_vars, class_vars) {
                                return false;
                            }
                        }
                    }
                    Stmt::IfLet { expr, then_body, else_body, .. } => {
                        if !expr_ok(cg, expr, parts, elem_vars, class_vars)
                            || !stmts_ok(cg, then_body, parts, elem_vars, class_vars)
                        {
                            return false;
                        }
                        if let Some(eb) = else_body {
                            if !stmts_ok(cg, eb, parts, elem_vars, class_vars) {
                                return false;
                            }
                        }
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        if !expr_ok(cg, cond, parts, elem_vars, class_vars)
                            || !stmts_ok(cg, body, parts, elem_vars, class_vars)
                        {
                            return false;
                        }
                    }
                    Stmt::ForIn { var_name, key_var, iter, body, .. } => {
                        if key_var.is_none()
                            && matches!(iter, Expr::Ident(n, _) if parts.contains(n))
                        {
                            elem_vars.insert(var_name.clone());
                            let ok = stmts_ok(cg, body, parts, elem_vars, class_vars);
                            elem_vars.remove(var_name);
                            if !ok {
                                return false;
                            }
                            continue;
                        }
                        if !expr_ok(cg, iter, parts, elem_vars, class_vars)
                            || !stmts_ok(cg, body, parts, elem_vars, class_vars)
                        {
                            return false;
                        }
                    }
                    Stmt::Arena(b, _) => {
                        if !stmts_ok(cg, b, parts, elem_vars, class_vars) {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
            true
        }

        let mut parts = HashSet::new();
        parts.insert(parts_name.to_string());
        let mut elem_vars = HashSet::new();
        let mut class_vars = HashSet::new();
        stmts_ok(self, stmts, &parts, &mut elem_vars, &mut class_vars)
    }

    pub(super) fn scan_scratch_split_block(
        &self,
        stmts: &[Stmt],
        in_loop: bool,
        out: &mut HashSet<usize>,
    ) {
        if in_loop && Self::count_split_calls_stmts(stmts) == 1 {
            for (i, s) in stmts.iter().enumerate() {
                if let Stmt::Let { name, is_var: false, init: Expr::Call { callee, args, .. }, .. } = s {
                    if args.len() == 1 {
                        if let Expr::Field { field, .. } = callee.as_ref() {
                            if field == "split"
                                && self.scratch_parts_do_not_escape(&stmts[i + 1..], name)
                            {
                                out.insert(callee.as_ref() as *const Expr as usize);
                            }
                        }
                    }
                }
            }
        }
        for s in stmts {
            match s {
                Stmt::ForIn { body, .. } | Stmt::ForWhile { body, .. } => {
                    self.scan_scratch_split_block(body, true, out);
                }
                Stmt::If { then_body, else_body, .. }
                | Stmt::IfLet { then_body, else_body, .. } => {
                    self.scan_scratch_split_block(then_body, in_loop, out);
                    if let Some(eb) = else_body {
                        self.scan_scratch_split_block(eb, in_loop, out);
                    }
                }
                Stmt::Arena(b, _) => self.scan_scratch_split_block(b, in_loop, out),
                _ => {}
            }
        }
    }

    pub(super) fn collect_scratch_split_calls(&self, body: &[Stmt]) -> HashSet<usize> {
        let mut out = HashSet::new();
        self.scan_scratch_split_block(body, false, &mut out);
        out
    }

    pub(super) fn compute_grow_str_vars(stmts: &[Stmt]) -> HashSet<String> {
        // Collect candidate `var` names (recursively), same as before.
        fn collect_cands(stmts: &[Stmt], out: &mut HashSet<String>) {
            for s in stmts {
                match s {
                    Stmt::Let { is_var: true, name, .. } => {
                        out.insert(name.clone());
                    }
                    Stmt::If { then_body, else_body, .. }
                    | Stmt::IfLet { then_body, else_body, .. } => {
                        collect_cands(then_body, out);
                        if let Some(eb) = else_body {
                            collect_cands(eb, out);
                        }
                    }
                    Stmt::ForWhile { body, .. }
                    | Stmt::ForIn { body, .. }
                    | Stmt::Arena(body, _) => collect_cands(body, out),
                    _ => {}
                }
            }
        }

        // Conservative check of whether assigning `e` to the candidate produces a
        // freshly owned string value (not borrowed from another variable/collection).
        fn expr_is_fresh(e: &Expr) -> bool {
            matches!(
                e,
                Expr::Str(..) | Expr::InterpStr(..) | Expr::Binary { op: BinOp::Add, .. } | Expr::Call { .. } | Expr::New { .. }
            )
        }

        fn expr_mentions(e: &Expr, cand: &str) -> bool {
            match e {
                Expr::Ident(n, _) => n == cand,
                Expr::Call { callee, args, .. } => {
                    expr_mentions(callee, cand) || args.iter().any(|a| expr_mentions(&a.value, cand))
                }
                Expr::Field { object, .. } => expr_mentions(object, cand),
                Expr::Index { object, index, .. } => {
                    expr_mentions(object, cand) || expr_mentions(index, cand)
                }
                Expr::Slice { object, start, end, .. } => {
                    expr_mentions(object, cand)
                        || start.as_ref().is_some_and(|e| expr_mentions(e, cand))
                        || end.as_ref().is_some_and(|e| expr_mentions(e, cand))
                }
                Expr::Binary { lhs, rhs, .. } => {
                    expr_mentions(lhs, cand) || expr_mentions(rhs, cand)
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => expr_mentions(expr, cand),
                Expr::InterpStr(segs, _) => segs.iter().any(|sg| match sg {
                    InterpSegment::Expr { expr, .. } => expr_mentions(expr, cand),
                    InterpSegment::Text(_) => false,
                }),
                Expr::Array(es, _) | Expr::Set(es, _) => es.iter().any(|e| expr_mentions(e, cand)),
                Expr::Map(entries, _) => entries
                    .iter()
                    .any(|(k, v)| expr_mentions(k, cand) || expr_mentions(v, cand)),
                Expr::New { args, .. } => args.iter().any(|a| expr_mentions(&a.value, cand)),
                Expr::Lambda { params, body, .. } => {
                    crate::ast::lambda_free_vars(params, body).iter().any(|x| x == cand)
                }
                _ => false,
            }
        }

        fn walk_expr(e: &Expr, cand: &str, aliased: &mut bool) {
            match e {
                Expr::Ident(n, _) => {
                    if n == cand {
                        *aliased = true;
                    }
                }
                Expr::Call { callee, args, .. } => {
                    if let Expr::Field { object, field, .. } = callee.as_ref() {
                        if matches!(
                            field.as_str(),
                            "len" | "isEmpty" | "split" | "upper" | "lower"
                                | "find" | "contains" | "startsWith" | "endsWith"
                                | "replace" | "reverse" | "chars" | "lines" | "count"
                                | "padLeft" | "padRight" | "repeat"
                        ) && matches!(object.as_ref(), Expr::Ident(_, _))
                        {
                            for a in args {
                                walk_expr(&a.value, cand, aliased);
                            }
                            return;
                        }
                    }
                    if matches!(callee.as_ref(), Expr::Ident(fn_n, _) if fn_n == "print" || fn_n == "eprint") {
                        for a in args {
                            if !matches!(&a.value, Expr::Ident(_, _)) {
                                walk_expr(&a.value, cand, aliased);
                            }
                        }
                        return;
                    }
                    walk_expr(callee, cand, aliased);
                    for a in args {
                        walk_expr(&a.value, cand, aliased);
                    }
                }
                Expr::InterpStr(segs, _) => {
                    for seg in segs {
                        if let InterpSegment::Expr { expr, .. } = seg {
                            if !matches!(expr, Expr::Ident(_, _)) {
                                walk_expr(expr, cand, aliased);
                            }
                        }
                    }
                }
                Expr::Binary { lhs, rhs, .. } => {
                    walk_expr(lhs, cand, aliased);
                    walk_expr(rhs, cand, aliased);
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => walk_expr(expr, cand, aliased),
                Expr::Field { object, .. } => walk_expr(object, cand, aliased),
                Expr::Index { object, index, .. } => {
                    walk_expr(object, cand, aliased);
                    walk_expr(index, cand, aliased);
                }
                Expr::Slice { object, start, end, .. } => {
                    walk_expr(object, cand, aliased);
                    if let Some(x) = start {
                        walk_expr(x, cand, aliased);
                    }
                    if let Some(x) = end {
                        walk_expr(x, cand, aliased);
                    }
                }
                Expr::Array(es, _) | Expr::Set(es, _) => {
                    for x in es {
                        walk_expr(x, cand, aliased);
                    }
                }
                Expr::Map(entries, _) => {
                    for (k, v) in entries {
                        walk_expr(k, cand, aliased);
                        walk_expr(v, cand, aliased);
                    }
                }
                Expr::New { args, .. } => {
                    for a in args {
                        walk_expr(&a.value, cand, aliased);
                    }
                }
                Expr::Or { lhs, rhs, .. } => {
                    walk_expr(lhs, cand, aliased);
                    match rhs {
                        OrRhs::Value(d) | OrRhs::Retry(d) => walk_expr(d, cand, aliased),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            let mut sub = *aliased;
                            walk_stmts(b, cand, &mut sub);
                            *aliased = sub;
                        }
                        OrRhs::Return(Some(x)) | OrRhs::Fail(x) => walk_expr(x, cand, aliased),
                        _ => {}
                    }
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    walk_expr(first, cand, aliased);
                    for (_, x) in ops {
                        walk_expr(x, cand, aliased);
                    }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    walk_expr(cond, cand, aliased);
                    let pre = *aliased;
                    let mut a1 = pre;
                    let mut a2 = pre;
                    walk_stmts(then_body, cand, &mut a1);
                    walk_stmts(else_body, cand, &mut a2);
                    *aliased = a1 || a2;
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    walk_expr(scrutinee, cand, aliased);
                    let pre = *aliased;
                    let mut merged = false;
                    for arm in arms {
                        let mut a = pre;
                        walk_expr(&arm.body, cand, &mut a);
                        merged = merged || a;
                    }
                    *aliased = pre || merged;
                }
                Expr::Lambda { params, body, .. } => {
                    if crate::ast::lambda_free_vars(params, body).iter().any(|x| x == cand) {
                        *aliased = true;
                    }
                }
                _ => {}
            }
        }

        fn walk_stmts(stmts: &[Stmt], cand: &str, aliased: &mut bool) {
            for s in stmts {
                match s {
                    Stmt::Let { name, init, .. } => {
                        walk_expr(init, cand, aliased);
                        if name == cand {
                            *aliased = expr_mentions(init, cand) || !expr_is_fresh(init);
                        }
                    }
                    Stmt::Expr(e, _) | Stmt::Return(Some(e), _) | Stmt::Fail(e, _) => {
                        walk_expr(e, cand, aliased);
                    }
                    Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
                    Stmt::Defer(e, _) => walk_expr(e, cand, aliased),
                    Stmt::Assign { target, op, value, .. } => match target {
                        Expr::Ident(name, _) if name == cand => {
                            let self_concat = matches!(op, AssignOp::PlusEq)
                                || (matches!(op, AssignOp::Assign)
                                    && matches!(value, Expr::Binary { op: BinOp::Add, lhs, .. }
                                        if matches!(lhs.as_ref(), Expr::Ident(ln, _) if ln == name)));
                            if self_concat {
                                let rhs_expr: &Expr = match value {
                                    Expr::Binary { rhs, .. } => rhs,
                                    other => other,
                                };
                                walk_expr(rhs_expr, cand, aliased);
                                *aliased = false;
                            } else {
                                walk_expr(value, cand, aliased);
                                *aliased = expr_mentions(value, cand) || !expr_is_fresh(value);
                            }
                        }
                        _ => {
                            walk_expr(value, cand, aliased);
                            walk_expr(target, cand, aliased);
                        }
                    },
                    Stmt::Arena(body, _) => walk_stmts(body, cand, aliased),
                    Stmt::If { cond, then_body, else_body, .. } => {
                        walk_expr(cond, cand, aliased);
                        let pre = *aliased;
                        let mut a1 = pre;
                        let mut a2 = pre;
                        walk_stmts(then_body, cand, &mut a1);
                        if let Some(eb) = else_body {
                            walk_stmts(eb, cand, &mut a2);
                        }
                        *aliased = a1 || a2;
                    }
                    Stmt::IfLet { name, expr, then_body, else_body, .. } => {
                        walk_expr(expr, cand, aliased);
                        let pre = *aliased;
                        let mut a1 = pre;
                        walk_stmts(then_body, cand, &mut a1);
                        let mut a2 = pre;
                        if let Some(eb) = else_body {
                            walk_stmts(eb, cand, &mut a2);
                        }
                        *aliased = a1 || a2;
                        if name == cand {
                            *aliased = true;
                        }
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        walk_expr(cond, cand, aliased);
                        let pre = *aliased;
                        let mut a = pre;
                        walk_stmts(body, cand, &mut a);
                        walk_stmts(body, cand, &mut a);
                        *aliased = pre || a;
                    }
                    Stmt::ForIn { iter, body, .. } => {
                        walk_expr(iter, cand, aliased);
                        let pre = *aliased;
                        let mut a = pre;
                        walk_stmts(body, cand, &mut a);
                        walk_stmts(body, cand, &mut a);
                        *aliased = pre || a;
                    }
                }
            }
        }

        let mut cands = HashSet::new();
        collect_cands(stmts, &mut cands);
        let mut good = HashSet::new();
        for cand in cands {
            // Reject if any self-concat happens while the candidate may be aliased.
            fn check(stmts: &[Stmt], cand: &str, aliased: &mut bool, bad: &mut bool) {
                fn wexpr(e: &Expr, cand: &str, aliased: &mut bool, _bad: &mut bool) {
                    // Reuse walk_expr and detect unsafe self-concat conservatively by
                    // scanning binary assignments manually.
                    walk_expr(e, cand, aliased);
                }
                fn wstmts(stmts: &[Stmt], cand: &str, aliased: &mut bool, bad: &mut bool) {
                    for s in stmts {
                        match s {
                            Stmt::Assign { target: Expr::Ident(name, _), op, value, .. } if name == cand => {
                                let self_concat = matches!(op, AssignOp::PlusEq)
                                    || (matches!(op, AssignOp::Assign)
                                        && matches!(value, Expr::Binary { op: BinOp::Add, lhs, .. }
                                            if matches!(lhs.as_ref(), Expr::Ident(ln, _) if ln == name)));
                                if self_concat {
                                    let rhs_expr: &Expr = match value {
                                        Expr::Binary { rhs, .. } => rhs,
                                        other => other,
                                    };
                                    if *aliased || expr_mentions(rhs_expr, cand) {
                                        *bad = true;
                                    }
                                    walk_expr(rhs_expr, cand, aliased);
                                    *aliased = false;
                                } else {
                                    walk_expr(value, cand, aliased);
                                    *aliased = expr_mentions(value, cand) || !expr_is_fresh(value);
                                }
                            }
                            Stmt::Let { name, init, .. } => {
                                walk_expr(init, cand, aliased);
                                if name == cand {
                                    *aliased = expr_mentions(init, cand) || !expr_is_fresh(init);
                                }
                            }
                            Stmt::Expr(e, _) | Stmt::Return(Some(e), _) | Stmt::Fail(e, _) | Stmt::Defer(e, _) => {
                                wexpr(e, cand, aliased, bad);
                            }
                            Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
                            Stmt::Assign { target, value, .. } => {
                                wexpr(value, cand, aliased, bad);
                                wexpr(target, cand, aliased, bad);
                            }
                            Stmt::Arena(body, _) => wstmts(body, cand, aliased, bad),
                            Stmt::If { cond, then_body, else_body, .. } => {
                                wexpr(cond, cand, aliased, bad);
                                let pre = *aliased;
                                let mut b1 = *bad;
                                let mut a1 = pre;
                                wstmts(then_body, cand, &mut a1, &mut b1);
                                let mut a2 = pre;
                                if let Some(eb) = else_body {
                                    wstmts(eb, cand, &mut a2, &mut b1);
                                }
                                *aliased = a1 || a2;
                                *bad = b1;
                            }
                            Stmt::IfLet { name, expr, then_body, else_body, .. } => {
                                wexpr(expr, cand, aliased, bad);
                                let pre = *aliased;
                                let mut b1 = *bad;
                                let mut a1 = pre;
                                wstmts(then_body, cand, &mut a1, &mut b1);
                                let mut a2 = pre;
                                if let Some(eb) = else_body {
                                    wstmts(eb, cand, &mut a2, &mut b1);
                                }
                                *aliased = a1 || a2;
                                if name == cand {
                                    *aliased = true;
                                }
                                *bad = b1;
                            }
                            Stmt::ForWhile { cond, body, .. } => {
                                wexpr(cond, cand, aliased, bad);
                                let pre = *aliased;
                                let mut a = pre;
                                let mut b = *bad;
                                wstmts(body, cand, &mut a, &mut b);
                                wstmts(body, cand, &mut a, &mut b);
                                *aliased = pre || a;
                                *bad = b;
                            }
                            Stmt::ForIn { iter, body, .. } => {
                                wexpr(iter, cand, aliased, bad);
                                let pre = *aliased;
                                let mut a = pre;
                                let mut b = *bad;
                                wstmts(body, cand, &mut a, &mut b);
                                wstmts(body, cand, &mut a, &mut b);
                                *aliased = pre || a;
                                *bad = b;
                            }
                        }
                    }
                }
                wstmts(stmts, cand, aliased, bad);
            }
            let mut aliased = false;
            let mut bad = false;
            check(stmts, &cand, &mut aliased, &mut bad);
            if !bad {
                good.insert(cand);
            }
        }
        good
    }

    pub(super) fn affine_proven_base(&self, an: &str, iv: &str, base: &Expr) -> bool {
        match base {
            Expr::Ident(bn, _) => self
                .in_bounds_affine
                .contains(&(an.to_string(), iv.to_string(), bn.clone())),
            _ => self
                .in_bounds_affine_exprs
                .iter()
                .any(|(a, b, be)| a == an && b == iv && be == base),
        }
    }

    pub(super) fn index_affine_proven(&self, an: &str, index: &Expr) -> bool {
        if let Expr::Binary { op: BinOp::Add, lhs, rhs, .. } = index {
            match (lhs.as_ref(), rhs.as_ref()) {
                (Expr::Ident(iv, _), Expr::Int(k, _)) if *k >= 0 && self.pos_offset_proven(an, iv, *k) => {
                    return true;
                }
                (Expr::Int(k, _), Expr::Ident(iv, _)) if *k >= 0 && self.pos_offset_proven(an, iv, *k) => {
                    return true;
                }
                _ => {}
            }
            if let Expr::Ident(iv, _) = lhs.as_ref() {
                if self.affine_proven_base(an, iv, rhs) {
                    return true;
                }
            }
            if let Expr::Ident(iv, _) = rhs.as_ref() {
                if self.affine_proven_base(an, iv, lhs) {
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn is_pure_int_expr(e: &Expr, forbidden: &str) -> bool {
        match e {
            Expr::Int(..) => true,
            Expr::Ident(n, _) => n != forbidden,
            Expr::Binary { op: BinOp::Add | BinOp::Sub | BinOp::Mul, lhs, rhs, .. } => {
                Self::is_pure_int_expr(lhs, forbidden) && Self::is_pure_int_expr(rhs, forbidden)
            }
            Expr::Unary { op: UnaryOp::Neg, expr, .. } => Self::is_pure_int_expr(expr, forbidden),
            _ => false,
        }
    }

    pub(super) fn base_expr_ident_mutated(body: &[Stmt], base: &Expr) -> bool {
        fn scan(stmts: &[Stmt], base: &Expr) -> bool {
            match base {
                Expr::Ident(n, _) => LlvmCodegen::stmts_mutate_var(stmts, n),
                Expr::Binary { lhs, rhs, .. } => scan(stmts, lhs) || scan(stmts, rhs),
                Expr::Unary { expr, .. } => scan(stmts, expr),
                _ => false,
            }
        }
        scan(body, base)
    }

    pub(super) fn collect_affine_indexed_arrs(
        &self,
        stmts: &[Stmt],
        idx_var: &str,
        out: &mut HashSet<(String, String)>,
        out_exprs: &mut Vec<(String, Expr)>,
    ) {
        fn scan_expr(
            cg: &LlvmCodegen,
            e: &Expr,
            idx_var: &str,
            out: &mut HashSet<(String, String)>,
            out_exprs: &mut Vec<(String, Expr)>,
        ) {
            match e {
                Expr::Index { object, index, .. } => {
                    if let (
                        Expr::Ident(an, _),
                        Expr::Binary { op: BinOp::Add, lhs, rhs, .. },
                    ) = (object.as_ref(), index.as_ref())
                    {
                        if matches!(cg.lookup_slot(an).map(|s| s.ty), Some(LTy::Array(_) | LTy::Bytes)) {
                            let base_opt = match (lhs.as_ref(), rhs.as_ref()) {
                                (Expr::Ident(a, _), other) if a == idx_var => Some(other),
                                (other, Expr::Ident(b, _)) if b == idx_var => Some(other),
                                _ => None,
                            };
                            if let Some(base) = base_opt {
                                if let Expr::Ident(bn, _) = base {
                                    if bn != idx_var
                                        && matches!(cg.lookup_slot(bn).map(|s| s.ty), Some(LTy::Int))
                                    {
                                        out.insert((an.clone(), bn.clone()));
                                    }
                                } else if LlvmCodegen::is_pure_int_expr(base, idx_var)
                                    && cg.infer_lty(base) == LTy::Int
                                {
                                    let entry = (an.clone(), base.clone());
                                    if !out_exprs.contains(&entry) {
                                        out_exprs.push(entry);
                                    }
                                }
                            }
                        }
                    }
                    scan_expr(cg, object, idx_var, out, out_exprs);
                    scan_expr(cg, index, idx_var, out, out_exprs);
                }
                Expr::Binary { lhs, rhs, .. } => {
                    scan_expr(cg, lhs, idx_var, out, out_exprs);
                    scan_expr(cg, rhs, idx_var, out, out_exprs);
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => {
                    scan_expr(cg, expr, idx_var, out, out_exprs)
                }
                Expr::Call { callee, args, .. } => {
                    scan_expr(cg, callee, idx_var, out, out_exprs);
                    for a in args {
                        scan_expr(cg, &a.value, idx_var, out, out_exprs);
                    }
                }
                Expr::Field { object, .. } => scan_expr(cg, object, idx_var, out, out_exprs),
                _ => {}
            }
        }
        for s in stmts {
            match s {
                Stmt::Let { init, .. } | Stmt::Expr(init, _) | Stmt::Return(Some(init), _) => {
                    scan_expr(self, init, idx_var, out, out_exprs);
                }
                Stmt::Assign { target, value, .. } => {
                    scan_expr(self, target, idx_var, out, out_exprs);
                    scan_expr(self, value, idx_var, out, out_exprs);
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    scan_expr(self, cond, idx_var, out, out_exprs);
                    self.collect_affine_indexed_arrs(then_body, idx_var, out, out_exprs);
                    if let Some(eb) = else_body {
                        self.collect_affine_indexed_arrs(eb, idx_var, out, out_exprs);
                    }
                }
                Stmt::ForWhile { cond, body, .. } => {
                    scan_expr(self, cond, idx_var, out, out_exprs);
                    self.collect_affine_indexed_arrs(body, idx_var, out, out_exprs);
                }
                Stmt::ForIn { body, .. } | Stmt::Arena(body, _) => {
                    self.collect_affine_indexed_arrs(body, idx_var, out, out_exprs);
                }
                _ => {}
            }
        }
    }

    pub(super) fn stmts_mutate_var(stmts: &[Stmt], name: &str) -> bool {
        fn expr_mutates(e: &Expr, name: &str) -> bool {
            match e {
                Expr::Call { callee, args, .. } => {
                    expr_mutates(callee, name)
                        || args.iter().any(|a| {
                            (a.is_var && matches!(&a.value, Expr::Ident(n, _) if n == name))
                                || expr_mutates(&a.value, name)
                        })
                }
                Expr::New { args, .. } => args.iter().any(|a| {
                    (a.is_var && matches!(&a.value, Expr::Ident(n, _) if n == name))
                        || expr_mutates(&a.value, name)
                }),
                Expr::Or { lhs, rhs, .. } => {
                    expr_mutates(lhs, name)
                        || match rhs {
                            OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => {
                                expr_mutates(v, name)
                            }
                            OrRhs::Return(Some(v)) => expr_mutates(v, name),
                            OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                                LlvmCodegen::stmts_mutate_var(b, name)
                            }
                            OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => false,
                        }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    expr_mutates(cond, name)
                        || LlvmCodegen::stmts_mutate_var(then_body, name)
                        || LlvmCodegen::stmts_mutate_var(else_body, name)
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    expr_mutates(scrutinee, name)
                        || arms.iter().any(|a| expr_mutates(&a.body, name))
                }
                Expr::Lambda { body, .. } => LlvmCodegen::stmts_mutate_var(body, name),
                Expr::Binary { lhs, rhs, .. } => expr_mutates(lhs, name) || expr_mutates(rhs, name),
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => expr_mutates(expr, name),
                Expr::Field { object, .. } => expr_mutates(object, name),
                Expr::Index { object, index, .. } => {
                    expr_mutates(object, name) || expr_mutates(index, name)
                }
                Expr::Slice { object, start, end, .. } => {
                    expr_mutates(object, name)
                        || start.as_ref().is_some_and(|x| expr_mutates(x, name))
                        || end.as_ref().is_some_and(|x| expr_mutates(x, name))
                }
                Expr::Range { start, end, .. } => {
                    expr_mutates(start, name) || expr_mutates(end, name)
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    expr_mutates(first, name) || ops.iter().any(|(_, x)| expr_mutates(x, name))
                }
                Expr::InterpStr(segs, _) => segs.iter().any(|sg| match sg {
                    InterpSegment::Expr { expr, .. } => expr_mutates(expr, name),
                    InterpSegment::Text(_) => false,
                }),
                Expr::Array(es, _) | Expr::Set(es, _) => es.iter().any(|x| expr_mutates(x, name)),
                Expr::Map(entries, _) => {
                    entries.iter().any(|(k, v)| expr_mutates(k, name) || expr_mutates(v, name))
                }
                _ => false,
            }
        }
        for s in stmts {
            match s {
                Stmt::Assign { target: Expr::Ident(n, _), .. } if n == name => return true,
                Stmt::Assign { target, value, .. } => {
                    if expr_mutates(target, name) || expr_mutates(value, name) {
                        return true;
                    }
                }
                Stmt::Let { name: n, .. } if n == name => return true,
                Stmt::Let { init, .. } => {
                    if expr_mutates(init, name) {
                        return true;
                    }
                }
                Stmt::Expr(e, _) | Stmt::Return(Some(e), _) | Stmt::Fail(e, _) | Stmt::Defer(e, _) => {
                    if expr_mutates(e, name) {
                        return true;
                    }
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    if expr_mutates(cond, name)
                        || Self::stmts_mutate_var(then_body, name)
                        || else_body.as_ref().is_some_and(|eb| Self::stmts_mutate_var(eb, name))
                    {
                        return true;
                    }
                }
                Stmt::IfLet { name: n, expr, then_body, else_body, .. } => {
                    if n == name
                        || expr_mutates(expr, name)
                        || Self::stmts_mutate_var(then_body, name)
                        || else_body.as_ref().is_some_and(|eb| Self::stmts_mutate_var(eb, name))
                    {
                        return true;
                    }
                }
                Stmt::ForWhile { cond, body, .. } => {
                    if expr_mutates(cond, name) || Self::stmts_mutate_var(body, name) {
                        return true;
                    }
                }
                Stmt::ForIn { var_name, key_var, iter, body, .. } => {
                    if var_name == name
                        || key_var.as_deref() == Some(name)
                        || expr_mutates(iter, name)
                        || Self::stmts_mutate_var(body, name)
                    {
                        return true;
                    }
                }
                Stmt::Arena(body, _) => {
                    if Self::stmts_mutate_var(body, name) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

}

pub mod arrays;

pub(in crate::llvm_codegen) use arrays::BoundedCursorLoopInfo;
