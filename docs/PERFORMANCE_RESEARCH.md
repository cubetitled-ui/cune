# Performance research: where the time goes and what to do about it

> Historical research note. The current normative specification is [`CUNE_LANGUAGE.md`](CUNE_LANGUAGE.md).

> All numbers are my runs on this machine (gcc 15.2, `-O2`), with variance between runs.
> **[VERIFIED]** = measured; **[DESIGN]** = estimate/plan, not implemented.
> Language model: `docs/LANGUAGE_MODEL_V3.md` (classes are references, built-in values, `var fn`).

## 1. Time budget of an RC object language

| What | Measured | Conclusion |
| :--- | :--- | :--- |
| **Allocator** | `bintree` with 1M nodes: `malloc/free` 34.9 ms vs slab+RC 19.3–20.4 ms | The slab allocator pays for the cost of RC with margin to spare (1.7–1.8×) |
| **RC header + RC** | the same tree layout, malloc: 24.3 ms (no header) vs 28.1 ms (8B header + inc/dec) | ~15% on a pointer-chasing workload |
| **Cost of inc/dec when retaining a reference** | 28.11 ms vs 28.58 ms (move) | **within noise**: on a hot cache line inc/dec is almost free |
| **Cost of an "owning" read** | 29.43 ms vs 28.58 ms (borrowed) | ~0.8 ms per 1M reads (~0.8 ns per inc/dec pair) |
| **CoW copy** | 64 MB: unique write 0.00 ms, write when `rc==2` 25.2 ms | one copy = 25 ms; `rc==1` is O(1) |
| **Sweep pause** | 1M live cyclic objects: max 11.0 ms; 100k UI frames: 0.45 ms | linear in the task's live set; fixed by incrementality |
| **Cross-thread free** | 480k allocations, 320k cross-thread frees, 0 leaks, TSan clean | atomic rc only for shared immutable data |
| **Multithreaded isolation** | 8 threads, 160k blobs, TSan/ASan clean | no races by construction |

Main conclusion: **memory costs more than reference counts**. Most of the money is in allocation, layout, and cache misses; inc/dec on the hot path is almost free. So allocator and layout first, RC micro-optimizations later.

## 2. Levers sorted by expected gain

1. **Slab/bump allocator with size classes** [VERIFIED]: 27 → 16 ms on bintree; 64KB pages, `class_id`/`vtable` per page, owner free-list, remote free for shared immutable data.
2. **Escape analysis → stack/inline/scalar replacement** [DESIGN]: the ceiling is visible from `flat_index` (4.8 ms vs 19.3 ms on bintree, my run) — up to **4×** on object workloads. This is the biggest lever and it does not change the language surface: a non-escaping class lives in the frame.
3. **In-place reuse when `rc == 1`** [indirectly VERIFIED]: the 25 ms CoW copy disappears when the buffer is unique; the same holds for Perceus-style `drop-reuse`. Works without any words in the code.
4. **Move semantics on assignment/send** [DESIGN]: eliminates inc/dec pairs; measured that the pairs are almost free, but move also removes the need for atomicity and copies when transferring between tasks.
5. **Borrow elision (Morphic-like)** [DESIGN]: an owning read costs 0.8 ms per 1M nodes; the gain is moderate, but it reduces the number of places where `rc==1` analysis is needed.
6. **Per-task heap + biased RC** [DESIGN]: ordinary non-atomic rc on the hot path; atomicity only for shared immutable data. The MT prototype has no races, but the cost of atomics has not been directly measured.
7. **Devirtualization via the page `class_id`** [DESIGN]: the vtable is found by a page mask, 0 bytes per object; sealed classes give direct calls.
8. **Incremental sweep with a budget** [DESIGN]: turns 11 ms into a series of steps; other tasks do not need to wait.
9. **SoA/alignment for arrays of classes** [DESIGN]: `flat_index` on bintree gives 4× (my run); a previous report gave 100× on ui_tree, I did not re-check it, but it is applicable only when object identity is unobservable (no `===`, no reference stored outside the array).

## 3. What this means for the cune model

- All `class`es are reference objects: so escape analysis and inlining are even more critical than in a language with `struct` (where part of the data is on the stack anyway).
- `var fn` gives the compiler a known point "mutation happens here": uniqueness analysis and drop-after-last-use grow from it.
- `let` fields and deeply immutable classes = sendable: atomic rc only for them, which means there are no atomics at all in single-threaded hot code.
- CoW collections: every mutation with `rc>1` costs O(n). That is the honest price of value semantics; `--explain-memory` must show it.
- Cycles are collected locally per task: the pause is bounded by the task's live set, not the program's.

## 4. What not to do

- A global tracing GC (whole-process pauses, 2–5× memory).
- Atomic rc on every object "just in case".
- Dijkstra barriers/islands without need (that is the Javelin path).
- Optimizations that change observable semantics (class identity).

## 5. Not checked (honestly)

- Escape analysis, scalar replacement, devirtualization — only an estimate based on `flat_index`.
- The cost of atomic rc with real sharing between threads (the MT test does have sharing, but the time of atomics was not isolated).
- Message copying vs move (not measured).
- Incremental sweep (not implemented).
- Cache effects on large arrays of classes/SoA.

## 6. Reproduction

```bash
cd lang-research/bench
gcc -std=c11 -O2 -Wall -Wextra perf_micro.c -o perf_micro && ./perf_micro
./run_all.sh          # memory invariants, mixed edges, MT isolation, allocator
```
