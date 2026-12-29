# The cune language — reference

> Status: normative v1 specification (2026-12-29). Compiler `cunec` (Rust + LLVM 21), runtime `libcune_rt.a` (Rust).
> This document describes the implemented subset, not a wish list. Limitations are listed at the end.
> Other documents under `docs/` are historical research notes and do not override this specification.

## 1. Running

```bash
cd runtime  && cargo build --release     # once: libcune_rt.a
cd compiler && cargo build --release     # cunec
./target/release/cunec run ../examples/hello.cn
```

More convenient via the `cune` project tool (similar to cargo):

```bash
cune new hello && cd hello && cune run
cune doc            # full manual on commands and cune.toml
```

`cune` must be in `PATH` (for example, `~/.local/bin/cune`).

## 2. Program structure

- A `.cn` file consists of `import core.x;`, declarations (`const`, `fun`, `class`, `enum`, `trait`, `impl`) and `fun main()`.
- Entry point: `fun main()` (exit code 0) or `fun main() -> !` for errors.
- Comments: `// line` and `/* block */`.
- `;` is required after ordinary statements (`let`, `var`, expression, `return`, `const`, etc.). After block expressions (`if`, `switch`, `or { ... }`, `or err { ... }`), `;` may be omitted.

```cune
import core.fs;

fun main() {
    print("hello");
}
```

## 3. Types

| Type | Notation | Example |
| :-- | :-- | :-- |
| Integer | `int` (i64) | `42`, `-7` |
| Fractional | `float` (f64) | `3.5` |
| Boolean | `bool` | `true`, `false` |
| String | `str` | `"text"` |
| Path | `Path` | `Path("file.txt")` |
| Array | `[T]` | `[1, 2, 3]`, `[]` |
| Set | `{T}` | `{1, 2}`, `{}` |
| Map | `Map<K, V>` or `[K: V]` | `["a": 1]`, `[:]` |
| Optional | `T?` | `int?`, `Node?`, `null` |
| Fallible | `T!` | `int!`, `!` (unit error) |
| Class | class name | `Task` |
| Trait | trait name | `Describable` |
| Enum | enum name | `Status` |
| Channel | `Channel<T>` | `Channel<int>` |
| File | `File` | `core.fs` |

`Map` keys are `int` or `str`; values are value types (`int`, `float`, `bool`, `str`, `enum`, `Path`) and classes (`Class`).
Classes inside `[Class]`, `{Class}` and `Map<K, Class>` participate in the cycle graph and are collected automatically.

## 4. Variables and mutability

```cune
let name = "cune";      // immutable
var count = 0;          // mutable
count += 1;
count *= 3;
count /= 2;
count %= 5;
```

A `let` variable of a class type still allows mutating the object through fields (`var` fields), but not reassigning the reference itself.
Arrays, `Set` and `Map` are reference collections: their elements can be modified and mutating methods called through a `let` variable or an ordinary function parameter; `var` is only needed to reassign the variable itself.

### Constants

```cune
const LIMIT = 10;
const NAME: str = "cune";
const GREETING = "hi " + NAME;

fun main() {
    print("{GREETING}: {LIMIT}");
}
```

At the top level, `const` is evaluated at compile time (LLVM folds the expression) and has no runtime overhead. A top-level constant may refer to literals and previously declared constants; `pub const` is available when a module is imported. The type may be given explicitly (`const X: int = 1;`).

Inside a function, `const` declares an immutable local binding and is an alias for `let`:

```cune
fun main() {
    const limit = 10;
    const step: int = 2;
    print(limit + step);
}
```

## 5. Operators

Arithmetic `+ - * / %`, bitwise `& | ^ << >> >>> ~` (for `int`, with compound forms `&= |= ^= <<= >>= >>>=`), comparison `== != < <= > >=`, logic `&& || !`, ranges `a..b` and `a..=b`.
Comparison chains are allowed: `0 < x <= 10`.
`+` concatenates strings.

```cune
let s = "a" + "b";
let in_range = 0 < n <= 100;
```

## 6. Strings and interpolation

```cune
let who = "world";
print("hello, {who}!");        // hello, world!
print("{who=}");              // who=world  (debug form)
```

String methods: `.trim()`, `.strip()`, `.upper()`, `.lower()`, `.split(sep)`, `.replace(from, to)`,
`.contains(sub)`, `.startsWith(p)`, `.endsWith(s)`, `.len()`, `.byteLen()`, `.byteAt(i)`, `.byteSlice(start, end)`, `.u64At(byteOffset)`, `.bytes() -> [int]`, `.isEmpty()`, `.find(sub) -> int?`, `.findFrom(sub, start) -> int?`,
`.slice(start, end)`, `.repeat(n)`, `.reverse()`, `.chars() -> [str]`, `.lines() -> [str]`.
`float` has `.toFixed(digits: int) -> str` — a fixed number of digits after the decimal point, for example `(3.14159).toFixed(2)` → `"3.14"`.
Indexing `s[i]`, `s[-1]` and slicing `s[i..j]` work by Unicode characters (UTF-8 safe).
The `in` operator works for `{T}`, `[T]`, `Map` (by keys) and `str` (substring).

## 7. Control flow

```cune
if x > 0 {
    print("positive");
} else if x == 0 {
    print("zero");
} else {
    print("negative");
}

for i in 0..10 { }        // 0..9
for i in 0..=10 { }       // 0..=10
for item in items { }
for i, item in items { }  // index and element of the array
for k, v in map { }       // key and value of the map
while cond { }            // conditional loop (alias for `for cond { }`)
for true {               // "while": conditional loop (`for !cond` = while !cond)
    break;
}
```

`if` also works as an expression (`else` is required):

```cune
let sign = if x > 0 { "pos" } else if x < 0 { "neg" } else { "zero" };
```

`break` and `continue` work from nested blocks (local values are released correctly).

`switch` works on `enum`, `int`, `str` and `bool`:

```cune
let label = switch status {
    .Ready -> "ready",
    .Blocked -> "blocked",
    .Done -> "done",
};

let http = switch code {
    200 -> "OK",
    404 -> "Not Found",
    _ -> "Other",
};
```

## 8. Errors as values

A function with `T!` returns a value or an error. Handling via `or`:

```cune
fun parse(n: int) -> int! {
    if n < 0 { fail "negative"; }
    return n;
}

let x = parse(3) or -1;            // default value
let y = parse(-1) or err e {       // error block
    print(e.message);
    return;
};
parse(5) or fail;                 // propagate the error further
parse(5) or return;               // leave the function
```

`fail "msg"` in `main() -> !` terminates the program with a non-zero code.
An optional value is unwrapped in the same way: `opt or 0`, `opt or err e { ... }`, `opt or return`.

The `?` operator propagates an error (or `null` for `T?`) out of the current function:

```cune
fun parsePositive(text: str) -> int! {
    let n = int(text)?;          // an error from int() leaves parsePositive
    if n <= 0 { fail "not positive"; }
    return n;
}

fun lookup(m: [str: int], k: str) -> int? {
    let v = m.get(k)?;           // null leaves lookup
    return v * 2;
}

fun main() -> ! {
    let n = parsePositive("42")?;   // in main() -> ! the error is printed and gives exit code 1
    print(n);
}
```

`?` on `T!` requires the enclosing function to return `!` or `T!`; `?` on `T?` requires a `T?` return type.
The `or` operator has low precedence: in a comparison the result must be parenthesized — `(m.get(k) or 0) == 1`, otherwise the `0` comparison goes into the right-hand side of `or`.

## 9. Functions

```cune
fun add(a: int, b: int) -> int {
    return a + b;
}

fun square(x: int) -> int => x * x;   // single-line form
```

- Named arguments at call sites: `new Config(appName = "x")` (see classes).
- `defer expr;` evaluates the expression when leaving the scope.
- Closures are first-class values. The function type is written as `fun(int, int) -> int` (without `->`, the return type is `unit`):

```cune
fun apply(f: fun(int) -> int, x: int) -> int {
    return f(x);
}

fun makeAdder(n: int) -> fun(int) -> int {
    return (x: int) => x + n;
}

fun main() {
    let inc = (x: int) => x + 1;
    let add10 = makeAdder(10);
    print(inc(5));              // 6
    print(add10(32));           // 42
    print(apply((x: int) => x * 2, 7)); // 14
}
```

  - Outer variables are captured **by value** at the moment the closure is created; you cannot assign to a captured variable inside it (`cannot assign to captured variable`).
  - Captured classes are retained via RC, arrays/Set/Map/channels are cloned; `File` cannot be captured.
  - Parameters outside inline lambdas must have explicit types. Inline lambdas without types work in `.filter(x => ...)`, `.map(x => ...)`, `.forEach(x => ...)`, `.any(x => ...)`, `.all(x => ...)`, `.find(x => ...)`, `.count(x => ...)`, `.reduce(init, (acc, x) => ...)` and `.parMap(x => ...)`.
  - `.parMap(x => ...)` performs the mapping in parallel on the OS thread pool (the result is deterministic). The compiler requires a sendable element type, sendable captures, and a return type of `int`, `float`, `bool`, `str` or `enum`.

## 10. Generics

```cune
fun show<T: Describe>(v: T) -> str {
    return "<{v.describe()}>";
}
```

Monomorphization at compile time; trait bounds are checked statically (an unknown trait or a class without `impl`/`: Trait` is an error).

## 11. Classes

```cune
class Task(
    pub let title: str,
    let note: str,
) {
    pub var status: Status = .Ready;
    pub var minutes: int = 0;

    pub fun isDone() -> bool {
        return self.status == .Done;
    }

    pub var fun spend(m: int) -> int! {
        if m <= 0 { fail "minutes must be positive"; }
        self.minutes += m;
        return self.minutes;
    }
}

fun main() {
    var t = new Task("ship", "hidden");
    t.spend(30) or err e { print(e.message); };
}
```

- Fields in the constructor header and in the class body; `pub` exposes them publicly, private by default.
- `new Task(...)` creates an object; header arguments may be omitted when defaults are present.
- `self` is available in methods; `var fun` can mutate the object.
- A class can implement a trait: `class Dog(...) : Describable { ... }` or `impl Describable for Dog { ... }`.
- A `class` object cannot be passed between tasks unless it is deeply immutable.

## 12. Traits and enums

```cune
pub trait Describe {
    fun describe() -> str;
}

pub enum Status { Ready, Blocked, Done }
```

A trait value (`Describe` as a parameter/variable type) is dispatched via a fat pointer.
An enum in `switch` is matched by variants `.Ready`.

## 13. Collections

```cune
var xs = [1, 2, 3];
xs.append(4);
let n = xs.len();
let head = xs[0];
let tail = xs[1..];
xs[0] = 10;
let idx = xs.get(1) or -1;    // safe access: T?

var s: {int} = {1, 2};
s.add(3);
let has = 2 in s;
for v in s { print(v); }

var m: Map<str, int> = Map.new();
m.set("a", 1);
let v = m.get("a") or 0;
let keys = m.keys();
for k in m { print(k); }

var d: [str: int] = ["a": 1, "b": 2];
```

Array methods: `.len()`, `.isEmpty()`, `.append(x)`, `.pop() -> T?`, `.clear()`, `.first() -> T?`, `.last() -> T?`, `.u64At(byteOffset)` (LE u64 from a byte array `[int]`), `.sortPairs(vals)` (parallel sort of two `[int]` arrays by `(key, val)` as unsigned values), `.reserve(n)`, `.appendU64(v)` (appends 8 LE bytes to `[int]`),
`.get(i) -> T?`, `.contains(x)`, `.indexOf(x) -> int?`, `.swap(i, j)`, `.reverse()`, `.reversed()`, `.sort()`, `.sorted()`,
`.join(sep)` (for `[str]`, `[int]`, `[float]`, `[bool]`), `.filter`, `.map`, `.forEach`, `.any`, `.all`, `.find`, `.count`, `.reduce`, `.parMap`.
`Set` methods: `.add(x)`, `.remove(x)`, `.contains(x)`, `.len()`, `.isEmpty()`, `.clear()`, `.union(other)`, `.intersect(other)`, `.diff(other)`.
`Map` methods: `.set(k, v)`, `.get(k) -> V?`, `.has(k)`, `.remove(k)`, `.len()`, `.isEmpty()`, `.clear()`, `.keys()`, `.values()`.

Arrays, Set and Map are reference types (no CoW): an alias sees mutations. Mutating a collection during a `for` loop over it aborts the program.

## 14. Tasks and channels

```cune
fun worker(ch: Channel<int>) {
    for true {
        let x = ch.recv() or break;
        print(x);
    }
}

fun main() {
    var ch: Channel<int> = Channel.new();
    let task = spawn(worker, ch);
    ch.send(1);
    ch.close();
    join(task);
}
```

Messages must be sendable (values, enums, deeply immutable classes); a mutable `class` cannot be passed through a channel.
- `Channel.new()` creates an unbounded channel, `Channel.new(cap)` (for example `Channel.new(256)`) creates a bounded-capacity channel: `send` blocks while the queue is full.

## 15. Built-ins and modules

- `print(x)`, `eprint(x)`, `assert(cond)` / `assert(cond, msg)`, `format(template, ...)`, `sys.args() -> [str]`, `sys.env(key) -> str?`, `sys.exit(code)`. `print`/`eprint` accept `int`, `float`, `bool`, `str`, `Path`, `enum`, `class`, `[T]`, `fun`, and printable `T?`/`T!` values. An optional prints as the value or `null`; a fallible value prints as `ok: <value>` or `error: <message>`.
- `math`: `math.abs`, `math.min`, `math.max`, `math.clamp`, `math.sqrt`, `math.pow`, `math.floor`, `math.ceil`, `math.round`, `math.sin`, `math.cos`, `math.tan`, `math.log`, `math.pi()`.
- Python-like conversions:
  - `int(text) -> int!` — parse a string (error on non-numbers); alias `parseInt(text)`.
  - `int(n)` for `int` — as is; `int(f)` for `float` — truncate the fractional part (toward zero).
  - `float(text) -> float!` — parse a string; alias `parseFloat(text)`. `float(4)` → `4.0`.
  - `str(x)` — to a string for `int`, `float`, `bool`, `str`, `enum`, `class`, `[T]`, and printable `T?`/`T!` values (optional: value or `null`; fallible: `ok: <value>` or `error: <message>`).
- `import core.fs;` / `core.io;` / `core.json;` / `core.toml;` / `core.csv;` / `core.sys;` / `core.math;` / `core.time;` / `core.rand;` / `core.path;` (an unknown `core.*` is rejected at compile time).
- `fs`: `read` / `readText`, `readBytes` (`[int]!`, bytes 0..255), `readRaw` (`str!`, raw bytes for `byteLen`/`byteAt`/`u64At`), `write` / `writeText`, `writeBytes(path, bytes: [int])`, `writeInts(path, values: [int])` (8 LE bytes per element), `append` / `appendText`, `exists`, `isDir`, `isFile`, `size`, `listDir`, `mkdir`, `copy`, `rename`, `remove`, `removeAll` (accept `str` or `Path`).
- `io`: `readLine() -> str?`, `readAll() -> str!`, `readBytes() -> [int]!` (all bytes of stdin, 0..255), `write(s)`, `writeln(s)`, `ewrite(s)`, `writeBytes(bytes: [int])` (byte-by-byte write to stdout without the `/dev/stdout` path), `flush()`.
- `sys`: `args() -> [str]`, `env(key) -> str?`, `home() -> str?`, `cwd() -> str!`, `chdir(p) -> !`, `platform() -> str`, `arch() -> str`, `pid() -> int`, `exec(cmd, args) -> int!`, `capture(cmd, args) -> str!`, `exit(code)`.
- `math`: `abs`, `sign`, `min`, `max`, `clamp`, `sqrt`, `pow`, `floor`, `ceil`, `round`, `trunc`, `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `hypot`, `exp`, `log`, `log2`, `log10`, `pi()`, `e()`, `tau()`.
- `time`: `nowMs() -> int`, `nowSecs() -> int`, `monotonicNs() -> int`, `sleepMs(ms: int)`.
- `rand`: `seed(s: int)`, `int(lo: int, hi: int) -> int`, `float() -> float`, `bool() -> bool`.
- `path`: `join(a, b)`, `dirname(p)`, `basename(p)`, `stem(p)`, `ext(p)`, `normalize(p)`, `isAbs(p) -> bool`, `abs(p) -> str!`.
- `Path("...")` or `new Path("...")` for paths (`Path` is an immutable string value; methods `.exists()`, `.readText() -> str!`, `.writeText(text) -> !`).
- JSON/TOML/CSV: parsing into classes and serialization (`json.read<T>(text)`, `json.write(obj)` etc. — see `examples/planner.cn`).

## 15a. Package manager (`cune`)

```bash
cune new --lib mylib && cd mylib
cune publish                         # to $CUNE_HOME/registry/mylib/0.1.0 (default ~/.cune/registry)

cune new myapp && cd myapp
cune add mylib@0.1.0                 # from the local registry
cune add mylib --path ../mylib       # local path dependency
cune add other --git https://...     # git dependency (--rev / --tag / --branch)
cune install                         # resolve and update cune.lock
cune list                            # list dependencies and packages in the registry
cune remove mylib
```

In `cune.toml`:

```toml
[dependencies]
mylib = { path = "../mylib" }
shared = "0.1.0"
```

Import: `import mylib;` (entry point `src/lib.cn` or `entry` from `cune.toml`) and `import mylib.sub;` (`src/sub.cn`). `cune.lock` pins versions and `fnv64:` checksums.

## 15b. Native FFI (`extern "lib"` and `core.ffi`)

Any library (SDL2, OpenBLAS, SQLite, libc, etc.) is connected from an **ordinary `.cn` package** via `dlopen`/`dlsym` (like Python `ctypes`), without modifying the compiler or runtime:

```cune
import core.ffi;

extern "SDL2" {
    fun SDL_Init(flags: u32) -> i32;
    fun SDL_GetVersion(ver: ptr);
    fun SDL_Quit();
}

extern "c" fun c_strlen(s: str) -> usize as "strlen";
```

Supported C types in `extern`: `int`/`i64`/`u64`/`usize`, `i32`/`u32`, `i16`/`u16`, `i8`/`u8`, `ptr` (in `cune` — `int`), `float`/`f64`/`f32`, `bool`, `str`.
In `core.ffi`: `alloc(n)`, `free(p)`, `readU8/I32/U32/I64(p, off)`, `writeU8/I32/U32/I64(p, off, v)`, `readF32/F64(p, off)`, `writeF32/F64(p, off, v)`, `readCStr(p)`, `writeF64Buf(p, xs)`, `readF64Buf(p, n)`, `writeU32Buf(p, xs)`, `sym(lib, name) -> int!`.

## 15c. Conveniences and syntactic sugar

- **Literals**: hexadecimal `0xFF_00`, binary `0b1010_0101`, octal `0o755` (with the `_` separator), the minimum `i64`: `-9223372036854775808` (a bare `9223372036854775808` is rejected).
- **Pipeline `|>`**: `x |> f |> g(y)` expands to `g(f(x), y)` (binds tighter than `or`, looser than `||`). A single `|` is still forbidden.
- **Negative membership `!in`**: `x !in arr`, `k !in map`, `"xy" !in s` expands to `!(x in ...)`.
- **`if let`**: unwrapping an optional `T?`: `if let b = maybeBox(true) { ... } else if let b2 = other { ... } else { ... }`.
- **Fallible functions and lambdas**: types `fun(T) -> R!` and `fun(T) -> !`, as well as lambdas `fun(x: int) -> int! { ... }` and `fun(x: int) -> ! { ... }`. `fail` and `?` work inside them.
- **Blocks `or { ... }` and `or err e { ... }`**: the last expression in the block is now returned as the fallback value (including `let x = f() or err e { print(e); -1 };`).
- **Strings and math**: `str.{padLeft(w, pad), padRight(w, pad), count(sub)}`, `math.{deg(rad), rad(deg)}`.
- **`format(template, ...)`**: printf-like formatting from a string literal: `%d` (int), `%s` (any printable value), `%f` (float), `%.Nf` (float with N digits, 0..=20), `%%` (percent). The template must be a string literal; the number and types of arguments are checked by the compiler, and the template is not parsed at runtime. Example: `format("cpu=%.2f ms, n=%d, %%", x, n)`.
- **Interactive REPL**: `cune repl` (supports multi-line input, `:help`, `:list`, `:ir`, `:reset`, `:quit`, as well as the dependencies of the current `cune.toml`).
- **Operator overloading**: classes can define `__add__`, `__sub__`, `__mul__`, `__div__`, `__mod__`, `__neg__`, `__eq__` (`!=` is negated automatically).
- **`or retry N`**: contextual retry of a failing expression `let x = flaky() or retry 3;` (up to `N` additional attempts; if all fail, the error propagates further).
- **`arena { ... }`**: a block with O(1) reset of temporary `STR_POOL` strings on normal exit (useful for game frames, parsers and loops).
- **Bounds-check elimination**: in loops `for i in 0..xs.len()` without mutating `xs` and without reassigning `i`, the compiler automatically removes bounds checks for `xs[i]`. For loops `for i in start..end`, indices `xs[i - k]` (constant `k >= 0`) are also supported: before the loop, `start >= k && end <= xs.len()` is checked once, after which bounds checks and loading the data pointer for `xs` are hoisted out of the hot loop.

### Reading from the keyboard

```cune
import core.io;

fun main() {
    for true {
        let line = io.readLine() or break;   // str?; null = end of input (EOF)
        print("you said: {line}");
    }
}
```

`io.readLine()` reads one line from stdin (without the trailing `\n`) and returns `str?`:
`null` at EOF. It works with both a terminal and a pipe: `echo hi | cune run`.

Numbers from input:

```cune
import core.io;

fun main() {
    var sum = 0;
    for true {
        let line = io.readLine() or break;
        let n = int(line) or err e {        // int!: error on non-numbers
            print("skip '{line}': {e.message}");
            continue;
        };
        sum += n;
    }
    print("sum={sum}");
}
```

## 16. Memory and collector (briefly)

Automatic: reference counting (RC) + a local incremental cycle collector; classes live on the task heap, values are copied, and only values cross between tasks. There is no `malloc/free`, `Rc`, lifetimes or `unsafe` in the code.

How it works:

- **Object header** (24 bytes): `rc`, `icnt_flags` (flags + number of incoming edges from fields/collections), `slot` (index in the GC slot table) and `desc` (pointer to `CuneTypeDesc` with `visit`/`drop`/`is_sendable`/`needs_gc`/`obj_size`).
- **Selective cycle tracking**: the compiler builds the reference graph of class types (fields of type `Class`, `Opt`, `Array`, `Set`, `Map`; `Trait`/`fun`/`Channel` are considered potentially tracked). Classes that cannot be part of a cycle or lead to such a class get `needs_gc = false` and are not put in the collector table (`FLAG_NO_GC`): they are freed immediately when `rc == 0 && icnt == 0`. Cycles and everything that leads to them are tracked as before.
- **Cycle collection**: incremental mark-sweep over the local task heap. Roots are objects with `rc > icnt`, as well as elements of collections that have owners outside class fields. Unreachable objects invoke `drop` (releasing collections and decrementing children's `icnt`/`rc`) and are returned to the slab. There is no global stop-the-world or stack scanning.
- **Collections**: arrays, `Set<Class>` and `Map<K, Class>` participate in the ownership graph (`icnt` for elements, `obj_cols` for temporary owners). Class fields of type `Trait`/`Trait?` are retained/released as objects; `Channel` fields are cloned on write and released in `drop`.
- **Strings**: a bump arena per thread. Temporary strings are reset around pure `print`/`eprint`/`assert`/`io.*` and in loops where the compiler has proven that strings do not escape (including calls to user functions with scalar/string arguments and a scalar result). The string length/ASCII cache is invalidated by a generation change in O(1). String parsing (`split` on a 1-byte separator for strings up to 64 KB) uses an SSE2 scan; `lines()` can split a file in place, without a second copy.
- **Memory limit for `fs.read` + `lines()`**: the whole file stays in the arena, and the array of strings holds pointers into it; for streaming large files, use `fs.forEachLine` so the whole file is not held in memory.

## 17. Limitations (honestly)

- No async scheduler; a task = an OS thread (parallel `.parMap` is implemented on top of OS threads with sendable-capture checks).
- No built-in regex engine, bigint or printf formatting (`printf("%.3f")`); for floats there is `.toFixed(n)`, for strings — `.padLeft`/`.padRight`/interpolation.
- Top-level `const` can refer only to literals and previously declared constants. A local `const` is simply an immutable local binding.
- `print`/`str` do not format `Set`/`Map`/`Channel`/`File`; `Optional` and `Fallible` values are supported (`null`; `ok: <value>` / `error: <message>`).
- `.bytes()` materializes every byte as `i64` (8 bytes per input byte) — for large data prefer `byteLen`/`byteAt`/`byteSlice`/`u64At`/`readRaw`.
- Closures capture variables by value (not by reference); capturing `File` is forbidden.
- `Set` supports `int`, `float`, `str`, `class`; `Map` does not support nested collections, `trait`, `optional` or `fun` as values.
- Temporary strings outside pure `print`/`eprint`/`assert`/`io.*` and loops with proven non-escape live until the end of the thread.
- Class fields of type `File` have no cloning: passing a local `File` into a class field does not support ownership sharing; use `defer f.close()` in the same scope.
- `fs.read` + `.lines()` keeps the whole file and the pointer array in memory (for large files use `fs.forEachLine`).
- No class inheritance (composition + traits), no exceptions (errors as values).
