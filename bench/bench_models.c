/*
 * Real C11 benchmark comparing 5 minimal, pain-free memory architectures:
 *   1. C_manual      : direct malloc/free baseline
 *   2. RC_slab       : plain RC (8B hdr: rc+cls) + 64KB slab freelist (acyclic only; leaks cycles!)
 *   3. RC_icnt_pool  : NEW ultra-simple No-Island (rc > icnt) cyclic-only slab pool
 *                      (0B class_id per obj via 64KB-aligned slab page header, NO islands,
 *                       NO merge/split, NO crossOut, NO Dijkstra barrier, ~100 LOC!)
 *   4. Simple_MS_GC  : minimal non-moving Mark-Sweep GC with shadow root stack (0 RC ops!)
 *   5. Flat_Index    : dense u32-indexed array + freelist (0 RC, 0 GC, 0 per-node malloc)
 *
 * Workloads:
 *   bintree    : acyclic binary tree churn (depth=16, repeats=8)
 *   chain      : 1,000,000-node linked list build + drop
 *   ui_tree    : 100,000 frames x 13-node cyclic panel (parent<->child) detached from live root
 *   guilds     : live world of 500 cyclic 20-node guilds (10k live) + 50,000 churned dead guilds (1M dead nodes)
 *   big_pause  : 200,000 live cyclic nodes + 1 sweep (measures worst-case synchronous pause honestly!)
 *
 * Build: gcc -std=c11 -O2 -Wall -Wextra bench_models.c -o bench_models
 * Run:   ./bench_models <model> <workload>
 */

#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stdbool.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static uint64_t g_max_pause_ns = 0;
static uint64_t g_sweeps = 0;
static uint64_t g_live_at_exit = 0;
static uint64_t g_peak_slab_bytes = 0;
static uint64_t g_cur_slab_bytes = 0;
static uint64_t g_checksum = 0;

static void record_pause(uint64_t dt) {
    if (dt > g_max_pause_ns) g_max_pause_ns = dt;
}

// ---------- 64KB-Aligned Page Slab Allocator (shared building block) ----------
#define SLAB_SIZE 65536ULL
#define SLAB_MASK (~(SLAB_SIZE - 1ULL))

static void* alloc_aligned_slab(void) {
    void* p = NULL;
    if (posix_memalign(&p, SLAB_SIZE, SLAB_SIZE) != 0 || !p) {
        fprintf(stderr, "OOM slab\n");
        exit(1);
    }
    g_cur_slab_bytes += SLAB_SIZE;
    if (g_cur_slab_bytes > g_peak_slab_bytes) g_peak_slab_bytes = g_cur_slab_bytes;
    return p;
}

static inline void free_aligned_slab(void* p) {
    (void)free_aligned_slab;
    g_cur_slab_bytes -= SLAB_SIZE;
    free(p);
}

// =====================================================================
// MODEL 1: C_manual (malloc / free)
// =====================================================================
typedef struct CTree { int64_t v; struct CTree* l; struct CTree* r; } CTree;

static CTree* c_make_tree(int d, int64_t id) {
    CTree* n = (CTree*)malloc(sizeof(CTree));
    n->v = id;
    if (d <= 0) { n->l = n->r = NULL; return n; }
    n->l = c_make_tree(d - 1, id * 2 + 1);
    n->r = c_make_tree(d - 1, id * 2 + 2);
    return n;
}
static int64_t c_sum_tree(CTree* n) {
    if (!n) return 0;
    return n->v + c_sum_tree(n->l) + c_sum_tree(n->r);
}
static void c_free_tree(CTree* n) {
    if (!n) return;
    c_free_tree(n->l);
    c_free_tree(n->r);
    free(n);
}

typedef struct CChain { int64_t v; struct CChain* next; } CChain;

static void run_c_manual(const char* wl) {
    if (strcmp(wl, "bintree") == 0) {
        int64_t acc = 0;
        for (int i = 0; i < 8; i++) {
            CTree* t = c_make_tree(16, i);
            acc += c_sum_tree(t);
            uint64_t t0 = now_ns();
            c_free_tree(t);
            record_pause(now_ns() - t0);
        }
        g_checksum = (uint64_t)acc;
    } else if (strcmp(wl, "chain") == 0) {
        const int N = 1000000;
        CChain* head = NULL;
        for (int i = 0; i < N; i++) {
            CChain* c = (CChain*)malloc(sizeof(CChain));
            c->v = i; c->next = head; head = c;
        }
        int64_t sum = 0;
        uint64_t t0 = now_ns();
        while (head) {
            sum += head->v;
            CChain* nx = head->next;
            free(head);
            head = nx;
        }
        record_pause(now_ns() - t0);
        g_checksum = (uint64_t)sum;
    } else if (strcmp(wl, "ui_tree") == 0) {
        // Cyclic panel: root + 12 kids with parent ptr, detached every frame
        typedef struct Node { int64_t id; struct Node* parent; struct Node* kids[5]; int nkids; } Node;
        Node* win = (Node*)calloc(1, sizeof(Node));
        int64_t sum = 0;
        for (int f = 0; f < 100000; f++) {
            Node* panel = (Node*)calloc(1, sizeof(Node));
            panel->id = f;
            panel->parent = win;
            win->kids[0] = panel;
            win->nkids = 1;
            Node* group[12];
            for (int k = 0; k < 12; k++) {
                Node* b = (Node*)calloc(1, sizeof(Node));
                b->id = f * 13 + k;
                b->parent = (k < 4) ? panel : group[k - 4];
                if (k < 4) panel->kids[panel->nkids++] = b;
                else { Node* p = group[k - 4]; p->kids[p->nkids++] = b; }
                group[k] = b;
                sum += b->id;
            }
            // detach panel (manual free knows ownership tree)
            win->kids[0] = NULL;
            win->nkids = 0;
            uint64_t t0 = now_ns();
            for (int k = 11; k >= 0; k--) free(group[k]);
            free(panel);
            record_pause(now_ns() - t0);
        }
        free(win);
        g_checksum = (uint64_t)sum;
    } else if (strcmp(wl, "guilds") == 0 || strcmp(wl, "big_pause") == 0) {
        const int LIVE = (strcmp(wl, "big_pause") == 0) ? 10000 : 500;
        const int CHURN = (strcmp(wl, "big_pause") == 0) ? 2000 : 50000;
        const int M = 20;
        typedef struct GNode { int64_t id; struct GNode* a; struct GNode* b; } GNode;
        GNode** world = (GNode**)calloc((size_t)LIVE, sizeof(GNode*));
        int64_t sum = 0;
        for (int i = 0; i < LIVE + CHURN; i++) {
            GNode* g[20];
            for (int k = 0; k < M; k++) {
                g[k] = (GNode*)malloc(sizeof(GNode));
                g[k]->id = i * M + k;
            }
            for (int k = 0; k < M; k++) {
                g[k]->a = g[(k + 1) % M];
                g[k]->b = g[(k + 7) % M];
                sum += g[k]->id;
            }
            int slot = i % LIVE;
            if (world[slot]) {
                GNode* cur = world[slot];
                for (int k = 0; k < M; k++) {
                    GNode* nx = cur->a;
                    free(cur);
                    cur = nx;
                }
            }
            world[slot] = g[0];
        }
        for (int s = 0; s < LIVE; s++) {
            if (world[s]) {
                GNode* cur = world[s];
                for (int k = 0; k < M; k++) {
                    GNode* nx = cur->a;
                    free(cur);
                    cur = nx;
                }
            }
        }
        free(world);
        g_checksum = (uint64_t)sum;
    }
}

// =====================================================================
// MODEL 2: Plain RC + 8B header + 64KB Slab Free-List (Acyclic only)
// =====================================================================
typedef struct { uint32_t rc; uint32_t cls; } RcHdr;

typedef struct RcFree { struct RcFree* next; } RcFree;
typedef struct {
    RcFree* free_list;
    uint8_t* bump;
    uint8_t* end;
    uint32_t slot_sz;
    uint64_t live;
} RcSlabPool;

static RcSlabPool g_rc_pools[4];

static void rc_pool_init(int idx, uint32_t payload_sz) {
    uint32_t sz = (uint32_t)((sizeof(RcHdr) + payload_sz + 7ULL) & ~7ULL);
    g_rc_pools[idx] = (RcSlabPool){ .free_list = NULL, .bump = NULL, .end = NULL, .slot_sz = sz, .live = 0 };
}

static inline RcHdr* rc_alloc(int idx) {
    RcSlabPool* p = &g_rc_pools[idx];
    p->live++;
    if (p->free_list) {
        RcFree* f = p->free_list;
        p->free_list = f->next;
        RcHdr* h = (RcHdr*)f;
        h->rc = 1; h->cls = (uint32_t)idx;
        return h;
    }
    if (p->bump + p->slot_sz > p->end) {
        uint8_t* slab = (uint8_t*)alloc_aligned_slab();
        p->bump = slab;
        p->end = slab + SLAB_SIZE;
    }
    RcHdr* h = (RcHdr*)p->bump;
    p->bump += p->slot_sz;
    h->rc = 1; h->cls = (uint32_t)idx;
    return h;
}

static inline void rc_free_slot(RcHdr* h) {
    RcSlabPool* p = &g_rc_pools[h->cls];
    p->live--;
    RcFree* f = (RcFree*)h;
    f->next = p->free_list;
    p->free_list = f;
}

// Iterative drop for RcTree (cls 0) and RcChain (cls 1)
typedef struct RcTree { RcHdr h; int64_t v; struct RcTree* l; struct RcTree* r; } RcTree;
typedef struct RcChain { RcHdr h; int64_t v; struct RcChain* next; } RcChain;

static void rc_drop_tree(RcTree* root) {
    if (!root) return;
    if (--root->h.rc > 0) return;
    // small explicit stack for iterative drop (never blows C stack!)
    RcTree* stack[64];
    int sp = 0;
    stack[sp++] = root;
    while (sp > 0) {
        RcTree* n = stack[--sp];
        RcTree* l = n->l;
        RcTree* r = n->r;
        rc_free_slot(&n->h);
        if (l && --l->h.rc == 0) stack[sp++] = l;
        if (r && --r->h.rc == 0) stack[sp++] = r;
    }
}

static void rc_drop_chain(RcChain* head) {
    while (head && --head->h.rc == 0) {
        RcChain* nx = head->next;
        rc_free_slot(&head->h);
        head = nx;
    }
}

static RcTree* rc_make_tree(int d, int64_t id) {
    RcTree* n = (RcTree*)rc_alloc(0);
    n->v = id;
    if (d <= 0) { n->l = n->r = NULL; return n; }
    n->l = rc_make_tree(d - 1, id * 2 + 1);
    n->r = rc_make_tree(d - 1, id * 2 + 2);
    return n;
}
static int64_t rc_sum_tree(const RcTree* n) {
    if (!n) return 0;
    return n->v + rc_sum_tree(n->l) + rc_sum_tree(n->r);
}

static void run_rc_slab(const char* wl) {
    rc_pool_init(0, sizeof(RcTree) - sizeof(RcHdr));
    rc_pool_init(1, sizeof(RcChain) - sizeof(RcHdr));
    if (strcmp(wl, "bintree") == 0) {
        int64_t acc = 0;
        for (int i = 0; i < 8; i++) {
            RcTree* t = rc_make_tree(16, i);
            acc += rc_sum_tree(t); // borrowed read: 0 inc/dec!
            uint64_t t0 = now_ns();
            rc_drop_tree(t);
            record_pause(now_ns() - t0);
        }
        g_checksum = (uint64_t)acc;
        g_live_at_exit = g_rc_pools[0].live;
    } else if (strcmp(wl, "chain") == 0) {
        const int N = 1000000;
        RcChain* head = NULL;
        for (int i = 0; i < N; i++) {
            RcChain* c = (RcChain*)rc_alloc(1);
            c->v = i; c->next = head; head = c;
        }
        int64_t sum = 0;
        RcChain* it = head;
        while (it) { sum += it->v; it = it->next; } // borrowed walk
        uint64_t t0 = now_ns();
        rc_drop_chain(head); // iterative, 0 stack overflow
        record_pause(now_ns() - t0);
        g_checksum = (uint64_t)sum;
        g_live_at_exit = g_rc_pools[1].live;
    } else {
        fprintf(stderr, "RC_slab cannot collect cyclic workload '%s' (leaks by theorem GFP\\LFP)\n", wl);
        exit(2);
    }
}

// =====================================================================
// MODEL 3: NEW Ultra-Simple No-Island (rc > icnt) Cyclic-Pool Sweep
//          - 8B header per cyclic obj: u32 rc; u32 icnt_and_flags;
//          - 0B class_id per obj (stored once per 64KB aligned slab page!)
//          - NO islands, NO merge, NO split BFS, NO crossOut, NO Dijkstra barrier
//          - Plain RC frees 100% of acyclic/non-cyclic immediately
//          - Cyclic sweep only touches cyclic slab pages when cyclic allocs hit threshold!
// =====================================================================
#define CYC_MARK_BIT   (1u << 31)
#define CYC_INUSE_BIT  (1u << 30)
#define CYC_ICNT_MASK  ((1u << 30) - 1u)

typedef struct {
    uint32_t rc;
    uint32_t icnt_flags; // [31]=mark, [30]=inuse, [29:0]=icnt
} CycHdr;

typedef struct CycSlab {
    struct CycSlab* next;
    uint32_t cls;
    uint32_t slot_sz;
    uint32_t capacity;
    uint32_t bumped;
    uint32_t live;
    uint32_t _pad;
} CycSlab; // placed at offset 0 of every 64KB-aligned slab!

typedef struct {
    CycSlab* slabs;
    void* free_list;
    uint32_t cls;
    uint32_t slot_sz;
    uint64_t live;
    uint64_t allocs_since_sweep;
    uint64_t next_sweep_at;
} CycPool;

static CycPool g_cyc_pools[2]; // 0 = UiNode, 1 = GNode

static inline uint32_t cyc_icnt(const CycHdr* h) { return h->icnt_flags & CYC_ICNT_MASK; }
static inline void cyc_icnt_inc(CycHdr* h) { h->icnt_flags++; }
static inline void cyc_icnt_dec(CycHdr* h) { h->icnt_flags--; }
static inline bool cyc_is_marked(const CycHdr* h) { return (h->icnt_flags & CYC_MARK_BIT) != 0; }
static inline bool cyc_is_inuse(const CycHdr* h) { return (h->icnt_flags & CYC_INUSE_BIT) != 0; }
static inline void cyc_set_mark(CycHdr* h) { h->icnt_flags |= CYC_MARK_BIT; }
static inline void cyc_clr_mark(CycHdr* h) { h->icnt_flags &= ~CYC_MARK_BIT; }

static CycSlab* cyc_slab_of(const CycHdr* h) {
    return (CycSlab*)((uintptr_t)h & SLAB_MASK);
}

static void cyc_pool_init(int cls, uint32_t obj_sz) {
    uint32_t slot_sz = (uint32_t)((obj_sz + 7ULL) & ~7ULL);
    g_cyc_pools[cls] = (CycPool){
        .slabs = NULL, .free_list = NULL, .cls = (uint32_t)cls, .slot_sz = slot_sz,
        .live = 0, .allocs_since_sweep = 0, .next_sweep_at = 4096
    };
}

typedef struct UiNode { CycHdr h; int64_t id; struct UiNode* parent; struct UiNode* kids[5]; int nkids; } UiNode;
typedef struct GNode { CycHdr h; int64_t id; struct GNode* a; struct GNode* b; } GNode;

static void cyc_free_one(CycHdr* h) {
    CycSlab* s = cyc_slab_of(h);
    CycPool* p = &g_cyc_pools[s->cls];
    h->icnt_flags = 0; // clears INUSE, MARK, icnt
    s->live--;
    p->live--;
    *(void**)((uint8_t*)h + 8) = p->free_list;
    p->free_list = h;
}

static inline void cyc_unlink(CycHdr* target) {
    if (!target) return;
    cyc_icnt_dec(target);
    if (--target->rc == 0) {
        // Immediate plain-RC free path! (No recursion needed; here simple iterative/direct)
        cyc_free_one(target);
    }
}

static inline void cyc_link(CycHdr** slot, CycHdr* newv) {
    CycHdr* old = *slot;
    if (newv) {
        newv->rc++;
        cyc_icnt_inc(newv);
    }
    *slot = newv;
    if (old) cyc_unlink(old);
}

static inline void cyc_ext_drop(CycHdr* obj) {
    if (!obj) return;
    if (--obj->rc == 0) {
        cyc_free_one(obj);
    }
}

static void cyc_mark_children(CycHdr* h, CycHdr*** stack, size_t* sp, size_t* cap) {
    CycSlab* s = cyc_slab_of(h);
    CycHdr* ch[5];
    int n = 0;
    if (s->cls == 0) {
        UiNode* u = (UiNode*)h;
        if (u->parent) ch[n++] = &u->parent->h;
        for (int i = 0; i < u->nkids; i++) if (u->kids[i]) ch[n++] = &u->kids[i]->h;
    } else {
        GNode* g = (GNode*)h;
        if (g->a) ch[n++] = &g->a->h;
        if (g->b) ch[n++] = &g->b->h;
    }
    for (int i = 0; i < n; i++) {
        CycHdr* c = ch[i];
        if (!cyc_is_marked(c)) {
            cyc_set_mark(c);
            if (*sp == *cap) {
                *cap = (*cap == 0) ? 1024 : *cap * 2;
                *stack = (CycHdr**)realloc(*stack, *cap * sizeof(CycHdr*));
            }
            (*stack)[(*sp)++] = c;
        }
    }
}

// ~50 lines! Whole cyclic-pool mark-sweep using rc > icnt as EXACT roots (NO stack scan, NO islands!)
static void cyc_sweep(int cls) {
    uint64_t t0 = now_ns();
    g_sweeps++;
    CycPool* p = &g_cyc_pools[cls];
    size_t sp = 0, cap = 1024;
    CycHdr** stack = (CycHdr**)malloc(cap * sizeof(CycHdr*));

    // Phase 1: seed anchors where rc > icnt (external ref exists outside cyclic pool!)
    for (CycSlab* s = p->slabs; s; s = s->next) {
        uint8_t* base = (uint8_t*)s + ((sizeof(CycSlab) + 7ULL) & ~7ULL);
        for (uint32_t i = 0; i < s->bumped; i++) {
            CycHdr* h = (CycHdr*)(base + i * s->slot_sz);
            if (cyc_is_inuse(h) && h->rc > cyc_icnt(h) && !cyc_is_marked(h)) {
                cyc_set_mark(h);
                if (sp == cap) { cap *= 2; stack = (CycHdr**)realloc(stack, cap * sizeof(CycHdr*)); }
                stack[sp++] = h;
            }
        }
    }
    // Phase 2: mark reachable cyclic subgraph
    while (sp > 0) {
        CycHdr* h = stack[--sp];
        cyc_mark_children(h, &stack, &sp, &cap);
    }
    free(stack);

    // Phase 3: sweep unmarked (100% mathematically guaranteed unreachable cyclic garbage!)
    for (CycSlab* s = p->slabs; s; s = s->next) {
        uint8_t* base = (uint8_t*)s + ((sizeof(CycSlab) + 7ULL) & ~7ULL);
        for (uint32_t i = 0; i < s->bumped; i++) {
            CycHdr* h = (CycHdr*)(base + i * s->slot_sz);
            if (!cyc_is_inuse(h)) continue;
            if (cyc_is_marked(h)) {
                cyc_clr_mark(h);
            } else {
                // Dead cyclic node! Clear its outgoing cyclic edges (don't recurse) and free slot.
                if (s->cls == 0) {
                    UiNode* u = (UiNode*)h;
                    u->parent = NULL; u->nkids = 0;
                } else {
                    GNode* g = (GNode*)h;
                    g->a = NULL; g->b = NULL;
                }
                cyc_free_one(h);
            }
        }
    }
    p->allocs_since_sweep = 0;
    // Grow threshold proportionally to live set (amortized O(1) per alloc!)
    uint64_t thresh = (p->live / 4) + 4096;
    p->next_sweep_at = thresh;
    record_pause(now_ns() - t0);
}

static CycHdr* cyc_alloc(int cls) {
    CycPool* p = &g_cyc_pools[cls];
    if (p->allocs_since_sweep >= p->next_sweep_at) {
        cyc_sweep(cls);
    }
    p->allocs_since_sweep++;
    p->live++;
    if (p->free_list) {
        CycHdr* h = (CycHdr*)p->free_list;
        p->free_list = *(void**)((uint8_t*)h + 8);
        CycSlab* s = cyc_slab_of(h);
        s->live++;
        h->rc = 1;
        h->icnt_flags = CYC_INUSE_BIT;
        return h;
    }
    if (!p->slabs || p->slabs->bumped >= p->slabs->capacity) {
        CycSlab* s = (CycSlab*)alloc_aligned_slab();
        uint32_t hdr_sz = (uint32_t)((sizeof(CycSlab) + 7ULL) & ~7ULL);
        s->next = p->slabs;
        s->cls = (uint32_t)cls;
        s->slot_sz = p->slot_sz;
        s->capacity = (uint32_t)((SLAB_SIZE - hdr_sz) / p->slot_sz);
        s->bumped = 0;
        s->live = 0;
        p->slabs = s;
    }
    CycSlab* s = p->slabs;
    uint8_t* base = (uint8_t*)s + ((sizeof(CycSlab) + 7ULL) & ~7ULL);
    CycHdr* h = (CycHdr*)(base + s->bumped * s->slot_sz);
    s->bumped++;
    s->live++;
    h->rc = 1;
    h->icnt_flags = CYC_INUSE_BIT;
    return h;
}

static void run_rc_icnt_pool(const char* wl) {
    if (strcmp(wl, "bintree") == 0 || strcmp(wl, "chain") == 0) {
        // Acyclic types never touch cyclic pool -> EXACT same fast path as RC_slab!
        run_rc_slab(wl);
        return;
    }
    cyc_pool_init(0, sizeof(UiNode));
    cyc_pool_init(1, sizeof(GNode));
    if (strcmp(wl, "ui_tree") == 0) {
        UiNode* win = (UiNode*)cyc_alloc(0);
        win->id = -1; win->parent = NULL; win->nkids = 0; memset(win->kids, 0, sizeof(win->kids));
        int64_t sum = 0;
        for (int f = 0; f < 100000; f++) {
            UiNode* panel = (UiNode*)cyc_alloc(0);
            panel->id = f; panel->parent = NULL; panel->nkids = 0; memset(panel->kids, 0, sizeof(panel->kids));
            cyc_link((CycHdr**)&panel->parent, &win->h);
            cyc_link((CycHdr**)&win->kids[0], &panel->h);
            win->nkids = 1;
            UiNode* group[12];
            for (int k = 0; k < 12; k++) {
                UiNode* b = (UiNode*)cyc_alloc(0);
                b->id = f * 13 + k; b->parent = NULL; b->nkids = 0; memset(b->kids, 0, sizeof(b->kids));
                UiNode* par = (k < 4) ? panel : group[k - 4];
                cyc_link((CycHdr**)&b->parent, &par->h);
                cyc_link((CycHdr**)&par->kids[par->nkids++], &b->h);
                group[k] = b;
                sum += b->id;
            }
            // natural detach! NO manual free, NO weak!
            for (int k = 0; k < 12; k++) cyc_ext_drop(&group[k]->h);
            cyc_link((CycHdr**)&win->kids[0], NULL);
            win->nkids = 0;
            cyc_ext_drop(&panel->h);
        }
        cyc_ext_drop(&win->h);
        cyc_sweep(0);
        g_checksum = (uint64_t)sum;
        g_live_at_exit = g_cyc_pools[0].live;
    } else if (strcmp(wl, "guilds") == 0 || strcmp(wl, "big_pause") == 0) {
        const int LIVE = (strcmp(wl, "big_pause") == 0) ? 10000 : 500;
        const int CHURN = (strcmp(wl, "big_pause") == 0) ? 2000 : 50000;
        const int M = 20;
        GNode** world = (GNode**)calloc((size_t)LIVE, sizeof(GNode*));
        int64_t sum = 0;
        for (int i = 0; i < LIVE + CHURN; i++) {
            GNode* g[20];
            for (int k = 0; k < M; k++) {
                g[k] = (GNode*)cyc_alloc(1);
                g[k]->id = i * M + k; g[k]->a = NULL; g[k]->b = NULL;
            }
            for (int k = 0; k < M; k++) {
                cyc_link((CycHdr**)&g[k]->a, &g[(k + 1) % M]->h);
                cyc_link((CycHdr**)&g[k]->b, &g[(k + 7) % M]->h);
                sum += g[k]->id;
            }
            int slot = i % LIVE;
            GNode* old = world[slot];
            world[slot] = g[0]; // keeps +1 external ref on g[0]
            for (int k = 1; k < M; k++) cyc_ext_drop(&g[k]->h);
            if (old) cyc_ext_drop(&old->h); // NO cycle break! Just drop ref!
        }
        if (strcmp(wl, "big_pause") == 0) {
            // Force one sweep with ALL 200,000 live cyclic nodes!
            cyc_sweep(1);
        }
        for (int s = 0; s < LIVE; s++) {
            if (world[s]) cyc_ext_drop(&world[s]->h);
        }
        free(world);
        cyc_sweep(1);
        g_checksum = (uint64_t)sum;
        g_live_at_exit = g_cyc_pools[1].live;
    }
}

// =====================================================================
// MODEL 4: Ultra-Simple Non-Moving Mark-Sweep GC (0 RC ops, shadow roots!)
// =====================================================================
typedef struct MsHdr { uint8_t mark; uint8_t inuse; uint16_t cls; uint32_t _pad; } MsHdr;
typedef struct MsSlab {
    struct MsSlab* next;
    uint32_t slot_sz;
    uint32_t capacity;
    uint32_t bumped;
    uint32_t cls;
} MsSlab;
typedef struct {
    MsSlab* slabs;
    void* free_list;
    uint32_t slot_sz;
    uint32_t cls;
    uint64_t live;
    uint64_t allocs_since_gc;
    uint64_t next_gc_at;
} MsPool;

typedef struct MsTree { MsHdr h; int64_t v; struct MsTree* l; struct MsTree* r; } MsTree;
typedef struct MsChain { MsHdr h; int64_t v; struct MsChain* next; } MsChain;
typedef struct MsUi { MsHdr h; int64_t id; struct MsUi* parent; struct MsUi* kids[5]; int nkids; } MsUi;
typedef struct MsG { MsHdr h; int64_t id; struct MsG* a; struct MsG* b; } MsG;

static MsPool g_ms_pools[4];
static MsHdr** g_ms_roots[4096];
static int g_ms_rsp = 0;
#define MS_PUSH(ptr) (g_ms_roots[g_ms_rsp++] = (MsHdr**)&(ptr))
#define MS_POP()     (g_ms_rsp--)

static void ms_pool_init(int cls, uint32_t obj_sz) {
    uint32_t sz = (uint32_t)((obj_sz + 7ULL) & ~7ULL);
    g_ms_pools[cls] = (MsPool){ .slabs = NULL, .free_list = NULL, .slot_sz = sz, .cls = (uint32_t)cls, .live = 0, .allocs_since_gc = 0, .next_gc_at = 8192 };
}

static uint64_t g_ms_total_allocs = 0;
static uint64_t g_ms_next_gc = 16384;
static MsHdr*** g_ms_world_root = NULL;
static int g_ms_world_len = 0;

static void ms_gc(int active_cls) {
    uint64_t t0 = now_ns();
    g_sweeps++;
    size_t sp = 0, cap = 4096;
    MsHdr** stack = (MsHdr**)malloc(cap * sizeof(MsHdr*));
    for (int i = 0; i < g_ms_rsp; i++) {
        MsHdr* h = *g_ms_roots[i];
        if (h && !h->mark) {
            h->mark = 1;
            if (sp == cap) { cap *= 2; stack = (MsHdr**)realloc(stack, cap * sizeof(MsHdr*)); }
            stack[sp++] = h;
        }
    }
    if (g_ms_world_root) {
        for (int i = 0; i < g_ms_world_len; i++) {
            MsHdr* h = (MsHdr*)(g_ms_world_root[i]);
            if (h && !h->mark) {
                if (!h->inuse) { fprintf(stderr, "FATAL: freed object in world root!\n"); abort(); }
                h->mark = 1;
                if (sp == cap) { cap *= 2; stack = (MsHdr**)realloc(stack, cap * sizeof(MsHdr*)); }
                stack[sp++] = h;
            }
        }
    }
    while (sp > 0) {
        MsHdr* h = stack[--sp];
        MsHdr* ch[5];
        int n = 0;
        if (h->cls == 0) { MsTree* t = (MsTree*)h; if (t->l) ch[n++] = &t->l->h; if (t->r) ch[n++] = &t->r->h; }
        else if (h->cls == 1) { MsChain* c = (MsChain*)h; if (c->next) ch[n++] = &c->next->h; }
        else if (h->cls == 2) { MsUi* u = (MsUi*)h; if (u->parent) ch[n++] = &u->parent->h; for (int k = 0; k < u->nkids; k++) if (u->kids[k]) ch[n++] = &u->kids[k]->h; }
        else { MsG* g = (MsG*)h; if (g->a) ch[n++] = &g->a->h; if (g->b) ch[n++] = &g->b->h; }
        for (int i = 0; i < n; i++) {
            if (!ch[i]->mark) {
                ch[i]->mark = 1;
                if (sp == cap) { cap *= 2; stack = (MsHdr**)realloc(stack, cap * sizeof(MsHdr*)); }
                stack[sp++] = ch[i];
            }
        }
    }
    free(stack);
    MsPool* p = &g_ms_pools[active_cls];
    uint64_t live = 0;
    for (MsSlab* s = p->slabs; s; s = s->next) {
        uint8_t* base = (uint8_t*)s + ((sizeof(MsSlab) + 7ULL) & ~7ULL);
        for (uint32_t i = 0; i < s->bumped; i++) {
            MsHdr* h = (MsHdr*)(base + i * s->slot_sz);
            if (!h->inuse) continue;
            if (h->mark) { h->mark = 0; live++; }
            else {
                h->inuse = 0;
                *(void**)((uint8_t*)h + 8) = p->free_list;
                p->free_list = h;
            }
        }
    }
    p->live = live;
    g_ms_total_allocs = 0;
    g_ms_next_gc = (live / 2) + 16384; // 1.5x heap growth factor
    record_pause(now_ns() - t0);
}

static MsHdr* ms_alloc(int cls) {
    if (g_ms_total_allocs >= g_ms_next_gc) ms_gc(cls);
    g_ms_total_allocs++;
    MsPool* p = &g_ms_pools[cls];
    p->live++;
    if (p->free_list) {
        MsHdr* h = (MsHdr*)p->free_list;
        p->free_list = *(void**)((uint8_t*)h + 8);
        h->mark = 0; h->inuse = 1; h->cls = (uint16_t)cls;
        return h;
    }
    if (!p->slabs || p->slabs->bumped >= p->slabs->capacity) {
        MsSlab* s = (MsSlab*)alloc_aligned_slab();
        uint32_t hdr_sz = (uint32_t)((sizeof(MsSlab) + 7ULL) & ~7ULL);
        s->next = p->slabs; s->slot_sz = p->slot_sz;
        s->capacity = (uint32_t)((SLAB_SIZE - hdr_sz) / p->slot_sz);
        s->bumped = 0; s->cls = (uint32_t)cls;
        p->slabs = s;
    }
    MsSlab* s = p->slabs;
    uint8_t* base = (uint8_t*)s + ((sizeof(MsSlab) + 7ULL) & ~7ULL);
    MsHdr* h = (MsHdr*)(base + s->bumped * s->slot_sz);
    s->bumped++;
    h->mark = 0; h->inuse = 1; h->cls = (uint16_t)cls;
    return h;
}

static MsTree* ms_make_tree(int d, int64_t id) {
    MsTree* l = NULL; MsTree* r = NULL;
    if (d > 0) {
        l = ms_make_tree(d - 1, id * 2 + 1);
        MS_PUSH(l);
        r = ms_make_tree(d - 1, id * 2 + 2);
        MS_PUSH(r);
    }
    MsTree* n = (MsTree*)ms_alloc(0);
    n->v = id; n->l = l; n->r = r;
    if (d > 0) { MS_POP(); MS_POP(); }
    return n;
}
static int64_t ms_sum_tree(const MsTree* n) {
    if (!n) return 0;
    return n->v + ms_sum_tree(n->l) + ms_sum_tree(n->r);
}

static void run_ms_gc(const char* wl) {
    ms_pool_init(0, sizeof(MsTree));
    ms_pool_init(1, sizeof(MsChain));
    ms_pool_init(2, sizeof(MsUi));
    ms_pool_init(3, sizeof(MsG));
    if (strcmp(wl, "bintree") == 0) {
        int64_t acc = 0;
        for (int i = 0; i < 8; i++) {
            MsTree* t = ms_make_tree(16, i);
            acc += ms_sum_tree(t);
            t = NULL;
        }
        ms_gc(0);
        g_checksum = (uint64_t)acc;
        g_live_at_exit = g_ms_pools[0].live;
    } else if (strcmp(wl, "chain") == 0) {
        const int N = 1000000;
        MsChain* head = NULL;
        MS_PUSH(head);
        for (int i = 0; i < N; i++) {
            MsChain* c = (MsChain*)ms_alloc(1);
            c->v = i; c->next = head; head = c;
        }
        int64_t sum = 0;
        for (MsChain* it = head; it; it = it->next) sum += it->v;
        MS_POP();
        ms_gc(1);
        g_checksum = (uint64_t)sum;
        g_live_at_exit = g_ms_pools[1].live;
    } else if (strcmp(wl, "ui_tree") == 0) {
        MsUi* win = (MsUi*)ms_alloc(2);
        win->id = -1; win->parent = NULL; win->nkids = 0;
        MS_PUSH(win);
        int64_t sum = 0;
        for (int f = 0; f < 100000; f++) {
            MsUi* panel = (MsUi*)ms_alloc(2);
            panel->id = f; panel->parent = win; panel->nkids = 0;
            win->kids[0] = panel; win->nkids = 1;
            MsUi* group[12];
            for (int k = 0; k < 12; k++) {
                MsUi* b = (MsUi*)ms_alloc(2);
                b->id = f * 13 + k; b->nkids = 0;
                MsUi* par = (k < 4) ? panel : group[k - 4];
                b->parent = par; par->kids[par->nkids++] = b;
                group[k] = b; sum += b->id;
            }
            win->kids[0] = NULL; win->nkids = 0;
        }
        MS_POP();
        ms_gc(2);
        g_checksum = (uint64_t)sum;
        g_live_at_exit = g_ms_pools[2].live;
    } else if (strcmp(wl, "guilds") == 0 || strcmp(wl, "big_pause") == 0) {
        const int LIVE = (strcmp(wl, "big_pause") == 0) ? 10000 : 500;
        const int CHURN = (strcmp(wl, "big_pause") == 0) ? 2000 : 50000;
        const int M = 20;
        MsG** world = (MsG**)calloc((size_t)LIVE, sizeof(MsG*));
        g_ms_world_root = (MsHdr***)world;
        g_ms_world_len = LIVE;
        int64_t sum = 0;
        for (int i = 0; i < LIVE + CHURN; i++) {
            MsG* g[20];
            int pushed = 0;
            for (int k = 0; k < M; k++) {
                g[k] = (MsG*)ms_alloc(3);
                g[k]->id = i * M + k; g[k]->a = NULL; g[k]->b = NULL;
                MS_PUSH(g[k]); pushed++;
            }
            for (int k = 0; k < M; k++) {
                g[k]->a = g[(k + 1) % M];
                g[k]->b = g[(k + 7) % M];
                sum += g[k]->id;
            }
            world[i % LIVE] = g[0];
            while (pushed--) MS_POP();
        }
        if (strcmp(wl, "big_pause") == 0) ms_gc(3);
        g_ms_world_root = NULL; g_ms_world_len = 0;
        free(world);
        ms_gc(3);
        g_checksum = (uint64_t)sum;
        g_live_at_exit = g_ms_pools[3].live;
    }
}

// =====================================================================
// MODEL 5: Flat u32-Indexed Arena / Slot Pool (0 RC, 0 GC, 0 per-node malloc)
// =====================================================================
static void run_flat_index(const char* wl) {
    if (strcmp(wl, "bintree") == 0) {
        typedef struct { int64_t v; uint32_t l, r; } FTree;
        const uint32_t MAXN = 131072; // depth 16 = 2^17 - 1 = 131071
        FTree* pool = (FTree*)malloc(MAXN * sizeof(FTree));
        int64_t acc = 0;
        for (int i = 0; i < 8; i++) {
            uint32_t top = 1; // 0 = null
            // recursive inline via C stack using lambda? helper below not allowed in C11, do iterative build!
            struct Frame { uint32_t parent; int side; int d; int64_t id; };
            struct Frame stk[64];
            int sp = 0;
            uint32_t root = top++;
            pool[root] = (FTree){ .v = i, .l = 0, .r = 0 };
            stk[sp++] = (struct Frame){ root, 0, 16, i };
            while (sp > 0) {
                struct Frame fr = stk[--sp];
                if (fr.d <= 0) continue;
                uint32_t li = top++;
                uint32_t ri = top++;
                pool[li] = (FTree){ .v = fr.id * 2 + 1, .l = 0, .r = 0 };
                pool[ri] = (FTree){ .v = fr.id * 2 + 2, .l = 0, .r = 0 };
                pool[fr.parent].l = li;
                pool[fr.parent].r = ri;
                stk[sp++] = (struct Frame){ li, 0, fr.d - 1, fr.id * 2 + 1 };
                stk[sp++] = (struct Frame){ ri, 0, fr.d - 1, fr.id * 2 + 2 };
            }
            for (uint32_t k = 1; k < top; k++) acc += pool[k].v;
            // O(1) bulk rewind!
            uint64_t t0 = now_ns();
            top = 1;
            record_pause(now_ns() - t0);
        }
        free(pool);
        g_checksum = (uint64_t)acc;
    } else if (strcmp(wl, "chain") == 0) {
        const uint32_t N = 1000000;
        typedef struct { int64_t v; uint32_t next; } FChain;
        FChain* pool = (FChain*)malloc((N + 1) * sizeof(FChain));
        uint32_t head = 0, top = 1;
        for (uint32_t i = 0; i < N; i++) {
            uint32_t idx = top++;
            pool[idx] = (FChain){ .v = i, .next = head };
            head = idx;
        }
        int64_t sum = 0;
        for (uint32_t it = head; it != 0; it = pool[it].next) sum += pool[it].v;
        uint64_t t0 = now_ns();
        free(pool);
        record_pause(now_ns() - t0);
        g_checksum = (uint64_t)sum;
    } else if (strcmp(wl, "ui_tree") == 0) {
        // SoA/Indexed UI tree: detached panel just rewinds frame mark!
        typedef struct { int64_t id; uint32_t parent; uint32_t kids[5]; int nkids; } FUi;
        FUi* pool = (FUi*)malloc(1024 * sizeof(FUi));
        uint32_t top = 1;
        uint32_t win = top++;
        pool[win] = (FUi){ .id = -1, .parent = 0, .nkids = 0 };
        int64_t sum = 0;
        for (int f = 0; f < 100000; f++) {
            uint32_t saved = top;
            uint32_t panel = top++;
            pool[panel] = (FUi){ .id = f, .parent = win, .nkids = 0 };
            pool[win].kids[0] = panel; pool[win].nkids = 1;
            uint32_t group[12];
            for (int k = 0; k < 12; k++) {
                uint32_t b = top++;
                uint32_t par = (k < 4) ? panel : group[k - 4];
                pool[b] = (FUi){ .id = f * 13 + k, .parent = par, .nkids = 0 };
                pool[par].kids[pool[par].nkids++] = b;
                group[k] = b; sum += pool[b].id;
            }
            pool[win].kids[0] = 0; pool[win].nkids = 0;
            top = saved;
        }
        free(pool);
        g_checksum = (uint64_t)sum;
    } else if (strcmp(wl, "guilds") == 0 || strcmp(wl, "big_pause") == 0) {
        const int LIVE = (strcmp(wl, "big_pause") == 0) ? 10000 : 500;
        const int CHURN = (strcmp(wl, "big_pause") == 0) ? 2000 : 50000;
        const int M = 20;
        // One contiguous slot per guild (Quotient-DAG supernode!)
        typedef struct { int64_t id; uint32_t a, b; } FG;
        FG* pool = (FG*)malloc((size_t)(LIVE * M) * sizeof(FG));
        int64_t sum = 0;
        for (int i = 0; i < LIVE + CHURN; i++) {
            int slot = i % LIVE;
            FG* g = pool + (size_t)(slot * M);
            for (int k = 0; k < M; k++) {
                g[k].id = i * M + k;
                g[k].a = (uint32_t)((k + 1) % M);
                g[k].b = (uint32_t)((k + 7) % M);
                sum += g[k].id;
            }
        }
        free(pool);
        g_checksum = (uint64_t)sum;
    }
}

int main(int argc, char** argv) {
    if (argc < 3) {
        fprintf(stderr, "Usage: %s <c_manual|rc_slab|rc_icnt|ms_gc|flat_index> <bintree|chain|ui_tree|guilds|big_pause>\n", argv[0]);
        return 1;
    }
    const char* model = argv[1];
    const char* wl = argv[2];
    uint64_t t0 = now_ns();
    if (strcmp(model, "c_manual") == 0) run_c_manual(wl);
    else if (strcmp(model, "rc_slab") == 0) run_rc_slab(wl);
    else if (strcmp(model, "rc_icnt") == 0) run_rc_icnt_pool(wl);
    else if (strcmp(model, "ms_gc") == 0) run_ms_gc(wl);
    else if (strcmp(model, "flat_index") == 0) run_flat_index(wl);
    else { fprintf(stderr, "Unknown model: %s\n", model); return 1; }
    uint64_t total_ns = now_ns() - t0;
    printf("model=%-10s wl=%-9s time_ms=%7.2f max_pause_ms=%7.3f sweeps=%3llu live_exit=%llu slab_mb=%.2f checksum=%llu\n",
           model, wl, (double)total_ns / 1e6, (double)g_max_pause_ns / 1e6,
           (unsigned long long)g_sweeps, (unsigned long long)g_live_at_exit,
           (double)g_peak_slab_bytes / (1024.0 * 1024.0), (unsigned long long)g_checksum);
    return 0;
}
