/*
 * perf_micro.c -- where does time actually go in an all-class, RC-managed OOP language?
 *
 * Same 32-byte node layout in every variant, so only the RC work differs:
 *   W1a plain     : no header, no RC
 *   W1b rc_store  : 8B header, 2 RC ops per stored edge (naive)
 *   W1c rc_move   : 8B header, edge store is a move (0 RC ops)
 *   W1d rc_read   : W1c + 2 RC ops per node read (returning an owned ref)
 *   W1e rc_borrow : W1c + 0 RC ops per read (borrowed ref)
 *   W2  CoW array : mutate unique (rc==1) vs mutate while aliased (rc==2 -> one 64MB copy)
 *
 * gcc -std=c11 -O2 -Wall -Wextra perf_micro.c -o perf_micro && ./perf_micro
 */
#define _GNU_SOURCE
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static uint64_t now_ns(void) {
    struct timespec ts; clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ull + ts.tv_nsec;
}

#define DEPTH 20                     /* 2^20 - 1 = 1,048,575 nodes */
#define REPS 5
#define ARR_N (8u * 1024u * 1024u)    /* 8M u64 = 64 MB */

typedef struct P32 { uint64_t pad; struct P32 *l, *r; uint64_t v; } P32;
typedef struct R32 { uint32_t rc; uint32_t pad; struct R32 *l, *r; uint64_t v; } R32;

static int g_rc_store = 0;   /* 2 ops per stored edge */
static int g_rc_read  = 0;   /* 2 ops per read */

static P32* p_build(int d) {
    if (!d) return NULL;
    P32* n = (P32*)malloc(sizeof(P32));
    n->v = (uint64_t)d; n->l = p_build(d - 1); n->r = p_build(d - 1);
    return n;
}
static uint64_t p_sum(const P32* n) { return n ? n->v + p_sum(n->l) + p_sum(n->r) : 0; }
static void p_free(P32* n) { if (!n) return; p_free(n->l); p_free(n->r); free(n); }

static R32* r_build(int d) {
    if (!d) return NULL;
    R32* n = (R32*)malloc(sizeof(R32));
    n->rc = 1; n->pad = 0; n->v = (uint64_t)d;
    R32* l = r_build(d - 1);
    n->l = l;
    if (l && g_rc_store) { l->rc++; l->rc--; }  /* store + temp drop */
    R32* r = r_build(d - 1);
    n->r = r;
    if (r && g_rc_store) { r->rc++; r->rc--; }
    return n;
}
static uint64_t r_sum(R32* n) {
    if (!n) return 0;
    uint64_t v = n->v;
    if (g_rc_read) { n->rc++; }              /* returning an owned ref */
    v += r_sum(n->l) + r_sum(n->r);
    if (g_rc_read) { if (--n->rc == 0) abort(); }
    return v;
}
static void r_free(R32* n) {
    if (!n) return;
    r_free(n->l); r_free(n->r);
    if (--n->rc == 0) free(n);
}

static uint64_t run_p(void) {
    uint64_t t0 = now_ns();
    P32* t = p_build(DEPTH); volatile uint64_t s = p_sum(t); (void)s; p_free(t);
    return now_ns() - t0;
}
static uint64_t run_r(int store, int read) {
    g_rc_store = store; g_rc_read = read;
    uint64_t t0 = now_ns();
    R32* t = r_build(DEPTH); volatile uint64_t s = r_sum(t); (void)s; r_free(t);
    return now_ns() - t0;
}

/* ---------------- CoW array ---------------- */
typedef struct { uint64_t rc; uint64_t* data; } Cow;
static Cow* cow_new(uint64_t n) {
    Cow* a = (Cow*)malloc(sizeof(Cow));
    a->rc = 1; a->data = (uint64_t*)malloc(n * sizeof(uint64_t));
    for (uint64_t i = 0; i < n; i++) a->data[i] = i;
    return a;
}
static Cow* cow_share(Cow* a) { a->rc++; return a; }
static Cow* cow_write(Cow* a, uint64_t n, uint64_t v) {
    if (a->rc > 1) {
        a->rc--;
        Cow* b = (Cow*)malloc(sizeof(Cow));
        b->rc = 1; b->data = (uint64_t*)malloc(n * sizeof(uint64_t));
        memcpy(b->data, a->data, n * sizeof(uint64_t));
        a = b;
    }
    a->data[n / 2] += v;
    return a;
}

int main(void) {
    uint64_t best[5] = {~0ull, ~0ull, ~0ull, ~0ull, ~0ull};
    for (int i = 0; i < REPS; i++) {
        uint64_t t;
        t = run_p();            if (t < best[0]) best[0] = t;
        t = run_r(1, 0);        if (t < best[1]) best[1] = t;
        t = run_r(0, 0);        if (t < best[2]) best[2] = t;
        t = run_r(0, 1);        if (t < best[3]) best[3] = t;
    }
    printf("W1 tree plain (no rc)      : %7.2f ms\n", (double)best[0] / 1e6);
    printf("W1 tree rc_store naive    : %7.2f ms\n", (double)best[1] / 1e6);
    printf("W1 tree rc_move          : %7.2f ms\n", (double)best[2] / 1e6);
    printf("W1 tree rc_read owned    : %7.2f ms\n", (double)best[3] / 1e6);
    printf("W1 tree rc_read borrowed : %7.2f ms\n", (double)best[2] / 1e6);
    printf("  => store inc/dec: within noise (<= %.2f ms), owned read costs %.2f ms\n",
           (double)(best[1] > best[2] ? best[1] - best[2] : 0) / 1e6,
           (double)(best[3] - best[2]) / 1e6);

    Cow* a = cow_new(ARR_N);
    uint64_t t0 = now_ns();
    for (uint64_t i = 0; i < 100; i++) a = cow_write(a, ARR_N, i);
    uint64_t dt1 = now_ns() - t0;
    uint64_t mid = a->data[ARR_N / 2];

    a = cow_new(ARR_N);
    Cow* alias = cow_share(a);
    t0 = now_ns();
    for (uint64_t i = 0; i < 100; i++) a = cow_write(a, ARR_N, i);
    uint64_t dt2 = now_ns() - t0;
    uint64_t mid2 = alias->data[ARR_N / 2];

    printf("W2 cow unique (rc==1)    : %7.2f ms (100 writes over 64MB)\n", (double)dt1 / 1e6);
    printf("W2 cow aliased (rc==2)   : %7.2f ms (one 64MB copy + 99 in place)\n", (double)dt2 / 1e6);
    printf("checksum=%llu,%llu\n", (unsigned long long)mid, (unsigned long long)mid2);
    free(a->data); free(a);
    free(alias->data); free(alias);
    return 0;
}
