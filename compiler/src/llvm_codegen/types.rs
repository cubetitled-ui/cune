use super::*;

impl LlvmCodegen {
    pub(super) fn infer_raw_lty(&self, expr: &Expr) -> LTy {
        match expr {
            Expr::Call { .. } => self.infer_call_raw_lty(expr),
            _ => self.infer_lty(expr),
        }
    }

    pub(super) fn infer_call_raw_lty(&self, expr: &Expr) -> LTy {
        let Expr::Call { callee, type_args, args, .. } = expr else {
            return LTy::Int;
        };
        // Calling a closure variable: `f(...)` where `f: fun(...) -> T`.
        if let Expr::Ident(n, _) = callee.as_ref() {
            if let Some(slot) = self.lookup_slot(n) {
                if let LTy::Fn { ret, .. } = slot.ty {
                    return *ret;
                }
            }
        }
        if let LTy::Fn { ret, .. } = self.infer_lty(callee) {
            return *ret;
        }
        if let Expr::Field { object, field, .. } = callee.as_ref() {
            if let Expr::Ident(m, _) = object.as_ref() {
                match (m.as_str(), field.as_str()) {
                    ("json", "write") if args.len() >= 2 => return LTy::UnitRes,
                    ("json", "write") | ("csv", "write") | ("fs", "read") | ("fs", "readText") | ("fs", "readRaw")
                    | ("io", "readAll") | ("sys", "cwd") | ("sys", "capture") | ("path", "abs") => {
                        return LTy::Res(Box::new(LTy::Str));
                    }
                    ("fs", "readBytes") | ("io", "readBytes") => return LTy::Res(Box::new(LTy::Array(Box::new(LTy::Int)))),
                    ("Bytes", "new") | ("Bytes", "withCap") => return LTy::Bytes,
                    ("fs", "write") | ("fs", "writeText") | ("fs", "append") | ("fs", "appendText") | ("fs", "writeBytes") | ("fs", "writeInts") | ("fs", "remove") | ("fs", "removeAll")
                    | ("fs", "mkdir") | ("fs", "copy") | ("fs", "rename") | ("sys", "chdir")
                    | ("fs", "forEachLine") => {
                        return LTy::UnitRes;
                    }
                    ("fs", "size") | ("sys", "exec") => return LTy::Res(Box::new(LTy::Int)),
                    ("fs", "listDir") | ("fs", "lines") => return LTy::Res(Box::new(LTy::Array(Box::new(LTy::Str)))),
                    ("sys", "env") | ("sys", "home") => return LTy::Opt(Box::new(LTy::Str)),
                    ("sys", "platform") | ("sys", "arch") => return LTy::Str,
                    ("sys", "pid") => return LTy::Int,
                    ("io", "write") | ("io", "writeln") | ("io", "ewrite") | ("io", "writeBytes") | ("io", "flush") => return LTy::Void,
                    ("time", "nowMs") | ("time", "nowSecs") | ("time", "monotonicNs") => return LTy::Int,
                    ("time", "sleepMs") => return LTy::Void,
                    ("rand", "seed") => return LTy::Void,
                    ("rand", "int") => return LTy::Int,
                    ("rand", "float") => return LTy::Float,
                    ("rand", "bool") => return LTy::Bool,
                    ("ffi", "alloc") | ("ffi", "readU8") | ("ffi", "readI32") | ("ffi", "readU32") | ("ffi", "readI64") => return LTy::Int,
                    ("ffi", "free") | ("ffi", "writeU8") | ("ffi", "writeI32") | ("ffi", "writeU32") | ("ffi", "writeI64")
                    | ("ffi", "writeF32") | ("ffi", "writeF64") | ("ffi", "writeF64Buf") | ("ffi", "writeU32Buf") => return LTy::Void,
                    ("ffi", "readF32") | ("ffi", "readF64") => return LTy::Float,
                    ("ffi", "readCStr") => return LTy::Str,
                    ("ffi", "readF64Buf") => return LTy::Array(Box::new(LTy::Float)),
                    ("ffi", "sym") => return LTy::Res(Box::new(LTy::Int)),
                    ("path", "join") | ("path", "dirname") | ("path", "basename")
                    | ("path", "stem") | ("path", "ext") | ("path", "normalize") => return LTy::Str,
                    ("path", "isAbs") => return LTy::Bool,
                    ("json", "read") | ("toml", "read") => {
                        let inner = type_args.first().map(|te| self.lty(te)).unwrap_or(LTy::Int);
                        return LTy::Res(Box::new(inner));
                    }
                    ("csv", "read") => {
                        let inner = type_args.first().map(|te| self.lty(te)).unwrap_or(LTy::Int);
                        return LTy::Res(Box::new(LTy::Array(Box::new(inner))));
                    }
                    ("gc", "live") if self.allow_internal_builtins => return LTy::Int,
                    ("gc", "sweep") if self.allow_internal_builtins => return LTy::Void,
                    ("sys", "exit") => return LTy::Void,
                    ("fs", "exists") | ("fs", "isDir") | ("fs", "isFile") => return LTy::Bool,
                    ("sys", "args") => return LTy::Array(Box::new(LTy::Str)),
                    ("io", "readLine") => return LTy::Opt(Box::new(LTy::Str)),
                    ("math", "abs") | ("math", "sign") => {
                        return args.first().map(|a| self.infer_lty(&a.value)).unwrap_or(LTy::Float);
                    }
                    ("math", "min") | ("math", "max") | ("math", "clamp") => {
                        if args.iter().any(|a| self.infer_lty(&a.value) == LTy::Float) {
                            return LTy::Float;
                        }
                        return args.first().map(|a| self.infer_lty(&a.value)).unwrap_or(LTy::Int);
                    }
                    ("math", _) => return LTy::Float,
                    _ => {}
                }
            }
            let ot = self.infer_lty(object);
            if ot == LTy::Path {
                return match field.as_str() {
                    "exists" => LTy::Bool,
                    "readText" => LTy::Res(Box::new(LTy::Str)),
                    "writeText" => LTy::UnitRes,
                    _ => LTy::Void,
                };
            }
            if ot == LTy::File {
                return match field.as_str() {
                    "write" => LTy::UnitRes,
                    _ => LTy::Void,
                };
            }
            if let LTy::Trait(ref tn) = ot {
                if let Some(m) = self.traits.get(tn).and_then(|t| t.methods.iter().find(|m| m.name == *field)) {
                    return self.ret_lty(&m.ret);
                }
            }
            if ot == LTy::Float {
                return if field == "toFixed" { LTy::Str } else { LTy::Void };
            }
            if ot == LTy::Str {
                return match field.as_str() {
                    "len" | "count" | "byteAt" | "byteLen" | "u64At" => LTy::Int,
                    "byteSlice" => LTy::Str,
                    "bytes" => LTy::Array(Box::new(LTy::Int)),
                    "toBytes" => LTy::Bytes,
                    "find" | "findFrom" => LTy::Opt(Box::new(LTy::Int)),
                    "trim" | "strip" | "upper" | "lower" | "replace" | "repeat" | "reverse"
                    | "slice" | "padLeft" | "padRight" => LTy::Str,
                    "split" | "chars" | "lines" => LTy::Array(Box::new(LTy::Str)),
                    _ => LTy::Bool,
                };
            }
            if ot == LTy::Bytes {
                return match field.as_str() {
                    "len" => LTy::Int,
                    "isEmpty" => LTy::Bool,
                    "pop" => LTy::Opt(Box::new(LTy::Int)),
                    "slice" => LTy::Bytes,
                    "toStr" => LTy::Res(Box::new(LTy::Str)),
                    _ => LTy::Void,
                };
            }
            if let LTy::Array(inner) = ot {
                return match field.as_str() {
                    "get" | "pop" | "first" | "last" | "find" => LTy::Opt(inner),
                    "indexOf" => LTy::Opt(Box::new(LTy::Int)),
                    "len" | "count" | "u64At" => LTy::Int,
                    "contains" | "isEmpty" | "any" | "all" => LTy::Bool,
                    "join" => LTy::Str,
                    "sorted" | "reversed" | "filter" | "slice" => LTy::Array(inner),
                    "reduce" => args.first().map(|a| self.infer_lty(&a.value)).unwrap_or(LTy::Int),
                    "map" | "parMap" => {
                        let r = args
                            .first()
                            .map(|a| self.infer_lambda_ret_lty(object, &a.value))
                            .unwrap_or(LTy::Int);
                        LTy::Array(Box::new(r))
                    }
                    "forEach" => LTy::Void,
                    _ => LTy::Void,
                };
            }
            if let LTy::Set(inner) = ot {
                return match field.as_str() {
                    "len" => LTy::Int,
                    "remove" | "contains" | "isEmpty" => LTy::Bool,
                    "union" | "intersect" | "diff" => LTy::Set(inner),
                    _ => LTy::Void,
                };
            }
            if let LTy::Map(k, v) = ot {
                return match field.as_str() {
                    "get" => LTy::Opt(v),
                    "len" => LTy::Int,
                    "has" | "remove" | "isEmpty" => LTy::Bool,
                    "keys" => LTy::Array(k),
                    "values" => LTy::Array(v),
                    _ => LTy::Void,
                };
            }
            if let LTy::Chan(inner) = ot {
                return if field == "recv" { LTy::Opt(inner) } else { LTy::Void };
            }
            if let LTy::Class(cn) = ot {
                if let Some(m) = self.classes.get(&cn).and_then(|c| c.methods.iter().find(|m| m.name == *field)) {
                    return self.ret_lty(&m.ret);
                }
            }
        } else if let Expr::Ident(n, _) = callee.as_ref() {
            if let Some(slot) = self.lookup_slot(n) {
                if let LTy::Fn { ret, .. } = slot.ty {
                    return *ret;
                }
            }
            if n == "parseInt" { return LTy::Res(Box::new(LTy::Int)); }
            if n == "parseFloat" { return LTy::Res(Box::new(LTy::Float)); }
            if n == "int" {
                let at = args.first().map(|a| self.infer_lty(&a.value)).unwrap_or(LTy::Str);
                return if matches!(at, LTy::Int | LTy::Float) {
                    LTy::Int
                } else {
                    LTy::Res(Box::new(LTy::Int))
                };
            }
            if n == "float" {
                let at = args.first().map(|a| self.infer_lty(&a.value)).unwrap_or(LTy::Str);
                return if matches!(at, LTy::Int | LTy::Float) {
                    LTy::Float
                } else {
                    LTy::Res(Box::new(LTy::Float))
                };
            }
            if n == "str" || n == "format" { return LTy::Str; }
            if n == "Path" { return LTy::Path; }
            if n == "openFile" { return LTy::Res(Box::new(LTy::File)); }
            if n == "spawn" { return LTy::Task; }
            if n == "join" || n == "print" || n == "eprint" || n == "assert" { return LTy::Void; }
            if let Some(f) = self.fns.get(n) {
                return self.ret_lty(&f.ret);
            }
        }
        LTy::Int
    }

    pub(super) fn infer_lty(&self, expr: &Expr) -> LTy {
        match expr {
            Expr::Int(_, _) => LTy::Int,
            Expr::Float(_, _) => LTy::Float,
            Expr::Bool(_, _) => LTy::Bool,
            Expr::Null(_) => LTy::Class("void".into()),
            Expr::Str(_, _) | Expr::InterpStr(_, _) => LTy::Str,
            Expr::Ident(n, _) => {
                if let Some((_, ty)) = self
                    .extra_types
                    .borrow()
                    .iter()
                    .rev()
                    .find(|(k, _)| k == n)
                {
                    return ty.clone();
                }
                if let Some(s) = self.lookup_slot(n) {
                    return s.ty;
                }
                if let Some(cn) = &self.current_class {
                    if let Some((_, ty)) = self.class_field_idx.get(cn).and_then(|m| m.get(n)) {
                        return ty.clone();
                    }
                }
                if let Some(cv) = self.consts.get(n) {
                    return self.infer_lty(cv);
                }
                LTy::Int
            }
            Expr::Array(elems, _) => {
                let inner = elems.first().map(|e| self.infer_lty(e)).unwrap_or(LTy::Int);
                LTy::Array(Box::new(inner))
            }
            Expr::Set(elems, _) => {
                let inner = elems.first().map(|e| self.infer_lty(e)).unwrap_or(LTy::Int);
                LTy::Set(Box::new(inner))
            }
            Expr::Map(entries, _) => {
                let kt = entries.first().map(|(k, _)| self.infer_lty(k)).unwrap_or(LTy::Int);
                let vt = entries.first().map(|(_, v)| self.infer_lty(v)).unwrap_or(LTy::Int);
                LTy::Map(Box::new(kt), Box::new(vt))
            }
            Expr::Index { object, .. } => match self.infer_lty(object) {
                LTy::Array(inner) => *inner,
                LTy::Bytes => LTy::Int,
                LTy::Map(_, val) => *val,
                LTy::Str => LTy::Str,
                _ => LTy::Int,
            },
            Expr::Slice { object, .. } => self.infer_lty(object),
            Expr::New { class_name, .. } if class_name == "Path" => LTy::Path,
            Expr::New { class_name, .. } => LTy::Class(class_name.clone()),
            Expr::Field { object, field, .. } => {
                if let LTy::Class(cn) = self.infer_lty(object) {
                    if let Some((_, ty)) = self.class_field_idx.get(&cn).and_then(|m| m.get(field)) {
                        return ty.clone();
                    }
                }
                if field == "message" {
                    return LTy::Str;
                }
                LTy::Int
            }
            Expr::Unary { op: UnaryOp::Not, .. } => LTy::Bool,
            Expr::Unary { op: UnaryOp::BitNot, .. } => LTy::Int,
            Expr::Unary { expr: inner, .. } => {
                let ty = self.infer_lty(inner);
                if let LTy::Class(ref cname) = ty {
                    if let Some(m) = self
                        .classes
                        .get(cname)
                        .and_then(|cd| cd.methods.iter().find(|md| md.name == "__neg__"))
                    {
                        return self.ret_lty(&m.ret);
                    }
                }
                ty
            }
            Expr::Binary { op, lhs, .. } => match op {
                BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq | BinOp::And | BinOp::Or | BinOp::In => LTy::Bool,
                _ => {
                    let lt = self.infer_lty(lhs);
                    if let LTy::Class(ref cname) = lt {
                        let mname = match op {
                            BinOp::Add => Some("__add__"),
                            BinOp::Sub => Some("__sub__"),
                            BinOp::Mul => Some("__mul__"),
                            BinOp::Div => Some("__div__"),
                            BinOp::Mod => Some("__mod__"),
                            _ => None,
                        };
                        if let Some(m) = mname {
                            if let Some(md) = self
                                .classes
                                .get(cname)
                                .and_then(|cd| cd.methods.iter().find(|md| md.name == m))
                            {
                                return self.ret_lty(&md.ret);
                            }
                        }
                    }
                    lt
                }
            },
            Expr::ChainedCmp { .. } => LTy::Bool,
            Expr::Or { lhs, .. } => match self.infer_raw_lty(lhs) {
                LTy::Opt(i) | LTy::Res(i) => *i,
                other => other,
            },
            Expr::Try { expr, .. } => match self.infer_raw_lty(expr) {
                LTy::Opt(i) | LTy::Res(i) => *i,
                other => other,
            },
            Expr::Switch { arms, .. } => arms
                .iter()
                .find(|a| !matches!(a.body, Expr::Null(_)))
                .map(|a| self.infer_lty(&a.body))
                .unwrap_or(LTy::Int),
            Expr::If { then_body, else_body, .. } => {
                let branch_ty = |cg: &Self, stmts: &[Stmt]| -> Option<LTy> {
                    if let Some(Stmt::Expr(e, _)) = stmts.last() {
                        let base_len = cg.extra_types.borrow().len();
                        for s in &stmts[..stmts.len() - 1] {
                            if let Stmt::Let { name, ty, init, .. } = s {
                                let t = ty
                                    .as_ref()
                                    .map(|te| cg.lty(te))
                                    .unwrap_or_else(|| cg.infer_raw_lty(init));
                                cg.extra_types.borrow_mut().push((name.clone(), t));
                            }
                        }
                        let res = cg.infer_lty(e);
                        cg.extra_types.borrow_mut().truncate(base_len);
                        Some(res)
                    } else {
                        None
                    }
                };
                match (branch_ty(self, then_body), branch_ty(self, else_body)) {
                    (Some(LTy::Class(c)), Some(other)) if c == "void" => other,
                    (Some(t), _) => t,
                    (None, Some(e)) => e,
                    (None, None) => LTy::Void,
                }
            }
            Expr::Call { .. } => match self.infer_call_raw_lty(expr) {
                LTy::Opt(i) | LTy::Res(i) => *i,
                other => other,
            },
            Expr::Lambda { params, ret, ret_fallible, body, is_expr, .. } => {
                let pts: Vec<LTy> = params
                    .iter()
                    .map(|p| p.ty.as_ref().map(|t| self.lty(t)).unwrap_or(LTy::Int))
                    .collect();
                let rt = if *ret_fallible {
                    if let Some(r) = ret {
                        LTy::Res(Box::new(self.lty(r)))
                    } else {
                        LTy::UnitRes
                    }
                } else if let Some(r) = ret {
                    self.lty(r)
                } else {
                    self.infer_lambda_body_ret(params, &pts, body, *is_expr)
                };
                LTy::Fn { params: pts, ret: Box::new(rt) }
            }
            _ => LTy::Int,
        }
    }

}
