use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::lexer::Span;

#[derive(Debug, Clone, PartialEq)]
pub struct SemaError {
    pub message: String,
    pub span: Span,
}

impl std::fmt::Display for SemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: error: {}", self.span.line, self.span.col, self.message)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    Unit,
    Int,
    Float,
    Bool,
    Str,
    Path,
    File,
    Error,
    Enum(String),
    Class(String),
    Trait(String),
    Array(Box<Ty>),
    Bytes,
    Set(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    Chan(Box<Ty>),
    Optional(Box<Ty>),
    Fallible(Box<Ty>),
    /// First-class function/closure: `fun(params...) -> ret`.
    Fn(Vec<Ty>, Box<Ty>),
    Unknown,
}

impl Ty {
    pub fn from_type_expr(
        te: &TypeExpr,
        enums: &HashSet<String>,
        classes: &HashSet<String>,
        traits: &HashSet<String>,
    ) -> Self {
        match te {
            TypeExpr::Optional(inner) => {
                Ty::Optional(Box::new(Ty::from_type_expr(inner, enums, classes, traits)))
            }
            TypeExpr::Array(inner) => {
                Ty::Array(Box::new(Ty::from_type_expr(inner, enums, classes, traits)))
            }
            TypeExpr::Set(inner) => {
                Ty::Set(Box::new(Ty::from_type_expr(inner, enums, classes, traits)))
            }
            TypeExpr::Fn { params, ret, fallible } => {
                let inner = ret
                    .as_ref()
                    .map(|r| Ty::from_type_expr(r, enums, classes, traits))
                    .unwrap_or(Ty::Unit);
                let ret_ty = if *fallible {
                    Ty::Fallible(Box::new(inner))
                } else {
                    inner
                };
                Ty::Fn(
                    params
                        .iter()
                        .map(|p| Ty::from_type_expr(p, enums, classes, traits))
                        .collect(),
                    Box::new(ret_ty),
                )
            }
            TypeExpr::Named(name, args) => match name.as_str() {
                "int" => Ty::Int,
                "float" => Ty::Float,
                "bool" => Ty::Bool,
                "str" => Ty::Str,
                "Bytes" => Ty::Bytes,
                "Path" => Ty::Path,
                "File" => Ty::File,
                "Error" => Ty::Error,
                "Map" if args.len() == 2 => Ty::Map(
                    Box::new(Ty::from_type_expr(&args[0], enums, classes, traits)),
                    Box::new(Ty::from_type_expr(&args[1], enums, classes, traits)),
                ),
                "Channel" if args.len() == 1 => {
                    Ty::Chan(Box::new(Ty::from_type_expr(&args[0], enums, classes, traits)))
                }
                _ if enums.contains(name) => Ty::Enum(name.clone()),
                _ if classes.contains(name) => Ty::Class(name.clone()),
                _ if traits.contains(name) => Ty::Trait(name.clone()),
                _ => Ty::Unknown,
            },
        }
    }
}

#[derive(Debug, Clone)]
struct VarInfo {
    ty: Ty,
    is_var: bool,
}

#[derive(Debug, Clone)]
pub struct ClassInfo {
    pub fields: HashMap<String, (Ty, bool /* is_pub */, bool /* is_var */)>,
    pub methods: HashMap<String, (bool /* is_var */, Ty /* ret */)>,
    pub method_params: HashMap<String, Vec<Param>>,
    pub header_params: Vec<(String, Ty, bool /* has_default */)>,
}

pub struct Checker {
    pub enums: HashMap<String, Vec<String>>,
    pub classes: HashMap<String, ClassInfo>,
    pub traits: HashMap<String, TraitDecl>,
    pub class_traits: HashMap<String, HashSet<String>>,
    class_header_counts: HashMap<String, (usize /* min_required */, usize /* total */)>,
    pub fns: HashMap<String, (Vec<Param>, RetType)>,
    consts: HashMap<String, Ty>,
    enum_names: HashSet<String>,
    class_names: HashSet<String>,
    trait_names: HashSet<String>,
    scopes: Vec<HashMap<String, VarInfo>>,
    errors: Vec<SemaError>,
    current_class: Option<String>,
    current_fn_is_var: bool,
    current_ret_fallible: bool,
    current_ret_ty: Ty,
    /// Names of collections currently being iterated in enclosing `for x in col` loops.
    iterated_collections: Vec<String>,
    /// Nesting depth of loops in the current function (for `break`/`continue` checks).
    loop_depth: usize,
    inferred_lambda_ret: Option<Ty>,
    /// Expected parameter type for an untyped lambda checked directly by a builtin
    /// (e.g. `fs.forEachLine(path, line => ...)` expects `str`).
    expected_lambda_param: Option<Ty>,
    /// Test-only heap inspection builtins (`gc.live`, `gc.sweep`). Never set for user code.
    pub allow_internal_builtins: bool,
    /// Scope depths at which enclosing lambda bodies start (outer vars are captured by value).
    lambda_bases: Vec<usize>,
}

impl Checker {
    pub fn new() -> Self {
        Self {
            enums: HashMap::new(),
            classes: HashMap::new(),
            traits: HashMap::new(),
            class_traits: HashMap::new(),
            class_header_counts: HashMap::new(),
            fns: HashMap::new(),
            consts: HashMap::new(),
            enum_names: HashSet::new(),
            class_names: HashSet::new(),
            trait_names: HashSet::new(),
            scopes: Vec::new(),
            errors: Vec::new(),
            current_class: None,
            current_fn_is_var: false,
            current_ret_fallible: false,
            current_ret_ty: Ty::Unit,
            iterated_collections: Vec::new(),
            loop_depth: 0,
            inferred_lambda_ret: None,
            expected_lambda_param: None,
            allow_internal_builtins: false,
            lambda_bases: Vec::new(),
        }
    }

    fn is_printable_ty(ty: &Ty) -> bool {
        match ty {
            Ty::Optional(inner) | Ty::Fallible(inner) => Self::is_printable_ty(inner),
            Ty::Set(inner) => Self::is_printable_ty(inner),
            Ty::Map(key, value) => Self::is_printable_ty(key) && Self::is_printable_ty(value),
            _ => matches!(
                ty,
                Ty::Int
                    | Ty::Float
                    | Ty::Bool
                    | Ty::Str
                    | Ty::Path
                    | Ty::Enum(_)
                    | Ty::Class(_)
                    | Ty::Array(_)
                    | Ty::Bytes
                    | Ty::Fn(..)
                    | Ty::Unit
                    | Ty::Unknown
            ),
        }
    }

    /// Types that `str(...)` and the `%s` placeholder know how to render.
    /// Optional and fallible values render as `null` / `ok: ...` / `error: ...`.
    fn is_str_supported_ty(ty: &Ty) -> bool {
        match ty {
            Ty::Optional(inner) | Ty::Fallible(inner) => Self::is_str_supported_ty(inner),
            Ty::Set(inner) => Self::is_str_supported_ty(inner),
            Ty::Map(key, value) => {
                Self::is_str_supported_ty(key) && Self::is_str_supported_ty(value)
            }
            _ => matches!(
                ty,
                Ty::Int
                    | Ty::Float
                    | Ty::Bool
                    | Ty::Str
                    | Ty::Path
                    | Ty::Enum(_)
                    | Ty::Class(_)
                    | Ty::Array(_)
                    | Ty::Bytes
                    | Ty::Unit
                    | Ty::Unknown
            ),
        }
    }

    pub fn check_program(&mut self, prog: &Program) -> Result<(), Vec<SemaError>> {
        // First pass: register declarations.
        for item in &prog.items {
            match item {
                Item::Const(_) => {}
                Item::Enum(e) => {
                    self.enum_names.insert(e.name.clone());
                    self.enums.insert(e.name.clone(), e.variants.clone());
                }
                Item::Class(c) => {
                    self.class_names.insert(c.name.clone());
                }
                Item::Trait(t) => {
                    self.trait_names.insert(t.name.clone());
                    self.traits.insert(t.name.clone(), t.clone());
                }
                Item::Impl(_) => {}
                Item::Fn(f) => {
                    self.fns.insert(f.name.clone(), (f.params.clone(), f.ret.clone()));
                }
                Item::ExternFn(ef) => {
                    self.fns.insert(ef.name.clone(), (ef.params.clone(), ef.ret.clone()));
                }
            }
        }

        // First pass (consts): evaluate each constant in declaration order.
        // Constants may reference literals and earlier constants only.
        for item in &prog.items {
            if let Item::Const(c) = item {
                let val_ty = self.check_expr(&c.value);
                let ty = if let Some(te) = &c.ty {
                    let declared = Ty::from_type_expr(te, &self.enum_names, &self.class_names, &self.trait_names);
                    self.validate_ty(&declared, c.span);
                    if !self.ty_compatible(&declared, &val_ty) {
                        self.err(
                            c.span,
                            format!(
                                "constant '{}' declared as {declared:?}, but initializer has type {val_ty:?}",
                                c.name
                            ),
                        );
                    }
                    declared
                } else {
                    val_ty
                };
                self.consts.insert(c.name.clone(), ty);
            }
        }

        // Second pass: register class fields & methods.
        for item in &prog.items {
            if let Item::Class(c) = item {
                let mut fields = HashMap::new();
                for f in c.header_fields.iter().chain(c.body_fields.iter()) {
                    let ty = Ty::from_type_expr(&f.ty, &self.enum_names, &self.class_names, &self.trait_names);
                    fields.insert(f.name.clone(), (ty, f.is_pub, f.is_var));
                }
                let mut methods = HashMap::new();
                let mut method_params = HashMap::new();
                for m in &c.methods {
                    let ret = self.ret_to_ty(&m.ret);
                    methods.insert(m.name.clone(), (m.is_var, ret));
                    method_params.insert(m.name.clone(), m.params.clone());
                }
                let mut header_params = Vec::with_capacity(c.header_fields.len());
                let mut min_req = 0usize;
                for f in &c.header_fields {
                    let fty = Ty::from_type_expr(&f.ty, &self.enum_names, &self.class_names, &self.trait_names);
                    let has_default = f.default.is_some();
                    if !has_default {
                        min_req += 1;
                    }
                    header_params.push((f.name.clone(), fty, has_default));
                }
                self.class_header_counts.insert(c.name.clone(), (min_req, c.header_fields.len()));
                self.classes.insert(
                    c.name.clone(),
                    ClassInfo {
                        fields,
                        methods,
                        method_params,
                        header_params,
                    },
                );
            }
        }

        // Builtin class Error { pub let message: str }
        let mut err_fields = HashMap::new();
        err_fields.insert("message".into(), (Ty::Str, true, false));
        self.classes.insert(
            "Error".into(),
            ClassInfo {
                fields: err_fields,
                methods: HashMap::new(),
                method_params: HashMap::new(),
                header_params: vec![("message".into(), Ty::Str, false)],
            },
        );
        self.class_names.insert("Error".into());

        // Pass 2.35: validate type annotations (e.g. unsupported Set element types).
        for item in &prog.items {
            match item {
                Item::Class(c) => {
                    for f in c.header_fields.iter().chain(c.body_fields.iter()) {
                        let ty = Ty::from_type_expr(&f.ty, &self.enum_names, &self.class_names, &self.trait_names);
                        self.validate_ty(&ty, f.span);
                    }
                    for m in &c.methods {
                        for p in &m.params {
                            let ty = Ty::from_type_expr(&p.ty, &self.enum_names, &self.class_names, &self.trait_names);
                            self.validate_ty(&ty, m.span);
                        }
                        let rt = self.ret_to_ty(&m.ret);
                        self.validate_ty(&rt, m.span);
                    }
                }
                Item::Fn(f) => {
                    for p in &f.params {
                        let ty = Ty::from_type_expr(&p.ty, &self.enum_names, &self.class_names, &self.trait_names);
                        self.validate_ty(&ty, f.span);
                    }
                    let rt = self.ret_to_ty(&f.ret);
                    self.validate_ty(&rt, f.span);
                }
                Item::Trait(t) => {
                    for m in &t.methods {
                        for p in &m.params {
                            let ty = Ty::from_type_expr(&p.ty, &self.enum_names, &self.class_names, &self.trait_names);
                            self.validate_ty(&ty, m.span);
                        }
                        let rt = self.ret_to_ty(&m.ret);
                        self.validate_ty(&rt, m.span);
                    }
                }
                _ => {}
            }
        }

        // Pass 2.4: validate inline `class C(...) : Trait1, Trait2 { ... }` conformances.
        for item in &prog.items {
            if let Item::Class(c) = item {
                for t_name in &c.traits {
                    let ok = self.validate_trait_conformance(&c.name, t_name, &c.methods, c.span);
                    if ok {
                        self.class_traits
                            .entry(c.name.clone())
                            .or_default()
                            .insert(t_name.clone());
                    }
                }
            }
        }

        // Pass 2.5: validate `impl Trait for Class` and register impl methods on the class.
        for item in &prog.items {
            if let Item::Impl(imp) = item {
                if !self.class_names.contains(&imp.class_name) {
                    self.err(imp.span, format!("unknown class '{}' in impl", imp.class_name));
                    continue;
                }
                let ok = self.validate_trait_conformance(
                    &imp.class_name,
                    &imp.trait_name,
                    &imp.methods,
                    imp.span,
                );
                if ok {
                    self.class_traits
                        .entry(imp.class_name.clone())
                        .or_default()
                        .insert(imp.trait_name.clone());
                }
                for m in &imp.methods {
                    let ret = self.ret_to_ty(&m.ret);
                    if let Some(cinfo) = self.classes.get_mut(&imp.class_name) {
                        if cinfo.methods.contains_key(&m.name) {
                            self.err(
                                m.span,
                                format!(
                                    "duplicate method '{}' on class '{}' from impl '{}'",
                                    m.name, imp.class_name, imp.trait_name
                                ),
                            );
                        } else {
                            cinfo.methods.insert(m.name.clone(), (m.is_var, ret));
                            cinfo.method_params.insert(m.name.clone(), m.params.clone());
                        }
                    }
                }
            }
        }

        // Third pass: check bodies.
        for item in &prog.items {
            match item {
                Item::Class(c) => {
                    self.current_class = Some(c.name.clone());
                    for m in &c.methods {
                        self.check_fn(m, Some(&c.name));
                    }
                    self.current_class = None;
                }
                Item::Impl(imp) => {
                    if self.class_names.contains(&imp.class_name) {
                        self.current_class = Some(imp.class_name.clone());
                        for m in &imp.methods {
                            self.check_fn(m, Some(&imp.class_name));
                        }
                        self.current_class = None;
                    }
                }
                Item::Fn(f) => {
                    self.current_class = None;
                    self.check_fn(f, None);
                }
                Item::Const(_) | Item::Enum(_) | Item::Trait(_) | Item::ExternFn(_) => {}
            }
        }

        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(self.errors.clone())
        }
    }

    fn validate_trait_conformance(
        &mut self,
        class_name: &str,
        trait_name: &str,
        methods: &[FnDecl],
        span: Span,
    ) -> bool {
        let Some(trait_decl) = self.traits.get(trait_name).cloned() else {
            self.err(span, format!("unknown trait '{trait_name}'"));
            return false;
        };
        let mut impl_map: HashMap<String, &FnDecl> = HashMap::new();
        for m in methods {
            impl_map.insert(m.name.clone(), m);
        }
        for req in &trait_decl.methods {
            match impl_map.get(&req.name) {
                None => {
                    self.err(
                        span,
                        format!(
                            "class '{class_name}' implementing trait '{trait_name}': missing trait method '{}'",
                            req.name
                        ),
                    );
                }
                Some(m) => {
                    if m.is_var != req.is_var {
                        self.err(
                            m.span,
                            format!(
                                "method '{}' in '{trait_name}' for '{class_name}' has mismatched 'var fun' modifier",
                                req.name
                            ),
                        );
                    }
                    if m.params.len() != req.params.len() {
                        self.err(
                            m.span,
                            format!(
                                "method '{}' in '{trait_name}' for '{class_name}' expects {} param(s), got {}",
                                req.name,
                                req.params.len(),
                                m.params.len()
                            ),
                        );
                    } else {
                        for (mp, rp) in m.params.iter().zip(req.params.iter()) {
                            let mt = Ty::from_type_expr(&mp.ty, &self.enum_names, &self.class_names, &self.trait_names);
                            let rt = Ty::from_type_expr(&rp.ty, &self.enum_names, &self.class_names, &self.trait_names);
                            if mt != rt {
                                self.err(
                                    mp.span,
                                    format!(
                                        "param '{}' of method '{}' in '{trait_name}' for '{class_name}' expects {rt:?}, got {mt:?}",
                                        mp.name, req.name
                                    ),
                                );
                            }
                        }
                    }
                    let m_ret = self.ret_to_ty(&m.ret);
                    let r_ret = self.ret_to_ty(&req.ret);
                    if m_ret != r_ret {
                        self.err(
                            m.span,
                            format!(
                                "method '{}' in '{trait_name}' for '{class_name}' expects return type {r_ret:?}, got {m_ret:?}",
                                req.name
                            ),
                        );
                    }
                }
            }
        }
        true
    }

    fn ret_to_ty(&self, ret: &RetType) -> Ty {
        match ret {
            RetType::Unit => Ty::Unit,
            RetType::FallibleUnit => Ty::Fallible(Box::new(Ty::Unit)),
            RetType::Value(t) => Ty::from_type_expr(t, &self.enum_names, &self.class_names, &self.trait_names),
            RetType::FallibleValue(t) => {
                Ty::Fallible(Box::new(Ty::from_type_expr(t, &self.enum_names, &self.class_names, &self.trait_names)))
            }
        }
    }

    fn is_valid_set_elem_ty(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Int | Ty::Float | Ty::Str | Ty::Class(_))
    }

    fn validate_ty(&mut self, ty: &Ty, span: Span) {
        match ty {
            Ty::Set(inner) => {
                self.validate_ty(inner, span);
                if !matches!(inner.as_ref(), Ty::Unknown) && !self.is_valid_set_elem_ty(inner) {
                    self.err(
                        span,
                        format!(
                            "unsupported Set element type: {:?} (allowed: int, float, str, class)",
                            inner
                        ),
                    );
                }
            }
            Ty::Array(inner) | Ty::Optional(inner) | Ty::Fallible(inner) => {
                self.validate_ty(inner, span);
            }
            Ty::Map(k, v) => {
                self.validate_ty(k, span);
                self.validate_ty(v, span);
                if !matches!(k.as_ref(), Ty::Int | Ty::Str | Ty::Unknown) {
                    self.err(
                        span,
                        format!("unsupported Map key type: {k:?} (allowed: int, str)"),
                    );
                }
                if !matches!(
                    v.as_ref(),
                    Ty::Int
                        | Ty::Float
                        | Ty::Bool
                        | Ty::Str
                        | Ty::Enum(_)
                        | Ty::Path
                        | Ty::Bytes
                        | Ty::Class(_)
                        | Ty::Unknown
                ) {
                    self.err(
                        span,
                        format!(
                            "unsupported Map value type: {v:?} (allowed: int, float, bool, str, enum, class)"
                        ),
                    );
                }
            }
            Ty::Chan(inner) => {
                self.validate_ty(inner, span);
                if matches!(
                    inner.as_ref(),
                    Ty::Optional(_) | Ty::Fn(_, _) | Ty::Trait(_) | Ty::Array(_) | Ty::Bytes | Ty::Set(_) | Ty::Map(_, _) | Ty::Chan(_) | Ty::File
                ) {
                    self.err(
                        span,
                        format!("unsupported Channel element type: {inner:?} (allowed: int, float, bool, str, enum, Path, sendable class)"),
                    );
                }
            }
            Ty::Fn(params, ret) => {
                for p in params {
                    self.validate_ty(p, span);
                }
                self.validate_ty(ret, span);
            }
            _ => {}
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn define(&mut self, name: String, ty: Ty, is_var: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, VarInfo { ty, is_var });
        }
    }

    fn lookup(&self, name: &str) -> Option<&VarInfo> {
        for scope in self.scopes.iter().rev() {
            if let Some(info) = scope.get(name) {
                return Some(info);
            }
        }
        None
    }

    /// Scope index (from outermost) of the nearest binding for `name`.
    fn lookup_scope_index(&self, name: &str) -> Option<usize> {
        self.scopes.iter().rposition(|scope| scope.contains_key(name))
    }

    fn check_closure_call(
        &mut self,
        params: &[Ty],
        ret: &Ty,
        args: &[CallArg],
        span: Span,
    ) {
        if args.len() != params.len() {
            self.err(
                span,
                format!("closure expects {} argument(s), got {}", params.len(), args.len()),
            );
            return;
        }
        for (a, pt) in args.iter().zip(params.iter()) {
            let at = self.check_expr(&a.value);
            if !self.ty_compatible(pt, &at) {
                self.err(
                    span,
                    format!("closure argument expects {pt:?}, got {at:?}"),
                );
            }
        }
        let _ = ret;
    }

    fn did_you_mean<'a>(
        target: &str,
        candidates: impl IntoIterator<Item = &'a str>,
    ) -> Option<&'a str> {
        let max_dist = if target.len() <= 3 { 1 } else { 2 };
        let mut best: Option<(&'a str, usize)> = None;
        for c in candidates {
            if c == target || c.is_empty() {
                continue;
            }
            let d = Self::edit_distance(target, c);
            if d <= max_dist && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((c, d));
            }
        }
        best.map(|(s, _)| s)
    }

    fn edit_distance(a: &str, b: &str) -> usize {
        let ab: Vec<char> = a.chars().collect();
        let bb: Vec<char> = b.chars().collect();
        let (m, n) = (ab.len(), bb.len());
        if m == 0 {
            return n;
        }
        if n == 0 {
            return m;
        }
        let mut prev: Vec<usize> = (0..=n).collect();
        let mut cur = vec![0usize; n + 1];
        for i in 1..=m {
            cur[0] = i;
            for j in 1..=n {
                let cost = usize::from(ab[i - 1] != bb[j - 1]);
                cur[j] = (prev[j] + 1)
                    .min(cur[j - 1] + 1)
                    .min(prev[j - 1] + cost);
            }
            std::mem::swap(&mut prev, &mut cur);
        }
        prev[n]
    }

    fn err(&mut self, span: Span, msg: impl Into<String>) {
        self.errors.push(SemaError { message: msg.into(), span });
    }

    /// Public helper so codegen can mark deeply immutable classes with `CUNE_FLAG_SHARED` (atomic RC).
    pub fn class_is_sendable(&self, name: &str) -> bool {
        let mut vis = HashSet::new();
        self.is_sendable(&Ty::Class(name.to_string()), &mut vis)
    }

    /// Transitive sendable check: deeply immutable classes and value builtins can cross tasks.
    fn is_sendable(&self, ty: &Ty, visited: &mut HashSet<String>) -> bool {
        match ty {
            Ty::Unit | Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Path | Ty::Error | Ty::Enum(_) => true,
            Ty::Optional(inner) | Ty::Chan(inner) | Ty::Fallible(inner) => {
                self.is_sendable(inner, visited)
            }
            // Reference arrays, Bytes, Sets, Maps, OS File handles, and dyn Traits cannot safely cross tasks.
            Ty::Array(_) | Ty::Bytes | Ty::Set(_) | Ty::Map(_, _) | Ty::File | Ty::Trait(_) | Ty::Fn(_, _) | Ty::Unknown => false,
            Ty::Class(name) => {
                if !visited.insert(name.clone()) {
                    return true;
                }
                let Some(info) = self.classes.get(name) else {
                    return false;
                };
                if info.methods.values().any(|(is_var, _)| *is_var) {
                    return false;
                }
                info.fields
                    .values()
                    .all(|(fty, _, is_var)| !*is_var && self.is_sendable(fty, visited))
            }
        }
    }

    fn ty_compatible(&self, expected: &Ty, actual: &Ty) -> bool {
        if *expected == Ty::Unknown || *actual == Ty::Unknown {
            return true;
        }
        if expected == actual {
            return true;
        }
        match (expected, actual) {
            (Ty::Optional(_), Ty::Optional(inner)) if **inner == Ty::Unknown => true,
            (Ty::Optional(e), a) => self.ty_compatible(e, a),
            (Ty::Fallible(e), a) => self.ty_compatible(e, a),
            (Ty::Array(e), Ty::Array(a)) => self.ty_compatible(e, a),
            (Ty::Set(e), Ty::Set(a)) => self.ty_compatible(e, a),
            (Ty::Map(ek, ev), Ty::Map(ak, av)) => {
                self.ty_compatible(ek, ak) && self.ty_compatible(ev, av)
            }
            (Ty::Chan(e), Ty::Chan(a)) => self.ty_compatible(e, a),
            (Ty::Fn(ep, er), Ty::Fn(ap, ar)) => {
                ep.len() == ap.len()
                    && ep.iter().zip(ap.iter()).all(|(e, a)| self.ty_compatible(e, a))
                    && self.ty_compatible(er, ar)
            }
            // Allow `null` literal on class pointers (nullable reference fields in v3).
            (Ty::Class(_), Ty::Optional(inner)) if **inner == Ty::Unknown => true,
            // Allow class implementing trait to coerce to `Trait` parameter/variable.
            (Ty::Trait(t), Ty::Class(c)) => self
                .class_traits
                .get(c)
                .map(|set| set.contains(t))
                .unwrap_or(false),
            _ => false,
        }
    }

    fn check_fn(&mut self, f: &FnDecl, owner_class: Option<&str>) {
        self.current_fn_is_var = f.is_var;
        self.current_ret_fallible =
            matches!(f.ret, RetType::FallibleUnit | RetType::FallibleValue(_));
        self.current_ret_ty = self.ret_to_ty(&f.ret);
        self.push_scope();
        if let Some(cls) = owner_class {
            self.define("self".into(), Ty::Class(cls.to_string()), f.is_var);
        }
        for p in &f.params {
            let ty = Ty::from_type_expr(&p.ty, &self.enum_names, &self.class_names, &self.trait_names);
            self.define(p.name.clone(), ty, p.is_var);
        }
        for s in &f.body {
            self.check_stmt(s);
        }
        self.pop_scope();
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let { is_var, name, ty, init, span } => {
                let init_ty = self.check_expr(init);
                let final_ty = match ty {
                    Some(te) => {
                        let expected = Ty::from_type_expr(te, &self.enum_names, &self.class_names, &self.trait_names);
                        self.validate_ty(&expected, *span);
                        if !self.ty_compatible(&expected, &init_ty) {
                            self.err(
                                *span,
                                format!("type mismatch for '{name}': expected {expected:?}, got {init_ty:?}"),
                            );
                        }
                        expected
                    }
                    None => init_ty,
                };
                self.define(name.clone(), final_ty, *is_var);
            }
            Stmt::Assign { target, value, span, op } => {
                let target_ty = self.check_assign_target(target, *span);
                let val_ty = self.check_expr(value);
                match op {
                    AssignOp::Assign => {
                        if !self.ty_compatible(&target_ty, &val_ty) {
                            self.err(
                                *span,
                                format!("assignment type mismatch: expected {target_ty:?}, got {val_ty:?}"),
                            );
                        }
                    }
                    AssignOp::PlusEq => {
                        let ok = (target_ty == Ty::Str && val_ty == Ty::Str)
                            || (matches!(target_ty, Ty::Int | Ty::Float) && self.ty_compatible(&target_ty, &val_ty))
                            || target_ty == Ty::Unknown
                            || val_ty == Ty::Unknown;
                        if !ok {
                            self.err(
                                *span,
                                format!("cannot apply '+=' to {target_ty:?} and {val_ty:?}"),
                            );
                        }
                    }
                    AssignOp::MinusEq | AssignOp::MulEq | AssignOp::DivEq | AssignOp::ModEq => {
                        let ok = (matches!(target_ty, Ty::Int | Ty::Float) && self.ty_compatible(&target_ty, &val_ty))
                            || target_ty == Ty::Unknown
                            || val_ty == Ty::Unknown;
                        if !ok {
                            self.err(
                                *span,
                                format!("compound assignment type mismatch: {target_ty:?} and {val_ty:?}"),
                            );
                        }
                    }
                    AssignOp::AmpEq | AssignOp::PipeEq | AssignOp::CaretEq
                    | AssignOp::ShlEq | AssignOp::ShrEq | AssignOp::UShrEq => {
                        let ok = (matches!(target_ty, Ty::Int | Ty::Unknown) && matches!(val_ty, Ty::Int | Ty::Unknown));
                        if !ok {
                            self.err(
                                *span,
                                format!("bitwise assignment expects int operands, got {target_ty:?} and {val_ty:?}"),
                            );
                        }
                    }
                }
            }
            Stmt::Return(expr, span) => {
                let expected = self.current_ret_ty.clone();
                if let Some(e) = expr {
                    let actual = self.check_expr(e);
                    if self.inferred_lambda_ret.is_none() && expected == Ty::Unknown {
                        self.inferred_lambda_ret = Some(actual.clone());
                    }
                    if matches!(expected, Ty::Unit) {
                        self.err(*span, "cannot return a value from function returning unit");
                    } else if !self.ty_compatible(&expected, &actual) {
                        self.err(
                            *span,
                            format!("return type mismatch: expected {expected:?}, got {actual:?}"),
                        );
                    }
                } else if !matches!(expected, Ty::Unit | Ty::Unknown)
                    && !matches!(&expected, Ty::Fallible(inner) if **inner == Ty::Unit)
                {
                    self.err(
                        *span,
                        format!("missing return value: expected {expected:?}"),
                    );
                }
            }
            Stmt::Fail(expr, span) => {
                if !self.current_ret_fallible {
                    self.err(*span, "'fail' is only allowed in functions returning '!' or 'T!'");
                }
                let mt = self.check_expr(expr);
                if !self.ty_compatible(&Ty::Str, &mt) {
                    self.err(*span, format!("'fail' expects str message, got {mt:?}"));
                }
            }
            Stmt::Break(span) | Stmt::Continue(span) => {
                if self.loop_depth == 0 {
                    self.err(*span, "'break'/'continue' is only allowed inside a loop");
                }
            }
            Stmt::Defer(e, _) => {
                self.check_expr(e);
            }
            Stmt::Arena(body, _) => {
                self.push_scope();
                for s in body {
                    self.check_stmt(s);
                }
                self.pop_scope();
            }
            Stmt::If { cond, then_body, else_body, .. } => {
                self.check_expr(cond);
                self.push_scope();
                for s in then_body {
                    self.check_stmt(s);
                }
                self.pop_scope();
                if let Some(eb) = else_body {
                    self.push_scope();
                    for s in eb {
                        self.check_stmt(s);
                    }
                    self.pop_scope();
                }
            }
            Stmt::IfLet { name, expr, then_body, else_body, span } => {
                let expr_ty = self.check_expr(expr);
                let inner_ty = match expr_ty {
                    Ty::Optional(inner) => *inner,
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.err(
                            *span,
                            format!("'if let' expects an optional value (T?), got {other:?}"),
                        );
                        Ty::Unknown
                    }
                };
                self.push_scope();
                self.define(name.clone(), inner_ty, false);
                for s in then_body {
                    self.check_stmt(s);
                }
                self.pop_scope();
                if let Some(eb) = else_body {
                    self.push_scope();
                    for s in eb {
                        self.check_stmt(s);
                    }
                    self.pop_scope();
                }
            }
            Stmt::ForWhile { cond, body, .. } => {
                self.check_expr(cond);
                self.push_scope();
                self.loop_depth += 1;
                for s in body {
                    self.check_stmt(s);
                }
                self.loop_depth -= 1;
                self.pop_scope();
            }
            Stmt::ForIn { key_var, var_name, iter, body, span } => {
                let iter_ty = self.check_expr(iter);
                let (k_ty_opt, elem_ty) = if let Some(_) = key_var {
                    match iter_ty {
                        Ty::Array(inner) => (Some(Ty::Int), *inner),
                        Ty::Bytes => (Some(Ty::Int), Ty::Int),
                        Ty::Map(k, v) => (Some(*k), *v),
                        Ty::Unknown => (Some(Ty::Unknown), Ty::Unknown),
                        other => {
                            self.err(
                                *span,
                                format!("two-variable 'for k, v in ...' requires an array, Bytes, or Map, got {other:?}"),
                            );
                            (Some(Ty::Unknown), Ty::Unknown)
                        }
                    }
                } else {
                    let elem = match iter_ty {
                        Ty::Array(inner) => *inner,
                        Ty::Bytes => Ty::Int,
                        Ty::Set(inner) => *inner,
                        Ty::Map(k, _) => *k,
                        Ty::Unknown => Ty::Unknown,
                        other => {
                            self.err(
                                *span,
                                format!("cannot iterate over value of type {other:?} (expected Array, Bytes, Set, Map, or range)"),
                            );
                            Ty::Unknown
                        }
                    };
                    (None, elem)
                };
                let pushed_col = if let Expr::Ident(name, _) = iter {
                    self.iterated_collections.push(name.clone());
                    true
                } else {
                    false
                };
                self.push_scope();
                if let (Some(kv), Some(kt)) = (key_var, k_ty_opt) {
                    self.define(kv.clone(), kt, false);
                }
                self.define(var_name.clone(), elem_ty, false);
                self.loop_depth += 1;
                for s in body {
                    self.check_stmt(s);
                }
                self.loop_depth -= 1;
                self.pop_scope();
                if pushed_col {
                    self.iterated_collections.pop();
                }
            }
            Stmt::Expr(e, _) => {
                self.check_expr(e);
            }
        }
    }

    fn check_assign_target(&mut self, target: &Expr, span: Span) -> Ty {
        match target {
            Expr::Ident(name, _) => {
                if let Some((is_var, ty)) = self.lookup(name).map(|i| (i.is_var, i.ty.clone())) {
                    if !is_var {
                        self.err(span, format!("cannot assign to immutable 'let' variable '{name}'"));
                    }
                    if let (Some(base), Some(idx)) = (self.lambda_bases.last().copied(), self.lookup_scope_index(name)) {
                        if idx < base {
                            self.err(
                                span,
                                format!("cannot assign to captured variable '{name}' (closures capture by value)"),
                            );
                        }
                    }
                    return ty;
                }
                if let Some(cls_name) = self.current_class.clone() {
                    if let Some((fty, _, is_var)) = self
                        .classes
                        .get(&cls_name)
                        .and_then(|c| c.fields.get(name).cloned())
                    {
                        if !self.current_fn_is_var {
                            self.err(
                                span,
                                format!("cannot mutate field '{name}' in non-'var fun' method"),
                            );
                        }
                        if !is_var {
                            self.err(
                                span,
                                format!("cannot mutate immutable 'let' field '{name}'"),
                            );
                        }
                        return fty;
                    }
                }
                Ty::Unknown
            }
            Expr::Field { object, field, .. } => {
                let obj_ty = self.check_expr(object);
                if let Expr::Ident(name, _) = object.as_ref() {
                    if name == "self" && !self.current_fn_is_var {
                        self.err(
                            span,
                            format!("cannot mutate field '{field}' in non-'var fun' method"),
                        );
                    } else if let Some(info) = self.lookup(name) {
                        if !info.is_var {
                            self.err(
                                span,
                                format!("cannot mutate field '{field}' on immutable 'let' variable '{name}'"),
                            );
                        }
                    }
                }
                if let Ty::Class(cls_name) = obj_ty {
                    let field_info = self
                        .classes
                        .get(&cls_name)
                        .and_then(|cls| cls.fields.get(field).cloned());
                    if let Some((fty, is_pub, is_var)) = field_info {
                        if !is_pub && self.current_class.as_deref() != Some(cls_name.as_str()) {
                            self.err(
                                span,
                                format!("field '{field}' of class '{cls_name}' is private"),
                            );
                        }
                        if !is_var {
                            self.err(
                                span,
                                format!("cannot mutate immutable 'let' field '{field}'"),
                            );
                        }
                        return fty;
                    }
                }
                Ty::Unknown
            }
            Expr::Index { object, index, .. } => {
                let obj_ty = self.check_expr(object);
                if let Expr::Ident(name, _) = object.as_ref() {
                    if self.iterated_collections.contains(name) {
                        self.err(
                            span,
                            format!("cannot directly mutate collection '{name}' while iterating over it in 'for'"),
                        );
                    }
                }
                self.check_expr(index);
                match obj_ty {
                    Ty::Array(inner) => *inner,
                    Ty::Bytes => Ty::Int,
                    _ => Ty::Unknown,
                }
            }
            _ => self.check_expr(target),
        }
    }

    fn check_expr(&mut self, expr: &Expr) -> Ty {
        match expr {
            Expr::Int(_, _) => Ty::Int,
            Expr::Float(_, _) => Ty::Float,
            Expr::Bool(_, _) => Ty::Bool,
            Expr::Null(_) => Ty::Optional(Box::new(Ty::Unknown)),
            Expr::Str(_, _) => Ty::Str,
            Expr::InterpStr(segs, _) => {
                for seg in segs {
                    if let InterpSegment::Expr { expr, .. } = seg {
                        self.check_expr(expr);
                    }
                }
                Ty::Str
            }
            Expr::Ident(name, span) => {
                if let Some(info) = self.lookup(name) {
                    info.ty.clone()
                } else if let Some(fty) = self
                    .current_class
                    .as_ref()
                    .and_then(|cls| self.classes.get(cls))
                    .and_then(|c| c.fields.get(name))
                    .map(|(ty, _, _)| ty.clone())
                {
                    fty
                } else if let Some(ct) = self.consts.get(name) {
                    ct.clone()
                } else if self.fns.contains_key(name)
                    || self.class_names.contains(name)
                    || self.enum_names.contains(name)
                    || matches!(
                        name.as_str(),
                        "print"
                            | "println"
                            | "eprint"
                            | "assert"
                            | "parseInt"
                            | "parseFloat"
                            | "int"
                            | "float"
                            | "str"
                            | "format"
                            | "openFile"
                            | "Bytes"
                            | "Path"
                            | "File"
                            | "spawn"
                            | "join"
                            | "json"
                            | "toml"
                            | "csv"
                            | "fs"
                            | "io"
                            | "sys"
                            | "math"
                            | "time"
                            | "rand"
                            | "path"
                            | "ffi"
                            | "Map"
                            | "Channel"
                            | "self"
                    )
                    || (self.allow_internal_builtins && name == "gc")
                {
                    Ty::Unknown
                } else {
                    let mut cands: Vec<&str> = Vec::new();
                    for scope in self.scopes.iter().rev() {
                        for k in scope.keys() {
                            cands.push(k.as_str());
                        }
                    }
                    for k in self.fns.keys() {
                        cands.push(k.as_str());
                    }
                    for k in self.classes.keys() {
                        cands.push(k.as_str());
                    }
                    for k in self.enums.keys() {
                        cands.push(k.as_str());
                    }
                    for k in self.traits.keys() {
                        cands.push(k.as_str());
                    }
                    if let Some(sug) = Self::did_you_mean(name, cands) {
                        self.err(*span, format!("undefined identifier '{name}' (did you mean '{sug}'?)"));
                    } else {
                        self.err(*span, format!("undefined identifier '{name}'"));
                    }
                    Ty::Unknown
                }
            }
            Expr::EnumShorthand(_, _) => Ty::Unknown,
            Expr::Array(elems, span) => {
                let mut elem_ty = Ty::Unknown;
                for e in elems {
                    let t = self.check_expr(e);
                    if elem_ty == Ty::Unknown {
                        elem_ty = t;
                    } else if !self.ty_compatible(&elem_ty, &t) && !self.ty_compatible(&t, &elem_ty) {
                        self.err(*span, format!("array element type mismatch: {elem_ty:?} and {t:?}"));
                    }
                }
                Ty::Array(Box::new(elem_ty))
            }
            Expr::Set(elems, span) => {
                let mut elem_ty = Ty::Unknown;
                for e in elems {
                    let t = self.check_expr(e);
                    if elem_ty == Ty::Unknown {
                        elem_ty = t;
                    } else if !self.ty_compatible(&elem_ty, &t) {
                        self.err(*span, format!("set element type mismatch: {elem_ty:?} and {t:?}"));
                    }
                }
                if !matches!(elem_ty, Ty::Unknown) && !self.is_valid_set_elem_ty(&elem_ty) {
                    self.err(
                        *span,
                        format!(
                            "unsupported Set element type: {:?} (allowed: int, float, str, class)",
                            elem_ty
                        ),
                    );
                }
                Ty::Set(Box::new(elem_ty))
            }
            Expr::Map(entries, span) => {
                let mut key_ty = Ty::Unknown;
                let mut val_ty = Ty::Unknown;
                for (k, v) in entries {
                    let kt = self.check_expr(k);
                    let vt = self.check_expr(v);
                    if !matches!(kt, Ty::Int | Ty::Str | Ty::Unknown) {
                        self.err(
                            k.span(),
                            format!("map key must be int or str, got {kt:?}"),
                        );
                    }
                    if key_ty == Ty::Unknown {
                        key_ty = kt;
                    } else if kt != Ty::Unknown && !self.ty_compatible(&key_ty, &kt) {
                        self.err(*span, format!("map key type mismatch: {key_ty:?} and {kt:?}"));
                    }
                    if val_ty == Ty::Unknown {
                        val_ty = vt;
                    } else if vt != Ty::Unknown && !self.ty_compatible(&val_ty, &vt) {
                        self.err(*span, format!("map value type mismatch: {val_ty:?} and {vt:?}"));
                    }
                }
                if !matches!(val_ty, Ty::Unknown) {
                    let map_ty = Ty::Map(Box::new(key_ty.clone()), Box::new(val_ty.clone()));
                    self.validate_ty(&map_ty, *span);
                }
                Ty::Map(Box::new(key_ty), Box::new(val_ty))
            }
            Expr::New { class_name, args, span } => {
                let arg_tys: Vec<Ty> = args.iter().map(|a| self.check_expr(&a.value)).collect();
                if class_name == "Path" {
                    if args.len() != 1 {
                        self.err(*span, format!("Path constructor expects 1 argument, got {}", args.len()));
                    } else if !self.ty_compatible(&Ty::Str, &arg_tys[0]) {
                        self.err(*span, format!("Path constructor expects str, got {:?}", arg_tys[0]));
                    }
                    return Ty::Path;
                }
                if !self.class_names.contains(class_name) {
                    self.err(*span, format!("unknown class '{class_name}'"));
                } else if let Some((min_req, total)) = self.class_header_counts.get(class_name).copied() {
                    if args.len() < min_req || args.len() > total {
                        self.err(
                            *span,
                            format!(
                                "class '{class_name}' constructor expects {min_req}..={total} argument(s), got {}",
                                args.len()
                            ),
                        );
                    } else if let Some(header_params) =
                        self.classes.get(class_name).map(|c| c.header_params.clone())
                    {
                        let mut pos = 0usize;
                        let mut seen = vec![false; header_params.len()];
                        for (a, at) in args.iter().zip(arg_tys.iter()) {
                            let idx = if let Some(aname) = &a.name {
                                match header_params.iter().position(|(pname, _, _)| pname == aname) {
                                    Some(i) => i,
                                    None => {
                                        self.err(
                                            *span,
                                            format!(
                                                "unknown named argument '{aname}' for class '{class_name}' constructor"
                                            ),
                                        );
                                        continue;
                                    }
                                }
                            } else {
                                while pos < header_params.len() && seen[pos] {
                                    pos += 1;
                                }
                                if pos >= header_params.len() {
                                    continue;
                                }
                                pos
                            };
                            if seen[idx] {
                                self.err(
                                    *span,
                                    format!(
                                        "duplicate argument for field '{}' of class '{class_name}'",
                                        header_params[idx].0
                                    ),
                                );
                                continue;
                            }
                            seen[idx] = true;
                            let (pname, pt, _) = &header_params[idx];
                            if !self.ty_compatible(pt, at) {
                                self.err(
                                    *span,
                                    format!(
                                        "constructor argument '{pname}' of class '{class_name}' expects {pt:?}, got {at:?}"
                                    ),
                                );
                            }
                        }
                    }
                }
                Ty::Class(class_name.clone())
            }
            Expr::Field { object, field, span } => {
                let obj_ty = self.check_expr(object);
                if let Ty::Class(cls_name) = obj_ty {
                    let field_info = self
                        .classes
                        .get(&cls_name)
                        .and_then(|cls| cls.fields.get(field).cloned());
                    if let Some((fty, is_pub, _)) = field_info {
                        // §3a rule 5: class-level privacy.
                        if !is_pub && self.current_class.as_deref() != Some(cls_name.as_str()) {
                            self.err(
                                *span,
                                format!("field '{field}' of class '{cls_name}' is private"),
                            );
                        }
                        return fty;
                    }
                }
                Ty::Unknown
            }
            Expr::Call { callee, type_args, args, span, .. } => {
                // Inline collection lambdas: `.filter/.map/.forEach/.any/.all/.find/.count/.reduce`.
                if let Expr::Field { object, field, .. } = callee.as_ref() {
                    if (field == "sort" || field == "sorted")
                        && args.len() == 1
                        && matches!(&args[0].value, Expr::Lambda { .. })
                    {
                        let obj_ty = self.check_expr(object);
                        let elem_ty = match &obj_ty {
                            Ty::Array(inner) => (**inner).clone(),
                            Ty::Unknown => Ty::Unknown,
                            other => {
                                self.err(
                                    *span,
                                    format!("'.{field}' expects an array receiver, got {other:?}"),
                                );
                                Ty::Unknown
                            }
                        };
                        if let Expr::Lambda { params, ret, body, is_expr, span: lspan, .. } = &args[0].value {
                            if params.len() != 2 {
                                self.err(
                                    *lspan,
                                    format!("'.{field}' comparator must take exactly 2 parameters, got {}", params.len()),
                                );
                            }
                            let p0_ty = params
                                .first()
                                .and_then(|p| p.ty.as_ref())
                                .map(|te| Ty::from_type_expr(te, &self.enum_names, &self.class_names, &self.trait_names))
                                .unwrap_or_else(|| elem_ty.clone());
                            let p1_ty = params
                                .get(1)
                                .and_then(|p| p.ty.as_ref())
                                .map(|te| Ty::from_type_expr(te, &self.enum_names, &self.class_names, &self.trait_names))
                                .unwrap_or_else(|| elem_ty.clone());
                            let prev_ret_fallible = self.current_ret_fallible;
                            let prev_ret_ty = self.current_ret_ty.clone();
                            let prev_inferred = self.inferred_lambda_ret.take();
                            let prev_loop_depth = std::mem::replace(&mut self.loop_depth, 0);
                            let explicit_ret = ret.as_ref().map(|rt| {
                                Ty::from_type_expr(rt, &self.enum_names, &self.class_names, &self.trait_names)
                            });
                            self.current_ret_fallible = false;
                            self.current_ret_ty = explicit_ret.clone().unwrap_or(Ty::Int);
                            self.push_scope();
                            if let Some(p) = params.first() {
                                self.define(p.name.clone(), p0_ty, false);
                            }
                            if let Some(p) = params.get(1) {
                                self.define(p.name.clone(), p1_ty, false);
                            }
                            let mut expr_res = Ty::Int;
                            for (i, s) in body.iter().enumerate() {
                                if *is_expr && i + 1 == body.len() {
                                    if let Stmt::Expr(e, _) = s {
                                        expr_res = self.check_expr(e);
                                        continue;
                                    }
                                }
                                self.check_stmt(s);
                            }
                            self.pop_scope();
                            self.loop_depth = prev_loop_depth;
                            let inferred = self.inferred_lambda_ret.take();
                            self.inferred_lambda_ret = prev_inferred;
                            self.current_ret_fallible = prev_ret_fallible;
                            self.current_ret_ty = prev_ret_ty;
                            let r_ty = if *is_expr {
                                expr_res
                            } else if let Some(t) = explicit_ret {
                                t
                            } else {
                                inferred.unwrap_or(Ty::Int)
                            };
                            if !self.ty_compatible(&Ty::Int, &r_ty) {
                                self.err(
                                    *lspan,
                                    format!("'.{field}' comparator must return int, got {r_ty:?}"),
                                );
                            }
                            return if field == "sorted" {
                                Ty::Array(Box::new(elem_ty))
                            } else {
                                Ty::Unit
                            };
                        }
                    }
                    if field == "reduce"
                        && args.len() == 2
                        && matches!(&args[1].value, Expr::Lambda { .. })
                    {
                        let obj_ty = self.check_expr(object);
                        let elem_ty = match &obj_ty {
                            Ty::Array(inner) => (**inner).clone(),
                            Ty::Unknown => Ty::Unknown,
                            other => {
                                self.err(
                                    *span,
                                    format!("'.reduce' expects an array receiver, got {other:?}"),
                                );
                                Ty::Unknown
                            }
                        };
                        let init_ty = self.check_expr(&args[0].value);
                        if let Expr::Lambda { params, ret, body, is_expr, span: lspan, .. } = &args[1].value {
                            if params.len() != 2 {
                                self.err(
                                    *lspan,
                                    format!("'.reduce' lambda must take exactly 2 parameters (acc, elem), got {}", params.len()),
                                );
                            }
                            let acc_ty = if let Some(p) = params.first() {
                                if let Some(te) = &p.ty {
                                    Ty::from_type_expr(te, &self.enum_names, &self.class_names, &self.trait_names)
                                } else {
                                    init_ty.clone()
                                }
                            } else {
                                init_ty.clone()
                            };
                            let el_ty = if let Some(p) = params.get(1) {
                                if let Some(te) = &p.ty {
                                    Ty::from_type_expr(te, &self.enum_names, &self.class_names, &self.trait_names)
                                } else {
                                    elem_ty.clone()
                                }
                            } else {
                                elem_ty.clone()
                            };
                            let pushed_iter = if let Expr::Ident(name, _) = object.as_ref() {
                                self.iterated_collections.push(name.clone());
                                true
                            } else {
                                false
                            };
                            let prev_ret_fallible = self.current_ret_fallible;
                            let prev_ret_ty = self.current_ret_ty.clone();
                            let prev_inferred = self.inferred_lambda_ret.take();
                            let prev_loop_depth = std::mem::replace(&mut self.loop_depth, 0);
                            let explicit_ret = ret.as_ref().map(|rt| {
                                Ty::from_type_expr(rt, &self.enum_names, &self.class_names, &self.trait_names)
                            });
                            self.current_ret_fallible = false;
                            self.current_ret_ty = explicit_ret.clone().unwrap_or_else(|| init_ty.clone());
                            self.push_scope();
                            if let Some(p) = params.first() {
                                self.define(p.name.clone(), acc_ty.clone(), false);
                            }
                            if let Some(p) = params.get(1) {
                                self.define(p.name.clone(), el_ty, false);
                            }
                            let mut expr_res = init_ty.clone();
                            for (i, s) in body.iter().enumerate() {
                                if *is_expr && i + 1 == body.len() {
                                    if let Stmt::Expr(e, _) = s {
                                        expr_res = self.check_expr(e);
                                        continue;
                                    }
                                }
                                self.check_stmt(s);
                            }
                            self.pop_scope();
                            self.loop_depth = prev_loop_depth;
                            let inferred = self.inferred_lambda_ret.take();
                            self.inferred_lambda_ret = prev_inferred;
                            self.current_ret_fallible = prev_ret_fallible;
                            self.current_ret_ty = prev_ret_ty;
                            if pushed_iter {
                                self.iterated_collections.pop();
                            }
                            let r_ty = if *is_expr {
                                expr_res
                            } else if let Some(t) = explicit_ret {
                                t
                            } else {
                                inferred.unwrap_or(init_ty.clone())
                            };
                            if !self.ty_compatible(&init_ty, &r_ty) {
                                self.err(
                                    *lspan,
                                    format!("'.reduce' lambda must return accumulator type {init_ty:?}, got {r_ty:?}"),
                                );
                            }
                            return init_ty;
                        }
                    }
                    if matches!(field.as_str(), "filter" | "map" | "parMap" | "forEach" | "any" | "all" | "find" | "count")
                        && args.len() == 1
                        && matches!(&args[0].value, Expr::Lambda { .. })
                    {
                        let obj_ty = self.check_expr(object);
                        let elem_ty = match &obj_ty {
                            Ty::Array(inner) => (**inner).clone(),
                            Ty::Unknown => Ty::Unknown,
                            other => {
                                self.err(
                                    *span,
                                    format!("'.{field}' expects an array receiver, got {other:?}"),
                                );
                                Ty::Unknown
                            }
                        };
                        if let Expr::Lambda {
                            params,
                            ret,
                            body,
                            is_expr,
                            span: lspan,
                            ..
                        } = &args[0].value
                        {
                            if field == "parMap" {
                                let mut vis = HashSet::new();
                                if elem_ty != Ty::Unknown && !self.is_sendable(&elem_ty, &mut vis) {
                                    self.err(
                                        *span,
                                        format!("'.parMap' element type must be sendable, got {elem_ty:?}"),
                                    );
                                }
                                for name in crate::ast::lambda_free_vars(params, body) {
                                    if let Some(info) = self.lookup(&name) {
                                        if info.is_var {
                                            self.err(
                                                *lspan,
                                                format!("cannot capture mutable 'var' variable '{name}' in '.parMap'"),
                                            );
                                            continue;
                                        }
                                        let mut v = HashSet::new();
                                        if !self.is_sendable(&info.ty, &mut v) {
                                            self.err(
                                                *lspan,
                                                format!("cannot capture non-sendable variable '{name}' of type {:?} in '.parMap'", info.ty),
                                            );
                                        }
                                    } else if let Some(cls) = &self.current_class {
                                        if self
                                            .classes
                                            .get(cls)
                                            .map(|c| c.fields.contains_key(&name))
                                            .unwrap_or(false)
                                            && !self.class_is_sendable(cls)
                                        {
                                            self.err(
                                                *lspan,
                                                format!("cannot capture field '{name}' of non-sendable class '{cls}' in '.parMap'"),
                                            );
                                        }
                                    }
                                }
                            }
                            if params.len() != 1 {
                                self.err(
                                    *lspan,
                                    format!("'.{field}' lambda must take exactly 1 parameter, got {}", params.len()),
                                );
                            }
                            let p_ty = if let Some(p) = params.first() {
                                if let Some(te) = &p.ty {
                                    let explicit = Ty::from_type_expr(
                                        te,
                                        &self.enum_names,
                                        &self.class_names,
                                        &self.trait_names,
                                    );
                                    if !self.ty_compatible(&elem_ty, &explicit) {
                                        self.err(
                                            p.span,
                                            format!("lambda parameter '{}' type mismatch: expected {elem_ty:?}, got {explicit:?}", p.name),
                                        );
                                    }
                                    explicit
                                } else {
                                    elem_ty.clone()
                                }
                            } else {
                                elem_ty.clone()
                            };
                            let pushed_iter = if let Expr::Ident(name, _) = object.as_ref() {
                                self.iterated_collections.push(name.clone());
                                true
                            } else {
                                false
                            };
                            let prev_ret_fallible = self.current_ret_fallible;
                            let prev_ret_ty = self.current_ret_ty.clone();
                            let prev_inferred = self.inferred_lambda_ret.take();
                            let prev_loop_depth = std::mem::replace(&mut self.loop_depth, 0);
                            let explicit_ret = ret.as_ref().map(|rt| {
                                Ty::from_type_expr(
                                    rt,
                                    &self.enum_names,
                                    &self.class_names,
                                    &self.trait_names,
                                )
                            });
                            self.current_ret_fallible = false;
                            self.current_ret_ty = match (&explicit_ret, field.as_str()) {
                                (Some(t), _) => t.clone(),
                                (None, "filter" | "any" | "all" | "find" | "count") => Ty::Bool,
                                (None, "forEach") => Ty::Unit,
                                (None, _) => Ty::Unknown,
                            };
                            self.push_scope();
                            if let Some(p) = params.first() {
                                self.define(p.name.clone(), p_ty, false);
                            }
                            let mut expr_res = Ty::Unit;
                            for (i, s) in body.iter().enumerate() {
                                if *is_expr && i + 1 == body.len() {
                                    if let Stmt::Expr(e, _) = s {
                                        expr_res = self.check_expr(e);
                                        continue;
                                    }
                                }
                                self.check_stmt(s);
                            }
                            self.pop_scope();
                            self.loop_depth = prev_loop_depth;
                            let inferred = self.inferred_lambda_ret.take();
                            self.inferred_lambda_ret = prev_inferred;
                            self.current_ret_fallible = prev_ret_fallible;
                            self.current_ret_ty = prev_ret_ty;
                            if pushed_iter {
                                self.iterated_collections.pop();
                            }
                            let r_ty = if *is_expr {
                                expr_res
                            } else if let Some(t) = explicit_ret {
                                t
                            } else {
                                inferred.unwrap_or(Ty::Unit)
                            };
                            return match field.as_str() {
                                "filter" => {
                                    if !self.ty_compatible(&Ty::Bool, &r_ty) {
                                        self.err(
                                            *lspan,
                                            format!("'.filter' predicate must return bool, got {r_ty:?}"),
                                        );
                                    }
                                    Ty::Array(Box::new(elem_ty))
                                }
                                "any" | "all" => {
                                    if !self.ty_compatible(&Ty::Bool, &r_ty) {
                                        self.err(
                                            *lspan,
                                            format!("'.{field}' predicate must return bool, got {r_ty:?}"),
                                        );
                                    }
                                    Ty::Bool
                                }
                                "count" => {
                                    if !self.ty_compatible(&Ty::Bool, &r_ty) {
                                        self.err(
                                            *lspan,
                                            format!("'.count' predicate must return bool, got {r_ty:?}"),
                                        );
                                    }
                                    Ty::Int
                                }
                                "find" => {
                                    if !self.ty_compatible(&Ty::Bool, &r_ty) {
                                        self.err(
                                            *lspan,
                                            format!("'.find' predicate must return bool, got {r_ty:?}"),
                                        );
                                    }
                                    Ty::Optional(Box::new(elem_ty))
                                }
                                "map" => Ty::Array(Box::new(r_ty)),
                                "parMap" => {
                                    if !matches!(
                                        r_ty,
                                        Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Enum(_) | Ty::Unknown
                                    ) {
                                        self.err(
                                            *lspan,
                                            format!("'.parMap' return type must be int, float, bool, str, or enum, got {r_ty:?}"),
                                        );
                                    }
                                    Ty::Array(Box::new(r_ty))
                                }
                                _ => Ty::Unit,
                            };
                        }
                    }
                }
                // `fs.forEachLine(path, line => ...)`: the lambda parameter type is
                // known from the builtin signature (`str`), so it may be omitted.
                if let Expr::Field { object, field, .. } = callee.as_ref() {
                    if field == "forEachLine" {
                        if let Expr::Ident(mod_name, _) = object.as_ref() {
                            if mod_name == "fs" && self.lookup("fs").is_none() && args.len() == 2 {
                                let path_ty = self.check_expr(&args[0].value);
                                if !matches!(path_ty, Ty::Str | Ty::Path | Ty::Unknown) {
                                    self.err(
                                        *span,
                                        format!("'fs.forEachLine' argument 1 must be str or Path, got {path_ty:?}"),
                                    );
                                }
                                let prev_expected = self.expected_lambda_param.take();
                                self.expected_lambda_param = Some(Ty::Str);
                                self.check_expr(&args[1].value);
                                self.expected_lambda_param = prev_expected;
                                match &args[1].value {
                                    Expr::Lambda { params, span: lspan, .. } => {
                                        if params.len() != 1 {
                                            self.err(
                                                *lspan,
                                                format!("'fs.forEachLine' lambda must take exactly 1 parameter, got {}", params.len()),
                                            );
                                        }
                                    }
                                    _ => {
                                        self.err(
                                            *span,
                                            "'fs.forEachLine' expects a lambda callback, e.g. fs.forEachLine(path, line => { ... })",
                                        );
                                    }
                                }
                                return Ty::Fallible(Box::new(Ty::Unit));
                            }
                        }
                    }
                }
                let arg_tys: Vec<Ty> = args.iter().map(|a| self.check_expr(&a.value)).collect();
                if let Expr::Field { object, field, .. } = callee.as_ref() {
                    if let Expr::Ident(mod_name, _) = object.as_ref() {
                        if self.lookup(mod_name).is_none() {
                        if mod_name == "json" && field == "write" {
                            if args.len() >= 2 {
                                return Ty::Fallible(Box::new(Ty::Unit));
                            }
                            return Ty::Fallible(Box::new(Ty::Str));
                        }
                        if mod_name == "csv" && field == "write" {
                            return Ty::Fallible(Box::new(Ty::Str));
                        }
                        if (mod_name == "json" || mod_name == "toml") && field == "read" {
                            if let Some(te) = type_args.first() {
                                let inner = Ty::from_type_expr(te, &self.enum_names, &self.class_names, &self.trait_names);
                                return Ty::Fallible(Box::new(inner));
                            }
                            return Ty::Fallible(Box::new(Ty::Unknown));
                        }
                        if mod_name == "csv" && field == "read" {
                            if let Some(te) = type_args.first() {
                                let inner = Ty::from_type_expr(te, &self.enum_names, &self.class_names, &self.trait_names);
                                return Ty::Fallible(Box::new(Ty::Array(Box::new(inner))));
                            }
                            return Ty::Fallible(Box::new(Ty::Array(Box::new(Ty::Unknown))));
                        }
                        if mod_name == "fs" {
                            let check_arity = |this: &mut Self, n: usize| {
                                if args.len() != n {
                                    this.err(*span, format!("'fs.{field}' expects {n} argument(s), got {}", args.len()));
                                }
                            };
                            let check_path = |this: &mut Self, i: usize| {
                                if let Some(t) = arg_tys.get(i) {
                                    if !matches!(t, Ty::Str | Ty::Path | Ty::Unknown) {
                                        this.err(*span, format!("'fs.{field}' argument {} must be str or Path, got {t:?}", i + 1));
                                    }
                                }
                            };
                            let check_str = |this: &mut Self, i: usize| {
                                if let Some(t) = arg_tys.get(i) {
                                    if !this.ty_compatible(&Ty::Str, t) {
                                        this.err(*span, format!("'fs.{field}' argument {} must be str, got {t:?}", i + 1));
                                    }
                                }
                            };
                            return match field.as_str() {
                                "read" | "readText" => { check_arity(self, 1); check_path(self, 0); Ty::Fallible(Box::new(Ty::Str)) }
                                "readBytes" => { check_arity(self, 1); check_path(self, 0); Ty::Fallible(Box::new(Ty::Array(Box::new(Ty::Int)))) }
                                "readRaw" => { check_arity(self, 1); check_path(self, 0); Ty::Fallible(Box::new(Ty::Str)) }
                                "writeBytes" | "writeInts" => {
                                    check_arity(self, 2);
                                    check_path(self, 0);
                                    if let Some(t) = arg_tys.get(1) {
                                        if !self.ty_compatible(&Ty::Array(Box::new(Ty::Int)), t) {
                                            self.err(*span, format!("'fs.{field}' argument 2 must be [int], got {t:?}"));
                                        }
                                    }
                                    Ty::Fallible(Box::new(Ty::Unit))
                                }
                                "write" | "writeText" | "append" | "appendText" => { check_arity(self, 2); check_path(self, 0); check_str(self, 1); Ty::Fallible(Box::new(Ty::Unit)) }
                                "copy" | "rename" => { check_arity(self, 2); check_path(self, 0); check_path(self, 1); Ty::Fallible(Box::new(Ty::Unit)) }
                                "remove" | "removeAll" | "mkdir" => { check_arity(self, 1); check_path(self, 0); Ty::Fallible(Box::new(Ty::Unit)) }
                                "exists" | "isDir" | "isFile" => { check_arity(self, 1); check_path(self, 0); Ty::Bool }
                                "forEachLine" => {
                                    check_arity(self, 2);
                                    check_path(self, 0);
                                    if let Expr::Lambda { params, .. } = &args[1].value {
                                        for (pi, p) in params.iter().enumerate() {
                                            if let Some(te) = &p.ty {
                                                let t = Ty::from_type_expr(te, &self.enum_names, &self.class_names, &self.trait_names);
                                                if t != Ty::Str {
                                                    self.err(*span, format!("'fs.forEachLine' argument {} must be str, got {t:?}", pi + 1));
                                                }
                                            }
                                        }
                                    }
                                    Ty::Fallible(Box::new(Ty::Unit))
                                }
                                "size" => { check_arity(self, 1); check_path(self, 0); Ty::Fallible(Box::new(Ty::Int)) }
                                "listDir" => { check_arity(self, 1); check_path(self, 0); Ty::Fallible(Box::new(Ty::Array(Box::new(Ty::Str)))) }
                                "lines" => { check_arity(self, 1); check_path(self, 0); Ty::Fallible(Box::new(Ty::Array(Box::new(Ty::Str)))) }
                                _ => {
                                    const FS_FNS: &[&str] = &[
                                        "read", "readText", "readBytes", "readRaw", "write", "writeText",
                                        "append", "appendText", "writeBytes", "writeInts", "copy", "rename",
                                        "remove", "removeAll", "mkdir", "exists", "isDir", "isFile",
                                        "forEachLine", "size", "listDir", "lines",
                                    ];
                                    if let Some(sug) = Self::did_you_mean(field, FS_FNS.iter().copied()) {
                                        self.err(*span, format!("unknown fs function '{field}' (did you mean '{sug}'?)"));
                                    } else {
                                        self.err(*span, format!("unknown fs function '{field}'"));
                                    }
                                    Ty::Unknown
                                }
                            };
                        }
                        if mod_name == "sys" {
                            return match field.as_str() {
                                "args" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'sys.args' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Array(Box::new(Ty::Str))
                                }
                                "env" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'sys.env' expects 1 argument, got {}", args.len()));
                                    } else if !self.ty_compatible(&Ty::Str, &arg_tys[0]) {
                                        self.err(*span, format!("'sys.env' argument must be str, got {:?}", arg_tys[0]));
                                    }
                                    Ty::Optional(Box::new(Ty::Str))
                                }
                                "exit" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'sys.exit' expects 1 argument, got {}", args.len()));
                                    } else if !self.ty_compatible(&Ty::Int, &arg_tys[0]) {
                                        self.err(*span, format!("'sys.exit' argument must be int, got {:?}", arg_tys[0]));
                                    }
                                    Ty::Unit
                                }
                                "cwd" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'sys.cwd' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Fallible(Box::new(Ty::Str))
                                }
                                "chdir" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'sys.chdir' expects 1 argument, got {}", args.len()));
                                    } else if !matches!(arg_tys[0], Ty::Str | Ty::Path | Ty::Unknown) {
                                        self.err(*span, format!("'sys.chdir' argument must be str or Path, got {:?}", arg_tys[0]));
                                    }
                                    Ty::Fallible(Box::new(Ty::Unit))
                                }
                                "home" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'sys.home' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Optional(Box::new(Ty::Str))
                                }
                                "platform" | "arch" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'sys.{field}' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Str
                                }
                                "pid" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'sys.pid' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Int
                                }
                                "exec" | "capture" => {
                                    if args.len() != 2 {
                                        self.err(*span, format!("'sys.{field}' expects 2 arguments (cmd, args), got {}", args.len()));
                                    } else {
                                        if !self.ty_compatible(&Ty::Str, &arg_tys[0]) {
                                            self.err(*span, format!("'sys.{field}' cmd must be str, got {:?}", arg_tys[0]));
                                        }
                                        if !self.ty_compatible(&Ty::Array(Box::new(Ty::Str)), &arg_tys[1]) {
                                            self.err(*span, format!("'sys.{field}' args must be [str], got {:?}", arg_tys[1]));
                                        }
                                    }
                                    if field == "exec" {
                                        Ty::Fallible(Box::new(Ty::Int))
                                    } else {
                                        Ty::Fallible(Box::new(Ty::Str))
                                    }
                                }
                                _ => {
                                    self.err(*span, format!("unknown sys function '{field}'"));
                                    Ty::Unknown
                                }
                            };
                        }
                        if mod_name == "io" {
                            return match field.as_str() {
                                "readLine" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'io.readLine' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Optional(Box::new(Ty::Str))
                                }
                                "readAll" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'io.readAll' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Fallible(Box::new(Ty::Str))
                                }
                                "readBytes" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'io.readBytes' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Fallible(Box::new(Ty::Array(Box::new(Ty::Int))))
                                }
                                "write" | "writeln" | "ewrite" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'io.{field}' expects 1 argument, got {}", args.len()));
                                    } else if !self.ty_compatible(&Ty::Str, &arg_tys[0]) {
                                        self.err(*span, format!("'io.{field}' argument must be str, got {:?}", arg_tys[0]));
                                    }
                                    Ty::Unit
                                }
                                "writeBytes" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'io.writeBytes' expects 1 argument, got {}", args.len()));
                                    } else if !self.ty_compatible(&Ty::Array(Box::new(Ty::Int)), &arg_tys[0]) {
                                        self.err(*span, format!("'io.writeBytes' argument must be [int], got {:?}", arg_tys[0]));
                                    }
                                    Ty::Unit
                                }
                                "flush" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'io.flush' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Unit
                                }
                                _ => {
                                    self.err(*span, format!("unknown io function '{field}'"));
                                    Ty::Unknown
                                }
                            };
                        }
                        if mod_name == "time" {
                            return match field.as_str() {
                                "nowMs" | "nowSecs" | "monotonicNs" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'time.{field}' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Int
                                }
                                "sleepMs" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'time.sleepMs' expects 1 argument, got {}", args.len()));
                                    } else if !self.ty_compatible(&Ty::Int, &arg_tys[0]) {
                                        self.err(*span, format!("'time.sleepMs' argument must be int, got {:?}", arg_tys[0]));
                                    }
                                    Ty::Unit
                                }
                                _ => {
                                    self.err(*span, format!("unknown time function '{field}'"));
                                    Ty::Unknown
                                }
                            };
                        }
                        if mod_name == "rand" {
                            return match field.as_str() {
                                "seed" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'rand.seed' expects 1 argument, got {}", args.len()));
                                    } else if !self.ty_compatible(&Ty::Int, &arg_tys[0]) {
                                        self.err(*span, format!("'rand.seed' argument must be int, got {:?}", arg_tys[0]));
                                    }
                                    Ty::Unit
                                }
                                "int" => {
                                    if args.len() != 2 {
                                        self.err(*span, format!("'rand.int' expects 2 arguments (lo, hi), got {}", args.len()));
                                    } else {
                                        for (i, t) in arg_tys.iter().enumerate() {
                                            if !self.ty_compatible(&Ty::Int, t) {
                                                self.err(*span, format!("'rand.int' argument {} must be int, got {t:?}", i + 1));
                                            }
                                        }
                                    }
                                    Ty::Int
                                }
                                "float" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'rand.float' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Float
                                }
                                "bool" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'rand.bool' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Bool
                                }
                                _ => {
                                    self.err(*span, format!("unknown rand function '{field}'"));
                                    Ty::Unknown
                                }
                            };
                        }
                        if mod_name == "ffi" {
                            let check_arity = |this: &mut Self, n: usize| {
                                if args.len() != n {
                                    this.err(*span, format!("'ffi.{field}' expects {n} argument(s), got {}", args.len()));
                                }
                            };
                            let check_int = |this: &mut Self, i: usize| {
                                if let Some(t) = arg_tys.get(i) {
                                    if !this.ty_compatible(&Ty::Int, t) {
                                        this.err(*span, format!("'ffi.{field}' argument {} must be int, got {t:?}", i + 1));
                                    }
                                }
                            };
                            let check_num = |this: &mut Self, i: usize| {
                                if let Some(t) = arg_tys.get(i) {
                                    if !matches!(t, Ty::Int | Ty::Float | Ty::Unknown) {
                                        this.err(*span, format!("'ffi.{field}' argument {} must be float or int, got {t:?}", i + 1));
                                    }
                                }
                            };
                            let check_str = |this: &mut Self, i: usize| {
                                if let Some(t) = arg_tys.get(i) {
                                    if !this.ty_compatible(&Ty::Str, t) {
                                        this.err(*span, format!("'ffi.{field}' argument {} must be str, got {t:?}", i + 1));
                                    }
                                }
                            };
                            return match field.as_str() {
                                "alloc" => { check_arity(self, 1); check_int(self, 0); Ty::Int }
                                "free" => { check_arity(self, 1); check_int(self, 0); Ty::Unit }
                                "readU8" | "readI32" | "readU32" | "readI64" => {
                                    check_arity(self, 2); check_int(self, 0); check_int(self, 1); Ty::Int
                                }
                                "writeU8" | "writeI32" | "writeU32" | "writeI64" => {
                                    check_arity(self, 3); check_int(self, 0); check_int(self, 1); check_int(self, 2); Ty::Unit
                                }
                                "readF32" | "readF64" => {
                                    check_arity(self, 2); check_int(self, 0); check_int(self, 1); Ty::Float
                                }
                                "writeF32" | "writeF64" => {
                                    check_arity(self, 3); check_int(self, 0); check_int(self, 1); check_num(self, 2); Ty::Unit
                                }
                                "readCStr" => { check_arity(self, 1); check_int(self, 0); Ty::Str }
                                "writeF64Buf" => {
                                    check_arity(self, 2); check_int(self, 0);
                                    if let Some(t) = arg_tys.get(1) {
                                        if !self.ty_compatible(&Ty::Array(Box::new(Ty::Float)), t) {
                                            self.err(*span, format!("'ffi.writeF64Buf' argument 2 must be [float], got {t:?}"));
                                        }
                                    }
                                    Ty::Unit
                                }
                                "readF64Buf" => { check_arity(self, 2); check_int(self, 0); check_int(self, 1); Ty::Array(Box::new(Ty::Float)) }
                                "writeU32Buf" => {
                                    check_arity(self, 2); check_int(self, 0);
                                    if let Some(t) = arg_tys.get(1) {
                                        if !self.ty_compatible(&Ty::Array(Box::new(Ty::Int)), t) {
                                            self.err(*span, format!("'ffi.writeU32Buf' argument 2 must be [int], got {t:?}"));
                                        }
                                    }
                                    Ty::Unit
                                }
                                "sym" => { check_arity(self, 2); check_str(self, 0); check_str(self, 1); Ty::Fallible(Box::new(Ty::Int)) }
                                _ => {
                                    self.err(*span, format!("unknown ffi function '{field}'"));
                                    Ty::Unknown
                                }
                            };
                        }
                        if mod_name == "Bytes" {
                            return match field.as_str() {
                                "new" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'Bytes.new' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Bytes
                                }
                                "withCap" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'Bytes.withCap' expects 1 argument, got {}", args.len()));
                                    } else if let Some(t) = arg_tys.first() {
                                        if !self.ty_compatible(&Ty::Int, t) {
                                            self.err(*span, format!("'Bytes.withCap' expects int capacity, got {t:?}"));
                                        }
                                    }
                                    Ty::Bytes
                                }
                                _ => {
                                    self.err(*span, format!("unknown Bytes constructor '{field}' (expected 'new' or 'withCap')"));
                                    Ty::Unknown
                                }
                            };
                        }
                        if mod_name == "path" {
                            let check_str = |this: &mut Self, i: usize| {
                                if let Some(t) = arg_tys.get(i) {
                                    if !matches!(t, Ty::Str | Ty::Path | Ty::Unknown) {
                                        this.err(*span, format!("'path.{field}' argument {} must be str or Path, got {t:?}", i + 1));
                                    }
                                }
                            };
                            return match field.as_str() {
                                "join" => {
                                    if args.len() != 2 {
                                        self.err(*span, format!("'path.join' expects 2 arguments, got {}", args.len()));
                                    } else {
                                        check_str(self, 0);
                                        check_str(self, 1);
                                    }
                                    Ty::Str
                                }
                                "dirname" | "basename" | "stem" | "ext" | "normalize" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'path.{field}' expects 1 argument, got {}", args.len()));
                                    } else {
                                        check_str(self, 0);
                                    }
                                    Ty::Str
                                }
                                "isAbs" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'path.isAbs' expects 1 argument, got {}", args.len()));
                                    } else {
                                        check_str(self, 0);
                                    }
                                    Ty::Bool
                                }
                                "abs" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'path.abs' expects 1 argument, got {}", args.len()));
                                    } else {
                                        check_str(self, 0);
                                    }
                                    Ty::Fallible(Box::new(Ty::Str))
                                }
                                _ => {
                                    const PATH_FNS: &[&str] = &[
                                        "join", "dirname", "basename", "stem", "ext", "normalize",
                                        "isAbs", "abs",
                                    ];
                                    if let Some(sug) = Self::did_you_mean(field, PATH_FNS.iter().copied()) {
                                        self.err(*span, format!("unknown path function '{field}' (did you mean '{sug}'?)"));
                                    } else {
                                        self.err(*span, format!("unknown path function '{field}'"));
                                    }
                                    Ty::Unknown
                                }
                            };
                        }
                        if mod_name == "math" {
                            let check_num = |this: &mut Self, i: usize| {
                                if let Some(t) = arg_tys.get(i) {
                                    if !matches!(t, Ty::Int | Ty::Float | Ty::Unknown) {
                                        this.err(*span, format!("'math.{field}' argument {} must be int or float, got {t:?}", i + 1));
                                    }
                                }
                            };
                            return match field.as_str() {
                                "pi" | "e" | "tau" => {
                                    if !args.is_empty() {
                                        self.err(*span, format!("'math.{field}' expects 0 arguments, got {}", args.len()));
                                    }
                                    Ty::Float
                                }
                                "abs" | "sign" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'math.{field}' expects 1 argument, got {}", args.len()));
                                    } else {
                                        check_num(self, 0);
                                    }
                                    arg_tys.first().cloned().unwrap_or(Ty::Float)
                                }
                                "min" | "max" => {
                                    if args.len() != 2 {
                                        self.err(*span, format!("'math.{field}' expects 2 arguments, got {}", args.len()));
                                    } else {
                                        check_num(self, 0);
                                        check_num(self, 1);
                                    }
                                    if arg_tys.iter().any(|t| *t == Ty::Float) {
                                        Ty::Float
                                    } else {
                                        arg_tys.first().cloned().unwrap_or(Ty::Int)
                                    }
                                }
                                "clamp" => {
                                    if args.len() != 3 {
                                        self.err(*span, format!("'math.clamp' expects 3 arguments, got {}", args.len()));
                                    } else {
                                        check_num(self, 0);
                                        check_num(self, 1);
                                        check_num(self, 2);
                                    }
                                    if arg_tys.iter().any(|t| *t == Ty::Float) {
                                        Ty::Float
                                    } else {
                                        arg_tys.first().cloned().unwrap_or(Ty::Int)
                                    }
                                }
                                "sqrt" | "floor" | "ceil" | "round" | "sin" | "cos"
                                | "tan" | "log" | "exp" | "log2" | "log10"
                                | "asin" | "acos" | "atan" | "trunc" | "deg" | "rad" => {
                                    if args.len() != 1 {
                                        self.err(*span, format!("'math.{field}' expects 1 argument, got {}", args.len()));
                                    } else {
                                        check_num(self, 0);
                                    }
                                    Ty::Float
                                }
                                "pow" | "atan2" | "hypot" => {
                                    if args.len() != 2 {
                                        self.err(*span, format!("'math.{field}' expects 2 arguments, got {}", args.len()));
                                    } else {
                                        check_num(self, 0);
                                        check_num(self, 1);
                                    }
                                    Ty::Float
                                }
                                _ => {
                                    const MATH_FNS: &[&str] = &[
                                        "abs", "min", "max", "clamp", "sqrt", "floor", "ceil",
                                        "round", "sin", "cos", "tan", "log", "exp", "log2",
                                        "log10", "asin", "acos", "atan", "trunc", "deg", "rad",
                                        "pow", "atan2", "hypot", "PI", "E", "TAU", "INF", "NAN",
                                    ];
                                    if let Some(sug) = Self::did_you_mean(field, MATH_FNS.iter().copied()) {
                                        self.err(*span, format!("unknown math function '{field}' (did you mean '{sug}'?)"));
                                    } else {
                                        self.err(*span, format!("unknown math function '{field}'"));
                                    }
                                    Ty::Unknown
                                }
                            };
                        }
                        }
                    }
                    let obj_ty = self.check_expr(object);
                    if matches!(&obj_ty, Ty::Path) {
                        return match field.as_str() {
                            "exists" => Ty::Bool,
                            "readText" => Ty::Fallible(Box::new(Ty::Str)),
                            "writeText" => Ty::Fallible(Box::new(Ty::Unit)),
                            _ => Ty::Unknown,
                        };
                    }
                    if matches!(&obj_ty, Ty::File) {
                        return match field.as_str() {
                            "write" => Ty::Fallible(Box::new(Ty::Unit)),
                            "close" => Ty::Unit,
                            _ => Ty::Unknown,
                        };
                    }
                    if let Ty::Trait(t_name) = &obj_ty {
                        if let Some(tdecl) = self.traits.get(t_name).cloned() {
                            if let Some(m) = tdecl.methods.iter().find(|m| m.name == *field) {
                                if m.is_var {
                                    if let Expr::Ident(name, _) = object.as_ref() {
                                        if let Some(vinfo) = self.lookup(name) {
                                            if !vinfo.is_var {
                                                self.err(
                                                    *span,
                                                    format!("cannot call 'var fun {field}' on immutable 'let' variable '{name}'"),
                                                );
                                            }
                                        }
                                    }
                                }
                                return self.ret_to_ty(&m.ret);
                            } else {
                            if let Some(sug) = Self::did_you_mean(field, tdecl.methods.iter().map(|m| m.name.as_str())) {
                                self.err(*span, format!("trait '{t_name}' has no method '{field}' (did you mean '{sug}'?)"));
                            } else {
                                self.err(*span, format!("trait '{t_name}' has no method '{field}'"));
                            }
                            }
                        }
                        return Ty::Unknown;
                    }
                    // Channel.send requires a transitively sendable value!
                    if let Ty::Chan(inner) = &obj_ty {
                        if field == "send" {
                            if args.len() != 1 {
                                self.err(*span, format!("'Channel.send' expects 1 argument, got {}", args.len()));
                            } else if let Some(arg_ty) = arg_tys.first() {
                                if !self.ty_compatible(inner, arg_ty) {
                                    self.err(
                                        *span,
                                        format!("'Channel.send' type mismatch: expected {inner:?}, got {arg_ty:?}"),
                                    );
                                }
                                let mut vis = HashSet::new();
                                if !self.is_sendable(arg_ty, &mut vis) {
                                    self.err(
                                        *span,
                                        format!("cannot send non-sendable value of type '{arg_ty:?}' through Channel (mutable field or 'var fun')"),
                                    );
                                }
                            }
                            return Ty::Unit;
                        }
                        if field == "recv" {
                            return Ty::Optional(inner.clone());
                        }
                        if field == "close" {
                            return Ty::Unit;
                        }
                    }
                    if matches!(&obj_ty, Ty::Float) {
                        if field == "toFixed" {
                            if args.len() != 1 {
                                self.err(*span, format!("'toFixed' expects 1 argument, got {}", args.len()));
                            } else if let Some(at) = arg_tys.first() {
                                if !self.ty_compatible(&Ty::Int, at) {
                                    self.err(*span, format!("'toFixed' expects int precision, got {at:?}"));
                                }
                            }
                            return Ty::Str;
                        }
                        self.err(*span, format!("unknown float method '{field}' (did you mean 'toFixed'?)"));
                        return Ty::Unknown;
                    }
                    if matches!(&obj_ty, Ty::Str) {
                        return match field.as_str() {
                            "len" | "count" | "byteAt" | "byteLen" | "u64At" => Ty::Int,
                            "isEmpty" => Ty::Bool,
                            "find" | "findFrom" => Ty::Optional(Box::new(Ty::Int)),
                            "trim" | "strip" | "replace" | "upper" | "lower" | "repeat"
                            | "reverse" | "slice" | "byteSlice" | "padLeft" | "padRight" => Ty::Str,
                            "split" | "chars" | "lines" => Ty::Array(Box::new(Ty::Str)),
                            "bytes" => Ty::Array(Box::new(Ty::Int)),
                            "toBytes" => Ty::Bytes,
                            "contains" | "startsWith" | "endsWith" => Ty::Bool,
                            _ => {
                                const STR_METHODS: &[&str] = &[
                                    "len", "count", "byteAt", "byteLen", "byteSlice", "bytes", "toBytes", "u64At", "isEmpty", "find", "findFrom",
                                    "trim", "strip", "replace", "upper", "lower", "repeat",
                                    "reverse", "slice", "padLeft", "padRight", "split", "chars",
                                    "lines", "contains", "startsWith", "endsWith",
                                ];
                                if let Some(sug) = Self::did_you_mean(field, STR_METHODS.iter().copied()) {
                                    self.err(*span, format!("unknown str method '{field}' (did you mean '{sug}'?)"));
                                } else {
                                    self.err(*span, format!("unknown str method '{field}'"));
                                }
                                Ty::Unknown
                            }
                        };
                    }
                    // Direct mutation of iterated collection in `for`.
                    if let Expr::Ident(name, _) = object.as_ref() {
                        if self.iterated_collections.contains(name)
                            && matches!(
                                field.as_str(),
                                "append"
                                    | "pop"
                                    | "clear"
                                    | "remove"
                                    | "insert"
                                    | "push"
                                    | "swap"
                                    | "sort"
                                    | "reverse"
                                    | "add"
                                    | "set"
                            )
                        {
                            self.err(
                                *span,
                                format!("cannot directly mutate collection '{name}' while iterating over it in 'for'"),
                            );
                        }
                    }
                    if matches!(&obj_ty, Ty::Bytes) {
                        return match field.as_str() {
                            "len" => {
                                if !args.is_empty() {
                                    self.err(*span, format!("'Bytes.len' expects 0 arguments, got {}", args.len()));
                                }
                                Ty::Int
                            }
                            "isEmpty" => {
                                if !args.is_empty() {
                                    self.err(*span, format!("'Bytes.isEmpty' expects 0 arguments, got {}", args.len()));
                                }
                                Ty::Bool
                            }
                            "clear" => {
                                if !args.is_empty() {
                                    self.err(*span, format!("'Bytes.clear' expects 0 arguments, got {}", args.len()));
                                }
                                Ty::Unit
                            }
                            "pop" => {
                                if !args.is_empty() {
                                    self.err(*span, format!("'Bytes.pop' expects 0 arguments, got {}", args.len()));
                                }
                                Ty::Optional(Box::new(Ty::Int))
                            }
                            "toStr" => {
                                if !args.is_empty() {
                                    self.err(*span, format!("'Bytes.toStr' expects 0 arguments, got {}", args.len()));
                                }
                                Ty::Fallible(Box::new(Ty::Str))
                            }
                            "reserve" | "append" => {
                                if args.len() != 1 {
                                    self.err(*span, format!("'Bytes.{field}' expects 1 argument, got {}", args.len()));
                                } else if let Some(at) = arg_tys.first() {
                                    if !self.ty_compatible(&Ty::Int, at) {
                                        self.err(*span, format!("'Bytes.{field}' expects int, got {at:?}"));
                                    }
                                }
                                Ty::Unit
                            }
                            "slice" => {
                                if args.len() != 2 {
                                    self.err(*span, format!("'Bytes.slice' expects 2 arguments, got {}", args.len()));
                                } else {
                                    for (i, at) in arg_tys.iter().enumerate() {
                                        if !self.ty_compatible(&Ty::Int, at) {
                                            self.err(*span, format!("'Bytes.slice' argument {} expects int, got {at:?}", i + 1));
                                        }
                                    }
                                }
                                Ty::Bytes
                            }
                            _ => {
                                const BYTES_METHODS: &[&str] = &[
                                    "len", "isEmpty", "reserve", "clear", "append", "pop", "slice", "toStr",
                                ];
                                if let Some(sug) = Self::did_you_mean(field, BYTES_METHODS.iter().copied()) {
                                    self.err(*span, format!("unknown Bytes method '{field}' (did you mean '{sug}'?)"));
                                } else {
                                    self.err(*span, format!("unknown Bytes method '{field}'"));
                                }
                                Ty::Unknown
                            }
                        };
                    }
                    if let Ty::Array(inner) = &obj_ty {
                        if field == "reduce" && args.len() == 2 {
                            match arg_tys.get(1) {
                                Some(Ty::Fn(params, ret)) => {
                                    if params.len() != 2 {
                                        self.err(
                                            *span,
                                            format!("'.reduce' closure must take 2 parameters, got {}", params.len()),
                                        );
                                    } else if !self.ty_compatible(&arg_tys[0], &params[0])
                                        || !self.ty_compatible(inner, &params[1])
                                    {
                                        self.err(
                                            *span,
                                            format!(
                                                "'.reduce' closure parameter mismatch: expected ({:?}, {inner:?}), got ({:?}, {:?})",
                                                arg_tys[0], params[0], params[1]
                                            ),
                                        );
                                    }
                                    if !self.ty_compatible(&arg_tys[0], ret) {
                                        self.err(
                                            *span,
                                            format!(
                                                "'.reduce' closure must return {:?}, got {ret:?}",
                                                arg_tys[0]
                                            ),
                                        );
                                    }
                                    return arg_tys[0].clone();
                                }
                                Some(other) => {
                                    self.err(
                                        *span,
                                        format!("'.reduce' expects an inline lambda or fun(...) closure, got {other:?}"),
                                    );
                                    return arg_tys[0].clone();
                                }
                                None => {}
                            }
                        }
                        if field == "parMap" {
                            self.err(
                                *span,
                                "'.parMap' requires an inline lambda so the compiler can verify all captures are sendable",
                            );
                            return Ty::Array(inner.clone());
                        }
                        if matches!(field.as_str(), "filter" | "map" | "forEach" | "any" | "all" | "find" | "count") {
                            match arg_tys.first() {
                                Some(Ty::Fn(params, ret)) => {
                                    if params.len() != 1 {
                                        self.err(
                                            *span,
                                            format!(
                                                "'.{field}' closure must take exactly 1 parameter, got {}",
                                                params.len()
                                            ),
                                        );
                                    } else if !self.ty_compatible(inner, &params[0]) {
                                        self.err(
                                            *span,
                                            format!(
                                                "'.{field}' closure parameter type mismatch: expected {inner:?}, got {:?}",
                                                params[0]
                                            ),
                                        );
                                    }
                                    return match field.as_str() {
                                        "filter" => {
                                            if !self.ty_compatible(&Ty::Bool, ret) {
                                                self.err(
                                                    *span,
                                                    format!("'.filter' predicate must return bool, got {ret:?}"),
                                                );
                                            }
                                            Ty::Array(inner.clone())
                                        }
                                        "any" | "all" => {
                                            if !self.ty_compatible(&Ty::Bool, ret) {
                                                self.err(
                                                    *span,
                                                    format!("'.{field}' predicate must return bool, got {ret:?}"),
                                                );
                                            }
                                            Ty::Bool
                                        }
                                        "count" => {
                                            if !self.ty_compatible(&Ty::Bool, ret) {
                                                self.err(
                                                    *span,
                                                    format!("'.count' predicate must return bool, got {ret:?}"),
                                                );
                                            }
                                            Ty::Int
                                        }
                                        "find" => {
                                            if !self.ty_compatible(&Ty::Bool, ret) {
                                                self.err(
                                                    *span,
                                                    format!("'.find' predicate must return bool, got {ret:?}"),
                                                );
                                            }
                                            Ty::Optional(inner.clone())
                                        }
                                        "map" => Ty::Array(ret.clone()),
                                        _ => Ty::Unit,
                                    };
                                }
                                Some(other) => {
                                    self.err(
                                        *span,
                                        format!(
                                            "'.{field}' expects an inline lambda or a fun(...) closure, got {other:?}"
                                        ),
                                    );
                                    return Ty::Unknown;
                                }
                                None => {}
                            }
                        }
                        if field == "get" || field == "pop" || field == "first" || field == "last" {
                            return Ty::Optional(inner.clone());
                        }
                        if field == "indexOf" {
                            return Ty::Optional(Box::new(Ty::Int));
                        }
                        if field == "contains" || field == "isEmpty" {
                            return Ty::Bool;
                        }
                        if field == "len" {
                            return Ty::Int;
                        }
                        if field == "join" {
                            if !matches!(
                                inner.as_ref(),
                                Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Unknown
                            ) {
                                self.err(
                                    *span,
                                    format!(".join is supported for [str], [int], [float], [bool]; got [{inner:?}]"),
                                );
                            }
                            return Ty::Str;
                        }
                        if field == "sort" || field == "sorted" {
                            if args.len() > 1 {
                                self.err(
                                    *span,
                                    format!("'.{field}' expects 0 or 1 arguments, got {}", args.len()),
                                );
                            } else if let Some(Expr::Lambda { params, .. }) = args.first().map(|a| &a.value) {
                                if params.len() != 2 {
                                    self.err(
                                        *span,
                                        format!("'.{field}' comparator must take 2 parameters, got {}", params.len()),
                                    );
                                }
                            } else if args.len() == 1 {
                                let at = self.check_expr(&args[0].value);
                                match at {
                                    Ty::Fn(ps, _) => {
                                        if ps.len() != 2 {
                                            self.err(
                                                *span,
                                                format!("'.{field}' comparator must take 2 parameters, got {}", ps.len()),
                                            );
                                        }
                                    }
                                    Ty::Unknown => {}
                                    _ => {
                                        self.err(
                                            *span,
                                            format!("'.{field}' comparator must be a function, got {at:?}"),
                                        );
                                    }
                                }
                            }
                            return if field == "sorted" {
                                Ty::Array(inner.clone())
                            } else {
                                Ty::Unit
                            };
                        }
                        if field == "u64At" {
                            return Ty::Int;
                        }
                        if field == "reserve" || field == "appendU64" {
                            if args.len() != 1 {
                                self.err(*span, format!("'.{field}' expects 1 argument, got {}", args.len()));
                            } else if let Some(at) = arg_tys.first() {
                                if !self.ty_compatible(&Ty::Int, at) {
                                    self.err(*span, format!("'.{field}' expects int, got {at:?}"));
                                }
                            }
                            return Ty::Unit;
                        }
                        if field == "sortPairs" {
                            if args.len() != 1 {
                                self.err(*span, format!("'.sortPairs' expects 1 argument, got {}", args.len()));
                            } else if let Some(at) = arg_tys.first() {
                                if !self.ty_compatible(&Ty::Array(Box::new(Ty::Int)), at) {
                                    self.err(*span, format!("'.sortPairs' expects [int], got {at:?}"));
                                }
                            }
                            return Ty::Unit;
                        }
                        if field == "swap" || field == "clear" || field == "reverse" || field == "append" {
                            return Ty::Unit;
                        }
                        if field == "reversed" {
                            return Ty::Array(inner.clone());
                        }
                        if !matches!(field.as_str(), "filter" | "map" | "forEach" | "any" | "all" | "find" | "count" | "reduce" | "parMap") {
                            const ARR_METHODS: &[&str] = &[
                                "append", "pop", "len", "isEmpty", "clear", "contains",
                                "swap", "sort", "sorted", "reverse", "reversed", "slice", "u64At", "sortPairs", "reserve", "appendU64",
                                "insert", "remove", "clone", "resize", "map", "filter",
                                "forEach", "any", "all", "find", "count", "reduce", "parMap",
                            ];
                            if let Some(sug) = Self::did_you_mean(field, ARR_METHODS.iter().copied()) {
                                self.err(*span, format!("unknown Array method '{field}' (did you mean '{sug}'?)"));
                            } else {
                                self.err(*span, format!("unknown Array method '{field}'"));
                            }
                        }
                        return Ty::Unknown;
                    }
                    if let Ty::Set(inner) = &obj_ty {
                        if field == "add" || field == "clear" {
                            return Ty::Unit;
                        }
                        if field == "remove" || field == "contains" || field == "isEmpty" {
                            return Ty::Bool;
                        }
                        if field == "len" {
                            return Ty::Int;
                        }
                        if matches!(field.as_str(), "union" | "intersect" | "diff") {
                            return Ty::Set(inner.clone());
                        }
                        const SET_METHODS: &[&str] = &[
                            "add", "remove", "has", "clear", "len", "isEmpty",
                            "union", "intersect", "diff",
                        ];
                        if let Some(sug) = Self::did_you_mean(field, SET_METHODS.iter().copied()) {
                            self.err(*span, format!("unknown Set method '{field}' (did you mean '{sug}'?)"));
                        } else {
                            self.err(*span, format!("unknown Set method '{field}'"));
                        }
                        return Ty::Unknown;
                    }
                    if let Ty::Map(key_ty, val_ty) = &obj_ty {
                        if field == "get" {
                            return Ty::Optional(val_ty.clone());
                        }
                        if field == "has" || field == "remove" || field == "isEmpty" {
                            return Ty::Bool;
                        }
                        if field == "set" || field == "clear" {
                            return Ty::Unit;
                        }
                        if field == "len" {
                            return Ty::Int;
                        }
                        if field == "keys" {
                            return Ty::Array(key_ty.clone());
                        }
                        if field == "values" {
                            return Ty::Array(val_ty.clone());
                        }
                        const MAP_METHODS: &[&str] = &[
                            "get", "set", "has", "remove", "clear", "len", "isEmpty",
                            "keys", "values",
                        ];
                        if let Some(sug) = Self::did_you_mean(field, MAP_METHODS.iter().copied()) {
                            self.err(*span, format!("unknown Map method '{field}' (did you mean '{sug}'?)"));
                        } else {
                            self.err(*span, format!("unknown Map method '{field}'"));
                        }
                        return Ty::Unknown;
                    }
                    if matches!(&obj_ty, Ty::Fallible(_)) {
                        self.err(
                            *span,
                            format!("cannot call method '{field}' on fallible value {obj_ty:?}; unwrap it first with 'or' or handle the error"),
                        );
                        return Ty::Unknown;
                    }
                    if matches!(&obj_ty, Ty::Optional(_)) {
                        self.err(
                            *span,
                            format!("cannot call method '{field}' on optional value {obj_ty:?}; unwrap it first with 'or' or '??'"),
                        );
                        return Ty::Unknown;
                    }
                    if let Ty::Class(cls_name) = &obj_ty {
                        if let Some((Ty::Fn(params, ret), _, _)) = self
                            .classes
                            .get(cls_name)
                            .and_then(|info| info.fields.get(field).cloned())
                        {
                            self.check_closure_call(&params, &ret, args, *span);
                            return *ret;
                        }
                    }
                    let obj_ty_dbg = format!("{obj_ty:?}");
                    if let Ty::Class(cls_name) = obj_ty {
                        let method_info = self
                            .classes
                            .get(&cls_name)
                            .and_then(|info| info.methods.get(field).cloned());
                        let m_params = self
                            .classes
                            .get(&cls_name)
                            .and_then(|info| info.method_params.get(field).cloned());
                        if let Some((m_is_var, ret_ty)) = method_info {
                            if m_is_var {
                                if let Expr::Ident(name, _) = object.as_ref() {
                                    if name == "self" && !self.current_fn_is_var {
                                        self.err(
                                            *span,
                                            format!("cannot call 'var fun {field}' from non-'var fun' method"),
                                        );
                                    } else if let Some(vinfo) = self.lookup(name) {
                                        if !vinfo.is_var {
                                            self.err(
                                                *span,
                                                format!("cannot call 'var fun {field}' on immutable 'let' variable '{name}'"),
                                            );
                                        }
                                    }
                                }
                            }
                            if let Some(params) = m_params {
                                if args.len() != params.len() {
                                    self.err(
                                        *span,
                                        format!(
                                            "method '{cls_name}.{field}' expects {} argument(s), got {}",
                                            params.len(),
                                            args.len()
                                        ),
                                    );
                                } else {
                                    let mut pos = 0usize;
                                    let mut seen = vec![false; params.len()];
                                    for a in args {
                                        let idx = if let Some(aname) = &a.name {
                                            match params.iter().position(|p| p.name == *aname) {
                                                Some(i) => i,
                                                None => {
                                                    self.err(
                                                        *span,
                                                        format!(
                                                            "unknown named argument '{aname}' for method '{cls_name}.{field}'"
                                                        ),
                                                    );
                                                    continue;
                                                }
                                            }
                                        } else {
                                            while pos < params.len() && seen[pos] {
                                                pos += 1;
                                            }
                                            if pos >= params.len() {
                                                continue;
                                            }
                                            pos
                                        };
                                        if seen[idx] {
                                            self.err(
                                                *span,
                                                format!(
                                                    "duplicate argument for parameter '{}' of '{cls_name}.{field}'",
                                                    params[idx].name
                                                ),
                                            );
                                            continue;
                                        }
                                        seen[idx] = true;
                                        let at = self.check_expr(&a.value);
                                        let pt = Ty::from_type_expr(
                                            &params[idx].ty,
                                            &self.enum_names,
                                            &self.class_names,
                                            &self.trait_names,
                                        );
                                        if !self.ty_compatible(&pt, &at) {
                                            self.err(
                                                *span,
                                                format!(
                                                    "argument '{}' of method '{cls_name}.{field}' expects {pt:?}, got {at:?}",
                                                    params[idx].name
                                                ),
                                            );
                                        }
                                    }
                                }
                            }
                            return ret_ty;
                        }
                    }
                    if obj_ty_dbg != "Unknown" {
                        self.err(*span, format!("unknown method '{field}' on value of type {obj_ty_dbg}"));
                    }
                    return Ty::Unknown;
                }
                if let Expr::Ident(name, _) = callee.as_ref() {
                    if let Some(Ty::Fn(params, ret)) = self.lookup(name).map(|i| i.ty.clone()) {
                        self.check_closure_call(&params, &ret, args, *span);
                        return *ret;
                    }
                    if name == "format" {
                        if args.is_empty() {
                            self.err(*span, "format expects at least 1 argument");
                            return Ty::Str;
                        }
                        let tpl_ty = self.check_expr(&args[0].value);
                        if !self.ty_compatible(&Ty::Str, &tpl_ty) {
                            self.err(args[0].value.span(), format!("format template must be str, got {tpl_ty:?}"));
                        }
                        let template = match &args[0].value {
                            Expr::Str(t, _) => Some(t.clone()),
                            _ => None,
                        };
                        match template {
                            None => self.err(
                                args[0].value.span(),
                                "format template must be a string literal",
                            ),
                            Some(t) => match crate::parse_format_template(&t) {
                                Err(e) => self.err(args[0].value.span(), format!("format: {e}")),
                                Ok(parts) => {
                                    let specs: Vec<&crate::FormatPart> = parts
                                        .iter()
                                        .filter(|p| !matches!(p, crate::FormatPart::Lit(_)))
                                        .collect();
                                    let expected = specs.len();
                                    let got = args.len() - 1;
                                    if expected != got {
                                        self.err(
                                            *span,
                                            format!("format template expects {expected} argument(s), got {got}"),
                                        );
                                    }
                                    for (i, spec) in specs.iter().enumerate() {
                                        let Some(a) = args.get(i + 1) else { break };
                                        let at = self.check_expr(&a.value);
                                        match spec {
                                            crate::FormatPart::Int => {
                                                if !self.ty_compatible(&Ty::Int, &at) {
                                                    self.err(
                                                        a.value.span(),
                                                        format!("format %d expects int, got {at:?}"),
                                                    );
                                                }
                                            }
                                            crate::FormatPart::Float
                                            | crate::FormatPart::FixedFloat(_) => {
                                                if !self.ty_compatible(&Ty::Float, &at) {
                                                    self.err(
                                                        a.value.span(),
                                                        format!("format %f expects float, got {at:?}"),
                                                    );
                                                }
                                            }
                                            crate::FormatPart::Str => {
                                                if !Self::is_printable_ty(&at) {
                                                    self.err(
                                                        a.value.span(),
                                                        format!("format %s does not support {at:?}"),
                                                    );
                                                }
                                            }
                                            crate::FormatPart::Lit(_) => {}
                                        }
                                    }
                                }
                            },
                        }
                        return Ty::Str;
                    }
                    if name == "assert" {
                        if args.is_empty() || args.len() > 2 {
                            self.err(*span, format!("assert expects 1 or 2 arguments, got {}", args.len()));
                        } else {
                            let cond_ty = self.check_expr(&args[0].value);
                            if !self.ty_compatible(&Ty::Bool, &cond_ty) {
                                self.err(*span, format!("assert condition must be bool, got {cond_ty:?}"));
                            }
                            if let Some(m) = args.get(1) {
                                let mt = self.check_expr(&m.value);
                                if !self.ty_compatible(&Ty::Str, &mt) {
                                    self.err(*span, format!("assert message must be str, got {mt:?}"));
                                }
                            }
                        }
                        return Ty::Unit;
                    }
                    if name == "eprint" || name == "print" {
                        if args.len() != 1 {
                            self.err(*span, format!("{name} expects 1 argument, got {}", args.len()));
                        } else {
                            let at = self.check_expr(&args[0].value);
                            if !Self::is_printable_ty(&at) {
                                self.err(*span, format!("{name} does not support {at:?}; unwrap it first with 'or' or '?'"));
                            }
                        }
                        return Ty::Unit;
                    }
                    if name == "parseInt" {
                        if let Some(a) = args.first() {
                            let at = self.check_expr(&a.value);
                            if !matches!(at, Ty::Str | Ty::Unknown) {
                                self.err(*span, format!("parseInt expects a str argument, got {at:?}"));
                            }
                        }
                        return Ty::Fallible(Box::new(Ty::Int));
                    }
                    if name == "parseFloat" {
                        if let Some(a) = args.first() {
                            let at = self.check_expr(&a.value);
                            if !matches!(at, Ty::Str | Ty::Unknown) {
                                self.err(*span, format!("parseFloat expects a str argument, got {at:?}"));
                            }
                        }
                        return Ty::Fallible(Box::new(Ty::Float));
                    }
                    // Python-like conversions: `int(x)` / `float(x)` / `str(x)`.
                    // `int(str)` and `float(str)` are fallible (parse); numeric
                    // conversions are infallible (identity / truncation / widening).
                    if name == "int" {
                        let at = args
                            .first()
                            .map(|a| self.check_expr(&a.value))
                            .unwrap_or(Ty::Str);
                        return match at {
                            Ty::Int | Ty::Float => Ty::Int,
                            Ty::Str | Ty::Unknown => Ty::Fallible(Box::new(Ty::Int)),
                            other => {
                                self.err(*span, format!("int expects str, int or float, got {other:?}"));
                                Ty::Fallible(Box::new(Ty::Int))
                            }
                        };
                    }
                    if name == "float" {
                        let at = args
                            .first()
                            .map(|a| self.check_expr(&a.value))
                            .unwrap_or(Ty::Str);
                        return match at {
                            Ty::Int | Ty::Float => Ty::Float,
                            Ty::Str | Ty::Unknown => Ty::Fallible(Box::new(Ty::Float)),
                            other => {
                                self.err(*span, format!("float expects str, int or float, got {other:?}"));
                                Ty::Fallible(Box::new(Ty::Float))
                            }
                        };
                    }
                    if name == "str" {
                        if let Some(a) = args.first() {
                            let at = self.check_expr(&a.value);
                            if !Self::is_str_supported_ty(&at) {
                                self.err(*span, format!("str does not support {at:?} yet"));
                            }
                        }
                        return Ty::Str;
                    }
                    if name == "spawn" {
                        if args.len() != 2 && args.len() != 3 {
                            self.err(
                                *span,
                                format!("spawn expects 2 or 3 arguments (worker, ch[, ch2]), got {}", args.len()),
                            );
                        } else {
                            let arg_tys: Vec<Ty> = args[1..]
                                .iter()
                                .map(|a| {
                                    let at = self.check_expr(&a.value);
                                    if !matches!(at, Ty::Chan(_) | Ty::Unknown) {
                                        self.err(
                                            *span,
                                            format!("spawn channel argument must be Channel<T>, got {at:?}"),
                                        );
                                    }
                                    at
                                })
                                .collect();
                            match &args[0].value {
                                Expr::Ident(fname, fspan) => {
                                    let shadowed = self.lookup(fname).is_some();
                                    let sig = if !shadowed {
                                        self.fns.get(fname).cloned()
                                    } else {
                                        None
                                    };
                                    match sig {
                                        Some((fparams, fret)) => {
                                            if fparams.len() != arg_tys.len() {
                                                self.err(
                                                    *fspan,
                                                    format!(
                                                        "spawn worker '{fname}' expects {} channel argument(s), got {}",
                                                        fparams.len(),
                                                        arg_tys.len()
                                                    ),
                                                );
                                            }
                                            if !matches!(fret, RetType::Unit) {
                                                self.err(
                                                    *fspan,
                                                    format!(
                                                        "spawn worker '{fname}' must have unit return type"
                                                    ),
                                                );
                                            }
                                            for (i, (fp, at)) in
                                                fparams.iter().zip(arg_tys.iter()).enumerate()
                                            {
                                                let expected = Ty::from_type_expr(
                                                    &fp.ty,
                                                    &self.enum_names,
                                                    &self.class_names,
                                                    &self.trait_names,
                                                );
                                                if !self.ty_compatible(&expected, at) {
                                                    self.err(
                                                        *span,
                                                        format!(
                                                            "spawn worker '{fname}' argument {} expects {expected:?}, got {at:?}",
                                                            i + 1
                                                        ),
                                                    );
                                                }
                                            }
                                        }
                                        None => {
                                            self.err(
                                                *fspan,
                                                format!("spawn first argument '{fname}' must be a top-level function name"),
                                            );
                                        }
                                    }
                                }
                                _ => {
                                    self.err(*span, "spawn first argument must be a function name");
                                }
                            }
                        }
                        return Ty::Unknown;
                    }
                    if name == "openFile" {
                        if args.len() != 1 {
                            self.err(*span, format!("openFile expects 1 argument, got {}", args.len()));
                        } else {
                            let at = self.check_expr(&args[0].value);
                            if !matches!(at, Ty::Str | Ty::Path | Ty::Unknown) {
                                self.err(*span, format!("openFile expects Path or str, got {at:?}"));
                            }
                        }
                        return Ty::Fallible(Box::new(Ty::File));
                    }
                    if name == "Path" {
                        if args.len() != 1 {
                            self.err(*span, format!("Path expects 1 argument, got {}", args.len()));
                        } else {
                            let at = self.check_expr(&args[0].value);
                            if !matches!(at, Ty::Str | Ty::Path | Ty::Unknown) {
                                self.err(*span, format!("Path expects str or Path, got {at:?}"));
                            }
                        }
                        return Ty::Path;
                    }
                    if self.class_names.contains(name) {
                        self.err(
                            *span,
                            format!("use 'new {name}(...)' to construct an instance of class '{name}'"),
                        );
                        return Ty::Class(name.clone());
                    }
                    if let Some((params, ret)) = self.fns.get(name).cloned() {
                        if args.len() != params.len() {
                            self.err(
                                *span,
                                format!(
                                    "function '{name}' expects {} argument(s), got {}",
                                    params.len(),
                                    args.len()
                                ),
                            );
                        } else {
                            let mut pos = 0usize;
                            let mut seen = vec![false; params.len()];
                            for a in args {
                                let idx = if let Some(aname) = &a.name {
                                    match params.iter().position(|p| p.name == *aname) {
                                        Some(i) => i,
                                        None => {
                                            self.err(
                                                *span,
                                                format!("unknown named argument '{aname}' for function '{name}'"),
                                            );
                                            continue;
                                        }
                                    }
                                } else {
                                    while pos < params.len() && seen[pos] {
                                        pos += 1;
                                    }
                                    if pos >= params.len() {
                                        continue;
                                    }
                                    pos
                                };
                                if seen[idx] {
                                    self.err(
                                        *span,
                                        format!("duplicate argument for parameter '{}' of '{name}'", params[idx].name),
                                    );
                                    continue;
                                }
                                seen[idx] = true;
                                let at = self.check_expr(&a.value);
                                let pt = Ty::from_type_expr(&params[idx].ty, &self.enum_names, &self.class_names, &self.trait_names);
                                if !self.ty_compatible(&pt, &at) {
                                    self.err(
                                        *span,
                                        format!(
                                            "argument '{}' of '{name}' expects {pt:?}, got {at:?}",
                                            params[idx].name
                                        ),
                                    );
                                }
                            }
                        }
                        return self.ret_to_ty(&ret);
                    }
                }
                let callee_ty = self.check_expr(callee);
                if let Ty::Fn(params, ret) = callee_ty {
                    self.check_closure_call(&params, &ret, args, *span);
                    return *ret;
                }
                Ty::Unknown
            }
            Expr::Index { object, index, span } => {
                let obj_ty = self.check_expr(object);
                let idx_ty = self.check_expr(index);
                match obj_ty {
                    Ty::Array(inner) => {
                        if !self.ty_compatible(&Ty::Int, &idx_ty) {
                            self.err(*span, format!("array index must be int, got {idx_ty:?}"));
                        }
                        *inner
                    }
                    Ty::Bytes => {
                        if !self.ty_compatible(&Ty::Int, &idx_ty) {
                            self.err(*span, format!("Bytes index must be int, got {idx_ty:?}"));
                        }
                        Ty::Int
                    }
                    Ty::Str => {
                        if !self.ty_compatible(&Ty::Int, &idx_ty) {
                            self.err(*span, format!("string index must be int, got {idx_ty:?}"));
                        }
                        Ty::Str
                    }
                    Ty::Map(k, v) => {
                        if !self.ty_compatible(&k, &idx_ty) {
                            self.err(*span, format!("map index type mismatch: expected {k:?}, got {idx_ty:?}"));
                        }
                        *v
                    }
                    Ty::Unknown => Ty::Unknown,
                    other => {
                        self.err(*span, format!("cannot index value of type {other:?}"));
                        Ty::Unknown
                    }
                }
            }
            Expr::Slice { object, start, end, .. } => {
                let obj_ty = self.check_expr(object);
                if let Some(s) = start {
                    self.check_expr(s);
                }
                if let Some(e) = end {
                    self.check_expr(e);
                }
                obj_ty
            }
            Expr::Range { start, end, .. } => {
                self.check_expr(start);
                self.check_expr(end);
                Ty::Array(Box::new(Ty::Int))
            }
            Expr::Unary { op, expr: inner, span } => {
                let t = self.check_expr(inner);
                match op {
                    UnaryOp::Not => {
                        if !self.ty_compatible(&Ty::Bool, &t) {
                            self.err(*span, format!("unary '!' expects bool operand, got {t:?}"));
                        }
                        Ty::Bool
                    }
                    UnaryOp::Neg => {
                        if let Ty::Class(ref cname) = t {
                            if let Some((_, ret_ty)) = self
                                .classes
                                .get(cname)
                                .and_then(|ci| ci.methods.get("__neg__"))
                            {
                                return ret_ty.clone();
                            }
                        }
                        if !matches!(t, Ty::Int | Ty::Float | Ty::Unknown) {
                            self.err(*span, format!("unary '-' expects int or float operand, got {t:?}"));
                        }
                        t
                    }
                    UnaryOp::BitNot => {
                        if !matches!(t, Ty::Int | Ty::Unknown) {
                            self.err(*span, format!("unary '~' expects int operand, got {t:?}"));
                        }
                        Ty::Int
                    }
                }
            }
            Expr::Binary { op, lhs, rhs, span } => {
                let lt = self.check_expr(lhs);
                let rt = self.check_expr(rhs);
                // Operator overloading for user classes (`__add__`, `__sub__`, `__mul__`, `__div__`, `__mod__`, `__eq__`).
                if let Ty::Class(ref cname) = lt {
                    let mname = match op {
                        BinOp::Add => Some("__add__"),
                        BinOp::Sub => Some("__sub__"),
                        BinOp::Mul => Some("__mul__"),
                        BinOp::Div => Some("__div__"),
                        BinOp::Mod => Some("__mod__"),
                        BinOp::Eq | BinOp::NotEq => Some("__eq__"),
                        _ => None,
                    };
                    if let Some(m) = mname {
                        if let Some(ci) = self.classes.get(cname) {
                            if let Some((_, ret_ty)) = ci.methods.get(m).cloned() {
                                if let Some(ps) = ci.method_params.get(m).cloned() {
                                    if ps.len() != 1 {
                                        self.err(
                                            *span,
                                            format!("operator method '{cname}.{m}' must take 1 parameter, got {}", ps.len()),
                                        );
                                    } else {
                                        let exp = Ty::from_type_expr(
                                            &ps[0].ty,
                                            &self.enum_names,
                                            &self.class_names,
                                            &self.trait_names,
                                        );
                                        if !self.ty_compatible(&exp, &rt) {
                                            self.err(
                                                *span,
                                                format!("operator '{cname}.{m}' expects {exp:?}, got {rt:?}"),
                                            );
                                        }
                                    }
                                }
                                if matches!(op, BinOp::Eq | BinOp::NotEq) {
                                    if !self.ty_compatible(&Ty::Bool, &ret_ty) {
                                        self.err(
                                            *span,
                                            format!("operator '{cname}.__eq__' must return bool, got {ret_ty:?}"),
                                        );
                                    }
                                    return Ty::Bool;
                                }
                                return ret_ty;
                            }
                        }
                    }
                }
                match op {
                    BinOp::And | BinOp::Or => {
                        if !self.ty_compatible(&Ty::Bool, &lt) || !self.ty_compatible(&Ty::Bool, &rt) {
                            self.err(
                                *span,
                                format!("logical operator expects bool operands, got {lt:?} and {rt:?}"),
                            );
                        }
                        Ty::Bool
                    }
                    BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => {
                        if !self.ty_compatible(&lt, &rt) && !self.ty_compatible(&rt, &lt) {
                            self.err(
                                *span,
                                format!("cannot compare {lt:?} and {rt:?}"),
                            );
                        }
                        Ty::Bool
                    }
                    BinOp::In => {
                        match &rt {
                            Ty::Set(elem) | Ty::Array(elem) => {
                                if !self.ty_compatible(elem, &lt) {
                                    self.err(*span, format!("'in' type mismatch: {lt:?} not compatible with element {elem:?}"));
                                }
                            }
                            Ty::Map(k, _) => {
                                if !self.ty_compatible(k, &lt) {
                                    self.err(*span, format!("'in' type mismatch: {lt:?} not compatible with map key {k:?}"));
                                }
                            }
                            Ty::Str => {
                                if !self.ty_compatible(&Ty::Str, &lt) {
                                    self.err(*span, format!("'in' on str expects str left-hand side, got {lt:?}"));
                                }
                            }
                            Ty::Unknown => {}
                            other => {
                                self.err(*span, format!("right-hand side of 'in' must be Set, Array, Map, or str, got {other:?}"));
                            }
                        }
                        Ty::Bool
                    }
                    BinOp::Add => {
                        if matches!(lt, Ty::Str) || matches!(rt, Ty::Str) {
                            if lt != Ty::Unknown && rt != Ty::Unknown && (lt != Ty::Str || rt != Ty::Str) {
                                self.err(
                                    *span,
                                    format!("cannot apply '+' to {lt:?} and {rt:?}"),
                                );
                            }
                            Ty::Str
                        } else {
                            if !matches!(lt, Ty::Int | Ty::Float | Ty::Unknown)
                                || !self.ty_compatible(&lt, &rt)
                            {
                                self.err(
                                    *span,
                                    format!("cannot apply '+' to {lt:?} and {rt:?}"),
                                );
                            }
                            lt
                        }
                    }
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor
                    | BinOp::Shl | BinOp::Shr | BinOp::UShr => {
                        if !matches!(lt, Ty::Int | Ty::Unknown) || !matches!(rt, Ty::Int | Ty::Unknown) {
                            self.err(
                                *span,
                                format!("bitwise/shift operator expects int operands, got {lt:?} and {rt:?}"),
                            );
                        }
                        Ty::Int
                    }
                    BinOp::Div if matches!(lt, Ty::Path) => {
                        if !matches!(rt, Ty::Str | Ty::Path | Ty::Unknown) {
                            self.err(
                                *span,
                                format!("cannot join Path with {rt:?}; expected str or Path"),
                            );
                        }
                        Ty::Path
                    }
                    _ => {
                        if !self.ty_compatible(&lt, &rt) {
                            self.err(
                                *span,
                                format!("arithmetic operator type mismatch: {lt:?} and {rt:?}"),
                            );
                        }
                        lt
                    }
                }
            }
            Expr::ChainedCmp { first, ops, span } => {
                let mut prev = self.check_expr(first);
                for (op, rhs) in ops {
                    let cur = self.check_expr(rhs);
                    if matches!(op, BinOp::In) {
                        match &cur {
                            Ty::Set(elem) | Ty::Array(elem) => {
                                if !self.ty_compatible(elem, &prev) {
                                    self.err(*span, format!("'in' type mismatch: {prev:?} not compatible with element {elem:?}"));
                                }
                            }
                            Ty::Map(k, _) => {
                                if !self.ty_compatible(k, &prev) {
                                    self.err(*span, format!("'in' type mismatch: {prev:?} not compatible with map key {k:?}"));
                                }
                            }
                            Ty::Str => {
                                if !self.ty_compatible(&Ty::Str, &prev) {
                                    self.err(*span, format!("'in' on str expects str left-hand side, got {prev:?}"));
                                }
                            }
                            Ty::Unknown => {}
                            other => {
                                self.err(*span, format!("right-hand side of 'in' must be Set, Array, Map, or str, got {other:?}"));
                            }
                        }
                    } else if !matches!(
                        op,
                        BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq
                    ) {
                        self.err(*span, format!("unexpected operator {op:?} in chained comparison"));
                    }
                    prev = cur;
                }
                Ty::Bool
            }
            Expr::Or { lhs, rhs, span } => {
                let lhs_ty = self.check_expr(lhs);
                // §3 rule 1: `or err { ... }` forbidden on `T?` at compile time.
                if matches!(rhs, OrRhs::ErrBlock { .. }) && matches!(lhs_ty, Ty::Optional(_)) {
                    self.err(*span, "'or err { ... }' is forbidden on optional type 'T?'");
                }
                let expected_inner = match &lhs_ty {
                    Ty::Optional(inner) | Ty::Fallible(inner) => (**inner).clone(),
                    other => other.clone(),
                };
                match rhs {
                    OrRhs::Value(v) => {
                        let vt = self.check_expr(v);
                        if !self.ty_compatible(&expected_inner, &vt) && !self.ty_compatible(&vt, &expected_inner) {
                            self.err(*span, format!("'or' fallback type mismatch: expected {expected_inner:?}, got {vt:?}"));
                        }
                    }
                    OrRhs::Retry(cnt) => {
                        let ct = self.check_expr(cnt);
                        if !self.ty_compatible(&Ty::Int, &ct) {
                            self.err(*span, format!("'or retry' expects int attempt count, got {ct:?}"));
                        }
                    }
                    OrRhs::Return(opt) => {
                        if let Some(e) = opt {
                            let rt = self.check_expr(e);
                            if !self.ty_compatible(&self.current_ret_ty, &rt) {
                                self.err(*span, format!("'or return' type mismatch: expected {:?}, got {rt:?}", self.current_ret_ty));
                            }
                        }
                    }
                    OrRhs::Fail(e) => {
                        if !self.current_ret_fallible {
                            self.err(*span, "'or fail' is only allowed in functions returning '!' or 'T!'");
                        }
                        let mt = self.check_expr(e);
                        if !self.ty_compatible(&Ty::Str, &mt) {
                            self.err(*span, format!("'or fail' expects str message, got {mt:?}"));
                        }
                    }
                    OrRhs::Break | OrRhs::Continue => {
                        if self.loop_depth == 0 {
                            self.err(*span, "'or break'/'or continue' is only allowed inside a loop");
                        }
                    }
                    OrRhs::Block(stmts) => {
                        self.push_scope();
                        for s in stmts {
                            self.check_stmt(s);
                        }
                        self.pop_scope();
                    }
                    OrRhs::ErrBlock { err_name, body } => {
                        self.push_scope();
                        self.define(err_name.clone(), Ty::Error, false);
                        for s in body {
                            self.check_stmt(s);
                        }
                        self.pop_scope();
                    }
                }
                match lhs_ty {
                    Ty::Optional(inner) | Ty::Fallible(inner) => *inner,
                    other => other,
                }
            }
            Expr::Try { expr, span } => {
                let t = self.check_expr(expr);
                match t {
                    Ty::Fallible(inner) => {
                        if !self.current_ret_fallible {
                            self.err(
                                *span,
                                "'?' on a fallible expression requires the enclosing function to return '!' or 'T!'",
                            );
                        }
                        *inner
                    }
                    Ty::Optional(inner) => {
                        if !matches!(self.current_ret_ty, Ty::Optional(_)) {
                            self.err(
                                *span,
                                "'?' on an optional expression requires the enclosing function to return 'T?'",
                            );
                        }
                        *inner
                    }
                    other => {
                        self.err(
                            *span,
                            format!(
                                "'?' can only be applied to a fallible 'T!' or optional 'T?' expression, got {other:?}"
                            ),
                        );
                        other
                    }
                }
            }
            Expr::Switch { scrutinee, arms, span } => {
                let st = self.check_expr(scrutinee);
                if let Ty::Enum(en) = &st {
                    if let Some(variants) = self.enums.get(en).cloned() {
                        let mut seen = HashSet::new();
                        let mut has_default = false;
                        for arm in arms {
                            match &arm.pattern {
                                SwitchPattern::Variant(v) => {
                                    if !variants.contains(v) {
                                        if let Some(sug) = Self::did_you_mean(v, variants.iter().map(|s| s.as_str())) {
                                            self.err(
                                                arm.span,
                                                format!("unknown variant '.{v}' for enum '{en}' (did you mean '.{sug}'?)"),
                                            );
                                        } else {
                                            self.err(
                                                arm.span,
                                                format!("unknown variant '.{v}' for enum '{en}'"),
                                            );
                                        }
                                    }
                                    if !seen.insert(v.clone()) {
                                        self.err(arm.span, format!("duplicate switch arm '.{v}'"));
                                    }
                                }
                                SwitchPattern::Default => {
                                    if has_default {
                                        self.err(arm.span, "duplicate '_' default arm in switch");
                                    }
                                    has_default = true;
                                }
                                _ => {
                                    self.err(arm.span, format!("expected enum variant pattern for '{en}'"));
                                }
                            }
                        }
                        if !has_default {
                            for v in &variants {
                                if !seen.contains(v) {
                                    self.err(
                                        *span,
                                        format!("non-exhaustive switch on enum '{en}': missing '.{v}'"),
                                    );
                                }
                            }
                        }
                    }
                } else if matches!(st, Ty::Int | Ty::Str | Ty::Bool) {
                    let mut has_default = false;
                    let mut seen_true = false;
                    let mut seen_false = false;
                    let mut seen_ints: HashSet<i64> = HashSet::new();
                    let mut seen_strs: HashSet<String> = HashSet::new();
                    for arm in arms {
                        match (&st, &arm.pattern) {
                            (Ty::Int, SwitchPattern::Int(v)) => {
                                if !seen_ints.insert(*v) {
                                    self.err(arm.span, format!("duplicate switch arm '{v}'"));
                                }
                            }
                            (Ty::Str, SwitchPattern::Str(v)) => {
                                if !seen_strs.insert(v.clone()) {
                                    self.err(arm.span, format!("duplicate switch arm '{v}'"));
                                }
                            }
                            (Ty::Bool, SwitchPattern::Bool(true)) => {
                                if seen_true {
                                    self.err(arm.span, "duplicate switch arm 'true'");
                                }
                                seen_true = true;
                            }
                            (Ty::Bool, SwitchPattern::Bool(false)) => {
                                if seen_false {
                                    self.err(arm.span, "duplicate switch arm 'false'");
                                }
                                seen_false = true;
                            }
                            (_, SwitchPattern::Default) => {
                                if has_default {
                                    self.err(arm.span, "duplicate '_' default arm in switch");
                                }
                                has_default = true;
                            }
                            (_, pat) => {
                                self.err(
                                    arm.span,
                                    format!("switch pattern {pat:?} does not match scrutinee type {st:?}"),
                                );
                            }
                        }
                    }
                    if !has_default && (st != Ty::Bool || !(seen_true && seen_false)) {
                        self.err(
                            *span,
                            format!("non-exhaustive switch on {st:?}: add a '_' default arm"),
                        );
                    }
                }
                let mut res_ty = Ty::Unknown;
                for arm in arms {
                    let t = self.check_expr(&arm.body);
                    if res_ty == Ty::Unknown
                        || matches!(&res_ty, Ty::Optional(inner) if **inner == Ty::Unknown)
                    {
                        res_ty = t;
                    } else if !self.ty_compatible(&res_ty, &t) && !self.ty_compatible(&t, &res_ty) {
                        self.err(
                            arm.span,
                            format!("switch arm type mismatch: expected {res_ty:?}, got {t:?}"),
                        );
                    }
                }
                res_ty
            }
            Expr::If { cond, then_body, else_body, span } => {
                let ct = self.check_expr(cond);
                if !self.ty_compatible(&Ty::Bool, &ct) {
                    self.err(*span, format!("if expression condition must be bool, got {ct:?}"));
                }
                self.push_scope();
                let mut then_ty = Ty::Unit;
                for (i, s) in then_body.iter().enumerate() {
                    if i + 1 == then_body.len() {
                        if let Stmt::Expr(e, _) = s {
                            then_ty = self.check_expr(e);
                            continue;
                        }
                    }
                    self.check_stmt(s);
                }
                self.pop_scope();
                self.push_scope();
                let mut else_ty = Ty::Unit;
                for (i, s) in else_body.iter().enumerate() {
                    if i + 1 == else_body.len() {
                        if let Stmt::Expr(e, _) = s {
                            else_ty = self.check_expr(e);
                            continue;
                        }
                    }
                    self.check_stmt(s);
                }
                self.pop_scope();
                if !self.ty_compatible(&then_ty, &else_ty) && !self.ty_compatible(&else_ty, &then_ty) {
                    self.err(
                        *span,
                        format!("if expression branch type mismatch: {then_ty:?} vs {else_ty:?}"),
                    );
                }
                if matches!(then_ty, Ty::Optional(ref inner) if **inner == Ty::Unknown) {
                    else_ty
                } else {
                    then_ty
                }
            }
            Expr::Lambda { params, ret, ret_fallible, body, is_expr, span } => {
                let expected_param = self.expected_lambda_param.take();
                if params.iter().any(|p| p.ty.is_none()) && expected_param.is_none() {
                    self.err(
                        *span,
                        "cannot infer lambda parameter type: add an explicit type, e.g. (x: int) => x + 1",
                    );
                }
                let param_tys: Vec<Ty> = params
                    .iter()
                    .map(|p| {
                        p.ty.as_ref()
                            .map(|t| Ty::from_type_expr(t, &self.enum_names, &self.class_names, &self.trait_names))
                            .or_else(|| expected_param.clone())
                            .unwrap_or(Ty::Unknown)
                    })
                    .collect();
                for name in crate::ast::lambda_free_vars(params, body) {
                    if let Some(Ty::File) = self.lookup(&name).map(|i| i.ty.clone()) {
                        self.err(*span, format!("cannot capture File '{name}' in a closure"));
                    }
                }
                let explicit_ret = if *ret_fallible {
                    let inner = ret
                        .as_ref()
                        .map(|rt| {
                            Ty::from_type_expr(rt, &self.enum_names, &self.class_names, &self.trait_names)
                        })
                        .unwrap_or(Ty::Unit);
                    Some(Ty::Fallible(Box::new(inner)))
                } else {
                    ret.as_ref().map(|rt| {
                        Ty::from_type_expr(rt, &self.enum_names, &self.class_names, &self.trait_names)
                    })
                };
                let prev_ret_fallible = self.current_ret_fallible;
                let prev_ret_ty = self.current_ret_ty.clone();
                let prev_inferred = self.inferred_lambda_ret.take();
                let prev_loop_depth = std::mem::replace(&mut self.loop_depth, 0);
                self.current_ret_fallible = *ret_fallible;
                self.current_ret_ty = explicit_ret.clone().unwrap_or(Ty::Unknown);
                self.lambda_bases.push(self.scopes.len());
                self.push_scope();
                for (p, pt) in params.iter().zip(param_tys.iter()) {
                    self.validate_ty(pt, p.span);
                    self.define(p.name.clone(), pt.clone(), false);
                }
                if let Some(et) = &explicit_ret {
                    self.validate_ty(et, *span);
                }
                let mut expr_ret = Ty::Unit;
                for (i, s) in body.iter().enumerate() {
                    if *is_expr && i + 1 == body.len() {
                        if let Stmt::Expr(e, _) = s {
                            expr_ret = self.check_expr(e);
                            continue;
                        }
                    }
                    self.check_stmt(s);
                }
                self.pop_scope();
                self.lambda_bases.pop();
                self.loop_depth = prev_loop_depth;
                let inferred = self.inferred_lambda_ret.take();
                self.inferred_lambda_ret = prev_inferred;
                self.current_ret_fallible = prev_ret_fallible;
                self.current_ret_ty = prev_ret_ty;
                let ret_ty = if let Some(t) = explicit_ret {
                    if *is_expr && !self.ty_compatible(&t, &expr_ret) {
                        self.err(
                            *span,
                            format!("lambda return type mismatch: expected {t:?}, got {expr_ret:?}"),
                        );
                    }
                    t
                } else if *is_expr {
                    expr_ret
                } else {
                    inferred.unwrap_or(Ty::Unit)
                };
                Ty::Fn(param_tys, Box::new(ret_ty))
            }
        }
    }
}
