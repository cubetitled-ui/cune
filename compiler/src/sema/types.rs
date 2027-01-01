//! Type definitions for semantic analysis.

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
pub(crate) struct VarInfo {
    pub ty: Ty,
    pub is_var: bool,
}

#[derive(Debug, Clone)]
pub struct ClassInfo {
    pub fields: HashMap<String, (Ty, bool /* is_pub */, bool /* is_var */)>,
    pub methods: HashMap<String, (bool /* is_var */, Ty /* ret */)>,
    pub method_params: HashMap<String, Vec<Param>>,
    pub header_params: Vec<(String, Ty, bool /* has_default */)>,
}
