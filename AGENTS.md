# Repository rules for agents (cubetitled / cune)

These rules are mandatory for both humans and AI agents. A violation is a process bug.

## 1. Documentation and facts first, then code
- Before writing cune code or snippets, read
  [Language Reference](https://github.com/cubetitled-ui/cune/wiki/Language-Reference).
- Before changing the compiler, read [Codegen Map](https://github.com/cubetitled-ui/cune/wiki/Codegen-Map):
  `compiler/src/llvm_codegen/` is split into 10 submodules; search precisely with `rg -n`
  and read only the needed window of lines. Never guess function/AST variant names.
- Treat unfamiliar files and changes as potential user work: do not delete or
  overwrite them without an explicit reason.

## 2. No fabrication
- Do not report a result until the command has finished and you have seen its output.
- If something was not checked, explicitly write "not checked" and what exactly.
- Admit a failing test or benchmark immediately; do not hide it behind `|| true`,
  do not substitute the output and do not tune the input data.
- Every claim in `README.md`, the wiki, `cune --help` and `cune doc` must be
  verified against the real compiler/tool. If you find a discrepancy (for example: `Path("...")`
  or "`;` is optional") — fix the language or the documentation, do not leave a lie.
- Add new features and discovered limitations to the wiki Language Reference
  and `CHANGELOG.md` right away; every documented feature needs an E2E test.

## 3. Honesty of benchmarks and tasks
- **It is forbidden to read or change task sources** in
  `bench/blind/`, `bench/honest_extra/tasks/`, `polybench-honest/tasks/`
  (except your own cune/Blood implementations in the permitted scratch directory).
- Compare only with identical input data and identical output/checksum.
- Run benchmarks sequentially, without competing load; record
  the exact command, the number of runs and the result.
- Do not claim "faster/no worse" based on a single noisy measurement: you need a series
  of runs or confirmation across the full suite.

## 4. Builds and resources
- Builds and tests: `cargo ... -j 1`.
- When RAM is short, `CARGO_PROFILE_RELEASE_OPT_LEVEL=1` is allowed, but the result
  must still be verified by tests.
- Do not print secrets (tokens, passwords, the contents of `hosts.yml`).
- Limit output (`tail`/`grep`/`head`), write long logs to a file.

## 5. Verifying changes
- Every fix is accompanied by a minimal test/E2E check in
  `compiler/tests/compiler_tests.rs` or `cune/tests/cli.rs`.
- Before reporting, you must run:
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1 -- --test-threads=1`
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1`
- When changing the runtime, codegen or semantics, additionally run
  `bench/honest_extra` and `polybench-honest` (sequentially, not in parallel with other
  measurements) and compare with previous numbers; a speed/memory regression must be
  explained or fixed.
- If a test is flaky, this is honestly stated in the report along with the rerun
  result. The TSan shared-object annotation fix should keep
  `e2e_channel_shared_immutable_class_tsan` stable; if it reappears, do not hide it.

## 6. Optimizations and language simplicity
- **cune is a lightweight language for programmers**: simple for the programmer and fast for
  the programmer. It must be genuinely fast through an understandable design, not through
  hyper-optimizations and huge complexity in the compiler/runtime.
- Do not add complicated special mechanisms "for a benchmark". If an optimization
  complicates the code, first prove that it gives a measurable win and does not break
  the language's simplicity; otherwise reject it.
- Optimize only what programmers actually use: ordinary loops,
  arrays, strings, `Map`, file I/O, recursion, functional operations. Do not
  add exotic fast paths for a single artificial case.
- Benchmark implementations must be short, clear and lightweight: do not bloat them with
  helper code for a tenth of a percent. No hardcoded answers, bypassing
  required logic, or tuning to a specific input/seed.
- Every optimization must be honest and reproducible: first confirm the
  hot path (profiler/callgrind/IR), then change codegen or the algorithm.
- Do not break memory semantics: RC/GC invariants, `iter_count`, string pools.
- For every speedup, check parity/reduced RSS and binary size.
- Memory claims must be backed by measurements (RSS/ASan/LSan), not estimates.

## 7. Git
- Do not perform destructive operations (`reset --hard`, `clean -f`, force push) and do not
  revert other people's uncommitted changes.
- Commit only when explicitly asked, in logical parts, with a clear message.
- Do not commit generated artifacts (`target/`, example binaries, benchmark caches).

## 8. Report format
Russian, short, no fluff: **Done / Verified (Verified scope) /
Not verified (Untested gaps) / Risk / Next steps**.
