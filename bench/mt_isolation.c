/*
 * mt_isolation.c -- prototype of the multithreading model:
 *   - N tasks (threads), each owns a PRIVATE cyclic RC pool (headers are
 *     non-atomic, sweeps are local: no global stop-the-world by construction)
 *   - mutable objects NEVER cross a task boundary
 *   - shared immutable Blobs use ATOMIC refcount and travel via channels
 *
 * Build / run:
 *   gcc -std=c11 -O1 -g -fsanitize=thread -pthread mt_isolation.c -o mt_tsan && ./mt_tsan
 *   gcc -std=c11 -O1 -g -fsanitize=address,undefined -pthread mt_isolation.c -o mt_asan && ./mt_asan
 */
#define _GNU_SOURCE
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define NTASK 8
#ifndef ITERS
#define ITERS 20000
#endif
#define SWEEP_EVERY 64
#define SEND_EVERY 8
#define BLOB_WORDS 32

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ull + ts.tv_nsec;
}

static _Atomic uint64_t g_blobs_created = 0;
static _Atomic uint64_t g_blobs_freed = 0;

/* ---------- shared immutable blob: atomic rc, acyclic by construction ---------- */
typedef struct Blob {
    _Atomic uint32_t rc;
    uint32_t len;
    uint64_t data[];
} Blob;

static Blob* blob_new(uint32_t len, uint64_t seed) {
    Blob* b = (Blob*)malloc(sizeof(Blob) + len * sizeof(uint64_t));
    if (!b) { perror("malloc"); exit(1); }
    atomic_init(&b->rc, 1);
    b->len = len;
    for (uint32_t i = 0; i < len; i++) b->data[i] = seed * 1315423911ull + i;
    atomic_fetch_add(&g_blobs_created, 1);
    return b;
}
static Blob* blob_share(Blob* b) {
    if (b) atomic_fetch_add_explicit(&b->rc, 1, memory_order_relaxed);
    return b;
}
static void blob_drop(Blob* b) {
    if (!b) return;
    if (atomic_fetch_sub_explicit(&b->rc, 1, memory_order_acq_rel) == 1) {
        atomic_fetch_add(&g_blobs_freed, 1);
        free(b);
    }
}
static uint64_t blob_checksum(const Blob* b) {
    uint64_t s = b->len;
    for (uint32_t i = 0; i < b->len; i++) s = s * 31 + b->data[i];
    return s;
}

/* ---------- channel: mutex-protected, carries immutable values only ---------- */
typedef struct Msg {
    Blob* b;
    uint64_t tag;
    struct Msg* next;
} Msg;

typedef struct Chan {
    pthread_mutex_t m;
    pthread_cond_t c;
    Msg *head, *tail;
} Chan;

static void chan_init(Chan* ch) {
    pthread_mutex_init(&ch->m, NULL);
    pthread_cond_init(&ch->c, NULL);
    ch->head = ch->tail = NULL;
}
static void chan_send(Chan* ch, Blob* b, uint64_t tag) {
    Msg* m = (Msg*)malloc(sizeof(Msg));
    m->b = blob_share(b);
    m->tag = tag;
    m->next = NULL;
    pthread_mutex_lock(&ch->m);
    if (ch->tail) ch->tail->next = m; else ch->head = m;
    ch->tail = m;
    pthread_cond_signal(&ch->c);
    pthread_mutex_unlock(&ch->m);
}
static Msg* chan_recv(Chan* ch) {
    pthread_mutex_lock(&ch->m);
    while (!ch->head) pthread_cond_wait(&ch->c, &ch->m);
    Msg* m = ch->head;
    ch->head = m->next;
    if (!ch->head) ch->tail = NULL;
    pthread_mutex_unlock(&ch->m);
    return m;
}
static Msg* chan_try_recv(Chan* ch) {
    pthread_mutex_lock(&ch->m);
    Msg* m = ch->head;
    if (m) {
        ch->head = m->next;
        if (!ch->head) ch->tail = NULL;
    }
    pthread_mutex_unlock(&ch->m);
    return m;
}

/* ---------- task-local cyclic object: NON-atomic header ---------- */
typedef struct Cyc {
    struct Cyc* peer;
    Blob* blob;
    uint32_t rc;
    uint32_t icnt;
    uint32_t mark;
    uint32_t real_in; /* verification only */
} Cyc;

typedef struct Task {
    int id;
    pthread_t th;
    Cyc** live;
    size_t nlive, cap;
    Chan inbox;
    uint64_t max_pause_ns, total_pause_ns, sweeps;
    uint64_t sent, recvd;
    uint64_t checksum;
    Cyc* drop_stk[4096];
    size_t drop_sp;
} Task;

static Task g_tasks[NTASK];

static void pool_add(Task* t, Cyc* n) {
    if (t->nlive == t->cap) {
        t->cap = t->cap ? t->cap * 2 : 64;
        t->live = (Cyc**)realloc(t->live, t->cap * sizeof(Cyc*));
    }
    t->live[t->nlive++] = n;
}
static void pool_remove(Task* t, Cyc* n) {
    for (size_t i = 0; i < t->nlive; i++) {
        if (t->live[i] == n) { t->live[i] = t->live[--t->nlive]; return; }
    }
    fprintf(stderr, "pool_remove: not found\n");
    abort();
}

static Cyc* cyc_new(Task* t, Blob* b) {
    Cyc* n = (Cyc*)calloc(1, sizeof(Cyc));
    n->blob = blob_share(b);
    n->rc = 1; /* the local variable that receives it */
    pool_add(t, n);
    return n;
}

static void cyc_drain(Task* t) {
    while (t->drop_sp) {
        Cyc* n = t->drop_stk[--t->drop_sp];
        if (n->peer) {
            Cyc* p = n->peer;
            n->peer = NULL;
            if (p->icnt == 0) { fprintf(stderr, "icnt underflow\n"); abort(); }
            p->icnt--;
            if (--p->rc == 0) t->drop_stk[t->drop_sp++] = p;
        }
        blob_drop(n->blob);
        pool_remove(t, n);
        free(n);
    }
}

static void cyc_ext_drop(Task* t, Cyc* n) {
    if (!n) return;
    if (--n->rc == 0) { t->drop_stk[t->drop_sp++] = n; cyc_drain(t); }
}
static void cyc_link(Task* t, Cyc** slot, Cyc* newv) {
    Cyc* old = *slot;
    if (newv) { newv->rc++; newv->icnt++; }
    *slot = newv;
    if (old) {
        old->icnt--;
        if (--old->rc == 0) { t->drop_stk[t->drop_sp++] = old; cyc_drain(t); }
    }
}

/* local mark-sweep: roots are rc > icnt; only this task's objects are seen */
static void cyc_sweep(Task* t) {
    uint64_t t0 = now_ns();
    Cyc* stack[8192];
    size_t sp = 0;

    for (size_t i = 0; i < t->nlive; i++) {
        Cyc* n = t->live[i];
        if (n->rc > n->icnt && !n->mark) { n->mark = 1; stack[sp++] = n; }
    }
    while (sp) {
        Cyc* n = stack[--sp];
        if (n->peer && !n->peer->mark) { n->peer->mark = 1; stack[sp++] = n->peer; }
    }
    /* Phase A: exact decrements for dead -> marked edges.
     * Nothing is freed yet, so every peer pointer is still readable. */
    for (size_t i = 0; i < t->nlive; i++) {
        Cyc* n = t->live[i];
        if (n->mark) continue;
        if (n->peer && n->peer->mark) {
            Cyc* p = n->peer;
            if (p->icnt == 0) { fprintf(stderr, "icnt underflow sweep\n"); abort(); }
            p->icnt--;
            if (p->rc == 0) { fprintf(stderr, "rc underflow sweep\n"); abort(); }
            p->rc--;
        }
    }
    /* Phase B: compact survivors, free the rest (dead -> dead edges skipped) */
    {
        size_t w = 0;
        for (size_t i = 0; i < t->nlive; i++) {
            Cyc* n = t->live[i];
            if (n->mark) {
                n->mark = 0;
                t->live[w++] = n;
            } else {
                blob_drop(n->blob);
                free(n);
            }
        }
        t->nlive = w;
    }
    /* verify: exact incoming edges and rc >= icnt on every survivor */
    for (size_t i = 0; i < t->nlive; i++) t->live[i]->real_in = 0;
    for (size_t i = 0; i < t->nlive; i++) {
        Cyc* n = t->live[i];
        if (n->peer) n->peer->real_in++;
    }
    for (size_t i = 0; i < t->nlive; i++) {
        Cyc* n = t->live[i];
        if (n->icnt != n->real_in || n->rc < n->icnt) {
            fprintf(stderr, "INVARIANT FAIL: rc=%u icnt=%u real_in=%u\n", n->rc, n->icnt, n->real_in);
            abort();
        }
    }
    uint64_t dt = now_ns() - t0;
    t->total_pause_ns += dt;
    if (dt > t->max_pause_ns) t->max_pause_ns = dt;
    t->sweeps++;
}

/* ---------- worker ---------- */
static void* worker(void* arg) {
    Task* t = (Task*)arg;
    Blob* stash = blob_new(BLOB_WORDS, t->id + 1); /* long-lived shared data */

    for (int i = 0; i < ITERS; i++) {
        Blob* b = blob_new(BLOB_WORDS, i + t->id * 1000003u);
        Cyc* a = cyc_new(t, b);
        Cyc* c = cyc_new(t, b);
        cyc_link(t, &a->peer, c);
        cyc_link(t, &c->peer, a);
        blob_drop(b); /* the two nodes hold the refs */

        if (i % SEND_EVERY == 0) {
            chan_send(&g_tasks[(t->id + 1) % NTASK].inbox, stash, (uint64_t)i);
            t->sent++;
        }
        {   /* drain our inbox without blocking */
            Msg* m;
            while ((m = chan_try_recv(&t->inbox)) != NULL) {
                t->checksum += blob_checksum(m->b) + m->tag;
                blob_drop(m->b);
                free(m);
                t->recvd++;
            }
        }
        cyc_ext_drop(t, a); /* external root gone */
        cyc_ext_drop(t, c); /* ... for both local handles: now a<->c is garbage */
        if (i % SWEEP_EVERY == 0) cyc_sweep(t);
    }

    /* drain exactly what was sent to us: each task sent the same count */
    uint64_t expect = (uint64_t)((ITERS + SEND_EVERY - 1) / SEND_EVERY);
    while (t->recvd < expect) {
        Msg* m = chan_recv(&t->inbox);
        t->checksum += blob_checksum(m->b) + m->tag;
        blob_drop(m->b);
        free(m);
        t->recvd++;
    }
    cyc_sweep(t);
    if (t->nlive != 0) { fprintf(stderr, "task %d: leaked %zu cyclic nodes\n", t->id, t->nlive); abort(); }
    blob_drop(stash);
    return NULL;
}

int main(void) {
    for (int i = 0; i < NTASK; i++) {
        g_tasks[i].id = i;
        chan_init(&g_tasks[i].inbox);
    }
    uint64_t t0 = now_ns();
    for (int i = 0; i < NTASK; i++) pthread_create(&g_tasks[i].th, NULL, worker, &g_tasks[i]);
    for (int i = 0; i < NTASK; i++) pthread_join(g_tasks[i].th, NULL);
    uint64_t dt = now_ns() - t0;

    uint64_t max_pause = 0, total_pause = 0, sweeps = 0, checksum = 0;
    for (int i = 0; i < NTASK; i++) {
        if (g_tasks[i].max_pause_ns > max_pause) max_pause = g_tasks[i].max_pause_ns;
        total_pause += g_tasks[i].total_pause_ns;
        sweeps += g_tasks[i].sweeps;
        checksum += g_tasks[i].checksum;
        if (g_tasks[i].sent != g_tasks[i].recvd) {
            fprintf(stderr, "task %d: sent=%llu recvd=%llu\n", i,
                    (unsigned long long)g_tasks[i].sent, (unsigned long long)g_tasks[i].recvd);
            return 1;
        }
        free(g_tasks[i].live);
        pthread_mutex_destroy(&g_tasks[i].inbox.m);
        pthread_cond_destroy(&g_tasks[i].inbox.c);
    }
    uint64_t created = g_blobs_created, freed = g_blobs_freed;
    printf("threads=%d iters=%d wall_ms=%.2f max_local_sweep_ms=%.4f total_sweep_ms=%.2f sweeps=%llu\n",
           NTASK, ITERS, (double)dt / 1e6, (double)max_pause / 1e6, (double)total_pause / 1e6,
           (unsigned long long)sweeps);
    printf("blobs_created=%llu blobs_freed=%llu leaked_blobs=%lld checksum=%llu\n",
           (unsigned long long)created, (unsigned long long)freed,
           (long long)created - (long long)freed, (unsigned long long)checksum);
    return (created == freed) ? 0 : 1;
}
