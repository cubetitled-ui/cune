/*
 * slab_alloc.c -- prototype of the multithreaded allocator for the language:
 *   - 64KB aligned pages, one size class per page, page header found by ptr & ~0xFFFF
 *   - owner task allocates from its own page with NO locks (bump + local free list)
 *   - cross-task free (shared immutable values) goes to the page's locked remote list
 *   - empty pages return to a global pool and are reused by other tasks
 *   - at thread exit all owned pages go back to the pool (test: pool == total)
 *
 * gcc -std=c11 -O2 -pthread -Wall -Wextra slab_alloc.c -o slab && ./slab
 * gcc -std=c11 -O1 -g -fsanitize=thread -pthread slab_alloc.c -o slab_tsan && ./slab_tsan
 */
#define _GNU_SOURCE
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define PAGE_SZ 65536u
#define PAGE_MASK (~(uintptr_t)(PAGE_SZ - 1))
#define NCLS 16
#define NIL 0xFFFFFFFFu
#ifndef NTASK
#define NTASK 8
#endif
#ifndef OPS
#define OPS 60000
#endif

static const uint32_t g_sizes[NCLS] = {16, 32, 48, 64, 96, 128, 192, 256,
                                      384, 512, 768, 1024, 1536, 2048, 3072, 4096};

typedef struct Page {
    struct Page* next;
    _Atomic uint32_t lock;     /* protects remote list */
    _Atomic uint32_t remote;   /* head index of remotely freed slots */
    _Atomic uint32_t live;
    _Atomic uint32_t owner;            /* task id (stable while in use) */
    uint32_t cls;
    uint32_t slot_sz;
    uint32_t capacity;
    uint32_t bump;
    uint32_t local_free;      /* owner-only */
    uint32_t data_off;
    uint32_t magic;
} Page;

#define PAGE_MAGIC 0x51ab51abu

typedef struct Heap {
    int id;
    Page* cur[NCLS];
    Page* pages;             /* all pages owned by this task */
    uint64_t n_alloc, n_free_local, n_free_remote, n_pages;
} Heap;

static _Atomic uint32_t g_pool_lock[NCLS];
static Page* g_pool[NCLS];
static _Atomic uint64_t g_pages_total = 0;
static _Atomic uint64_t g_pages_pooled = 0;
static _Atomic int g_next_id = 0;
static __thread Heap* t_heap;

static inline void spin_lock(_Atomic uint32_t* l) {
    while (atomic_exchange_explicit(l, 1, memory_order_acquire)) {
        while (atomic_load_explicit(l, memory_order_relaxed)) { /* spin */ }
    }
}
static inline void spin_unlock(_Atomic uint32_t* l) {
    atomic_store_explicit(l, 0, memory_order_release);
}

static inline Page* page_of(const void* p) { return (Page*)((uintptr_t)p & PAGE_MASK); }
static inline void* slot_at(Page* p, uint32_t idx) { return (char*)p + p->data_off + (size_t)idx * p->slot_sz; }
static inline uint32_t slot_idx(Page* p, const void* ptr) {
    return (uint32_t)(((const char*)ptr - (char*)p - p->data_off) / p->slot_sz);
}
static inline uint32_t* slot_next(void* s) { return (uint32_t*)s; }

static int size_class(size_t n) {
    for (int i = 0; i < NCLS; i++) if (n <= g_sizes[i]) return i;
    fprintf(stderr, "slab_alloc: object too big (%zu)\n", n);
    abort();
}

static Page* page_new(int cls, int owner) {
    void* mem = NULL;
    if (posix_memalign(&mem, PAGE_SZ, PAGE_SZ) != 0) { perror("posix_memalign"); abort(); }
    Page* p = (Page*)mem;
    memset(p, 0, sizeof(Page));
    atomic_store_explicit(&p->owner, (uint32_t)owner, memory_order_relaxed);
    p->cls = (uint32_t)cls;
    p->slot_sz = g_sizes[cls];
    p->data_off = (uint32_t)((sizeof(Page) + 15u) & ~15u);
    p->capacity = (PAGE_SZ - p->data_off) / p->slot_sz;
    p->bump = 0;
    p->local_free = NIL;
    atomic_init(&p->remote, NIL);
    atomic_init(&p->live, 0);
    atomic_init(&p->lock, 0);
    p->magic = PAGE_MAGIC;
    atomic_fetch_add(&g_pages_total, 1);
    return p;
}

static Page* page_from_pool(int cls) {
    spin_lock(&g_pool_lock[cls]);
    Page* p = g_pool[cls];
    if (p) {
        g_pool[cls] = p->next;
        p->next = NULL;
        atomic_store_explicit(&p->owner, (uint32_t)t_heap->id, memory_order_relaxed);
        p->bump = 0;
        p->local_free = NIL;
        atomic_store(&p->remote, NIL);
        atomic_store(&p->live, 0);
        atomic_fetch_sub(&g_pages_pooled, 1);
    }
    spin_unlock(&g_pool_lock[cls]);
    return p ? p : page_new(cls, t_heap->id);
}

static void page_to_pool(Page* p) {
    atomic_store_explicit(&p->owner, 0xFFFFFFFFu, memory_order_relaxed);
    spin_lock(&g_pool_lock[p->cls]);
    p->next = g_pool[p->cls];
    g_pool[p->cls] = p;
    atomic_fetch_add(&g_pages_pooled, 1);
    spin_unlock(&g_pool_lock[p->cls]);
}

static Page* page_acquire(int cls) {
    Page* p = page_from_pool(cls);
    p->next = t_heap->pages;
    t_heap->pages = p;
    t_heap->n_pages++;
    return p;
}

/* move remotely freed slots into the owner's local free list */
static void drain_remote(Page* p) {
    spin_lock(&p->lock);
    uint32_t idx = atomic_load(&p->remote);
    atomic_store(&p->remote, NIL);
    spin_unlock(&p->lock);
    while (idx != NIL) {
        uint32_t next = *slot_next(slot_at(p, idx));
        *slot_next(slot_at(p, idx)) = p->local_free;
        p->local_free = idx;
        idx = next;
    }
}

static void heap_unlink(Heap* h, Page* p) {
    Page** pp = &h->pages;
    while (*pp && *pp != p) pp = &(*pp)->next;
    if (*pp) *pp = p->next;
}

static void* a_alloc(size_t size) {
    int cls = size_class(size);
    Page* p = t_heap->cur[cls];
    if (!p) { p = page_acquire(cls); t_heap->cur[cls] = p; }
    uint32_t idx;
    if (p->local_free != NIL) {
        idx = p->local_free;
        p->local_free = *slot_next(slot_at(p, idx));
    } else if (p->bump < p->capacity) {
        idx = p->bump++;
    } else {
        drain_remote(p);
        if (atomic_load_explicit(&p->live, memory_order_acquire) == 0) {
            /* every object on this page is gone: recycle the whole page */
            heap_unlink(t_heap, p);
            page_to_pool(p);
            p = page_acquire(cls);
            t_heap->cur[cls] = p;
            idx = p->bump++;
        } else if (p->local_free != NIL) {
            idx = p->local_free;
            p->local_free = *slot_next(slot_at(p, idx));
        } else {
            p = page_acquire(cls);
            t_heap->cur[cls] = p;
            idx = p->bump++;
        }
    }
    atomic_fetch_add_explicit(&p->live, 1, memory_order_relaxed);
    t_heap->n_alloc++;
    return slot_at(p, idx);
}

static void a_free(void* ptr) {
    if (!ptr) return;
    Page* p = page_of(ptr);
    if (p->magic != PAGE_MAGIC) { fprintf(stderr, "a_free: bad pointer %p\n", ptr); abort(); }
    uint32_t idx = slot_idx(p, ptr);
    if (atomic_load_explicit(&p->owner, memory_order_relaxed) == (uint32_t)t_heap->id) {
        *slot_next(ptr) = p->local_free;
        p->local_free = idx;
        t_heap->n_free_local++;
    } else {
        spin_lock(&p->lock);
        uint32_t head = atomic_load(&p->remote);
        *slot_next(ptr) = head;
        atomic_store(&p->remote, idx);
        spin_unlock(&p->lock);
        t_heap->n_free_remote++;
    }
    if (atomic_fetch_sub_explicit(&p->live, 1, memory_order_acq_rel) == 1) {
        /* page is empty; the owner reclaims it on its next drain / at exit */
    }
}

static void heap_init(Heap* h) {
    memset(h, 0, sizeof(*h));
    h->id = atomic_fetch_add(&g_next_id, 1);
    for (int i = 0; i < NCLS; i++) h->cur[i] = NULL;
    t_heap = h;
}

static void heap_exit(Heap* h) {
    Page* p = h->pages;
    while (p) {
        Page* next = p->next;   /* page_to_pool overwrites p->next! */
        drain_remote(p);
        if (atomic_load(&p->live) != 0) {
            fprintf(stderr, "heap_exit: page still has %u live objects\n", atomic_load(&p->live));
            abort();
        }
        page_to_pool(p);
        p = next;
    }
    h->pages = NULL;
}

/* ---------------- cross-thread free queue ---------------- */
typedef struct QItem { void* ptr; struct QItem* next; } QItem;
typedef struct Queue {
    pthread_mutex_t m;
    QItem *head, *tail;
} Queue;
static Queue g_queues[NTASK];

static void q_init(Queue* q) { pthread_mutex_init(&q->m, NULL); q->head = q->tail = NULL; }
static void q_push(Queue* q, void* p) {
    QItem* it = (QItem*)malloc(sizeof(QItem));
    it->ptr = p; it->next = NULL;
    pthread_mutex_lock(&q->m);
    if (q->tail) q->tail->next = it; else q->head = it;
    q->tail = it;
    pthread_mutex_unlock(&q->m);
}
static void* q_pop(Queue* q) {
    pthread_mutex_lock(&q->m);
    QItem* it = q->head;
    void* p = NULL;
    if (it) {
        q->head = it->next;
        if (!q->head) q->tail = NULL;
        p = it->ptr;
        free(it);
    }
    pthread_mutex_unlock(&q->m);
    return p;
}

typedef struct Worker { pthread_t th; Heap heap; uint64_t rnd; } Worker;
static Worker g_w[NTASK];
static pthread_barrier_t g_barrier;

static void* worker(void* arg) {
    Worker* w = (Worker*)arg;
    heap_init(&w->heap);
    int in_q = w->heap.id;
    int out_q = (w->heap.id + 1) % NTASK;
    for (int i = 0; i < OPS; i++) {
        w->rnd = w->rnd * 6364136223846793005ull + 1442695040888963407ull;
        size_t sz = g_sizes[(w->rnd >> 33) % NCLS];
        unsigned char* p = (unsigned char*)a_alloc(sz);
        size_t touch = sz < 32 ? sz : 32;
        memset(p, (int)(w->rnd & 0xFF), touch); /* touch within the slot */
        if ((w->rnd >> 20) % 3 == 0) {
            a_free(p); /* local free */
        } else {
            q_push(&g_queues[out_q], p); /* another task frees it */
        }
        void* r = q_pop(&g_queues[in_q]);
        if (r) a_free(r);
    }
    /* everyone stops producing, then everyone drains its inbox, and only
     * after all cross-thread frees are done may any heap be destroyed */
    pthread_barrier_wait(&g_barrier);
    for (;;) {
        void* r = q_pop(&g_queues[in_q]);
        if (!r) break;
        a_free(r);
    }
    pthread_barrier_wait(&g_barrier);
    heap_exit(&w->heap);
    return NULL;
}

static void pool_cleanup(void) {
    for (int c = 0; c < NCLS; c++) {
        Page* p = g_pool[c];
        while (p) { Page* n = p->next; free(p); p = n; }
        g_pool[c] = NULL;
    }
}

int main(void) {    for (int i = 0; i < NTASK; i++) { q_init(&g_queues[i]); g_w[i].rnd = 12345 + i * 777; }
    pthread_barrier_init(&g_barrier, NULL, NTASK);
    uint64_t t0 = 0;
    struct timespec ts; clock_gettime(CLOCK_MONOTONIC, &ts);
    t0 = (uint64_t)ts.tv_sec * 1000000000ull + ts.tv_nsec;
    for (int i = 0; i < NTASK; i++) pthread_create(&g_w[i].th, NULL, worker, &g_w[i]);
    for (int i = 0; i < NTASK; i++) pthread_join(g_w[i].th, NULL);
    clock_gettime(CLOCK_MONOTONIC, &ts);
    uint64_t dt = (uint64_t)ts.tv_sec * 1000000000ull + ts.tv_nsec - t0;

    uint64_t allocs = 0, fl = 0, fr = 0, pages = 0;
    for (int i = 0; i < NTASK; i++) {
        allocs += g_w[i].heap.n_alloc;
        fl += g_w[i].heap.n_free_local;
        fr += g_w[i].heap.n_free_remote;
        pages += g_w[i].heap.n_pages;
    }
    uint64_t total = g_pages_total, pooled = g_pages_pooled;
    printf("tasks=%d ops/task=%d wall_ms=%.2f allocs=%llu free_local=%llu free_remote=%llu\n",
           NTASK, OPS, (double)dt / 1e6, (unsigned long long)allocs,
           (unsigned long long)fl, (unsigned long long)fr);
    printf("pages_total=%llu pages_pooled=%llu leaked_pages=%lld\n",
           (unsigned long long)total, (unsigned long long)pooled,
           (long long)total - (long long)pooled);
    int ok = (total == pooled && allocs == fl + fr) ? 0 : 1;
    pool_cleanup();   /* let ASan/LSan see zero leaks */
    return ok;
}
