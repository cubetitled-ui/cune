# cune

cune is a compiled programming language with automatic memory management, safe tasks and native code generation through LLVM 21. It is maintained by **cubetitled** and licensed under **MPL-2.0**.

The compiler (`cunec`) and runtime (`cune_rt`) are written in Rust. The repository contains no third-party crates and no C codegen or C runtime.

## Documentation

The documentation lives in the GitHub Wiki:

**https://github.com/cubetitled-ui/cune/wiki**

Key pages:

- [Language Reference](https://github.com/cubetitled-ui/cune/wiki/Language-Reference) — normative v1 specification
- [Memory Model](https://github.com/cubetitled-ui/cune/wiki/Memory-Model)
- [Versioning](https://github.com/cubetitled-ui/cune/wiki/Versioning)
- [Release Process](https://github.com/cubetitled-ui/cune/wiki/Release-Process)
- [Benchmarks](https://github.com/cubetitled-ui/cune/wiki/Benchmarks)
- [Licensing](https://github.com/cubetitled-ui/cune/wiki/Licensing)

The repository itself keeps only the policy and project files: `README.md`, `CHANGELOG.md`, `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`, `LICENSE` and `NOTICE`. The wiki source is maintained in a separate local wiki repository, as GitHub requires.

## Quick start

Requirements: `rustc`/`cargo` (edition 2024; verified on `1.96.1`) and LLVM 21 (`opt-21`, `llc-21`, `clang-21`, `lld-21`; verified on `21.1.8`).

```bash
# One build for runtime + compiler + project tool
./build.sh

# Run examples from the repository root
./compiler/target/release/cunec run examples/hello.cn
./compiler/target/release/cunec run examples/ergonomics.cn
./compiler/target/release/cunec run examples/task_cli.cn -- examples/tasks.csv

# Install cune + cunec + libcune_rt.a into ~/.local (or PREFIX=/custom)
./install.sh
cune --version
cunec --version
cune new demo && cd demo && cune run
```

`./install.sh` accepts `--prefix DIR` and `--no-build`. On a machine with limited
RAM, set `CUNE_JOBS=1` (default) or
`CARGO_PROFILE_RELEASE_OPT_LEVEL=1 ./build.sh` for a lighter compiler build.

Editor highlighting (VS Code and Neovim/Vim) is in [`editors/README.md`](editors/README.md).

## Tests

```bash
cd runtime && cargo build --release
cd ..
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1 -- --test-threads=1
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1
```

Last check (2027-01-01): compiler **1 unit + 190 integration tests passed** (171 compiler tests + 19 soundness regressions); `cune` **9 unit + 10 CLI tests passed**. Detailed benchmark numbers and caveats are in the wiki [Benchmarks](https://github.com/cubetitled-ui/cune/wiki/Benchmarks) page.

## Version

cune releases use `YY.N<letter>`, optionally followed by a human name:

```text
cune 26.1a "Uruk" (language edition 1)
cunec 26.1a "Uruk" (language edition 1)
```

`26` is the year 2026, `1` is the base release (`1`..`10`), and `a` is the subrelease (`a`..`z`). The language edition is a separate field. The quoted name is optional and may change or stay the same. See [Versioning](https://github.com/cubetitled-ui/cune/wiki/Versioning) and [Release Process](https://github.com/cubetitled-ui/cune/wiki/Release-Process).

## License and community

- License: **MPL-2.0** — [`LICENSE`](LICENSE), [`NOTICE`](NOTICE)
- Security: [`SECURITY.md`](SECURITY.md)
- Code of conduct: [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md)
- Contributing: [`CONTRIBUTING.md`](CONTRIBUTING.md)
- Changelog: [`CHANGELOG.md`](CHANGELOG.md)

Repository: <https://github.com/cubetitled-ui/cune>
