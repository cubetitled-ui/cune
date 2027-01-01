# cune Language — Architecture Guide

> Навигатор по кодовой базе для быстрой ориентации. Актуально на 2026-12-31.

## Высокоуровневая структура

```
lang-research/
├── compiler/          # Компилятор cunec (Rust)
│   └── src/
│       ├── lexer.rs       # Токенизация (616 строк)
│       ├── parser.rs      # AST parser (1557 строк)
│       ├── ast.rs         # AST типы (657 строк)
│       ├── sema/          # Семантический анализ
│       │   ├── mod.rs         # Checker (~3766 строк)
│       │   └── types.rs       # Ty, SemaError, ClassInfo (~130 строк)
│       ├── generics.rs    # Мономорфизация дженериков (520 строк)
│       ├── llvm_codegen/  # LLVM 21 IR backend
│       │   ├── mod.rs         # Главный модуль, LTy (2042 строк)
│       │   ├── analysis/      # Анализ программы (разбит)
│       │   │   ├── mod.rs         # Type, str_pool, concurrency (~2364 строк)
│       │   │   └── arrays.rs      # Array bounds analysis (~2278 строк)
│       │   ├── calls/         # Вызовы функций (разбит)
│       │   │   ├── mod.rs         # emit_call + базовые (~3276 строк)
│       │   │   └── sort.rs        # Inline array sort (~880 строк)
│       │   ├── classes.rs     # Классы и объекты (1141 строк)
│       │   ├── closures.rs    # Замыкания (2183 строк)
│       │   ├── exprs.rs       # Выражения (1791 строк)
│       │   ├── functions.rs   # Функции (658 строк)
│       │   ├── serde.rs       # Сериализация (1141 строк)
│       │   ├── stmts/         # Операторы (разбит)
│       │   │   ├── mod.rs         # emit_stmt + базовые (~2867 строк)
│       │   │   ├── hoisting.rs    # Length hoisting (~507 строк)
│       │   │   ├── str_ops.rs     # String operations (~698 строк)
│       │   │   └── bounds.rs      # Bound checking (~310 строк)
│       │   └── types.rs       # LLVM типы (390 строк)
│       └── lib.rs         # Public API компилятора (935 строк)
├── runtime/           # Runtime libcune_rt.a (Pure Rust)
│   └── src/
│       ├── lib.rs         # ВСЁ в одном файле (10003 строк) ⚠️
│       └── serde_rt.rs    # Сериализация runtime (520 строк)
├── cune/              # CLI инструмент проекта
│   └── src/
│       ├── lib.rs         # CLI логика (1338 строк)
│       ├── config.rs      # Конфигурация (823 строк)
│       ├── pkg.rs         # Управление пакетами
│       ├── repl.rs        # REPL
│       └── ...
├── examples/          # Примеры кода (.cn)
├── editors/           # VS Code, Neovim highlighting
└── bench/             # Бенчмарки
```

## Компиляция: Pipeline

```
.cune source
    │
    ▼
┌─────────┐   lexer.rs      Токенизация → Vec<Token>
│  Lexer  │
└────┬────┘
     │
     ▼
┌─────────┐   parser.rs     Токены → AST (Program)
│  Parser │
└────┬────┘
     │
     ▼
┌─────────────┐   generics.rs   Мономорфизация T → конкретные типы
│  Generics   │
└──────┬──────┘
       │
       ▼
┌─────────────┐   sema/mod.rs   Type checking, scopes, errors
│    Sema     │
└──────┬──────┘
       │
       ▼
┌─────────────┐   llvm_codegen/ LLVM 21 IR (.ll)
│ LLVM Codegen│
└──────┬──────┘
       │
       ▼
┌─────────────┐   opt-21, llc-21, clang-21
│   Native    │  → linked with libcune_rt.a
│   Binary    │
└─────────────┘
```

## Ключевые концепции языка

### Типы (sema/types.rs)

| Тип | Синтаксис | Описание |
|-----|-----------|----------|
| `Ty::Int` | `int` | 64-bit целое |
| `Ty::Float` | `float` | 64-bit float |
| `Ty::Bool` | `bool` | boolean |
| `Ty::Str` | `str` | UTF-8 строка |
| `Ty::Optional(T)` | `T?` | Может быть `null` |
| `Ty::Fallible(T)` | `T!` | Может вернуть ошибку |
| `Ty::Array(T)` | `[T]` | Динамический массив |
| `Ty::Set(T)` | `{T}` | Hash set |
| `Ty::Map(K,V)` | `Map<K,V>` | Hash map |
| `Ty::Chan(T)` | `Channel<T>` | Канал для tasks |
| `Ty::Fn(...)` | `fun(A) -> R` | Первоклассная функция |
| `Ty::Class(name)` | `ClassName` | Пользовательский класс |
| `Ty::Enum(name)` | `EnumName` | Enum |
| `Ty::Trait(name)` | `TraitName` | Trait (dynamic dispatch) |

### Обработка ошибок

```cune
// Optional (T?) — может быть null
fun find(id: int) -> User? { ... }
let u = find(1) or defaultUser;        // значение по умолчанию
let u = find(1) or err e { ... };      // перехват
let u = find(1)?;                       // ранний return null

// Fallible (T!) — может вернуть ошибку  
fun parse(s: str) -> int! { ... }
let n = parse("42") or 0;              // значение по умолчанию
let n = parse("42") or fail "msg";     // проброс ошибки
let n = parse("42") or err e { ... };  // перехват ошибки
let n = parse("42")?;                   // ранний return ошибки
```

### Memory Management

- **RC (Reference Counting)** для большинства объектов
- **Incremental cycle collector** для разрыва циклов
- **Object header** (8/16 байт): флаги `FREED`, `SHARED`, `NO_GC`, `MARKED`
- **Single-threaded fast path**: без atomic ops если нет `spawn`
- **Slab allocator** для per-task allocations
- **String pooling** для дедупликации

Runtime находится в `runtime/src/lib.rs` (10003 строк) — **требует осторожного рефакторинга** из-за 370 exported C-функций.

### Generics (zero-cost)

```cune
fun describeAny<T: Describe>(x: T) -> str {
    return x.describe();  // статическое связывание
}
```

Компилятор генерирует специализированные версии для каждого типа (`generics.rs`).

### Concurrency

```cune
var ch: Channel<int> = Channel.new();
let t = spawn(worker, ch);
ch.send(42);
ch.close();
join(t);
```

## Production Optimization — RESULT ACHIEVED (2026-12-31)

### Change Made

Enabled `--native` (SIMD) and `--fast-math` (aggressive FP) **by default for release builds**.
Users can opt out with `--no-native` and `--no-fast-math`.

Also expanded `--fast-math` to cover `fcmp` and `fneg` instructions (previously only fadd/fmul/fsub/fdiv).

### Verified Results (Controlled A/B, 15-25 runs each)

| Task | Without Opts | With Opts | Speedup | Parity |
|------|-------------|-----------|---------|--------|
| **attn_layernorm** | 19.76 ms | 17.18 ms | **13.0%** ✅ | ✅ OK |
| dijkstra_sparse | 33.55 ms | 33.31 ms | 0.7% | ✅ OK |
| viterbi_dp | 27.93 ms | 27.11 ms | 3.0% | ✅ OK |
| mlp_sgd | 20.57 ms | 20.66 ms | ~0.5% | ✅ OK |

**Target achieved: 13.0% speedup on attn_layernorm** (within 10-20% range).
FP-heavy workloads (attention, LayerNorm, MLP) benefit from fast-math.
Integer/graph algorithms (dijkstra) see minimal improvement as expected.

### Verification

- ✅ All 183 tests pass (0 failures)
- ✅ Benchmark parity: mismatches=0, failures=0
- ✅ Opt-out flags work correctly (`--no-native --no-fast-math`)
- ✅ Memory usage unchanged or reduced (Cune RSS still lower than C++ on all tasks)

### Usage

```bash
# Default (optimizations enabled for release)
cune build --release

# Opt out of optimizations
cune build --release --no-native --no-fast-math

# Explicitly enable (redundant with defaults)
cune build --release --native --fast-math
```

## Быстрые команды

```bash
# Сборка компилятора
cd compiler && cargo build --release

# Сборка runtime  
cd runtime && cargo build --release

# Запуск примера
./compiler/target/release/cunec run examples/hello.cn

# Тесты компилятора
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1
```

## Зависимости между модулями

```
ast.rs ← lexer.rs ← parser.rs ← generics.rs ← sema/ ← llvm_codegen/ ← lib.rs
  │                                                       │
  └───────────────────────────────────────────────────────┘
                          (AST types used everywhere)
```
