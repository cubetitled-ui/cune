#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <memory>

static constexpr int64_t MOD = 1000000007;

static inline int64_t norm(int64_t x) {
    int64_t r = x % MOD;
    return (r < 0) ? (r + MOD) : r;
}

static inline int64_t next_lcg(int64_t s) {
    int64_t r = (s * 48271) % 2147483647;
    return (r <= 0) ? (r + 2147483646) : r;
}

enum class Op { Lit, Add, Sub, Mul, Neg };

struct Expr {
    Op op;
    int64_t value;
    std::unique_ptr<Expr> left;
    std::unique_ptr<Expr> right;
};

static std::unique_ptr<Expr> mk_lit(int64_t v) {
    return std::make_unique<Expr>(Expr{Op::Lit, norm(v), nullptr, nullptr});
}

static std::unique_ptr<Expr> mk_unary(Op op, std::unique_ptr<Expr> child) {
    return std::make_unique<Expr>(Expr{op, 0, std::move(child), nullptr});
}

static std::unique_ptr<Expr> mk_bin(Op op, std::unique_ptr<Expr> l, std::unique_ptr<Expr> r) {
    return std::make_unique<Expr>(Expr{op, 0, std::move(l), std::move(r)});
}

static std::unique_ptr<Expr> build_tree(int64_t seed, int64_t depth) {
    int64_t s = next_lcg(seed);
    if (depth <= 0 || (depth <= 3 && (s % 6 == 0))) {
        return mk_lit(s % 97);
    }
    int64_t ls = next_lcg((s % 1000000000) + 17);
    int64_t rs = next_lcg((s % 1000000000) + 7919);
    int64_t kind = s % 7;
    if (kind == 0) {
        return mk_unary(Op::Neg, build_tree(ls, depth - 1));
    }
    auto l = build_tree(ls, depth - 1);
    auto r = build_tree(rs, depth - 1);
    if (kind <= 2) {
        return mk_bin(Op::Add, std::move(l), std::move(r));
    }
    if (kind <= 4) {
        return mk_bin(Op::Sub, std::move(l), std::move(r));
    }
    return mk_bin(Op::Mul, std::move(l), std::move(r));
}

static int64_t eval_tree(const Expr* e) {
    if (e->op == Op::Lit) {
        return e->value;
    }
    if (e->op == Op::Neg) {
        return norm(-eval_tree(e->left.get()));
    }
    int64_t lv = eval_tree(e->left.get());
    int64_t rv = eval_tree(e->right.get());
    if (e->op == Op::Add) {
        return norm(lv + rv);
    }
    if (e->op == Op::Sub) {
        return norm(lv - rv);
    }
    return norm(lv * rv);
}

static int64_t count_nodes(const Expr* e) {
    if (!e) {
        return 0;
    }
    return 1 + count_nodes(e->left.get()) + count_nodes(e->right.get());
}

static std::unique_ptr<Expr> fold_tree(const Expr* e) {
    if (e->op == Op::Lit) {
        return mk_lit(e->value);
    }
    if (e->op == Op::Neg) {
        auto fa = fold_tree(e->left.get());
        if (fa->op == Op::Lit) {
            return mk_lit(norm(-fa->value));
        }
        return mk_unary(Op::Neg, std::move(fa));
    }
    auto fa = fold_tree(e->left.get());
    auto fb = fold_tree(e->right.get());
    if (e->op == Op::Add) {
        if (fa->op == Op::Lit && fb->op == Op::Lit) {
            return mk_lit(norm(fa->value + fb->value));
        }
        if (fa->op == Op::Lit && fa->value == 0) {
            return fb;
        }
        if (fb->op == Op::Lit && fb->value == 0) {
            return fa;
        }
        return mk_bin(Op::Add, std::move(fa), std::move(fb));
    }
    if (e->op == Op::Sub) {
        if (fa->op == Op::Lit && fb->op == Op::Lit) {
            return mk_lit(norm(fa->value - fb->value));
        }
        if (fb->op == Op::Lit && fb->value == 0) {
            return fa;
        }
        return mk_bin(Op::Sub, std::move(fa), std::move(fb));
    }
    if (fa->op == Op::Lit && fb->op == Op::Lit) {
        return mk_lit(norm(fa->value * fb->value));
    }
    if ((fa->op == Op::Lit && fa->value == 0) || (fb->op == Op::Lit && fb->value == 0)) {
        return mk_lit(0);
    }
    if (fa->op == Op::Lit && fa->value == 1) {
        return fb;
    }
    if (fb->op == Op::Lit && fb->value == 1) {
        return fa;
    }
    return mk_bin(Op::Mul, std::move(fa), std::move(fb));
}

int main(int argc, char** argv) {
    int64_t iters = (argc > 1) ? std::atoll(argv[1]) : 400;
    const int64_t depth = 11;
    int64_t seed = 424242;

    int64_t eval_sum = 0;
    int64_t orig_nodes = 0;
    int64_t folded_nodes = 0;
    int64_t mismatches = 0;

    for (int64_t i = 0; i < iters; ++i) {
        seed = next_lcg(seed);
        auto tree = build_tree(seed, depth);
        int64_t v1 = eval_tree(tree.get());
        orig_nodes += count_nodes(tree.get());
        auto folded = fold_tree(tree.get());
        int64_t v2 = eval_tree(folded.get());
        folded_nodes += count_nodes(folded.get());
        if (v1 != v2) {
            mismatches += 1;
        }
        eval_sum = norm(eval_sum + v2);
    }

    std::cout << "iters=" << iters << " orig_nodes=" << orig_nodes
              << " folded_nodes=" << folded_nodes << " mismatches=" << mismatches
              << " eval_sum=" << eval_sum << "\n";
    return 0;
}
