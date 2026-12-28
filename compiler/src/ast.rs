use crate::lexer::Span;

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub imports: Vec<ImportDecl>,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportDecl {
    pub path: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Const(ConstDecl),
    Enum(EnumDecl),
    Class(ClassDecl),
    Trait(TraitDecl),
    Impl(ImplDecl),
    Fn(FnDecl),
    ExternFn(ExternFnDecl),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConstDecl {
    pub is_pub: bool,
    pub name: String,
    pub ty: Option<TypeExpr>,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExternFnDecl {
    pub is_pub: bool,
    pub lib: String,
    pub name: String,
    pub symbol: String,
    pub params: Vec<Param>,
    pub ret: RetType,
    pub c_param_tys: Vec<String>,
    pub c_ret_ty: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitDecl {
    pub is_pub: bool,
    pub name: String,
    pub methods: Vec<TraitMethodSig>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitMethodSig {
    pub is_var: bool,
    pub name: String,
    pub params: Vec<Param>,
    pub ret: RetType,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImplDecl {
    pub trait_name: String,
    pub class_name: String,
    pub methods: Vec<FnDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDecl {
    pub is_pub: bool,
    pub name: String,
    pub variants: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassDecl {
    pub is_pub: bool,
    pub name: String,
    pub traits: Vec<String>,
    pub header_fields: Vec<FieldDecl>,
    pub body_fields: Vec<FieldDecl>,
    pub methods: Vec<FnDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDecl {
    pub is_pub: bool,
    pub is_var: bool,
    pub name: String,
    pub ty: TypeExpr,
    pub default: Option<Expr>,
    pub alias: Option<String>, // `as "X-API-Key"`
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnDecl {
    pub is_pub: bool,
    pub is_var: bool, // `var fun`
    pub name: String,
    pub type_params: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub ret: RetType,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeParam {
    pub name: String,
    pub bounds: Vec<String>, // `T: Trait1 + Trait2`
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub is_var: bool,
    pub name: String,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RetType {
    Unit,
    FallibleUnit, // `-> !`
    Value(TypeExpr),
    FallibleValue(TypeExpr), // `-> T!`
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeExpr {
    Named(String, Vec<TypeExpr>),
    Array(Box<TypeExpr>),
    Set(Box<TypeExpr>), // `{T}`
    Optional(Box<TypeExpr>), // `T?`
    /// Function / closure type: `fun(T1, T2) -> R`, `fun(T1, T2) -> R!`, `fun(T1, T2) -> !`, or `fun(T1, T2)`.
    Fn {
        params: Vec<TypeExpr>,
        ret: Option<Box<TypeExpr>>,
        fallible: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Let {
        is_var: bool,
        name: String,
        ty: Option<TypeExpr>,
        init: Expr,
        span: Span,
    },
    Assign {
        target: Expr,
        op: AssignOp,
        value: Expr,
        span: Span,
    },
    Return(Option<Expr>, Span),
    Fail(Expr, Span),
    Break(Span),
    Continue(Span),
    Defer(Expr, Span),
    Arena(Vec<Stmt>, Span),
    If {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Option<Vec<Stmt>>,
        span: Span,
    },
    IfLet {
        name: String,
        expr: Expr,
        then_body: Vec<Stmt>,
        else_body: Option<Vec<Stmt>>,
        span: Span,
    },
    ForWhile {
        cond: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    ForIn {
        key_var: Option<String>,
        var_name: String,
        iter: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    Expr(Expr, Span),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    PlusEq,
    MinusEq,
    MulEq,
    DivEq,
    ModEq,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    UShrEq,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Int(i64, Span),
    Float(f64, Span),
    Bool(bool, Span),
    Null(Span),
    Str(String, Span),
    InterpStr(Vec<InterpSegment>, Span),
    Ident(String, Span),
    EnumShorthand(String, Span), // `.Ready`
    Array(Vec<Expr>, Span),
    Set(Vec<Expr>, Span),
    Map(Vec<(Expr, Expr)>, Span),
    New {
        class_name: String,
        args: Vec<CallArg>,
        span: Span,
    },
    Call {
        callee: Box<Expr>,
        type_args: Vec<TypeExpr>,
        args: Vec<CallArg>,
        span: Span,
    },
    Field {
        object: Box<Expr>,
        field: String,
        span: Span,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
        span: Span,
    },
    Slice {
        object: Box<Expr>,
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        span: Span,
    },
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        inclusive: bool,
        span: Span,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
        span: Span,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
        span: Span,
    },
    ChainedCmp {
        first: Box<Expr>,
        ops: Vec<(BinOp, Expr)>,
        span: Span,
    },
    Or {
        lhs: Box<Expr>,
        rhs: OrRhs,
        span: Span,
    },
    /// Postfix `expr?`: propagate an error (`T!`) or `null` (`T?`) out of the current function.
    Try {
        expr: Box<Expr>,
        span: Span,
    },
    Switch {
        scrutinee: Box<Expr>,
        arms: Vec<SwitchArm>,
        span: Span,
    },
    If {
        cond: Box<Expr>,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
        span: Span,
    },
    Lambda {
        params: Vec<LambdaParam>,
        ret: Option<TypeExpr>,
        ret_fallible: bool,
        body: Vec<Stmt>,
        is_expr: bool,
        span: Span,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct LambdaParam {
    pub name: String,
    pub ty: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InterpSegment {
    Text(String),
    Expr { expr: Expr, debug: bool }, // `{expr}` vs `{expr=}`
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallArg {
    pub is_var: bool,
    pub name: Option<String>,
    pub value: Expr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    In,
    And,
    Or,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OrRhs {
    Value(Box<Expr>),
    Retry(Box<Expr>),
    Return(Option<Box<Expr>>),
    Fail(Box<Expr>),
    Break,
    Continue,
    Block(Vec<Stmt>),
    ErrBlock { err_name: String, body: Vec<Stmt> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchArm {
    pub pattern: SwitchPattern,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SwitchPattern {
    Variant(String),
    Int(i64),
    Str(String),
    Bool(bool),
    Default,
}

impl Expr {
    pub fn span(&self) -> Span {
        match self {
            Expr::Int(_, s)
            | Expr::Float(_, s)
            | Expr::Bool(_, s)
            | Expr::Null(s)
            | Expr::Str(_, s)
            | Expr::InterpStr(_, s)
            | Expr::Ident(_, s)
            | Expr::EnumShorthand(_, s)
            | Expr::Array(_, s)
            | Expr::Set(_, s)
            | Expr::Map(_, s)
            | Expr::New { span: s, .. }
            | Expr::Call { span: s, .. }
            | Expr::Field { span: s, .. }
            | Expr::Index { span: s, .. }
            | Expr::Slice { span: s, .. }
            | Expr::Range { span: s, .. }
            | Expr::Unary { span: s, .. }
            | Expr::Binary { span: s, .. }
            | Expr::ChainedCmp { span: s, .. }
            | Expr::Lambda { span: s, .. }
            | Expr::Or { span: s, .. }
            | Expr::Try { span: s, .. }
            | Expr::Switch { span: s, .. }
            | Expr::If { span: s, .. } => *s,
        }
    }
}

/// Free variable names referenced in a lambda body, in first-occurrence order.
/// Names bound by lambda parameters or local declarations inside the body are excluded.
pub fn lambda_free_vars(params: &[LambdaParam], body: &[Stmt]) -> Vec<String> {
    let mut scopes: Vec<std::collections::HashSet<String>> =
        vec![params.iter().map(|p| p.name.clone()).collect()];
    let mut free: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for s in body {
        free_stmt(s, &mut scopes, &mut free, &mut seen);
    }
    free
}

fn note_free(
    name: &str,
    scopes: &[std::collections::HashSet<String>],
    free: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
) {
    if scopes.iter().any(|s| s.contains(name)) {
        return;
    }
    if seen.insert(name.to_string()) {
        free.push(name.to_string());
    }
}

fn free_stmt(
    s: &Stmt,
    scopes: &mut Vec<std::collections::HashSet<String>>,
    free: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
) {
    match s {
        Stmt::Let { name, init, .. } => {
            free_expr(init, scopes, free, seen);
            scopes.last_mut().unwrap().insert(name.clone());
        }
        Stmt::Assign { target, value, .. } => {
            free_expr(target, scopes, free, seen);
            free_expr(value, scopes, free, seen);
        }
        Stmt::Return(Some(e), _) | Stmt::Fail(e, _) | Stmt::Defer(e, _) | Stmt::Expr(e, _) => {
            free_expr(e, scopes, free, seen);
        }
        Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
        Stmt::Arena(body, _) => {
            scopes.push(std::collections::HashSet::new());
            for st in body {
                free_stmt(st, scopes, free, seen);
            }
            scopes.pop();
        }
        Stmt::If { cond, then_body, else_body, .. } => {
            free_expr(cond, scopes, free, seen);
            scopes.push(std::collections::HashSet::new());
            for st in then_body {
                free_stmt(st, scopes, free, seen);
            }
            scopes.pop();
            if let Some(eb) = else_body {
                scopes.push(std::collections::HashSet::new());
                for st in eb {
                    free_stmt(st, scopes, free, seen);
                }
                scopes.pop();
            }
        }
        Stmt::IfLet { name, expr, then_body, else_body, .. } => {
            free_expr(expr, scopes, free, seen);
            let mut inner = std::collections::HashSet::new();
            inner.insert(name.clone());
            scopes.push(inner);
            for st in then_body {
                free_stmt(st, scopes, free, seen);
            }
            scopes.pop();
            if let Some(eb) = else_body {
                scopes.push(std::collections::HashSet::new());
                for st in eb {
                    free_stmt(st, scopes, free, seen);
                }
                scopes.pop();
            }
        }
        Stmt::ForWhile { cond, body, .. } => {
            free_expr(cond, scopes, free, seen);
            scopes.push(std::collections::HashSet::new());
            for st in body {
                free_stmt(st, scopes, free, seen);
            }
            scopes.pop();
        }
        Stmt::ForIn { key_var, var_name, iter, body, .. } => {
            free_expr(iter, scopes, free, seen);
            let mut inner = std::collections::HashSet::new();
            if let Some(kv) = key_var {
                inner.insert(kv.clone());
            }
            inner.insert(var_name.clone());
            scopes.push(inner);
            for st in body {
                free_stmt(st, scopes, free, seen);
            }
            scopes.pop();
        }
    }
}

fn free_expr(
    e: &Expr,
    scopes: &mut Vec<std::collections::HashSet<String>>,
    free: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
) {
    match e {
        Expr::Ident(name, _) => note_free(name, scopes, free, seen),
        Expr::InterpStr(segs, _) => {
            for seg in segs {
                if let InterpSegment::Expr { expr, .. } = seg {
                    free_expr(expr, scopes, free, seen);
                }
            }
        }
        Expr::Array(es, _) | Expr::Set(es, _) => {
            for x in es {
                free_expr(x, scopes, free, seen);
            }
        }
        Expr::Map(entries, _) => {
            for (k, v) in entries {
                free_expr(k, scopes, free, seen);
                free_expr(v, scopes, free, seen);
            }
        }
        Expr::New { args, .. } => {
            for a in args {
                free_expr(&a.value, scopes, free, seen);
            }
        }
        Expr::Call { callee, args, .. } => {
            free_expr(callee, scopes, free, seen);
            for a in args {
                free_expr(&a.value, scopes, free, seen);
            }
        }
        Expr::Field { object, .. } => free_expr(object, scopes, free, seen),
        Expr::Index { object, index, .. } => {
            free_expr(object, scopes, free, seen);
            free_expr(index, scopes, free, seen);
        }
        Expr::Slice { object, start, end, .. } => {
            free_expr(object, scopes, free, seen);
            if let Some(s) = start {
                free_expr(s, scopes, free, seen);
            }
            if let Some(en) = end {
                free_expr(en, scopes, free, seen);
            }
        }
        Expr::Range { start, end, .. } => {
            free_expr(start, scopes, free, seen);
            free_expr(end, scopes, free, seen);
        }
        Expr::Unary { expr, .. } | Expr::Try { expr, .. } => {
            free_expr(expr, scopes, free, seen);
        }
        Expr::Binary { lhs, rhs, .. } => {
            free_expr(lhs, scopes, free, seen);
            free_expr(rhs, scopes, free, seen);
        }
        Expr::ChainedCmp { first, ops, .. } => {
            free_expr(first, scopes, free, seen);
            for (_, rhs) in ops {
                free_expr(rhs, scopes, free, seen);
            }
        }
        Expr::Or { lhs, rhs, .. } => {
            free_expr(lhs, scopes, free, seen);
            match rhs {
                OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => free_expr(v, scopes, free, seen),
                OrRhs::Return(Some(v)) => free_expr(v, scopes, free, seen),
                OrRhs::Return(None) | OrRhs::Break | OrRhs::Continue => {}
                OrRhs::Block(body) => {
                    scopes.push(std::collections::HashSet::new());
                    for st in body {
                        free_stmt(st, scopes, free, seen);
                    }
                    scopes.pop();
                }
                OrRhs::ErrBlock { err_name, body } => {
                    let mut inner = std::collections::HashSet::new();
                    inner.insert(err_name.clone());
                    scopes.push(inner);
                    for st in body {
                        free_stmt(st, scopes, free, seen);
                    }
                    scopes.pop();
                }
            }
        }
        Expr::Switch { scrutinee, arms, .. } => {
            free_expr(scrutinee, scopes, free, seen);
            for a in arms {
                free_expr(&a.body, scopes, free, seen);
            }
        }
        Expr::If { cond, then_body, else_body, .. } => {
            free_expr(cond, scopes, free, seen);
            scopes.push(std::collections::HashSet::new());
            for st in then_body {
                free_stmt(st, scopes, free, seen);
            }
            scopes.pop();
            scopes.push(std::collections::HashSet::new());
            for st in else_body {
                free_stmt(st, scopes, free, seen);
            }
            scopes.pop();
        }
        Expr::Lambda { params, body, .. } => {
            let inner: std::collections::HashSet<String> =
                params.iter().map(|p| p.name.clone()).collect();
            scopes.push(inner);
            for st in body {
                free_stmt(st, scopes, free, seen);
            }
            scopes.pop();
        }
        Expr::Int(..)
        | Expr::Float(..)
        | Expr::Bool(..)
        | Expr::Null(..)
        | Expr::Str(..)
        | Expr::EnumShorthand(..) => {}
    }
}
