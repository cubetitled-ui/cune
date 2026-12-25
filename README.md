# cune language & `cunec` compiler (Rust + LLVM 21)

Compiled programming language implemented in **100% Rust** (`edition 2024`, zero external crates) with a native **LLVM 21 IR backend** and a pure-Rust static runtime (`libcune_rt.a`). Zero C11 code generation and zero C runtime code.

## Architecture

- **`compiler/` (`cunec`)**: lexer, AST, parser, semantic checker (`sema.rs`), and direct opaque-pointer LLVM 21 IR emitter (`llvm_codegen.rs`).
- **`runtime/` (`cune_rt`)**: pure-Rust `staticlib` (`libcune_rt.a`) exporting a C ABI for:
  - 8-byte `#[repr(C)]` object header (`rc`, `icnt_flags`), thread-local 64KB slab allocator with per-size freelists, thread-local `rc > icnt` incremental cycle collector with O(1) `HashMap` descriptor lookup and resurrection barrier during `Reclaim`.
  - Atomic RC (`FLAG_SHARED`) for deeply immutable classes with `type_id` packed into unused `icnt` bits.
  - Reference-counted mutable collections without CoW: arrays (`CuneArr` with runtime iteration guard panicking on alias mutation during `for`, `.swap(i, j)`, `.join(sep)`) and `Map<str, V>` / `Map<int, V>` (`Rc<RefCell<HashMap>>`), pure-Rust `Mutex`+`Condvar` `Channel<T>` and `std::thread::spawn` tasks.
  - Tracked thread-local string pool, string operations (`.trim()`/`.strip()`, `.upper()`, `.lower()`, `.split()`, `.replace()`, `.contains()`, `.startsWith()`, `.endsWith()`, `.len()`), `std::fs` / `std::env` / `std::process`, and JSON/TOML/CSV parsing helpers.
- **`cune/` (`cune`)**: zero-dependency cargo-like project tool: `cune.toml` manifest, fingerprint build cache, debug/release profiles, commands `new/init/build/run/check/emit-ll/test/clean/info/doctor`.
- **Compilation pipeline**:
  `cunec` (Rust) → **LLVM 21 IR (`.ll`)** → **`opt-21 -passes=default<O2>`** → **`llc-21 -O2 -filetype=obj -relocation-model=pic`** → **`clang-21 -fuse-ld=lld`** + `libcune_rt.a` → native ELF binary.

## Quick start

```bash
# 1. Build pure-Rust runtime staticlib
cd /home/cune/lang-research/runtime
cargo build --release

# 2. Build Rust + LLVM 21 compiler
cd /home/cune/lang-research/compiler
cargo build --release

# 3. Run examples / inspect LLVM IR
./target/release/cunec run ../examples/hello.cn
./target/release/cunec run ../examples/planner.cn
./target/release/cunec run ../examples/task_cli.cn -- ../examples/tasks.csv
./target/release/cunec emit-ll ../examples/hello.cn

# 4. Project tool `cune` (cargo-like): new/init/build/run/check/emit-ll/test/clean/info/doctor/doc
cd /home/cune/lang-research/cune
cargo build --release
install -m 755 target/release/cune ~/.local/bin/cune   # once, so `cune` is on PATH
cune new demo && cd demo && cune run
cune doc
```

Language reference: `docs/CUNE_LANGUAGE.md`.

Requires `rustc`/`cargo` (tested `1.96.1`) and LLVM 21 (`opt-21`, `llc-21`, `clang-21`, `lld-21`; tested `21.1.8`).

## Tests

```bash
cd /home/cune/lang-research/compiler && cargo test
```

Latest verified run: **96/96 integration tests + 1 unit test passed**, including real LLVM 21 `opt-21 -passes=asan` / `opt-21 -passes=tsan` runs (`asan_canary_actually_catches_oob` verifies ASan catches a deliberate stack-buffer-overflow), `e2e_user_demo_snippet_asan` (the full mini-design demo compiled and executed verbatim under ASan + LeakSanitizer), `e2e_opt_class_field_reassign_link_asan`, `e2e_trait_local_retain_release_asan`, `e2e_opt_trait_asan`, `e2e_drop_unlinks_child_eagerly_asan`, `e2e_set_operations_and_ref_semantics_asan`, `e2e_float_set_operations_and_ref_semantics_asan`, `e2e_class_set_identity_and_gc_asan`, `e2e_map_iter_and_alias_panic_asan`, `e2e_map_literal_and_type_syntax_asan`, `e2e_cycle_owning_array_released_on_sweep_asan`, `e2e_trait_bounds_on_generics_asan`, `e2e_str_pool_loop_flat_asan`, `e2e_lambdas_filter_map_foreach_asan`, and `e2e_chained_cmp_caches_middle_operand_asan`.

## Known limitations

- **TSan + stable `rustc` runtime**: `libcune_rt.a` is built with stable `rustc` without `-Zsanitizer=thread`. TSan therefore cannot observe `std::sync::Mutex`'s Linux `futex` happens-before edges directly:
  - `run_c_program_tsan` uses a targeted `tsan.supp` suppressing only `race:cune_chan_{send,recv}_{raw,str}` (so internal `memcpy`/`malloc` inside those Mutex-protected functions do not false-positive).
  - For TSan builds only, `inject_tsan_chan_happens_before` emits `__tsan_release` / `__tsan_acquire` on `cune_chan_sync_token(ch)` (`Arc::as_ptr`) around channel send/recv so user code reading received objects is genuinely verified without suppressing user functions.
  - Replacing `std::sync::Mutex`+`Condvar` with raw POSIX `pthread_mutex_t`+`pthread_cond_t` FFI was tested and abandoned because `libtsan` reproducibly hung in `futex(..., FUTEX_WAIT_BITSET...)` on glibc 2.43.
- **Traits scope**: both `class Name(...) : Trait1, Trait2` and `impl Trait for Class` are supported with compile-time signature verification and fat-pointer (`{ obj_ptr, vtable_ptr }`) dynamic dispatch for trait-typed parameters/locals (no trait bounds on generic type params yet). Trait-typed locals and `Trait?` optionals call `cune_retain`/`cune_release` (including retain-before-release on reassignment, releasing fresh temporary call arguments after user `fn` calls, and `T!` fallible trait returns via `%CuneRes_trait`).
- **Temporary string lifetime**: pure `print(...)` statement expressions (`is_pure_str_pool_expr`) are bracketed with `cune_str_pool_mark()`/`cune_str_pool_reset(mark)` (verified flat over 50,000 iterations in `e2e_str_pool_loop_flat_asan`). General string temporaries outside those `print(...)` statements remain in `STR_POOL` until thread/process shutdown.
- **Staticlib size**: `runtime/target/release/libcune_rt.a` is `22M` (`cunec` release binary is `1.5M`) because `libcune_rt.a` includes Rust `std` unstripped (final linked binaries only pull referenced symbols).
- **Set & Map scope**: reference `Set` (`{T}`, no CoW) supports `{int}`, `{float}`, `{str}` and `{Class}` (literals, empty `{}`, `.add()`, `.remove()`, `.contains()`, `.len()`, `in`, `for x in set` with alias mutation panic, local reassignment release; class elements use pointer identity). `[K: V]` map literal/type syntax is supported (`Map` with `int`/`str` keys). `Map` values are restricted to value types (`int`, `float`, `bool`, `str`, `enum`) because the runtime stores raw bytes without retain/release; `Map<str, Class>` / nested collection values are rejected at compile time.
- **Closures**: first-class closures are supported — typed lambdas (`(x: int) => x + 1`, `fn(x: int) -> int { ... }`) can be stored in variables, passed to functions, returned, stored in class fields and arrays, and used as `.filter`/`.map`/`.forEach` callbacks. Function types use `fn(T1, T2) -> R`. Captures are by value; captured heap references are retained/cloned and released when the closure object is dropped. Inline lambdas (`n => ...`) still infer their parameter type from the array element. Bare `|` lambdas are rejected to keep `lex_rejects_union_pipe`.
- **Error propagation**: postfix `?` unwraps `T!` in functions returning `!`/`T!` (propagating the error message) and `T?` in functions returning `T?` (propagating `null`).
- **Not implemented yet (relative to the mini-design sketch)**: `par for`, async scheduler.
- **Optional class field cleanup**: `cune_link_field` updates `*slot` before calling `release_header(old_val, true)`, and `%{Class}_drop` calls `cune_unlink_release`, so owned acyclic children are reclaimed eagerly on `p.opt = null`, field reassignment, and parent scope exit (`e2e_drop_unlinks_child_eagerly_asan`). Cyclic graphs remain handled by the incremental `rc > icnt` cycle collector.
