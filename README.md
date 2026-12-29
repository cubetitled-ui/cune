# cune — a programming language and the `cunec` compiler

**cune** (project **cubetitled**) is a compiled programming language implemented
entirely in Rust (`edition 2024`, no external crates), with a native backend
targeting **LLVM 21 IR** and a pure-Rust runtime (`libcune_rt.a`). Zero C11 code:
no C codegen, no C runtime.

## Architecture

- **`compiler/` (`cunec`)** — lexer, AST, parser, semantic analysis (`sema.rs`) and
  the LLVM 21 IR generator (`llvm_codegen/`, 10 submodules, see `docs/codegen_map.md`).
- **`runtime/` (`cune_rt`)** — a pure-Rust `staticlib` (`libcune_rt.a`) with a C ABI:
  - 24-byte `#[repr(C)]` object header (`rc`, `icnt_flags`, `slot`, `desc`),
    a thread-local 64KB slab allocator and an incremental cycle collector `rc > icnt`.
  - Selective cycle tracking (`needs_gc` is computed by the compiler); acyclic
    classes are freed immediately when RC drops to zero.
  - Atomic RC (`FLAG_SHARED`) for deeply immutable classes.
  - Reference collections without CoW: `CuneArr` arrays (with a runtime guard against
    mutation during `for`), `I64Map`/`Map<str, V>`, `Set<T>`, `Channel<T>` channels.
  - String pool, `StrBuf`, a specialized length/ASCII cache, string methods,
    `fs.readBytes`/`readRaw`/`writeBytes`/`writeInts`/`forEachLine`, JSON/TOML/CSV,
    `core.math`, `core.time`, `core.sys`.
- **`cune/` (`cune`)** — a project tool in the style of cargo: `cune.toml`, build cache,
  debug/release profiles, commands `new/init/build/run/check/emit-ll/fmt/test/clean/info/doctor/doc/repl`.
- **Compilation pipeline**:
  `cunec` → **LLVM 21 IR (`.ll`)** → `opt-21 -passes=default<O3>` (release; `O3` by default) →
  `llc-21 -O2 -filetype=obj -relocation-model=pic` →
  `clang-21 -fuse-ld=lld` + `libcune_rt.a` → native ELF.
  Final linking uses `-Wl,--gc-sections -Wl,--icf=all -Wl,--strip-all -Wl,-O2`.

## Ergonomics (implemented)

- `const NAME = expr;` and `const NAME: T = expr;` at the top level (compile-time, zero runtime cost).
- `Path("...")` alongside `new Path("...")`; `float.toFixed(digits)`; `io.writeBytes(bytes: [int])`;
  `io.readBytes() -> [int]!`; `format("... %d %s %.2f", ...)` with compile-time template checking.
- `.join(sep)` for `[str]`, `[int]`, `[float]`, `[bool]`.
- Reference collections mutate their elements through `let` and ordinary parameters; `var` is only needed to reassign the collection itself.
- `while cond { ... }` as an alias for the conditional loop; float scientific notation (`1.5e-03`);
  bitwise operators `& | ^ << >> >>> ~`; indexing without parentheses around `&`.
- Clear compilation errors instead of invalid LLVM IR: calling an unknown method on a primitive,
  and `did you mean` suggestions for unknown identifiers and module functions.
- Local `const` inside functions, `print`/`str` for printable `Optional`/`Fallible` values,
  and `fs.readText`/`writeText`/`appendText` aliases.

The full list of features and limitations: [`docs/CUNE_LANGUAGE.md`](docs/CUNE_LANGUAGE.md) (normative v1 specification).
Memory model and ownership invariants: [`docs/MEMORY_MODEL.md`](docs/MEMORY_MODEL.md).
Ergonomics research and roadmap: [`docs/ERGONOMICS.md`](docs/ERGONOMICS.md) (historical research note).

## Quick start

```bash
# 1. Runtime (static library)
cd runtime  && cargo build --release

# 2. The cunec compiler
cd ../compiler && cargo build --release

# 3. Run examples / view IR
./target/release/cunec run ../examples/hello.cn
./target/release/cunec run ../examples/planner.cn
./target/release/cunec run ../examples/task_cli.cn -- ../examples/tasks.csv
./target/release/cunec emit-ll ../examples/hello.cn

# 4. The cune project tool
cd ../cune && cargo build --release
install -m 755 target/release/cune ~/.local/bin/cune
cune new demo && cd demo && cune run
cune doc
```

Language reference: [`docs/CUNE_LANGUAGE.md`](docs/CUNE_LANGUAGE.md).

Requires `rustc`/`cargo` (verified on `1.96.1`) and LLVM 21 (`opt-21`, `llc-21`,
`clang-21`, `lld-21`; verified on `21.1.8`). On machines with little RAM, the build
can be limited with `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo build --release -j 1`.

## Tests

```bash
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1
```

Last check (2026-12-29):
- `compiler`: **1 unit + 157 integration tests passed** (ASan/LSan/TSan enabled).
- `cune`: **9 unit + 8 CLI tests passed**.
- Note: `e2e_channel_shared_immutable_class_tsan` intermittently fails with a TSan
  data race when the whole suite is run in parallel; a separate rerun and the last full
  run passed. This is not hidden and is a known flaky test.

## Benchmarks (honest, reproducible)

Methodology: identical input data, identical checksum/output, the same host,
sequential measurements, no parallel load. Third-party benchmark tasks are not
included in the repository.

- **`honest_extra`** — command:
  `python3 harness/run.py --langs cpp,cune --seeds 1,2 --runs 5`
  (`bench/honest_extra/harness/run.py`), two consecutive final runs on
  2026-12-29: geomean cune/cpp **0.809×** (max **1.081×**, `dijkstra_sparse`) and
  **0.813×** (max **1.059×**, `dijkstra_sparse`); 0 mismatches, 0 failures.
  All 11 tasks in each run were <1.09×.
- **`polybench-honest`** — command:
  `python3 harness/runner.py --profile small --langs cpp,blood,cune,go,java,python,rust --runs 15 --cold-runs 15 --skip-http`,
  final run on 2026-12-29: all 15 cune tasks and all checksums matched;
  the maximum cune/C++ time ratio was **1.050×** (`mem-kv-churn`),
  followed by `conc-pipe` 1.023×, `str-log-scan` 0.985×, `mem-json-etl` 0.990×;
  all 15 tasks <1.06×. cune indices: `IDX-CPU 1100`, `IDX-MEM 1136`,
  `IDX-MEM-RSS 1440`, `IDX-IO 1134`, `IDX-CONC-PIPE 978`, `IDX-START 1042`,
  `IDX-START-RSS 1604`, `IDX-DEV-BUILD 5052`, `IDX-DEV-SIZE 60` (C++ = 1000).
  As with Rust, the `str-regex-match` task is excluded from `IDX-IO` for cune and Blood:
  neither has a stdlib regex, so their implementations use a hand-written matcher for fixed
  patterns (the raw times remain in the task table).
- **External Benchmarks Game + classic Shootout** (`/home/cune/bg-bench`):
  - 10 official Benchmarks Game tasks: `binary_trees`, `nbody`,
    `spectral_norm`, `mandelbrot`, `fannkuch_redux`, `fasta`, `knucleotide`,
    `pidigits`, `regexredux`, `revcomp`;
  - 2 extra classic Shootout tasks in `bg-bench/extra`
    (`nestedloop`, `random`), external runner `bg-bench/run_all_external.py`.
  - The output of all 12 tasks matched C++ byte for byte on every run.
    Final clean run (`RUNS=15`, `pidigits=5`, `taskset -c 0`):
    `binary_trees` 0.62×, `nbody` 1.07×, `spectral_norm` 0.985×,
    `mandelbrot` 1.05×, `fannkuch_redux` 0.77×, `fasta` 0.90×,
    `knucleotide` 0.62×, `pidigits` 0.56×, `regexredux` 0.31×,
    `revcomp` 0.57×, `nestedloop` 0.90×, `random` 1.06×. Medians of all 12 tasks
    <1.09×; in the final clean run, 2 of 180 individual samples were outliers
    due to system jitter (`nbody` 1.467×, `fasta` 1.156×), the remaining 178 samples
    <1.09× (see `bg-bench/results/external_results.json`). A previous run
    of the same external runner produced 0/180 outliers with the same medians.
  - Important: `regexredux` 0.31× is **not a comparison of regex engines**: C++ uses
    `std::regex`, while cune has no regex engine, so `cune/regexredux.cn` implements a
    hand-written byte-by-byte matcher for 9 fixed patterns of length 8 with 5 replacements. The output
    matched byte for byte (279 bytes, sha256 `8cf24719…`), but this measurement shows
    the slowness of `std::regex`, not cune's superiority.
- Final harness runs were taken with the CPU governor temporarily set to `performance`
  (restored to `powersave` after measurements); a leftover experimental process
  `meteor_piece`, which caused some of the earlier outliers, was found and stopped.

A simple table of all benchmarks and statuses (OK / SLOWER / NO DATA) is
in [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md).
The detailed history of changes and measurements is in [`NOTES.md`](NOTES.md).
The project's own mini-suite is `bench/suite/run.py`.

## Known limitations

- **TSan + stable `rustc`**: `libcune_rt.a` is built with stable `rustc` without
  `-Zsanitizer=thread`, so TSan does not see happens-before through `std::sync::Mutex`.
  In TSan builds, `__tsan_release`/`__tsan_acquire` are inserted around channels, and
  `tsan.supp` suppresses only `race:cune_chan_{send,recv}_{raw,str}`.
- **Temporary string values**: the pool is reset around pure `print/eprint/assert/io.*`
  and safe loop bodies; shared temporary strings live in `STR_POOL` until a reset or exit.
- **staticlib size**: `runtime/target/release/libcune_rt.a` is ≈ 22 MB due to Rust `std`
  (only used symbols end up in the final binary; a typical binary is ≈ 0.44 MB).
- **Language**: no printf formatting (`%.3f`) — use `.toFixed(n)` for floats;
  no built-in regex engine or bigint; `.bytes()` materializes every byte as `i64`.
  `const` is supported only at the top level. There is no `async` scheduler.
- **Memory**: mutable classes are task-local; only sendable values can be passed
  between tasks (checked transitively by the compiler).

## License

This project is licensed under the **Mozilla Public License, Version 2.0
(MPL-2.0)**. The full license text is in [`LICENSE`](LICENSE); a short explanation
of what it means for users and forks is in [`docs/LICENSING.md`](docs/LICENSING.md).
The Rust package manifests declare `license = "MPL-2.0"`.

## Rules for contributors and agents

Strict rules are in [`CONTRIBUTING.md`](CONTRIBUTING.md) and [`AGENTS.md`](AGENTS.md).
In short: read the specification and code map first, do not touch third-party benchmark tasks,
do not invent numbers, build with `-j 1`, run benchmarks sequentially,
back every change with tests or measurements.
