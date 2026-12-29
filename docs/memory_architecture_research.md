# Research: automatic memory without GC, without a VM, and without memory syntax in the language

> Historical research note. The current normative specification is [`CUNE_LANGUAGE.md`](CUNE_LANGUAGE.md).

> **Status:** formal research + algorithmic simulation in Python (`mem_sim.py`).
> This is **not** a production native compiler and **not** a nanosecond benchmark. All boundaries, limitations, and unverified places are listed explicitly below.

---

## Goal and setup

Requirements for the system:
1. **A language without memory concepts** in the source code (no `malloc/free`, no lifetimes, no `weak/unowned`, no arenas or GC handles).
2. **Complete separation** of the language frontend from the memory subsystem via a clean semantic IR.
3. **No VM and no global tracing GC** (compilation to machine code).
4. **Low memory consumption** (close to $1\times$ live data, without a multiple of heap headroom).
5. **High speed** (not necessarily the peak of manual C/Rust, but close) and a **minimal runtime**.

---

## Part 1. Proven mathematical limits (what is impossible in principle)

No architecture — neither a new paradigm nor a neural network — can bypass the theorems of computability and lattice theory on Turing machines. Below are the exact boundaries.

### Theorem 1. Undecidability of Exact Dynamic Liveness
**Statement:** There is no computable compiler $C$ that, for every program $P$ in a Turing-complete language, would insert the freeing of each object $o$ at the *exact* moment after its last future read during execution.

**Direct proof (reduction from the halting problem):**
1. Suppose such a compiler $C$ exists.
2. For an arbitrary Turing machine $M$ on empty input, construct the program $P_M$:
   ```text
   x = alloc()
   // point L0: before the first simulation step of M
   if M halts on empty input {
       use(x)
   }
   ```
3. The object `x` at point `L0` is dynamically dead (will never be read) **if and only if** $M$ does not halt.
4. By the definition of *exact* liveness, $C(P_M)$ must free `x` before the start of the simulation of $M$ iff $M$ does not halt.
5. Checking whether `free(x)` dominates the first step `simulate(M)` in the IR output of $C(P_M)$ is syntactically decidable $\implies$ we have decided the complement of the halting problem ($\overline{H}$). Contradiction. $\blacksquare$

> **Self-correction (important precision):** in the popular literature this is often carelessly attributed to *Rice's theorem*. Strictly speaking, Rice's theorem concerns *extensional* properties of a computed function (input $\to$ output), whereas the liveness of an internal allocation is an *intensional* property of the trace. The direct 5-line reduction from the Halting Problem above is rigorous and free of this objection.

**Consequence:** any static analyzer (ASAP, region inference, escape analysis) is inevitably *conservative* — either it keeps some dead memory longer than necessary, or it is complemented by a dynamic mechanism.

---

### Theorem 2. Tracing vs RC duality and the Acyclic Heap Lemma
According to *A Unified Theory of Garbage Collection* (Bacon, Cheng, Rajan — **OOPSLA 2004**), for a heap graph $G_t = (V_t, E_t)$ with a set of roots $R_t \subseteq V_t$, introduce a monotone operator on the finite complete lattice $(\mathcal{P}(V_t), \subseteq)$:

$$T(S) = R_t \cup \{v \in V_t \mid \exists u \in S.\ (u, v) \in E_t\}$$

- **Tracing GC** computes the **least fixed point** $\text{LFP}(T)$ (the set of reachable objects).
- **Exact RC** (incoming reference count $> 0$) retains the **greatest fixed point** $\text{GFP}(T)$.
- **Cyclic garbage** (including trees hanging off a dead cycle):

$$\text{Cyclic Garbage} = \text{GFP}(T) \setminus \text{LFP}(T)$$

**Lemma (Acyclic Heap Theorem):** If $G_t$ is finite and acyclic (a DAG, including no self-loops $(v,v)$), then $\text{GFP}(T) = \text{LFP}(T)$ (the fixed point is unique).

**Proof:**
Suppose $D = \text{GFP}(T) \setminus \text{LFP}(T) \neq \emptyset$. Since $G_t$ is finite and acyclic, in the subgraph induced on $D$ there is a source vertex $v \in D$ with no incoming edges from $D$. Since $v \in \text{GFP}(T) = T(\text{GFP}(T))$, one of two things holds:
- $v \in R_t \implies v \in \text{LFP}(T)$, a contradiction ($v \in D$);
- $\exists u \in \text{GFP}(T).\ (u, v) \in E_t$. Since $u \notin D$, we have $u \in \text{LFP}(T)$, hence $v \in T(\text{LFP}(T)) = \text{LFP}(T)$, a contradiction.

Therefore $D = \emptyset$. $\blacksquare$

---

### Theorem 3. The dynamic branching dichotomy (why "0B metadata" is unreachable in the general case)
Consider the program:
```text
x = make_big_object(N)   // N bytes, size and contents are dynamic
if input_bit_1 { store(list_A, x) }
if input_bit_2 { store(list_B, x) }
// at the exit there may be 0, 1, or 2 live owners of x
```
If the language has no annotations and no tracing GC, the compiler has exactly **three mathematically possible outcomes**:
1. **Eager Deep Copy:** 0B header, but $O(K \cdot N)$ time and memory with $K$ branches (in Test 6 for $N=10^5$, $K=10$: **8 MB** instead of **800 KB**, i.e. $10\times$ waste).
2. **Coarse region (MLKit style):** 0B header, but the lifetime is extended to the common outer block $\implies$ static leaks when short-lived and long-lived objects are mixed.
3. **Residual reference count (`m_rc`) only on heap objects not proven unique:** $O(1)$ sharing, $1\times$ data + header (in Lean 4 `lean_object` = **8 bytes**: 4B `m_rc`, 2B `m_cs_sz`, 1B `m_other`, 1B `m_tag`), immediate deterministic freeing for DAGs.

---

### Theorem 4. Empirical memory cost of GC (Hertz & Berger, OOPSLA 2005)
According to *Quantifying the Performance of Garbage Collection vs. Explicit Memory Management* (Hertz & Berger, **OOPSLA 2005**):
- With **$5\times$** memory headroom relative to the live heap, a generational GC (Appel-style) catches up with the reachability oracle of explicit `malloc`/`free`.
- With **$3\times$** memory — **17%** slower on average.
- With **$2\times$** memory — **70%** slower on average.
- Near the physical RAM limit — an order of magnitude ($10\times+$) degradation due to paging/thrashing.

This explains why avoiding a global GC really does give a real RAM win.

---

### Background on neural networks and complexity theory (2025–2026)

I checked current 2025–2026 publications — **an honest separation of facts and myths**:
1. **What is NOT "broken" and cannot be broken by neural networks:** undecidability theorems (Halting, exact liveness), the lattice decomposition $\text{GFP} \setminus \text{LFP}$ for cycles, and the branching dichotomy above. They are proven by diagonalization and finite combinatorics.
2. **What has genuinely advanced in 2025–2026:**
   - **Morphic — *Fully-Automatic Type Inference for Borrows with Lifetimes*** (Brandon, Driscoll, Dai, Ragan-Kelley, Milano, Aiken — **PACMPL OOPSLA 2026**): fully automatic inference of borrows and lifetimes without annotations; in benchmarks against Perceus it removes **75–100%** of `inc` operations and gives a **$1.48\times$ geomean speedup**.
   - **CDPT — *Revisiting Partial Tracing for Safe, Efficient, and Concurrent Garbage Collection in Unmanaged Languages*** (Kim, Park, Kwon, Kang — KAIST & FuriosaAI, **PLDI 2026**): partial concurrent tracing with hazard pointers and phase consensus for automatic cycle collection in unmanaged languages (Rust/C/C++).
   - **AlphaEvolve** (Google DeepMind, 2025–2026): evolutionary search for heuristics and algorithms in *finite/checkable* spaces (Borg vector bin-packing: recovers **0.7%** of the fleet, Spanner LSM compaction: **-20%** write amplification, LLVM inlining / binary size, multiplying $4\times 4$ complex matrices in **48** scalar multiplications, combinatorial bounds on inapproximability). **Practical takeaway for us:** AI search is great for tuning *heuristic thresholds* of our compiler (evacuation threshold $B_{\text{evac}}$, size classes, specialization), **but not** for replacing the provably correct memory core.
   - **NGC — *Neural Garbage Collection*** (arXiv 2026): training an LLM to evict tokens from the KV-cache (2–5× compression). This is *probabilistic lossy forgetting* — not applicable to exact memory management of compiled programs, since wrongly deleting a live pointer leads to data corruption/UB.

---

## Part 2. Literature base (what we do not copy, but what we build on)

| Work | Main contribution | Main known drawback |
| :--- | :--- | :--- |
| **Perceus** (Reinking et al., PLDI 2021, Koka) | Exact RC, linear calculus, soundness and garbage-free theorems, FBIP reuse | An `rc` header on heap objects; no cycles; naive reuse could inflate peak memory |
| **Frame-Limited Reuse** (Lorenzen & Leijen, ICFP 2022) | Drop-guided reuse + theorem bounding peak memory by the stack frame | Still per-object alloc/drop on short-lived objects |
| **Counting Immutable Beans** (Ullrich & de Moura, IFL 2019, Lean 4) | `inferBorrow`, `reset`/`reuse`, 8B header, signed `m_rc` (`>0` ST, `<0` MT, `0` persistent) | `lean_mark_mt` costs $O(N)$ when a subgraph is shared between threads |
| **Morphic** (Brandon et al., OOPSLA 2026) | Full automatic inference of borrows/lifetimes with fallback to RC (-75–100% `inc`, $1.48\times$ vs Perceus) | A complex global constraint solver; risk of constraint poisoning; pure functional programming |
| **Lobster** (van Oortmerssen) | Flow-sensitive specialization + single-owner inference (~95%+ of RC eliminated) | Interprocedural specialization complicates separate compilation; cycles are not collected |
| **ASAP** (Proust TR-908, Cambridge 2017; Corbyn LLVM 2020) | Static placement of `free` without GC and without RC | Heavy whole-program heap path analysis; Corbyn (2020) concluded: *as-is* not production-ready |
| **Tofte–Talpin** (1994) / **Aiken–Fähndrich–Levien** (PLDI 1995) | Region arenas in $O(1)$, early freeing via constraints | Static leaks when one long-lived object holds the entire region |
| **DPS** (Shaikhha et al., 2017) & **TRMC** (Lorenzen & Leijen, POPL 2023) | Passing the destination buffer from the caller / context tail recursion in $O(1)$ stack | Works best for arrays and tree constructors, does not cover arbitrary escape |
| **Weizenbaum** (1963) | Lazy freeing: $O(1)$ pause on `drop`, protection against stack overflow | Delays freeing of children and blocks `rc == 1` reuse on them |
| **Bacon & Rajan** (ECOOP 2001) / **CDPT** (PLDI 2026) | Cycle collection (trial deletion with purple roots / concurrent partial tracing) | Extra metadata, barriers, and a mini-runtime |

---

## Part 3. 8 hidden traps (self-audit — where naive ideas break)

1. **"An immutable language = no cycles" — FALSE for closures and lazy evaluation.**
   Mutually recursive closures (`let rec f = ... g; g = ... f`) create a heap cycle even without mutation! *Lazy thunks* (`let x = 1 : x`) mutate themselves on memoization, breaking the creation order.
   - **Fix (invisible in the code):** strict evaluation order (CBV) + compiling a group of mutually recursive functions into **one merged closure supernode** with internal weak/relative pointers and a shared external `m_rc`.

2. **"No mutable fields in structs = no cycles" — FALSE for mutable arrays/dictionaries.**
   The expression `a.push(a)` creates a cycle if arrays have reference semantics. With **value semantics** (`b = a` is logically independent) we can prove the invariant:
   $$\forall (u \to v) \in E_t:\ \text{alloc\_time}(u) > \text{alloc\_time}(v)$$
   *(When `rc(u) == 1`, in-place update safely "raises" $u$'s logical timestamp, since its in-degree from the rest of the heap is 0 and no live borrow points to it.)*
   - **A critical compiler bug (caught and reproduced in Test 3!):** if you check `rc(a) == 1` **before** evaluating and `inc`-ing the argument `w` in `a.push(w)`, then `a.push(a)` creates a self-cycle — without `inc` that is a **UAF / double-free**, with `inc` after the check it is a **permanent memory leak**! The right way: **first** evaluate and `dup` the arguments, **then** check `rc(a) == 1`.

3. **Nested mutation `nodes[i].xs.push(v)` turns into $O(K^2)$.**
   A naive extraction `let n = nodes[i]` raises `rc(n.xs)` to 2 and triggers a full copy of `xs` on every `push` (in Test 4 with $K=500$: **124 750** copied elements).
   - **Fix (invisible in the code):** *hole-swap projection* — while `rc(nodes) == 1`, the element is temporarily moved out of the slot with a safe placeholder written in (`hole/tombstone`), updated with `rc == 1` in $O(1)$, and put back (**0** copies). The placeholder is mandatory for safety under panic/unwind.

4. **Cascading `drop` blows the stack and causes $\Theta(N)$ pauses.**
   In Test 2 a chain of length `N=5000` with a stack limit of `1000` crashed recursive `drop` (`max_depth=998`).
   - **Fix:** iterative `drop` (eliminates stack overflow, 0 leaks) + optionally $O(1)$ pauses via Weizenbaum lazy freeing, *but* with an honest caveat: Test 2 showed that after `lazy_drop` all `5000` nodes stay alive until `5000` subsequent allocations, retaining children's `rc` and blocking `rc == 1` reuse! The best compromise: an **intrusive iterative worklist** with a depth limit, switching to a lazy list only for abnormally large drops.

5. **A data race during "zero-copy" transfer between threads.**
   Even if `root.rc == 1`, a child node `child` inside the tree may have `child.rc == 2` because of a local alias in the sender thread (Test 5!). If you skip marking only because `root.rc == 1`, both threads start touching `child.m_rc` **non-atomically** $\implies$ data race and UAF.
   - **Fix:** either transitive `mark_mt` ($O(|subgraph|)$, stopping at already `mt`/persistent nodes, like `lean_mark_mt`), or a static proof that the *entire* subgraph is unique (or copying small messages).

6. **Closures capturing large arrays.**
   If a closure captures the entire `arr` just for one `arr.len`, `rc(arr)` increases $\implies$ `rc == 1` updates are blocked.
   - **Fix:** capture at the field/scalar level (`arr.len`, not `arr`) + non-escaping (borrowed) closures.

7. **An 8-byte header on small nodes and "zero runtime".**
   On a 16-byte cons cell, an 8-byte header is **+50% memory**. And "literally 0 lines of runtime" is impossible: even C needs an allocator on top of `mmap`/`brk`. The honest wording: **~300–500 lines of static slab/bump allocator** in the binary (a few KB), zero VM, zero background GC thread, zero heap traversal.

8. **Logical leaks in index graphs.**
   If a cyclic graph is stored in `nodes: Array<Node>` via integer IDs, then deleting all edges to node `#5` without `nodes.remove(5)` leaves the entry `#5` in the array forever (exactly like a forgotten entry in a `HashMap` in Java/Go — even a tracing GC will not collect it!). This is not an OS leak and not UB, just logical retention; slot reuse is protected by generational IDs in the stdlib (if needed).

---

## Part 4. Original architecture: **AQ-FEO + SPCE**

*(Acyclic-Quotient Frame-Evacuating Ownership with Split-Plane Conditional Evacuation)*

This is **not a copy** of one language, but a new synthesis of three orthogonal invariants, fully hidden from the programmer behind a clean IR.

### The three-plane idea (0 memory syntax)

The compiler automatically places each allocation site into the cheapest provably correct plane:

| Plane | What goes here | Header | Freeing | When it is NOT used |
| :--- | :--- | :--- | :--- | :--- |
| **Plane 0** (Register / Stack / Inline) | Scalars, small structures, non-escaping closures, TRMC holes | **0 B** | Automatically with the stack frame | Dynamic size or escape |
| **Plane 1** (`tmp` Bump + **SPCE**) | Non-escaping *or* rarely escaping small temporary graphs (`size <= B_evac`) | **0 B** (even without `m_rc`!) | **1 instruction** (`tmp_sp = saved`) on leaving the function / loop iteration | If the object escapes often or its size is $> B_{\text{evac}}$ |
| **Plane 2** (Adaptive Borrow + Residual RC) | Everything that *may* escape and is large ($> B_{\text{evac}}$) or is dynamically shared | **0 B** (if uniqueness is proven) / **8 B** (`m_rc` + metadata) | Morphic-style borrows + Perceus `drop-guided` **frame-limited** reuse + signed `m_rc` | Arbitrary mutable cycles (if they ever appear) |

### What exactly is novel about **SPCE** (*Split-Plane Conditional Evacuation*)?
1. Ordinary **MLKit** breaks on a cycle with a rare conditional escape (`if cond { keep(x) }`): the whole cycle pollutes the outer region (`coarse_region` in Test 7a: **6.4 MB** peak).
2. Ordinary **Perceus / Lean 4** puts an 8B header and `alloc/drop` on *all* 100 nodes of every iteration (**100 040** RC operations and **100 000** slab accesses in Test 7a).
3. **SPCE** builds temporary nodes in **Plane 1** (bump pointer, 0B header, *even internal cycles* are allowed!), and only when the rare branch `if cond` fires does it check the **size threshold `size <= B_evac`** (for example 256B–4KB):
   - If `size <= B_evac`: it compactly copies *only the surviving value* into Plane 2 and resets `tmp` with one instruction. (In Test 7a: **7 840 B** peak, **20** RC operations, **20** slab allocations, **1 000** one-instruction `tmp` resets.)
   - If `size > B_evac` (or it is known to always escape): the **size gate** routes the allocation *directly* into Plane 2 / the caller's **DPS buffer** — **0 bytes of extra copying** (Test 7b: `copied_bytes=0` instead of `100 MB` with naive evacuation!).

### Safety rule for the Plane 1 $\leftrightarrow$ Plane 2 boundary (soundness proof)
1. **Descending borrow (strict dominance):** an object in `tmp` (Plane 1) may hold a *borrowed* reference to a Plane 2 object whose lifetime is strictly longer than the `tmp` frame (arguments/outer locals). When `tmp` rewinds, Plane-2 references are **not** decremented.
2. **If an *owning* Plane-2 result from an opaque function does end up in `tmp`:** the compiler registers it in a small local `tmp_drops` stack (strictly bounded by the current `tmp` frame), which is cleared when `tmp` rewinds. No leaks.
3. **When evacuating `x` from Plane 1 to Plane 2:** the `tmp` nodes are copied to Plane 2; any references inside `x` to existing Plane-2 objects simply get an `inc` (or a move from `tmp_drops`), without deep-copying large data.

### Quotient-DAG theorem (how to support cycles *without* a cycle collector)
Split the heap into *container supernodes* $B_1, \dots, B_k$ (for example `Graph`/`Table` built on dense arrays + ID edges, or a merged group of recursive closures).
- **Inside** one $B_i$ arbitrary cycles are allowed.
- **Between** different $B_i \neq B_j$ the ownership edges form a **DAG** (by the value-semantics invariant!).
- **Consequence:** applying the Acyclic Heap Lemma to the quotient graph $G_t / \sim = (\{B_i\}, E_{\text{cross}})$, we get that residual RC on supernodes collects **every** unreachable supernode together with all its internal cycles — **without** a cycle collector!

### 6-pass modular compiler pipeline

```mermaid
flowchart TD
    A["Surface language (0 memory concepts)"] --> B["Semantic Core IR (CBV, value semantics, isolated tasks)"]
    B --> C["Pass 1: Unboxing and flat representation (Plane 0)"]
    C --> D["Pass 2: Escape + Size-Gated SPCE + DPS (Plane 1 tmp vs out)"]
    D --> E["Pass 3: Automatic Borrow/Uniqueness Inference + module summaries (.iface)"]
    E --> F["Pass 4: Exact RC + Frame-Limited Drop-Guided Reuse + Hole-Swap (Plane 2)"]
    F --> G["Pass 5: TRMC + bounded iterative/lazy Drop"]
    G --> H["Pass 6: Thread-Biasing (signed m_rc, mark_mt on sharing)"]
    H --> I["LLVM / Cranelift / C99 + static slab/bump (~300-500 LOC)"]
```

### Extension point (if classic mutable cycles between objects are needed *later*)
Thanks to the layer separation, if the language ever allows arbitrary mutable references with cycles *between* objects, the language surface will not break — only **Pass 4** changes, plugging in:
- either incremental **Bacon–Rajan (ECOOP 2001)** trial deletion with purple roots,
- or modern **CDPT (Kim et al., PLDI 2026)** (concurrent partial tracing with hazard pointers).

### How to use AI optimization safely (an AlphaEvolve-level idea)
- **Do not** let ML inside the soundness proof.
- **Use** evolutionary/heuristic search over tests only to tune *thresholds and heuristics*: the value of `B_evac`, inlining/specialization thresholds, slab size classes, the depth at which `drop` switches from iterative to lazy. Any discovered configuration preserves **100% of formal safety**.

---

## Part 5. Simulation results (`mem_sim.py`)

Source: [mem_sim.py](file:///home/cune/.gemini/antigravity-cli/brain/b5ff8087-21be-46c0-bfc8-089fa29fc2c0/scratch/mem_sim.py) — run via `python3 mem_sim.py` (exit code 0).

| Test | Variant | Key measured metrics (abstract model) |
| :--- | :--- | :--- |
| **1. Binary tree** (`depth=12`, 8191 nodes) | `map_naive_rc` | `allocs=8191`, `reuses=0`, `incs=8190`, `decs=16381`, `peak_bytes=262112`, `leaked=0` |
| | `map_perceus` | `allocs=0`, `reuses=8191`, `incs=0`, `decs=0`, `peak_bytes=262112`, `leaked=0` *(in real code the `rc == 1` check remains if uniqueness is not proven statically)* |
| | `read_naive_rc` vs `read_borrowed` | `incs=8191, decs=8191` vs **`incs=0, decs=0`** |
| **2. Deep chain** (`N=5000`, stack limit 1000) | `recursive_drop` | `overflowed=True`, `max_depth_reached=998` |
| | `iterative_drop` | `leaked=0`, `frees=5000`, `peak_bytes=120000` |
| | `lazy_drop` | `live_right_after_drop=5000`, `pending_list_after_drop=1`, `drain_steps=5000`, `leaked=0` |
| **3. Self-insertion `a.push(a)`** | `buggy_early_rc_no_inc` | `cycle_created=True`, **`uaf_double_free_triggered=True`** |
| | `buggy_early_rc_with_inc` | `cycle_created=True`, **`leaked_after_drop=1`** |
| | `correct_dup_first` | `cycle_created=False`, `strict_timestamp_dag=True`, `leaked_after_drop=0` |
| **4. Nested `nodes[0].xs.push(i)`** (`K=500`) | `naive_nested_push` | `copies=500`, **`elements_copied=124750`** ($K(K-1)/2$) |
| | `hole_swap_projection` | **`copies=0`, `elements_copied=0`** |
| **5. Cross-thread transfer** (`root.rc=1, child.rc=2`) | Naive `root.rc==1` check | `naive_skip_mark_mt=True`, **`data_race_if_skipped=True`** |
| | Transitive `mark_mt` | `nodes_marked_mt=2`, both nodes set to `mt=True`, `leaked=0` |
| **6. Dynamic branching** (`N=100k`, `K=10`) | `eager_deep_copy` | `total_bytes=8000000`, `elements_copied=900000` |
| | `residual_rc` (8B hdr) | `total_bytes=800008`, `rc_incs=9` (**10.00× fewer bytes**) |
| **7a. Conditional escape** (1000×100 nodes, 2% escape of 64B each, `B_evac=256B`) | `coarse_region` (MLKit trap) | `peak_bytes=6400000`, `rc_ops=0` |
| | `pure_perceus` | `peak_bytes=8640`, `rc_ops=100040`, `slab_allocs=100000`, `leaked=0` |
| | **`aq_feo_spce`** | **`peak_bytes=7840`, `rc_ops=20`, `slab_allocs=20`, `evac_copies=20 (1280B)`, `tmp_rewinds=1000`, `leaked=0`** (`816.3×` vs region peak, `5002×` fewer RC ops, `5000×` fewer slab allocs *on this scenario of independent leaf nodes*) |
| **7b. Size-gate check** (100×1MB escape, `B_evac=256B`) | `ungated_spce` | `copied_bytes=100000000`, peak $2\times$ (`2000000B` per object) |
| | **`gated_spce`** | **`copied_bytes=0`**, `direct_plane2_count=100` |

### Verified Scope vs Untested Gaps

- **Verified scope:**
  - Formal proofs of Theorems 1, 2 (DAG Lemma), Quotient-DAG, the timestamp invariant, and counterexamples (in the text).
  - The abstract single-threaded Python simulation `mem_sim.py` (not pytest — **manual smoke/model run only**): the 7 scenarios above, all completed with exit code 0 and `leaked=0` checked on the correct branches.
- **Untested gaps:**
  - A real compiler pass (escape analysis, Morphic constraint solver, TRMC, DPS, `.iface` summaries for separate compilation).
  - Real machine-code generation (LLVM/Cranelift/C99), cache misses, branch misprediction, overhead of `slab` and `evacuate` in nanoseconds.
  - Real multithreading under load (TSan/memory ordering release-acquire for `mark_mt` and signed `m_rc`, cache-line contention).
  - SPCE behavior on *deep connected* subgraphs, where a part of the graph with overlap between Plane 1 and Plane 2 and an active `tmp_drops` wins.
  - The effect of persistent structures (RRB-tree / HAMT) under frequent `rc > 1` snapshotting of large arrays (the CoW problem).
  - Robustness of `hole_swap_projection` under real exceptions/unwind.
  - Compile time and the scale of `poisoning` in global borrow inference on projects of $10^5+$ lines of code.

---

## Part 6. Final honest balance (close to the ideal — and the exact price)

To **avoid writing about memory in the code at all**, a surface language needs only **4 semantic rules** (none mentions memory!):
1. **Logical independence of values** (mutating `b` does not change `a`; graphs with shared connections live in table containers / `Graph`).
2. **Strict evaluation (CBV)** without cyclic value definitions (the compiler merges recursive functions into one supernode itself).
3. **Isolated tasks** with message passing instead of shared mutable memory (if parallelism is desired).
4. **No observable pointer-address equality** (`a is b`) for ordinary values.

### What we get
- Zero memory syntax in the code, zero VM, zero global GC and stop-the-world.
- Peak memory close to $1\times$ live data (no $3\times$–$5\times$ requirements of tracing GC).
- Short-lived data carries no `m_rc` headers at all and is freed with one instruction.
- Safe graphs via Quotient-DAG containers (without a cycle collector).

### Genuinely small compromises
1. **~300–500 lines of static slab/bump allocator** in the binary (this is the only "runtime").
2. **An 8B `m_rc` header** on objects that *really* escape and are not proven unique (noticeable on small nodes, fixed by unboxing/SoA).
3. **A temporary $O(N)$ copy or `mark_mt`**, only if the user keeps an *old snapshot* of a large flat array and mutates the copy, or shares a large subgraph between threads.
4. **Index graphs** instead of arbitrary mutable object cycles (cleaner and cache-faster, but requires logical deletion of nodes from the table).
5. **Compile-time estimate:** perfect automatic inference needs module summaries and a fallback to residual RC at the boundaries of dynamic/public APIs.
