# Language model based on the cune sketch (v3)

> Historical research note. The current normative specification is [`CUNE_LANGUAGE.md`](CUNE_LANGUAGE.md).

> This document describes **your** model from the sketch, not mine. I adapt:
> I apply the conclusions of the memory research only where they are compatible with your taste.

## 1. What is already visible in the sketch (and accepted as is)

| Construct | Meaning |
| :--- | :--- |
| `class Config(pub let x: int = 1);` | user type — **a class, a reference**; `;` = empty body |
| `pub let` / `var` fields | `let` = immutable field, `var` = mutable |
| `var fn` | a method that changes the object's state (the only way to mutate) |
| `let` / `var` variables | `var` = the right to change it (including passing `sortByTime(var tasks)`) |
| `or return` / `or fail` / `or err {}` | explicit handling of absence/error |
| `T!` | a value or an error; `-> !` = unit or an error |
| `read<Config>(path)` | generics, the type is not passed as a value |
| `Path \| str` | explicit union instead of implicit conversion |
| `switch x { .Ready -> ... }` | short enum variants, `->` branches |
| `for !cond { }` | `for` in the role of `while` (your decision; grammar: `for` expr `{`) |
| `{expr}` and `{expr=}` | interpolation and debug form |
| `0..n`, `tasks[-1]`, `tasks[..2]` | ranges, negative indices, slices |
| `defer file.close();` | run on leaving the scope |
| `new Task(...)` | creating a class instance |

## 2. What memory model follows from this

**User types** (what you write with `class`):
- always heap objects with identity: `b = a` is the same object;
- can have cycles (`Task.blockedBy ↔ Task`) → cycle pool;
- 8-byte header, `rc`/`icnt`, local per-task cycle collection (the memory research applies unchanged).

**Built-in values** (`int`, `float`, `bool`, `str`, `char`, arrays `[]`, `Map`):
- value semantics (logical copy), implemented with CoW and reuse when `rc == 1`;
- they have no identity → they do not create cycles (an array can contain classes; then cycles go through the elements, and that is already a class graph).

**`var` = the right to mutate**, not a kind of memory:
- `var fn` is required on a method that changes fields;
- `var` on a parameter and at a call site (`sortByTime(var tasks)`);
- mutating a field without `var fn` is a compiler error;
- mutating an array element requires `var` on the array.

**Immutability = sendable** (compatible with the concurrency research):
- a class all of whose fields are `let` (transitively) and which has no `var fn` is **deeply immutable** → it can be shared between tasks (atomic rc, read-only);
- a class with `var` fields/methods **never leaves its task**;
- `Config` from the sketch is sendable, `Task` is not. The sketch itself already distinguishes them.

**Tasks:**
- mutable objects live in one task; exchange is by messages of immutable values;
- the cycle pool is private to a task → no global STW;
- concurrency does not change the language surface (no `thread`, `mutex`, `atomic`, `unsafe`).

## 3. Fixed rules §3

1. **`or`** — a built-in operator for `T?` and `T!`, without a `Try` trait. On `T?`, the `or err { }` block is forbidden at compile time. `or return ...` is allowed.
2. **`-> !`** = void or an error.
3. **`Error`** — one built-in type with `pub let message: str`.
4. **There are no union types** (`Path | str` does not exist): the stdlib has ordinary overloads for `Path` and `str`.
5. **Mutation in `for`:** direct mutation of the iterated collection in the loop body is a compile error; mutation through an alias is a runtime error.
6. **`let`/`var`:** mutating methods are marked `var fn`; calling a `var fn` on a `let` variable is forbidden by the compiler.
7. **Serialization** (`json/toml/csv.write`): only `pub` fields; on cyclic references an `Error` is returned.

## 3a. What these rules do not yet determine (needs a decision)

All items of §3a are closed (decision by cune + DeepSeek). We record them:

1. **`or` RHS:** for `T?` — a default value, `return`, `fail`, `break`, `continue`, `or { ... }`; `or err { ... }` is forbidden by the compiler. For `T!` — the same plus `or err { ... }`.
2. **Mutation in `for` through an alias** → `panic` (not `Error`).
3. **`fail` outside `-> !` / `-> T!`** → compile error.
4. **`defer`:** LIFO; runs on `return` and `fail`, not on `panic`.
5. **Privacy:** at the class level (instances of the same class can see each other's private fields).
6. **`{x=}` for a class:** the class name + only `pub` fields (`Task(title="...")`), private data does not leak into logs.
7. **`json.write`:** only `pub` fields; a cycle error is raised if there is a cycle among the `pub` fields.
8. **TOML/JSON:** extra keys are ignored (`strict = true` → `Error`); both `appName` and `app_name` → `Error`; `as "..."` works for reading and writing and disables auto-matching for the field.
9. **Defaults vs file:** missing key → default (or `Error` if there is no default); explicit `null` only for `T?`, for `T` it is an `Error`.
10. **Instantiation:** only `new ClassName(...)`, no struct literals.
11. **`main`:** `fn main()` → exit code 0; `fn main() -> !` → on `fail` prints `err.message` to stderr and exits with code 1; explicit exit is `sys.exit(code)`.
12. **Indices and slices:** `a[i..j]` — clamp + a new copy (`i >= j` → `[]`); `a[i]`/`a[-1]` out of bounds → `panic`; the safe way is `a.get(i) -> T?`.
13. **`{expr=}`:** assignment is not an expression, so a single `=` before `}` (except `==`, `!=`, `<=`, `>=`) is unambiguously parsed as the debug format.
14. **`read<T>`/`write`:** built-in compiler codegen over `pub` fields, without a `Deserialize` trait.
15. **Initialization order:** header fields left to right → body fields top to bottom.

## 3b. Noticed contradictions (honestly, before implementation)

1. **Array values (CoW) vs "mutation through an alias → panic" (resolved for the compiler).** Option **(a) CoW** was chosen: `[T]` is a value with copy-on-write (`CuneArr`). `var alias = tasks; alias.append(x)` copies the buffer when `rc > 1`, so the iterated `tasks` does not change and there is no memory corruption. Direct mutation of the iterated collection in the body of `for x in tasks` is still a **compile error** (`sema.rs`).
2. **`panic` and `defer`:** since `panic` does not run `defer`, a panic on an index/alias will leave open files and the like until the process exits. This is an acceptable simple choice, written down explicitly.
3. **`or fail` on `T?`:** is type-correct only in a function returning `!`/`T!`; otherwise a compile error (a consequence of item 3).

## 4. What from my research remains applicable

- `rc_icnt_v2` for all classes (all objects are references) — **yes**, verified.
- A per-task cycle pool + task isolation — **yes**, verified in the C prototype.
- "`struct` is copied / `class` is shared" — **not needed**: you have only classes; built-in values are copied.
- Inheritance — an open question; I do not impose my recommendation.
- Residual RC + `rc > icnt` cycle collection also works for a fully reference-based model.

## 5. What is honestly unresolved (your decision, not mine)

- Class inheritance: yes/no.
- Dynamic dispatch: always virtual / traits only.
- `mut` style: `var fn` is already chosen (accepted).
- Error syntax: `T!` + `or` (accepted), but the error type is not defined.
- One `str` type and one `int` type (accepted) — are there `i8..u64`, `f32/f64`?
- Concurrency: tasks + channels / something else (most likely what is in the research).
