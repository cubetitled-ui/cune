//! Array analysis methods for LlvmCodegen.

use super::*;

impl LlvmCodegen {
    pub(in crate::llvm_codegen) fn collect_direct_indexed_arrs(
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
                            if matches!(slot.ty, LTy::Array(_) | LTy::Bytes) {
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
    pub(in crate::llvm_codegen) fn while_limit_ok(&self, e: &Expr, body: &[Stmt]) -> bool {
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
    pub(in crate::llvm_codegen) fn collect_read_indexed_arrs(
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
                            if matches!(slot.ty, LTy::Array(_) | LTy::Bytes) {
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
                Expr::Array(elems, _) | Expr::Set(elems, _) => {
                    for x in elems { scan_expr(cg, x, idx_var, out, offsets); }
                }
                Expr::New { args, .. } => {
                    for a in args { scan_expr(cg, &a.value, idx_var, out, offsets); }
                }
                Expr::Slice { object, start, end, .. } => {
                    scan_expr(cg, object, idx_var, out, offsets);
                    if let Some(x) = start { scan_expr(cg, x, idx_var, out, offsets); }
                    if let Some(x) = end { scan_expr(cg, x, idx_var, out, offsets); }
                }
                Expr::Range { start, end, .. } => {
                    scan_expr(cg, start, idx_var, out, offsets);
                    scan_expr(cg, end, idx_var, out, offsets);
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    scan_expr(cg, first, idx_var, out, offsets);
                    for (_, x) in ops { scan_expr(cg, x, idx_var, out, offsets); }
                }
                Expr::InterpStr(segs, _) => {
                    for sg in segs {
                        if let InterpSegment::Expr { expr, .. } = sg {
                            scan_expr(cg, expr, idx_var, out, offsets);
                        }
                    }
                }
                Expr::Or { lhs, rhs, .. } => {
                    scan_expr(cg, lhs, idx_var, out, offsets);
                    match rhs {
                        OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => {
                            scan_expr(cg, v, idx_var, out, offsets);
                        }
                        OrRhs::Return(Some(v)) => scan_expr(cg, v, idx_var, out, offsets),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            walk(cg, b, idx_var, out, offsets);
                        }
                        OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => {}
                    }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    scan_expr(cg, cond, idx_var, out, offsets);
                    walk(cg, then_body, idx_var, out, offsets);
                    walk(cg, else_body, idx_var, out, offsets);
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    scan_expr(cg, scrutinee, idx_var, out, offsets);
                    for a in arms { scan_expr(cg, &a.body, idx_var, out, offsets); }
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
                    Stmt::IfLet { expr, then_body, else_body, .. } => {
                        scan_expr(cg, expr, idx_var, out, offsets);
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

    pub(in crate::llvm_codegen) fn pos_offset_proven(&self, an: &str, iv: &str, k: i64) -> bool {
        self.in_bounds_pos_offset
            .get(iv)
            .and_then(|m| m.get(an))
            .is_some_and(|&max_off| k >= 0 && k <= max_off)
            && self.in_bounds_vars
                .get(iv)
                .is_some_and(|s| s.contains(an))
    }

    /// Find `self.<field>` array fields accessed in a loop body that can be
    /// safely cached for the loop's duration: the body must not reassign the
    /// field, resize the array, or call arbitrary functions/methods that could.
    pub(in crate::llvm_codegen) fn collect_hoistable_self_field_arrays(
        &self,
        body: &[Stmt],
    ) -> Vec<(String, usize, LTy)> {
        let Some(self_slot) = self.lookup_slot("self") else { return Vec::new(); };
        let LTy::Class(cn) = self_slot.ty.clone() else { return Vec::new(); };
        let Some(fields) = self.class_field_idx.get(&cn) else { return Vec::new(); };
        let mut array_fields: HashMap<String, (usize, LTy)> = HashMap::new();
        for (name, (idx, ty)) in fields.iter() {
            if matches!(ty, LTy::Array(_) | LTy::Bytes) {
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

    pub(in crate::llvm_codegen) fn is_arr_mut_method(field: &str) -> bool {
        matches!(
            field,
            "append" | "push" | "pop" | "clear" | "remove" | "insert" | "resize" | "extend"
                | "sort" | "reverse"
        )
    }

    pub(in crate::llvm_codegen) fn is_known_non_mutating_call(callee: &Expr) -> bool {
        match callee {
            Expr::Ident(n, _) => matches!(
                n.as_str(),
                "len" | "print" | "println" | "eprint" | "eprintln" | "assert" | "abs" | "min"
                    | "max" | "int" | "float" | "bool" | "str" | "parseInt" | "parseFloat"
            ),
            Expr::Field { field, .. } => matches!(
                field.as_str(),
                "len" | "isEmpty" | "get" | "has" | "contains" | "startsWith" | "endsWith"
                    | "find" | "findFrom" | "indexOf" | "count" | "trim" | "trimStart"
                    | "trimEnd" | "strip" | "upper" | "lower" | "toUpper" | "toLower" | "slice"
                    | "substring" | "byteAt" | "charAt" | "sqrt" | "sin" | "cos" | "tan"
                    | "asin" | "acos" | "atan" | "atan2" | "hypot" | "pow" | "log" | "exp"
                    | "log2" | "log10" | "min" | "max" | "clamp" | "abs" | "floor" | "ceil"
                    | "round" | "trunc" | "split" | "splitOnce" | "replace" | "chars" | "lines"
                    | "join" | "keys" | "values" | "padLeft" | "padRight" | "repeat"
                    | "parseInt" | "parseFloat" | "write" | "writeln" | "ewrite"
            ),
            _ => false,
        }
    }

    /// Returns true if `stmts` invokes any array-length-mutating method on ANY receiver
    /// (including potential aliases), passes a `var` argument, or performs an arbitrary
    /// call that isn't a known non-mutating builtin.
    pub(in crate::llvm_codegen) fn stmts_has_len_mut_or_call(stmts: &[Stmt]) -> bool {
        fn in_expr(e: &Expr) -> bool {
            match e {
                Expr::Call { callee, args, .. } => {
                    if args.iter().any(|a| a.is_var) {
                        return true;
                    }
                    let call_ok = match callee.as_ref() {
                        Expr::Field { field, .. } if LlvmCodegen::is_arr_mut_method(field) => false,
                        c => LlvmCodegen::is_known_non_mutating_call(c),
                    };
                    if !call_ok {
                        return true;
                    }
                    in_expr(callee) || args.iter().any(|a| in_expr(&a.value))
                }
                Expr::Binary { lhs, rhs, .. } => in_expr(lhs) || in_expr(rhs),
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => in_expr(expr),
                Expr::Field { object, .. } => in_expr(object),
                Expr::Index { object, index, .. } => in_expr(object) || in_expr(index),
                Expr::Slice { object, start, end, .. } => {
                    in_expr(object)
                        || start.as_ref().is_some_and(|x| in_expr(x))
                        || end.as_ref().is_some_and(|x| in_expr(x))
                }
                Expr::Range { start, end, .. } => in_expr(start) || in_expr(end),
                Expr::InterpStr(segs, _) => segs.iter().any(|sg| match sg {
                    InterpSegment::Expr { expr, .. } => in_expr(expr),
                    _ => false,
                }),
                Expr::Array(xs, _) | Expr::Set(xs, _) => xs.iter().any(in_expr),
                Expr::Map(entries, _) => entries.iter().any(|(k, v)| in_expr(k) || in_expr(v)),
                Expr::New { args, .. } => args.iter().any(|a| a.is_var || in_expr(&a.value)),
                Expr::ChainedCmp { first, ops, .. } => {
                    in_expr(first) || ops.iter().any(|(_, x)| in_expr(x))
                }
                Expr::Or { lhs, rhs, .. } => {
                    in_expr(lhs)
                        || match rhs {
                            OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => in_expr(v),
                            OrRhs::Return(Some(v)) => in_expr(v),
                            OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                                LlvmCodegen::stmts_has_len_mut_or_call(b)
                            }
                            OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => false,
                        }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    in_expr(cond)
                        || LlvmCodegen::stmts_has_len_mut_or_call(then_body)
                        || LlvmCodegen::stmts_has_len_mut_or_call(else_body)
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    in_expr(scrutinee) || arms.iter().any(|a| in_expr(&a.body))
                }
                Expr::Lambda { .. } => true,
                _ => false,
            }
        }
        stmts.iter().any(|s| match s {
            Stmt::Let { init, .. }
            | Stmt::Expr(init, _)
            | Stmt::Return(Some(init), _)
            | Stmt::Fail(init, _)
            | Stmt::Defer(init, _) => in_expr(init),
            Stmt::Assign { target, value, .. } => in_expr(target) || in_expr(value),
            Stmt::If { cond, then_body, else_body, .. } => {
                in_expr(cond)
                    || Self::stmts_has_len_mut_or_call(then_body)
                    || else_body
                        .as_deref()
                        .is_some_and(Self::stmts_has_len_mut_or_call)
            }
            Stmt::IfLet { expr, then_body, else_body, .. } => {
                in_expr(expr)
                    || Self::stmts_has_len_mut_or_call(then_body)
                    || else_body
                        .as_deref()
                        .is_some_and(Self::stmts_has_len_mut_or_call)
            }
            Stmt::ForWhile { cond, body, .. } => {
                in_expr(cond) || Self::stmts_has_len_mut_or_call(body)
            }
            Stmt::ForIn { iter, body, .. } => {
                in_expr(iter) || Self::stmts_has_len_mut_or_call(body)
            }
            Stmt::Arena(b, _) => Self::stmts_has_len_mut_or_call(b),
            Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
        })
    }

    /// Find local (or parameter) array variables referenced in a loop body that
    /// can safely have their array/buffer/len/iter/rc views hoisted for the loop.
    /// Supports partial hoisting: mutated/escaped/reassigned/shadowed arrays are
    /// skipped individually, while remaining arrays stay hoistable as long as
    /// every mutation targets a known non-reassigned local array slot (returned
    /// as the second tuple element so the caller can emit `H.buf != M.buf` guards
    /// in the preheader) and no arbitrary user calls run in the loop.
    pub(in crate::llvm_codegen) fn collect_hoistable_local_arrays(
        &self,
        body: &[Stmt],
        cond: Option<&Expr>,
    ) -> (Vec<(String, LTy)>, Vec<String>) {
        let mut used: HashSet<String> = HashSet::new();
        let mut call_arg_idents: HashSet<String> = HashSet::new();
        let mut mutated_arrs: HashSet<String> = HashSet::new();
        let mut has_unsafe_call = false;
        let mut has_lambda = false;
        fn collect_escaped_arr_ids(cg: &LlvmCodegen, e: &Expr, out: &mut HashSet<String>) {
            match e {
                Expr::Ident(n, _) => {
                    if cg.lookup_slot(n).is_some_and(|sl| matches!(sl.ty, LTy::Array(_) | LTy::Bytes)) {
                        out.insert(n.clone());
                    }
                }
                Expr::Index { .. } | Expr::Slice { .. } => {}
                Expr::Field { object, .. } => collect_escaped_arr_ids(cg, object, out),
                Expr::Binary { lhs, rhs, .. } => {
                    collect_escaped_arr_ids(cg, lhs, out);
                    collect_escaped_arr_ids(cg, rhs, out);
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => {
                    collect_escaped_arr_ids(cg, expr, out);
                }
                Expr::InterpStr(segs, _) => {
                    for sg in segs {
                        if let InterpSegment::Expr { expr, .. } = sg {
                            collect_escaped_arr_ids(cg, expr, out);
                        }
                    }
                }
                Expr::Array(xs, _) | Expr::Set(xs, _) => {
                    for x in xs {
                        collect_escaped_arr_ids(cg, x, out);
                    }
                }
                Expr::Map(entries, _) => {
                    for (k, v) in entries {
                        collect_escaped_arr_ids(cg, k, out);
                        collect_escaped_arr_ids(cg, v, out);
                    }
                }
                Expr::New { args, .. } => {
                    for a in args {
                        collect_escaped_arr_ids(cg, &a.value, out);
                    }
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    collect_escaped_arr_ids(cg, first, out);
                    for (_, x) in ops {
                        collect_escaped_arr_ids(cg, x, out);
                    }
                }
                Expr::Range { start, end, .. } => {
                    collect_escaped_arr_ids(cg, start, out);
                    collect_escaped_arr_ids(cg, end, out);
                }
                _ => {}
            }
        }
        struct HoistScan<'a> {
            cg: &'a LlvmCodegen,
            loop_body: &'a [Stmt],
            used: &'a mut HashSet<String>,
            call_args: &'a mut HashSet<String>,
            mutated_arrs: &'a mut HashSet<String>,
            has_unsafe_call: &'a mut bool,
            has_lambda: &'a mut bool,
        }
        fn walk_expr(sc: &mut HoistScan, e: &Expr) {
            match e {
                Expr::Ident(n, _) => {
                    if let Some(sl) = sc.cg.lookup_slot(n) {
                        if matches!(sl.ty, LTy::Array(_) | LTy::Bytes) {
                            sc.used.insert(n.clone());
                        }
                    }
                }
                Expr::Call { callee, args, .. } => {
                    let mut handled_mut = false;
                    if let Expr::Field { object, field, .. } = callee.as_ref() {
                        let obj_ty = sc.cg.infer_lty(object);
                        let is_arr_mut = LlvmCodegen::is_arr_mut_method(field)
                            && !(matches!(field.as_str(), "remove")
                                && matches!(obj_ty, LTy::Set(_) | LTy::Map(_, _)))
                            || (field == "set" && matches!(obj_ty, LTy::Array(_)))
                            || (field == "swap" && matches!(obj_ty, LTy::Array(_)))
                            || (matches!(field.as_str(), "reserve" | "append" | "pop" | "clear") && obj_ty == LTy::Bytes);
                        if is_arr_mut {
                            handled_mut = true;
                            if let Expr::Ident(mn, _) = object.as_ref() {
                                if sc.cg.lookup_slot(mn).is_some_and(|sl| matches!(sl.ty, LTy::Array(_) | LTy::Bytes))
                                    && !LlvmCodegen::stmts_mutate_var(sc.loop_body, mn)
                                {
                                    sc.mutated_arrs.insert(mn.clone());
                                } else {
                                    *sc.has_unsafe_call = true;
                                }
                            } else {
                                *sc.has_unsafe_call = true;
                            }
                        } else if (field == "set" && matches!(obj_ty, LTy::Map(_, _)))
                            || (matches!(field.as_str(), "add" | "remove")
                                && matches!(obj_ty, LTy::Set(_) | LTy::Map(_, _)))
                        {
                            handled_mut = true;
                        }
                    }
                    if !handled_mut && !LlvmCodegen::is_known_non_mutating_call(callee) {
                        *sc.has_unsafe_call = true;
                    }
                    for a in args {
                        if a.is_var {
                            if let Expr::Ident(n, _) = &a.value {
                                if sc.cg.lookup_slot(n).is_some_and(|sl| matches!(sl.ty, LTy::Array(_) | LTy::Bytes))
                                    && !LlvmCodegen::stmts_mutate_var(sc.loop_body, n)
                                {
                                    sc.mutated_arrs.insert(n.clone());
                                } else {
                                    *sc.has_unsafe_call = true;
                                }
                            } else {
                                *sc.has_unsafe_call = true;
                            }
                        }
                        collect_escaped_arr_ids(sc.cg, &a.value, sc.call_args);
                        walk_expr(sc, &a.value);
                    }
                    walk_expr(sc, callee);
                }
                Expr::Field { object, .. } => walk_expr(sc, object),
                Expr::Index { object, index, .. } => {
                    walk_expr(sc, object);
                    walk_expr(sc, index);
                }
                Expr::Slice { object, start, end, .. } => {
                    walk_expr(sc, object);
                    if let Some(x) = start { walk_expr(sc, x); }
                    if let Some(x) = end { walk_expr(sc, x); }
                }
                Expr::Unary { expr, .. } | Expr::Try { expr, .. } => walk_expr(sc, expr),
                Expr::Binary { lhs, rhs, .. } => {
                    walk_expr(sc, lhs);
                    walk_expr(sc, rhs);
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    walk_expr(sc, first);
                    for (_, x) in ops { walk_expr(sc, x); }
                }
                Expr::Or { lhs, rhs, .. } => {
                    walk_expr(sc, lhs);
                    match rhs {
                        OrRhs::Value(d) | OrRhs::Retry(d) => walk_expr(sc, d),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => walk_stmts(sc, b),
                        OrRhs::Return(Some(x)) | OrRhs::Fail(x) => walk_expr(sc, x),
                        _ => {}
                    }
                }
                Expr::InterpStr(segs, _) => {
                    for sg in segs {
                        if let InterpSegment::Expr { expr, .. } = sg {
                            walk_expr(sc, expr);
                        }
                    }
                }
                Expr::Array(xs, _) | Expr::Set(xs, _) => {
                    for x in xs { walk_expr(sc, x); }
                }
                Expr::Map(entries, _) => {
                    for (k, v) in entries {
                        walk_expr(sc, k);
                        walk_expr(sc, v);
                    }
                }
                Expr::New { args, .. } => {
                    for a in args { walk_expr(sc, &a.value); }
                }
                Expr::Range { start, end, .. } => {
                    walk_expr(sc, start);
                    walk_expr(sc, end);
                }
                Expr::Switch { scrutinee, arms, .. } => {
                    walk_expr(sc, scrutinee);
                    for arm in arms { walk_expr(sc, &arm.body); }
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    walk_expr(sc, cond);
                    walk_stmts(sc, then_body);
                    walk_stmts(sc, else_body);
                }
                Expr::Lambda { .. } => { *sc.has_lambda = true; }
                _ => {}
            }
        }
        fn walk_stmts(sc: &mut HoistScan, stmts: &[Stmt]) {
            for st in stmts {
                match st {
                    Stmt::Let { init, .. }
                    | Stmt::Expr(init, _)
                    | Stmt::Return(Some(init), _)
                    | Stmt::Fail(init, _)
                    | Stmt::Defer(init, _) => walk_expr(sc, init),
                    Stmt::Assign { target, value, .. } => {
                        walk_expr(sc, target);
                        walk_expr(sc, value);
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        walk_expr(sc, cond);
                        walk_stmts(sc, then_body);
                        if let Some(eb) = else_body {
                            walk_stmts(sc, eb);
                        }
                    }
                    Stmt::IfLet { expr, then_body, else_body, .. } => {
                        walk_expr(sc, expr);
                        walk_stmts(sc, then_body);
                        if let Some(eb) = else_body {
                            walk_stmts(sc, eb);
                        }
                    }
                    Stmt::ForWhile { cond, body, .. } => {
                        walk_expr(sc, cond);
                        walk_stmts(sc, body);
                    }
                    Stmt::ForIn { iter, body, .. } => {
                        walk_expr(sc, iter);
                        walk_stmts(sc, body);
                    }
                    Stmt::Arena(body, _) => walk_stmts(sc, body),
                    _ => {}
                }
            }
        }
        {
            let mut sc = HoistScan {
                cg: self,
                loop_body: body,
                used: &mut used,
                call_args: &mut call_arg_idents,
                mutated_arrs: &mut mutated_arrs,
                has_unsafe_call: &mut has_unsafe_call,
                has_lambda: &mut has_lambda,
            };
            if let Some(c) = cond {
                walk_expr(&mut sc, c);
            }
            walk_stmts(&mut sc, body);
        }
        if has_lambda || has_unsafe_call || used.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut out = Vec::new();
        for name in used {
            if call_arg_idents.contains(&name)
                || mutated_arrs.contains(&name)
                || Self::stmts_mutate_arr_len_or_reassign(body, &name)
                || Self::stmts_mutate_var(body, &name)
                || Self::stmts_declares_name(body, &name)
            {
                continue;
            }
            if let Some(sl) = self.lookup_slot(&name) {
                if let LTy::Array(et) = &sl.ty {
                    out.push((name, (**et).clone()));
                } else if sl.ty == LTy::Bytes {
                    out.push((name, LTy::Int));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        if out.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut mut_list: Vec<String> = mutated_arrs.into_iter().collect();
        mut_list.sort();
        (out, mut_list)
    }

    pub(in crate::llvm_codegen) fn collect_any_written_arrs(stmts: &[Stmt], out: &mut HashSet<String>) {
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

    pub(in crate::llvm_codegen) fn collect_flat_written_arrs(&self, stmts: &[Stmt], idx_var: &str) -> Vec<String> {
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
                                    } else if slot.ty == LTy::Bytes {
                                        set.insert(an.clone());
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

    /// Requires `idx_name += step` strictly as the last top-level statement of `stmts`
    /// and no earlier mutation of `idx_name`, matching `stmts_idx_dec_step_expr`.
    pub(in crate::llvm_codegen) fn stmts_idx_step_expr(stmts: &[Stmt], idx_name: &str) -> Option<Expr> {
        let (last, rest) = stmts.split_last()?;
        let Stmt::Assign { target: Expr::Ident(n, _), op, value, .. } = last else {
            return None;
        };
        if n != idx_name || !matches!(op, AssignOp::PlusEq) {
            return None;
        }
        if !(matches!(value, Expr::Int(v, _) if *v > 0) || matches!(value, Expr::Ident(_, _))) {
            return None;
        }
        if Self::stmts_mutate_var(rest, idx_name) {
            return None;
        }
        if let Expr::Ident(sn, _) = value {
            if Self::stmts_mutate_var(stmts, sn) {
                return None;
            }
        }
        Some(value.clone())
    }

    /// Requires `idx_name -= step` strictly as the last statement of `stmts` and
    /// no earlier mutation of `idx_name`, ensuring `idx_name` stays in `[lo, init]`
    /// at every access inside the loop body.
    pub(in crate::llvm_codegen) fn stmts_idx_dec_step_expr(stmts: &[Stmt], idx_name: &str) -> Option<Expr> {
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

    pub(in crate::llvm_codegen) fn collect_sub_var_indexed_arrs(stmts: &[Stmt], idx_name: &str) -> Vec<(String, String)> {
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

    pub(in crate::llvm_codegen) fn stmts_mutate_arr_len_or_reassign(stmts: &[Stmt], arr_name: &str) -> bool {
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

    pub(in crate::llvm_codegen) fn expr_passes_arr_to_user_call(e: &Expr, arr_name: &str) -> bool {
        match e {
            Expr::Call { callee, args, .. } => {
                let is_readonly_builtin = matches!(
                    callee.as_ref(),
                    Expr::Ident(n, _)
                        if matches!(
                            n.as_str(),
                            "len" | "print" | "println" | "eprint" | "eprintln" | "assert"
                        )
                );
                if !is_readonly_builtin
                    && args
                        .iter()
                        .any(|a| matches!(&a.value, Expr::Ident(n, _) if n == arr_name))
                {
                    return true;
                }
                Self::expr_passes_arr_to_user_call(callee, arr_name)
                    || args
                        .iter()
                        .any(|a| Self::expr_passes_arr_to_user_call(&a.value, arr_name))
            }
            Expr::Binary { lhs, rhs, .. } => {
                Self::expr_passes_arr_to_user_call(lhs, arr_name)
                    || Self::expr_passes_arr_to_user_call(rhs, arr_name)
            }
            Expr::Unary { expr, .. } | Expr::Try { expr, .. } => {
                Self::expr_passes_arr_to_user_call(expr, arr_name)
            }
            Expr::Field { object, .. } => Self::expr_passes_arr_to_user_call(object, arr_name),
            Expr::Index { object, index, .. } => {
                Self::expr_passes_arr_to_user_call(object, arr_name)
                    || Self::expr_passes_arr_to_user_call(index, arr_name)
            }
            Expr::Or { lhs, rhs, .. } => {
                Self::expr_passes_arr_to_user_call(lhs, arr_name)
                    || match rhs {
                        OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => {
                            Self::expr_passes_arr_to_user_call(v, arr_name)
                        }
                        OrRhs::Return(Some(v)) => Self::expr_passes_arr_to_user_call(v, arr_name),
                        OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                            b.iter().any(|s| Self::stmts_invalidate_bounds(std::slice::from_ref(s), arr_name, ""))
                        }
                        _ => false,
                    }
            }
            Expr::If { cond, then_body, else_body, .. } => {
                Self::expr_passes_arr_to_user_call(cond, arr_name)
                    || Self::stmts_invalidate_bounds(then_body, arr_name, "")
                    || Self::stmts_invalidate_bounds(else_body, arr_name, "")
            }
            Expr::Switch { scrutinee, arms, .. } => {
                Self::expr_passes_arr_to_user_call(scrutinee, arr_name)
                    || arms
                        .iter()
                        .any(|a| Self::expr_passes_arr_to_user_call(&a.body, arr_name))
            }
            Expr::New { args, .. } => args
                .iter()
                .any(|a| matches!(&a.value, Expr::Ident(n, _) if n == arr_name)
                    || Self::expr_passes_arr_to_user_call(&a.value, arr_name)),
            _ => false,
        }
    }

    pub(in crate::llvm_codegen) fn stmts_invalidate_bounds(stmts: &[Stmt], arr_name: &str, idx_name: &str) -> bool {
        if Self::stmts_mutate_arr_len_or_reassign(stmts, arr_name)
            || (!idx_name.is_empty() && Self::stmts_mutate_arr_len_or_reassign(stmts, idx_name))
        {
            return true;
        }
        for s in stmts {
            let hit = match s {
                Stmt::Let { name, init, .. } => {
                    name == arr_name
                        || (!idx_name.is_empty() && name == idx_name)
                        || matches!(init, Expr::Ident(n, _) if n == arr_name)
                        || Self::expr_passes_arr_to_user_call(init, arr_name)
                        || Self::expr_mutates_arr(init, arr_name)
                        || (!idx_name.is_empty() && Self::expr_mutates_arr(init, idx_name))
                }
                Stmt::Assign { target, value, .. } => {
                    matches!(value, Expr::Ident(n, _) if n == arr_name)
                        || Self::expr_passes_arr_to_user_call(target, arr_name)
                        || Self::expr_passes_arr_to_user_call(value, arr_name)
                        || Self::expr_mutates_arr(target, arr_name)
                        || (!idx_name.is_empty() && Self::expr_mutates_arr(target, idx_name))
                        || Self::expr_mutates_arr(value, arr_name)
                        || (!idx_name.is_empty() && Self::expr_mutates_arr(value, idx_name))
                }
                Stmt::Return(Some(e), _)
                | Stmt::Fail(e, _)
                | Stmt::Defer(e, _)
                | Stmt::Expr(e, _) => {
                    Self::expr_passes_arr_to_user_call(e, arr_name)
                        || Self::expr_mutates_arr(e, arr_name)
                        || (!idx_name.is_empty() && Self::expr_mutates_arr(e, idx_name))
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
                Stmt::IfLet { name, expr, then_body, else_body, .. } => {
                    name == arr_name
                        || name == idx_name
                        || Self::expr_mutates_arr(expr, arr_name)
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
                Stmt::ForIn { var_name, key_var, iter, body, .. } => {
                    var_name == arr_name
                        || var_name == idx_name
                        || key_var.as_deref() == Some(arr_name)
                        || key_var.as_deref() == Some(idx_name)
                        || Self::expr_mutates_arr(iter, arr_name)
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

    pub(in crate::llvm_codegen) fn expr_mutates_arr(e: &Expr, arr_name: &str) -> bool {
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

    pub(in crate::llvm_codegen) fn is_fresh_arr_expr(e: &Expr) -> bool {
        match e {
            Expr::Array(_, _) | Expr::Slice { .. } => true,
            Expr::Call { callee, .. } => {
                if let Expr::Field { object, field, .. } = callee.as_ref() {
                    if matches!(object.as_ref(), Expr::Ident(m, _) if m == "Bytes")
                        && matches!(field.as_str(), "new" | "withCap")
                    {
                        return true;
                    }
                    matches!(
                        field.as_str(),
                        "filter" | "map" | "parMap" | "sorted" | "reversed" | "split" | "chars"
                            | "lines" | "keys" | "values" | "toBytes" | "slice"
                    )
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    pub(in crate::llvm_codegen) fn find_first_return_in_expr(e: &Expr) -> Option<&Expr> {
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

    pub(in crate::llvm_codegen) fn find_first_return_expr(stmts: &[Stmt]) -> Option<&Expr> {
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

    pub(in crate::llvm_codegen) fn infer_lambda_ret_lty(&self, arr_expr: &Expr, lam: &Expr) -> LTy {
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

    pub(in crate::llvm_codegen) fn camel_to_snake(s: &str) -> String {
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

    pub(in crate::llvm_codegen) fn expr_label(&self, e: &Expr) -> String {
        match e {
            Expr::Ident(n, _) => n.clone(),
            Expr::Field { object, field, .. } => format!("{}.{field}", self.expr_label(object)),
            _ => "expr".into(),
        }
    }

    pub(in crate::llvm_codegen) fn stmts_have_any_call(stmts: &[Stmt]) -> bool {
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

    pub(in crate::llvm_codegen) fn can_borrow_for_in_arr(iter: &Expr, body: &[Stmt]) -> bool {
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

    pub(in crate::llvm_codegen) fn match_lt_bound(e: &Expr, bound_var: &str) -> Option<String> {
        match e {
            Expr::Binary { op: BinOp::Lt, lhs, rhs, .. } => {
                if let (Expr::Ident(x, _), Expr::Ident(b, _)) = (lhs.as_ref(), rhs.as_ref()) {
                    if b == bound_var && x != bound_var {
                        return Some(x.clone());
                    }
                }
                None
            }
            Expr::Binary { op: BinOp::Gt, lhs, rhs, .. } => {
                if let (Expr::Ident(b, _), Expr::Ident(x, _)) = (lhs.as_ref(), rhs.as_ref()) {
                    if b == bound_var && x != bound_var {
                        return Some(x.clone());
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub(in crate::llvm_codegen) fn match_ge_bound(e: &Expr, bound_var: &str) -> Option<String> {
        match e {
            Expr::Binary { op: BinOp::GtEq, lhs, rhs, .. } => {
                if let (Expr::Ident(x, _), Expr::Ident(b, _)) = (lhs.as_ref(), rhs.as_ref()) {
                    if b == bound_var && x != bound_var {
                        return Some(x.clone());
                    }
                }
                None
            }
            Expr::Binary { op: BinOp::LtEq, lhs, rhs, .. } => {
                if let (Expr::Ident(b, _), Expr::Ident(x, _)) = (lhs.as_ref(), rhs.as_ref()) {
                    if b == bound_var && x != bound_var {
                        return Some(x.clone());
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub(in crate::llvm_codegen) fn match_nonneg_affine(e: &Expr, base_set: &HashSet<String>) -> Option<(i128, i128)> {
        match e {
            Expr::Ident(v, _) if base_set.contains(v) => Some((1, 0)),
            Expr::Binary { op: BinOp::Add, lhs, rhs, .. } => {
                let (expr, k) = match (lhs.as_ref(), rhs.as_ref()) {
                    (x, Expr::Int(k, _)) if *k >= 0 => (x, *k as i128),
                    (Expr::Int(k, _), x) if *k >= 0 => (x, *k as i128),
                    _ => return None,
                };
                let (m, c) = Self::match_nonneg_affine(expr, base_set)?;
                Some((m, c.checked_add(k)?))
            }
            Expr::Binary { op: BinOp::Mul, lhs, rhs, .. } => {
                let (expr, k) = match (lhs.as_ref(), rhs.as_ref()) {
                    (x, Expr::Int(k, _)) if *k >= 1 => (x, *k as i128),
                    (Expr::Int(k, _), x) if *k >= 1 => (x, *k as i128),
                    _ => return None,
                };
                let (m, c) = Self::match_nonneg_affine(expr, base_set)?;
                Some((m.checked_mul(k)?, c.checked_mul(k)?))
            }
            _ => None,
        }
    }

    /// Detect a sound bounded-cursor `for true` / `for cursor < bound` loop over
    /// one or more flat arrays where every cursor/derived variable is inductively
    /// proven to satisfy `0 <= v < bound` (with `0 <= bound <= arr.len` and
    /// `bound <= max_bound` checked once in the preheader).
    pub(in crate::llvm_codegen) fn detect_bounded_cursor_loop(
        &self,
        cond: &Expr,
        body: &[Stmt],
    ) -> Option<BoundedCursorLoopInfo> {
        let is_true = matches!(cond, Expr::Bool(true, _));
        let cond_pair = match cond {
            Expr::Binary { op: BinOp::Lt, lhs, rhs, .. } => {
                if let (Expr::Ident(c, _), Expr::Ident(b, _)) = (lhs.as_ref(), rhs.as_ref()) {
                    if c != b {
                        Some((c.clone(), b.clone()))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        if !is_true && cond_pair.is_none() {
            return None;
        }
        if body.is_empty() || Self::stmts_has_len_mut_or_call(body) {
            return None;
        }

        fn expr_has_lambda(e: &Expr) -> bool {
            match e {
                Expr::Lambda { .. } => true,
                Expr::Binary { lhs, rhs, .. } => expr_has_lambda(lhs) || expr_has_lambda(rhs),
                Expr::ChainedCmp { first, ops, .. } => {
                    expr_has_lambda(first) || ops.iter().any(|(_, x)| expr_has_lambda(x))
                }
                Expr::Unary { expr: i, .. }
                | Expr::Field { object: i, .. }
                | Expr::Try { expr: i, .. } => expr_has_lambda(i),
                Expr::Index { object, index, .. } => {
                    expr_has_lambda(object) || expr_has_lambda(index)
                }
                Expr::Slice { object, start, end, .. } => {
                    expr_has_lambda(object)
                        || start.as_deref().is_some_and(expr_has_lambda)
                        || end.as_deref().is_some_and(expr_has_lambda)
                }
                Expr::Array(es, _) | Expr::Set(es, _) => es.iter().any(expr_has_lambda),
                Expr::Map(ps, _) => ps.iter().any(|(k, v)| expr_has_lambda(k) || expr_has_lambda(v)),
                Expr::New { args, .. } => args.iter().any(|a| expr_has_lambda(&a.value)),
                Expr::Call { callee, args, .. } => {
                    expr_has_lambda(callee) || args.iter().any(|a| expr_has_lambda(&a.value))
                }
                Expr::Range { start, end, .. } => expr_has_lambda(start) || expr_has_lambda(end),
                Expr::Switch { scrutinee, arms, .. } => {
                    expr_has_lambda(scrutinee) || arms.iter().any(|a| expr_has_lambda(&a.body))
                }
                Expr::If { cond, then_body, else_body, .. } => {
                    expr_has_lambda(cond)
                        || stmts_has_disallowed(then_body)
                        || stmts_has_disallowed(else_body)
                }
                Expr::Or { lhs, rhs, .. } => {
                    expr_has_lambda(lhs)
                        || match rhs {
                            OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => {
                                expr_has_lambda(v)
                            }
                            OrRhs::Return(Some(v)) => expr_has_lambda(v),
                            OrRhs::Block(b) | OrRhs::ErrBlock { body: b, .. } => {
                                stmts_has_disallowed(b)
                            }
                            OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => false,
                        }
                }
                Expr::InterpStr(segs, _) => segs.iter().any(|sg| match sg {
                    InterpSegment::Text(_) => false,
                    InterpSegment::Expr { expr, .. } => expr_has_lambda(expr),
                }),
                _ => false,
            }
        }
        fn stmts_has_disallowed(stmts: &[Stmt]) -> bool {
            stmts.iter().any(|s| match s {
                Stmt::ForWhile { .. }
                | Stmt::ForIn { .. }
                | Stmt::Arena(..)
                | Stmt::IfLet { .. } => true,
                Stmt::Let { init, .. }
                | Stmt::Expr(init, _)
                | Stmt::Return(Some(init), _)
                | Stmt::Fail(init, _)
                | Stmt::Defer(init, _) => expr_has_lambda(init),
                Stmt::Assign { target, value, .. } => {
                    expr_has_lambda(target) || expr_has_lambda(value)
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    expr_has_lambda(cond)
                        || stmts_has_disallowed(then_body)
                        || else_body.as_deref().is_some_and(stmts_has_disallowed)
                }
                Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => false,
            })
        }
        if stmts_has_disallowed(body) {
            return None;
        }

        // Collect all arrays indexed inside `body`.
        fn scan_idx_arrs(e: &Expr, out: &mut HashSet<String>) {
            match e {
                Expr::Index { object, index, .. } => {
                    if let Expr::Ident(an, _) = object.as_ref() {
                        out.insert(an.clone());
                    }
                    scan_idx_arrs(object, out);
                    scan_idx_arrs(index, out);
                }
                Expr::Binary { lhs, rhs, .. } => {
                    scan_idx_arrs(lhs, out);
                    scan_idx_arrs(rhs, out);
                }
                Expr::ChainedCmp { first, ops, .. } => {
                    scan_idx_arrs(first, out);
                    for (_, x) in ops {
                        scan_idx_arrs(x, out);
                    }
                }
                Expr::Unary { expr: i, .. }
                | Expr::Field { object: i, .. }
                | Expr::Try { expr: i, .. } => scan_idx_arrs(i, out),
                Expr::Call { callee, args, .. } => {
                    scan_idx_arrs(callee, out);
                    for a in args {
                        scan_idx_arrs(&a.value, out);
                    }
                }
                Expr::Array(es, _) | Expr::Set(es, _) => {
                    for x in es {
                        scan_idx_arrs(x, out);
                    }
                }
                Expr::Map(ps, _) => {
                    for (k, v) in ps {
                        scan_idx_arrs(k, out);
                        scan_idx_arrs(v, out);
                    }
                }
                Expr::New { args, .. } => {
                    for a in args {
                        scan_idx_arrs(&a.value, out);
                    }
                }
                Expr::Slice { object, start, end, .. } => {
                    scan_idx_arrs(object, out);
                    if let Some(s) = start { scan_idx_arrs(s, out); }
                    if let Some(e) = end { scan_idx_arrs(e, out); }
                }
                _ => {}
            }
        }
        let mut arr_set: HashSet<String> = HashSet::new();
        fn walk_arrs(stmts: &[Stmt], out: &mut HashSet<String>) {
            for s in stmts {
                match s {
                    Stmt::Let { init, .. }
                    | Stmt::Expr(init, _)
                    | Stmt::Return(Some(init), _)
                    | Stmt::Fail(init, _)
                    | Stmt::Defer(init, _) => scan_idx_arrs(init, out),
                    Stmt::Assign { target, value, .. } => {
                        scan_idx_arrs(target, out);
                        scan_idx_arrs(value, out);
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        scan_idx_arrs(cond, out);
                        walk_arrs(then_body, out);
                        if let Some(eb) = else_body {
                            walk_arrs(eb, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        walk_arrs(body, &mut arr_set);
        if arr_set.is_empty() {
            return None;
        }
        let mut arrs: Vec<String> = arr_set.into_iter().collect();
        arrs.sort();
        for an in &arrs {
            let ok = self.lookup_slot(an).is_some_and(|sl| {
                matches!(
                    &sl.ty,
                    LTy::Array(el)
                        if matches!(el.as_ref(), LTy::Int | LTy::Float | LTy::Bool | LTy::Enum(_))
                ) || sl.ty == LTy::Bytes
            });
            if !ok
                || Self::stmts_mutate_arr_len_or_reassign(body, an)
                || Self::stmts_declares_name(body, an)
                || Self::stmts_mutate_var(body, an)
            {
                return None;
            }
        }

        fn check_branch_stmts(
            stmts: &[Stmt],
            full_body: &[Stmt],
            bound_var: &str,
            arrs: &[String],
            proven_lt: &HashSet<String>,
            nonneg: &HashSet<String>,
            declared_here: &HashSet<String>,
            extra_lt: Option<&str>,
        ) -> bool {
            for s in stmts {
                match s {
                    Stmt::Let { name, .. } => {
                        if name == bound_var
                            || arrs.contains(name)
                            || proven_lt.contains(name)
                            || nonneg.contains(name)
                        {
                            return false;
                        }
                    }
                    Stmt::Assign { target, op, value, .. } => match target {
                        Expr::Ident(t, _) => {
                            if t == bound_var || arrs.contains(t) {
                                return false;
                            }
                            if proven_lt.contains(t) {
                                let ok_src = matches!(op, AssignOp::Assign)
                                    && matches!(
                                        value,
                                        Expr::Ident(src, _)
                                            if proven_lt.contains(src)
                                                || extra_lt == Some(src.as_str())
                                    );
                                if !ok_src {
                                    return false;
                                }
                            } else if nonneg.contains(t) {
                                return false;
                            }
                        }
                        Expr::Index { object, index, .. } => {
                            if let Expr::Ident(an, _) = object.as_ref() {
                                if arrs.contains(an) {
                                    let ok_idx = matches!(
                                        index.as_ref(),
                                        Expr::Ident(iv, _)
                                            if proven_lt.contains(iv)
                                                || extra_lt == Some(iv.as_str())
                                    );
                                    if !ok_idx {
                                        return false;
                                    }
                                }
                            }
                        }
                        _ => {}
                    },
                    Stmt::If { cond, then_body, else_body, .. } => {
                        let narrowed = match cond {
                            Expr::Binary { op: BinOp::And, lhs, .. } => {
                                LlvmCodegen::match_lt_bound(lhs, bound_var)
                            }
                            c => LlvmCodegen::match_lt_bound(c, bound_var),
                        }
                        .filter(|z| {
                            nonneg.contains(z)
                                && (declared_here.contains(z)
                                    || !LlvmCodegen::stmts_mutate_var(full_body, z))
                        });
                        let then_extra = narrowed.as_deref().or(extra_lt);
                        if !check_branch_stmts(
                            then_body,
                            full_body,
                            bound_var,
                            arrs,
                            proven_lt,
                            nonneg,
                            declared_here,
                            then_extra,
                        ) {
                            return false;
                        }
                        if let Some(eb) = else_body {
                            if !check_branch_stmts(
                                eb, full_body, bound_var, arrs, proven_lt, nonneg, declared_here, extra_lt,
                            ) {
                                return false;
                            }
                        }
                    }
                    Stmt::Break(_) | Stmt::Continue(_) | Stmt::Return(_, _) | Stmt::Expr(_, _) => {}
                    Stmt::Fail(..) | Stmt::Defer(..) => {}
                    _ => return false,
                }
            }
            true
        }

        let try_pair = |cursor: &str, bound: &str| -> Option<BoundedCursorLoopInfo> {
            if cursor == bound || arrs.iter().any(|a| a == cursor || a == bound) {
                return None;
            }
            if !self.lookup_slot(cursor).is_some_and(|sl| sl.ty == LTy::Int)
                || !self.lookup_slot(bound).is_some_and(|sl| sl.ty == LTy::Int)
            {
                return None;
            }
            if Self::stmts_declares_name(body, cursor)
                || Self::stmts_declares_name(body, bound)
                || Self::stmts_mutate_var(body, bound)
            {
                return None;
            }
            let mut proven_lt: HashSet<String> = HashSet::new();
            let mut nonneg: HashSet<String> = HashSet::new();
            let mut declared_here: HashSet<String> = HashSet::new();
            proven_lt.insert(cursor.to_string());
            nonneg.insert(cursor.to_string());
            let mut max_bound: i64 = i64::MAX - 1;
            let mut has_proven_access = false;

            for s in body {
                match s {
                    Stmt::Let { name, init, .. } => {
                        if name == bound || name == cursor || arrs.contains(name) {
                            return None;
                        }
                        if !declared_here.insert(name.clone()) {
                            return None;
                        }
                        if let Expr::Ident(src, _) = init {
                            if proven_lt.contains(src) {
                                proven_lt.insert(name.clone());
                                nonneg.insert(name.clone());
                                continue;
                            }
                        }
                        if let Some((m, c)) = Self::match_nonneg_affine(init, &proven_lt) {
                            if m > i64::MAX as i128 || c >= i64::MAX as i128 {
                                return None;
                            }
                            let lim = ((i64::MAX as i128 - c) / m).max(0) as i64;
                            if lim < max_bound {
                                max_bound = lim;
                            }
                            nonneg.insert(name.clone());
                        }
                    }
                    Stmt::If { cond, then_body, else_body, .. } => {
                        if else_body.is_none()
                            && then_body.len() == 1
                            && matches!(then_body[0], Stmt::Break(_) | Stmt::Return(None, _))
                        {
                            if let Some(x) = Self::match_ge_bound(cond, bound) {
                                if nonneg.contains(&x)
                                    && (declared_here.contains(&x)
                                        || !Self::stmts_mutate_var(body, &x))
                                {
                                    proven_lt.insert(x);
                                }
                            }
                            continue;
                        }
                        let narrowed = match cond {
                            Expr::Binary { op: BinOp::And, lhs, .. } => {
                                Self::match_lt_bound(lhs, bound)
                            }
                            c => Self::match_lt_bound(c, bound),
                        }
                        .filter(|z| {
                            nonneg.contains(z)
                                && (declared_here.contains(z)
                                    || !Self::stmts_mutate_var(body, z))
                        });
                        if !check_branch_stmts(
                            then_body,
                            body,
                            bound,
                            &arrs,
                            &proven_lt,
                            &nonneg,
                            &declared_here,
                            narrowed.as_deref(),
                        ) {
                            return None;
                        }
                        if let Some(eb) = else_body {
                            if !check_branch_stmts(
                                eb, body, bound, &arrs, &proven_lt, &nonneg, &declared_here, None,
                            ) {
                                return None;
                            }
                        }
                        has_proven_access = true;
                    }
                    Stmt::Assign { target, op, value, .. } => match target {
                        Expr::Ident(t, _) => {
                            if t == bound || arrs.contains(t) {
                                return None;
                            }
                            if proven_lt.contains(t) {
                                let ok_src = matches!(op, AssignOp::Assign)
                                    && matches!(value, Expr::Ident(src, _) if proven_lt.contains(src));
                                if !ok_src {
                                    return None;
                                }
                            } else if nonneg.contains(t) {
                                return None;
                            }
                        }
                        Expr::Index { object, index, .. } => {
                            if let Expr::Ident(an, _) = object.as_ref() {
                                if arrs.contains(an) {
                                    let ok_idx = matches!(
                                        index.as_ref(),
                                        Expr::Ident(iv, _) if proven_lt.contains(iv)
                                    );
                                    if !ok_idx {
                                        return None;
                                    }
                                    has_proven_access = true;
                                }
                            }
                        }
                        _ => {}
                    },
                    Stmt::Break(_) | Stmt::Continue(_) | Stmt::Return(_, _) | Stmt::Expr(_, _) => {}
                    Stmt::Fail(..) | Stmt::Defer(..) => {}
                    _ => return None,
                }
            }
            if !has_proven_access || max_bound <= 0 {
                return None;
            }
            Some(BoundedCursorLoopInfo {
                bound_var: bound.to_string(),
                max_bound,
                init_cursor: cursor.to_string(),
                arrs: arrs.clone(),
            })
        };

        if let Some((cursor, bound)) = cond_pair {
            return try_pair(&cursor, &bound);
        }

        // Collect candidate `(cursor, bound)` pairs for `for true` loops.
        let mut bound_cands: Vec<String> = Vec::new();
        let mut cursor_cands: Vec<String> = Vec::new();
        for s in body {
            match s {
                Stmt::If { cond, .. } => {
                    let cmp = match cond {
                        Expr::Binary { op: BinOp::And, lhs, .. } => lhs.as_ref(),
                        other => other,
                    };
                    if let Expr::Binary { op: BinOp::GtEq | BinOp::LtEq | BinOp::Lt | BinOp::Gt, lhs, rhs, .. } = cmp {
                        if let Expr::Ident(n, _) = lhs.as_ref() {
                            bound_cands.push(n.clone());
                        }
                        if let Expr::Ident(n, _) = rhs.as_ref() {
                            bound_cands.push(n.clone());
                        }
                    }
                }
                Stmt::Assign { target: Expr::Ident(c, _), op: AssignOp::Assign, value: Expr::Ident(_, _), .. } => {
                    cursor_cands.push(c.clone());
                }
                _ => {}
            }
        }
        bound_cands.sort();
        bound_cands.dedup();
        cursor_cands.sort();
        cursor_cands.dedup();
        for c in &cursor_cands {
            for b in &bound_cands {
                if let Some(info) = try_pair(c, b) {
                    return Some(info);
                }
            }
        }
        None
    }
}

pub(in crate::llvm_codegen) struct BoundedCursorLoopInfo {
    pub(in crate::llvm_codegen) bound_var: String,
    pub(in crate::llvm_codegen) max_bound: i64,
    pub(in crate::llvm_codegen) init_cursor: String,
    pub(in crate::llvm_codegen) arrs: Vec<String>,
}
