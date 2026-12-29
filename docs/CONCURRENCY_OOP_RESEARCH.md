# Research v2: concurrency, OOP, and the cost of simplicity

> Historical research note. The current normative specification is [`CUNE_LANGUAGE.md`](CUNE_LANGUAGE.md).

> Continuation of `memory_architecture_research.md`. Core spec — `DESIGN_v2.md`.
> Legend: **[VERIFIED]** = built and run in this session; **[DESIGN]** = thought through, but not implemented.

---

## 1. What "a simple language" means (and why these are three different kinds of simplicity)

Simplicity breaks down into three independent things, and languages usually buy one at the expense of another:

1. **Syntactic simplicity** — few keywords, regular syntax, easy to read.
   *Go:* strong. *Rust:* medium. *C++:* no.
2. **Semantic simplicity** — one mental model, few special cases, easy to predict what the code will do.
   *Rust:* high (ownership is one model), but requires keeping the borrow checker in your head.
   *Java:* medium (OOP + GC + locks + exceptions + generic erasure).
   *Erlang:* very high (immutable values + processes).
3. **Operational simplicity** — predictability in time and memory: no silent 100 MB copies, GC pauses, hidden threads.
   *Go:* low (GC hides decisions). *Rust:* high. *Erlang:* medium (per-process GC, but message copies).

Our language's gate: **high on (2) and (3), medium on (1)** (we will redo the syntax later). This means:
- one model for everything: "a task owns objects, values fly between tasks";
- every hidden mechanism must be explainable (`--explain-memory`);
- never two different causes for the same error.

### Measurable criteria (not "by taste")

| # | Criterion | Gate | How we check it |
| :-- | :--- | :--- | :--- |
| 1 | Core concepts | ≤ 12 | count from the grammar |
| 2 | Memory annotations in user code | 0 | forbidden at the grammar level |
| 3 | Assignment rules | 2, both visible in the type declaration | `struct`/`class` |
| 4 | Ways to do the same thing | 1 | a "X → the only way" table |
| 5 | Invisible performance cliffs | 0 without diagnostics | `--explain-memory` for every hidden mechanism |
| 6 | Concurrency models for the user | 1 (task) | no `thread`/`async`/`mutex` in the surface |
| 7 | Errors in code | values, not exceptions | `T!` |
| 8 | Code format | canonical | `fmt` |

### The honest part: two assignment rules

`struct` is copied, `class` is shared. This is the price of having OOP and performance at once; Swift/C# pay the same price. What we do so this does not break the model:
- the kind of type is **declared** (`struct`/`class`), not inferred;
- copying a `struct` is logical: if you change the copy, the original does not change (never the reverse);
- `class` is always identity;
- containers hold values, so references to a class must be put in explicitly (`[Node]` is an array of references).

---

## 2. One rule: a task owns objects

> **Task owns objects. Values fly between tasks.**

Formally: at every moment in time each mutable object belongs to exactly one task, and all accesses to it are ordered within that task.

**Theorem (isolation ⇒ no races).** If two threads do not access the same memory cell without synchronization, there is no data race by definition. A mutable object does not cross a task boundary ⇒ the only thread that reads/writes it is the owning thread ⇒ no two threads on one cell. ∎

**Theorem (isolation ⇒ cycle collection is complete and local).** A reference cycle is a strongly connected component of the object graph. If objects do not cross tasks, then all vertices of the SCC lie in one task (there is no edge between tasks). That task's mark-sweep sees the entire SCC and collects it in full; other tasks are not involved. ∎

Consequences:
- **no global STW**: at most, a sweep inside one task happens while its thread waits;
- **the pause is a function of the task's live set**, not of the program's;
- **no `mark_mt` for mutable objects**: an object will never be shared;
- **no `weak`/`unowned`**: handles between tasks do not hold objects; they live inside one task in a tree/table.

The only shared memory between tasks is an **immutable value**. It is safe by definition (nobody writes to it), and its reference count is atomic.

---

## 3. The task boundary: what is a "value"

A message (`send`, `task` result, a `par for` element, a closure capture) must have a **sendable type**:

| Type | Sendable | Why |
| :--- | :--- | :--- |
| `i32`, `f64`, `bool`, `char` | yes | scalar |
| `String` | yes | immutable |
| `struct` of sendable fields | yes | value, deep immutability |
| `enum` of sendable variants | yes | value |
| `[T]`, `Map<K,V>` where `T/K/V` are sendable | yes | container of values |
| `class` | **never** | identity + mutability |
| `struct` with a `class` field | **no** (transitively) | contains something mutable |
| closure that captured a `class` | **no** | the same object |
| `task handle`, `channel` | yes (these are handles) | not object data |

One rule, no exceptions: **a `class` does not leave its task**. The compiler error must be human-readable:

```
error: object Button cannot be sent to another task
  --> ui.rs:42
   | send(tx, button)
   |           ^^^^^^ Button is a class: it has identity and mutable state
   = send a value (struct/enum/string) or keep Button in the same task
```

Why not "copy a class on send": that would create a second identity, and `button.label = "x"` on one side would not change the other. That is the classic source of "why is my change not visible" bugs. A ban is better.

Why not "allow sharing a class with locks": that brings back races, deadlocks, and global cycle collection. Deferred as a `shared class` extension if it turns out to be really needed.

### Transfer semantics

- `send(tx, v)` — a logical **copy**: after sending, `v` on the sender side remains unchanged and independent.
- Implementation: if the buffer is unique (`rc == 1`), it is **moved** without copying; if shared, it is copied; immutable subtrees are **shared** via an atomic rc. The difference is not observable (there is no address equality), so the optimization is legal.
- `recv(rx)` hands ownership to the receiver.

This gives "zero words about memory": the programmer thinks "I sent a value", not "I passed ownership".

---

## 4. Inside a task: OOP + automatic memory

- `class` — reference semantics, identity, cycles allowed.
- `struct`/`enum`/`String`/`[T]`/`Map` — value semantics.
- 8-byte header, acyclic objects — ordinary RC, cyclic classes — a pool with `rc > icnt`.
- Sweep is **incremental with a budget** (for example 0.5 ms per step), because nobody waits for it except the owner. This turns a 17 ms pause over 1M objects into a series of steps ≤ 0.5 ms. **[DESIGN]**
- The threshold `allocs >= live/2 + 16384` is kept (amortized 2× traversal per allocation).
- `icnt` is 30 bits: on overflow the object saturates and becomes an "immortal root"; that is better than a silent error. Or a 64-bit header for large graphs. **[DESIGN]**

### Where the current model actually breaks (an honest list)

1. **Mixed edges** (a cycle owns an acyclic child, `Map` inside a cycle) — the prototype did not cover them. **Checked by a separate test [VERIFIED]: the mixed graph is freed exactly once, the invariant `icnt == real_in` is exact.**
2. **Destructor order in a dead cycle** is undefined: `deinit` is called when the cycle is collected, and the order must not be promised. If destructors matter (closing a file), that is `Drop` semantics with an honest caveat.
3. **`icnt` overflow** — not tested.
4. **A large live cyclic graph** → the pause is linear; fixed by incrementality, at the cost of complexity.
5. **Atomic rc for shared strings** slows down cloning strings between tasks; inside a task it is ordinary rc.

---

## 5. OOP

### Kinds
- `class` — identity and mutability. The only kind that can have a cycle.
- `struct` — value. Grouping data without identity.
- `enum` — sum of types.
- `trait` — behavior interface.

### There is no class inheritance

Why:
1. Layout and virtual calls → complexity in the memory code (base/derived offsets, initialization, `vtable`), and it is precisely on hierarchies that Javelin broke cyclicity: "the base is cyclic, the derived is not".
2. Fragile base class: changing the base breaks the children.
3. OOP without inheritance exists fine: composition + interfaces (Swift POP, Go, Rust traits).
4. Simplicity: 4 kinds of data instead of 4 + hierarchy.

What instead:
- code reuse — `trait` with default methods and composition;
- polymorphism — `trait`: static type `Trait` → dynamic dispatch (vtable via the page's `class_id`), generic `T: Trait` → monomorphization; heterogeneity — `enum` + `match`;
- "extend a class" — write a `struct` wrapper or implement the same `trait`.

This is a taste decision. If inheritance turns out to be mandatory, it can be added without changing the memory model (the hierarchy stays within one task).

### Method rules
- `fn m(self)` — read-only.
- `fn m(mut self)` — mutation.
- For `class`, `mut self` allows changing the object's fields (visible to all references to it in that task).
- For `struct`, `mut self` = `inout` (changes the caller's variable).
- One rule for both kinds: **want to mutate — write `mut`**.

### Equality and identity
- `struct`/`enum`: `==` by fields (generated or written).
- `class`: `==` by identity (like Java), `deep_eq(a,b)` in the stdlib if needed.
- No `null`: `T?` + `match`/`?`.
- Errors: `T!` (a value), not exceptions.

---

## 6. Multithreading: the language surface

```rust
fn main() {
    let (tx, rx) = channel<Msg>();

    let ui = task {
        let mut window = Window::new("App");
        for msg in rx {
            match msg {
                Msg::Add(n) => window.push(Button::new("+" + n)),
                Msg::Close => break,
            }
        }
        window.render()
    };

    tx.send(Msg::Add(1));
    tx.send(Msg::Close);
    let result = ui.join()?;   // structured: the parent waits
}
```

- `task { ... }` spawns a child task; it evaluates to a value.
- The parent must wait (`join`), or the task is bound to a scope and waited on automatically.
- `channel<T>()`: `T` is sendable; `send` does not block (v1), `recv` blocks.
- `par for x in xs { ... }` — parallel independent iterations, result order is deterministic.
- No `thread`, `async`, `await`, `mutex`, `atomic`, `lock`, `unsafe` in the v1 surface.
- A panic in a task = an error result for the parent (`task.join()` returns `T!`), the other tasks in the scope are cancelled. **[DESIGN]**
- Deadlock (two tasks waiting on each other over channels) is still possible, as in any language with blocking receive; future: `select` + timeouts. That is honest.

### Why not "shared heap + locks"
- Data races become possible again (and that is a direct road to UAF on top of RC).
- Cycle collection becomes global (STW) or requires concurrent tracing.
- The single rule "a class does not cross a task" gives more guarantees with fewer words.

### Why not "everything is copied on send" (Erlang)
- Copying large immutable data is silly: we share it via an atomic rc.
- We never send mutable objects at all.
- Erlang-style copying for small messages remains (it is cheap).

---

## 7. Comparison with existing models (without lying about numbers)

| Language | Memory | No memory words in code | MT model | OOP | Cycles |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Rust | ownership + borrow | no (`&`, `'a`, `Rc`) | Send/Sync, channels | traits, no inheritance | `Rc` leaks / `Weak` |
| Go | tracing GC | yes | goroutines + shared memory | methods/interfaces | GC |
| Java/C# | tracing GC | yes | shared heap + locks | classes + inheritance | GC |
| Swift | ARC | partly (`weak`, `unowned`) | actors, isolation | classes + protocols | ARC does not collect |
| Erlang/Elixir | per-process GC | yes | processes + message copies | no (modules) | per-process GC |
| Pony | ORCA (per-actor tracing) | yes (capabilities in types) | actors + reference capabilities | classes, traits | per-actor GC |
| Roc | immutable + RC | yes | platform decides | no classes | impossible |
| Hylo | MVS | almost (`inout`, `sink`) | ? | no classes | impossible |
| **Our design** | **RC + local rc>icnt pool** | **yes** | **isolated tasks + values** | **class/struct/trait, no inheritance** | **local, no STW** |

Honest estimate of other languages: from their general descriptions, without exact measurements. Our choice is not "better than everyone", but "better for our 4 gates: simplicity, predictability, low memory, OOP+MT".

---

## 8. Interaction table (what happens in each combination)

| Case | Result | Why it is safe |
| :--- | :--- | :--- |
| `class` in a channel message | **compile error** | the object does not cross a task boundary |
| `struct` containing a `class` | not sendable (transitively) | there is a mutable object inside |
| `class` in a `task` closure | **error** | the closure captures the object |
| `class` as a `task` result | **error** | the result crosses the boundary |
| `class` in a global variable | **impossible** | there are no global mutable variables |
| `task handle` sent to another task | forbidden in v1 | structuredness: the parent waits |
| `channel` handle sent to another task | allowed | it is a handle, not data |
| `struct` with `class`, then the `struct` into a channel | error | sendability is transitive |
| `class` ← `struct` ← `class` (cycle through a struct) | allowed inside a task | the cycle is in one task, sweep sees it |
| `[class]` in `par for` | **error** | array elements are mutable objects |
| `[i64]` in `par for` | allowed | values |
| two `class` graphs sent as values | independent copies | copy on send |
| `String`/immutable array in two tasks | shared | nobody writes to it |
| task panicked | `join` returned an error, the scope is cancelled | error as a value |
| mutual blocking on channels | deadlock possible | honest: no `select` in v1 |
| FFI pointer in a `class` | ok within one task | there are no guarantees outside the language |

Consequence for UI (cune's main scenario): **widgets live in the UI task**, logic/network/disk live in other tasks; they exchange messages. `on_click = || window.close()` does not create a cycle through the thread, because the closure does not carry the widget out of the task.

---

## 9. Runtime shape

Not "300 lines"; the honest order of magnitude **[DESIGN]**:

| Component | Estimate |
| :--- | :--- |
| Slab allocator (64KB pages, free lists, remote free) | ~600–1000 lines |
| RC inc/dec, headers, biased shared | ~200–300 |
| Cycle pool + sweep (incremental) | ~300–400 |
| Channels, tasks, join/cancellation | ~300–500 |
| Total | **~1.5–2.5 thousand lines**, without a VM, without a GC thread, without a scheduler |

Cost to the user: a binary a few tens of KB larger than a full C minimum, but with no whole-process pauses and no background threads.

---

## 10. Rejection log (what has already been rejected and why)

| Idea | Reason for rejection |
| :--- | :--- |
| Global tracing GC | whole-process pauses, 2–5× memory |
| A full Rust-style borrow checker | complexity for the programmer; the goal is "not to worry about it" |
| Manual memory management | contradicts the goal |
| Regions (MLKit) | static leaks: one long-lived object holds the entire region |
| Shared heap + locks + GC | races, deadlocks, global collection |
| Copy everything on send | expensive for large immutable data |
| Send a `class` by copy | two identities, "why is my change not visible" |
| Send a `class` by move | makes sense, but requires ownership transfer; deferred |
| Class inheritance | layout/initialization/cyclicity complexity, fragile base |
| Dynamic dispatch by default | vtable + trait objects + sendability; deferred |
| `async`/green threads in v1 | hidden scheduler and runtime |
| `weak`/`unowned` handles | words about memory in code |
| Escape analysis as the only mechanism (ASAP) | not proven for production; leaks/bugs |

---

## 11. What was actually checked in this session

All tests are my own runs, not another model's report.

### 11.1. `rc_icnt_v2` (the old prototype, re-checked)

Under `-DVERIFY_ICNT -fsanitize=address,undefined` (checking `icnt == real_incoming`, `rc >= icnt` on every live node before/after every sweep):

| Workload | Result |
| :--- | :--- |
| `list_alias` | PASSED, 0 UAF, 0 leaks |
| `ui_tree` | `live_exit=0`, 135 sweeps, max pause 1.06 ms |
| `guilds` | `live_exit=0`, 48 sweeps, max pause 1.90 ms |
| `big_pause` | `live_exit=0`, 7 sweeps, max pause 4.96 ms |

`-O2` without sanitizers (my run; there is variance between runs):

| Workload | `rc_icnt_v2` | `c_manual` |
| :--- | :--- | :--- |
| `ui_tree` | 50.1 ms, RSS 2.7 MB | — |
| `guilds` | 11.4 ms, RSS 3.0 MB | 15.7 ms, 2.2 MB |
| `big_pause` | 12.8 ms, RSS 9.9 MB | 8.7 ms, 8.2 MB |
| `huge_1m` | 59.7 ms, RSS 41.0 MB, max pause 11.0 ms | 38.8 ms, 33.2 MB |

Conclusion: the model works and collects cycles; it is **faster** than `malloc/free` on a medium heap workload and **slower** on 1M live cyclic objects (the pause). That is an honest wall, not a fairy tale.

### 11.2. Mixed edges (`mixed_edges_test.c`) [VERIFIED]

Cycle A↔B, each with its own `String`, both with a `Map` of cyclic values and a shared key. ASan+UBSan:
- after losing the roots — everything was freed, strings exactly once (6/6);
- with a live external root — the cycle and its data stay alive (0 premature frees);
- final drop of the root — everything was freed (9/9 strings);
- the invariant `icnt == real_in`, `rc >= icnt` holds.

This closes the main hole in the old prototype: sweep correctly walks all kinds of edges and frees acyclic children.

### 11.3. Multithreaded isolation (`mt_isolation.c`) [VERIFIED]

8 worker threads, each with its **own** cycle pool (non-atomic headers, local sweep), exchanging only immutable `Blob`s through channels (atomic rc), 20,000 iterations per thread:

| Build | Result |
| :--- | :--- |
| ThreadSanitizer | **no races**, 0 leaked blobs (160 008 created = freed) |
| ASan+UBSan | clean, 0 leaks |
| `-O2` | ~16–36 ms wall on 8 threads (varies between runs), max local sweep a few ms (the prototype has an O(n²) invariant check, so this is an upper estimate) |

Important: TSan found no races on cyclic object headers, because no object is ever seen by two threads; there are no races on shared `Blob`s because the rc is atomic. This is an empirical confirmation of the theorem in §2 (at the scale of the test).

### 11.4. Allocator for the multithreaded model (`slab_alloc.c`) [VERIFIED]

Model: 64KB pages, one size class per page, the page header is found as `ptr & ~0xFFFF`; the owning task allocates from its page **without locks** (bump + local free-list); cross-task freeing (for shared immutable values) goes into a locked remote list; empty pages are returned to the global pool and reused by other tasks; when a task finishes, all of its pages go to the pool.

| Metric | Value |
| :--- | :--- |
| 8 tasks × 60,000 operations | 480,000 allocations |
| Local / cross-thread frees | 160 135 / 319 865 |
| Pages total / returned to the pool | 1419 / 1419, 0 leaks |
| ThreadSanitizer | no races |
| ASan+UBSan | clean |

A real bug found by this prototype (fixed): `heap_exit` walked the page list via `p = p->next`, while `page_to_pool` overwrote that same `next` inside the iteration → a hang and a race. The classic "iterating over a structure you mutate" mistake; a reminder that prototypes are not just for show.

---

## 12. What has not been checked (an honest list)

- Incremental sweep with a pause budget (sweep is currently synchronous).
- `icnt`/`rc` overflow (30 bits) and saturation.
- The real allocator scheme: per-task slab + remote free + returning pages to the OS.
- One `class_id` per 64KB page for real classes.
- Message copying/moving (`rc==1` → move) and its speed.
- `par for`, thread pool, task cancellation, panic in a task.
- FFI and the C ABI.
- A real compiler in Rust (currently zero lines).
- A complete multithreaded compiler: only C prototypes so far.

---

## 13. Next steps

1. Lock in the taste decisions (see `DESIGN_v2.md` §7): inheritance, `dyn`, `mut`, error kind.
2. Prototype incremental sweep with a budget (C, based on `bench_rc_icnt_v2.c`).
3. Prototype the allocator: per-task slab + atomic rc for shared immutable data.
4. First vertical slice of the Rust compiler: lexer → parser → types → a simple Semantic IR interpreter → C/LLVM. Gate: a program with `struct`, `class`, `task`, and a channel compiles and passes ASan/TSan.
5. Port the C workloads into compiler tests (W1–W7 + MT).
