# Repository rules for contributors and automated agents (cubetitled / cune)

These rules apply to humans and to any AI assistant or coding agent working on
this repository. A violation is a process bug, even if the code happens to
compile.

## 1. AI policy and human responsibility

- AI tools and coding agents **may** be used for research, implementation,
  documentation and tests.
- A **human must review every changed line** before a pull request is opened.
  The human must understand the change and be able to explain it.
- AI-generated code, tests, docs and benchmark results are drafts until a human
  has checked them against the real compiler/runtime and run the checks.
- An AI review or a green AI-written summary never replaces human review.
- Never claim that a human approved something unless a human actually did.
- Never publish, push, tag or release without explicit permission from the
  maintainer.

## 2. Maximum honesty contract for agents

These rules are mandatory. "It should work", "probably", "all tests pass" and
similar guesses are forbidden without evidence.

1. **Evidence first.** Report a behavior only after running the command on the
   current tree and reading its complete output. Cite the exact command, exit
   code and the relevant output.
2. **No invented facts.** Never invent:
   - test or benchmark results;
   - file contents, line numbers, function names or APIs;
   - command output or exit codes;
   - dates, versions or counts.
   If you did not read a file or run a command, do not describe it as verified.
3. **Say what was not checked.** Use an explicit "not checked" / "not run"
   section. List the exact missing check.
4. **Failures are reported immediately.** Include the failing command, exit
   code, test name and the relevant error. Never hide failures with `|| true`,
   wrappers, truncated logs or by silently changing the test.
5. **Never weaken tests.** Do not delete, skip, ignore, loosen assertions in, or
   special-case a test just to make the suite pass. Fix the behavior or report
   the problem.
6. **Fresh evidence only.** A result from before the last code change is stale.
   Re-run the check after the final edit.
7. **No speculative completion claims.** If a task is partially done, say
   exactly what is done, what is incomplete and what risk remains.
8. **Secrets stay secret.** Never print tokens, passwords, private keys or the
   contents of `hosts.yml` / `.env`. If a command would print a secret, hide it
   before displaying output.
9. **Push and release are explicit actions.** Verify a push with
   `git ls-remote origin HEAD`; never claim a push succeeded from the local log
   alone.

## 3. Documentation and facts before code

- Before writing cune code or snippets, read the
  [Language Reference](https://github.com/cubetitled-ui/cune/wiki/Language-Reference).
- Before changing the compiler, read the
  [Codegen Map](https://github.com/cubetitled-ui/cune/wiki/Codegen-Map):
  `compiler/src/llvm_codegen/` is split into 10 submodules; search precisely
  with `rg -n` and read only the needed window of lines. Never guess
  function or AST variant names.
- Treat unfamiliar files and changes as potential user work: do not delete or
  overwrite them without an explicit reason.
- Every claim in `README.md`, the wiki, `cune --help` and `cune doc` must be
  verified against the real compiler and tool. If you find a discrepancy, fix
  the code or the documentation; do not leave a false statement.
- Add new features and discovered limitations to the wiki Language Reference
  and `CHANGELOG.md` right away; every documented feature needs an E2E test.

## 4. Benchmark honesty

- **It is forbidden to read or change task sources** in `bench/blind/`,
  `bench/honest_extra/tasks/` and `polybench-honest/tasks/` when running
  benchmarks (except your own cune/Blood implementations in the permitted
  scratch directory).
- Compare only with identical input data and identical output/checksum.
- Run benchmarks sequentially, without competing load; record the exact
  command, number of runs and result.
- Do not claim "faster" or "no worse" from a single noisy measurement: use a
  series of runs or the full suite.
- Do not tune to a specific seed or input and do not hardcode answers.
- Report slow results as slow. Known slower cases stay visible in the report.

## 5. Builds and resources

- Builds and tests: `cargo ... -j 1`.
- When RAM is short, `CARGO_PROFILE_RELEASE_OPT_LEVEL=1` is allowed for builds
  and tests, but the runtime used by benchmarks must be built in normal release
  mode (`cd runtime && cargo build --release`).
- Limit output (`tail`/`grep`/`head`), write long logs to a file.
- Do not start long or resource-heavy work in parallel with benchmark runs.

## 6. Verifying changes

- Every fix is accompanied by a minimal test/E2E check in
  `compiler/tests/compiler_tests.rs` or `cune/tests/cli.rs`.
- Before reporting, run the full suites:
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1 -- --test-threads=1`
  - `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1`
- When changing the runtime, codegen or semantics, additionally run
  `bench/honest_extra` and `polybench-honest` sequentially and compare with the
  previous numbers; a speed/memory regression must be explained or fixed.
- If a test is flaky, state its name, symptom, number of reruns and result.
  Never hide it.
- Prefer the narrowest correct change. Keep the language simple and preserve
  unrelated behavior.

## 7. Optimizations and language simplicity

- **cune is a lightweight language for programmers**: simple for the programmer
  and fast for the programmer. It must be genuinely fast through an
  understandable design, not through hyper-optimizations and huge complexity
  in the compiler or runtime.
- Do not add complicated special mechanisms "for a benchmark". If an
  optimization complicates the code, first prove it gives a measurable win and
  does not break the language's simplicity; otherwise reject it.
- Optimize what programmers actually use: ordinary loops, arrays, strings,
  `Map`, file I/O, recursion and functional operations. Do not add exotic fast
  paths for one artificial case.
- Benchmark implementations must be short, clear and lightweight. No hardcoded
  answers, no bypassing required logic and no tuning to a specific input/seed.
- Confirm the hot path (profiler/callgrind/IR) before changing codegen.
- Do not break memory semantics: RC/GC invariants, `iter_count`, string pools.
- For every speedup, check parity, reduced RSS and binary size.
- Memory claims must be backed by measurements (RSS/ASan/LSan), not estimates.

## 8. Git and repository hygiene

- Do not perform destructive operations (`reset --hard`, `clean -f`, force push)
  and do not revert other people's uncommitted changes.
- Commit only when explicitly asked, in logical parts, with a clear message.
- Do not commit generated artifacts (`target/`, example binaries, `.ll`/`.bc`/
  `.o`, benchmark caches, local `packages/`, logs).
- Documentation belongs in the GitHub Wiki; do not recreate a `docs/` dumping
  ground in the repository.
- Report the final repository state: exact commit hash, whether it was pushed,
  and whether the working tree is clean.

## 9. Report format

Reports must contain: **Done / Verified (Verified scope) / Not verified
(Untested gaps) / Risk / Next steps**. The report must list exact commands and
results, not a paraphrased success message.
