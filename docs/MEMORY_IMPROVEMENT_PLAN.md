# cune memory improvement plan (after finishing `Set<float>/<Class>`)

> Historical research note. The current normative specification is [`CUNE_LANGUAGE.md`](CUNE_LANGUAGE.md).

Based on reading the actual code in `runtime/src/lib.rs` and `compiler/src/llvm_codegen.rs`
(2026-12-24, before the subagent's `Set` changes).

## Strengths of the current model

- Inside a task/thread: 8-byte header (`rc: u32`, `icnt_flags: u32`), 16-byte
  alignment, 64 KB slab pages, RC freeing of acyclic objects immediately at
  `rc == 0 && icnt == 0`.
- Cycles: incremental mark-sweep over the thread's local heap (`thread_local HEAP`),
  roots `rc > icnt`, threshold `allocs_since_sweep >= live/2 + 16384`, 256 units of work per step
  on allocation. No global STW and no stack scanning.
- `FLAG_SHARED` for deeply immutable sendable classes: atomic `rc`, not tracked in the
  local heap (can be passed between tasks).
- 74 e2e tests (ASan/LSan/TSan), including cycles, auto-sweep, string pool in a `print` loop.

## Found weaknesses (they get in the way of complex tasks)

1. **O(n) removal from the heap**: `release_header` looks up the slot with `heap.slots.iter().position(...)`
   and does `swap_remove`; plus a `HashMap` insert/remove for every object. With mass
   allocations/frees this is quadratic degradation.
2. **Collections do not participate in the cycle graph**: `Class_visit` walks only fields
   of type `LTy::Class`/`LTy::Opt(Class)`. `Array`/`Set`/`Map` fields are not traced, and collection
   elements are held via `cune_retain`/`cune_release` without `icnt`.
   Cycles `Class -> [Class] -> Class`, `Map<str, Class>`, `Set<Class>` are not collected
   (or break `icnt`).
3. **Sweep does not call `drop` and does not break edges**: in `heap_step_inner`, the Reclaim
   phase marks unreachable objects with `FLAG_FREED`, and the final cleanup simply returns memory
   to the slab (`drop_fn` is not called, children's `icnt` is not decremented). Consequences:
   for a cycle with an `Array`/`Map`/`Set` field the buffer leaks; for a live external child the
   `icnt` stays too high → it will never be freed.
4. **Incomplete write barrier**: `mark_push` is called only from `cune_link_field`.
   `cune_retain` (local variables, arguments, temporaries) and storing into local
   slots during an active Mark/Reclaim phase do not mark the object → a UAF is possible in the
   exact interleaving of sweep steps.
5. **`Map` stores values as raw bytes** (`cune_map_set_raw/get_raw`, `Vec<u8>`) without
   retain/release: `Map<str, Class>`, `Map<str, [int]>`, nested `Map`s can leave
   dangling pointers/leaks on overwrite/remove/free.
6. **`STR_POOL` is unbounded**: mark/reset only around pure `print(...)` expressions;
   all other temporary strings (loops, parsing, concatenation) live until the end of the thread.
7. **Thread shutdown**: `cune_heap_shutdown` just clears `slab`/`descs` without
   drop-freeing live objects; with frequent `spawn`/`join`, Rust allocations may leak
   (collection buffers, etc.) until the end of the process.
8. **Housekeeping:** `icnt` is 30 bits → `icnt overflow` panic instead of saturation;
   slab pages are not returned to the OS until the thread finishes; large objects bypass the slab.

## Work plan (by priority)

### 0. Verification after the subagent
- Wait for `Set<float>/<Class>`, run `runtime build --release`, `compiler cargo test`,
  `cune cargo test`, release builds, smoke on `examples/*.cn`.
- Commit the state to git (a baseline for the memory improvements).

### 1. Stress tests and measurements (before changes)
Add e2e ASan/LSan tests and measurements (time + peak RSS):
- 10k/100k acyclic `new`/scope-exit — linearity.
- A cycle through a `[Node]`, `Map<str, Node>`, `Set<Node>` field → `gc.sweep()` → `gc.live()==0`, LSan.
- An unreachable cycle with an `Array`/`Map` field + a live external child: LSan, no stuck `icnt`.
- `let x = root.child` during an active sweep (many allocations in a loop) under ASan.
- `Map<str, Class>`: set/overwrite/get/remove, freeing objects, LSan.
- A loop concatenating strings outside `print` (check memory growth; for now just record the fact).
- A `spawn` thread creates objects/collections and finishes; repeat N times; TSan/ASan.

### 2. Fixes
1. **O(1) removal from the heap**: `HashMap<usize, usize>` ptr→slot index + a back-index
   in the slot (or a separate `slots` without linear search).
2. **Integrate collections into the ownership graph**:
   - Option A (target): make `CuneArr`/`CuneMap`/`CuneSet` heap objects with
     `visit`/`drop` descriptors and `icnt` edges; `cune_link/unlink` for collection elements;
     then cycles through collections are collected normally.
   - Option B (quick): at minimum trace collection fields in `Class_visit`,
     add `icnt` accounting for class elements of collections, and free buffers during sweep.
     Choose after the stress tests, without breaking the existing collection tests.
3. **Correct sweep finalization**: for unreachable objects call `drop`/unlink
   (with protection against double free and recursion), decrement children's `icnt`; only
   then return the memory to the slab.
4. **Barrier on `cune_retain`/local roots** during the active phase: mark them gray
   (or a SATB approach) — close the UAF window.
5. **Value ownership in `Map`**: typed retain/release on set/get/remove/free
   (a "value contains a pointer" flag / type descriptor), or temporarily an explicit ban in sema on
   non-scalar values with a clear error.
6. **String memory**: scope/loop mark-reset for temporary strings known not to escape,
   or RC strings; the goal is flat memory in parsing/concatenation loops.
7. **Thread shutdown with `drop`** of live objects (or explicit cleanup) and statistics counters
   (`gc.live`, `gc.stats` if needed).
8. **`icnt` overflow**: saturation + marking as a "permanent root" instead of a panic.

### 3. Checking the result
- All old + new tests under ASan/LSan, TSan for channels/threads.
- Benchmarks before/after (time, peak RSS), examples `examples/*.cn`.
- Update `README.md`/`NOTES.md` with real numbers and an honest list of the remaining
  limitations; commits to git in stages.
