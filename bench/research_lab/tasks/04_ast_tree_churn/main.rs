use std::env;

const MOD: i64 = 1_000_000_007;

#[inline]
fn norm(x: i64) -> i64 {
    let r = x % MOD;
    if r < 0 { r + MOD } else { r }
}

#[inline]
fn next_lcg(s: i64) -> i64 {
    let r = (s * 48271) % 2147483647;
    if r <= 0 { r + 2147483646 } else { r }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Lit,
    Add,
    Sub,
    Mul,
    Neg,
}

struct Expr {
    op: Op,
    value: i64,
    left: Option<Box<Expr>>,
    right: Option<Box<Expr>>,
}

fn mk_lit(v: i64) -> Box<Expr> {
    Box::new(Expr {
        op: Op::Lit,
        value: norm(v),
        left: None,
        right: None,
    })
}

fn mk_unary(op: Op, child: Box<Expr>) -> Box<Expr> {
    Box::new(Expr {
        op,
        value: 0,
        left: Some(child),
        right: None,
    })
}

fn mk_bin(op: Op, l: Box<Expr>, r: Box<Expr>) -> Box<Expr> {
    Box::new(Expr {
        op,
        value: 0,
        left: Some(l),
        right: Some(r),
    })
}

fn build_tree(seed: i64, depth: i64) -> Box<Expr> {
    let s = next_lcg(seed);
    if depth <= 0 || (depth <= 3 && s % 6 == 0) {
        return mk_lit(s % 97);
    }
    let ls = next_lcg((s % 1_000_000_000) + 17);
    let rs = next_lcg((s % 1_000_000_000) + 7919);
    let kind = s % 7;
    if kind == 0 {
        return mk_unary(Op::Neg, build_tree(ls, depth - 1));
    }
    let l = build_tree(ls, depth - 1);
    let r = build_tree(rs, depth - 1);
    if kind <= 2 {
        mk_bin(Op::Add, l, r)
    } else if kind <= 4 {
        mk_bin(Op::Sub, l, r)
    } else {
        mk_bin(Op::Mul, l, r)
    }
}

fn eval_tree(e: &Expr) -> i64 {
    if e.op == Op::Lit {
        return e.value;
    }
    if e.op == Op::Neg {
        return norm(-eval_tree(e.left.as_deref().unwrap()));
    }
    let lv = eval_tree(e.left.as_deref().unwrap());
    let rv = eval_tree(e.right.as_deref().unwrap());
    if e.op == Op::Add {
        norm(lv + rv)
    } else if e.op == Op::Sub {
        norm(lv - rv)
    } else {
        norm(lv * rv)
    }
}

fn count_nodes(e: Option<&Expr>) -> i64 {
    match e {
        None => 0,
        Some(node) => 1 + count_nodes(node.left.as_deref()) + count_nodes(node.right.as_deref()),
    }
}

fn fold_tree(e: &Expr) -> Box<Expr> {
    if e.op == Op::Lit {
        return mk_lit(e.value);
    }
    if e.op == Op::Neg {
        let fa = fold_tree(e.left.as_deref().unwrap());
        if fa.op == Op::Lit {
            return mk_lit(norm(-fa.value));
        }
        return mk_unary(Op::Neg, fa);
    }
    let fa = fold_tree(e.left.as_deref().unwrap());
    let fb = fold_tree(e.right.as_deref().unwrap());
    if e.op == Op::Add {
        if fa.op == Op::Lit && fb.op == Op::Lit {
            return mk_lit(norm(fa.value + fb.value));
        }
        if fa.op == Op::Lit && fa.value == 0 {
            return fb;
        }
        if fb.op == Op::Lit && fb.value == 0 {
            return fa;
        }
        return mk_bin(Op::Add, fa, fb);
    }
    if e.op == Op::Sub {
        if fa.op == Op::Lit && fb.op == Op::Lit {
            return mk_lit(norm(fa.value - fb.value));
        }
        if fb.op == Op::Lit && fb.value == 0 {
            return fa;
        }
        return mk_bin(Op::Sub, fa, fb);
    }
    if fa.op == Op::Lit && fb.op == Op::Lit {
        return mk_lit(norm(fa.value * fb.value));
    }
    if (fa.op == Op::Lit && fa.value == 0) || (fb.op == Op::Lit && fb.value == 0) {
        return mk_lit(0);
    }
    if fa.op == Op::Lit && fa.value == 1 {
        return fb;
    }
    if fb.op == Op::Lit && fb.value == 1 {
        return fa;
    }
    mk_bin(Op::Mul, fa, fb)
}

fn main() {
    let iters: i64 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);
    let depth: i64 = 11;
    let mut seed: i64 = 424_242;

    let mut eval_sum: i64 = 0;
    let mut orig_nodes: i64 = 0;
    let mut folded_nodes: i64 = 0;
    let mut mismatches: i64 = 0;

    for _ in 0..iters {
        seed = next_lcg(seed);
        let tree = build_tree(seed, depth);
        let v1 = eval_tree(&tree);
        orig_nodes += count_nodes(Some(&tree));
        let folded = fold_tree(&tree);
        let v2 = eval_tree(&folded);
        folded_nodes += count_nodes(Some(&folded));
        if v1 != v2 {
            mismatches += 1;
        }
        eval_sum = norm(eval_sum + v2);
    }

    println!(
        "iters={} orig_nodes={} folded_nodes={} mismatches={} eval_sum={}",
        iters, orig_nodes, folded_nodes, mismatches, eval_sum
    );
}
