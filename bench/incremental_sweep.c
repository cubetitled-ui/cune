/*
 * incremental_sweep.c -- budgeted (incremental) cyclic sweep for rc_icnt.
 *
 * Same model as bench_rc_icnt_v2.c, reduced to one class (GNode{a,b}):
 *   header 8B {rc, icnt|inuse|mark}, slab 64KB, anchors = rc > icnt,
 *   garbage = inuse && !marked at end of marking.
 *
 * Difference: the sweep is a resumable state machine driven in small
 * budgeted steps from the allocator (and by gc_collect()):
 *
 *   IDLE -> MARK (seed scan + mark traversal, interleaved)
 *        -> SWEEP (free unmarked via cursor, interleaved)
 *        -> CLEAR (clear mark bits via cursor, interleaved) -> IDLE
 *
 * Safety rules that make interleaving with user code sound (single task):
 *   1. Link/ext_inc barrier: during MARK/SWEEP, touching an inuse node marks
 *      it and pushes it on the mark stack (resurrection is safe).
 *   2. Allocation barrier: nodes born during MARK/SWEEP are born marked and
 *      survive this cycle.
 *   3. Deferred reuse: slots freed during sweep (by sweep or by rc==0 drain)
 *      go to a pending list, NOT the free list, until the cycle ends. Stale
 *      pointers from garbage nodes therefore cannot hit a reused slot.
 *   4. Mark-stack pops re-check inuse (a marked node may have been drained
 *      to rc==0 by an unlink between steps; its slot is pending, not reused).
 *   5. During CLEAR barriers are off; the next cycle starts only after CLEAR
 *      completes, so no stray mark bits survive into a new cycle.
 *
 * Known, documented approximations (safe direction only):
 *   - A node marked but later made garbage mid-cycle survives one extra cycle.
 *   - If a dead predecessor is swept before a resurrection marks its target,
 *     icnt/rc keep a phantom +1 pair on the target: rc-icnt difference (the
 *     anchor test) is unaffected and the pair cancels when the target dies.
 *   - Holding only a *borrowed* pointer to an unreachable node and touching
 *     it after the sweep cursor passed it is excluded: in the language an
 *     owning handle is an external ref, which the barrier credits.
 *
 * Modes:
 *   ./inc_sweep test   correctness scenarios (resurrection, newborn, churn)
 *   ./inc_sweep stw    stop-the-world: one step with infinite budget
 *   ./inc_sweep inc    budgeted steps interleaved with churn allocations
 *
 * gcc -std=c11 -O2 -Wall -Wextra incremental_sweep.c -o inc_sweep
 * gcc -std=c11 -O1 -g -fsanitize=address,undefined incremental_sweep.c -o inc_asan
 */
#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stdbool.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <assert.h>
#include <time.h>
#include <limits.h>

#define SLAB_SIZE 65536ULL
#define SLAB_MASK (~(SLAB_SIZE - 1ULL))
#define STEP_BUDGET 256u          /* slot visits / pops per step */
#define GROUP 20                  /* nodes per guild-like cycle */

static uint64_t now_ns(void) {
    struct timespec ts; clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

/* ---------------- object model (one class) ---------------- */
#define MARK_BIT  (1u << 31)
#define INUSE_BIT (1u << 30)
#define ICNT_MASK ((1u << 30) - 1u)

typedef struct { uint32_t rc; uint32_t icnt_flags; } Hdr;

typedef struct GNode {
    Hdr h;
    int64_t id;
    struct GNode *a, *b;
} GNode;

typedef struct Slab {
    struct Slab *next;
    uint32_t slot_sz, capacity, bumped, live, _pad[3];
} Slab;

static Slab *g_slabs = NULL;          /* newest first */
static void *g_free_list = NULL;      /* reusable now */
static void *g_pending = NULL;        /* freed this cycle, reusable at end */
static uint64_t g_live = 0;           /* inuse slots */
static uint64_t g_allocs_since = 0;
static uint64_t g_next_at = 16384;
static uint64_t g_sweeps = 0, g_steps = 0;
static uint64_t g_max_step_ns = 0, g_total_step_ns = 0;
static uint64_t g_peak_slab_bytes = 0, g_cur_slab_bytes = 0;
static uint64_t g_checksum = 0;

static inline Slab *slab_of(const void *p) { return (Slab *)((uintptr_t)p & SLAB_MASK); }
static inline uint32_t icnt_of(const Hdr *h) { return h->icnt_flags & ICNT_MASK; }
static inline bool inuse_of(const Hdr *h) { return (h->icnt_flags & INUSE_BIT) != 0; }
static inline bool marked_of(const Hdr *h) { return (h->icnt_flags & MARK_BIT) != 0; }
static inline uint32_t slot_sz(void) { return (uint32_t)((sizeof(GNode) + 7ULL) & ~7ULL); }
static inline uint8_t *slab_base(Slab *s) {
    return (uint8_t *)s + ((sizeof(Slab) + 7ULL) & ~7ULL);
}

/* ---------------- sweep state machine ---------------- */
enum { PH_IDLE, PH_MARKING, PH_SWEEPING, PH_CLEARING };
static int g_phase = PH_IDLE;
static Slab *g_cursor_slab = NULL;    /* shared cursor, reset per phase */
static uint32_t g_cursor_slot = 0;

static Hdr **g_mark_stk = NULL;
static size_t g_mark_sp = 0, g_mark_cap = 0;
static Hdr **g_drop_stk = NULL;
static size_t g_drop_sp = 0, g_drop_cap = 0;

static void stk_push(Hdr ***stk, size_t *sp, size_t *cap, Hdr *h) {
    if (*sp == *cap) {
        *cap = *cap ? *cap * 2 : 4096;
        *stk = (Hdr **)realloc(*stk, *cap * sizeof(Hdr *));
        if (!*stk) { fprintf(stderr, "OOM stack\n"); exit(1); }
    }
    (*stk)[(*sp)++] = h;
}

/* Barrier: credit a node touched by live code during MARK/SWEEP. */
static inline void barrier_touch(Hdr *h) {
    if (!h || g_phase == PH_IDLE || g_phase == PH_CLEARING) return;
    if (!inuse_of(h) || marked_of(h)) return;   /* pending-freed slot: excluded case */
    h->icnt_flags |= MARK_BIT;
    stk_push(&g_mark_stk, &g_mark_sp, &g_mark_cap, h);
}

static void start_sweep(void) {
    if (g_phase != PH_IDLE) return;
    g_phase = PH_MARKING;
    g_cursor_slab = g_slabs;
    g_cursor_slot = 0;
    g_mark_sp = 0;
    g_sweeps++;
}

/* Advance cursor by one slot; false when all slabs visited. */
static bool cursor_next_slot(Hdr **out) {
    while (g_cursor_slab) {
        Slab *s = g_cursor_slab;
        if (g_cursor_slot < s->bumped) {
            Hdr *h = (Hdr *)(slab_base(s) + (size_t)g_cursor_slot * s->slot_sz);
            g_cursor_slot++;
            *out = h;
            return true;
        }
        g_cursor_slab = s->next;
        g_cursor_slot = 0;
    }
    return false;
}

static void free_slot(Hdr *h) {
    GNode *g = (GNode *)h;
    g->a = NULL; g->b = NULL;
    h->rc = 0;
    h->icnt_flags = 0;
    slab_of(h)->live--;
    g_live--;
    *(void **)((uint8_t *)h + 8) = NULL;
    if (g_phase != PH_IDLE) {           /* deferred reuse until cycle ends */
        *(void **)((uint8_t *)h + 8) = g_pending;
        g_pending = h;
    } else {
        *(void **)((uint8_t *)h + 8) = g_free_list;
        g_free_list = h;
    }
}

static void drain_drops(void) {
    while (g_drop_sp > 0) {
        Hdr *h = g_drop_stk[--g_drop_sp];
        GNode *g = (GNode *)h;
        if (g->a) { Hdr *c = &g->a->h; c->icnt_flags--; if (--c->rc == 0) stk_push(&g_drop_stk, &g_drop_sp, &g_drop_cap, c); g->a = NULL; }
        if (g->b) { Hdr *c = &g->b->h; c->icnt_flags--; if (--c->rc == 0) stk_push(&g_drop_stk, &g_drop_sp, &g_drop_cap, c); g->b = NULL; }
        free_slot(h);
    }
}

static inline void ext_inc(Hdr *h) {
    if (!h) return;
    h->rc++;
    barrier_touch(h);
}
static inline void ext_drop(Hdr *h) {
    if (!h) return;
    if (--h->rc == 0) { stk_push(&g_drop_stk, &g_drop_sp, &g_drop_cap, h); drain_drops(); }
}

/* field: 0 = a, 1 = b. Owner is a live object here (barrier credits it too). */
static void link_field(GNode *owner, int field, GNode *newv) {
    GNode **slot = field ? &owner->b : &owner->a;
    GNode *old = *slot;
    barrier_touch(&owner->h);
    if (newv) { ext_inc(&newv->h); newv->h.icnt_flags++; }
    *slot = newv;
    if (old) {
        old->h.icnt_flags--;
        if (--old->h.rc == 0) { stk_push(&g_drop_stk, &g_drop_sp, &g_drop_cap, &old->h); drain_drops(); }
    }
}

static void finish_cycle(void) {
    /* release deferred slots */
    while (g_pending) {
        void *h = g_pending;
        g_pending = *(void **)((uint8_t *)h + 8);
        *(void **)((uint8_t *)h + 8) = g_free_list;
        g_free_list = h;
    }
    assert(g_mark_sp == 0);
    g_phase = PH_IDLE;
    g_cursor_slab = NULL; g_cursor_slot = 0;
    g_allocs_since = 0;
    g_next_at = (g_live / 2) + 16384;
}

/* One budgeted step. Returns ops performed. */
static uint32_t sweep_step(uint32_t budget) {
    uint64_t t0 = now_ns();
    uint32_t ops = 0;
    while (ops < budget && g_phase != PH_IDLE) {
        if (g_phase == PH_MARKING) {
            if (g_mark_sp > 0) {
                Hdr *h = g_mark_stk[--g_mark_sp];
                ops++;
                if (!inuse_of(h) || !marked_of(h)) continue;  /* drained meanwhile */
                GNode *g = (GNode *)h;
                GNode *ch[2] = { g->a, g->b };
                for (int i = 0; i < 2; i++) {
                    Hdr *c = ch[i] ? &ch[i]->h : NULL;
                    if (c && inuse_of(c) && !marked_of(c)) {
                        c->icnt_flags |= MARK_BIT;
                        stk_push(&g_mark_stk, &g_mark_sp, &g_mark_cap, c);
                    }
                }
            } else {
                Hdr *h;
                if (!cursor_next_slot(&h)) {           /* marking complete */
                    g_phase = PH_SWEEPING;
                    g_cursor_slab = g_slabs; g_cursor_slot = 0;
                    continue;
                }
                ops++;
                if (inuse_of(h) && !marked_of(h) && h->rc > icnt_of(h)) {
                    h->icnt_flags |= MARK_BIT;
                    stk_push(&g_mark_stk, &g_mark_sp, &g_mark_cap, h);
                }
            }
        } else if (g_phase == PH_SWEEPING) {
            if (g_mark_sp > 0) {                        /* resurrection work first */
                Hdr *h = g_mark_stk[--g_mark_sp];
                ops++;
                if (!inuse_of(h) || !marked_of(h)) continue;
                GNode *g = (GNode *)h;
                GNode *ch[2] = { g->a, g->b };
                for (int i = 0; i < 2; i++) {
                    Hdr *c = ch[i] ? &ch[i]->h : NULL;
                    if (c && inuse_of(c) && !marked_of(c)) {
                        c->icnt_flags |= MARK_BIT;
                        stk_push(&g_mark_stk, &g_mark_sp, &g_mark_cap, c);
                    }
                }
                continue;
            }
            Hdr *h;
            if (!cursor_next_slot(&h)) {           /* sweeping complete */
                g_phase = PH_CLEARING;
                g_cursor_slab = g_slabs; g_cursor_slot = 0;
                continue;
            }
            ops++;
            if (!inuse_of(h) || marked_of(h)) continue;
            /* dead node: unlink edges to marked survivors (exact rc/icnt) */
            GNode *g = (GNode *)h;
            GNode *ch[2] = { g->a, g->b };
            for (int i = 0; i < 2; i++) {
                Hdr *c = ch[i] ? &ch[i]->h : NULL;
                if (c && inuse_of(c) && marked_of(c)) { c->rc--; c->icnt_flags--; }
            }
            free_slot(h);                           /* -> pending, not reused yet */
        } else { /* CLEARING */
            Hdr *h;
            if (!cursor_next_slot(&h)) { finish_cycle(); break; }
            ops++;
            if (inuse_of(h)) h->icnt_flags &= ~MARK_BIT;
        }
    }
    uint64_t dt = now_ns() - t0;
    g_steps++;
    g_total_step_ns += dt;
    if (dt > g_max_step_ns) g_max_step_ns = dt;
    return ops;
}

static void collect_until_idle(uint32_t budget) {
    if (g_phase == PH_IDLE) start_sweep();
    while (g_phase != PH_IDLE) sweep_step(budget);
}

/* ---------------- allocator (drives the sweep) ---------------- */
static Slab *new_slab(void) {
    void *p = NULL;
    if (posix_memalign(&p, SLAB_SIZE, SLAB_SIZE) != 0 || !p) { fprintf(stderr, "OOM slab\n"); exit(1); }
    g_cur_slab_bytes += SLAB_SIZE;
    if (g_cur_slab_bytes > g_peak_slab_bytes) g_peak_slab_bytes = g_cur_slab_bytes;
    Slab *s = (Slab *)p;
    uint32_t hdr_sz = (uint32_t)((sizeof(Slab) + 7ULL) & ~7ULL);
    s->next = g_slabs; s->slot_sz = slot_sz();
    s->capacity = (uint32_t)((SLAB_SIZE - hdr_sz) / s->slot_sz);
    s->bumped = 0; s->live = 0;
    g_slabs = s;
    return s;
}

static GNode *node_alloc(int64_t id) {
    g_allocs_since++;
    if (g_phase == PH_IDLE && g_allocs_since >= g_next_at) start_sweep();
    if (g_phase != PH_IDLE) sweep_step(STEP_BUDGET);   /* spend budget here */
    Hdr *h;
    if (g_free_list) {
        h = (Hdr *)g_free_list;
        g_free_list = *(void **)((uint8_t *)h + 8);
    } else {
        if (!g_slabs || g_slabs->bumped >= g_slabs->capacity) new_slab();
        Slab *s = g_slabs;
        h = (Hdr *)(slab_base(s) + (size_t)s->bumped * s->slot_sz);
        s->bumped++;
    }
    slab_of(h)->live++;
    g_live++;
    h->rc = 1;
    h->icnt_flags = INUSE_BIT;
    if (g_phase == PH_MARKING || g_phase == PH_SWEEPING)
        h->icnt_flags |= MARK_BIT;                      /* born marked */
    GNode *g = (GNode *)h;
    g->id = id; g->a = NULL; g->b = NULL;
    return g;
}

/* ---------------- verification (only at IDLE quiescence) ---------------- */
static uint64_t count_live_slots(void) {
    uint64_t n = 0;
    for (Slab *s = g_slabs; s; s = s->next)
        for (uint32_t i = 0; i < s->bumped; i++)
            if (inuse_of((Hdr *)(slab_base(s) + (size_t)i * s->slot_sz))) n++;
    return n;
}

static void verify_invariants(const char *where) {
    assert(g_phase == PH_IDLE);
    assert(count_live_slots() == g_live);
    /* exact icnt: count real incoming edges */
    size_t n = 0, cap = 1024;
    Hdr **ptrs = (Hdr **)malloc(cap * sizeof(Hdr *));
    for (Slab *s = g_slabs; s; s = s->next)
        for (uint32_t i = 0; i < s->bumped; i++) {
            Hdr *h = (Hdr *)(slab_base(s) + (size_t)i * s->slot_sz);
            if (inuse_of(h)) {
                assert(h->rc >= icnt_of(h));
                assert(!marked_of(h));                  /* no stray marks */
                if (n == cap) { cap *= 2; ptrs = (Hdr **)realloc(ptrs, cap * sizeof(Hdr *)); }
                ptrs[n++] = (Hdr *)h;
            }
        }
    size_t hcap = 1; while (hcap < n * 2 + 16) hcap <<= 1;
    Hdr **keys = (Hdr **)calloc(hcap, sizeof(Hdr *));
    uint32_t *cnts = (uint32_t *)calloc(hcap, sizeof(uint32_t));
    size_t mask = hcap - 1;
    for (size_t i = 0; i < n; i++) {
        size_t idx = ((uintptr_t)ptrs[i] >> 4) & mask;
        while (keys[idx]) idx = (idx + 1) & mask;
        keys[idx] = ptrs[i];
    }
    for (size_t i = 0; i < n; i++) {
        GNode *g = (GNode *)ptrs[i];
        GNode *ch[2] = { g->a, g->b };
        for (int k = 0; k < 2; k++) {
            Hdr *t = ch[k] ? &ch[k]->h : NULL;
            if (!t) continue;
            assert(inuse_of(t));
            size_t idx = ((uintptr_t)t >> 4) & mask;
            while (keys[idx] != t) { assert(keys[idx]); idx = (idx + 1) & mask; }
            cnts[idx]++;
        }
    }
    for (size_t i = 0; i < hcap; i++) if (keys[i]) {
        if (icnt_of(keys[i]) != cnts[i]) {
            fprintf(stderr, "ICNT MISMATCH at %s: stored=%u real=%u rc=%u\n",
                    where, icnt_of(keys[i]), cnts[i], keys[i]->rc);
            assert(0);
        }
    }
    free(ptrs); free(keys); free(cnts);
}

/* ---------------- workload helpers ---------------- */
static void make_group(GNode **out, int64_t base) {
    GNode *g[GROUP];
    for (int k = 0; k < GROUP; k++) { g[k] = node_alloc(base + k); }
    for (int k = 0; k < GROUP; k++) {
        link_field(g[k], 0, g[(k + 1) % GROUP]);
        link_field(g[k], 1, g[(k + 7) % GROUP]);
    }
    for (int k = 1; k < GROUP; k++) ext_drop(&g[k]->h);
    out[0] = g[0];
}

static uint64_t group_checksum(GNode *root) {
    uint64_t s = 0;
    GNode *cur = root;
    for (int k = 0; k < GROUP; k++) { s += (uint64_t)cur->id * (uint64_t)(k + 1); cur = cur->a; }
    return s;
}

static void drop_group(GNode *root) { ext_drop(&root->h); }

/* ---------------- correctness scenarios ---------------- */
static void test_basic(void) {
    GNode *live; make_group(&live, 1000);
    GNode *garb; make_group(&garb, 2000); drop_group(garb);
    assert(g_live == 2 * GROUP);
    /* interleaved churn allocs drive the sweep from the allocator */
    for (int i = 0; i < 3000; i++) {
        GNode *t; make_group(&t, 10000 + i * GROUP); drop_group(t);
    }
    collect_until_idle(STEP_BUDGET);
    assert(g_live == GROUP);
    verify_invariants("basic after churn");
    assert(group_checksum(live) != 0);
    drop_group(live);
    collect_until_idle(STEP_BUDGET);
    assert(g_live == 0);
    verify_invariants("basic final");
    printf("test_basic: PASSED (live anchored survived, garbage collected)\n");
}

static void test_resurrection(void) {
    GNode *live; make_group(&live, 5000);
    GNode *victim; make_group(&victim, 6000);
    int64_t vid = victim->id;
    drop_group(victim);                       /* unreachable cycle, borrowed ptr only */
    start_sweep();                            /* no steps yet: victim untouched */
    link_field(live, 1, victim);              /* barrier must credit victim */
    collect_until_idle(STEP_BUDGET);
    assert(victim->id == vid);                /* still alive and readable */
    assert(g_live == 2 * GROUP);
    link_field(live, 1, NULL);                /* unlink -> garbage again */
    collect_until_idle(STEP_BUDGET);
    assert(g_live == GROUP);
    drop_group(live);
    collect_until_idle(STEP_BUDGET);
    assert(g_live == 0);
    printf("test_resurrection: PASSED (link barrier rescued marked-cycle)\n");
}

static void test_newborn_during_sweep(void) {
    GNode *live; make_group(&live, 7000);
    GNode *garb; make_group(&garb, 8000); drop_group(garb);
    for (int i = 0; i < 500; i++) { GNode *t; make_group(&t, 30000 + i * GROUP); drop_group(t); }
    start_sweep();
    while (g_phase != PH_SWEEPING) sweep_step(64);   /* enter sweep phase */
    GNode *newborn; make_group(&newborn, 9000);       /* born during SWEEPING */
    assert(g_phase != PH_IDLE);
    collect_until_idle(STEP_BUDGET);
    assert(newborn->id == 9000);
    assert(group_checksum(newborn) != 0);
    assert(group_checksum(live) != 0);
    verify_invariants("newborn");
    drop_group(newborn); drop_group(live);
    collect_until_idle(STEP_BUDGET);
    assert(g_live == 0);
    printf("test_newborn_during_sweep: PASSED (born-marked survived its birth cycle)\n");
}

static void test_pause_budget(void) {
    /* one huge cycle set, garbage churn, assert every step is short */
    enum { LOTS = 2000 };
    GNode *roots[LOTS];
    for (int i = 0; i < LOTS; i++) make_group(&roots[i], 100000 + (int64_t)i * GROUP);
    for (int i = 0; i < 1000; i++) { GNode *t; make_group(&t, 500000 + (int64_t)i * GROUP); drop_group(t); }
    g_max_step_ns = 0;
    collect_until_idle(STEP_BUDGET);
    double max_ms = (double)g_max_step_ns / 1e6;
    printf("test_pause_budget: max_step=%.3f ms over %llu sweeps (budget=%u)\n",
           max_ms, (unsigned long long)g_sweeps, STEP_BUDGET);
    assert(max_ms < 5.0);   /* budgeted steps must stay well below STW pause */
    assert(g_live == (uint64_t)LOTS * GROUP);
    verify_invariants("pause_budget");
    for (int i = 0; i < LOTS; i++) drop_group(roots[i]);
    collect_until_idle(STEP_BUDGET);
    assert(g_live == 0);
    printf("test_pause_budget: PASSED\n");
}

static void run_test(void) {
    test_basic();
    test_resurrection();
    test_newborn_during_sweep();
    test_pause_budget();
    printf("ALL INCREMENTAL TESTS PASSED live=%llu max_step_ms=%.3f total_step_ms=%.2f steps=%llu\n",
           (unsigned long long)g_live, (double)g_max_step_ns / 1e6,
           (double)g_total_step_ns / 1e6, (unsigned long long)g_steps);
}

/* ---------------- benchmark: STW vs incremental ---------------- */
static void run_bench(int incremental) {
    enum { LIVE_GROUPS = 5000, GARBAGE_GROUPS = 3000, CHURN = 2000 };
    GNode **world = (GNode **)calloc(LIVE_GROUPS, sizeof(GNode *));
    uint64_t t0 = now_ns();
    for (int i = 0; i < LIVE_GROUPS; i++) make_group(&world[i], (int64_t)i * GROUP);
    for (int i = 0; i < GARBAGE_GROUPS; i++) { GNode *t; make_group(&t, 1000000 + (int64_t)i * GROUP); drop_group(t); }
    uint64_t build_ns = now_ns() - t0;

    g_max_step_ns = 0; g_total_step_ns = 0; g_steps = 0;
    uint64_t c0 = now_ns();
    if (!incremental) {
        collect_until_idle(1u << 30);          /* whole sweep in one step */
    } else {
        start_sweep();
        for (int i = 0; i < CHURN; i++) {      /* churn allocs drive steps (256/step) */
            GNode *t; make_group(&t, 2000000 + (int64_t)i * GROUP); drop_group(t);
        }
        collect_until_idle(STEP_BUDGET);
    }
    uint64_t collect_ns = now_ns() - c0;
    for (int i = 0; i < LIVE_GROUPS; i++) g_checksum += group_checksum(world[i]);
    assert(g_live == (uint64_t)LIVE_GROUPS * GROUP);
    verify_invariants(incremental ? "bench-inc" : "bench-stw");

    for (int i = 0; i < LIVE_GROUPS; i++) drop_group(world[i]);
    collect_until_idle(incremental ? STEP_BUDGET : (1u << 30));
    assert(g_live == 0);
    free(world);

    printf("mode=%s build_ms=%7.2f collect_ms=%7.2f max_pause_ms=%7.3f total_pause_ms=%7.2f steps=%llu sweeps=%llu live=%llu slab_mb=%.2f checksum=%llu\n",
           incremental ? "inc" : "stw",
           (double)build_ns / 1e6, (double)collect_ns / 1e6,
           (double)g_max_step_ns / 1e6, (double)g_total_step_ns / 1e6,
           (unsigned long long)g_steps, (unsigned long long)g_sweeps,
           (unsigned long long)g_live, (double)g_peak_slab_bytes / (1024.0 * 1024.0),
           (unsigned long long)g_checksum);
}

int main(int argc, char **argv) {
    if (argc < 2) { fprintf(stderr, "usage: %s test|stw|inc\n", argv[0]); return 1; }
    if (strcmp(argv[1], "test") == 0) run_test();
    else if (strcmp(argv[1], "stw") == 0) run_bench(0);
    else if (strcmp(argv[1], "inc") == 0) run_bench(1);
    else { fprintf(stderr, "unknown mode %s\n", argv[1]); return 1; }
    free(g_mark_stk); free(g_drop_stk);
    return 0;
}
