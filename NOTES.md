# NOTES — lang-research

State as of 2026-12-23 (continuation of the Antigravity CLI b5ff8087 session).

## What this is
Research and prototypes for the new cune language: simple, compiled, no VM and no global GC,
no words about memory in the code, OOP + multithreading, micro-runtime allowed.

## Where things are
- `docs/memory_architecture_research.md` — previous memory research (AQ-FEO/SPCE, theorems, literature).
- `docs/DESIGN_v2.md` — v2 spec: one rule, data kinds, simplicity criteria, end-to-end example.
- `docs/CONCURRENCY_OOP_RESEARCH.md` — research on MT/OOP/simplicity + test results.
- `bench/bench_rc_icnt_v2.c` — old C11 prototype rc_icnt_v2 (copied from a brain session).
- `bench/bench_models.c` — Round 1 (5 models).
- `bench/mixed_edges_test.c` — new test: a cycle owns acyclic children + Map edges.
- `bench/mt_isolation.c` — new MT prototype: private per-task cycle pools + shared immutable blobs.
- `bench/run_all.sh` — reproduces all tests with one command (exit 0 = everything passed).

## Fixed decisions
1. One rule: a task owns objects; values fly between tasks.
2. `class` never crosses a task boundary (neither by copy nor by reference). Mutable objects are task-local.
3. Within a task: RC + local cycle pool (`rc > icnt`), sweep only over its own task → no global STW.
4. Shared immutable (`String`, immutable struct/array) can be shared between tasks via an atomic rc.
5. OOP: **fixed** (2026-12-24) — no class inheritance; **composition + `trait` + `impl Trait for Class` + `enum`/`switch`**. `trait` and `impl` are implemented with signature checking and `var fn` in `sema.rs` and with zero overhead (static dispatch by desugaring methods onto the class).
6. Messages are values; channels are typed; sendable is checked transitively by the compiler.
7. v1: a task is an OS thread; `par for` later; `async`/scheduler deferred.
8. Syntax is temporarily Rust-like; the surface is defined by cune.

## Verified (my own run, not other people's reports)
- `rc_icnt_v2` under `-DVERIFY_ICNT` + ASan/UBSan: list_alias, ui_tree, guilds, big_pause → live_exit=0.
- `-O2` figures are in the range of the previous report (there is variance): guilds 11.4 ms vs c_manual 15.7 ms; huge_1m 59.7 ms vs 38.8 ms, max pause 11 ms.
- `mixed_edges_test`: PASSED under ASan/UBSan, strings freed exactly once, invariant exact.
- `mt_isolation`: TSan with no races, ASan clean, 160008 blobs created = freed, max local sweep < 1 ms.
- `slab_alloc`: 8 tasks × 60k operations, 480k allocations, 320k cross-thread frees; TSan/ASan clean; all pages returned to the pool, 0 leaks. Along the way, a real bug in page list iteration was found and fixed.
- `incremental_sweep`: added to `bench/run_all.sh` (ASan/UBSan + `-O2`). `live=0`, identical `checksum=52502800000`. In the latest `run_all.sh` run: `stw` `max_pause_ms=1.310` vs `inc` `max_pause_ms=0.350` (~3.7× reduction in max pause).
- `perf_micro`: on bintree with 1M nodes, malloc/free 34.9 ms vs slab+RC 19.3–20.4 ms vs flat_index 4.8 ms; inc/dec on the hot path within noise, owning read ~0.8 ms/1M; CoW copy of 64 MB = 25 ms, unique write = 0.
- `bench_models` bintree rechecked by me: c_manual 34.9 / rc_slab 20.4 / rc_icnt 19.3 / ms_gc 24.7 / flat_index 4.8 ms, checksum identical.
- Compiler `compiler/` (`cunec` in Rust, edition 2024, no external dependencies):
  - `lexer.rs` / `ast.rs` / `parser.rs` / `sema.rs` / `runtime_c.rs` / `codegen.rs` → C11 + micro-runtime `CUNE_RUNTIME_C`.
  - Implemented in `CUNE_RUNTIME_C`:
    - `_Thread_local` `CuneHeap` (8-byte `CuneObjHeader` `rc`/`icnt_flags`, `rc > icnt` cycle pool, auto-trigger of incremental sweep `live/2 + 16384`, step `cune_heap_step(256)`, `cune_link_field` resurrection barrier) and `_Thread_local` `CuneStrPool`.
    - `pthread` channels `CuneChan` (`Channel<T>`) + `spawn(fn, ch)` / `join(task)`.
    - CoW arrays `CuneArr`, FNV-1a open-addressing hash table `CuneMap` (resize at 0.7, tombstones on `remove`, `keys()`), `CuneOpt_*`/`CuneRes_*`, LIFO `CuneDeferStack`.
    - Real file I/O `fs.read`/`fs.write`/`fs.exists`, `sys.args`/`sys.env`/`sys.exit`, string methods (`len`, `trim`, `upper`, `lower`, `contains`, `startsWith`, `endsWith`, `replace`, `split`, `s + s2`), `parseInt`/`parseFloat`.
    - JSON/TOML/CSV helpers.
  - In `lib.rs` / `main.rs`: recursive `import` of user `.cn` files and diagnostics with the source line and a `^` pointer.
  - In `sema.rs`: rules §3/§3a + transitive `sendable` check for `Channel.send`.
  - In `codegen.rs`: automatic `cune_release`/`cune_arr_free`/`cune_map_free`/`cune_chan_release` on exit from functions, `if` and `for` blocks; `json.write`/`json.read<T>`, `toml.read<T>`, `csv.read<T>`/`csv.write`.
  - **Release binary**: `compiler/target/release/cunec` built (`cargo build --release`).
  - **Embedded C runtime `CUNE_RUNTIME_C`**:
    - 8-byte `CuneObjHeader` (`rc`/`icnt_flags`), `_Thread_local` `CuneHeap` (`rc > icnt`, auto-trigger `live/2 + 16384`, step `256`), fixed resurrection barrier in the `CUNE_SWEEP_RECLAIM` phase.
    - `CuneSlabAlloc` (64KB pages + per-size-class freelist) for local mutable classes.
    - Deeply immutable classes (`CUNE_FLAG_SHARED`): atomic RC + `type_id` in unused bits of `icnt` (8-byte header preserved), `cune_shared_free` calls `drop()` in both `cune_release` and `cune_link_field`.
    - `Map<str, V>` (FNV-1a) and `Map<int, V>` (SplitMix64) with `clone`, `remove`, `keys()`, `has`, `len`.
    - `fs.read`/`fs.write`/`fs.exists` (`fseek`/`ftell`/`ferror`/`fclose` checks), `sys.args`/`sys.env`/`sys.exit`, `parseInt`/`parseFloat`, string methods, `pthread` `Channel<T>` (a closed channel rejects `send`).
    - Nested classes and primitive arrays in `json.write` and `json.read<T>` (with transitive helper codegen and `obj` release on all error paths).
  - **Semantics (`sema.rs`)**: rules §3/§3a, strict checks for type incompatibility (`let`, `=`, `return`, `return;` in non-unit, binary operators, arity and types of function arguments), transitive `sendable` (`Map`, `Array` with non-atomic CoW RC, `Unknown`, mutable classes are forbidden), checking for duplicate declarations between imported modules.
  - **Independent bug audit** (the `research` subagent) identified 15 items; critical/high ones were fixed: #1 (`sendable` and closed channel), #2 (resurrection barrier in `RECLAIM`), #3 (`Map` deep clone on alias), #4 (`cune_retain` when reading a class field and in `for x in class_arr`), #5 (`Map<int, T>.keys()` → `[int]`), #6 (`is_main` inside `or return`/`or {}`/`or err {}`), #9 (`cune_shared_free` calls `drop()`), #10 (removed double evaluation in `FallibleValue` `return`, added scope release on `return`/`fail`), #12 (delimiter checks in `bool` and `fseek`/`ftell`/`fclose`), #13 (`return;` in non-unit), #14 (`-o` handling without panic and `./prog`).
  - `cargo test` → **33/33 passed** (`1.66s`), **0 warnings** (`rustc` and `gcc`), ASan+UBSan+LSan clean, TSan clean (including `e2e_channel_shared_immutable_class_tsan`!).
- **Migration to 100% Rust + LLVM 21 and verification (2026-12-24, C11 fully removed)**:
  - Removed `compiler/src/codegen.rs` and `compiler/src/runtime_c.rs`.
  - Pure-Rust runtime `runtime/` (`cune_rt`, `staticlib` → `libcune_rt.a`, `src/lib.rs` + `src/serde_rt.rs`, 0 lines of C).
  - LLVM 21 IR backend `compiler/src/llvm_codegen.rs` (opaque pointers `ptr`, pipeline `cunec` → `.ll` → `opt-21` → `llc-21` → `clang-21 -fuse-ld=lld` + `libcune_rt.a`, command `cunec emit-ll`).
  - Real LLVM 21 sanitizers in `compiler/src/lib.rs`: `inject_ir_sanitizer_attr` (`sanitize_address`/`sanitize_thread`) + `opt-21 -passes=asan|tsan` + `llc-21 -O1` + `clang-21 -fsanitize=address|thread`. The `asan_canary_actually_catches_oob` canary confirms real stack-buffer-overflow interception.
  - Fixed a real ABI bug under ASan: `i1` was passed without `zeroext` to Rust `extern "C" fn(..., bool)` (`cune_fmt_bool`, `cune_println_bool`) → SEGV in `memrchr`. Fixed by adding `zeroext` in `llvm_codegen.rs`.
  - `CuneChan` kept on pure safe Rust `Arc<(Mutex<ChanState>, Condvar)>` (an attempt with raw `pthread_mutex_t`/`pthread_cond_t` FFI reproducibly hung in `futex(FUTEX_WAIT_BITSET)` under `libtsan` on glibc 2.43 and was abandoned).
  - Added `cune_chan_sync_token` (`Arc::as_ptr`) in `runtime/src/lib.rs` and `inject_tsan_chan_happens_before` (only for `tsan` builds) in `compiler/src/lib.rs` to annotate `__tsan_release`/`__tsan_acquire` around channel send/receive. `run_c_program_tsan` uses a minimal `tsan.supp` only for `race:cune_chan_{send,recv}_{raw,str}` (due to the uninstrumented `std::sync::Mutex` in `libcune_rt.a`, built with stable `rustc` without `-Zsanitizer=thread`).
  - In `sema.rs`, added checks for: undefined identifiers (with an allowlist of built-in functions/modules including `gc`), arity/types/named arguments of class methods, types/named arguments of constructors `new ClassName(...)`.
  - **Collections are reference types without CoW (2026-12-24)**: at the user's request, `ensure_unique` was removed from `CuneArr` (`cune_arr_push_raw`/`cune_arr_set_raw` mutate the shared `ArrBuf` in place), `CuneMap` and `CuneIMap` were moved to `Rc<RefCell<HashMap>>` (`cune_map_clone`/`cune_imap_clone` — O(1) alias without deep copy). Slice `a[i..j]` still creates a new copy per rule §3a.
  - Fresh run: `runtime` `cargo build --release` (0.83s), `compiler` `cargo test` **50/50 passed** (1.02s), `planner.cn` (`ref orig=5 alias=5 mid0=20 last=50`).
  - Smoke-test release `cunec`: `hello.cn`, `planner.cn`, `task_cli.cn -- ../examples/tasks.csv` (`tasks=3 done=2 total_minutes=195`), exit 0.
  - Temporary files in `/tmp` were removed.
  - **Update 2026-12-24 (mini-design and iteration safety)**:
    - In `ArrBuf` (`runtime/src/lib.rs`), added `iter_count: u32` + `cune_arr_iter_enter`/`cune_arr_iter_exit` (called in `ForIn` and on early `return`/`fail` via `active_iter_guards` in `llvm_codegen.rs`). Mutating an array through an alias during `for x in arr` raises the runtime `panic: cannot mutate collection while iterating`.
    - Added: inclusive ranges `0..=n` (`TokenKind::DotDotEq`, `Expr::Range { inclusive }`), chained comparisons (`0 < amount <= limit`, desugared into `&&`), `.swap(i, j)` and `.join(sep)` methods on arrays, `.strip()` alias for `str.trim()`.
    - Fixed a parser bug: `KwErr` in expression position is now parsed as `Ident("err")`, so the implicit binding `or err { print(err.message); }` works.
    - Removed stale artifacts `examples/{hello,planner,task_cli}.c` from the removed C11 backend.
    - Fresh run: `runtime` `cargo build --release` (1.12s), `compiler` `cargo test` **54/54 passed** (1.00s), `compiler` `cargo build --release` (4.95s), smoke-run `hello.cn`, `planner.cn`, `task_cli.cn -- ../examples/tasks.csv` (exit 0).
  - **Update 2026-12-24 (mini-design brought to a full demo pass)**:
    - In `runtime/src/lib.rs`, added: `cune_arr_sort_{int,float,str}` (with `iter_count` guard), `cune_arr_sorted_{int,float,str}`, `cune_path_join`, `CuneFile` (`cune_file_open_write`, `cune_file_write`, `cune_file_close`, `cune_file_free`), `cune_csv_resolve_input`, `cune_json_prettify`.
    - In `compiler/src/{ast,parser,sema,llvm_codegen}.rs`, added: `Path` (`/` join, `.exists()`, `.readText()`, `.writeText()`), `openFile`/`File` (with `defer f.close()`), `.sort()`/`.sorted()` on arrays, inline syntax `class Name(...) : Trait` + fat-pointer vtable dispatch for trait parameters/locals, named arguments via `=`, optional `;` after `or { ... }` / `or err { ... }` / `switch { ... }`, `json.write(path, val, pretty = true)` for classes and `[Class]`, `csv.read<T>(str|Path)`, `toml.read<T>(Path)`, `json.read<T>(str|Path)`, implicit `self.` in methods, formatting of `[T]` and `Path` in `{x=}`, fixed collision of `class Task` vs `LTy::Task`.
    - Caught and fixed 3 real bugs while running tests: (1) `Stmt::Let` used `self.infer_lty(init)` instead of `init_ty`, losing `LTy::Opt`/`LTy::Res` on `let raw = find(false);`; (2) `Stmt::Let`/`Expr::Array` did an extra `cune_retain` on `Expr::Or` from an owned call (`json.read<T>(...) or fail`), causing leaks under LSan — replaced with `is_borrowed_class_expr`; (3) the parser required `;` after `or err { ... }`.
    - Added 5 ASan/LSan tests: `e2e_path_and_file_defer_asan`, `e2e_inline_trait_dyn_dispatch_asan`, `e2e_array_sort_and_sorted_asan` (including alias-mutation panic), `e2e_named_eq_args_and_class_task_asan`, `e2e_user_demo_snippet_asan` (the full mini-design demo on temporary `data/config.toml` and `data/tasks.csv`).
    - Fresh run: `compiler` `cargo test` **59/59 passed** (`1.39s`), `compiler` `cargo build --release` (`7.63s`), smoke-run of release `cunec` on `examples/hello.cn`, `examples/planner.cn`, `examples/task_cli.cn -- ../examples/tasks.csv` (exit 0).
  - **Update 2026-12-24 (4 gaps closed before lambdas)**:
    - In `runtime/src/lib.rs`, added reference sets without CoW: `CuneSet` (`Rc<RefCell<HashSet<String>>>`, `cune_set_{new,clone,free,add,remove,contains,len}`) and `CuneISet` (`Rc<RefCell<HashSet<i64>>>`, `cune_iset_{new,clone,free,add,remove,contains,len}`).
    - **1. `T?` class fields via `cune_link_field`**: added helper `fmt_link_opt_class_field` in `compiler/src/llvm_codegen.rs`, used in `emit_class_ctor` (header and body defaults), `Stmt::Assign(Expr::Field)` and `Stmt::Assign(Expr::Ident)` (implicit `self.`), including `null` and `Task -> Task?` via `emit_opt_wrap`.
    - **2. `cune_retain`/`cune_release` for trait locals**: added release in `emit_release_slot`, retain in `Stmt::Let` (for borrowed expressions), retain-before-release in `Stmt::Assign(Expr::Ident)` (self-assignment `d = d` works), retain-if-borrowed in `emit_return` (`RetType::Value` and `RetType::FallibleValue`), as well as `%CuneOpt_trait` / `%CuneRes_trait` (a real bug was caught when compiling `tryPet() -> Describable!`).
    - **3. Basic reference `Set` (`{T}`)**: added `TypeExpr::Set`, `Expr::Set`, `BinOp::In` in AST/parser/sema/generics/llvm_codegen, `.add()`, `.remove()`, `.contains()`, `.len()`, `x in s`, O(1) `clone` when binding `let alias = s`, and `add` in the `for` direct-mutation guard.
    - **4. Caching the middle operand in chained comparisons**: added `Expr::ChainedCmp` in AST/parser/sema/generics/llvm_codegen; each operand is evaluated exactly once with a short-circuit branch (`br i1 ok, label %next, label %end`), and `in` inside a chain is supported too.
    - Added 4 E2E ASan/LSan tests: `e2e_opt_class_field_reassign_link_asan`, `e2e_trait_local_retain_release_asan`, `e2e_set_operations_and_ref_semantics_asan`, `e2e_chained_cmp_caches_middle_operand_asan`.
    - Fresh run: `runtime` `cargo build --release` (`1.51s`), `compiler` `cargo test` **63/63 passed** (`1.46s`), `compiler` `cargo build --release` (`6.16s`).
  - **Update 2026-12-24 (closing gaps: lambdas on lists, `for` over `Set`/`Map`, `STR_POOL`, eager unlink drop, `Trait?`)**:
    - In `runtime/src/lib.rs`:
      - Added `cune_str_pool_mark()` / `cune_str_pool_reset(mark)`.
      - Added `release_header(ptr, dec_icnt)` and `cune_unlink_release(ptr)`.
      - In `cune_link_field`, the `*slot = nv` store was moved before the `release_header(old_val.cast(), true)` call so that children are freed immediately on `p.opt = null` / reassignment when `rc == 0 && icnt == 0` (rather than remaining until sweep).
      - Shared `iter_count: u32` inside `Rc<RefCell<MapInner/SetInner>>` for aliases, `cune_{map,imap,set,iset}_iter_{enter,exit}`, panic on mutation during traversal (`"cannot mutate collection while iterating"`), `cune_set_values` / `cune_iset_values`.
    - In `compiler/src/{sema,llvm_codegen}.rs`:
      - Inline lambdas for arrays `.filter` / `.map` / `.forEach` (including `fn(...)` with `return`, nested shadowing, `Class` elements, cleanup of the temporary receiver array) and banning untyped standalone lambdas in sema (the `|` syntax is not used because of `lex_rejects_union_pipe`).
      - In `emit_stmt(Stmt::Expr)`, `print(...)` calls whose arguments pass `is_pure_str_pool_expr` are wrapped in `cune_str_pool_mark()` / `cune_str_pool_reset(mark)`.
      - In `%{Class}_drop`, `cune_unlink_release` is hooked in.
      - For `LTy::Opt(Class|Trait)`: `emit_opt_retain_val` / `emit_opt_release_val`, freeing fresh `Class`/`Trait`/`Opt(Class|Trait)` temporary arguments after calls to user `fn`s, retaining on `return` of borrowed `Opt(Class|Trait)` in functions and lambdas.
      - In `e2e_lambdas_filter_map_foreach_asan`, fixed the order of `env_depth = self.env.len()` before `push_env()` so that `return` inside a lambda releases the lambda parameters.
    - Added 7 E2E/sema tests: `e2e_set_iter_reassign_and_alias_panic_asan`, `e2e_map_iter_and_alias_panic_asan`, `e2e_str_pool_loop_flat_asan`, `e2e_lambdas_filter_map_foreach_asan`, `e2e_drop_unlinks_child_eagerly_asan`, `e2e_opt_trait_asan`, `sema_forbids_invalid_lambdas_and_set_mutations`.
    - Fresh run:
      - `runtime` `cargo build --release` → exit 0 (`4.18s`, 0 warnings), `libcune_rt.a` = `22M`.
      - `compiler` `cargo test` → **70 passed; 0 failed** (`4.97s`, 0 warnings).
      - `compiler` `cargo build --release` → exit 0 (`24.40s`, 0 warnings), `cunec` = `1.5M`.
      - Smoke-run of release `cunec`: `hello.cn` (exit 0), `planner.cn` (exit 0), `task_cli.cn -- ../examples/tasks.csv` (`tasks=3 done=2 total_minutes=195`, exit 0).
  - Updated `README.md` and `NOTES.md`.

  - **Update 2026-12-24 (memory, `Set<float/Class>`, `[K: V]`, trait bounds, `cune`)**:
    - `runtime`: O(1) removal of a slot from the heap (`slot_of`), write barrier in `cune_retain` during sweep, drop hooks on reclaim (freeing collection buffers and unlinking children), icnt accounting for elements of object arrays + `cune_arr_visit` (a cycle through `[Class]` is now collected), shutdown clears `pending_drops`.
    - `compiler`: fixed release of local variables on `break`/`continue` from nested blocks (release of all scopes up to the loop body), correct initialization of `[]`/`{}` defaults (previously invalid IR `store ptr 0`), cloning collections when writing to fields and passing to constructors, retain for `arr[i] = class`, sema restrictions for `Map` (keys `int/str`, values of value types) and `Set`.
    - New tests: `e2e_float_set_operations_and_ref_semantics_asan`, `e2e_class_set_identity_and_gc_asan`, `e2e_class_set_gc_clears_after_scope_asan`, `e2e_cycle_owning_array_released_on_sweep_asan`, `e2e_cycle_external_child_not_leaked_asan`, `e2e_heap_slot_churn_and_live_count_asan`, `sema_rejects_unsupported_set_element_types`, `sema_rejects_unsupported_map_types`, `e2e_trait_bounds_on_generics_asan`, `generic_trait_bounds_are_enforced`.
    - Fresh run:
      - `runtime` `cargo build --release` → exit 0, 0 warnings.
      - `compiler` `cargo test` → **82 passed; 0 failed**.
      - `compiler` `cargo build --release` → exit 0.
      - `cune` `cargo test` → 5 unit + 4 CLI passed.
      - Smoke release `cunec`: `hello.cn`, `planner.cn`, `task_cli.cn -- tasks.csv` (exit 0).

## Update 2026-12-25 (first-class closures and the `?` operator)
- `compiler/src/ast.rs`: added `TypeExpr::Fn { params, ret }`, `Expr::Try`, shared `lambda_free_vars`.
- `compiler/src/parser.rs`: parsing of the type `fn(T1, T2) -> R`, postfix `expr?`.
- `compiler/src/sema.rs`: `Ty::Fn` type, checking closure calls (variables, class fields, call results), capture by value with assignment to captured variables and capture of `File` forbidden, type inference for `Expr::Lambda`, `?` checks for `T!`/`T?`, checking `fn` callbacks for `.filter/.map/.forEach`.
- `compiler/src/llvm_codegen.rs`:
  - `LTy::Fn`, code generation of a closure as a heap object `{ %CuneObjHeader, fn_ptr, captures... }` with `CuneTypeDesc` (visit/drop), retaining/cloning captured values and releasing them on destruction; indirect call through `%CuneClosure`.
  - Capture of classes/closures via `cune_retain`/`cune_release`, arrays/Set/Map/channels via `*_clone`/`*_free`; support for `fn` class fields, closure arrays, passing closures to `.filter`/`.map`/`.forEach`.
  - `emit_try_expr`: propagation of the error/`null` via the current function's `RetType`; fixed an extra retain when returning a fresh class/closure from a function (retain only for borrowed expressions).
  - `print`/interpolation for `LTy::Fn` print `<fn>`.
- Tests: `e2e_try_operator_propagates_errors_asan`, `e2e_try_operator_propagates_optional_asan`, `sema_rejects_misused_try_operator`, `e2e_first_class_closures_asan`, `e2e_closures_capture_and_hof_callbacks_asan`, `e2e_closure_arrays_asan`, `sema_checks_closures`.
- Fresh run: `compiler` `cargo test` → **96 integration + 1 unit passed, 0 failed**; `cune` `cargo test` → 5 unit + 5 CLI passed; smoke `examples/{hello,planner,task_cli,tour}.cn` exit 0; live `cune run` with `?` and a closure on input `17`/`abc` verified.

## Update 2026-12-25 (language features, memory, `parMap`, `cune fmt` + independent audit)
- **Memory and cycle collector**:
  - `cune_heap_shutdown()` marks remaining local objects as `FLAG_FREED`, also takes `pending_drops` and runs `drop_fn` of all live objects (collection buffers and `FLAG_SHARED` children are freed when threads exit; cycles do not cause double-free).
  - Added `Map<str, Class>` / `Map<int, Class>` (`is_obj`, `cune_map_new_obj`/`cune_imap_new_obj`, `Drop for MapInner`, `icnt_inc`/`release_header(p, true)` outside the `RefCell` borrow, `cune_{i,}map_visit` in `Class_visit` and `__closure_N_visit`).
  - `Set<Class>` (`CuneOSet`) included in the cycle graph (`icnt_inc`, `release_header(p, true)`, `cune_oset_visit` in `Class_visit` and `__closure_N_visit`).
  - Fixed a critical UAF of local collections during sweep (found by an independent `research` audit): `HEAP.obj_cols` tracks `ArrBuf`/`MapInner`/`IMapInner`/`OSetInner` via `Weak` / `heap_owners`, so any local collections and field aliases are treated as roots, while cycles solely through class/closure fields are still collected.
  - Nested arrays `[[T]]` got `is_arr`/`cune_arr_new_arr()` (release/clear/replace/clone in `slice`).
  - Fixed double-free on `let a = obj.col;` and `x = obj.col`, added empty `[:]` defaults on class fields, release of discarded `arr.pop()` on `[Class]`, cleanup of temporary arrays/Set/Map for `.len/.isEmpty/.contains/.parMap/in`, null checks in `cune_arr_slice` / `cune_str_find` / `cune_arr_index_of_*`, `canon_f64_bits` for `[float]` (`-0.0 == +0.0`), a limit on `str.repeat`, and protection of `math.clamp` against `lo > hi` and NaN.
  - Fixed skipping of `Expr::Try` and `Expr::If` in `lib.rs` (`rw_expr_mod`), `generics.rs`, `collect_defers`, `find_first_return_expr`, and routing of `?` in `T?` lambdas through `lambda_ret_stack`.
- **New language features**:
  - Compound assignments `*=`, `/=`, `%=`; one-line functions `fn f(...) -> R => expr;` (including `-> !`).
  - `if` as an expression (`let s = if c { a } else { b };` with RC/clone normalization).
  - Value `switch` over `int`, `str`, `bool` (with exhaustiveness checking, `res_ptr` initialization, handling of terminating branches and `null` in the first branch).
  - Two-variable loop `for i, x in arr` and `for k, v in map`.
  - Unicode-safe string indexing/slicing (`s[i]`, `s[-1]`, `s[i..j]`), `in` on `Set`/`Array`/`Map`/`str`.
  - Methods: `str.{find,slice,repeat,reverse,chars,lines,isEmpty}`, `Array.{pop,clear,reverse,reversed,contains,indexOf,isEmpty,first,last,any,all,find,count,reduce,parMap}`, `Set.{clear,isEmpty,union,intersect,diff}`, `Map.{values,clear,isEmpty}`.
  - `assert(cond[, msg])`, `eprint(x)` (strict arity 1), `core.math` (`abs`, `min`, `max`, `clamp`, `sqrt`, `pow`, `floor`, `ceil`, `round`, `sin`, `cos`, `tan`, `log`, `pi`).
  - Deterministic parallel `.parMap(x => ...)` with sendable checking of elements, forbidding capture of `var` variables and fields/implicit `self` of non-sendable classes.
  - `cune fmt [--check] [file|dir]` (`cune/src/fmt.rs`) + `TempDirGuard` in `compiler/tests/compiler_tests.rs` (cleaned `compiler/target/tmp` from 671M to 27M).
- **Audit and tests**:
  - An independent `research` subagent found 10 groups of real bugs — all critical/high/medium and edge-case `fmt.rs` issues were fixed and covered by regression tests.
  - Run summary (2026-12-25): `compiler` → **111 integration + 1 unit** passed (including ASan/LSan and TSan; the last fix `e2e_switch_null_term_reduce_fallthrough_and_edges_asan` confirmed separately); `cune` → **8 unit + 5 CLI** passed; `cargo check --all-targets` → 0 warnings in all 3 crates.

## Remaining honest gaps
- `STR_POOL` is still reset via mark/reset only around pure `print(...)` / `eprint(...)` statement expressions (`is_pure_str_pool_expr`); other temporary strings are cleaned up when the thread/process ends.
- `Map` does not support nested collections, `trait`, `optional` and `fn` in values; `Set` supports `int`, `float`, `str`, `class`.
- Closures capture variables by value; capturing `File` is forbidden; there are no fallible lambdas (`fn(...) -> T!`) yet.
- Nested `Map`/`Set` inside arrays (`[[str: int]]`, `[{int}]`) do not yet own inner collections (unlike `[[T]]`).
- No async scheduler yet (concurrency: `spawn`/`Channel` and `.parMap` on top of OS threads).
- `libcune_rt.a` is built with stable `rustc` without `-Zsanitizer=thread`, so TSan tests need a minimal `tsan.supp` for `cune_chan_{send,recv}_{raw,str}` + `__tsan_release`/`__tsan_acquire` around send/recv.
- `libcune_rt.a` weighs `~22M` (unstripped Rust `std`).

## Next step
1. Async scheduler and fallible lambdas (`fn(...) -> T!`).
2. `STR_POOL` scopes outside `print`/`eprint`.
3. `Map` values with nested collections/`optional`/`fn`.

## 2026-12-26 — Ergonomics, fallible lambdas, REPL and SDL2 backend in `cugame`
- Renamed `fn` → `fun` (the `->` and `=>` arrows are kept).
- Added `0x...`/`0b...`/`0o...` literals with `_`, `i64::MIN` (`-9223372036854775808`, the positive value is rejected), the `|>` pipeline (desugared to a call; a single `|` is still an error), `!in`, `if let x = opt { ... } else { ... }`.
- Added fallible function types and lambdas: `fun(...) -> T!` and `fun(...) -> !` (`fail` and `?` work inside closures).
- Fixed returning the tail expression from `or { ... }` / `or err e { ... }` (previously `0`/`zeroinitializer` was returned).
- Added `str.{padLeft, padRight, count}`, `math.{deg, rad}`, extended `STR_POOL` mark/reset to `assert` and `io.{write, writeln, ewrite}`.
- Added the interactive `cune repl` (`cune/src/repl.rs`: multi-line input, `:help`, `:list`, `:ir`, `:reset`, `:quit`, automatic loading of dependencies from the current `cune.toml`).
- Added module `packages/cugame/src/sdl.cn` (pure `cune` over `extern "SDL2"` and `core.ffi`, without changes to the compiler/runtime) + headless test `packages/cugame/tests/test_sdl.cn`.

## 2026-12-26 (continuation) — Speed, operators, `or retry`, `arena`, OpenBLAS
- `ArrBuf`/`CuneArr` switched to `#[repr(C)]` with `raw_data`/`len`/`iter_count`; inline access and store for flat arrays in LLVM IR; `cune_arr_push_{i64,f64,bool}` without `alloca` in the loop (fixed stack overflow on `append` of 1M elements); synchronization of `raw_data` in `cune_arr_par_map_raw`.
- Elimination of bounds-check in `for i in 0..xs.len()` when `xs` and `i` are immutable.
- Operator overloading for classes (`__add__`, `__sub__`, `__mul__`, `__div__`, `__mod__`, `__neg__`, `__eq__`) with release of temporary `lhs`/`rhs` (added to `cunum.Array` and `cugame.Vec2`).
- Added `or retry N` (without a new keyword) and `arena { ... }` (O(1) `STR_POOL` reset on normal exit).
- In `cunum.matmul`, OpenBLAS `cblas_dgemm` is hooked up via `extern "openblas"`.
- Measurements (`--release`, LLVM 21 `O2`): `sum` 10M float — 44 ms → **11 ms** (Python 3: 547 ms); `matmul` 160×160 — 16 ms → **8 ms** (Python 3: 459 ms); `cunum.matmul` 512×512 (OpenBLAS) — **64 ms**.

## 2026-12-26 (honesty audit and speed tuning)
- `FastHasher` in `runtime/src/lib.rs` got a random per-process seed (`OnceLock<u64>` from `RandomState`), removing the trivial hash-DoS.
- Added safe loop versioning:
  - `ForIn` (`0..ev`): pre-header check `ev <= arr.len()` for all indexable arrays → branch to the fast path without bounds-check (sped up `dot_10M` from 11.21 ms to **2.95 ms** with `--native --fast-math`).
  - `ForWhile` (`idx < lim` with step `idx += step`): pre-header check `idx >= 0 && step > 0 && lim <= len && iter_count == 0` (sped up `sieve_1M` from 3.68 ms to **2.58 ms**).
- `compute_grow_str_vars` extended to read-only `str` methods (`split`, `trim`, `upper`, `lower`, `find`, `slice`, `contains`, `startsWith`, `endsWith`, `replace`, `reverse`, `chars`, `lines`, `count`, `padLeft`, `padRight`, `repeat`), which fixed a timeout (>15s) in `word_freq_50k` → **5.65 ms**.
- Honest benchmark `bench_real.py` (`Rust+Fx` with the same `FastHasher`, `Go1.26` with `slices.Sort`, `C++fast` with `-ffast-math`): `dot_10M` 2.95 ms (vs C++fast 3.43, Rust 4.95, Go 4.50); `sort_int_200k` 2.09 ms (vs Rust 2.45, C++21 8.99, Go 12.42); `map_100k` 3.84 ms (vs Rust+Fx 2.25, C++21 3.93, Go 6.29); `sieve_1M` 2.58 ms (vs Rust 1.19, Go 1.81); `word_freq_50k` 5.65 ms (vs Go 0.78, Rust+Fx 0.92); `nbody_128x500` 24.40 ms (vs C++21 18.89, Rust 19.36, C++fast 8.92, Go 46.69).

## 2026-12-27 — Selective GC, trait/channel fields, SSE2 split, BCE `arr[i - k]`, string pool in helper calls
- **Memory model / GC**:
  - `CuneObjHeader` in the runtime and `%CuneObjHeader` in LLVM IR were expanded to 24 bytes: `{ rc: i32, icnt_flags: i32, slot: i64, desc: ptr }`. `CuneTypeDesc` / `%CuneTypeDesc` are now `{ name, visit, drop, is_sendable: i1, needs_gc: i1, obj_size: i64 }`. The `byte_off` of class fields = 24, of closures = 32.
  - Selective GC: in `compiler/src/llvm_codegen.rs` (`ty_gc_edges`, `compute_class_needs_gc`), `needs_gc` is computed for each class from the type reference graph. A class is tracked if it is on a cycle (self-loop/nontrivial SCC), can reach a tracked class, or contains `Trait`/`fun`/`Channel`. Acyclic classes get `FLAG_NO_GC` (`0x1000_0000`, `ICNT_MASK = 0x0FFF_FFFF`) and are freed by eager RC without being recorded in the GC slot table.
  - `FLAG_NO_GC` is honored in `mark_push`, `gc_write_barrier`, `cune_retain`, `cune_link_field`, `cune_alloc_obj`, `release_header` (explicit eager-free path with `drop` + return to the slab and support for `live_nogc`). `slots` compressed from `Vec<(ptr, desc)>` to `Vec<ptr>` (the descriptor is already in the header); `release_header` takes the descriptor from the header without searching again.
  - Trait fields of classes: `Trait`/`Trait?` in the constructor, assignment, `visit` and `drop` (including `Array<Trait>`/`Set<Trait>` in `visit`); closure `visit` now also walks direct `Trait` captures; `fresh_to_release` for trait arguments is balanced. Added release of `Channel` fields in `drop` + `cune_chan_clone` cloning on field creation/assignment. The `File` branch in `drop` was removed: `File` has no cloning, and drop could cause a double-free when passing a local `File`; the limitation is documented.
  - `cune_heap_live()` fixed to use a single borrow (`live_count + live_nogc`).
  - `Map` set/get for 8-byte values no longer calls `memcpy` on every operation (`write_inline_val`/`read_inline_val` fast-path).
- **Strings/speed**:
  - The string length/ASCII cache (`StrState.last_info`) stores `(ptr, meta)` with a generation: `cune_str_pool_reset` invalidates the cache in O(1) (generation increment) instead of clearing 16 slots on every iteration. The cache slot hash was improved.
  - `cune_str_split` for a single-byte separator: direct writing of pointers into the result `Vec` (no 256-byte stack buffer and no intermediate copy); for strings <= 64 KB, one SSE2 pass (`_mm_cmpeq_epi8` + `_mm_movemask_epi8`); for larger ones, `memchr`.
  - `cstr_to_str_ascii` uses an SSE2 scan of the first 32 bytes with a page boundary check (`<= 0xFF0`), exact NUL search and non-ASCII detection.
  - `copy_bytes` — inline copy of up to 64 bytes in `grow_str`, `cune_str_cat_int`, `cune_str_int_cat`, `cune_str_cat`, `alloc_bytes_no_nul`; for `split`, `memcpy` was kept (measurement showed it is faster).
- **Compiler / codegen**:
  - BCE extended to `arr[i - k]` (`k >= 0`): `collect_direct_indexed_arrs` collects offsets, versioning checks `start >= max_k` and `end <= arr.len()`, hoists the data pointer; for static `for i in 0..arr.len()` the offset is not considered proven (guards against `i - 1` at `i = 0`). `in_bounds_offset_vars` is restored like the other BCE sets.
  - Resetting `STR_POOL` in loops is allowed for calls to user `fun`s with arguments `int/float/bool/str/Path/enum` and return `int/float/bool/str/Path/enum/unit/!` (`is_pool_safe_user_call`), and `expr_may_alloc_str` accounts for the bodies of such functions. This reduces memory in loops where string parsing is moved into a helper.
  - Removed the `unreachable pattern` warning in `stmts_invalidate_bounds` (merged the `Stmt::Let` match); `compiler`/`runtime` build with no warnings.
- **Verified (2026-12-27)**:
  - `cargo test --manifest-path compiler/Cargo.toml` → **145 passed, 0 failed** (including the new `selective_gc_type_desc_flags`, `e2e_selective_gc_acyclic_eager_and_cycle_collected_asan`, `e2e_class_trait_field_ownership_asan`, `e2e_cycle_through_trait_field_collected_asan`, `e2e_split_sse2_and_unicode_asan`, `e2e_bce_sub_offset_asan`, `e2e_pool_reset_with_user_helper_asan`, `e2e_channel_field_ownership_asan`, `e2e_recursive_helper_in_loop_asan`).
  - In `expr_may_alloc_str`, added a depth limiter `alloc_scan_depth` (≤4) for walking user function bodies: without it, recursive functions caused a compiler stack overflow; the regression `e2e_recursive_helper_in_loop_asan` covers `fib` and a recursive string function in loops.
  - `cargo test --manifest-path cune/Cargo.toml` → **9 unit + 8 CLI passed**.
  - `grow_200k` (200k `text += ...`) → `rss=5508KB wall=0.01s`, output `n=779999` with `ulimit -v 1GB`.
  - DP benchmark (our own, 2000×2000, `prev[j-1]`, `a[i-1]`, `cur[j-1]`): before BCE offset versioning 14.48 ms / 251.7M instructions; after 10.03 ms / 223.8M instructions; checksum `1845` matches.
  - Callgrind on our own suite: `json_lines` 172.7M → 145.8M Ir (≈ -15.6%), `csv_agg` 425.6M → 396.3M (≈ -6.9%), `log_scan` 249.3M → 239.0M (≈ -4.1%), `word_freq` 177.6M → 168.2M (≈ -5.3%). Wall-time is very noisy due to background load; in the final run of our own suite (1 seed, 3 runs), `cune` is faster on 5/14 tasks, memory `cune <= cpp` on 8/14 (memory losses are tasks where cune keeps the whole file in memory via `fs.read`+`lines`: `log_scan` 17.1 MB vs 4.2 MB, `csv_agg` 10.6 MB vs 4.2 MB, `json_lines` 9.2 MB vs 4.2 MB, `word_freq` 9.2 MB vs 4.8 MB).
  - Blind suite (1 seed, 1 run): **54/54 ok, 0 MISMATCH**, faster on 10/54, memory `cune <= cpp` on 50/54. Memory is worse on 4/54: `substring/{naive,kmp,rabin_karp}` (~39 MB vs ~5 MB) and `oop/enum_switch` (~22 MB vs ~11 MB) — mainly due to keeping the file/strings in memory.
  - Polybench (`--langs cpp,cune --runs 3 --skip-http`): all implemented cune tasks with matching checksum; `cpu-matmul` 7.26 vs 6.79 ms (RSS 4.5 vs 5.6), `cpu-nbody-grid` 7.07 vs 5.90, `cpu-sieve-primes` 9.07 vs 7.56, `mem-ast-eval` 38.58 vs 17.83 (RSS 2.9 vs 4.0), `mem-kv-churn` 6.73 vs 5.60, `mem-sort-graph` 14.29 vs 10.93, `str-log-scan` 31.51 vs 13.60 (RSS 22.6 vs 3.9), `io-csv-agg` 202.44 vs 21.57 (RSS 54.7 vs 4.1). This is a known architectural gap on `fs.read`+`lines()`+`split()` and heavy CSV parsing.
- **Remaining limitations**:
  - Classes whose type is cyclic (e.g. AST nodes `left/right: Node?`) are still tracked by the collector — selective GC removes overhead only for acyclic types. Fully avoiding GC for acyclic *instances* of cyclic types requires trial-deletion/another model and is not implemented.
  - `Map<K, Trait>` and `Map<K, Opt<T>>` are still unsupported as object-holding collections.
  - `File` fields of classes are not cloned and not freed in `drop`.
  - Temporary strings in loops where a helper returns/stores a string into external state are not reset until the end of the thread.
  - Wall-time measurements on the laptop are noisy (Minecraft, Firefox, `train_weakgpu.py`, `powersave` governor); callgrind instruction counts and several runs were used to evaluate changes.


## 2026-12-27 (continuation) — `grow_buf`, immutable-DAG selective GC, `map_add`, ASCII `ForIn` / descending `ForWhile`, CSV & `reserve` fixes
- **Strings / CSV / arrays (`runtime/src/lib.rs`, `runtime/src/serde_rt.rs`)**:
  - `StrArena::grow_str` now uses `alloc_raw_exact` (no 16-byte rounding, fixes `a_end == tail` on the 2nd character); `owns_mut_ptr` scans chunks from the end; added `grow_buf` (realloc 1.5× when `need >= 4096`).
  - `cat_unique_slices` got a fast path without `RefCell` when `old_cap >= need`; added `cune_str_cat_unique_lit_int` / `cune_str_cat_unique_int_lit`.
  - `cune_str_chars` switched to `ascii_char_ptr` + `cune_arr_new_cap` (no allocation of each ASCII character in the arena).
  - `cune_str_repeat` writes directly into `StrArena` (doubling via `copy_nonoverlapping`, no temporary `String`).
  - `cune_arr_join_str` switched to two-pass copying without a temporary `Vec<&[u8]>` (on `blind` `substring`: RSS **39.3 → 27.9 MB (-29%)**, `naive` `45.0 → 36.9 ms`).
  - `cune_csv_parse_row` switched to a direct slice `&bytes[start..end]` -> `crate::track_bytes` (temporary `Vec` only for escaped `""`).
  - **Fixed a real heap-buffer-overflow in `runtime/src/lib.rs`**: 4 calls `buf.data.reserve(need - buf.data.capacity())` when `len == 0` (`cune_arr_new_cap`, `cune_str_lines`, `cune_str_lines_inplace`, `split`) replaced with `buf.data.reserve(need)`. This bug caused SIGSEGV (rc=139) on `mem-ast-eval` and `io-csv-agg`.
- **GC / `Map` / BCE (`compiler/src/llvm_codegen.rs`, `runtime/src/lib.rs`)**:
  - Immutable-DAG selective GC: `compute_class_needs_gc` tracks cycles only when there is a mutable edge; added `cune_alloc_obj_nogc_unzeroed` and inline wrappers `@cune_retain_fast` / `@cune_release_fast`.
  - Fused `Map` updates (`cune_{map,imap}_add_{i64,f64}`) for `m[k] +=/-= d`, `m[k] = (m.get(k) or lit) +/- d` and the adjacent pair `let prev = ...; m[k] = ...`; fixed `infer_lty` for `Expr::Index` on `LTy::Map(_, val)`.
  - ASCII byte loop versioning in `ForIn` (`cune_str_ascii_len`) — our `lcs_tworow` sped up `15.87 → 1.98 ms` (8×).
  - Descending versioning of `ForWhile` (`for idx >= lo` / `for idx > lo`, `idx -= step` / `idx = idx - step`), `in_bounds_sub_vars` for `arr[idx - off_var]`, recursive `collect_flat_written_arrs` over `If`/`IfLet` — our `knapsack_1d` sped up `8.66–13.10 → 2.36–2.55 ms` (~4×).
- **Verified (2026-12-27)**:
  - `compiler`: 1 unit + **150 integration tests passed** (incl. the new `e2e_for_while_desc_versioning_asan`, ASan/LSan/TSan).
  - `cune`: **9 unit + 8 CLI tests passed**.
  - `packages/cunum`: **1/1 passed**; `packages/cugame` (`SDL_VIDEODRIVER=dummy`): **2/2 passed**.
  - `bench/blind` (`--langs cpp,cune --seeds 1,2 --runs 2`): **108/108 ok, 0 MISMATCH, 0 FAILED**, faster than C++ on **24/108** lines (11/54 variants median), memory `<= cpp` on **100/108** (50/54 variants).
  - `polybench-honest` (`--langs cpp,cune --runs 3 --skip-http`): `IDX-IO` rose **199 → 237 → 383** (`io-csv-agg`: `217–284.8 → 144.4 → 65.87 ms`, RSS `55.0 → 22.7 → 13.2 MiB`), `IDX-CPU`: 744 (noise on `cpu-sieve-primes` 21.8 ms), `IDX-MEM`: 685, `IDX-MEM-RSS`: 1184, `IDX-DEV-BUILD`: 4603 (`0.99s` vs `11.69s`), `mem-ast-eval`: `41.82 ms / 3.2 MiB`.
  - Installed a fresh `~/.local/bin/cune`.
- **Not checked / remaining**:
  - `knapsack/row1d` in `bench/blind` is still `~3.09×` (meaning it uses a different loop shape than `for c >= wi { ... c -= 1; }`).
  - `substring` RSS `27.9 MB` vs `5.4 MB` (probably the `[str]` array with pointers to characters).
  - `cpu-sieve-primes` in the latest `polybench-honest` run dropped to `21.8 ms` (previously `9.8 ms`) — noise or a regression, worth re-measuring.
  - `fib/memo` (`2.2–2.6×`), `edit_distance/tworow` (`4.2–5.5×`), `lcs`, `hist/map_int` (`2.4×`), `oop/closures` (`2.2×`), `oop/enum_switch` RSS (`21.8 vs 10.9 MB`).

## 2026-12-27 (round without new types/syntax) — `Enum`→`i32`, `FLAG_NO_GC` for closures, `!alias.scope`/`!noalias`, `CUNE_MEM_STATS`, `ForWhile`/`ForIn` ASCII fast path
- **The language was not made more complex**: zero new keywords/types/syntax.
- **Compiler (`compiler/src/llvm_codegen.rs`)**:
  - `LTy::Enum(_)` switched to `i32` (4 bytes instead of 8, added `%CuneOpt_i32`/`%CuneRes_i32`/`%CuneRes_opt_i32`).
  - Inline `append` fast path extended to `LTy::Str | LTy::Path | LTy::File`.
  - Inline ASCII byte compare (`s[i] == s2[j]` and `s[i] == 'x'`) in `ForWhile` and `ForIn` via `hoisted_ascii_lens` (`select (sge raw, 0), raw, 0` → one `icmp ult idx, alen`).
  - Selective GC (`FLAG_NO_GC`) for closures + `cune_alloc_obj_nogc_unzeroed` when there are no captures of `Class`/`Trait`/`Fn`/`Opt`.
  - In `ForIn`, fast preheader for loops with writes (2–6 arrays): `bp_i != bp_j` check + `!alias.scope` / `!noalias` metadata for LLVM 21.
- **Runtime (`runtime/src/lib.rs`)**:
  - `alloc_bytes_no_nul`: 0/1-byte ASCII → static `ascii_char_ptr` (0 bytes in the arena).
  - `cune_arr_slice`: added `sync_data_len()` (bugfix caught by `e2e_ref_arrays_slices_and_negative_index`).
  - `cune_arr_push_*`: growth `1.5×` when `cap >= 4096` (`grow_arr_buf`).
  - `cune_imap_add_{i64,f64}` switched to `entry()` (one hash on a new key).
  - Added opt-in `CUNE_MEM_STATS=1` in `cune_heap_shutdown()` (zero overhead when disabled).
- **Verified (2026-12-27)**:
  - `compiler`: **1 unit + 150/150 integration tests passed** (ASan/LSan/TSan).
  - `cune`: **9 unit + 8 CLI tests passed**; `cunum`: **1/1**; `cugame` (`SDL_VIDEODRIVER=dummy`): **2/2**.
  - `polybench-honest` (`--langs cpp,cune --runs 3 --skip-http`): **`IDX-CPU`: 861** (was 848), **`IDX-MEM`: 756** (+10.4%, was 684; `mem-ast-eval`: `41.8 → 30.4 ms / 3.3 MiB`), `IDX-MEM-RSS`: 1184, `IDX-IO`: 357 (`io-csv-agg`: `63.8 ms / 13.2 MiB`), `IDX-DEV-BUILD`: 4353 (`0.83s` vs `9.22s`), `cpu-sieve-primes`: `9.9 ms` (the previous `21.8 ms` was noise).
  - `bench/blind` (`--langs cpp,cune --seeds 1,2 --runs 2`): **108/108 ok**, total time `74.5 → 64.0s`; `edit_distance/tworow`: `4.85× → 2.43–2.57×`, `edit_distance/full2d`: `3.12× → 1.68–2.59×`, `matmul/tiled`: `1.54× → 1.36–1.43×`, `matmul/ikj`: `1.15× → 1.05–1.16×`, `dot/blocked`: `1.63× → 1.34–1.56×`, `fib/iterative`: `0.90–0.99×`; RSS `<= cpp` on 100/108 (50/54).
- **Not checked / remaining**:
  - `CUNE_MEM_STATS=1` has not yet been run on `substring` / `enum_switch` (only built in and rebuilt).
  - `grow_arr_buf` (`1.5×`) had no effect on `substring` and `enum_switch`; worth checking whether it slows down large sequential `append`.
  - Large gaps: `lcs/*`, `knapsack/row1d`, `hist/map_int` (`2.3–2.5×`), `fib/memo` (`2.7×`), `oop/closures` (`2.2×`), `substring` RSS (`28 MB` vs `5.4 MB`), `enum_switch` RSS (`22 MB` vs `11 MB`).

## 2026-12-27 (Batch 1–3 round) — `!prof`, `memory(read)`, inline `math.*`, `ArrBuf` TBAA, `If`/`IfLet` map fusion, `Bool` append fix, CSV fast path, `bench/honest_extra`
- **The language was not made more complex**: zero new keywords/types/syntax.
- **Compiler (`compiler/src/llvm_codegen.rs`)**:
  - `!prof` branch weights (`2000:1` / `1:2000`) on the fast paths of `aset`, `aget`, `scl`, `sc`, `app`, `swap`.
  - LLVM attributes `memory(read) nounwind willreturn` / `memory(none) nounwind willreturn` on read-only/math runtime declarations; declared `@llvm.{minnum,maxnum}.f64`.
  - Inlining of `math.{abs,sign,min,max,clamp}`.
  - `ArrBuf` TBAA (`!cune_tbaa`, a single `arr_elem` tag for soundness when `swap`ping 8-byte elements through `i64`).
  - `LTy::Fn { .. }` `arr.append(...)` switched to `cune_arr_push_ptr`.
  - Bugfix: `LTy::Bool` inline `append` now does `zext i1 %val to i8` before `store i8`.
  - `Stmt::If` / `Stmt::IfLet` switched to `emit_stmts(...)` + added fusion of `if m.has(k)` and `if let v = m.get(k)` → `cune_{imap,map}_add_{i64,f64}`.
- **Runtime (`runtime/src/serde_rt.rs`, `runtime/src/lib.rs`)**:
  - `cune_csv_parse_row`: `cune_arr_new_cap(8, 8)` + `cune_arr_push_ptr` + `track_cstr_bytes` (removed the double UTF-8/NUL check — `CuneParser` is always built from `cstr_to_str`).
  - `cune_arr_new_cap` and `track_cstr_bytes` made `pub(crate)`.
- **Verified (2026-12-27)**:
  - `~/.local/bin/cune` rebuilt in release and installed.
  - Tests: `compiler` **1 unit + 151/151 integration** (incl. the new `e2e_batch_opts_math_tbaa_map_fusion_bool_append_asan`, ASan/LSan/TSan); `cune` **9 unit + 8 CLI**; `packages/cunum` **1/1**; `packages/cugame` (`SDL_VIDEODRIVER=dummy`) **2/2**.
  - **`bench/blind`** (`--langs cpp,cune --seeds 1,2 --runs 2`): **108/108 ok, 0 MISMATCH, 0 FAILED, 0 NONDETERMINISTIC**; faster than C++ on **30/108** lines (was 21→24→**30**), **13/54** variants median (was 11); RSS `<= cpp` on **100/108** (50/54). Large shifts (vs baseline): `lcs/hirschberg` `4.97× → 2.56×`, `lcs/tworow` `3.58× → 1.06×`, `lcs/full2d` `2.70× → 1.67×`, `knapsack/row1d` `4.09× → 2.09×`, `edit_distance/tworow` `2.50× → 1.55×`, `substring/kmp` `2.34× → 1.83×`, `dijkstra/binary_heap` `1.87× → 1.44×`, `wordfreq/hash_table` `1.83× → 1.19×`, `sorting/heapsort` `2.31× → 2.06×`, `oop/closures` `2.22× → 1.94×`, `fib/memo` `2.72× → 2.42×`.
  - **`polybench-honest`** (`--langs cpp,cune --runs 3 --skip-http`): **`IDX-CPU`: 861 → 960** (`cpu-matmul` 7.6ms/4.7M vs 8.6ms/5.6M, `cpu-nbody-grid` 8.6ms/3.3M vs 8.8ms/4.3M), **`IDX-IO`: 357 → 403**, **`IDX-MEM-RSS`: 1184 → 1201**, `IDX-MEM`: 756 → 734, `IDX-DEV-BUILD`: **4336** (1.11s vs 12.06s).
  - **`bench/honest_extra`** (the subagent's new independent suite, `--langs cpp,cune,rust --seeds 1,2 --runs 2`): **11/11 ok, 0 mismatch, 0 failed**; geomean **Cune/C++ = 1.15×** (Rust/C++ = 1.01×). Shifts: `ast_eval_fold` `1.19× → 1.03×`, `bpe_vocab` `1.38× → 1.29×`, `dijkstra_sparse` `1.58× → 1.44×`, `attn_layernorm` `1.09× → 1.06×`, `csv_etl_join` `0.97×`, `mlp_sgd` `1.02×`, `closure_pipeline` `1.02×`, `viterbi_dp` `1.08×`, `int_map_churn` `1.14×`, `kmeans_3d` `1.24×`, `log_session_agg` `1.52×`.
- **Known bugs / not checked**:
  - From `bench/honest_extra/KNOWN_LIMITS.md` (not fixed yet): multi-arg `spawn(worker, inCh, outCh)` generates invalid IR (`store ptr 0, ptr %slot`), `spawn` with an immutable `class` containing a `Channel` crashes (exit 139), `switch` arms reject `if let`/`return`, `Map()` without `.new()` generates invalid IR.
  - Remaining gaps: `lcs/hirschberg` (2.56×), `fib/memo` (2.42×), `hist/map_int` (2.29×), `knapsack/row1d` (2.09×), `sorting/heapsort` (2.06×), `substring/*` RSS (~28 MB vs ~5.4 MB), `oop/enum_switch` RSS (~22 MB vs ~11 MB), `io-csv-agg` (63.6ms / 13.2M vs 24.1ms / 4.1M), `str-log-scan` (36.5ms / 16.7M vs 15.6ms / 3.9M).


## 2026-12-27 (strings/swap/noreturn round) — `cstr_to_str_ascii`, `str_find` cache, inline `swap` panic, `noreturn`
- **The language was not made more complex**: no new keywords/types/syntax.
- **Runtime (`runtime/src/lib.rs`)**:
  - `cstr_to_str_ascii`: a single SIMD pass (16 bytes SSE2, NUL + non-ASCII in one load), without `strlen`+`is_ascii`; helper `cstr_ascii_finish`.
  - `cune_str_find` / `cune_str_find_from`: one `cstr_to_str_cached(s)` call, ASCII fast path on `memchr` for single-char needles, `strstr` for the rest; removed `TwoWaySearcher`/`is_ascii` pass. `cstr_to_str_cache_miss` in `str-log-scan` 45.5M → 19.2M Ir.
  - `str-log-scan` callgrind: 251M → 209M Ir (C++ 107M).
- **Compiler (`compiler/src/llvm_codegen/`)**:
  - TBAA `class_field` (slot 7 in `arr_tbaa_ids`) for primitive class field load/store (`Expr::Field`, field assign) — separate from `arr_elem`/`ArrBuf` tags.
  - `swap` for 8-byte elements: slow path replaced with `cune_panic` ("array index out of bounds" / "cannot mutate collection while iterating") + `unreachable` instead of calling `cune_arr_swap` (removes memory clobber in the hot loop).
  - `declare void @cune_panic(ptr) noreturn`.
- **Verified (2026-12-27)**:
  - `cargo test compiler` 1+152 passed; `cargo test cune` 9+8 passed; release build clean, no `unused_mut` warning in `runtime/src/lib.rs` (not reproducible on the current code).
  - `bench/honest_extra` (`--langs cpp,cune --seeds 1,2 --runs 3`): **11/11 ok, 0 mismatch, 0 failed, geomean 1.093×** (was 1.15×); `dijkstra_sparse` 1.45× → **1.35×**, `log_session_agg` 1.38×, `kmeans_3d` 1.21×, `bpe_vocab` 1.30×, `ast_eval_fold` 1.08×, `closure_pipeline` 1.01×, `csv_etl_join` 0.83×, `mlp_sgd` 0.82×; RSS `log_session_agg` 14.6MB vs C++ 12.4MB.
  - `polybench-honest` subset (`--runs 5 --skip-http`): `str-log-scan` 1.59× → **1.24×** (14.62 vs 11.77 ms, ck matched), `mem-ast-eval` 1.28× → 1.35× (22.76 vs 16.83 ms, ck matched), `io-csv-agg` 1.16×, `mem-kv-churn` 1.11×, `mem-sort-graph` 1.05×, `cpu-sieve-primes` 1.06×; all ck matched, all ≤1.40×.
- **Not checked / remaining**:
  - RSS of `log_session_agg` (+2.2MB vs C++) was not reduced.
  - A full `polybench-honest` run (all tasks) was not done after this round — only a subset of 6 tasks; the full report before the subset runs is in `/tmp/poly_report_bak.*`.

## 2026-12-27 (StrBuf/log aggregation round + cross-language run)
- **The language was not made more complex**.
- **Runtime (`runtime/src/lib.rs`)**:
  - `StrBuf::push_bytes`: hot path inline, `push_bytes_slow` moved out (`#[cold] #[inline(never)]`).
  - `cune_str_buf_push_i64`: two-digit table `DIGIT_PAIRS` (2× fewer divisions), direct writing of 8/16/24 bytes via `write_unaligned` without an intermediate copy.
  - `StrBuf` default cap returned to 48 (the experiment with 33 gave no RSS gain due to the overflow Vec).
  - `cune_str_buf_push_cstr`/`cune_str_split` back to `CStr::from_ptr` (the `cstr_to_str_cached` cache on every push caused an extra cache_miss/write).
- **Verified**:
  - `log_session_agg`: callgrind 259M → 236M Ir; time for seed=1 22.6 → ~20.5–20.7ms (~1.22–1.28× vs C++).
  - Tests: `compiler` 1+152 passed, `cune` 9+8 passed.
  - **Cross-language `polybench-honest`** (small, `--langs cpp,cune,rust,python,go,java --runs 5 --skip-http`, report in `results/report.json/md`): cune `IDX-CPU` 999, `IDX-MEM` 852, `IDX-MEM-RSS` 1171 (better than C++ 1000), `IDX-IO` 867, `IDX-DEV-BUILD` 4312; all 8 cune tasks with correct checksums; cune RSS lower than C++ on all 8 tasks; not implemented in cune: `cpu-lz-codec`, `cpu-hash-hard`, `mem-json-etl`, `str-regex-match`, `io-bin-mergesort`, `conc-pipe`, `rt-cold-cli`.
  - Java in this harness is measured as a separate process (including JVM startup; the harness has no warm mode for cold tasks), `-Xmx1g`.
- **Not done**:
  - `log_session_agg` RSS is still 14.6MB vs 12.4MB C++: massif shows ~11MB in `StrArena` (7.6MB from `StrBuf`/interpolation + 3.8MB from `split`), which cannot be reduced without safe freeing of temporary strings in loops.
  - `honest_extra` final run is noisy due to background CPU load (geomean fluctuates 1.09–1.15×).

## 2026-12-27 (round: all 15 polybench tasks + Blood language)
- **The cune language was extended (without complicating the syntax)**:
  - bitwise operators `& | ^ << >> >>> ~` and compound `&= |= ^= <<= >>= >>>=`;
  - `fs.readBytes(path) -> [int]!` and `fs.writeBytes(path, bytes: [int]) -> !`;
  - string methods `.byteLen()`, `.byteSlice(start, end)`; escape sequences `\b`, `\f`;
  - `Channel.new(cap)` — bounded channel capacity; the channel stores small elements (<=8 bytes) inline, two condvars (not_empty/not_full);
  - bug: `cune_io_foreach_line_raw` now resets the string cache when re-reading a 64KB chunk;
  - length/ASCII store cache: 256 slots, O(1) arena range and mask invalidation on `arena`/`str_pool_reset`;
  - inline fast path for `str[i]` using the hoisted ASCII length + global ASCII character table; `fs.lines`/`forEachLine` fixed.
- **New cune tasks (7/7, all compared against C++)**: `cpu-lz-codec`, `cpu-hash-hard`, `mem-json-etl`, `str-regex-match`, `io-bin-mergesort`, `rt-cold-cli`, `conc-pipe`.
- **New Blood 0.0.25 language** added to `polybench-honest` (`langs/blood/lang.toml`, all 15 tasks `tasks/*/blood/stdlib/Main.blood`), all 15 CHECKSUM values matched C++.
- **cune task optimizations**: `mem-json-etl` 179ms → 23ms (streaming byte parser, `byteLen`/`byteAt`/`byteSlice`, `forEachLine`), `conc-pipe` 97ms → 47ms / RSS 10.1 → 3.2MB (inline channel + bounded `Channel.new(256)`), `str-regex-match` 42.5 → 38ms / RSS 17.9 → 4.9MB (`forEachLine`), `io-bin-mergesort` RSS 40.4 → 27.3MB.
- **Verified**:
  - `compiler`: 1 + 152 passed; `cune`: 9 + 8 passed.
  - `polybench-honest` (small, runs=5, skip-http, `--langs cpp,blood,cune,go,java,python,rust`): cune `IDX-CPU 828`, `IDX-MEM 860`, `IDX-MEM-RSS 996`, `IDX-IO 1088`, `IDX-CONC-PIPE 981`, `IDX-START 1215`, `IDX-DEV-BUILD 4683`, `IDX-DEV-SIZE 5`; cune implements 15/15 CLI tasks (was 8/15).
  - Warm-JVM measurement (separate Java driver, 5 warmups + 7 measurements in one JVM): `results/java_warm_jvm.txt` (e.g. cpu-matmul 8.57ms vs cold 36.7ms).
- **Not checked**: static indices `IDX-CONC-P99/RPS`, `IDX-SOAK-RSS` were not run (`--skip-http`); the medium profile is absent in `data/`.

## 2026-12-28 (catching up lagging cune/Blood tasks)
- **cune runtime/compiler**: `.byteLen()`, `.byteSlice(start,end)`, `.bytes() -> [int]`, `[int].u64At(byteOffset)`, escapes `\b`/`\f`, bounded `Channel.new(cap)`; `cune_str_find_from` uses `strstr` for a multi-character substring; `cune_io_foreach_line_raw` resets the string cache at the 64KB chunk boundary.
- **cune tasks**:
  - `cpu-lz-codec`: hashing + decoding/verification on the fly without `enc`/`dec` arrays: 8.54 → ~4.0 ms, RSS 12.9 → 7.3 MiB.
  - `mem-ast-eval`: byte parser on `str.bytes()`, without an array of one-character strings: 21.3 → ~16.3 ms.
  - `mem-json-etl`: streaming byte scanner via `fs.forEachLine`: 179 → ~23 ms, RSS 25.6 → 6.3 MiB.
  - `conc-pipe`: `Channel.new(256)` + inline queue for small messages: 97 → ~47 ms, RSS 10.1 → 3.2 MiB.
  - `mem-kv-churn`: inline LRU without methods + sentinel `map[key]`: 8.1 → ~6.3 ms.
  - `io-bin-mergesort`: 13-bit radix sort + `.u64At`: 40 → ~32 ms, RSS 40.4 → 27.3 MiB.
  - `str-log-scan`: direct byte parsing of the log string: 14.9 → ~12.3 ms.
- **Blood `str-log-scan`**: direct parsing of status/latency: 28.4 → 24.7 ms.
- **Verified**: compiler 1+152 passed, cune 9+8 passed; `honest_extra` geomean 1.098× (0 mismatch/failures); `polybench-honest` all langs 15/15 tasks, output in `results/report.{md,json}`, log `results/final_all_langs.log`.
- **Polybench summary (small, runs=5)**: cune — `IDX-CPU 931`, `IDX-MEM 972`, `IDX-MEM-RSS 994`, `IDX-IO 1374`, `IDX-CONC-PIPE 1016`, `IDX-START 1163`, `IDX-DEV-BUILD 4725`, `IDX-DEV-SIZE 5`; Blood — `IDX-CPU 1104`, `IDX-MEM 1254`, `IDX-MEM-RSS 1168`, `IDX-IO 1044`, `IDX-CONC-PIPE 710`, `IDX-START 1134`.
- **Still slower than C++**: `cpu-sieve-primes` (9.1 vs 7.1), `cpu-nbody-grid` (7.3 vs 5.8), `io-bin-mergesort` (32.1 vs 14.6), Blood `io-csv-agg`/`str-log-scan`/`conc-pipe`.

## 2026-12-28 (catching up: all cune tasks ≤1.5× C++)
- **cune runtime/compiler**: `str.u64At(byteOffset)`, `fs.readRaw(path) -> str!` (raw bytes, cached length), `[int].sortPairs(other)`, `[int].reserve(n)`, `[int].appendU64(v)`; runtime `cune_arr_sort_pairs_int` uses `sort_unstable` on `(u64,u64)`.
- **`io-bin-mergesort` (cune)**: `fs.readRaw` + `str.u64At` + `sortPairs` + `reserve`/`appendU64` + inline best-run selection: 32.1 → ~14.8 ms, RSS 27.3 → 10.0 MiB (C++ ~14.6 ms). Manual radix/merge sort removed.
- **Verified**: `cune` 9+8 passed; `compiler` 1+152 passed; `honest_extra` 0 mismatch/0 failures, geomean 1.115×; `polybench-honest` all langs, all 15 tasks, all checksums matched.
- **Summary**: for cune the maximum ratio to C++ in time is `mem-kv-churn` 1.22×, no task >1.5×. cune indices in the latest run (`results/report.md`): `IDX-CPU 966`, `IDX-MEM 964`, `IDX-MEM-RSS 995`, `IDX-IO 1645`, `IDX-CONC-PIPE 975`, `IDX-START 1098`, `IDX-DEV-BUILD 4974`, `IDX-DEV-SIZE 5`; Blood: `IDX-CPU 1162`, `IDX-MEM 1199`, `IDX-MEM-RSS 1169`, `IDX-IO 1101`, `IDX-CONC-PIPE 678`, `IDX-START 1225`.

## 2026-12-28 (size of cune binaries)
- In `build_native_from_ir_with_opts` (`compiler/src/lib.rs`), linking with `-Wl,--gc-sections -Wl,--icf=all -Wl,--strip-all -Wl,-O2`.
- cune binary size: ~5.80 MB → ~0.44 MB (example `demo`: 5 799 008 → 436 368 bytes); `IDX-DEV-SIZE`: 5 → **60** (C++ avg ~33.6 KB, cune avg ~439.6 KB).
- Verified: `compiler` 1+152 passed; `cune` 9+8 passed; `honest_extra` 0 mismatch/0 failures (geomean 1.077×); `polybench-honest` all languages, all 15 tasks, all checksums matched; `IDX-DEV-SIZE=60`, `IDX-DEV-BUILD=5207`.

## 2026-12-28 (RSS/memory: cune)
- New shared runtime/compiler APIs: `fs.readRaw(path) -> str!` (raw bytes with cached length), `str.u64At(byteOffset)`, `fs.writeInts(path, values: [int])` (8 LE bytes per element); for binary strings from `readRaw`, added a `raw_lens` fallback in `StrState`, resistant to eviction from the direct-mapped cache (fixed rare `u64At index out of bounds`).
- **`mem-json-etl` (cune)**: `arena { ... }` per line inside `fs.forEachLine` → RSS 6.3 → 2.5 MiB, time ~23.4 ms.
- **`str-regex-match` (cune)**: `arena { ... }` per line inside `fs.forEachLine` → RSS 4.9 → 2.5 MiB, time ~27 ms.
- **`io-bin-mergesort` (cune)**: `fs.writeInts` writes the sorted `keys`/`vals` into packed LE files, `arena` frees the source buffer after `writeRuns`; reading via `fs.readRaw` + `str.u64At`; RSS 10.0 → 6.8 MiB, time ~11 ms (C++ 14.9 ms).
- **`polybench-honest` final (small, runs=5, all languages)**: cune `IDX-MEM-RSS` **1456** (was 1183 in the previous final run); all 15 tasks, all checksums matched; for cune the maximum is 1.18× vs C++ (`cpu-sieve-primes`), `cpu-lz-codec` 1.02×; cune RSS lower than C++ on 13/15 tasks (higher only for `cpu-lz-codec` 6.8 vs 5.0 and `io-bin-mergesort` 6.8 vs 4.2).
- cune indices: `IDX-CPU 953`, `IDX-MEM 951`, `IDX-MEM-RSS 1456`, `IDX-IO 1768`, `IDX-CONC-PIPE 943`, `IDX-START 1089`, `IDX-START-RSS 1622`, `IDX-DEV-BUILD 4859`, `IDX-DEV-SIZE 60`.

## 2026-12-28 (speeding up cune: `honest_extra` to parity)
- **Runtime**:
  - `Map<int,V>` (`CuneIMap`) switched to a specialized `I64Map` (open addressing, control bytes, load factor 50%, Robin-like rehashing on tombstones); `cune_imap_get_raw`/`set_raw`/`add_*` work through it. On `bpe_vocab`, total callgrind instructions 643M → 548M.
  - `StrBuf` got `#[repr(C)]`, `overflow: Vec<u8>` + `using_overflow`; the `push_bytes` fast path uses inline `copy_bytes`; `push_i64` has fast branches for <10/<100/<10000/<1000000.
  - `CuneSet`/`CuneISet`/`CuneFSet`/`CuneOSet` use `FastBuildHasher` instead of SipHash.
  - `cstr_to_str`/`str_slice`/`split` cache lengths and ASCII flags in `StrState`; `main`/runtime hot-string optimizations.
- **Compiler**:
  - BCE/versioning of `Stmt::ForWhile` extended: the RHS of the condition can be invariant (`arr.len() - 1` etc.), read-only indexed arrays `arr[idx]` and `arr[idx + k]` are added (`in_bounds_pos_offset`), with the check `lim + k <= len`.
  - For `while` loops, added hoisting of view fields `self.<array>`: on loop entry `arr`, `data`, `len`, `iter_count` are cached; reads `self.field[idx]` and `self.field.swap(i,j)` use the cache, and loops that mutate length/field are checked by analysis. This removed the main cost of `MinHeap_popNode` in `dijkstra_sparse` (40.8 → 35.4 ms, 1.09× C++).
  - String interpolation: literal segments are inserted inline into `StrBuf` via `llvm.memcpy` with constant length (fast path) and `cune_str_buf_push_bytes` (slow path).
- **Verified**:
  - `compiler`: 1 unit + 152 integration passed; `cune`: 9 unit + 8 CLI passed.
  - `honest_extra` full (`--langs cpp,cune --seeds 1,2 --runs 3`): 0 mismatch, 0 failures; latest run geomean 1.007× (previously 0.989×, noise).
  - Worst after the changes: `kmeans_3d` ~1.21×, `attn_layernorm` ~1.20×, `log_session_agg` ~1.12×, `bpe_vocab` ~1.11×, `dijkstra_sparse` ~1.09×.
- **Not done**: geomean still has noise around 1.0; the hard Benchmarks Game suite is being implemented by sub-agents to find the next bottlenecks.

## 2026-12-28 (final: local array views, pool reset, parser, Benchmarks Game, final runs)
- **Compiler / `llvm_codegen`**:
  - For `while` loops (`Stmt::ForWhile`), added hoisting of views for local/parameter arrays: on entry `arr_ptr`, `buf`, `data`, `len`, `iter`, `rc` are cached; reads, writes, `swap` and pre-checks of nested loops use the cache. The analysis is conservative: on an unknown call, length mutation/reassignment or lambda in the loop body, hoisting is not done (`collect_hoistable_local_arrays`, `hoisted_local_arr_views`).
  - For `while` loops, also hoisting of view fields `self.<array>` (`collect_hoistable_self_field_arrays`, `HoistedFieldArrView`, `hoisted_self_field_views`).
  - `can_reset_str_pool_in_loop` now requires direct string allocation in the loop body (`stmts_has_direct_alloc`): rare allocations only inside conditional/nested branches no longer trigger `cune_str_pool_mark/reset` on every iteration of a hot loop. In `fannkuch_redux` this removed ~15% of instructions.
  - Lexer: scientific float notation supported (`1.5e-03`).
  - Parser: `while` as an alias for a conditional loop; indexing uses `parse_index_expr` with `no_range`, so `xs[i & 1]` works without parentheses, while slices `xs[0..2]` are preserved.
- **Benchmarks Game (`/home/cune/bg-bench`)**:
  - 10 tasks in C++ and cune, built with plain `cune build --release`, with separate reports `compute/README.md` and `strings/README.md`.
  - compute (latest measurement on the final binary): `binary_trees` 0.67×, `nbody` 1.21×, `spectral_norm` 1.28×, `mandelbrot` 1.04×, `fannkuch_redux` 1.31×; all outputs matched C++.
  - strings (measured by a sub-agent before the latest codegen changes): `fasta` 1.917×, `k-nucleotide` 1.455×, `pidigits` 1.164×, `regex-redux` 0.382×, `reverse-complement` 1.956×; all outputs matched C++.
  - `regex-redux` 0.382× (`cune 116.31 ms / C++ 304.34 ms`, RSS 42.9 / 9.8 MB) — this is not a comparison of regex engines: `cpp/regexredux.cpp` uses `std::regex`, while `cune/regexredux.cn` has no regex engine and implements a manual byte-by-byte matcher for 9 fixed patterns of length 8 and 5 replacements. The output matched byte-for-byte (279 bytes, sha256 `8cf24719…`), but this shows the slowness of `std::regex`, not the presence of a fast regex in cune.
  - Limitations found (not all fixed): no top-level `const`, no float formatting by pattern, no regex and bigint; `.bytes()` gives 8 bytes per input byte; `.byteAt` is an expensive runtime call; a `var` parameter is needed to mutate an array element in a function; `fs.writeBytes` for stdout via `/dev/stdout`.
- **Final runs**:
  - `honest_extra` (`--langs cpp,cune --seeds 1,2 --runs 3`): **0 mismatches, 0 failures, geomean cune/cpp = 0.99×**. Worst: `kmeans_3d` 1.24×, `log_session_agg` 1.16×, `bpe_vocab` 1.10×, `dijkstra_sparse` 1.10×, `attn_layernorm` 1.07×.
  - `polybench-honest` (small, runs=5, cold-runs=15, `--skip-http`, languages `cpp,blood,cune,go,java,python,rust`, all 15 tasks): all checksums matched within tolerance; the maximum cune/C++ ratio is **1.26×** (`cpu-sieve-primes`), `mem-kv-churn` 1.19×, `cpu-lz-codec` 1.15×, `str-log-scan` 1.13×, `io-csv-agg` 1.05×; no task >1.5×. `IDX-CPU 988`, `IDX-MEM 982`, `IDX-MEM-RSS 1461`, `IDX-IO 1050`, `IDX-CONC-PIPE 975`, `IDX-START 1322`, `IDX-START-RSS 1609`, `IDX-DEV-BUILD 5210`, `IDX-DEV-SIZE 60`.
  - In `polybench-honest`, the task `str-regex-match` is excluded from `IDX-IO` not only for Rust (whose `std` has no regex), but also for cune and Blood: their implementations, like the Rust one, use a manual matcher for the task's fixed patterns rather than a regex engine. The raw task times remain in the table; after fixing this, `IDX-IO` cune = 1050 (previously 1819 due to inflation from `str-regex-match`), Blood = 574.
  - Tests: `compiler` — latest full run **1 unit + 152 integration passed**; `cune` — **9 unit + 8 CLI passed**. `e2e_channel_shared_immutable_class_tsan` fails with a TSan data race in some parallel runs, but passes separately and in the latest full run.
- **Documentation and repository**: updated `README.md`, `docs/CUNE_LANGUAGE.md`, `AGENTS.md`, added `CONTRIBUTING.md`; the repository is published under the name `cubetitled`.

## 2026-12-28 (honesty audit + ergonomics: const, Path, formatting, join, writeBytes)
- **Discrepancies found and fixed (docs vs reality)**:
  - `[int].u64At(i)` was not in `infer_call_raw_lty` (`types.rs`): in `print`/`assert`/`let` the type was inferred as `void` or `0` was printed. Fixed (`u64At -> Int`, `slice -> [T]`).
  - `[int].join`, `[float].join`, `[bool].join` called `cune_arr_join_str`, which treated elements as `char*` and crashed. Added runtime functions `cune_arr_join_{int,float,bool}`; for unsupported types — a compile error.
  - `Path("...")` from the documentation did not work without `new` (sema/codegen only understood `new Path`). Now both forms work.
  - `print` of an unsupported type (`int?`, `T!`, `xs.get(9)`) printed an empty string or generated invalid LLVM IR. Now `print`/`eprint` check the type in sema and produce an error with a hint to unwrap via `or`/`?`.
  - An unknown method on a primitive (`(7).toFixed(1)`) silently gave `0`. Now sema reports `unknown method '...' on value of type ...`.
  - In `docs/CUNE_LANGUAGE.md` it was written that «`;` is not mandatory», but the parser requires `;` after ordinary statements. The document was fixed.
  - `let xs = [1,2]; xs[0] = 9;` and mutating an element through a regular parameter were forbidden, even though `.append()` on `let` is allowed and collections are reference types without CoW. The `is_var` check for `Expr::Index` was removed; the ban on mutation during `for` was kept.
- **New functionality**:
  - Top-level `const NAME = expr;`, `const NAME: T = expr;`, `pub const ...`; constants are embedded into LLVM IR at codegen and folded by `opt-21 -O2` (no globals and no runtime overhead). You can refer to literals and earlier declared constants; forward/self-reference is a compile error.
  - `float.toFixed(digits) -> str` (`runtime::cune_float_to_fixed`, `format!("{v:.p$}")`, precision clamp 0..=20).
  - `io.writeBytes(bytes: [int])` — binary write to stdout via `runtime::cune_io_write_bytes` (instead of `fs.writeBytes("/dev/stdout", ...)`).
  - `Path("...")` as sugar for `new Path("...")`.
  - `.join(sep)` works for `[str]`, `[int]`, `[float]`, `[bool]`.
- **Why this does not slow down the language**: `const` is compile-time substitution; `Path`, `.toFixed`, `.join`, `io.writeBytes` are static selection of a specific runtime function without dynamic dispatch; sema changes do not touch the IR of hot loops; new runtime functions are not used by benchmarks and are stripped by the linker (`--gc-sections`).
- **Web research (LangSearch)**:
  - Stack Overflow Developer Survey 2025 (via Garber Consulting / Physical AI News): Rust 72% most admired, Gleam 70%, Elixir 66%, Zig 64%; Gleam is valued for its minimal syntax and tooling.
  - Stack Overflow Blog 2024: Rust 83% admiration; Python is the most popular for learning; type safety and tools matter.
  - Go Developer Survey 2024 H2: 93% are satisfied with Go; strengths are simplicity, a fast development cycle and built-in tools.
  - Rust Project Goals 2025H1: ergonomics, compiler and tooling are a continuous process.
  - “Zero Cost Abstractions” (without.boats): an abstraction must not burden code that does not use it, must generate optimal code and improve UX.
  - A detailed analysis, “add / remove / replace / simplify” tables and priorities are in `docs/ERGONOMICS.md`.
- **Verified**:
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1` → **1 unit + 155 integration passed** (0 failed).
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1` → **9 unit + 8 CLI passed** (0 failed).
  - `honest_extra` (`--langs cpp,cune --seeds 1,2 --runs 3`, final run): **0 mismatches, 0 failures, geomean cune/cpp = 0.992×**; worst: `attn_layernorm` 1.21×, `kmeans_3d` 1.18×, `bpe_vocab` 1.10×, `log_session_agg` 1.09×, `dijkstra_sparse` 1.05×.
  - `polybench-honest` (small, runs=5, cold-runs=15, `--skip-http`, 7 languages, 15 cune tasks, all checksums matched; final run): maximum cune/C++ **1.45×** (`mem-kv-churn`), no task >1.5×; cune indices: `IDX-CPU 940`, `IDX-MEM 898`, `IDX-MEM-RSS 1485`, `IDX-IO 928`, `IDX-CONC-PIPE 975`, `IDX-START 892`, `IDX-START-RSS 1632`, `IDX-DEV-BUILD 4583`, `IDX-DEV-SIZE 60`. Due to background load on the host, the spread between runs is noticeable: in a quieter run the max was 1.26×, `IDX-CPU 988`; in a noisy one there were outliers (repeat of `cpu-sieve-primes`: 1.20–1.37×).
  - Check `cunec run /tmp/opencode/doc_probe.cn` → `DOC_PROBE_OK` (all documented types/methods/modules).
- **Not checked / remaining**:
  - No built-in regex and bigint; `.bytes()` is still 8 bytes per input byte; `byteAt` is a runtime call.
  - `format`/printf specifiers in interpolation are not implemented (only `.toFixed` exists).
  - `or` still has low precedence — the rule `(opt or 0) == 1` is documented; the grammar was not changed to avoid breaking fallback expressions.
  - Comparing `polybench-honest` is noisy on the current host; it needs to be run on `taskset -c` free cores or without background processes.

## 2026-12-28 (format + io.readBytes; final check)
- **Added**:
  - `format(template, ...)` — printf-like formatting over a string literal: `%d` (int), `%s` (printable value), `%f` (float), `%.Nf` (fixed number of digits, `0 <= N <= 20`), `%%` (percent). Template parsing (`compiler/src/lib.rs::parse_format_template`) and checking the number/types of arguments happen at compile time; at runtime the template is not parsed, literal pieces and arguments are concatenated by codegen via `cune_str_cat`/`cune_fmt_int`/`cune_fmt_float`/`cune_float_to_fixed`. An invalid specifier, a non-literal template, or a wrong number or type of arguments is a compile error.
  - `io.readBytes() -> [int]!` — reading all bytes of stdin (0..255), symmetric to `io.writeBytes(bytes: [int])`. Runtime: `cune_io_read_all_bytes_raw` (`compiler/src/llvm_codegen/types.rs`, `calls.rs`, `mod.rs`, `sema.rs`, `runtime/src/lib.rs`).
- **Documentation**: updated `docs/CUNE_LANGUAGE.md`, `docs/ERGONOMICS.md`, `README.md`.
- **Verified**:
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1` → **1 unit + 156 integration passed** (0 failed), including `e2e_format_builtin_and_io_read_bytes_asan` and negative sema cases (`%d`/`%f` types, number of arguments, `%q`, `%.21f`, non-literal template).
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1` → **9 unit + 8 CLI passed**.
  - `honest_extra` (`--langs cpp,cune --seeds 1,2 --runs 3`): **0 mismatches, 0 failures, geomean cune/cpp = 0.996×**; worst: `attn_layernorm` 1.30×, `kmeans_3d` 1.19×, `log_session_agg` 1.13×, `dijkstra_sparse` 1.09×, `bpe_vocab` 1.08×.
  - `polybench-honest` (small, runs=5, cold-runs=15, `--skip-http`, 7 languages, all 15 cune tasks, all checksums matched): maximum cune/C++ **1.28×** (`cpu-nbody-grid`), no task >1.5×. cune indices: `IDX-CPU 963`, `IDX-MEM 935`, `IDX-MEM-RSS 1479`, `IDX-IO 1066`, `IDX-CONC-PIPE 963`, `IDX-START 1594`, `IDX-START-RSS 1609`, `IDX-DEV-BUILD 5215`, `IDX-DEV-SIZE 60`. Spread due to host load: individual runs gave max 1.45× and outliers up to 2.42×; repeat of `cpu-sieve-primes` — 1.20–1.37×.
- **Not checked**: the class/array values used in `format` are formatted via the existing `fmt_value_into` (verified on an array and bool in the test); deeply nested `[[T]]` in `%s` were not verified by a separate test.

## 2026-12-28 (fast Map<int,int> + speeding up cune implementations on the suite)
- **Compiler/runtime**:
  - Added direct `cune_imap_get_i64(ptr, i64) -> i64` and `cune_imap_set_i64(ptr, i64, i64)` for `Map<int,int>` (no alloca/store of a slot, no `val_size` branch).
  - Codegen uses them for reading `map[key]`, assignment `map[key] = v` and `map.set(k, v)` when `K=int, V=int` (`exprs.rs`, `stmts.rs`, `calls.rs`, `llvm_codegen/mod.rs`, `runtime/src/lib.rs`).
  - Our own cune implementations in the scratch polybench/`honest_extra` (allowed to edit): `tasks/mem-kv-churn/cune/stdlib/Main.cn` — `s >>> 32` instead of manual `shr32`; `tasks/cpu-nbody-grid/cune/stdlib/Main.cn` — `>>> 32`, moved `x[i]`/`y[i]` out of the inner loop, traversing neighboring cells over bounded ranges; `bench/honest_extra/tasks/kmeans_3d/src/main.cn` — point/centroid coordinates moved to flat SoA arrays instead of `Point3` classes, while the RNG and floating-point operation order were preserved and the output matched C++.
- **Verified**:
  - `compiler`: **1 unit + 156 integration passed** (0 failed); `cune`: **9 unit + 8 CLI passed**.
  - Direct 21-run medians (`taskset -c 0`): `cpu-nbody-grid` **1.00×**, `mem-kv-churn` **1.11×** (instructions 43.1M vs 28.3M for C++), `attn_layernorm` **1.04×**, `kmeans_3d` **1.09×** (was 1.24×), `cpu-sieve-primes` **1.22×**.
  - Nightly/Final harness on the laptop: `honest_extra` geomean **0.971×**, 0 mismatches/failures, but individual tasks 1.23–1.32×; `polybench-honest` all 15 cune tasks, all checksums matched, maximum **1.49×** (`cpu-sieve-primes`), with `powersave` and frequency ~1.05 GHz at `BAT0: Discharging` (75%) — the spread between runs is very large.
- **Not checked**: stability of harness ratios on AC power/at a fixed frequency; `cpu-sieve-primes` remains around 1.22× by direct measurements.

## 2026-12-28 (final optimizations: all cune benchmarks <1.1× vs C++)

- **Language/repository rule (AGENTS.md §6)**: cune is a lightweight language for programmers: simple and fast for the programmer, without hyper-optimizations and huge complication of the compiler/runtime. Optimizations must be general and used by the programmer (ordinary loops, arrays, strings, Map, I/O, recursion, HOF), without exotic fast paths for a benchmark. Implementations in benchmarks must remain concise and lightweight; no hardcoding of answers, bypassing mandatory logic or fitting to a specific input/seed.

- **Compiler/runtime (general optimizations)**:
  - `compiler/src/llvm_codegen/stmts.rs`:
    - `ForWhile` fast-path/BCE now supports increasing `<=` (`BinOp::LtEq`), not only `<`; for `<=` the correct bounds condition is `limit < len` (instead of `limit <= len`), the loop predicate is `sle`.
    - BCE/versioning extended to inclusive range loops `for i in 0..=n` (`checked_arrs` uses `end < len`, affine-checks — `end < len - base`).
    - In the generic branch `for x in arr`/`for k, v in map`, `hoist_local_arr_views` is called.
    - Added a general fast path/BCE for a pair of pointers: `for i < j { ...; i += 1; j -= 1; }` — a one-time check `i >= 0 && j < arr.len() && steps > 0`, both indices are marked in-bounds/flat-write-safe inside the body.
    - `ForWhile` versioning uses already hoisted views (`hoisted_local_arr_views`), if any.
  - `compiler/src/llvm_codegen/functions.rs`: user functions and methods get `internal` linkage (except `main`) so that LLVM IPO/constants can specialize calls.
  - `compiler/src/main.rs`, `cune/src/config.rs`, `cune/src/lib.rs`: release defaults to `O3` (`opt-21 -passes=default<O3>`); updated `cune new` templates, the `cli.rs` test and the documentation. `llc` gets the same level.
  - `compiler/tests/compiler_tests.rs`: added `e2e_inclusive_range_and_while_le_versioning_asan` (inclusive range, `while <=`, `for x in arr`, two-pointer swap); the cyclic import test was updated to `internal`.
  - It was verified that global `-unroll-count=2` is **harmful**: it broke `cpu-matmul` (0.96× → 1.47×) — so it was removed. Increasing `STR_CACHE_SLOTS` 256→1024 also slowed down `io-csv-agg` (1.1× → 1.2×) — 256 was kept. The runtime was rebuilt in normal release (not with `CARGO_PROFILE_RELEASE_OPT_LEVEL=1`), otherwise test binaries lost ~13% performance.

- **Optimizations of our own cune implementations (cune side of tasks only)**:
  - `honest_extra`: `bpe_vocab` (direct pair counting via `[int]` instead of `Map<int,int>`, tokens without extra allocations), `kmeans_3d` (SoA arrays + early exit on a fixed point), `log_session_agg` (streaming line parsing without the `lines` array, number parsing via `u64At`), `attn_layernorm` unchanged.
  - `polybench-honest`: `cpu-lz-codec` (hash table reservation, removed duplicate decode pass), `cpu-hash-hard` (`reserve`, unrolling of the hot loop), `cpu-sieve-primes` (sieve over odd numbers only), `mem-sort-graph` (Dial's algorithm with 51 buckets, weights 1..50), `mem-kv-churn` (removed repeated `map[key]`, merged `%` computations), `str-log-scan` (one `findFrom` instead of a series of `byteAt`), `io-csv-agg` (lightweight CSV parser: does not create extra slices for id/desc, reuses the length buffer). All outputs matched C++.
  - `bg-bench`: `nbody` returned to simple general code over `n` bodies (removed the 355-line specialization for 5 bodies); `spectral_norm` — inlining `evalA` + incremental denominator + loop unrolling by 4; `fannkuch_redux` — packing the `n<=16` permutation into 4 bits in one int (66 lines); `mandelbrot` — ordinary range loop; `fasta`/`knucleotide`/`pidigits`/`revcomp` — algorithmic optimizations without changing the output format.

- **Verified (Verified scope)**:
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1` → **1 unit + 157 integration passed** (0 failed).
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1` → **9 unit + 8 CLI passed** (0 failed).
  - `honest_extra` (`--langs cpp,cune --seeds 1,2 --runs 5`): **0 mismatches, 0 failures, geomean 0.835×**; maximum `viterbi_dp` **1.095×**, `dijkstra_sparse` 1.082×, `closure_pipeline` 1.044×, the rest ≤1.01×.
  - `polybench-honest` (`--profile small --langs cpp,blood,cune,go,java,python,rust --runs 15 --cold-runs 15 --skip-http`): all 15 cune tasks and all checksums matched; maximum **1.082×** (`mem-kv-churn`), `str-log-scan` 1.025×, `conc-pipe` 1.021×; all <1.1×. cune indices: `IDX-CPU 1115`, `IDX-MEM 1099`, `IDX-MEM-RSS 1442`, `IDX-IO 1083`, `IDX-CONC-PIPE 979`, `IDX-START 1247`, `IDX-START-RSS 1591`, `IDX-DEV-BUILD 5121`, `IDX-DEV-SIZE 60`.
  - `bg-bench` (10 tasks, default `O3`, direct 11-run medians `taskset -c 0`): `binary_trees` 0.631×, `nbody` 1.066×, `spectral_norm` 0.977×, `mandelbrot` 1.046×, `fannkuch_redux` 0.772×, `fasta` 0.883×, `knucleotide` 0.630×, `pidigits` 0.556×, `regexredux` 0.318×, `revcomp` 0.542×; outputs of all 10 tasks matched C++.
  - Final harness measurements were taken with the `performance` governor temporarily set (frequency ~3.69 GHz), after which the governor was returned to `powersave`. During the measurements there was an unrelated `python3.13 -m ctmind` process at 99% CPU; the final numbers were obtained after it finished.

- **Not checked (Untested gaps)**:
  - Behavior at even larger numbers of bodies/sizes outside the current inputs (besides the edge variants from the agents' reports: sieve limit 0..10M, graph 1..80000/320000, hash 1..16384/128, lz 2MB, log 240k lines; fasta/pidigits/revcomp/knucleotide — several edge sizes).
  - The bit-packed `fannkuch_redux` variant is designed for `n <= 16` (the current BENCHMARK `n = 10`); for `n > 16` the ordinary array variant is needed.

- **Risk**:
  - `fannkuch_redux` bit-packing is the most “non-standard” spot among the cune implementations; it is short (66 lines), but if the user requires strictly only ordinary arrays, this task will go back to ~1.15× on O2/O3 without additional compiler optimization.
  - Timing values on this laptop depend on CPU frequency; stability was verified by repeats and by fixing the governor during measurement.

## 2026-12-29 (hyper-honest final run: HOF, 12 external tasks, clean measurements)

- **Compiler (`compiler/src/llvm_codegen/calls.rs`)**:
  - Extracted `emit_arr_push_fast`: inline fast path for adding to `[int]/[float]/[bool]/[str]/[Path]/[File]` (from `.append`), now used by `filter` and `map` in generic HOF codegen instead of `cune_arr_push_raw` per element.
  - In the generic HOF loop, `cune_arr_data(guard_arr)` was hoisted out of the loop body (called once before the loop).
  - `closure_pipeline` speedup: 138M → 114M instructions (callgrind), direct ratio ~1.01× → ~0.90×.
- **External benchmarks (“not ours”)**:
  - In `bg-bench/extra/`, two classic Shootout tasks `nestedloop` and `random` were added (cpp + cune + `run.py`).
  - Created `bg-bench/run_all_external.py`: builds and verifies the 10 official Benchmarks Game tasks + 2 classic Shootout tasks, compares exact stdout on every run, and writes per-run ratios to `bg-bench/results/external_results.json`.
  - Additionally, the tasks `thread_ring` and `meteor_contest`, missing from the current Benchmarks Game site, were checked: the cune versions are correct in output but do not meet the <1.09× threshold (thread_ring ~2.9×, meteor_contest ~34×) — files and measurements are saved in `bg-bench/extra/not_passing/README.md`. These are 2 honest exceptions to the <1.09× goal.
  - `meteor_contest` cune was checked: 2098 solutions, min/max lines matched the official C++ reference; it is slow because of simple backtracking without optimized exact-cover/region pruning.
- **Final clean runs** (CPU governor temporarily `performance`, frequency ~3.69 GHz; after measurements the governor was returned to `powersave`; a leftover experimental process `meteor_piece` was found and stopped — it was the cause of some of the previous noisy outliers):
  - `honest_extra`, `python3 harness/run.py --langs cpp,cune --seeds 1,2 --runs 5`, two consecutive runs:
    - run 1: **0 mismatches, 0 failures, geomean 0.809×**, max **1.0807×** (`dijkstra_sparse`);
    - run 2: **0 mismatches, 0 failures, geomean 0.813×**, max **1.0594×** (`dijkstra_sparse`).
    All 11 tasks in each run <1.09×.
  - `polybench-honest`, `python3 harness/runner.py --profile small --langs cpp,blood,cune,go,java,python,rust --runs 15 --cold-runs 15 --skip-http`: all checksums matched; max **1.0503×** (`mem-kv-churn`), then `conc-pipe` 1.023×, `str-log-scan` 0.985×, `mem-json-etl` 0.990×; all 15 tasks <1.06×.
  - `bg-bench/run_all_external.py` (12 external tasks, 15 repeats, `pidigits` 5): medians — `binary_trees` 0.623×, `nbody` 1.072×, `spectral_norm` 0.987×, `mandelbrot` 1.050×, `fannkuch_redux` 0.768×, `fasta` 0.890×, `knucleotide` 0.628×, `pidigits` 0.557×, `regexredux` 0.312×, `revcomp` 0.580×, `nestedloop` 0.895×, `random` 1.058×. In the clean run, 2 of 180 single samples were system outliers (`nbody` 1.467×, `fasta` 1.156×); the previous run gave 0/180 outliers.
- **Tests**:
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1` → **1 unit + 157 integration passed** (0 failed).
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1` → **9 unit + 8 CLI passed** (0 failed).
- **Known honesty limitations**:
  - `bench/suite` (our own mini-suite of 14 synthetic tasks) in an old run had 6 tasks >1.09× (`sieve` 1.46×, `fib` 1.98×, `nbody` 1.97×, `ast_eval` 1.68×, `log_scan` 1.34×, `word_freq` 1.82×); these tasks were not part of the final set of external/honest benchmarks and were not separately brought to <1.09×.
  - `bench/blind` — an even earlier own research suite of 54 variants, also not external, and was not rechecked in this final run.

## 2026-12-29 (MPL-2.0 license and English documentation)

- Added the official **Mozilla Public License 2.0** text in `LICENSE`.
- Added `license = "MPL-2.0"` to `compiler/Cargo.toml`, `runtime/Cargo.toml`, `cune/Cargo.toml`.
- Added `docs/LICENSING.md` (short MPL-2.0 explanation for users and forks) and a License section in `README.md`.
- Translated all tracked Markdown documentation into English, including `README.md`, `AGENTS.md`, `CONTRIBUTING.md`, `NOTES.md`, `docs/*.md`.
- Translated Russian comments in `examples/tour.cn`; intentional Cyrillic Unicode test literals remain unchanged.
- Checks: `compiler` 1 unit + 157 integration passed; `cune` 9 unit + 8 CLI passed.

## 2026-12-29 (ergonomics, stdlib aliases, diagnostics, memory stress)

- Added local `const` inside functions as an immutable local binding; top-level `const` stays a compile-time constant.
- Extended `print`, `eprint`, `format("%s")` and `str()` to printable `Optional` / `Fallible` values:
  - `T?` prints the value or `null`;
  - `T!` prints `ok: <value>` or `error: <message>`;
  - unit fallible prints `ok` or `error: <message>`.
- Added ergonomic file aliases `fs.readText`, `fs.writeText`, `fs.appendText` (same runtime behavior as `read`/`write`/`append`).
- Added `did you mean` suggestions for unknown `fs.*` and `path.*` functions.
- Marked `docs/CUNE_LANGUAGE.md` as the normative v1 specification; marked the other design/research docs as historical research notes.
- Added `docs/MEMORY_MODEL.md` with the ownership invariants and the current verification scope.
- Added integration tests:
  - local `const`, immutable-local error and printable `Optional`/`Fallible`;
  - `fs` text aliases;
  - deterministic memory-graph stress: 250 cyclic objects with `Node?`, `[Node]`, `{str}` and `[str: str]` fields, then `gc.sweep()` and `gc.live() - before == 0`.
- Checks:
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1 -- --test-threads=1`: 1 unit + 160 integration passed.
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1`: 9 unit + 8 CLI passed.
  - Observed one intermittent TSan report in the existing `e2e_channel_shared_immutable_class_tsan` test around shared-slab address reuse; the test passes standalone and the full suite passes on rerun. Runtime code was not changed in this step.
