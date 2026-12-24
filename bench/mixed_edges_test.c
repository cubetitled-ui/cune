/*
 * mixed_edges_test.c -- pokes the main hole of the previous rc_icnt prototype:
 * a cyclic object that OWNS acyclic children (strings) and stores cyclic values
 * inside a Map-like container. The sweep must:
 *   - trace every edge kind (field, array element, map value),
 *   - decrement marked survivors exactly once for dead -> live edges,
 *   - free acyclic children exactly once (ASan catches double free / UAF),
 *   - keep rc/icnt invariant: real incoming cyclic edges == icnt, rc >= icnt.
 *
 * gcc -std=c11 -O1 -g -static-libasan -fsanitize=address,undefined -Wall -Wextra \
 *     mixed_edges_test.c -o mixed && ./mixed
 */
#define _POSIX_C_SOURCE 200809L
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define MARK_BIT  (1u << 31)
#define ICNT_MASK ((1u << 30) - 1u)

static uint64_t g_str_live = 0, g_str_freed = 0;
static uint64_t g_node_live = 0;
static uint64_t g_map_bufs = 0;

/* ---------------- acyclic child: plain RC string ---------------- */
typedef struct AStr { uint32_t rc; char* s; } AStr;

static AStr* astr_new(const char* s) {
    AStr* a = (AStr*)malloc(sizeof(AStr));
    a->rc = 1;
    a->s = strdup(s);
    g_str_live++;
    return a;
}
static void astr_drop(AStr* a) {
    if (!a) return;
    if (--a->rc == 0) { g_str_live--; g_str_freed++; free(a->s); free(a); }
}

/* ---------------- cyclic object ---------------- */
typedef struct CNode {
    uint32_t rc;
    uint32_t icnt_flags;       /* [31]=mark, [29:0]=icnt */
    struct CNode* a;           /* cyclic edge */
    AStr* label;               /* owned acyclic child */
    AStr** keys;               /* map keys   (acyclic) */
    struct CNode** vals;       /* map values (cyclic edges) */
    uint32_t n, cap;
    uint32_t real_in;          /* verification only */
} CNode;

static CNode** g_reg = NULL;
static size_t g_nreg = 0, g_capreg = 0;

static inline uint32_t icnt_of(const CNode* n) { return n->icnt_flags & ICNT_MASK; }
static inline bool marked(const CNode* n) { return (n->icnt_flags & MARK_BIT) != 0; }

static CNode* cnew(const char* label) {
    CNode* n = (CNode*)calloc(1, sizeof(CNode));
    n->rc = 1;
    n->label = astr_new(label);
    if (g_nreg == g_capreg) {
        g_capreg = g_capreg ? g_capreg * 2 : 64;
        g_reg = (CNode**)realloc(g_reg, g_capreg * sizeof(CNode*));
    }
    g_reg[g_nreg++] = n;
    g_node_live++;
    return n;
}
static void reg_remove(CNode* n) {
    for (size_t i = 0; i < g_nreg; i++) if (g_reg[i] == n) { g_reg[i] = g_reg[--g_nreg]; return; }
    fprintf(stderr, "reg_remove: not found\n"); abort();
}

static CNode* g_stk[4096];
static size_t g_sp = 0;

/* freeing a node whose rc already hit 0: every target is alive, decrement all */
static void drain_zero(void) {
    while (g_sp) {
        CNode* n = g_stk[--g_sp];
        if (n->a) { CNode* p = n->a; p->icnt_flags--; if (--p->rc == 0) g_stk[g_sp++] = p; }
        for (uint32_t i = 0; i < n->n; i++) {
            CNode* p = n->vals[i];
            if (p) { p->icnt_flags--; if (--p->rc == 0) g_stk[g_sp++] = p; }
        }
        for (uint32_t i = 0; i < n->n; i++) astr_drop(n->keys[i]);
        free(n->keys); free(n->vals);
        astr_drop(n->label);
        reg_remove(n);
        g_node_live--;
        free(n);
    }
}
static void c_ext_inc(CNode* n) { if (n) n->rc++; }
static void c_ext_drop(CNode* n) {
    if (!n) return;
    if (--n->rc == 0) { g_stk[g_sp++] = n; drain_zero(); }
}
static void c_link(CNode** slot, CNode* v) {
    CNode* old = *slot;
    if (v) { v->rc++; v->icnt_flags++; }
    *slot = v;
    if (old) {
        old->icnt_flags--;
        if (--old->rc == 0) { g_stk[g_sp++] = old; drain_zero(); }
    }
}
static void c_map_put(CNode* m, const char* key, CNode* val) {
    if (m->n == m->cap) {
        m->cap = m->cap ? m->cap * 2 : 4;
        m->keys = (AStr**)realloc(m->keys, m->cap * sizeof(AStr*));
        m->vals = (CNode**)realloc(m->vals, m->cap * sizeof(CNode*));
        g_map_bufs++;
    }
    m->keys[m->n] = astr_new(key);
    if (val) { val->rc++; val->icnt_flags++; }
    m->vals[m->n] = val;
    m->n++;
}

/* ---------------- local mark-sweep over the cyclic pool ---------------- */
static void sweep(void) {
    CNode* stack[4096];
    size_t sp = 0;
    for (size_t i = 0; i < g_nreg; i++) {
        CNode* n = g_reg[i];
        if (n->rc > icnt_of(n) && !marked(n)) { n->icnt_flags |= MARK_BIT; stack[sp++] = n; }
    }
    while (sp) {
        CNode* n = stack[--sp];
        if (n->a && !marked(n->a)) { n->a->icnt_flags |= MARK_BIT; stack[sp++] = n->a; }
        for (uint32_t i = 0; i < n->n; i++) {
            CNode* v = n->vals[i];
            if (v && !marked(v)) { v->icnt_flags |= MARK_BIT; stack[sp++] = v; }
        }
    }
    /* phase A: dead -> marked decrements (nothing freed yet) */
    for (size_t i = 0; i < g_nreg; i++) {
        CNode* n = g_reg[i];
        if (marked(n)) continue;
        if (n->a && marked(n->a)) {
            CNode* p = n->a;
            if (p->rc == 0 || icnt_of(p) == 0) { fprintf(stderr, "underflow A\n"); abort(); }
            p->rc--; p->icnt_flags--;
        }
        for (uint32_t j = 0; j < n->n; j++) {
            CNode* p = n->vals[j];
            if (p && marked(p)) {
                if (p->rc == 0 || icnt_of(p) == 0) { fprintf(stderr, "underflow V\n"); abort(); }
                p->rc--; p->icnt_flags--;
            }
        }
    }
    /* phase B: free unmarked, clear marks, drop owned acyclic data */
    size_t w = 0;
    for (size_t i = 0; i < g_nreg; i++) {
        CNode* n = g_reg[i];
        if (marked(n)) { n->icnt_flags &= ~MARK_BIT; g_reg[w++] = n; continue; }
        for (uint32_t j = 0; j < n->n; j++) astr_drop(n->keys[j]);
        free(n->keys); free(n->vals);
        astr_drop(n->label);
        g_node_live--;
        free(n);
    }
    g_nreg = w;
    /* verify exact incoming cyclic edges and rc >= icnt on survivors */
    for (size_t i = 0; i < g_nreg; i++) g_reg[i]->real_in = 0;
    for (size_t i = 0; i < g_nreg; i++) {
        CNode* n = g_reg[i];
        if (n->a) n->a->real_in++;
        for (uint32_t j = 0; j < n->n; j++) if (n->vals[j]) n->vals[j]->real_in++;
    }
    for (size_t i = 0; i < g_nreg; i++) {
        CNode* n = g_reg[i];
        if (icnt_of(n) != n->real_in || n->rc < icnt_of(n)) {
            fprintf(stderr, "INVARIANT FAIL rc=%u icnt=%u real_in=%u\n", n->rc, icnt_of(n), n->real_in);
            abort();
        }
    }
}

static void snap(const char* tag) {
    printf("%-22s nodes=%llu strings_live=%llu strings_freed=%llu\n", tag,
           (unsigned long long)g_node_live, (unsigned long long)g_str_live,
           (unsigned long long)g_str_freed);
}

int main(void) {
    /* Scenario 1: two-node cycle, each owns a label, maps cross-reference,
     * and one map key is shared between both nodes. */
    CNode* A = cnew("A");
    CNode* B = cnew("B");
    c_link(&A->a, B);
    c_link(&B->a, A);
    c_map_put(A, "k1", B);
    c_map_put(A, "k2", A);
    c_map_put(B, "k1", A);     /* same key text -> independent AStr, fine */
    c_map_put(B, "k3", B);
    snap("built");
    c_ext_drop(A);
    c_ext_drop(B);
    sweep();
    snap("after sweep");
    if (g_node_live != 0 || g_str_live != 0) { fprintf(stderr, "LEAK scenario 1\n"); return 1; }

    /* Scenario 2: keep one external root -> whole cycle + labels stay alive. */
    A = cnew("A2");
    B = cnew("B2");
    c_link(&A->a, B);
    c_link(&B->a, A);
    c_map_put(A, "x", B);
    CNode* keep = A;
    c_ext_inc(keep);
    c_ext_drop(A);
    c_ext_drop(B);
    sweep();
    snap("live sweep");
    if (g_node_live != 2 || g_str_live != 3) { fprintf(stderr, "PREMATURE FREE\n"); return 1; }
    c_ext_drop(keep);
    sweep();
    snap("final");
    if (g_node_live != 0 || g_str_live != 0) { fprintf(stderr, "LEAK scenario 2\n"); return 1; }

    printf("PASSED: mixed edges freed exactly once, invariant exact, map_buf_sets=%llu\n",
           (unsigned long long)g_map_bufs);
    return 0;
}
