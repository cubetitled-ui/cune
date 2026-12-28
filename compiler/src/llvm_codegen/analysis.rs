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
                                    locals.contains(an)
                                        || matches!(self.lookup_slot(an).map(|s| s.ty), Some(LTy::Array(ref el)) if Self::is_primitive_scalar(el))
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

    pub(super) fn stmts_str_pool_safe(&self, stmts: &[Stmt], locals: &mut HashSet<String>) -> bool {
        for s in stmts {
            match s {
                Stmt::Let { name, init, .. } => {
                    if !self.expr_str_pool_safe(init, locals) {
                        return false;
                    }
                    locals.insert(name.clone());
                }
                Stmt::Assign { target, value, .. } => {
                    if !self.expr_str_pool_safe(value, locals) {
                        return false;
                    }
                    match target {
                        Expr::Ident(n, _) => {
                            if !locals.contains(n) {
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
                                Expr::Ident(n, _) if locals.contains(n) => true,
                                _ => Self::is_primitive_scalar(&self.infer_lty(target)),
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
                                Expr::Ident(cn, _) if locals.contains(cn) => true,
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
                    }
                }
                Stmt::IfLet { name, expr, then_body, else_body, .. } => {
                    if !self.expr_str_pool_safe(expr, locals) {
                        return false;
                    }
                    let mut tb = locals.clone();
                    tb.insert(name.clone());
                    if !self.stmts_str_pool_safe(then_body, &mut tb) {
                        return false;
                    }
                    if let Some(eb) = else_body {
                        let mut elb = locals.clone();
                        if !self.stmts_str_pool_safe(eb, &mut elb) {
                            return false;
                        }
                    }
                }
                Stmt::Arena(inner, _) => {
                    let mut sub = locals.clone();
                    if !self.stmts_str_pool_safe(inner, &mut sub) {
                        return false;
                    }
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
                    sub.insert(var_name.clone());
                    if let Some(kv) = key_var {
                        sub.insert(kv.clone());
                    }
                    if !self.stmts_str_pool_safe(body, &mut sub) {
                        return false;
                    }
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
            Expr::InterpStr(..) | Expr::Call { .. } => true,
            Expr::Binary { op: BinOp::Add, .. } => true,
            Expr::Or { lhs, .. } => Self::is_fresh_owned_str_expr(lhs),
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
    pub(super) fn scratch_parts_do_not_escape(stmts: &[Stmt], parts_name: &str) -> bool {
        fn is_safe_str_reader(field: &str) -> bool {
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
                    | "trim"
                    | "trimStart"
                    | "trimEnd"
                    | "strip"
                    | "byteAt"
                    | "charAt"
            )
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

        fn expr_ok(e: &Expr, parts: &HashSet<String>, elem_vars: &HashSet<String>) -> bool {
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
                        || expr_ok(index, parts, elem_vars);
                    expr_ok(object, parts, elem_vars) && idx_ok
                }
                Expr::Field { object, field, .. } => {
                    if matches!(object.as_ref(), Expr::Ident(n, _) if parts.contains(n)) {
                        return matches!(field.as_str(), "len" | "isEmpty");
                    }
                    if is_parts_elem(object, parts, elem_vars) {
                        return is_safe_str_reader(field);
                    }
                    expr_ok(object, parts, elem_vars)
                }
                Expr::Call { callee, args, .. } => {
                    if let Expr::Ident(fname, _) = callee.as_ref() {
                        if is_safe_fn_consumer(fname) {
                            return args.iter().all(|a| {
                                is_parts_elem(&a.value, parts, elem_vars)
                                    || expr_ok(&a.value, parts, elem_vars)
                            });
                        }
                    }
                    if let Expr::Field { object, field, .. } = callee.as_ref() {
                        if is_parts_elem(object, parts, elem_vars)
                            && is_safe_str_reader(field)
                        {
                            return args.iter().all(|a| expr_ok(&a.value, parts, elem_vars));
                        }
                        if matches!(
                            field.as_str(),
                            "get" | "has" | "remove" | "set" | "add" | "contains"
                        ) && expr_ok(object, parts, elem_vars)
                        {
                            // First arg of map get/has/remove/set/add is the key (borrowed &str).
                            return args.iter().enumerate().all(|(i, a)| {
                                (i == 0 && is_parts_elem(&a.value, parts, elem_vars))
                                    || expr_ok(&a.value, parts, elem_vars)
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
                                    || expr_ok(&a.value, parts, elem_vars)
                            });
                        }
                        if matches!(
                            field.as_str(),
                            "len" | "isEmpty" | "append" | "push" | "pop" | "clear"
                                | "get" | "has" | "remove" | "set" | "add" | "contains"
                                | "startsWith" | "endsWith" | "find" | "indexOf" | "count"
                                | "trim" | "trimStart" | "trimEnd" | "strip" | "upper" | "lower"
                                | "byteAt" | "charAt" | "parseInt" | "parseFloat"
                        ) {
                            return expr_ok(object, parts, elem_vars)
                                && args.iter().all(|a| expr_ok(&a.value, parts, elem_vars));
                        }
                        return false;
                    }
                    // Disallow arbitrary user calls while scratch buffer is live,
                    // since a callee could call `.split()` and clobber SCRATCH_BUF.
                    return false;
                }
                Expr::Binary { op, lhs, rhs, .. } => {
                    if matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq) {
                        let l_ok = is_parts_elem(lhs, parts, elem_vars) || expr_ok(lhs, parts, elem_vars);
                        let r_ok = is_parts_elem(rhs, parts, elem_vars) || expr_ok(rhs, parts, elem_vars);
                        return l_ok && r_ok;
                    }
                    expr_ok(lhs, parts, elem_vars) && expr_ok(rhs, parts, elem_vars)
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => expr_ok(expr, parts, elem_vars),
                Expr::Or { lhs, rhs, .. } => {
                    let r_ok = match rhs {
                        OrRhs::Value(e) | OrRhs::Retry(e) | OrRhs::Fail(e) => {
                            expr_ok(e, parts, elem_vars)
                        }
                        OrRhs::Return(Some(e)) => expr_ok(e, parts, elem_vars),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            let mut ev = elem_vars.clone();
                            stmts_ok(b, parts, &mut ev)
                        }
                        OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => true,
                    };
                    expr_ok(lhs, parts, elem_vars) && r_ok
                }
                Expr::Slice { object, start, end, .. } => {
                    expr_ok(object, parts, elem_vars)
                        && start.as_ref().is_none_or(|e| expr_ok(e, parts, elem_vars))
                        && end.as_ref().is_none_or(|e| expr_ok(e, parts, elem_vars))
                }
                Expr::InterpStr(segs, _) => segs.iter().all(|sg| match sg {
                    InterpSegment::Expr { expr, .. } => {
                        is_parts_elem(expr, parts, elem_vars) || expr_ok(expr, parts, elem_vars)
                    }
                    InterpSegment::Text(_) => true,
                }),
                Expr::Array(es, _) | Expr::Set(es, _) => {
                    es.iter().all(|e| expr_ok(e, parts, elem_vars))
                }
                Expr::Map(entries, _) => entries
                    .iter()
                    .all(|(k, v)| expr_ok(k, parts, elem_vars) && expr_ok(v, parts, elem_vars)),
                Expr::New { args, .. } => args.iter().all(|a| expr_ok(&a.value, parts, elem_vars)),
                Expr::Lambda { params, body, .. } => {
                    let fvs = crate::ast::lambda_free_vars(params, body);
                    !fvs.iter().any(|x| parts.contains(x) || elem_vars.contains(x))
                }
                _ => true,
            }
        }

        fn stmts_ok(
            stmts: &[Stmt],
            parts: &HashSet<String>,
            elem_vars: &mut HashSet<String>,
        ) -> bool {
            for s in stmts {
                match s {
                    Stmt::Let { name, is_var, init, .. } => {
                        if let Expr::Index { object, index, .. } = init {
                            if matches!(object.as_ref(), Expr::Ident(n, _) if parts.contains(n)) {
                                if *is_var || !expr_ok(index, parts, elem_vars) {
                                    return false;
                                }
                                elem_vars.insert(name.clone());
                                continue;
                            }
                        }
                        if !expr_ok(init, parts, elem_vars) {
                            return false;
                        }
                    }
                    Stmt::Assign { target, value, .. } => {
                        let target_ok = match target {
                            Expr::Index { object, index, .. } => {
                                expr_ok(object, parts, elem_vars)
                                    && (is_parts_elem(index, parts, elem_vars)
                                        || expr_ok(index, parts, elem_vars))
                            }
                            _ => expr_ok(target, parts, elem_vars),
                        };
                        if !target_ok || !expr_ok(value, parts, elem_vars) {
                            return false;
                        }
                    }
                    Stmt::Expr(e, _) => {
                        if !expr_ok(e, parts, elem_vars) {
                            return false;
                        }
                    }
                    Stmt::Return(opt, _) => {
                        if let Some(e) = opt {
                            if !expr_ok(e, parts, elem_vars) {
                                return false;
                            }
                        }
                    }
                    Stmt::Fail(e, _) | Stmt::Defer(e, _) => {
                        if !expr_ok(e, parts, elem_vars) {
                            return false;
                        }
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        if !expr_ok(cond, parts, elem_vars)
                            || !stmts_ok(then_body, parts, elem_vars)
                        {
                            return false;
                        }
                        if let Some(eb) = else_body {
                            if !stmts_ok(eb, parts, elem_vars) {
                                return false;
                            }
                        }
                    }
                    Stmt::IfLet { expr, then_body, else_body, .. } => {
                        if !expr_ok(expr, parts, elem_vars)
                            || !stmts_ok(then_body, parts, elem_vars)
                        {
                            return false;
                        }
                        if let Some(eb) = else_body {
                            if !stmts_ok(eb, parts, elem_vars) {
                                return false;
                            }
                        }
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        if !expr_ok(cond, parts, elem_vars) || !stmts_ok(body, parts, elem_vars) {
                            return false;
                        }
                    }
                    Stmt::ForIn { var_name, key_var, iter, body, .. } => {
                        if key_var.is_none() && matches!(iter, Expr::Ident(n, _) if parts.contains(n)) {
                            elem_vars.insert(var_name.clone());
                            let ok = stmts_ok(body, parts, elem_vars);
                            elem_vars.remove(var_name);
                            if !ok {
                                return false;
                            }
                            continue;
                        }
                        if !expr_ok(iter, parts, elem_vars) || !stmts_ok(body, parts, elem_vars) {
                            return false;
                        }
                    }
                    Stmt::Arena(b, _) => {
                        if !stmts_ok(b, parts, elem_vars) {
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
        stmts_ok(stmts, &parts, &mut elem_vars)
    }

    pub(super) fn scan_scratch_split_block(stmts: &[Stmt], in_loop: bool, out: &mut HashSet<usize>) {
        if in_loop && Self::count_split_calls_stmts(stmts) == 1 {
            for (i, s) in stmts.iter().enumerate() {
                if let Stmt::Let { name, is_var: false, init: Expr::Call { callee, args, .. }, .. } = s {
                    if args.len() == 1 {
                        if let Expr::Field { field, .. } = callee.as_ref() {
                            if field == "split"
                                && Self::scratch_parts_do_not_escape(&stmts[i + 1..], name)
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
                    Self::scan_scratch_split_block(body, true, out);
                }
                Stmt::If { then_body, else_body, .. }
                | Stmt::IfLet { then_body, else_body, .. } => {
                    Self::scan_scratch_split_block(then_body, in_loop, out);
                    if let Some(eb) = else_body {
                        Self::scan_scratch_split_block(eb, in_loop, out);
                    }
                }
                Stmt::Arena(b, _) => Self::scan_scratch_split_block(b, in_loop, out),
                _ => {}
            }
        }
    }

    pub(super) fn collect_scratch_split_calls(body: &[Stmt]) -> HashSet<usize> {
        let mut out = HashSet::new();
        Self::scan_scratch_split_block(body, false, &mut out);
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
                            "len" | "isEmpty" | "split" | "trim" | "strip" | "upper" | "lower"
                                | "find" | "slice" | "contains" | "startsWith" | "endsWith"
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
                (Expr::Ident(iv, _), Expr::Int(k, _)) if *k >= 0 && self.pos_offset_proven(an, iv) => {
                    return true;
                }
                (Expr::Int(k, _), Expr::Ident(iv, _)) if *k >= 0 && self.pos_offset_proven(an, iv) => {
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
                        if matches!(cg.lookup_slot(an).map(|s| s.ty), Some(LTy::Array(_))) {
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
        for s in stmts {
            match s {
                Stmt::Assign { target: Expr::Ident(n, _), .. } if n == name => return true,
                Stmt::Let { name: n, .. } if n == name => return true,
                Stmt::If { then_body, else_body, .. } => {
                    if Self::stmts_mutate_var(then_body, name)
                        || else_body.as_ref().is_some_and(|eb| Self::stmts_mutate_var(eb, name))
                    {
                        return true;
                    }
                }
                Stmt::ForWhile { body, .. }
                | Stmt::ForIn { body, .. }
                | Stmt::Arena(body, _) => {
                    if Self::stmts_mutate_var(body, name) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    pub(super) fn collect_direct_indexed_arrs(
        &self,
        stmts: &[Stmt],
        idx_var: &str,
        out: &mut HashSet<String>,
        offsets: &mut HashMap<String, i64>,
    ) {
        fn scan_expr(
            cg: &LlvmCodegen,
            e: &Expr,
            idx_var: &str,
            out: &mut HashSet<String>,
            offsets: &mut HashMap<String, i64>,
        ) {
            match e {
                Expr::Index { object, index, .. } => {
                    if let Expr::Ident(an, _) = object.as_ref() {
                        if let Some(slot) = cg.lookup_slot(an) {
                            if matches!(slot.ty, LTy::Array(_)) {
                                match index.as_ref() {
                                    Expr::Ident(iv, _) if iv == idx_var => {
                                        out.insert(an.clone());
                                    }
                                    Expr::Binary { op: BinOp::Sub, lhs, rhs, .. } => {
                                        if let (Expr::Ident(iv, _), Expr::Int(k, _)) =
                                            (lhs.as_ref(), rhs.as_ref())
                                        {
                                            if iv == idx_var && *k >= 0 {
                                                out.insert(an.clone());
                                                let cur = offsets.entry(an.clone()).or_insert(0);
                                                if *k > *cur {
                                                    *cur = *k;
                                                }
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    scan_expr(cg, object, idx_var, out, offsets);
                    scan_expr(cg, index, idx_var, out, offsets);
                }
                Expr::Binary { lhs, rhs, .. } => {
                    scan_expr(cg, lhs, idx_var, out, offsets);
                    scan_expr(cg, rhs, idx_var, out, offsets);
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => {
                    scan_expr(cg, expr, idx_var, out, offsets)
                }
                Expr::Call { callee, args, .. } => {
                    scan_expr(cg, callee, idx_var, out, offsets);
                    for a in args {
                        scan_expr(cg, &a.value, idx_var, out, offsets);
                    }
                }
                Expr::Field { object, .. } => scan_expr(cg, object, idx_var, out, offsets),
                _ => {}
            }
        }
        for s in stmts {
            match s {
                Stmt::Let { init, .. } | Stmt::Expr(init, _) | Stmt::Return(Some(init), _) => {
                    scan_expr(self, init, idx_var, out, offsets);
                }
                Stmt::Assign { target, value, .. } => {
                    scan_expr(self, target, idx_var, out, offsets);
                    scan_expr(self, value, idx_var, out, offsets);
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    scan_expr(self, cond, idx_var, out, offsets);
                    self.collect_direct_indexed_arrs(then_body, idx_var, out, offsets);
                    if let Some(eb) = else_body {
                        self.collect_direct_indexed_arrs(eb, idx_var, out, offsets);
                    }
                }
                _ => {}
            }
        }
    }

    /// Check that the RHS of a while/for condition is loop-invariant with respect to `body`.
    pub(super) fn while_limit_ok(&self, e: &Expr, body: &[Stmt]) -> bool {
        match e {
            Expr::Int(..) => true,
            Expr::Ident(n, _) => {
                !Self::stmts_mutate_var(body, n) && !Self::stmts_declares_name(body, n)
            }
            Expr::Call { callee, args, .. } if args.is_empty() => {
                if let Expr::Field { object, field, .. } = callee.as_ref() {
                    if field == "len" {
                        if let Expr::Ident(an, _) = object.as_ref() {
                            return !Self::stmts_mutate_arr_len_or_reassign(body, an)
                                && !Self::stmts_declares_name(body, an);
                        }
                    }
                }
                false
            }
            Expr::Binary { op: BinOp::Add | BinOp::Sub, lhs, rhs, .. } => {
                self.while_limit_ok(lhs, body) && self.while_limit_ok(rhs, body)
            }
            _ => false,
        }
    }

    /// Collect read-only arrays indexed as `arr[idx]` or `arr[idx + k]` (k >= 0)
    /// and the maximum positive offset used for each array.
    pub(super) fn collect_read_indexed_arrs(
        &self,
        stmts: &[Stmt],
        idx_var: &str,
    ) -> (HashSet<String>, HashMap<String, i64>) {
        fn scan_expr(
            cg: &LlvmCodegen,
            e: &Expr,
            idx_var: &str,
            out: &mut HashSet<String>,
            offsets: &mut HashMap<String, i64>,
        ) {
            match e {
                Expr::Index { object, index, .. } => {
                    if let Expr::Ident(an, _) = object.as_ref() {
                        if let Some(slot) = cg.lookup_slot(an) {
                            if matches!(slot.ty, LTy::Array(_)) {
                                let mut off_opt: Option<i64> = None;
                                match index.as_ref() {
                                    Expr::Ident(iv, _) if iv == idx_var => off_opt = Some(0),
                                    Expr::Binary { op: BinOp::Add, lhs, rhs, .. } => {
                                        let pair = match (lhs.as_ref(), rhs.as_ref()) {
                                            (Expr::Ident(iv, _), Expr::Int(k, _)) if iv == idx_var && *k >= 0 => Some(*k),
                                            (Expr::Int(k, _), Expr::Ident(iv, _)) if iv == idx_var && *k >= 0 => Some(*k),
                                            _ => None,
                                        };
                                        if let Some(k) = pair { off_opt = Some(k); }
                                    }
                                    _ => {}
                                }
                                if let Some(k) = off_opt {
                                    out.insert(an.clone());
                                    let cur = offsets.entry(an.clone()).or_insert(0);
                                    if k > *cur { *cur = k; }
                                }
                            }
                        }
                    }
                    scan_expr(cg, object, idx_var, out, offsets);
                    scan_expr(cg, index, idx_var, out, offsets);
                }
                Expr::Binary { lhs, rhs, .. } => {
                    scan_expr(cg, lhs, idx_var, out, offsets);
                    scan_expr(cg, rhs, idx_var, out, offsets);
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => {
                    scan_expr(cg, expr, idx_var, out, offsets)
                }
                Expr::Call { callee, args, .. } => {
                    scan_expr(cg, callee, idx_var, out, offsets);
                    for a in args {
                        scan_expr(cg, &a.value, idx_var, out, offsets);
                    }
                }
                Expr::Field { object, .. } => scan_expr(cg, object, idx_var, out, offsets),
                Expr::Map(entries, _) => {
                    for (k, v) in entries {
                        scan_expr(cg, k, idx_var, out, offsets);
                        scan_expr(cg, v, idx_var, out, offsets);
                    }
                }
                Expr::Array(elems, _) => {
                    for x in elems { scan_expr(cg, x, idx_var, out, offsets); }
                }
                _ => {}
            }
        }
        fn walk(
            cg: &LlvmCodegen,
            stmts: &[Stmt],
            idx_var: &str,
            out: &mut HashSet<String>,
            offsets: &mut HashMap<String, i64>,
        ) {
            for s in stmts {
                match s {
                    Stmt::Let { init, .. }
                    | Stmt::Expr(init, _)
                    | Stmt::Return(Some(init), _)
                    | Stmt::Fail(init, _)
                    | Stmt::Defer(init, _) => {
                        scan_expr(cg, init, idx_var, out, offsets);
                    }
                    Stmt::Assign { target, value, .. } => {
                        scan_expr(cg, target, idx_var, out, offsets);
                        scan_expr(cg, value, idx_var, out, offsets);
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        scan_expr(cg, cond, idx_var, out, offsets);
                        walk(cg, then_body, idx_var, out, offsets);
                        if let Some(eb) = else_body {
                            walk(cg, eb, idx_var, out, offsets);
                        }
                    }
                    Stmt::IfLet { then_body, else_body, .. } => {
                        walk(cg, then_body, idx_var, out, offsets);
                        if let Some(eb) = else_body {
                            walk(cg, eb, idx_var, out, offsets);
                        }
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        scan_expr(cg, cond, idx_var, out, offsets);
                        walk(cg, body, idx_var, out, offsets);
                    }
                    Stmt::ForIn { iter, body, .. } => {
                        scan_expr(cg, iter, idx_var, out, offsets);
                        walk(cg, body, idx_var, out, offsets);
                    }
                    Stmt::Arena(body, _) => walk(cg, body, idx_var, out, offsets),
                    _ => {}
                }
            }
        }
        let mut out = HashSet::new();
        let mut offsets = HashMap::new();
        walk(self, stmts, idx_var, &mut out, &mut offsets);
        (out, offsets)
    }

    pub(super) fn pos_offset_proven(&self, an: &str, iv: &str) -> bool {
        self.in_bounds_pos_offset
            .get(iv)
            .map(|s| s.contains(an))
            .unwrap_or(false)
            && self.in_bounds_vars
                .get(iv)
                .map(|s| s.contains(an))
                .unwrap_or(false)
    }

    /// Find `self.<field>` array fields accessed in a loop body that can be
    /// safely cached for the loop's duration: the body must not reassign the
    /// field, resize the array, or call arbitrary functions/methods that could.
    pub(super) fn collect_hoistable_self_field_arrays(
        &self,
        body: &[Stmt],
    ) -> Vec<(String, usize, LTy)> {
        let Some(self_slot) = self.lookup_slot("self") else { return Vec::new(); };
        let LTy::Class(cn) = self_slot.ty.clone() else { return Vec::new(); };
        let Some(fields) = self.class_field_idx.get(&cn) else { return Vec::new(); };
        let mut array_fields: HashMap<String, (usize, LTy)> = HashMap::new();
        for (name, (idx, ty)) in fields.iter() {
            if matches!(ty, LTy::Array(_)) {
                array_fields.insert(name.clone(), (*idx, ty.clone()));
            }
        }
        if array_fields.is_empty() {
            return Vec::new();
        }
        struct Scan<'a> {
            array_fields: &'a HashMap<String, (usize, LTy)>,
            used: HashSet<String>,
            unsafe_any: bool,
        }
        fn is_self(e: &Expr) -> bool {
            matches!(e, Expr::Ident(n, _) if n == "self")
        }
        fn scan_expr(sc: &mut Scan, e: &Expr) {
            match e {
                Expr::Field { object, field, .. } => {
                    if is_self(object) && sc.array_fields.contains_key(field) {
                        sc.used.insert(field.clone());
                    }
                    scan_expr(sc, object);
                }
                Expr::Call { callee, args, .. } => {
                    if let Expr::Field { object, field, .. } = callee.as_ref() {
                        if let Expr::Field { object: base, field: base_field, .. } = object.as_ref() {
                            if is_self(base) && sc.array_fields.contains_key(base_field) {
                                if !matches!(field.as_str(), "swap" | "len") {
                                    sc.unsafe_any = true;
                                }
                            } else {
                                sc.unsafe_any = true;
                            }
                        } else if is_self(object) {
                            sc.unsafe_any = true;
                        } else {
                            sc.unsafe_any = true;
                        }
                    } else {
                        sc.unsafe_any = true;
                    }
                    scan_expr(sc, callee);
                    for a in args {
                        scan_expr(sc, &a.value);
                    }
                }
                Expr::Index { object, index, .. } => {
                    scan_expr(sc, object);
                    scan_expr(sc, index);
                }
                Expr::Slice { object, start, end, .. } => {
                    scan_expr(sc, object);
                    if let Some(x) = start { scan_expr(sc, x); }
                    if let Some(x) = end { scan_expr(sc, x); }
                }
                Expr::Range { start, end, .. } => {
                    scan_expr(sc, start);
                    scan_expr(sc, end);
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => scan_expr(sc, expr),
                Expr::Binary { lhs, rhs, .. } => {
                    scan_expr(sc, lhs);
                    scan_expr(sc, rhs);
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    scan_expr(sc, first);
                    for (_, e) in ops { scan_expr(sc, e); }
                }
                Expr::Or { lhs, rhs, .. } => {
                    scan_expr(sc, lhs);
                    match rhs {
                        OrRhs::Value(d) | OrRhs::Retry(d) => scan_expr(sc, d),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => scan_stmts(sc, b),
                        OrRhs::Return(Some(e)) | OrRhs::Fail(e) => scan_expr(sc, e),
                        _ => {}
                    }
                }
                Expr::InterpStr(segs, _) => {
                    for seg in segs {
                        if let InterpSegment::Expr { expr, .. } = seg { scan_expr(sc, expr); }
                    }
                }
                Expr::Array(xs, _) | Expr::Set(xs, _) => {
                    for x in xs { scan_expr(sc, x); }
                }
                Expr::Map(entries, _) => {
                    for (k, v) in entries { scan_expr(sc, k); scan_expr(sc, v); }
                }
                Expr::New { args, .. } => {
                    for a in args { scan_expr(sc, &a.value); }
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    scan_expr(sc, scrutinee);
                    for arm in arms {
                        scan_expr(sc, &arm.body);
                    }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    scan_expr(sc, cond);
                    scan_stmts(sc, then_body);
                    scan_stmts(sc, else_body);
                }
                Expr::Lambda { .. } => {
                    // Lambdas may capture self; keep the optimization conservative.
                    sc.unsafe_any = true;
                }
                _ => {}
            }
        }
        fn scan_stmts(sc: &mut Scan, stmts: &[Stmt]) {
            for st in stmts {
                match st {
                    Stmt::Let { init, .. }
                    | Stmt::Expr(init, _)
                    | Stmt::Return(Some(init), _)
                    | Stmt::Fail(init, _)
                    | Stmt::Defer(init, _) => scan_expr(sc, init),
                    Stmt::Assign { target, value, .. } => {
                        match target {
                            Expr::Ident(n, _) if n == "self" => sc.unsafe_any = true,
                            Expr::Field { object, field, .. }
                                if is_self(object) && sc.array_fields.contains_key(field) =>
                            {
                                sc.unsafe_any = true;
                            }
                            _ => {}
                        }
                        scan_expr(sc, target);
                        scan_expr(sc, value);
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        scan_expr(sc, cond);
                        scan_stmts(sc, then_body);
                        if let Some(eb) = else_body { scan_stmts(sc, eb); }
                    }
                    Stmt::IfLet { expr, then_body, else_body, .. } => {
                        scan_expr(sc, expr);
                        scan_stmts(sc, then_body);
                        if let Some(eb) = else_body { scan_stmts(sc, eb); }
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        scan_expr(sc, cond);
                        scan_stmts(sc, body);
                    }
                    Stmt::ForIn { iter, body, .. } => {
                        scan_expr(sc, iter);
                        scan_stmts(sc, body);
                    }
                    Stmt::Arena(body, _) => scan_stmts(sc, body),
                    _ => {}
                }
            }
        }
        let mut sc = Scan { array_fields: &array_fields, used: HashSet::new(), unsafe_any: false };
        scan_stmts(&mut sc, body);
        if sc.unsafe_any {
            return Vec::new();
        }
        let mut out: Vec<(String, usize, LTy)> = sc
            .used
            .into_iter()
            .filter_map(|f| array_fields.get(&f).map(|(i, t)| (f, *i, t.clone())))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Find local (or parameter) array variables referenced in a loop body that
    /// can safely have their array/buffer/len/iter/rc views hoisted for the loop.
    /// Conservative: if any referenced local array may be resized/reassigned or
    /// escapes to a call, no arrays are hoisted for this loop.
    pub(super) fn collect_hoistable_local_arrays(
        &self,
        body: &[Stmt],
        cond: Option<&Expr>,
    ) -> Vec<(String, LTy)> {
        let mut used: HashSet<String> = HashSet::new();
        let mut call_arg_idents: HashSet<String> = HashSet::new();
        let mut has_lambda = false;
        fn walk_expr(
            cg: &LlvmCodegen,
            e: &Expr,
            used: &mut HashSet<String>,
            call_args: &mut HashSet<String>,
            has_lambda: &mut bool,
        ) {
            match e {
                Expr::Ident(n, _) => {
                    if let Some(sl) = cg.lookup_slot(n) {
                        if matches!(sl.ty, LTy::Array(_)) {
                            used.insert(n.clone());
                        }
                    }
                }
                Expr::Call { callee, args, .. } => {
                    for a in args {
                        let mut tmp = HashSet::new();
                        // collect all identifiers in argument expression
                        fn collect_ids(e: &Expr, out: &mut HashSet<String>) {
                            match e {
                                Expr::Ident(n, _) => { out.insert(n.clone()); }
                                Expr::Field { object, .. } => collect_ids(object, out),
                                Expr::Index { object, index, .. } => { collect_ids(object, out); collect_ids(index, out); }
                                Expr::Slice { object, start, end, .. } => {
                                    collect_ids(object, out);
                                    if let Some(x) = start { collect_ids(x, out); }
                                    if let Some(x) = end { collect_ids(x, out); }
                                }
                                Expr::Binary { lhs, rhs, .. } => { collect_ids(lhs, out); collect_ids(rhs, out); }
                                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => collect_ids(expr, out),
                                Expr::InterpStr(segs, _) => {
                                    for sg in segs { if let InterpSegment::Expr { expr, .. } = sg { collect_ids(expr, out); } }
                                }
                                Expr::Array(xs, _) | Expr::Set(xs, _) => for x in xs { collect_ids(x, out); },
                                Expr::Map(entries, _) => for (k, v) in entries { collect_ids(k, out); collect_ids(v, out); },
                                Expr::New { args, .. } => for a in args { collect_ids(&a.value, out); },
                                Expr::ChainedCmp { first, ops, .. } => { collect_ids(first, out); for (_, x) in ops { collect_ids(x, out); } }
                                Expr::Range { start, end, .. } => { collect_ids(start, out); collect_ids(end, out); }
                                _ => {}
                            }
                        }
                        collect_ids(&a.value, &mut tmp);
                        call_args.extend(tmp);
                        walk_expr(cg, &a.value, used, call_args, has_lambda);
                    }
                    walk_expr(cg, callee, used, call_args, has_lambda);
                }
                Expr::Field { object, .. } => walk_expr(cg, object, used, call_args, has_lambda),
                Expr::Index { object, index, .. } => {
                    walk_expr(cg, object, used, call_args, has_lambda);
                    walk_expr(cg, index, used, call_args, has_lambda);
                }
                Expr::Slice { object, start, end, .. } => {
                    walk_expr(cg, object, used, call_args, has_lambda);
                    if let Some(x) = start { walk_expr(cg, x, used, call_args, has_lambda); }
                    if let Some(x) = end { walk_expr(cg, x, used, call_args, has_lambda); }
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => walk_expr(cg, expr, used, call_args, has_lambda),
                Expr::Binary { lhs, rhs, .. } => {
                    walk_expr(cg, lhs, used, call_args, has_lambda);
                    walk_expr(cg, rhs, used, call_args, has_lambda);
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    walk_expr(cg, first, used, call_args, has_lambda);
                    for (_, x) in ops { walk_expr(cg, x, used, call_args, has_lambda); }
                }
                Expr::Or { lhs, rhs, .. } => {
                    walk_expr(cg, lhs, used, call_args, has_lambda);
                    match rhs {
                        OrRhs::Value(d) | OrRhs::Retry(d) => walk_expr(cg, d, used, call_args, has_lambda),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => walk_stmts(cg, b, used, call_args, has_lambda),
                        OrRhs::Return(Some(x)) | OrRhs::Fail(x) => walk_expr(cg, x, used, call_args, has_lambda),
                        _ => {}
                    }
                }
                Expr::InterpStr(segs, _) => {
                    for sg in segs {
                        if let InterpSegment::Expr { expr, .. } = sg {
                            walk_expr(cg, expr, used, call_args, has_lambda);
                        }
                    }
                }
                Expr::Array(xs, _) | Expr::Set(xs, _) => {
                    for x in xs { walk_expr(cg, x, used, call_args, has_lambda); }
                }
                Expr::Map(entries, _) => {
                    for (k, v) in entries {
                        walk_expr(cg, k, used, call_args, has_lambda);
                        walk_expr(cg, v, used, call_args, has_lambda);
                    }
                }
                Expr::New { args, .. } => {
                    for a in args { walk_expr(cg, &a.value, used, call_args, has_lambda); }
                }
                Expr::Range { start, end, .. } => {
                    walk_expr(cg, start, used, call_args, has_lambda);
                    walk_expr(cg, end, used, call_args, has_lambda);
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    walk_expr(cg, scrutinee, used, call_args, has_lambda);
                    for arm in arms { walk_expr(cg, &arm.body, used, call_args, has_lambda); }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    walk_expr(cg, cond, used, call_args, has_lambda);
                    walk_stmts(cg, then_body, used, call_args, has_lambda);
                    walk_stmts(cg, else_body, used, call_args, has_lambda);
                }
                Expr::Lambda { .. } => { *has_lambda = true; }
                _ => {}
            }
        }
        fn walk_stmts(
            cg: &LlvmCodegen,
            stmts: &[Stmt],
            used: &mut HashSet<String>,
            call_args: &mut HashSet<String>,
            has_lambda: &mut bool,
        ) {
            for st in stmts {
                match st {
                    Stmt::Let { init, .. }
                    | Stmt::Expr(init, _)
                    | Stmt::Return(Some(init), _)
                    | Stmt::Fail(init, _)
                    | Stmt::Defer(init, _) => walk_expr(cg, init, used, call_args, has_lambda),
                    Stmt::Assign { target, value, .. } => {
                        walk_expr(cg, target, used, call_args, has_lambda);
                        walk_expr(cg, value, used, call_args, has_lambda);
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        walk_expr(cg, cond, used, call_args, has_lambda);
                        walk_stmts(cg, then_body, used, call_args, has_lambda);
                        if let Some(eb) = else_body {
                            walk_stmts(cg, eb, used, call_args, has_lambda);
                        }
                    }
                    Stmt::IfLet { expr, then_body, else_body, .. } => {
                        walk_expr(cg, expr, used, call_args, has_lambda);
                        walk_stmts(cg, then_body, used, call_args, has_lambda);
                        if let Some(eb) = else_body {
                            walk_stmts(cg, eb, used, call_args, has_lambda);
                        }
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        walk_expr(cg, cond, used, call_args, has_lambda);
                        walk_stmts(cg, body, used, call_args, has_lambda);
                    }
                    Stmt::ForIn { iter, body, .. } => {
                        walk_expr(cg, iter, used, call_args, has_lambda);
                        walk_stmts(cg, body, used, call_args, has_lambda);
                    }
                    Stmt::Arena(body, _) => walk_stmts(cg, body, used, call_args, has_lambda),
                    _ => {}
                }
            }
        }
        if let Some(c) = cond { walk_expr(self, c, &mut used, &mut call_arg_idents, &mut has_lambda); }
        walk_stmts(self, body, &mut used, &mut call_arg_idents, &mut has_lambda);
        if has_lambda || used.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for name in used {
            if call_arg_idents.contains(&name) {
                return Vec::new();
            }
            if Self::stmts_mutate_arr_len_or_reassign(body, &name)
                || Self::stmts_mutate_var(body, &name)
                || Self::stmts_declares_name(body, &name)
            {
                return Vec::new();
            }
            if let Some(sl) = self.lookup_slot(&name) {
                if let LTy::Array(et) = &sl.ty {
                    out.push((name, (**et).clone()));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    pub(super) fn collect_any_written_arrs(stmts: &[Stmt], out: &mut HashSet<String>) {
        for s in stmts {
            match s {
                Stmt::Assign { target: Expr::Index { object, .. }, .. } => {
                    if let Expr::Ident(an, _) = object.as_ref() {
                        out.insert(an.clone());
                    }
                }
                Stmt::If { then_body, else_body, .. } => {
                    Self::collect_any_written_arrs(then_body, out);
                    if let Some(eb) = else_body {
                        Self::collect_any_written_arrs(eb, out);
                    }
                }
                Stmt::IfLet { then_body, else_body, .. } => {
                    Self::collect_any_written_arrs(then_body, out);
                    if let Some(eb) = else_body {
                        Self::collect_any_written_arrs(eb, out);
                    }
                }
                Stmt::ForWhile { body, .. } | Stmt::ForIn { body, .. } | Stmt::Arena(body, _) => {
                    Self::collect_any_written_arrs(body, out);
                }
                _ => {}
            }
        }
    }

    pub(super) fn collect_flat_written_arrs(&self, stmts: &[Stmt], idx_var: &str) -> Vec<String> {
        fn walk(
            cg: &LlvmCodegen,
            stmts: &[Stmt],
            idx_var: &str,
            set: &mut HashSet<String>,
        ) {
            for s in stmts {
                match s {
                    Stmt::Assign { target: Expr::Index { object, index, .. }, .. } => {
                        if let (Expr::Ident(an, _), Expr::Ident(iv, _)) =
                            (object.as_ref(), index.as_ref())
                        {
                            if iv == idx_var {
                                if let Some(slot) = cg.lookup_slot(an) {
                                    if let LTy::Array(ref elem) = slot.ty {
                                        if matches!(
                                            elem.as_ref(),
                                            LTy::Int | LTy::Float | LTy::Bool | LTy::Enum(_)
                                        ) {
                                            set.insert(an.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Stmt::If { then_body, else_body, .. } => {
                        walk(cg, then_body, idx_var, set);
                        if let Some(eb) = else_body {
                            walk(cg, eb, idx_var, set);
                        }
                    }
                    Stmt::IfLet { name, then_body, else_body, .. } => {
                        if name != idx_var {
                            walk(cg, then_body, idx_var, set);
                        }
                        if let Some(eb) = else_body {
                            walk(cg, eb, idx_var, set);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut set = HashSet::new();
        walk(self, stmts, idx_var, &mut set);
        set.retain(|an| !Self::stmts_declares_name(stmts, an));
        let mut v: Vec<String> = set.into_iter().collect();
        v.sort();
        v
    }

    pub(super) fn stmts_idx_step_expr(stmts: &[Stmt], idx_name: &str) -> Option<Expr> {
        let mut found: Option<Expr> = None;
        for s in stmts {
            match s {
                Stmt::Assign { target: Expr::Ident(n, _), op, value, .. } if n == idx_name => {
                    if !matches!(op, AssignOp::PlusEq) {
                        return None;
                    }
                    if matches!(value, Expr::Int(v, _) if *v > 0) || matches!(value, Expr::Ident(_, _)) {
                        if found.is_some() {
                            return None; // require single unambiguous step
                        }
                        found = Some(value.clone());
                    } else {
                        return None;
                    }
                }
                Stmt::ForWhile { .. } | Stmt::ForIn { .. } | Stmt::If { .. } | Stmt::IfLet { .. } | Stmt::Arena(..) => {
                    // Conservatively disallow branching/nested modifications of `idx_name`.
                    if Self::stmts_mutate_arr_len_or_reassign(std::slice::from_ref(s), idx_name) {
                        return None;
                    }
                }
                _ => {}
            }
        }
        // Also ensure step variable itself is not mutated inside the loop.
        if let Some(Expr::Ident(ref sn, _)) = found {
            if Self::stmts_mutate_arr_len_or_reassign(stmts, sn) {
                return None;
            }
        }
        found
    }

    /// Requires `idx_name -= step` strictly as the last statement of `stmts` and
    /// no earlier mutation of `idx_name`, ensuring `idx_name` stays in `[lo, init]`
    /// at every access inside the loop body.
    pub(super) fn stmts_idx_dec_step_expr(stmts: &[Stmt], idx_name: &str) -> Option<Expr> {
        let (last, rest) = stmts.split_last()?;
        let Stmt::Assign { target: Expr::Ident(n, _), op, value, .. } = last else {
            return None;
        };
        if n != idx_name {
            return None;
        }
        let step_e = match op {
            AssignOp::MinusEq => value,
            AssignOp::Assign => {
                if let Expr::Binary { op: BinOp::Sub, lhs, rhs, .. } = value {
                    if matches!(lhs.as_ref(), Expr::Ident(ln, _) if ln == idx_name) {
                        rhs.as_ref()
                    } else {
                        return None;
                    }
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        if !(matches!(step_e, Expr::Int(v, _) if *v > 0) || matches!(step_e, Expr::Ident(_, _))) {
            return None;
        }
        if Self::stmts_mutate_var(rest, idx_name) {
            return None;
        }
        if let Expr::Ident(sn, _) = step_e {
            if Self::stmts_mutate_var(stmts, sn) {
                return None;
            }
        }
        Some(step_e.clone())
    }

    pub(super) fn collect_sub_var_indexed_arrs(stmts: &[Stmt], idx_name: &str) -> Vec<(String, String)> {
        fn walk_expr(e: &Expr, idx_name: &str, out: &mut HashSet<(String, String)>) {
            match e {
                Expr::Index { object, index, .. } => {
                    if let (
                        Expr::Ident(an, _),
                        Expr::Binary { op: BinOp::Sub, lhs, rhs, .. },
                    ) = (object.as_ref(), index.as_ref())
                    {
                        if let (Expr::Ident(iv, _), Expr::Ident(ov, _)) =
                            (lhs.as_ref(), rhs.as_ref())
                        {
                            if iv == idx_name {
                                out.insert((an.clone(), ov.clone()));
                            }
                        }
                    }
                    walk_expr(object, idx_name, out);
                    walk_expr(index, idx_name, out);
                }
                Expr::Binary { lhs, rhs, .. } => {
                    walk_expr(lhs, idx_name, out);
                    walk_expr(rhs, idx_name, out);
                }
                Expr::Unary { expr: i, .. } | Expr::Field { object: i, .. } => {
                    walk_expr(i, idx_name, out);
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    walk_expr(cond, idx_name, out);
                    walk_stmts(then_body, idx_name, out);
                    walk_stmts(else_body, idx_name, out);
                }
                Expr::Call { callee, args, .. } => {
                    walk_expr(callee, idx_name, out);
                    for a in args {
                        walk_expr(&a.value, idx_name, out);
                    }
                }
                _ => {}
            }
        }
        fn walk_stmts(stmts: &[Stmt], idx_name: &str, out: &mut HashSet<(String, String)>) {
            for s in stmts {
                match s {
                    Stmt::Let { init, .. } | Stmt::Expr(init, _) | Stmt::Return(Some(init), _) => {
                        walk_expr(init, idx_name, out);
                    }
                    Stmt::Assign { target, value, .. } => {
                        walk_expr(target, idx_name, out);
                        walk_expr(value, idx_name, out);
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        walk_expr(cond, idx_name, out);
                        walk_stmts(then_body, idx_name, out);
                        if let Some(eb) = else_body {
                            walk_stmts(eb, idx_name, out);
                        }
                    }
                    Stmt::IfLet { expr, then_body, else_body, .. } => {
                        walk_expr(expr, idx_name, out);
                        walk_stmts(then_body, idx_name, out);
                        if let Some(eb) = else_body {
                            walk_stmts(eb, idx_name, out);
                        }
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        walk_expr(cond, idx_name, out);
                        walk_stmts(body, idx_name, out);
                    }
                    Stmt::ForIn { body, .. } | Stmt::Arena(body, _) => {
                        walk_stmts(body, idx_name, out);
                    }
                    _ => {}
                }
            }
        }
        let mut set = HashSet::new();
        walk_stmts(stmts, idx_name, &mut set);
        let mut v: Vec<(String, String)> = set.into_iter().collect();
        v.sort();
        v
    }

    pub(super) fn stmts_mutate_arr_len_or_reassign(stmts: &[Stmt], arr_name: &str) -> bool {
        for s in stmts {
            let hit = match s {
                Stmt::Let { init, .. } => Self::expr_mutates_arr(init, arr_name),
                Stmt::Assign { target, value, .. } => {
                    matches!(target, Expr::Ident(n, _) if n == arr_name)
                        || Self::expr_mutates_arr(target, arr_name)
                        || Self::expr_mutates_arr(value, arr_name)
                }
                Stmt::Return(Some(e), _)
                | Stmt::Fail(e, _)
                | Stmt::Defer(e, _)
                | Stmt::Expr(e, _) => Self::expr_mutates_arr(e, arr_name),
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
                Stmt::Arena(b, _) => Self::stmts_mutate_arr_len_or_reassign(b, arr_name),
                Stmt::If { cond, then_body, else_body, .. } => {
                    Self::expr_mutates_arr(cond, arr_name)
                        || Self::stmts_mutate_arr_len_or_reassign(then_body, arr_name)
                        || else_body
                            .as_deref()
                            .is_some_and(|eb| Self::stmts_mutate_arr_len_or_reassign(eb, arr_name))
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    Self::expr_mutates_arr(expr, arr_name)
                        || Self::stmts_mutate_arr_len_or_reassign(then_body, arr_name)
                        || else_body
                            .as_deref()
                            .is_some_and(|eb| Self::stmts_mutate_arr_len_or_reassign(eb, arr_name))
                }
                Stmt::ForWhile { cond, body, .. } => {
                    Self::expr_mutates_arr(cond, arr_name)
                        || Self::stmts_mutate_arr_len_or_reassign(body, arr_name)
                }
                Stmt::ForIn { iter, body, .. } => {
                    Self::expr_mutates_arr(iter, arr_name)
                        || Self::stmts_mutate_arr_len_or_reassign(body, arr_name)
                }
            };
            if hit {
                return true;
            }
        }
        Self::stmts_passes_var_arg(stmts, arr_name)
    }

    pub(super) fn stmts_invalidate_bounds(stmts: &[Stmt], arr_name: &str, idx_name: &str) -> bool {
        if Self::stmts_mutate_arr_len_or_reassign(stmts, arr_name)
            || Self::stmts_mutate_arr_len_or_reassign(stmts, idx_name)
        {
            return true;
        }
        for s in stmts {
            let hit = match s {
                Stmt::Let { name, init, .. } => {
                    name == arr_name
                        || name == idx_name
                        || Self::expr_mutates_arr(init, arr_name)
                        || Self::expr_mutates_arr(init, idx_name)
                }
                Stmt::Assign { target, value, .. } => {
                    Self::expr_mutates_arr(target, arr_name)
                        || Self::expr_mutates_arr(target, idx_name)
                        || Self::expr_mutates_arr(value, arr_name)
                        || Self::expr_mutates_arr(value, idx_name)
                }
                Stmt::Return(Some(e), _)
                | Stmt::Fail(e, _)
                | Stmt::Defer(e, _)
                | Stmt::Expr(e, _) => {
                    Self::expr_mutates_arr(e, arr_name) || Self::expr_mutates_arr(e, idx_name)
                }
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
                Stmt::Arena(b, _) => Self::stmts_invalidate_bounds(b, arr_name, idx_name),
                Stmt::If { cond, then_body, else_body, .. } => {
                    Self::expr_mutates_arr(cond, arr_name)
                        || Self::expr_mutates_arr(cond, idx_name)
                        || Self::stmts_invalidate_bounds(then_body, arr_name, idx_name)
                        || else_body
                            .as_deref()
                            .is_some_and(|eb| Self::stmts_invalidate_bounds(eb, arr_name, idx_name))
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    Self::expr_mutates_arr(expr, arr_name)
                        || Self::expr_mutates_arr(expr, idx_name)
                        || Self::stmts_invalidate_bounds(then_body, arr_name, idx_name)
                        || else_body
                            .as_deref()
                            .is_some_and(|eb| Self::stmts_invalidate_bounds(eb, arr_name, idx_name))
                }
                Stmt::ForWhile { cond, body, .. } => {
                    Self::expr_mutates_arr(cond, arr_name)
                        || Self::expr_mutates_arr(cond, idx_name)
                        || Self::stmts_invalidate_bounds(body, arr_name, idx_name)
                }
                Stmt::ForIn { iter, body, .. } => {
                    Self::expr_mutates_arr(iter, arr_name)
                        || Self::expr_mutates_arr(iter, idx_name)
                        || Self::stmts_invalidate_bounds(body, arr_name, idx_name)
                }
            };
            if hit {
                return true;
            }
        }
        false
    }

    pub(super) fn expr_mutates_arr(e: &Expr, arr_name: &str) -> bool {
        match e {
            Expr::Call { callee, args, .. } => {
                if let Expr::Field { object, field, .. } = callee.as_ref() {
                    if let Expr::Ident(n, _) = object.as_ref() {
                        if n == arr_name
                            && matches!(
                                field.as_str(),
                                "append" | "pop" | "clear" | "remove" | "insert" | "push"
                                    | "resize" | "sort" | "reverse" | "extend" | "set"
                            )
                        {
                            return true;
                        }
                    }
                }
                if args.iter().any(|a| {
                    a.is_var && Self::count_ident_in_expr(&a.value, arr_name) > 0
                }) {
                    return true;
                }
                Self::expr_mutates_arr(callee, arr_name)
                    || args.iter().any(|a| Self::expr_mutates_arr(&a.value, arr_name))
            }
            Expr::Binary { lhs, rhs, .. } => {
                Self::expr_mutates_arr(lhs, arr_name) || Self::expr_mutates_arr(rhs, arr_name)
            }
            Expr::Unary { expr, .. } | Expr::Try { expr, .. } => {
                Self::expr_mutates_arr(expr, arr_name)
            }
            Expr::Field { object, .. } => Self::expr_mutates_arr(object, arr_name),
            Expr::Index { object, index, .. } => {
                Self::expr_mutates_arr(object, arr_name) || Self::expr_mutates_arr(index, arr_name)
            }
            Expr::Slice { object, start, end, .. } => {
                Self::expr_mutates_arr(object, arr_name)
                    || start.as_ref().is_some_and(|x| Self::expr_mutates_arr(x, arr_name))
                    || end.as_ref().is_some_and(|x| Self::expr_mutates_arr(x, arr_name))
            }
            Expr::Range { start, end, .. } => {
                Self::expr_mutates_arr(start, arr_name) || Self::expr_mutates_arr(end, arr_name)
            }
            Expr::InterpStr(segs, _) => segs.iter().any(|sg| match sg {
                InterpSegment::Expr { expr: ie, .. } => Self::expr_mutates_arr(ie, arr_name),
                _ => false,
            }),
            Expr::Array(es, _) | Expr::Set(es, _) => {
                es.iter().any(|x| Self::expr_mutates_arr(x, arr_name))
            }
            Expr::Map(entries, _) => entries.iter().any(|(k, v)| {
                Self::expr_mutates_arr(k, arr_name) || Self::expr_mutates_arr(v, arr_name)
            }),
            Expr::New { args, .. } => args.iter().any(|a| {
                (a.is_var && Self::count_ident_in_expr(&a.value, arr_name) > 0)
                    || Self::expr_mutates_arr(&a.value, arr_name)
            }),
            Expr::ChainedCmp { first, ops, .. } => {
                Self::expr_mutates_arr(first, arr_name)
                    || ops.iter().any(|(_, x)| Self::expr_mutates_arr(x, arr_name))
            }
            Expr::Or { lhs, rhs, .. } => {
                if Self::expr_mutates_arr(lhs, arr_name) {
                    return true;
                }
                match rhs {
                    OrRhs::Value(d) | OrRhs::Retry(d) => Self::expr_mutates_arr(d, arr_name),
                    OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                        Self::stmts_mutate_arr_len_or_reassign(b, arr_name)
                    }
                    OrRhs::Return(Some(e)) | OrRhs::Fail(e) => Self::expr_mutates_arr(e, arr_name),
                    OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => false,
                }
            }
            Expr::Switch { scrutinee, arms, .. } => {
                Self::expr_mutates_arr(scrutinee, arr_name)
                    || arms.iter().any(|a| Self::expr_mutates_arr(&a.body, arr_name))
            }
            Expr::If { cond, then_body, else_body, .. } => {
                Self::expr_mutates_arr(cond, arr_name)
                    || Self::stmts_mutate_arr_len_or_reassign(then_body, arr_name)
                    || Self::stmts_mutate_arr_len_or_reassign(else_body, arr_name)
            }
            Expr::Lambda { body, .. } => Self::stmts_mutate_arr_len_or_reassign(body, arr_name),
            _ => false,
        }
    }

    pub(super) fn is_fresh_arr_expr(e: &Expr) -> bool {
        match e {
            Expr::Array(_, _) | Expr::Slice { .. } => true,
            Expr::Call { callee, .. } => {
                if let Expr::Field { field, .. } = callee.as_ref() {
                    matches!(
                        field.as_str(),
                        "filter" | "map" | "parMap" | "sorted" | "reversed" | "split" | "chars"
                            | "lines" | "keys" | "values"
                    )
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    pub(super) fn find_first_return_in_expr(e: &Expr) -> Option<&Expr> {
        match e {
            Expr::If { then_body, else_body, .. } => Self::find_first_return_expr(then_body)
                .or_else(|| Self::find_first_return_expr(else_body)),
            Expr::Or { rhs, .. } => match rhs {
                OrRhs::Block(stmts) | OrRhs::ErrBlock { body: stmts, .. } => {
                    Self::find_first_return_expr(stmts)
                }
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn find_first_return_expr(stmts: &[Stmt]) -> Option<&Expr> {
        for s in stmts {
            match s {
                Stmt::Return(Some(e), _) => return Some(e),
                Stmt::Let { init, .. } | Stmt::Expr(init, _) => {
                    if let Some(e) = Self::find_first_return_in_expr(init) {
                        return Some(e);
                    }
                }
                Stmt::If { then_body, else_body, .. }
                | Stmt::IfLet { then_body, else_body, .. } => {
                    if let Some(e) = Self::find_first_return_expr(then_body) {
                        return Some(e);
                    }
                    if let Some(eb) = else_body {
                        if let Some(e) = Self::find_first_return_expr(eb) {
                            return Some(e);
                        }
                    }
                }
                Stmt::ForIn { body, .. }
                | Stmt::ForWhile { body, .. }
                | Stmt::Arena(body, _) => {
                    if let Some(e) = Self::find_first_return_expr(body) {
                        return Some(e);
                    }
                }
                _ => {}
            }
        }
        None
    }

    pub(super) fn infer_lambda_ret_lty(&self, arr_expr: &Expr, lam: &Expr) -> LTy {
        let elem_ty = match self.infer_lty(arr_expr) {
            LTy::Array(inner) => *inner,
            _ => LTy::Int,
        };
        if let Expr::Lambda {
            params,
            ret,
            body,
            is_expr,
            ..
        } = lam
        {
            if let Some(rt) = ret {
                return self.lty(rt);
            }
            let p_name = params
                .first()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "_".into());
            let p_ty = params
                .first()
                .and_then(|p| p.ty.as_ref())
                .map(|t| self.lty(t))
                .unwrap_or(elem_ty);
            self.extra_types.borrow_mut().push((p_name, p_ty));
            let r = if *is_expr {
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
            self.extra_types.borrow_mut().pop();
            r
        } else {
            LTy::Int
        }
    }

    pub(super) fn camel_to_snake(s: &str) -> String {
        let mut out = String::new();
        for (i, c) in s.chars().enumerate() {
            if c.is_ascii_uppercase() {
                if i > 0 { out.push('_'); }
                out.push(c.to_ascii_lowercase());
            } else {
                out.push(c);
            }
        }
        out
    }

    pub(super) fn expr_label(&self, e: &Expr) -> String {
        match e {
            Expr::Ident(n, _) => n.clone(),
            Expr::Field { object, field, .. } => format!("{}.{field}", self.expr_label(object)),
            _ => "expr".into(),
        }
    }

    pub(super) fn stmts_have_any_call(stmts: &[Stmt]) -> bool {
        fn expr_has_call(e: &Expr) -> bool {
            match e {
                Expr::Call { .. } => true,
                Expr::Field { object, .. } | Expr::Unary { expr: object, .. } => expr_has_call(object),
                Expr::Index { object, index, .. } | Expr::Binary { lhs: object, rhs: index, .. } => {
                    expr_has_call(object) || expr_has_call(index)
                }
                Expr::InterpStr(segs, _) => segs.iter().any(|sg| match sg {
                    InterpSegment::Expr { expr: ie, .. } => expr_has_call(ie),
                    _ => false,
                }),
                Expr::Or { lhs, rhs, .. } => {
                    expr_has_call(lhs)
                        || match rhs {
                            OrRhs::Value(d) | OrRhs::Retry(d) | OrRhs::Fail(d) => expr_has_call(d),
                            OrRhs::Return(Some(re)) => expr_has_call(re),
                            OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                                LlvmCodegen::stmts_have_any_call(b)
                            }
                            OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => false,
                        }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    expr_has_call(cond)
                        || LlvmCodegen::stmts_have_any_call(then_body)
                        || LlvmCodegen::stmts_have_any_call(else_body)
                }
                Expr::Array(items, _) | Expr::Set(items, _) => items.iter().any(expr_has_call),
                Expr::Map(entries, _) => entries.iter().any(|(k, v)| expr_has_call(k) || expr_has_call(v)),
                _ => false,
            }
        }
        stmts.iter().any(|s| match s {
            Stmt::Let { init, .. } => expr_has_call(init),
            Stmt::Assign { target, value, .. } => expr_has_call(target) || expr_has_call(value),
            Stmt::Expr(e, _) | Stmt::Fail(e, _) | Stmt::Defer(e, _) => expr_has_call(e),
            Stmt::Return(Some(e), _) => expr_has_call(e),
            Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
            Stmt::Arena(b, _) => Self::stmts_have_any_call(b),
            Stmt::If { cond, then_body, else_body, .. } => {
                expr_has_call(cond)
                    || Self::stmts_have_any_call(then_body)
                    || else_body.as_deref().is_some_and(Self::stmts_have_any_call)
            }
            Stmt::IfLet { expr, then_body, else_body, .. } => {
                expr_has_call(expr)
                    || Self::stmts_have_any_call(then_body)
                    || else_body.as_deref().is_some_and(Self::stmts_have_any_call)
            }
            Stmt::ForWhile { cond, body, .. } => expr_has_call(cond) || Self::stmts_have_any_call(body),
            Stmt::ForIn { iter, body, .. } => expr_has_call(iter) || Self::stmts_have_any_call(body),
        })
    }

    pub(super) fn can_borrow_for_in_arr(iter: &Expr, body: &[Stmt]) -> bool {
        let (arr_n, is_indexed) = match iter {
            Expr::Ident(n, _) => (n.as_str(), false),
            Expr::Index { object, .. } => {
                if let Expr::Ident(n, _) = object.as_ref() {
                    (n.as_str(), true)
                } else {
                    return false;
                }
            }
            _ => return false,
        };

        fn root_ident(mut e: &Expr) -> Option<&str> {
            loop {
                match e {
                    Expr::Ident(n, _) => return Some(n.as_str()),
                    Expr::Index { object, .. } | Expr::Field { object, .. } => e = object.as_ref(),
                    _ => return None,
                }
            }
        }

        fn expr_safe(e: &Expr, arr_n: &str, is_indexed: bool) -> bool {
            match e {
                Expr::Ident(n, _) => n != arr_n,
                Expr::Field { object, .. } => {
                    if !is_indexed && matches!(object.as_ref(), Expr::Ident(n, _) if n == arr_n) {
                        return true;
                    }
                    expr_safe(object, arr_n, is_indexed)
                }
                Expr::Index { object, index, .. } => {
                    let obj_ok = if !is_indexed && matches!(object.as_ref(), Expr::Ident(n, _) if n == arr_n) {
                        true
                    } else {
                        expr_safe(object, arr_n, is_indexed)
                    };
                    obj_ok && expr_safe(index, arr_n, is_indexed)
                }
                Expr::Call { callee, args, .. } => {
                    if let Expr::Field { object, field, .. } = callee.as_ref() {
                        if root_ident(object.as_ref()) == Some(arr_n)
                            && (is_indexed
                                || matches!(
                                    field.as_str(),
                                    "append" | "pop" | "clear" | "remove" | "insert" | "push"
                                        | "resize" | "sort" | "reverse" | "extend" | "set" | "swap"
                                ))
                        {
                            return false;
                        }
                        if !expr_safe(object, arr_n, is_indexed) {
                            return false;
                        }
                    } else if !expr_safe(callee, arr_n, is_indexed) {
                        return false;
                    }
                    args.iter().all(|a| expr_safe(&a.value, arr_n, is_indexed))
                }
                Expr::Binary { lhs, rhs, .. } => {
                    expr_safe(lhs, arr_n, is_indexed) && expr_safe(rhs, arr_n, is_indexed)
                }
                Expr::Unary { expr: inner, .. } => expr_safe(inner, arr_n, is_indexed),
                Expr::InterpStr(segs, _) => segs.iter().all(|sg| match sg {
                    InterpSegment::Expr { expr: ie, .. } => expr_safe(ie, arr_n, is_indexed),
                    _ => true,
                }),
                Expr::Or { lhs, rhs, .. } => {
                    if !expr_safe(lhs, arr_n, is_indexed) {
                        return false;
                    }
                    match rhs {
                        OrRhs::Value(d) | OrRhs::Retry(d) => expr_safe(d, arr_n, is_indexed),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            stmts_safe(b, arr_n, is_indexed)
                        }
                        OrRhs::Return(Some(re)) | OrRhs::Fail(re) => expr_safe(re, arr_n, is_indexed),
                        OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => true,
                    }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    expr_safe(cond, arr_n, is_indexed)
                        && stmts_safe(then_body, arr_n, is_indexed)
                        && stmts_safe(else_body, arr_n, is_indexed)
                }
                Expr::Array(items, _) | Expr::Set(items, _) => {
                    items.iter().all(|it| expr_safe(it, arr_n, is_indexed))
                }
                Expr::Map(entries, _) => entries
                    .iter()
                    .all(|(k, v)| expr_safe(k, arr_n, is_indexed) && expr_safe(v, arr_n, is_indexed)),
                Expr::Int(..) | Expr::Float(..) | Expr::Bool(..) | Expr::Str(..) | Expr::Null(..) => true,
                _ => false,
            }
        }

        fn stmts_safe(stmts: &[Stmt], arr_n: &str, is_indexed: bool) -> bool {
            for s in stmts {
                let ok = match s {
                    Stmt::Let { name, init, .. } => {
                        name != arr_n && expr_safe(init, arr_n, is_indexed)
                    }
                    Stmt::Assign { target, value, .. } => {
                        root_ident(target) != Some(arr_n)
                            && expr_safe(target, arr_n, is_indexed)
                            && expr_safe(value, arr_n, is_indexed)
                    }
                    Stmt::Expr(e, _) | Stmt::Fail(e, _) | Stmt::Defer(e, _) => {
                        expr_safe(e, arr_n, is_indexed)
                    }
                    Stmt::Return(Some(e), _) => expr_safe(e, arr_n, is_indexed),
                    Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => true,
                    Stmt::Arena(b, _) => stmts_safe(b, arr_n, is_indexed),
                    Stmt::If { cond, then_body, else_body, .. } => {
                        expr_safe(cond, arr_n, is_indexed)
                            && stmts_safe(then_body, arr_n, is_indexed)
                            && else_body.as_deref().is_none_or(|eb| stmts_safe(eb, arr_n, is_indexed))
                    }
                    Stmt::IfLet { expr, then_body, else_body, .. } => {
                        expr_safe(expr, arr_n, is_indexed)
                            && stmts_safe(then_body, arr_n, is_indexed)
                            && else_body.as_deref().is_none_or(|eb| stmts_safe(eb, arr_n, is_indexed))
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        expr_safe(cond, arr_n, is_indexed) && stmts_safe(body, arr_n, is_indexed)
                    }
                    Stmt::ForIn { iter: sub_iter, body, .. } => {
                        let iter_ok = if matches!(sub_iter, Expr::Index { object, .. } if matches!(object.as_ref(), Expr::Ident(n, _) if n == arr_n)) {
                            true
                        } else {
                            expr_safe(sub_iter, arr_n, is_indexed)
                        };
                        iter_ok && stmts_safe(body, arr_n, is_indexed)
                    }
                };
                if !ok {
                    return false;
                }
            }
            true
        }

        stmts_safe(body, arr_n, is_indexed)
    }
}
