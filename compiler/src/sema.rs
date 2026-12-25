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
    Set(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    Chan(Box<Ty>),
    Optional(Box<Ty>),
    Fallible(Box<Ty>),
    /// First-class function/closure: `fn(params...) -> ret`.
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
            TypeExpr::Fn { params, ret } => Ty::Fn(
                params
                    .iter()
                    .map(|p| Ty::from_type_expr(p, enums, classes, traits))
                    .collect(),
                Box::new(
                    ret.as_ref()
                        .map(|r| Ty::from_type_expr(r, enums, classes, traits))
                        .unwrap_or(Ty::Unit),
                ),
            ),
            TypeExpr::Named(name, args) => match name.as_str() {
                "int" => Ty::Int,
                "float" => Ty::Float,
                "bool" => Ty::Bool,
                "str" => Ty::Str,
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
            allow_internal_builtins: false,
            lambda_bases: Vec::new(),
        }
    }

    pub fn check_program(&mut self, prog: &Program) -> Result<(), Vec<SemaError>> {
        // First pass: register declarations.
        for item in &prog.items {
            match item {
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
                Item::Enum(_) | Item::Trait(_) => {}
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
                                "method '{}' in '{trait_name}' for '{class_name}' has mismatched 'var fn' modifier",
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
            Ty::Array(inner) | Ty::Optional(inner) | Ty::Fallible(inner) | Ty::Chan(inner) => {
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
                    Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Enum(_) | Ty::Path | Ty::Unknown
                ) {
                    self.err(
                        span,
                        format!(
                            "unsupported Map value type: {v:?} (allowed: int, float, bool, str, enum)"
                        ),
                    );
                }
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
            // Reference arrays, Sets, Maps, OS File handles, and dyn Traits cannot safely cross tasks.
            Ty::Array(_) | Ty::Set(_) | Ty::Map(_, _) | Ty::File | Ty::Trait(_) | Ty::Fn(_, _) | Ty::Unknown => false,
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
                if matches!(op, AssignOp::Assign) && !self.ty_compatible(&target_ty, &val_ty) {
                    self.err(
                        *span,
                        format!("assignment type mismatch: expected {target_ty:?}, got {val_ty:?}"),
                    );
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
                self.check_expr(expr);
            }
            Stmt::Break(span) | Stmt::Continue(span) => {
                if self.loop_depth == 0 {
                    self.err(*span, "'break'/'continue' is only allowed inside a loop");
                }
            }
            Stmt::Defer(e, _) => {
                self.check_expr(e);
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
            Stmt::ForIn { var_name, iter, body, .. } => {
                let iter_ty = self.check_expr(iter);
                let elem_ty = match iter_ty {
                    Ty::Array(inner) => *inner,
                    Ty::Set(inner) => *inner,
                    Ty::Map(k, _) => *k,
                    _ => Ty::Int,
                };
                let pushed_col = if let Expr::Ident(name, _) = iter {
                    self.iterated_collections.push(name.clone());
                    true
                } else {
                    false
                };
                self.push_scope();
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
                                format!("cannot mutate field '{name}' in non-'var fn' method"),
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
                            format!("cannot mutate field '{field}' in non-'var fn' method"),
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
                    } else if let Some(info) = self.lookup(name) {
                        if !info.is_var {
                            self.err(
                                span,
                                format!("cannot mutate element of immutable 'let' variable '{name}'"),
                            );
                        }
                    }
                }
                self.check_expr(index);
                match obj_ty {
                    Ty::Array(inner) => *inner,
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
                } else if self.fns.contains_key(name)
                    || self.class_names.contains(name)
                    || self.enum_names.contains(name)
                    || matches!(
                        name.as_str(),
                        "print"
                            | "println"
                            | "parseInt"
                            | "parseFloat"
                            | "int"
                            | "float"
                            | "str"
                            | "openFile"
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
                            | "Map"
                            | "Channel"
                            | "self"
                    )
                    || (self.allow_internal_builtins && name == "gc")
                {
                    Ty::Unknown
                } else {
                    self.err(*span, format!("undefined identifier '{name}'"));
                    Ty::Unknown
                }
            }
            Expr::EnumShorthand(_, _) => Ty::Unknown,
            Expr::Array(elems, _) => {
                let mut elem_ty = Ty::Unknown;
                for e in elems {
                    let t = self.check_expr(e);
                    if elem_ty == Ty::Unknown {
                        elem_ty = t;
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
                // Inline collection lambdas: `.filter(x => ...)`, `.map(x => ...)`, `.forEach(x => ...)`.
                if let Expr::Field { object, field, .. } = callee.as_ref() {
                    if matches!(field.as_str(), "filter" | "map" | "forEach")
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
                        } = &args[0].value
                        {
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
                                (None, "filter") => Ty::Bool,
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
                                "map" => Ty::Array(Box::new(r_ty)),
                                _ => Ty::Unit,
                            };
                        }
                    }
                }
                let arg_tys: Vec<Ty> = args.iter().map(|a| self.check_expr(&a.value)).collect();
                if let Expr::Field { object, field, .. } = callee.as_ref() {
                    if let Expr::Ident(mod_name, _) = object.as_ref() {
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
                        if mod_name == "fs" && field == "read" {
                            return Ty::Fallible(Box::new(Ty::Str));
                        }
                        if mod_name == "fs" && field == "write" {
                            return Ty::Fallible(Box::new(Ty::Unit));
                        }
                        if mod_name == "fs" && field == "exists" {
                            return Ty::Bool;
                        }
                        if mod_name == "sys" && field == "args" {
                            return Ty::Array(Box::new(Ty::Str));
                        }
                        if mod_name == "sys" && field == "env" {
                            return Ty::Optional(Box::new(Ty::Str));
                        }
                        if mod_name == "sys" && field == "exit" {
                            return Ty::Unit;
                        }
                        if mod_name == "io" && field == "readLine" {
                            return Ty::Optional(Box::new(Ty::Str));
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
                                                    format!("cannot call 'var fn {field}' on immutable 'let' variable '{name}'"),
                                                );
                                            }
                                        }
                                    }
                                }
                                return self.ret_to_ty(&m.ret);
                            } else {
                                self.err(*span, format!("trait '{t_name}' has no method '{field}'"));
                            }
                        }
                        return Ty::Unknown;
                    }
                    // Channel.send requires a transitively sendable value!
                    if let Ty::Chan(_) = &obj_ty {
                        if field == "send" {
                            if let Some(arg) = args.first() {
                                let arg_ty = self.check_expr(&arg.value);
                                let mut vis = HashSet::new();
                                if !self.is_sendable(&arg_ty, &mut vis) {
                                    self.err(
                                        *span,
                                        format!("cannot send non-sendable value of type '{arg_ty:?}' through Channel (mutable field or 'var fn')"),
                                    );
                                }
                            }
                            return Ty::Unit;
                        }
                        if field == "recv" {
                            if let Ty::Chan(inner) = obj_ty {
                                return Ty::Optional(inner);
                            }
                        }
                        if field == "close" {
                            return Ty::Unit;
                        }
                    }
                    if matches!(&obj_ty, Ty::Str) {
                        return match field.as_str() {
                            "len" => Ty::Int,
                            "trim" | "strip" | "replace" | "upper" | "lower" => Ty::Str,
                            "split" => Ty::Array(Box::new(Ty::Str)),
                            "contains" | "startsWith" | "endsWith" => Ty::Bool,
                            _ => Ty::Unknown,
                        };
                    }
                    // Direct mutation of iterated collection in `for` (append/pop/clear/insert/remove/swap/sort).
                    if let Expr::Ident(name, _) = object.as_ref() {
                        if self.iterated_collections.contains(name)
                            && matches!(
                                field.as_str(),
                                "append" | "pop" | "clear" | "remove" | "insert" | "push" | "swap" | "sort" | "add" | "set"
                            )
                        {
                            self.err(
                                *span,
                                format!("cannot directly mutate collection '{name}' while iterating over it in 'for'"),
                            );
                        }
                    }
                    if let Ty::Array(inner) = &obj_ty {
                        if matches!(field.as_str(), "filter" | "map" | "forEach") {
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
                                        "map" => Ty::Array(ret.clone()),
                                        _ => Ty::Unit,
                                    };
                                }
                                Some(other) => {
                                    self.err(
                                        *span,
                                        format!(
                                            "'.{field}' expects an inline lambda or a fn(...) closure, got {other:?}"
                                        ),
                                    );
                                    return Ty::Unknown;
                                }
                                None => {}
                            }
                        }
                        if field == "get" {
                            return Ty::Optional(inner.clone());
                        }
                        if field == "len" {
                            return Ty::Int;
                        }
                        if field == "join" {
                            return Ty::Str;
                        }
                        if field == "swap" || field == "sort" {
                            return Ty::Unit;
                        }
                        if field == "sorted" {
                            return Ty::Array(inner.clone());
                        }
                    }
                    if let Ty::Set(_inner) = &obj_ty {
                        if field == "add" {
                            return Ty::Unit;
                        }
                        if field == "remove" || field == "contains" {
                            return Ty::Bool;
                        }
                        if field == "len" {
                            return Ty::Int;
                        }
                    }
                    if let Ty::Map(key_ty, val_ty) = &obj_ty {
                        if field == "get" {
                            return Ty::Optional(val_ty.clone());
                        }
                        if field == "has" || field == "remove" {
                            return Ty::Bool;
                        }
                        if field == "set" {
                            return Ty::Unit;
                        }
                        if field == "len" {
                            return Ty::Int;
                        }
                        if field == "keys" {
                            return Ty::Array(key_ty.clone());
                        }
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
                                            format!("cannot call 'var fn {field}' from non-'var fn' method"),
                                        );
                                    } else if let Some(vinfo) = self.lookup(name) {
                                        if !vinfo.is_var {
                                            self.err(
                                                *span,
                                                format!("cannot call 'var fn {field}' on immutable 'let' variable '{name}'"),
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
                    return Ty::Unknown;
                }
                if let Expr::Ident(name, _) = callee.as_ref() {
                    if let Some(Ty::Fn(params, ret)) = self.lookup(name).map(|i| i.ty.clone()) {
                        self.check_closure_call(&params, &ret, args, *span);
                        return *ret;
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
                            if !matches!(
                                at,
                                Ty::Int
                                    | Ty::Float
                                    | Ty::Bool
                                    | Ty::Str
                                    | Ty::Path
                                    | Ty::Enum(_)
                                    | Ty::Class(_)
                                    | Ty::Array(_)
                                    | Ty::Unknown
                            ) {
                                self.err(*span, format!("str does not support {at:?} yet"));
                            }
                        }
                        return Ty::Str;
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
            Expr::Index { object, index, .. } => {
                let obj_ty = self.check_expr(object);
                self.check_expr(index);
                match obj_ty {
                    Ty::Array(inner) => *inner,
                    _ => Ty::Unknown,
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
            Expr::Unary { expr: inner, .. } => self.check_expr(inner),
            Expr::Binary { op, lhs, rhs, span } => {
                let lt = self.check_expr(lhs);
                let rt = self.check_expr(rhs);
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
                        Ty::Bool
                    }
                    BinOp::In => {
                        match &rt {
                            Ty::Set(elem) => {
                                if !self.ty_compatible(elem, &lt) {
                                    self.err(*span, format!("'in' type mismatch: {lt:?} not compatible with set element {elem:?}"));
                                }
                            }
                            Ty::Unknown => {}
                            other => {
                                self.err(*span, format!("right-hand side of 'in' must be a Set, got {other:?}"));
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
                            if !self.ty_compatible(&lt, &rt) {
                                self.err(
                                    *span,
                                    format!("cannot apply '+' to {lt:?} and {rt:?}"),
                                );
                            }
                            lt
                        }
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
                            Ty::Set(elem) => {
                                if !self.ty_compatible(elem, &prev) {
                                    self.err(*span, format!("'in' type mismatch: {prev:?} not compatible with set element {elem:?}"));
                                }
                            }
                            Ty::Unknown => {}
                            other => {
                                self.err(*span, format!("right-hand side of 'in' must be a Set, got {other:?}"));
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
                match rhs {
                    OrRhs::Value(v) => {
                        self.check_expr(v);
                    }
                    OrRhs::Return(opt) => {
                        if let Some(e) = opt {
                            self.check_expr(e);
                        }
                    }
                    OrRhs::Fail(e) => {
                        if !self.current_ret_fallible {
                            self.err(*span, "'or fail' is only allowed in functions returning '!' or 'T!'");
                        }
                        self.check_expr(e);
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
                                        self.err(
                                            arm.span,
                                            format!("unknown variant '.{v}' for enum '{en}'"),
                                        );
                                    }
                                    seen.insert(v.clone());
                                }
                                SwitchPattern::Default => has_default = true,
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
                }
                let mut res_ty = Ty::Unknown;
                for arm in arms {
                    let t = self.check_expr(&arm.body);
                    if res_ty == Ty::Unknown {
                        res_ty = t;
                    }
                }
                res_ty
            }
            Expr::Lambda { params, ret, body, is_expr, span } => {
                if params.iter().any(|p| p.ty.is_none()) {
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
                            .unwrap_or(Ty::Unknown)
                    })
                    .collect();
                for name in crate::ast::lambda_free_vars(params, body) {
                    if let Some(Ty::File) = self.lookup(&name).map(|i| i.ty.clone()) {
                        self.err(*span, format!("cannot capture File '{name}' in a closure"));
                    }
                }
                let explicit_ret = ret.as_ref().map(|rt| {
                    Ty::from_type_expr(rt, &self.enum_names, &self.class_names, &self.trait_names)
                });
                let prev_ret_fallible = self.current_ret_fallible;
                let prev_ret_ty = self.current_ret_ty.clone();
                let prev_inferred = self.inferred_lambda_ret.take();
                self.current_ret_fallible = false;
                self.current_ret_ty = explicit_ret.clone().unwrap_or(Ty::Unknown);
                self.lambda_bases.push(self.scopes.len());
                self.push_scope();
                for (p, pt) in params.iter().zip(param_tys.iter()) {
                    self.define(p.name.clone(), pt.clone(), false);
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
