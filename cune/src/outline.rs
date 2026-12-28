//! Compact AST-based API outline for token-efficient code reading (`cune outline`).

use cunec::ast::{ClassDecl, EnumDecl, ExternFnDecl, FieldDecl, FnDecl, ImplDecl, Item, Param, Program, RetType, TraitDecl, TypeExpr};

fn fmt_ty(t: &TypeExpr) -> String {
    match t {
        TypeExpr::Named(name, args) if args.is_empty() => name.clone(),
        TypeExpr::Named(name, args) => {
            let inner: Vec<String> = args.iter().map(fmt_ty).collect();
            format!("{name}<{}>", inner.join(", "))
        }
        TypeExpr::Array(inner) => format!("[{}]", fmt_ty(inner)),
        TypeExpr::Set(inner) => format!("{{{}}}", fmt_ty(inner)),
        TypeExpr::Optional(inner) => format!("{}?", fmt_ty(inner)),
        TypeExpr::Fn { params, ret, fallible } => {
            let ps: Vec<String> = params.iter().map(fmt_ty).collect();
            match (ret, fallible) {
                (Some(r), true) => format!("fun({}) -> {}!", ps.join(", "), fmt_ty(r)),
                (Some(r), false) => format!("fun({}) -> {}", ps.join(", "), fmt_ty(r)),
                (None, true) => format!("fun({}) -> !", ps.join(", ")),
                (None, false) => format!("fun({})", ps.join(", ")),
            }
        }
    }
}

fn fmt_ret(r: &RetType) -> String {
    match r {
        RetType::Unit => String::new(),
        RetType::FallibleUnit => " -> !".to_string(),
        RetType::Value(t) => format!(" -> {}", fmt_ty(t)),
        RetType::FallibleValue(t) => format!(" -> {}!", fmt_ty(t)),
    }
}

fn fmt_params(params: &[Param]) -> String {
    params
        .iter()
        .map(|p| {
            let kw = if p.is_var { "var " } else { "" };
            format!("{kw}{}: {}", p.name, fmt_ty(&p.ty))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn fmt_field(f: &FieldDecl) -> String {
    let vis = if f.is_pub { "pub " } else { "" };
    let kw = if f.is_var { "var" } else { "let" };
    format!("{vis}{kw} {}: {}", f.name, fmt_ty(&f.ty))
}

fn fmt_fn_sig(f: &FnDecl) -> String {
    let vis = if f.is_pub { "pub " } else { "" };
    let kw = if f.is_var { "var fun" } else { "fun" };
    let tparams = if f.type_params.is_empty() {
        String::new()
    } else {
        let ts: Vec<String> = f
            .type_params
            .iter()
            .map(|tp| {
                if tp.bounds.is_empty() {
                    tp.name.clone()
                } else {
                    format!("{}: {}", tp.name, tp.bounds.join(" + "))
                }
            })
            .collect();
        format!("<{}>", ts.join(", "))
    };
    format!("{vis}{kw} {}{tparams}({}){}", f.name, fmt_params(&f.params), fmt_ret(&f.ret))
}

fn fmt_enum(e: &EnumDecl, out: &mut String) {
    let vis = if e.is_pub { "pub " } else { "" };
    out.push_str(&format!(
        "L{}: {vis}enum {} {{ {} }}\n",
        e.span.line,
        e.name,
        e.variants.join(", ")
    ));
}

fn fmt_trait(t: &TraitDecl, out: &mut String) {
    let vis = if t.is_pub { "pub " } else { "" };
    out.push_str(&format!("L{}: {vis}trait {}\n", t.span.line, t.name));
    for m in &t.methods {
        let kw = if m.is_var { "var fun" } else { "fun" };
        out.push_str(&format!(
            "  L{}: {kw} {}({}){}\n",
            m.span.line,
            m.name,
            fmt_params(&m.params),
            fmt_ret(&m.ret)
        ));
    }
}

fn fmt_class(c: &ClassDecl, out: &mut String) {
    let vis = if c.is_pub { "pub " } else { "" };
    let fields: Vec<String> = c.header_fields.iter().map(fmt_field).collect();
    let tr = if c.traits.is_empty() {
        String::new()
    } else {
        format!(": {}", c.traits.join(" + "))
    };
    out.push_str(&format!(
        "L{}: {vis}class {}({}){tr}\n",
        c.span.line,
        c.name,
        fields.join(", ")
    ));
    for f in &c.body_fields {
        out.push_str(&format!("  L{}: {}\n", f.span.line, fmt_field(f)));
    }
    for m in &c.methods {
        out.push_str(&format!("  L{}: {}\n", m.span.line, fmt_fn_sig(m)));
    }
}

fn fmt_impl(imp: &ImplDecl, out: &mut String) {
    out.push_str(&format!(
        "L{}: impl {} for {}\n",
        imp.span.line, imp.trait_name, imp.class_name
    ));
    for m in &imp.methods {
        out.push_str(&format!("  L{}: {}\n", m.span.line, fmt_fn_sig(m)));
    }
}

fn fmt_extern(ex: &ExternFnDecl, out: &mut String) {
    let vis = if ex.is_pub { "pub " } else { "" };
    out.push_str(&format!(
        "L{}: {vis}extern \"{}\" fun {}({}){}\n",
        ex.span.line,
        ex.lib,
        ex.name,
        fmt_params(&ex.params),
        fmt_ret(&ex.ret)
    ));
}

pub fn render_outline(source: &str) -> Result<String, String> {
    let tokens = cunec::lexer::Lexer::new(source)
        .tokenize()
        .map_err(|e| cunec::format_diagnostic(source, &e.to_string()))?;
    let prog: Program = cunec::parser::Parser::new(tokens)
        .parse_program()
        .map_err(|e| cunec::format_diagnostic(source, &e.to_string()))?;
    let mut out = String::new();
    for imp in &prog.imports {
        out.push_str(&format!("import {}\n", imp.path.join(".")));
    }
    for item in &prog.items {
        match item {
            Item::Const(c) => out.push_str(&format!("L{}: const {}\n", c.span.line, c.name)),
            Item::Enum(e) => fmt_enum(e, &mut out),
            Item::Trait(t) => fmt_trait(t, &mut out),
            Item::Class(c) => fmt_class(c, &mut out),
            Item::Impl(imp) => fmt_impl(imp, &mut out),
            Item::Fn(f) => out.push_str(&format!("L{}: {}\n", f.span.line, fmt_fn_sig(f))),
            Item::ExternFn(ex) => fmt_extern(ex, &mut out),
        }
    }
    Ok(out)
}
