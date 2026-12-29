# Contributing to cune (cubetitled)

Thanks for your interest in the project. The repository follows strict rules so
that the language, runtime and measurements remain reproducible and honest.

## Use of AI tools

AI assistants and coding agents are allowed for drafting, implementation,
review, documentation and tests. They do not replace the contributor's
responsibility:

- A **human** must review every changed line before opening a pull request.
- The human must understand the change and be able to explain why it is correct.
- The human must run the build and the tests, and paste the actual output into
  the pull request. Do not submit unreviewed AI output.
- AI may help write a test, but a human must verify that the test checks the
  intended behavior and is not weakened or skipped just to make the suite pass.
- Do not paste secrets, private data or confidential source code into an AI
  tool.
- In the pull request, list what AI helped with and what you reviewed yourself.
  The human contributor remains the author and owner of the change.

The detailed rules for automated agents are in [`AGENTS.md`](AGENTS.md).

## Build and tests

```bash
cd runtime  && cargo build --release
cd ../compiler && cargo build --release
cd ../cune && cargo build --release

# Tests (sequentially, with a memory limit)
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1 -- --test-threads=1
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1
```

Build the runtime in normal release mode before the sanitizer tests:
`cd runtime && cargo build --release`.

Requirements: Rust (`edition 2024`, verified on `1.96.1`), LLVM 21 (`opt-21`, `llc-21`,
`clang-21`, `lld-21`, verified on `21.1.8`).

## Mandatory rules

1. **Read the documentation before the code.** The documentation lives in the
   [cune wiki](https://github.com/cubetitled-ui/cune/wiki):
   [Language Reference](https://github.com/cubetitled-ui/cune/wiki/Language-Reference),
   [Memory Model](https://github.com/cubetitled-ui/cune/wiki/Memory-Model),
   [Versioning](https://github.com/cubetitled-ui/cune/wiki/Versioning),
   [Release Process](https://github.com/cubetitled-ui/cune/wiki/Release-Process) and
   [Codegen Map](https://github.com/cubetitled-ui/cune/wiki/Codegen-Map).
2. **Do not touch benchmark tasks.** Sources in `bench/blind/`,
   `bench/honest_extra/tasks/` and `polybench-honest/tasks/` are read-only when
   running the harness; they must not be modified, replaced or committed.
3. **Only proven claims.** In reports, pull requests and commits, give the exact
   commands and results. Do not claim a speedup, a fix or a passing test without
   running the check on the current tree.
4. **Honest measurements.** Identical inputs and output (checksum), sequential runs,
   a series of runs, no background load. If a number is noisy or unverified, say so
   explicitly.
5. **Tests for every behavior change.** Add a minimal unit/E2E test
   (ASan/LSan/TSan where appropriate). Never delete, skip or weaken a test to get a
   green run. Documentation (`README.md`, the wiki, `cune --help`, `cune doc`) is
   also a contract: if an example or a method list does not work, fix the code or the
   text and lock it in with a test.
6. **Be careful with memory and RC/GC.** Any runtime change must preserve the
   ownership, `iter_count` and cycle collector invariants; verify with sanitizer tests
   and RSS.
7. **Keep the repository clean.** Do not commit `target/`, example binaries,
   generated `.ll`/`.bc`/`.o` files, `bench/*/__pycache__`, local `packages/`, logs,
   scratch notes or temporary downloads.
8. **No secrets** in code, logs, commits, issues or pull requests.
9. **No surprise breaking changes.** Language behavior is specified in the wiki;
   use the language edition scheme in [Versioning](https://github.com/cubetitled-ui/cune/wiki/Versioning).

## Pull requests

- One logical change per pull request.
- Include a list of checks: which commands were run and what the outcome was
  (passed/failed), copied from the real output.
- State clearly if a test is flaky: its name, the symptom and the rerun result.
- For optimizations, give before/after (time, RSS, size), the command and the
  environment.
- Confirm that a human reviewed every line, including AI-assisted code.
- Do not push, tag or publish a release without the maintainer's approval; see
  [Release Process](https://github.com/cubetitled-ui/cune/wiki/Release-Process).

## Documentation and repository layout

- The documentation lives in the GitHub Wiki, not in a repository `docs/`
  directory.
- Root files are the project entry point and policies: `README.md`,
  `CHANGELOG.md`, `CONTRIBUTING.md`, `AGENTS.md`, `SECURITY.md`,
  `CODE_OF_CONDUCT.md`, `LICENSE`, `NOTICE`.

## License, security and community

- By contributing, you agree that your changes are licensed under MPL-2.0
  (see [`LICENSE`](LICENSE)).
- Do not put real secrets or private data in issues, logs or tests.
- Report vulnerabilities privately as described in [`SECURITY.md`](SECURITY.md).
- Behave according to [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md).
