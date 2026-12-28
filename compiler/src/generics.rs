//! Zero-cost monomorphization pass for user-defined generic functions (`fun f<T: Trait>(...)`).

use std::collections::{HashMap, HashSet};

use crate::ast::*;

fn mangle_type_expr(te: &TypeExpr) -> String {
    match te {
        TypeExpr::Named(n, args) if args.is_empty() => n.clone(),
        TypeExpr::Named(n, args) => {
            let parts: Vec<String> = args.iter().map(mangle_type_expr).collect();
            format!("{n}_{}", parts.join("_"))
        }
        TypeExpr::Array(inner) => format!("arr_{}", mangle_type_expr(inner)),
        TypeExpr::Set(inner) => format!("set_{}", mangle_type_expr(inner)),
        TypeExpr::Optional(inner) => format!("opt_{}", mangle_type_expr(inner)),
        TypeExpr::Fn { params, ret, fallible } => {
            let ps: Vec<String> = params.iter().map(mangle_type_expr).collect();
            let r = ret.as_ref().map(|r| mangle_type_expr(r)).unwrap_or_else(|| "unit".into());
            let suf = if *fallible { "_err" } else { "" };
            format!("fn_{}_ret_{}{}", ps.join("_"), r, suf)
        }
    }
}

fn subst_type_expr(te: &TypeExpr, map: &HashMap<String, TypeExpr>) -> TypeExpr {
    match te {
        TypeExpr::Named(n, args) if args.is_empty() => {
            map.get(n).cloned().unwrap_or_else(|| te.clone())
        }
        TypeExpr::Named(n, args) => TypeExpr::Named(
            n.clone(),
            args.iter().map(|a| subst_type_expr(a, map)).collect(),
        ),
        TypeExpr::Array(inner) => TypeExpr::Array(Box::new(subst_type_expr(inner, map))),
        TypeExpr::Set(inner) => TypeExpr::Set(Box::new(subst_type_expr(inner, map))),
        TypeExpr::Optional(inner) => TypeExpr::Optional(Box::new(subst_type_expr(inner, map))),
        TypeExpr::Fn { params, ret, fallible } => TypeExpr::Fn {
            params: params.iter().map(|p| subst_type_expr(p, map)).collect(),
            ret: ret.as_ref().map(|r| Box::new(subst_type_expr(r, map))),
            fallible: *fallible,
        },
    }
}

fn subst_ret(ret: &RetType, map: &HashMap<String, TypeExpr>) -> RetType {
    match ret {
        RetType::Unit => RetType::Unit,
        RetType::FallibleUnit => RetType::FallibleUnit,
        RetType::Value(te) => RetType::Value(subst_type_expr(te, map)),
        RetType::FallibleValue(te) => RetType::FallibleValue(subst_type_expr(te, map)),
    }
}

fn subst_stmt(s: &mut Stmt, map: &HashMap<String, TypeExpr>) {
    match s {
        Stmt::Let { ty, init, .. } => {
            if let Some(t) = ty {
                *t = subst_type_expr(t, map);
            }
            subst_expr(init, map);
        }
        Stmt::Assign { target, value, .. } => {
            subst_expr(target, map);
            subst_expr(value, map);
        }
        Stmt::Return(Some(e), _) | Stmt::Fail(e, _) | Stmt::Defer(e, _) | Stmt::Expr(e, _) => {
            subst_expr(e, map);
        }
        Stmt::If { cond, then_body, else_body, .. } => {
            subst_expr(cond, map);
            for st in then_body {
                subst_stmt(st, map);
            }
            if let Some(eb) = else_body {
                for st in eb {
                    subst_stmt(st, map);
                }
            }
        }
        Stmt::IfLet { expr, then_body, else_body, .. } => {
            subst_expr(expr, map);
            for st in then_body {
                subst_stmt(st, map);
            }
            if let Some(eb) = else_body {
                for st in eb {
                    subst_stmt(st, map);
                }
            }
        }
        Stmt::ForWhile { cond, body, .. } => {
            subst_expr(cond, map);
            for st in body {
                subst_stmt(st, map);
            }
        }
        Stmt::Arena(body, _) => {
            for st in body {
                subst_stmt(st, map);
            }
        }
        Stmt::ForIn { iter, body, .. } => {
            subst_expr(iter, map);
            for st in body {
                subst_stmt(st, map);
            }
        }
        _ => {}
    }
}

fn subst_expr(e: &mut Expr, map: &HashMap<String, TypeExpr>) {
    match e {
        Expr::InterpStr(segs, _) => {
            for seg in segs {
                if let InterpSegment::Expr { expr, .. } = seg {
                    subst_expr(expr, map);
                }
            }
        }
        Expr::Array(elems, _) => elems.iter_mut().for_each(|el| subst_expr(el, map)),
        Expr::Set(elems, _) => elems.iter_mut().for_each(|el| subst_expr(el, map)),
        Expr::Map(entries, _) => {
            for (k, v) in entries {
                subst_expr(k, map);
                subst_expr(v, map);
            }
        }
        Expr::New { args, .. } => args.iter_mut().for_each(|a| subst_expr(&mut a.value, map)),
        Expr::Call { callee, type_args, args, .. } => {
            subst_expr(callee, map);
            for ta in type_args {
                *ta = subst_type_expr(ta, map);
            }
            for a in args {
                subst_expr(&mut a.value, map);
            }
        }
        Expr::Field { object, .. } => subst_expr(object, map),
        Expr::Index { object, index, .. } => {
            subst_expr(object, map);
            subst_expr(index, map);
        }
        Expr::Slice { object, start, end, .. } => {
            subst_expr(object, map);
            if let Some(s) = start {
                subst_expr(s, map);
            }
            if let Some(en) = end {
                subst_expr(en, map);
            }
        }
        Expr::Range { start, end, .. } => {
            subst_expr(start, map);
            subst_expr(end, map);
        }
        Expr::Unary { expr, .. } | Expr::Try { expr, .. } => subst_expr(expr, map),
        Expr::Binary { lhs, rhs, .. } => {
            subst_expr(lhs, map);
            subst_expr(rhs, map);
        }
        Expr::ChainedCmp { first, ops, .. } => {
            subst_expr(first, map);
            for (_, rhs) in ops {
                subst_expr(rhs, map);
            }
        }
        Expr::Lambda { params, ret, body, .. } => {
            for p in params {
                if let Some(te) = &mut p.ty {
                    *te = subst_type_expr(te, map);
                }
            }
            if let Some(r) = ret {
                *r = subst_type_expr(r, map);
            }
            for s in body {
                subst_stmt(s, map);
            }
        }
        Expr::Or { lhs, rhs, .. } => {
            subst_expr(lhs, map);
            match rhs {
                OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => subst_expr(v, map),
                OrRhs::Return(Some(v)) => subst_expr(v, map),
                OrRhs::Block(stmts) | OrRhs::ErrBlock { body: stmts, .. } => {
                    for s in stmts {
                        subst_stmt(s, map);
                    }
                }
                _ => {}
            }
        }
        Expr::Switch { scrutinee, arms, .. } => {
            subst_expr(scrutinee, map);
            for arm in arms {
                subst_expr(&mut arm.body, map);
            }
        }
        Expr::If { cond, then_body, else_body, .. } => {
            subst_expr(cond, map);
            for s in then_body {
                subst_stmt(s, map);
            }
            for s in else_body {
                subst_stmt(s, map);
            }
        }
        _ => {}
    }
}

struct TraitEnv {
    traits: HashSet<String>,
    class_traits: HashMap<String, HashSet<String>>,
}

pub fn monomorphize_program(prog: &mut Program) -> Result<(), String> {
    let mut env = TraitEnv { traits: HashSet::new(), class_traits: HashMap::new() };
    for item in &prog.items {
        match item {
            Item::Trait(t) => {
                env.traits.insert(t.name.clone());
            }
            Item::Class(c) => {
                for tr in &c.traits {
                    env.class_traits.entry(c.name.clone()).or_default().insert(tr.clone());
                }
            }
            Item::Impl(imp) => {
                env.class_traits
                    .entry(imp.class_name.clone())
                    .or_default()
                    .insert(imp.trait_name.clone());
            }
            _ => {}
        }
    }

    let mut templates: HashMap<String, FnDecl> = HashMap::new();
    let mut kept_items = Vec::new();
    for item in prog.items.drain(..) {
        match item {
            Item::Fn(f) if !f.type_params.is_empty() => {
                for tp in &f.type_params {
                    for bound in &tp.bounds {
                        if !env.traits.contains(bound) {
                            return Err(format!(
                                "{}:{}: unknown trait '{}' in bound of type parameter '{}' of function '{}'",
                                tp.span.line, tp.span.col, bound, tp.name, f.name
                            ));
                        }
                    }
                }
                templates.insert(f.name.clone(), f);
            }
            other => kept_items.push(other),
        }
    }
    if templates.is_empty() {
        prog.items = kept_items;
        return Ok(());
    }

    let mut generated: HashSet<String> = HashSet::new();
    let mut pending: Vec<FnDecl> = Vec::new();

    for item in &mut kept_items {
        match item {
            Item::Fn(f) => rewrite_stmts(&mut f.body, &templates, &env, &mut generated, &mut pending)?,
            Item::Class(c) => {
                for f in c.header_fields.iter_mut().chain(c.body_fields.iter_mut()) {
                    if let Some(def) = &mut f.default {
                        rewrite_expr(def, &templates, &env, &mut generated, &mut pending)?;
                    }
                }
                for m in &mut c.methods {
                    rewrite_stmts(&mut m.body, &templates, &env, &mut generated, &mut pending)?;
                }
            }
            Item::Impl(imp) => {
                for m in &mut imp.methods {
                    rewrite_stmts(&mut m.body, &templates, &env, &mut generated, &mut pending)?;
                }
            }
            Item::Const(_) | Item::Enum(_) | Item::Trait(_) | Item::ExternFn(_) => {}
        }
    }

    let mut idx = 0;
    while idx < pending.len() {
        let mut body = std::mem::take(&mut pending[idx].body);
        rewrite_stmts(&mut body, &templates, &env, &mut generated, &mut pending)?;
        pending[idx].body = body;
        idx += 1;
    }

    for f in pending {
        kept_items.push(Item::Fn(f));
    }
    prog.items = kept_items;
    Ok(())
}

fn rewrite_stmts(
    stmts: &mut [Stmt],
    templates: &HashMap<String, FnDecl>,
    env: &TraitEnv,
    generated: &mut HashSet<String>,
    pending: &mut Vec<FnDecl>,
) -> Result<(), String> {
    for s in stmts {
        match s {
            Stmt::Let { init, .. } => rewrite_expr(init, templates, env, generated, pending)?,
            Stmt::Assign { target, value, .. } => {
                rewrite_expr(target, templates, env, generated, pending)?;
                rewrite_expr(value, templates, env, generated, pending)?;
            }
            Stmt::Return(Some(e), _) | Stmt::Fail(e, _) | Stmt::Defer(e, _) | Stmt::Expr(e, _) => {
                rewrite_expr(e, templates, env, generated, pending)?;
            }
            Stmt::If { cond, then_body, else_body, .. } => {
                rewrite_expr(cond, templates, env, generated, pending)?;
                rewrite_stmts(then_body, templates, env, generated, pending)?;
                if let Some(eb) = else_body {
                    rewrite_stmts(eb, templates, env, generated, pending)?;
                }
            }
            Stmt::IfLet { expr, then_body, else_body, .. } => {
                rewrite_expr(expr, templates, env, generated, pending)?;
                rewrite_stmts(then_body, templates, env, generated, pending)?;
                if let Some(eb) = else_body {
                    rewrite_stmts(eb, templates, env, generated, pending)?;
                }
            }
            Stmt::ForWhile { cond, body, .. } => {
                rewrite_expr(cond, templates, env, generated, pending)?;
                rewrite_stmts(body, templates, env, generated, pending)?;
            }
            Stmt::Arena(body, _) => {
                rewrite_stmts(body, templates, env, generated, pending)?;
            }
            Stmt::ForIn { iter, body, .. } => {
                rewrite_expr(iter, templates, env, generated, pending)?;
                rewrite_stmts(body, templates, env, generated, pending)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn rewrite_expr(
    e: &mut Expr,
    templates: &HashMap<String, FnDecl>,
    env: &TraitEnv,
    generated: &mut HashSet<String>,
    pending: &mut Vec<FnDecl>,
) -> Result<(), String> {
    match e {
        Expr::Call { callee, type_args, args, .. } => {
            for a in args.iter_mut() {
                rewrite_expr(&mut a.value, templates, env, generated, pending)?;
            }
            if !type_args.is_empty() {
                if let Expr::Ident(name, span) = callee.as_ref() {
                    if let Some(tpl) = templates.get(name) {
                        if tpl.type_params.len() != type_args.len() {
                            return Err(format!(
                                "{}:{}: generic function '{}' expects {} type argument(s), got {}",
                                span.line,
                                span.col,
                                name,
                                tpl.type_params.len(),
                                type_args.len()
                            ));
                        }
                        if tpl.type_params.len() == type_args.len() {
                            // Trait bounds are checked statically at the instantiation site
                            // (zero-cost: the bound only constrains which type arguments are
                            // accepted, dispatch stays direct after monomorphization).
                            for (tp, ta) in tpl.type_params.iter().zip(type_args.iter()) {
                                for bound in &tp.bounds {
                                    let satisfied = match ta {
                                        TypeExpr::Named(cls, a) if a.is_empty() => env
                                            .class_traits
                                            .get(cls)
                                            .map(|s| s.contains(bound))
                                            .unwrap_or(false),
                                        _ => false,
                                    };
                                    if !satisfied {
                                        return Err(format!(
                                            "{}:{}: type argument '{}' for parameter '{}' of '{}' does not implement trait '{}'",
                                            span.line,
                                            span.col,
                                            mangle_type_expr(ta),
                                            tp.name,
                                            name,
                                            bound
                                        ));
                                    }
                                }
                            }
                            let suffix: Vec<String> = type_args.iter().map(mangle_type_expr).collect();
                            let mangled = format!("{name}__{}", suffix.join("__"));
                            if generated.insert(mangled.clone()) {
                                let mut map = HashMap::new();
                                for (tp, ta) in tpl.type_params.iter().zip(type_args.iter()) {
                                    map.insert(tp.name.clone(), ta.clone());
                                }
                                let mut inst = tpl.clone();
                                inst.name = mangled.clone();
                                inst.type_params.clear();
                                for p in &mut inst.params {
                                    p.ty = subst_type_expr(&p.ty, &map);
                                }
                                inst.ret = subst_ret(&inst.ret, &map);
                                for st in &mut inst.body {
                                    subst_stmt(st, &map);
                                }
                                pending.push(inst);
                            }
                            *callee = Box::new(Expr::Ident(mangled, *span));
                            type_args.clear();
                        }
                    }
                }
            }
            rewrite_expr(callee, templates, env, generated, pending)?;
        }
        Expr::InterpStr(segs, _) => {
            for seg in segs {
                if let InterpSegment::Expr { expr, .. } = seg {
                    rewrite_expr(expr, templates, env, generated, pending)?;
                }
            }
        }
        Expr::Array(elems, _) => {
            for el in elems {
                rewrite_expr(el, templates, env, generated, pending)?;
            }
        }
        Expr::Set(elems, _) => {
            for el in elems {
                rewrite_expr(el, templates, env, generated, pending)?;
            }
        }
        Expr::Map(entries, _) => {
            for (k, v) in entries {
                rewrite_expr(k, templates, env, generated, pending)?;
                rewrite_expr(v, templates, env, generated, pending)?;
            }
        }
        Expr::New { args, .. } => {
            for a in args {
                rewrite_expr(&mut a.value, templates, env, generated, pending)?;
            }
        }
        Expr::Field { object, .. } => rewrite_expr(object, templates, env, generated, pending)?,
        Expr::Index { object, index, .. } => {
            rewrite_expr(object, templates, env, generated, pending)?;
            rewrite_expr(index, templates, env, generated, pending)?;
        }
        Expr::Slice { object, start, end, .. } => {
            rewrite_expr(object, templates, env, generated, pending)?;
            if let Some(s) = start {
                rewrite_expr(s, templates, env, generated, pending)?;
            }
            if let Some(en) = end {
                rewrite_expr(en, templates, env, generated, pending)?;
            }
        }
        Expr::Range { start, end, .. } => {
            rewrite_expr(start, templates, env, generated, pending)?;
            rewrite_expr(end, templates, env, generated, pending)?;
        }
        Expr::Unary { expr, .. } | Expr::Try { expr, .. } => {
            rewrite_expr(expr, templates, env, generated, pending)?
        }
        Expr::Binary { lhs, rhs, .. } => {
            rewrite_expr(lhs, templates, env, generated, pending)?;
            rewrite_expr(rhs, templates, env, generated, pending)?;
        }
        Expr::ChainedCmp { first, ops, .. } => {
            rewrite_expr(first, templates, env, generated, pending)?;
            for (_, rhs) in ops {
                rewrite_expr(rhs, templates, env, generated, pending)?;
            }
        }
        Expr::Lambda { body, .. } => rewrite_stmts(body, templates, env, generated, pending)?,
        Expr::Or { lhs, rhs, .. } => {
            rewrite_expr(lhs, templates, env, generated, pending)?;
            match rhs {
                OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => {
                    rewrite_expr(v, templates, env, generated, pending)?
                }
                OrRhs::Return(Some(v)) => rewrite_expr(v, templates, env, generated, pending)?,
                OrRhs::Block(stmts) | OrRhs::ErrBlock { body: stmts, .. } => {
                    rewrite_stmts(stmts, templates, env, generated, pending)?
                }
                _ => {}
            }
        }
        Expr::Switch { scrutinee, arms, .. } => {
            rewrite_expr(scrutinee, templates, env, generated, pending)?;
            for arm in arms {
                rewrite_expr(&mut arm.body, templates, env, generated, pending)?;
            }
        }
        Expr::If { cond, then_body, else_body, .. } => {
            rewrite_expr(cond, templates, env, generated, pending)?;
            rewrite_stmts(then_body, templates, env, generated, pending)?;
            rewrite_stmts(else_body, templates, env, generated, pending)?;
        }
        _ => {}
    }
    Ok(())
}
