# cune ergonomics: research and roadmap

> Historical research note. The current normative specification is [`CUNE_LANGUAGE.md`](CUNE_LANGUAGE.md).

Date: 2026-12-28. Goal: make writing cune code easier without losing speed or
making memory worse. Everything marked "done" is verified by tests/runs.

## 1. External research (LangSearch)

| Source | What it shows | Takeaway for cune |
|---|---|---|
| Stack Overflow Developer Survey 2025 (via [Garber Consulting](https://garberconsulting.net/ai_news/why-gleam-could-be-the-next-most-admired-programming-language-after-rust), [Physical AI News](https://physicalainews.com/why-gleam-could-be-the-next-most-admired-programming-language-after-rust/)) | Rust is the "most loved" language for the 10th year running — 72%, Gleam 70%, Elixir 66%, Zig 64%. Gleam is praised for its minimal syntax and first-class tooling. | A minimal language surface + strong tooling (`cune check/fmt/outline/test/repl`) matters more than exotic features. |
| [Stack Overflow Blog, 2024 results](https://stackoverflow.blog/2025/01/01/developers-want-more-more-more-the-2024-results-from-stack-overflow-s-annual-developer-survey) | Rust is the most admired language (83% in 2024), Python the most popular for learning; the community values type safety and tooling. | Explicit errors and good diagnostics are valued; do not trade them away for speed. |
| [Go Developer Survey 2024 H2](https://github.com/golang/website/blob/master/_content/blog/survey2024-h2-results.md), [Go Blog 2024 H1](https://go.dev/blog/survey2024-h1-results.md) | 93% of respondents are satisfied with Go; strengths are simplicity, a fast edit→run cycle, and first-class built-in tools. | Simplicity and a fast feedback loop come first; new features must not complicate the syntax. |
| [Go: design principles](https://syscook.dev/docs/backend/go/getting-started/go-introduction) | Few keywords, explicit errors as values, one obvious way to do things, built-in formatting/tests/dependencies. | Keep errors as values (`T!`/`or`/`?`), do not add exceptions or complex hierarchies. |
| [Rust Project Goals 2025H1](https://rust-lang.github.io/rfcs/3764-Project-Goals-2025h1.html) | Improving ergonomics (`Pin`, async, generators), tools, and build parameters is an ongoing process, not a one-off feature. | Invest in small everyday improvements and diagnostics. |
| [Zero Cost Abstractions (without.boats)](https://boats.gitlab.io/blog/post/zero-cost-abstractions/) | An abstraction must: not burden code that does not use it; generate optimal code; improve UX. | `const` and sugar must fold at compile time and not change the hot loop path. |
| [Choosing a Language](https://kovasap.github.io/docs/software-dev/choosing-a-language/) | Productivity is determined not only by syntax, but by tooling, time to result, and the ecosystem. | Continue `cune check --json`, `fmt`, `outline`, `repl`, `test`. |

Overall research conclusion: programmers have an easier time when (1) frequent constructs are short and
uniform, (2) errors are visible to the compiler and understandable, (3) the standard library
covers everyday tasks (output, formatting that does not require manual fighting),
(4) edit→run is fast, (5) there are no unexpected restrictions without a reason.

## 2. Own audit and hands-on probes

Checked with minimal programs via `cunec run` and the full `cargo test`:

1. **`[int].u64At(0)`** is described in the docs, but `infer_call_raw_lty` did not know `u64At` on an array.
   Inside `print`/`assert`/`let` it generated LLVM IR with `icmp eq void`, or printed
   `0`. Fixed (`types.rs`: `u64At -> Int`, `slice -> [T]`).
2. **`[int].join("-")`**, `[float].join`, `[bool].join` called `cune_arr_join_str`,
   which treated elements as `char*` — the program crashed. Typed
   `cune_arr_join_int/float/bool` were added to the runtime plus dispatch in codegen;
   `.join` for unsupported types is now a compile error.
3. **`Path("file.txt")`** was listed in the type table and section 15, but the parser/sema/codegen
   only understood `new Path("...")`; `Path("...")` silently produced `0`. Now both forms
   work through one codegen path; `Path` methods are verified.
4. **`print(optional)`**: a local `int?` printed an empty string, and `print(xs.get(9))`
   generated invalid LLVM IR. Now `print`/`eprint` accept only the documented printable types;
   otherwise a clear error with a hint to unwrap via `or`/`?`.
5. **An unknown method on a primitive** (for example `(7).toFixed(1)`) silently returned `0`.
   Now sema reports `unknown method '...' on value of type ...`.
6. **The documentation claimed "`;` is not required"**, but the parser requires `;` after
   ordinary statements. The document was fixed: `;` is required after `let`/expressions/`return`/
   `const`, except for block `if`/`switch`/`or {}`.
7. **`let xs = [1, 2]; xs[0] = 9;`** was rejected (“cannot mutate element of immutable
   'let' variable”), even though `xs.append(3)` was allowed and collections are reference types without CoW.
   The restriction was removed: `let` and parameters can mutate elements; `var` is needed to
   reassign the variable. Mutation during `for` is still forbidden.
8. **`or` has low precedence**: `d.get("a") or 0 == 1` parses as
   `d.get("a") or (0 == 1)`. The behavior was kept (it is needed for fallback expressions), but
   the rule `(opt or 0) == 1` is documented.
9. **No top-level `const`** (noticed while writing Benchmarks Game). Added:
   `const NAME = expr;`, `const NAME: T = expr;`, optionally `pub`, embedded in the IR
   at codegen time and folded by LLVM — zero runtime cost.
10. **Float formatting**: added `float.toFixed(digits) -> str` (rounding via
    `format!("{v:.p$}")`) so that percentage rounding does not have to be written by hand.
11. **Binary stdout**: added `io.writeBytes(bytes: [int])` — no need for the trick
    `fs.writeBytes("/dev/stdout", ...)`.

## 3. What was added in this round

| Feature | Where | Verification |
|---|---|---|
| top-level `const` (with and without a type, `pub`, references to previous constants) | `ast.rs`, `lexer.rs`, `parser.rs`, `sema.rs`, `llvm_codegen/` | `e2e_top_level_const_asan` |
| `Path("...")` without `new` | `sema.rs`, `llvm_codegen/{types,calls}.rs` | `e2e_ergonomics_path_join_tofixed_writebytes_let_mutation_asan` |
| `.join(sep)` for `[str]`, `[int]`, `[float]`, `[bool]` + an error for the rest | `runtime/src/lib.rs`, `llvm_codegen/calls.rs`, `sema.rs` | same test |
| `float.toFixed(precision)` | `runtime/src/lib.rs`, `llvm_codegen/{types,calls}.rs`, `sema.rs` | same test |
| `io.writeBytes(bytes: [int])` | `runtime/src/lib.rs`, `llvm_codegen/{types,calls,mod}.rs`, `sema.rs` | same test |
| `format(template, ...)` (`%d`, `%s`, `%f`, `%.Nf`, `%%`) | `lib.rs` (`parse_format_template`), `sema.rs`, `llvm_codegen/{types,calls}.rs` | `e2e_format_builtin_and_io_read_bytes_asan` |
| `io.readBytes() -> [int]!` | `runtime/src/lib.rs`, `llvm_codegen/{types,calls,mod}.rs`, `sema.rs` | `e2e_format_builtin_and_io_read_bytes_asan` |
| Element mutation through `let`/a parameter; the guard against mutation during `for` is kept | `sema.rs` | `e2e_ergonomics_...` |
| `[int].u64At`/`.slice` in type inference | `llvm_codegen/types.rs` | `e2e_ergonomics_...` |
| Compile errors instead of a silent `0`/invalid IR for unknown methods and `print` of unsupported types | `sema.rs` | `sema_rejects_unprintable_and_unknown_primitive_methods` |

## 4. Roadmap: what to add, what to remove/simplify

### Add (in descending order of benefit/cost)

| Priority | Idea | Why | Cost/risk |
|---|---|---|---|
| ~~P0~~ done | **`format(template, ...)`** with specifiers `%d`, `%s`, `%f`, `%.Nf`, `%%` (parsed at compile time) | Removes manual concatenation and `+0.5`; for a float without a precision — `cune_fmt_float` | Low/medium; the hot interpolation path is untouched |
| P0 | **Standard regex** (or a thin wrapper over a Rust implementation in the runtime) | The main barrier for text tasks and Benchmarks Game | Medium/high; regex must not end up in binaries that do not use it (LLVM already dead-strips) |
| P1 | **Bigint** (an extensible `int` or `BigInt` in the stdlib) | Needed for cryptography, `pidigits`, exact arithmetic | Medium; a separate type, do not change `int` (i64) |
| P1 | **Byte view of strings without 8× bloat** (`[u8]`/`bytes` view) | `.bytes()` on 10 MB = 80 MB; BG reverse-complement RSS 181 MB | Medium/high; a new type or a view API is needed |
| ~~P1~~ done | **Direct stdin byte input** `io.readBytes() -> [int]!` | Symmetry with `io.writeBytes`; binary protocols | Low |
| P1 | **Named arguments with defaults for user functions** | Currently only positional calls (except classes) | Medium; need to change argument inference/order without losing speed |
| P2 | **`str[index]` as a byte/fast ASCII access** | Currently Unicode semantics; expensive for parsers; `byteAt` already exists but is slow | Medium; an explicit API like `asciiAt` is needed |
| P2 | **`for i in start..end step k`** and `while let` | Frequent loops | Low |
| P2 | **`debug(x)`/formatting optionals in `print`** | Handy for debugging | Low; extend `fmt_value_into` for `Opt` |

### Remove / replace / simplify

| What | Decision | Why |
|---|---|---|
| The `var` requirement for `xs[0] = ...` | **Removed** | Contradicted the reference semantics of collections without CoW and `.append()` on `let`; got in the way of writing code |
| `fs.writeBytes("/dev/stdout", ...)` as a way to output | **Replaced** with `io.writeBytes` | Removes the platform hack and extra path checks |
| Manual rounding of percentages/numbers | **Replaced** with `float.toFixed(n)` | Less code, no hand-made `+0.5` |
| `Path("...")` vs `new Path("...")` | **Unified**: both forms | Docs and reality match; less noise when creating paths |
| Silent `0` for unknown methods and `print` of unsupported types | **Replaced with compile errors** | An error should show up at compile time, not as an LLVM crash/garbage |
| The syntax description with optional `;` in the docs | **Description fixed** | The actual parser requires `;` after ordinary statements; the docs no longer lie |
| Codegen of `let` restrictions for elements | **Removed from sema** | Fewer exceptions, uniform rules for collections |

### What NOT to change for the sake of speed

- `int` stays 64-bit; bitwise operations and arithmetic are direct LLVM instructions.
- `const` is embedded at codegen time and folded by `opt-21`; there are no globals at runtime.
- `Path("...")`, `.toFixed`, `.join` — compile-time selection of a concrete runtime function, no dynamic dispatch.
- Do not touch bounds checks/BCE and view-hoisting without callgrind proof; new features must not change the IR of hot loops.

## 5. Verification after the changes

- `compiler`: 156 integration + 1 unit tests (see the final report).
- `cune`: 9 unit + 8 CLI tests.
- `honest_extra` and `polybench-honest` are re-run on the final binary; results are in
  `NOTES.md` and `README.md`.
