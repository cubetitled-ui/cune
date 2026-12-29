# Contributing to cune (cubetitled)

Thanks for your interest in the project. The repository follows strict rules so that
the results for the language, runtime and measurements remain reproducible and honest.

## Build and tests

```bash
cd runtime  && cargo build --release
cd ../compiler && cargo build --release
cd ../cune && cargo build --release

# Tests (sequentially, with a memory limit)
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1
```

Requirements: Rust (`edition 2024`, verified on `1.96.1`), LLVM 21 (`opt-21`, `llc-21`,
`clang-21`, `lld-21`, verified on `21.1.8`).

## Mandatory rules

1. **Read the documentation before the code.** Language syntax and behavior —
   [`docs/CUNE_LANGUAGE.md`](docs/CUNE_LANGUAGE.md); codegen structure —
   [`docs/codegen_map.md`](docs/codegen_map.md).
2. **Do not touch benchmark tasks.** Sources in `bench/blind/`,
   `bench/honest_extra/tasks/` and `polybench-honest/tasks/` are read-only when
   running the harness; they must not be modified, replaced or committed.
3. **Only proven claims.** In reports/PRs/commits, give the exact commands
   and results. Do not claim a speedup or a fix without running the check.
4. **Honest measurements.** Identical inputs and output (checksum), sequential runs,
   a series of runs, no background load. If a number is noisy or unverified, say so
   explicitly.
5. **Tests for every behavior change.** Add a minimal unit/E2E test
   (ASan/LSan/TSan where appropriate).
   Documentation (`README.md`, `docs/`, `cune --help`, `cune doc`) is also a contract:
   if an example or a method list in it does not work, that is a bug; fix the code or the text
   and lock it in with a test.
6. **Be careful with memory and RC/GC.** Any runtime change must preserve the
   ownership, `iter_count` and cycle collector invariants; verify with sanitizer tests and RSS.
7. **Do not commit artifacts:** `target/`, example binaries, `bench/*/__pycache__`,
   local `packages/`, logs.
8. **No secrets** in code, logs, commits or issues.

## Pull request

- One logical change per PR/commit.
- Include a list of checks: which commands were run and with what outcome (passed/failed).
- Do not hide known flaky tests: give the name, the symptom and the rerun result.
- For optimizations, give before/after (time, RSS, size), the command and the environment.

Detailed rules for AI agents are in [`AGENTS.md`](AGENTS.md).
