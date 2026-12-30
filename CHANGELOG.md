# Changelog

All notable changes to cune are recorded here. Versions use
`YY.N<letter> "<Seal>"`; see
[Versioning](https://github.com/cubetitled-ui/cune/wiki/Versioning).

## [Unreleased] — 26.1a "Uruk"

### Added

- Soundness hardening and 19 regression tests in
  `compiler/tests/soundness_regressions.rs`: string-pool aliasing, loop
  bounds/overflow, `spawn` type checks, cross-thread string messages,
  `Map.values` for non-8-byte values, sort comparator mutation and fallible
  returns.
- `Channel<int>` codegen now calls `cune_chan_send_i64` /
  `cune_chan_recv_i64` instead of the generic raw path.
- Permanent `Bytes` integration test (`e2e_bytes_type_asan`); fallible values
  in string interpolation now print as `ok: ...` / `error: ...` instead of
  producing invalid LLVM IR.
- Local `const` inside functions as an immutable local binding.
- `print`, `eprint`, `format("%s")` and `str()` for printable `Optional` and
  `Fallible` values (`null`, `ok: <value>`, `error: <message>`).
- `print`/`str` for `Set` and `Map` values, with temporary collection cleanup.
- `fs.readText`, `fs.writeText` and `fs.appendText` aliases.
- `fs.lines(path) -> [str]!` (fallible line reader).
- `did you mean` suggestions for misspelled `fs.*` and `path.*` functions.
- `cunec --version`, `cunec --help`, and language edition in `cune --version`.
- A separate GitHub Wiki source tree for the language reference, memory model,
  benchmarks, versioning, releases and licensing.
- `CHANGELOG.md`, `NOTICE`, `SECURITY.md`, `CODE_OF_CONDUCT.md` and GitHub
  issue/pull-request templates.
- `examples/ergonomics.cn` and `examples/README.md`.
- `build.sh` as the single release build entry point and `install.sh` for
  installing `cune`, `cunec` and `libcune_rt.a`.
- GitHub Actions CI and binary-release workflows; tag pushes build and attach a
  Linux x86_64 archive.
- Runtime lookup now checks `CUNE_RUNTIME_LIB`, the executable directory and
  the installed `<prefix>/lib/cune/libcune_rt.a` layout before the Cargo tree.
- Minimal syntax highlighting for VS Code, Neovim and Vim in `editors/`.
- AI policy in `CONTRIBUTING.md` and `AGENTS.md`: AI tools are allowed, but a
  human must review every line and run all checks before a pull request.

### Fixed

- TSan annotations around shared-object reference-count release, removing the
  intermittent data-race report in `e2e_channel_shared_immutable_class_tsan`.

### Changed

- Version format is now `YY.N<letter>` (for example `26.1a`): two-digit year,
  base release `1`..`10`, and lowercase subrelease letter `a`..`z`. The optional
  human name may change or stay the same. The language edition is a separate
  field.
- Documentation moved out of the repository `docs/` directory to the GitHub
  Wiki; old historical research notes were removed from the repository.
- Benchmark status labels use lowercase `ok`, `slower`, `not ok`, `no data`.
- README is a short entry point with links to the wiki.

## [0.1.0] - 2026-12-29

Initial public prototype before the edition-calendar versioning scheme:
`cunec` compiler, `libcune_rt.a` runtime and the `cune` project tool, MPL-2.0
license and English documentation.
