use crate::ast::*;
use crate::lexer::{Span, Token, TokenKind};

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: parse error: {}", self.span.line, self.span.col, self.message)
    }
}

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    no_range: bool,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0, no_range: false }
    }

    fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos < self.tokens.len().saturating_sub(1) {
            self.pos += 1;
        }
        tok
    }

    fn check(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(&self.peek().kind) == std::mem::discriminant(kind)
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: &TokenKind, msg: &str) -> Result<Token, ParseError> {
        if self.check(kind) {
            Ok(self.advance())
        } else {
            Err(ParseError {
                message: format!("expected {msg}, got {:?}", self.peek().kind),
                span: self.peek().span,
            })
        }
    }

    fn expect_ident(&mut self, msg: &str) -> Result<(String, Span), ParseError> {
        match self.peek().kind.clone() {
            TokenKind::Ident(name) => {
                let span = self.advance().span;
                Ok((name, span))
            }
            _ => Err(ParseError {
                message: format!("expected {msg}, got {:?}", self.peek().kind),
                span: self.peek().span,
            }),
        }
    }

    pub fn parse_program(&mut self) -> Result<Program, ParseError> {
        let mut imports = Vec::new();
        while self.check(&TokenKind::KwImport) {
            imports.push(self.parse_import()?);
        }
        let mut items = Vec::new();
        while !self.check(&TokenKind::Eof) {
            self.parse_items(&mut items)?;
        }
        Ok(Program { imports, items })
    }

    fn parse_import(&mut self) -> Result<ImportDecl, ParseError> {
        let kw = self.expect(&TokenKind::KwImport, "'import'")?;
        let mut path = Vec::new();
        let (first, _) = self.expect_ident("module path segment")?;
        path.push(first);
        while self.eat(&TokenKind::Dot) {
            let (seg, _) = self.expect_ident("module path segment")?;
            path.push(seg);
        }
        self.expect(&TokenKind::Semi, "';'")?;
        Ok(ImportDecl { path, span: kw.span })
    }

    fn parse_items(&mut self, out: &mut Vec<Item>) -> Result<(), ParseError> {
        let is_pub = self.eat(&TokenKind::KwPub);
        match self.peek().kind {
            TokenKind::KwConst => out.push(Item::Const(self.parse_const(is_pub)?)),
            TokenKind::KwEnum => out.push(Item::Enum(self.parse_enum(is_pub)?)),
            TokenKind::KwClass => out.push(Item::Class(self.parse_class(is_pub)?)),
            TokenKind::KwTrait => out.push(Item::Trait(self.parse_trait(is_pub)?)),
            TokenKind::KwImpl => out.push(Item::Impl(self.parse_impl()?)),
            TokenKind::KwExtern => self.parse_extern(is_pub, out)?,
            TokenKind::KwVar | TokenKind::KwFun => {
                let is_var = self.eat(&TokenKind::KwVar);
                out.push(Item::Fn(self.parse_fn(is_pub, is_var)?));
            }
            _ => {
                return Err(ParseError {
                    message: format!("expected top-level item, got {:?}", self.peek().kind),
                    span: self.peek().span,
                });
            }
        }
        Ok(())
    }

    fn map_ffi_type(name: &str, span: Span) -> Result<(TypeExpr, String), ParseError> {
        let (cune_name, c_abi) = match name {
            "int" | "i64" | "u64" | "usize" => ("int", "i64"),
            "i32" => ("int", "i32"),
            "u32" => ("int", "u32"),
            "i16" => ("int", "i16"),
            "u16" => ("int", "u16"),
            "i8" => ("int", "i8"),
            "u8" => ("int", "u8"),
            "ptr" => ("int", "ptr"),
            "float" | "f64" => ("float", "f64"),
            "f32" => ("float", "f32"),
            "bool" => ("bool", "bool"),
            "str" => ("str", "str"),
            other => {
                return Err(ParseError {
                    message: format!(
                        "unsupported extern type '{other}' (allowed: int, i64, u64, usize, i32, u32, i16, u16, i8, u8, ptr, float, f64, f32, bool, str)"
                    ),
                    span,
                });
            }
        };
        Ok((TypeExpr::Named(cune_name.to_string(), Vec::new()), c_abi.to_string()))
    }

    fn parse_extern_sig(&mut self, is_pub: bool, lib: &str) -> Result<ExternFnDecl, ParseError> {
        let m_pub = self.eat(&TokenKind::KwPub) || is_pub;
        let kw = self.expect(&TokenKind::KwFun, "'fun'")?;
        let (name, _) = self.expect_ident("extern function name")?;
        self.expect(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        let mut c_param_tys = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
            let (p_name, p_span) = self.expect_ident("parameter name")?;
            self.expect(&TokenKind::Colon, "':'")?;
            let (ty_name, ty_span) = self.expect_ident("extern parameter type")?;
            let (p_ty, c_ty) = Self::map_ffi_type(&ty_name, ty_span)?;
            params.push(Param { is_var: false, name: p_name, ty: p_ty, span: p_span });
            c_param_tys.push(c_ty);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        let (ret, c_ret_ty) = if self.eat(&TokenKind::Arrow) {
            let (rt_name, rt_span) = self.expect_ident("extern return type")?;
            let (rt_expr, c_rt) = Self::map_ffi_type(&rt_name, rt_span)?;
            (RetType::Value(rt_expr), Some(c_rt))
        } else {
            (RetType::Unit, None)
        };
        let symbol = if self.eat(&TokenKind::KwAs) {
            match self.advance().kind {
                TokenKind::StrLit(s) => s,
                other => {
                    return Err(ParseError {
                        message: format!("expected string literal after 'as', got {other:?}"),
                        span: self.peek().span,
                    });
                }
            }
        } else {
            name.clone()
        };
        self.eat(&TokenKind::Semi);
        Ok(ExternFnDecl {
            is_pub: m_pub,
            lib: lib.to_string(),
            name,
            symbol,
            params,
            ret,
            c_param_tys,
            c_ret_ty,
            span: kw.span,
        })
    }

    fn parse_extern(&mut self, is_pub: bool, out: &mut Vec<Item>) -> Result<(), ParseError> {
        self.expect(&TokenKind::KwExtern, "'extern'")?;
        let lib = match self.peek().kind.clone() {
            TokenKind::StrLit(s) => {
                self.advance();
                s
            }
            _ => String::new(),
        };
        if self.eat(&TokenKind::LBrace) {
            while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                out.push(Item::ExternFn(self.parse_extern_sig(is_pub, &lib)?));
            }
            self.expect(&TokenKind::RBrace, "'}'")?;
        } else {
            out.push(Item::ExternFn(self.parse_extern_sig(is_pub, &lib)?));
        }
        Ok(())
    }

    fn parse_const(&mut self, is_pub: bool) -> Result<ConstDecl, ParseError> {
        let kw = self.expect(&TokenKind::KwConst, "'const'")?;
        let (name, _) = self.expect_ident("constant name")?;
        let ty = if self.eat(&TokenKind::Colon) {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(&TokenKind::Eq, "'='")?;
        let value = self.parse_expr()?;
        self.expect(&TokenKind::Semi, "';'")?;
        Ok(ConstDecl { is_pub, name, ty, value, span: kw.span })
    }

    fn parse_enum(&mut self, is_pub: bool) -> Result<EnumDecl, ParseError> {
        let kw = self.expect(&TokenKind::KwEnum, "'enum'")?;
        let (name, _) = self.expect_ident("enum name")?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut variants = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let (v, _) = self.expect_ident("enum variant name")?;
            variants.push(v);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(EnumDecl { is_pub, name, variants, span: kw.span })
    }

    fn parse_class(&mut self, is_pub: bool) -> Result<ClassDecl, ParseError> {
        let kw = self.expect(&TokenKind::KwClass, "'class'")?;
        let (name, _) = self.expect_ident("class name")?;
        let mut header_fields = Vec::new();
        if self.eat(&TokenKind::LParen) {
            while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                header_fields.push(self.parse_field_decl(false)?);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "')'")?;
        }
        let mut traits = Vec::new();
        if self.eat(&TokenKind::Colon) {
            loop {
                let (t_name, _) = self.expect_ident("trait name")?;
                traits.push(t_name);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
        }
        let mut body_fields = Vec::new();
        let mut methods = Vec::new();
        if self.eat(&TokenKind::Semi) {
            // empty body: `class Config(...);`
        } else if self.check(&TokenKind::LBrace) {
            self.advance();
            while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                let m_pub = self.eat(&TokenKind::KwPub);
                if self.check(&TokenKind::KwFun)
                    || (self.check(&TokenKind::KwVar)
                        && self.peek_at(1).map(|t| &t.kind) == Some(&TokenKind::KwFun))
                {
                    let m_var = self.eat(&TokenKind::KwVar);
                    methods.push(self.parse_fn(m_pub, m_var)?);
                } else {
                    body_fields.push(self.parse_field_decl_with_pub(m_pub, true)?);
                }
            }
            self.expect(&TokenKind::RBrace, "'}'")?;
        } else if header_fields.is_empty() && traits.is_empty() {
            return Err(ParseError {
                message: format!(
                    "expected '{{' or ';' after class '{name}', got {:?}",
                    self.peek().kind
                ),
                span: self.peek().span,
            });
        }
        Ok(ClassDecl { is_pub, name, traits, header_fields, body_fields, methods, span: kw.span })
    }

    fn parse_trait(&mut self, is_pub: bool) -> Result<TraitDecl, ParseError> {
        let kw = self.expect(&TokenKind::KwTrait, "'trait'")?;
        let (name, _) = self.expect_ident("trait name")?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut methods = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let _m_pub = self.eat(&TokenKind::KwPub);
            let m_var = self.eat(&TokenKind::KwVar);
            let m_kw = self.expect(&TokenKind::KwFun, "'fun'")?;
            let (m_name, _) = self.expect_ident("trait method name")?;
            self.expect(&TokenKind::LParen, "'('")?;
            let mut params = Vec::new();
            while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                let p_var = self.eat(&TokenKind::KwVar);
                let (p_name, p_span) = self.expect_ident("parameter name")?;
                self.expect(&TokenKind::Colon, "':'")?;
                let p_ty = self.parse_type()?;
                params.push(Param { is_var: p_var, name: p_name, ty: p_ty, span: p_span });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "')'")?;
            let ret = if self.eat(&TokenKind::Arrow) {
                if self.eat(&TokenKind::Bang) {
                    RetType::FallibleUnit
                } else {
                    let ty = self.parse_type()?;
                    if self.eat(&TokenKind::Bang) {
                        RetType::FallibleValue(ty)
                    } else {
                        RetType::Value(ty)
                    }
                }
            } else {
                RetType::Unit
            };
            self.eat(&TokenKind::Semi);
            methods.push(TraitMethodSig {
                is_var: m_var,
                name: m_name,
                params,
                ret,
                span: m_kw.span,
            });
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(TraitDecl { is_pub, name, methods, span: kw.span })
    }

    fn parse_impl(&mut self) -> Result<ImplDecl, ParseError> {
        let kw = self.expect(&TokenKind::KwImpl, "'impl'")?;
        let (trait_name, _) = self.expect_ident("trait name")?;
        self.expect(&TokenKind::KwFor, "'for'")?;
        let (class_name, _) = self.expect_ident("class name")?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut methods = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let m_pub = self.eat(&TokenKind::KwPub);
            let m_var = self.eat(&TokenKind::KwVar);
            methods.push(self.parse_fn(m_pub, m_var)?);
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(ImplDecl { trait_name, class_name, methods, span: kw.span })
    }

    fn parse_field_decl(&mut self, require_semi: bool) -> Result<FieldDecl, ParseError> {
        let is_pub = self.eat(&TokenKind::KwPub);
        self.parse_field_decl_with_pub(is_pub, require_semi)
    }

    fn parse_field_decl_with_pub(
        &mut self,
        is_pub: bool,
        require_semi: bool,
    ) -> Result<FieldDecl, ParseError> {
        let span = self.peek().span;
        let is_var = if self.eat(&TokenKind::KwVar) {
            true
        } else if self.eat(&TokenKind::KwLet) {
            false
        } else {
            return Err(ParseError {
                message: format!("expected 'let' or 'var' in field declaration, got {:?}", self.peek().kind),
                span,
            });
        };
        let (name, _) = self.expect_ident("field name")?;
        self.expect(&TokenKind::Colon, "':'")?;
        let ty = self.parse_type()?;
        let alias = if self.eat(&TokenKind::KwAs) {
            match self.advance().kind {
                TokenKind::StrLit(s) => Some(s),
                other => {
                    return Err(ParseError {
                        message: format!("expected string literal after 'as', got {other:?}"),
                        span: self.peek().span,
                    });
                }
            }
        } else {
            None
        };
        let default = if self.eat(&TokenKind::Eq) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        if require_semi {
            self.expect(&TokenKind::Semi, "';'")?;
        }
        Ok(FieldDecl { is_pub, is_var, name, ty, default, alias, span })
    }

    fn parse_fn(&mut self, is_pub: bool, is_var: bool) -> Result<FnDecl, ParseError> {
        let kw = self.expect(&TokenKind::KwFun, "'fun'")?;
        let (name, _) = self.expect_ident("function name")?;
        let type_params = self.parse_type_params()?;
        self.expect(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
            let p_span = self.peek().span;
            let p_var = self.eat(&TokenKind::KwVar);
            let (p_name, _) = self.expect_ident("parameter name")?;
            self.expect(&TokenKind::Colon, "':'")?;
            let p_ty = self.parse_type()?;
            params.push(Param { is_var: p_var, name: p_name, ty: p_ty, span: p_span });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        let ret = if self.eat(&TokenKind::Arrow) {
            if self.eat(&TokenKind::Bang) {
                RetType::FallibleUnit
            } else {
                let ty = self.parse_type()?;
                if self.eat(&TokenKind::Bang) {
                    RetType::FallibleValue(ty)
                } else {
                    RetType::Value(ty)
                }
            }
        } else {
            RetType::Unit
        };
        let body = if self.eat(&TokenKind::FatArrow) {
            let sp = self.peek().span;
            let e = self.parse_expr()?;
            self.eat_stmt_semi(&e)?;
            if matches!(ret, RetType::Unit | RetType::FallibleUnit) {
                vec![Stmt::Expr(e, sp)]
            } else {
                vec![Stmt::Return(Some(e), sp)]
            }
        } else {
            self.parse_block()?
        };
        Ok(FnDecl { is_pub, is_var, name, type_params, params, ret, body, span: kw.span })
    }

    fn parse_type_params(&mut self) -> Result<Vec<TypeParam>, ParseError> {
        let mut params = Vec::new();
        if self.eat(&TokenKind::Lt) {
            while !self.check(&TokenKind::Gt) && !self.check(&TokenKind::Eof) {
                let (tp, tp_span) = self.expect_ident("type parameter")?;
                let mut bounds = Vec::new();
                if self.eat(&TokenKind::Colon) {
                    loop {
                        let (b, _) = self.expect_ident("trait bound")?;
                        bounds.push(b);
                        // Trait bounds are joined with `+`: `T: A + B`. The lexer keeps
                        // `+` as a plus token but rejects union `|` type syntax independently.
                        if !self.eat(&TokenKind::Plus) {
                            break;
                        }
                    }
                }
                params.push(TypeParam { name: tp, bounds, span: tp_span });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect_type_gt()?;
        }
        Ok(params)
    }

    fn parse_type(&mut self) -> Result<TypeExpr, ParseError> {
        let mut ty = if self.eat(&TokenKind::LBracket) {
            let elem = self.parse_type()?;
            if self.eat(&TokenKind::Colon) {
                let val = self.parse_type()?;
                self.expect(&TokenKind::RBracket, "']'")?;
                TypeExpr::Named("Map".to_string(), vec![elem, val])
            } else {
                self.expect(&TokenKind::RBracket, "']'")?;
                TypeExpr::Array(Box::new(elem))
            }
        } else if self.eat(&TokenKind::LBrace) {
            let elem = self.parse_type()?;
            self.expect(&TokenKind::RBrace, "'}'")?;
            TypeExpr::Set(Box::new(elem))
        } else if self.eat(&TokenKind::KwFun) {
            self.expect(&TokenKind::LParen, "'('")?;
            let mut params = Vec::new();
            while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
                params.push(self.parse_type()?);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "')'")?;
            let (ret, fallible) = if self.eat(&TokenKind::Arrow) {
                if self.eat(&TokenKind::Bang) {
                    (None, true)
                } else {
                    let ty = self.parse_type()?;
                    let fallible = self.eat(&TokenKind::Bang);
                    (Some(Box::new(ty)), fallible)
                }
            } else {
                (None, false)
            };
            TypeExpr::Fn { params, ret, fallible }
        } else {
            let (name, _) = self.expect_ident("type name")?;
            let mut args = Vec::new();
            if self.eat(&TokenKind::Lt) {
                while !self.check(&TokenKind::Gt) && !self.check(&TokenKind::Eof) {
                    args.push(self.parse_type()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect_type_gt()?;
            }
            TypeExpr::Named(name, args)
        };
        while self.eat(&TokenKind::Question) {
            ty = TypeExpr::Optional(Box::new(ty));
        }
        Ok(ty)
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, ParseError> {
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            stmts.push(self.parse_stmt()?);
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(stmts)
    }

    fn expr_ends_with_block(expr: &Expr) -> bool {
        match expr {
            Expr::Switch { .. } | Expr::If { .. } => true,
            Expr::Or { rhs, .. } => matches!(rhs, OrRhs::Block(..) | OrRhs::ErrBlock { .. }),
            _ => false,
        }
    }

    fn eat_stmt_semi(&mut self, expr: &Expr) -> Result<(), ParseError> {
        if Self::expr_ends_with_block(expr) {
            self.eat(&TokenKind::Semi);
            Ok(())
        } else {
            self.expect(&TokenKind::Semi, "';'")?;
            Ok(())
        }
    }

    fn parse_stmt(&mut self) -> Result<Stmt, ParseError> {
        let span = self.peek().span;
        match self.peek().kind {
            TokenKind::KwLet | TokenKind::KwVar | TokenKind::KwConst => {
                // A local `const` is an immutable local binding. Top-level
                // `const` remains a compile-time constant evaluated by sema.
                let is_var = self.eat(&TokenKind::KwVar);
                if !is_var {
                    self.advance();
                }
                let (name, _) = self.expect_ident("variable name")?;
                let ty = if self.eat(&TokenKind::Colon) {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.expect(&TokenKind::Eq, "'='")?;
                let init = self.parse_expr()?;
                self.eat_stmt_semi(&init)?;
                Ok(Stmt::Let { is_var, name, ty, init, span })
            }
            TokenKind::KwReturn => {
                self.advance();
                if self.eat(&TokenKind::Semi) {
                    Ok(Stmt::Return(None, span))
                } else {
                    let e = self.parse_expr()?;
                    self.expect(&TokenKind::Semi, "';'")?;
                    Ok(Stmt::Return(Some(e), span))
                }
            }
            TokenKind::KwFail => {
                self.advance();
                let e = self.parse_expr()?;
                self.expect(&TokenKind::Semi, "';'")?;
                Ok(Stmt::Fail(e, span))
            }
            TokenKind::KwBreak => {
                self.advance();
                self.expect(&TokenKind::Semi, "';'")?;
                Ok(Stmt::Break(span))
            }
            TokenKind::KwContinue => {
                self.advance();
                self.expect(&TokenKind::Semi, "';'")?;
                Ok(Stmt::Continue(span))
            }
            TokenKind::KwDefer => {
                self.advance();
                let e = self.parse_expr()?;
                self.expect(&TokenKind::Semi, "';'")?;
                Ok(Stmt::Defer(e, span))
            }
            TokenKind::KwIf => self.parse_if(),
            TokenKind::KwFor => self.parse_for(),
            TokenKind::Ident(ref s) if s == "while" => {
                self.advance();
                let cond = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::ForWhile { cond, body, span })
            }
            TokenKind::Ident(ref s)
                if s == "arena" && self.peek_at(1).map(|t| &t.kind) == Some(&TokenKind::LBrace) =>
            {
                self.advance();
                let body = self.parse_block()?;
                Ok(Stmt::Arena(body, span))
            }
            _ => {
                let expr = self.parse_expr()?;
                let assign_op = if self.eat(&TokenKind::Eq) {
                    Some(AssignOp::Assign)
                } else if self.eat(&TokenKind::PlusEq) {
                    Some(AssignOp::PlusEq)
                } else if self.eat(&TokenKind::MinusEq) {
                    Some(AssignOp::MinusEq)
                } else if self.eat(&TokenKind::StarEq) {
                    Some(AssignOp::MulEq)
                } else if self.eat(&TokenKind::SlashEq) {
                    Some(AssignOp::DivEq)
                } else if self.eat(&TokenKind::PercentEq) {
                    Some(AssignOp::ModEq)
                } else if self.eat(&TokenKind::AmpEq) {
                    Some(AssignOp::AmpEq)
                } else if self.eat(&TokenKind::PipeEq) {
                    Some(AssignOp::PipeEq)
                } else if self.eat(&TokenKind::CaretEq) {
                    Some(AssignOp::CaretEq)
                } else if self.eat(&TokenKind::ShlEq) {
                    Some(AssignOp::ShlEq)
                } else if self.eat(&TokenKind::ShrEq) {
                    Some(AssignOp::ShrEq)
                } else if self.eat(&TokenKind::UShrEq) {
                    Some(AssignOp::UShrEq)
                } else {
                    None
                };
                if let Some(op) = assign_op {
                    let value = self.parse_expr()?;
                    self.eat_stmt_semi(&value)?;
                    Ok(Stmt::Assign { target: expr, op, value, span })
                } else {
                    self.eat(&TokenKind::Semi);
                    Ok(Stmt::Expr(expr, span))
                }
            }
        }
    }

    fn parse_if(&mut self) -> Result<Stmt, ParseError> {
        let kw = self.expect(&TokenKind::KwIf, "'if'")?;
        if self.eat(&TokenKind::KwLet) {
            let (name, _) = self.expect_ident("variable name after 'if let'")?;
            self.expect(&TokenKind::Eq, "'='")?;
            let expr = self.parse_expr()?;
            let then_body = self.parse_block()?;
            let else_body = if self.eat(&TokenKind::KwElse) {
                if self.check(&TokenKind::KwIf) {
                    Some(vec![self.parse_if()?])
                } else {
                    Some(self.parse_block()?)
                }
            } else {
                None
            };
            return Ok(Stmt::IfLet { name, expr, then_body, else_body, span: kw.span });
        }
        let cond = self.parse_expr()?;
        let then_body = self.parse_block()?;
        let else_body = if self.eat(&TokenKind::KwElse) {
            if self.check(&TokenKind::KwIf) {
                Some(vec![self.parse_if()?])
            } else {
                Some(self.parse_block()?)
            }
        } else {
            None
        };
        Ok(Stmt::If { cond, then_body, else_body, span: kw.span })
    }

    fn parse_for(&mut self) -> Result<Stmt, ParseError> {
        let kw = self.expect(&TokenKind::KwFor, "'for'")?;
        // Lookahead for `for k, v in expr {` or `for ident in expr {`
        if let TokenKind::Ident(first) = self.peek().kind.clone() {
            if self.peek_at(1).map(|t| &t.kind) == Some(&TokenKind::Comma) {
                if let Some(Token { kind: TokenKind::Ident(second), .. }) = self.peek_at(2).cloned() {
                    if self.peek_at(3).map(|t| &t.kind) == Some(&TokenKind::KwIn) {
                        self.advance();
                        self.advance();
                        self.advance();
                        self.advance();
                        let iter = self.parse_expr()?;
                        let body = self.parse_block()?;
                        return Ok(Stmt::ForIn {
                            key_var: Some(first),
                            var_name: second,
                            iter,
                            body,
                            span: kw.span,
                        });
                    }
                }
            }
            if self.peek_at(1).map(|t| &t.kind) == Some(&TokenKind::KwIn) {
                self.advance();
                self.advance();
                let iter = self.parse_expr()?;
                let body = self.parse_block()?;
                return Ok(Stmt::ForIn {
                    key_var: None,
                    var_name: first,
                    iter,
                    body,
                    span: kw.span,
                });
            }
        }
        let cond = self.parse_expr()?;
        let body = self.parse_block()?;
        Ok(Stmt::ForWhile { cond, body, span: kw.span })
    }

    pub fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        self.parse_or()
    }

    fn parse_index_expr(&mut self) -> Result<Expr, ParseError> {
        let old = self.no_range;
        self.no_range = true;
        let r = self.parse_expr();
        self.no_range = old;
        r
    }

    fn parse_or(&mut self) -> Result<Expr, ParseError> {
        let mut expr = self.parse_pipe()?;
        while self.eat(&TokenKind::KwOr) {
            let span = expr.span();
            let rhs = match self.peek().kind {
                TokenKind::KwReturn => {
                    self.advance();
                    if self.check(&TokenKind::Semi) || self.check(&TokenKind::RBrace) {
                        OrRhs::Return(None)
                    } else {
                        OrRhs::Return(Some(Box::new(self.parse_pipe()?)))
                    }
                }
                TokenKind::KwFail => {
                    self.advance();
                    OrRhs::Fail(Box::new(self.parse_pipe()?))
                }
                TokenKind::KwBreak => {
                    self.advance();
                    OrRhs::Break
                }
                TokenKind::KwContinue => {
                    self.advance();
                    OrRhs::Continue
                }
                TokenKind::KwErr => {
                    self.advance();
                    let err_name = if let TokenKind::Ident(name) = self.peek().kind.clone() {
                        self.advance();
                        name
                    } else {
                        "err".to_string()
                    };
                    let body = self.parse_block()?;
                    OrRhs::ErrBlock { err_name, body }
                }
                TokenKind::LBrace => {
                    let body = self.parse_block()?;
                    OrRhs::Block(body)
                }
                TokenKind::Ident(ref s) if s == "retry" => {
                    self.advance();
                    OrRhs::Retry(Box::new(self.parse_pipe()?))
                }
                _ => OrRhs::Value(Box::new(self.parse_pipe()?)),
            };
            expr = Expr::Or { lhs: Box::new(expr), rhs, span };
        }
        Ok(expr)
    }

    fn parse_pipe(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_logic_or()?;
        while self.eat(&TokenKind::PipeGt) {
            let span = lhs.span();
            let rhs = self.parse_logic_or()?;
            lhs = match rhs {
                Expr::Call { callee, type_args, mut args, .. } => {
                    args.insert(0, CallArg { is_var: false, name: None, value: lhs });
                    Expr::Call { callee, type_args, args, span }
                }
                other => Expr::Call {
                    callee: Box::new(other),
                    type_args: Vec::new(),
                    args: vec![CallArg { is_var: false, name: None, value: lhs }],
                    span,
                },
            };
        }
        Ok(lhs)
    }

    fn parse_logic_or(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_logic_and()?;
        while self.eat(&TokenKind::OrOr) {
            let rhs = self.parse_logic_and()?;
            let span = lhs.span();
            lhs = Expr::Binary { op: BinOp::Or, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Ok(lhs)
    }

    fn parse_logic_and(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_bit_or()?;
        while self.eat(&TokenKind::AndAnd) {
            let rhs = self.parse_bit_or()?;
            let span = lhs.span();
            lhs = Expr::Binary { op: BinOp::And, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Ok(lhs)
    }

    fn parse_bit_or(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_bit_xor()?;
        while self.eat(&TokenKind::Pipe) {
            let rhs = self.parse_bit_xor()?;
            let span = lhs.span();
            lhs = Expr::Binary { op: BinOp::BitOr, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Ok(lhs)
    }

    fn parse_bit_xor(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_bit_and()?;
        while self.eat(&TokenKind::Caret) {
            let rhs = self.parse_bit_and()?;
            let span = lhs.span();
            lhs = Expr::Binary { op: BinOp::BitXor, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Ok(lhs)
    }

    fn parse_bit_and(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_equality()?;
        while self.eat(&TokenKind::Amp) {
            let rhs = self.parse_equality()?;
            let span = lhs.span();
            lhs = Expr::Binary { op: BinOp::BitAnd, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Ok(lhs)
    }

    fn parse_equality(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_comparison()?;
        loop {
            let op = if self.eat(&TokenKind::EqEq) {
                BinOp::Eq
            } else if self.eat(&TokenKind::NotEq) {
                BinOp::NotEq
            } else {
                break;
            };
            let rhs = self.parse_comparison()?;
            let span = lhs.span();
            lhs = Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Ok(lhs)
    }

    fn parse_comparison(&mut self) -> Result<Expr, ParseError> {
        let first = self.parse_range()?;
        let mut ops: Vec<(BinOp, Expr)> = Vec::new();
        let mut negated_in = false;
        loop {
            let op = if self.eat(&TokenKind::Lt) {
                BinOp::Lt
            } else if self.eat(&TokenKind::LtEq) {
                BinOp::LtEq
            } else if self.eat(&TokenKind::Gt) {
                BinOp::Gt
            } else if self.eat(&TokenKind::GtEq) {
                BinOp::GtEq
            } else if self.eat(&TokenKind::KwIn) {
                BinOp::In
            } else if self.check(&TokenKind::Bang)
                && self.peek_at(1).map(|t| &t.kind) == Some(&TokenKind::KwIn)
            {
                let bang_span = self.peek().span;
                self.advance();
                self.advance();
                let rhs = self.parse_range()?;
                if !ops.is_empty() {
                    return Err(ParseError {
                        message: "cannot chain '!in' with other comparisons".into(),
                        span: bang_span,
                    });
                }
                ops.push((BinOp::In, rhs));
                negated_in = true;
                break;
            } else {
                break;
            };
            let rhs = self.parse_range()?;
            ops.push((op, rhs));
        }
        if ops.is_empty() {
            Ok(first)
        } else if ops.len() == 1 {
            let (op, rhs) = ops.pop().unwrap();
            let span = first.span();
            let bin = Expr::Binary {
                op,
                lhs: Box::new(first),
                rhs: Box::new(rhs),
                span,
            };
            if negated_in {
                Ok(Expr::Unary { op: UnaryOp::Not, expr: Box::new(bin), span })
            } else {
                Ok(bin)
            }
        } else {
            let span = first.span();
            Ok(Expr::ChainedCmp {
                first: Box::new(first),
                ops,
                span,
            })
        }
    }

    fn parse_range(&mut self) -> Result<Expr, ParseError> {
        let lhs = self.parse_term()?;
        if self.no_range {
            return Ok(lhs);
        }
        if self.eat(&TokenKind::DotDotEq) {
            let rhs = self.parse_term()?;
            let span = lhs.span();
            Ok(Expr::Range { start: Box::new(lhs), end: Box::new(rhs), inclusive: true, span })
        } else if self.eat(&TokenKind::DotDot) {
            let rhs = self.parse_term()?;
            let span = lhs.span();
            Ok(Expr::Range { start: Box::new(lhs), end: Box::new(rhs), inclusive: false, span })
        } else {
            Ok(lhs)
        }
    }

    fn parse_term(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_shift()?;
        loop {
            let op = if self.eat(&TokenKind::Plus) {
                BinOp::Add
            } else if self.eat(&TokenKind::Minus) {
                BinOp::Sub
            } else {
                break;
            };
            let rhs = self.parse_shift()?;
            let span = lhs.span();
            lhs = Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Ok(lhs)
    }

    fn parse_shift(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_factor()?;
        loop {
            let op = if self.eat(&TokenKind::Shl) {
                BinOp::Shl
            } else if self.eat(&TokenKind::Shr) {
                BinOp::Shr
            } else if self.eat(&TokenKind::UShr) {
                BinOp::UShr
            } else {
                break;
            };
            let rhs = self.parse_factor()?;
            let span = lhs.span();
            lhs = Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Ok(lhs)
    }

    fn parse_factor(&mut self) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = if self.eat(&TokenKind::Star) {
                BinOp::Mul
            } else if self.eat(&TokenKind::Slash) {
                BinOp::Div
            } else if self.eat(&TokenKind::Percent) {
                BinOp::Mod
            } else {
                break;
            };
            let rhs = self.parse_unary()?;
            let span = lhs.span();
            lhs = Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs), span };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, ParseError> {
        let span = self.peek().span;
        if self.eat(&TokenKind::Minus) {
            if self.eat(&TokenKind::IntMin) {
                return Ok(Expr::Int(i64::MIN, span));
            }
            let expr = self.parse_unary()?;
            return Ok(Expr::Unary { op: UnaryOp::Neg, expr: Box::new(expr), span });
        }
        if self.eat(&TokenKind::Bang) {
            let expr = self.parse_unary()?;
            return Ok(Expr::Unary { op: UnaryOp::Not, expr: Box::new(expr), span });
        }
        if self.eat(&TokenKind::Tilde) {
            let expr = self.parse_unary()?;
            return Ok(Expr::Unary { op: UnaryOp::BitNot, expr: Box::new(expr), span });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, ParseError> {
        let mut expr = self.parse_primary()?;
        loop {
            let span = expr.span();
            if self.eat(&TokenKind::Dot) {
                let field = if self.eat(&TokenKind::KwNew) {
                    "new".to_string()
                } else {
                    self.expect_ident("field or method name")?.0
                };
                // Optional generic call `obj.read<Config>(...)`
                if self.check(&TokenKind::Lt) && self.looks_like_type_args_call() {
                    let type_args = self.parse_type_args_list()?;
                    let args = self.parse_call_args()?;
                    expr = Expr::Call {
                        callee: Box::new(Expr::Field { object: Box::new(expr), field, span }),
                        type_args,
                        args,
                        span,
                    };
                } else {
                    expr = Expr::Field { object: Box::new(expr), field, span };
                }
            } else if self.check(&TokenKind::Lt) && self.looks_like_type_args_call() {
                let type_args = self.parse_type_args_list()?;
                let args = self.parse_call_args()?;
                expr = Expr::Call { callee: Box::new(expr), type_args, args, span };
            } else if self.check(&TokenKind::LParen) {
                let args = self.parse_call_args()?;
                expr = Expr::Call { callee: Box::new(expr), type_args: Vec::new(), args, span };
            } else if self.eat(&TokenKind::LBracket) {
                if self.eat(&TokenKind::DotDot) {
                    let end = if self.check(&TokenKind::RBracket) {
                        None
                    } else {
                        Some(Box::new(self.parse_index_expr()?))
                    };
                    self.expect(&TokenKind::RBracket, "']'")?;
                    expr = Expr::Slice { object: Box::new(expr), start: None, end, span };
                } else {
                    let first = self.parse_index_expr()?;
                    if self.eat(&TokenKind::DotDot) {
                        let end = if self.check(&TokenKind::RBracket) {
                            None
                        } else {
                            Some(Box::new(self.parse_index_expr()?))
                        };
                        self.expect(&TokenKind::RBracket, "']'")?;
                        expr = Expr::Slice {
                            object: Box::new(expr),
                            start: Some(Box::new(first)),
                            end,
                            span,
                        };
                    } else {
                        self.expect(&TokenKind::RBracket, "']'")?;
                        expr = Expr::Index { object: Box::new(expr), index: Box::new(first), span };
                    }
                }
            } else if self.eat(&TokenKind::Question) {
                expr = Expr::Try { expr: Box::new(expr), span };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn looks_like_type_args_call(&self) -> bool {
        let mut depth = 0usize;
        let mut i = self.pos;
        while let Some(tok) = self.tokens.get(i) {
            match tok.kind {
                TokenKind::Lt => depth += 1,
                TokenKind::Gt => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                    if depth == 0 {
                        return self.tokens.get(i + 1).map(|t| &t.kind) == Some(&TokenKind::LParen);
                    }
                }
                TokenKind::Shr if depth >= 2 => {
                    depth -= 2;
                    if depth == 0 {
                        return self.tokens.get(i + 1).map(|t| &t.kind) == Some(&TokenKind::LParen);
                    }
                }
                TokenKind::UShr if depth >= 3 => {
                    depth -= 3;
                    if depth == 0 {
                        return self.tokens.get(i + 1).map(|t| &t.kind) == Some(&TokenKind::LParen);
                    }
                }
                TokenKind::Ident(_)
                | TokenKind::Comma
                | TokenKind::Question
                | TokenKind::LBracket
                | TokenKind::RBracket
                | TokenKind::LBrace
                | TokenKind::RBrace
                | TokenKind::Colon
                | TokenKind::LParen
                | TokenKind::RParen
                | TokenKind::Arrow
                | TokenKind::KwFun => {}
                _ => return false,
            }
            i += 1;
        }
        false
    }

    fn expect_type_gt(&mut self) -> Result<(), ParseError> {
        if self.eat(&TokenKind::Gt) {
            return Ok(());
        }
        // Nested generics lex `>>` / `>>>` as shift tokens; split them back into `>`.
        if self.check(&TokenKind::Shr) {
            self.tokens[self.pos].kind = TokenKind::Gt;
            return Ok(());
        }
        if self.check(&TokenKind::UShr) {
            self.tokens[self.pos].kind = TokenKind::Shr;
            return Ok(());
        }
        let sp = self.peek().span;
        Err(ParseError { message: "expected '>'".into(), span: sp })
    }

    fn parse_type_args_list(&mut self) -> Result<Vec<TypeExpr>, ParseError> {
        self.expect(&TokenKind::Lt, "'<'")?;
        let mut args = Vec::new();
        while !self.check(&TokenKind::Gt) && !self.check(&TokenKind::Eof) {
            args.push(self.parse_type()?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_type_gt()?;
        Ok(args)
    }

    fn parse_call_args(&mut self) -> Result<Vec<CallArg>, ParseError> {
        self.expect(&TokenKind::LParen, "'('")?;
        let mut args = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
            let is_var = self.eat(&TokenKind::KwVar);
            let name = if let TokenKind::Ident(n) = self.peek().kind.clone() {
                if matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon | TokenKind::Eq)) {
                    self.advance();
                    self.advance();
                    Some(n)
                } else {
                    None
                }
            } else {
                None
            };
            let value = self.parse_expr()?;
            args.push(CallArg { is_var, name, value });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        Ok(args)
    }

    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::IntLit(v) => {
                self.advance();
                Ok(Expr::Int(v, tok.span))
            }
            TokenKind::IntMin => Err(ParseError {
                message: "integer literal 9223372036854775808 overflows i64 (only valid as -9223372036854775808)".into(),
                span: tok.span,
            }),
            TokenKind::FloatLit(v) => {
                self.advance();
                Ok(Expr::Float(v, tok.span))
            }
            TokenKind::KwTrue => {
                self.advance();
                Ok(Expr::Bool(true, tok.span))
            }
            TokenKind::KwFalse => {
                self.advance();
                Ok(Expr::Bool(false, tok.span))
            }
            TokenKind::KwNull => {
                self.advance();
                Ok(Expr::Null(tok.span))
            }
            TokenKind::StrLit(s) => {
                self.advance();
                Ok(Expr::Str(s, tok.span))
            }
            TokenKind::InterpStart(head) => {
                self.advance();
                let mut segs = Vec::new();
                if !head.is_empty() {
                    segs.push(InterpSegment::Text(head));
                }
                loop {
                    let e = self.parse_expr()?;
                    // §3a rule 13: single `=` before `}` marks debug format `{expr=}`.
                    let debug = self.eat(&TokenKind::Eq);
                    segs.push(InterpSegment::Expr { expr: e, debug });
                    match self.advance().kind {
                        TokenKind::InterpMid(mid) => {
                            if !mid.is_empty() {
                                segs.push(InterpSegment::Text(mid));
                            }
                        }
                        TokenKind::InterpEnd(tail) => {
                            if !tail.is_empty() {
                                segs.push(InterpSegment::Text(tail));
                            }
                            break;
                        }
                        other => {
                            return Err(ParseError {
                                message: format!("expected end of string interpolation, got {other:?}"),
                                span: tok.span,
                            });
                        }
                    }
                }
                Ok(Expr::InterpStr(segs, tok.span))
            }
            TokenKind::Ident(name) => {
                if self.peek_at(1).map(|t| &t.kind) == Some(&TokenKind::FatArrow) {
                    self.advance();
                    self.advance(); // =>
                    let (body, is_expr) = self.parse_lambda_body()?;
                    Ok(Expr::Lambda {
                        params: vec![LambdaParam { name, ty: None, span: tok.span }],
                        ret: None,
                        ret_fallible: false,
                        body,
                        is_expr,
                        span: tok.span,
                    })
                } else {
                    self.advance();
                    Ok(Expr::Ident(name, tok.span))
                }
            }
            TokenKind::KwErr => {
                self.advance();
                Ok(Expr::Ident("err".to_string(), tok.span))
            }
            TokenKind::Dot => {
                self.advance();
                let (variant, _) = self.expect_ident("enum variant name")?;
                Ok(Expr::EnumShorthand(variant, tok.span))
            }
            TokenKind::KwNew => {
                self.advance();
                let (class_name, _) = self.expect_ident("class name")?;
                let args = self.parse_call_args()?;
                Ok(Expr::New { class_name, args, span: tok.span })
            }
            TokenKind::KwSwitch => self.parse_switch(),
            TokenKind::KwIf => {
                self.advance();
                let cond = self.parse_expr()?;
                let then_body = self.parse_block()?;
                self.expect(&TokenKind::KwElse, "'else' in if expression")?;
                let else_body = if self.check(&TokenKind::KwIf) {
                    let nested = self.parse_primary()?;
                    vec![Stmt::Expr(nested, tok.span)]
                } else {
                    self.parse_block()?
                };
                Ok(Expr::If {
                    cond: Box::new(cond),
                    then_body,
                    else_body,
                    span: tok.span,
                })
            }
            TokenKind::KwFun => self.parse_fn_lambda(),
            TokenKind::LParen => {
                if self.is_lambda_after_lparen() {
                    self.parse_arrow_lambda()
                } else {
                    self.advance();
                    let e = self.parse_expr()?;
                    self.expect(&TokenKind::RParen, "')'")?;
                    Ok(e)
                }
            }
            TokenKind::LBracket => {
                self.advance();
                // `[]` — empty array literal; `[:]` — empty map literal.
                if self.check(&TokenKind::RBracket) {
                    self.advance();
                    return Ok(Expr::Array(Vec::new(), tok.span));
                }
                if self.eat(&TokenKind::Colon) {
                    self.expect(&TokenKind::RBracket, "']'")?;
                    return Ok(Expr::Map(Vec::new(), tok.span));
                }
                let first = self.parse_expr()?;
                if self.eat(&TokenKind::Colon) {
                    // `[k: v, ...]` — map literal.
                    let first_v = self.parse_expr()?;
                    let mut entries = vec![(first, first_v)];
                    while self.eat(&TokenKind::Comma) {
                        if self.check(&TokenKind::RBracket) {
                            break;
                        }
                        let k = self.parse_expr()?;
                        self.expect(&TokenKind::Colon, "':'")?;
                        let v = self.parse_expr()?;
                        entries.push((k, v));
                    }
                    self.expect(&TokenKind::RBracket, "']'")?;
                    Ok(Expr::Map(entries, tok.span))
                } else {
                    let mut elems = vec![first];
                    while self.eat(&TokenKind::Comma) {
                        if self.check(&TokenKind::RBracket) {
                            break;
                        }
                        elems.push(self.parse_expr()?);
                    }
                    self.expect(&TokenKind::RBracket, "']'")?;
                    Ok(Expr::Array(elems, tok.span))
                }
            }
            TokenKind::LBrace => {
                self.advance();
                let mut elems = Vec::new();
                while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
                    elems.push(self.parse_expr()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RBrace, "'}'")?;
                Ok(Expr::Set(elems, tok.span))
            }
            _ => Err(ParseError {
                message: format!("unexpected token in expression: {:?}", tok.kind),
                span: tok.span,
            }),
        }
    }

    fn parse_switch(&mut self) -> Result<Expr, ParseError> {
        let kw = self.expect(&TokenKind::KwSwitch, "'switch'")?;
        let scrutinee = self.parse_expr()?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut arms = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.check(&TokenKind::Eof) {
            let a_span = self.peek().span;
            let pattern = if self.eat(&TokenKind::Dot) {
                let (v, _) = self.expect_ident("variant name")?;
                SwitchPattern::Variant(v)
            } else if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "_") {
                self.advance();
                SwitchPattern::Default
            } else if let TokenKind::IntLit(n) = self.peek().kind {
                self.advance();
                SwitchPattern::Int(n)
            } else if self.eat(&TokenKind::Minus) {
                match self.advance().kind {
                    TokenKind::IntLit(n) => SwitchPattern::Int(-n),
                    TokenKind::IntMin => SwitchPattern::Int(i64::MIN),
                    other => {
                        return Err(ParseError {
                            message: format!("expected integer literal after '-' in switch arm, got {other:?}"),
                            span: a_span,
                        });
                    }
                }
            } else if let TokenKind::StrLit(s) = self.peek().kind.clone() {
                self.advance();
                SwitchPattern::Str(s)
            } else if self.eat(&TokenKind::KwTrue) {
                SwitchPattern::Bool(true)
            } else if self.eat(&TokenKind::KwFalse) {
                SwitchPattern::Bool(false)
            } else {
                return Err(ParseError {
                    message: format!("expected '.Variant', literal, or '_' in switch arm, got {:?}", self.peek().kind),
                    span: a_span,
                });
            };
            self.expect(&TokenKind::Arrow, "'->'")?;
            let body = self.parse_expr()?;
            arms.push(SwitchArm { pattern, body, span: a_span });
            if !self.eat(&TokenKind::Comma) {
                self.eat(&TokenKind::Semi);
            }
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Expr::Switch { scrutinee: Box::new(scrutinee), arms, span: kw.span })
    }

    fn is_lambda_after_lparen(&self) -> bool {
        let mut depth = 0usize;
        let mut i = 0usize;
        loop {
            let Some(t) = self.peek_at(i) else { return false };
            match t.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                    if depth == 0 {
                        return self.peek_at(i + 1).map(|nt| &nt.kind) == Some(&TokenKind::FatArrow);
                    }
                }
                TokenKind::Eof => return false,
                _ => {}
            }
            i += 1;
        }
    }

    fn parse_lambda_params(&mut self) -> Result<Vec<LambdaParam>, ParseError> {
        self.expect(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.check(&TokenKind::Eof) {
            let (name, span) = self.expect_ident("lambda parameter name")?;
            let ty = if self.eat(&TokenKind::Colon) {
                Some(self.parse_type()?)
            } else {
                None
            };
            params.push(LambdaParam { name, ty, span });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        Ok(params)
    }

    fn parse_lambda_body(&mut self) -> Result<(Vec<Stmt>, bool), ParseError> {
        if self.check(&TokenKind::LBrace) {
            Ok((self.parse_block()?, false))
        } else {
            let sp = self.peek().span;
            let e = self.parse_expr()?;
            Ok((vec![Stmt::Expr(e, sp)], true))
        }
    }

    fn parse_arrow_lambda(&mut self) -> Result<Expr, ParseError> {
        let span = self.peek().span;
        let params = self.parse_lambda_params()?;
        self.expect(&TokenKind::FatArrow, "'=>'")?;
        let (body, is_expr) = self.parse_lambda_body()?;
        Ok(Expr::Lambda { params, ret: None, ret_fallible: false, body, is_expr, span })
    }

    fn parse_fn_lambda(&mut self) -> Result<Expr, ParseError> {
        let kw = self.expect(&TokenKind::KwFun, "'fun'")?;
        let params = self.parse_lambda_params()?;
        let (ret, ret_fallible) = if self.eat(&TokenKind::Arrow) {
            if self.eat(&TokenKind::Bang) {
                (None, true)
            } else {
                let ty = self.parse_type()?;
                let fallible = self.eat(&TokenKind::Bang);
                (Some(ty), fallible)
            }
        } else {
            (None, false)
        };
        let body = self.parse_block()?;
        Ok(Expr::Lambda { params, ret, ret_fallible, body, is_expr: false, span: kw.span })
    }
}
