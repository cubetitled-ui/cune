# cune — язык программирования и компилятор `cunec`

**cune** (проект **cubetitled**) — компилируемый язык программирования, реализованный
полностью на Rust (`edition 2024`, без внешних крейтов), с нативным бэкендом
**LLVM 21 IR** и чистым Rust-рантаймом (`libcune_rt.a`). Ноль кода на C11:
ни кодогенерации C, ни C-рантайма.

## Архитектура

- **`compiler/` (`cunec`)** — лексер, AST, парсер, семантический анализ (`sema.rs`) и
  генератор LLVM 21 IR (`llvm_codegen/`, 10 подмодулей, см. `docs/codegen_map.md`).
- **`runtime/` (`cune_rt`)** — pure-Rust `staticlib` (`libcune_rt.a`) с C ABI:
  - 24-байтный `#[repr(C)]` заголовок объекта (`rc`, `icnt_flags`, `slot`, `desc`),
    thread-local 64KB slab-аллокатор и инкрементальный cycle collector `rc > icnt`.
  - Выборочное отслеживание циклов (`needs_gc` вычисляется компилятором); ацикличные
    классы освобождаются сразу по RC.
  - Атомарный RC (`FLAG_SHARED`) для глубоко неизменяемых классов.
  - Ссылочные коллекции без CoW: массивы `CuneArr` (с runtime-guard от мутации во
    время `for`), `I64Map`/`Map<str, V>`, `Set<T>`, каналы `Channel<T>`.
  - Строковый пул, `StrBuf`, специализированный кэш длин/ASCII, строковые методы,
    `fs.readBytes`/`readRaw`/`writeBytes`/`writeInts`/`forEachLine`, JSON/TOML/CSV,
    `core.math`, `core.time`, `core.sys`.
- **`cune/` (`cune`)** — проектная утилита в стиле cargo: `cune.toml`, кэш сборки,
  профили debug/release, команды `new/init/build/run/check/emit-ll/fmt/test/clean/info/doctor/doc/repl`.
- **Конвейер компиляции**:
  `cunec` → **LLVM 21 IR (`.ll`)** → `opt-21 -passes=default<O2>` →
  `llc-21 -O2 -filetype=obj -relocation-model=pic` →
  `clang-21 -fuse-ld=lld` + `libcune_rt.a` → нативный ELF.
  Финальная линковка использует `-Wl,--gc-sections -Wl,--icf=all -Wl,--strip-all -Wl,-O2`.

## Эргономика (реализовано)

- `const NAME = expr;` и `const NAME: T = expr;` на верхнем уровне (compile-time, zero runtime cost).
- `Path("...")` наряду с `new Path("...")`; `float.toFixed(digits)`; `io.writeBytes(bytes: [int])`;
  `io.readBytes() -> [int]!`; `format("... %d %s %.2f", ...)` с проверкой шаблона на этапе компиляции.
- `.join(sep)` для `[str]`, `[int]`, `[float]`, `[bool]`.
- Ссылочные коллекции мутируют элементы через `let` и обычные параметры; `var` нужен только для переприсваивания.
- `while cond { ... }` как алиас условного цикла; научная запись float (`1.5e-03`);
  битовые операторы `& | ^ << >> >>> ~`; индексация без скобок вокруг `&`.
- Понятные ошибки компиляции вместо невалидного LLVM IR: вызов неизвестного метода у примитива,
  печать `Optional`/`Fallible` без распаковки.

Полный список возможностей и ограничений: [`docs/CUNE_LANGUAGE.md`](docs/CUNE_LANGUAGE.md).
Исследование эргономики и roadmap: [`docs/ERGONOMICS.md`](docs/ERGONOMICS.md).

## Быстрый старт

```bash
# 1. Рантайм (статическая библиотека)
cd runtime  && cargo build --release

# 2. Компилятор cunec
cd ../compiler && cargo build --release

# 3. Запуск примеров / просмотр IR
./target/release/cunec run ../examples/hello.cn
./target/release/cunec run ../examples/planner.cn
./target/release/cunec run ../examples/task_cli.cn -- ../examples/tasks.csv
./target/release/cunec emit-ll ../examples/hello.cn

# 4. Проектная утилита cune
cd ../cune && cargo build --release
install -m 755 target/release/cune ~/.local/bin/cune
cune new demo && cd demo && cune run
cune doc
```

Справочник языка: [`docs/CUNE_LANGUAGE.md`](docs/CUNE_LANGUAGE.md).

Требуется `rustc`/`cargo` (проверено на `1.96.1`) и LLVM 21 (`opt-21`, `llc-21`,
`clang-21`, `lld-21`; проверено на `21.1.8`). На машинах с малым объёмом RAM сборку
можно ограничить `CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo build --release -j 1`.

## Тесты

```bash
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1
```

Последняя проверка (2026-12-28):
- `compiler`: **1 unit + 156 integration tests passed** (ASan/LSan/TSan включены).
- `cune`: **9 unit + 8 CLI tests passed**.
- Примечание: `e2e_channel_shared_immutable_class_tsan` периодически падает с TSan
  data race при параллельном прогоне всего набора; отдельный повтор и последний полный
  прогон — passed. Это не скрывается и является известным нестабильным тестом.

## Бенчмарки (честно, воспроизводимо)

Методика: одинаковые входные данные, одинаковые checksum/вывод, один и тот же хост,
замеры последовательно, без параллельной нагрузки. Задачи сторонних наборов не
входят в репозиторий.

- **`honest_extra`** (11 задач, `--langs cpp,cune --seeds 1,2 --runs 3`,
  `bench/honest_extra/harness/run.py`, финальный прогон 2026-12-28 на ноутбуке от батареи):
  **0 mismatches, 0 failures, geomean cune/cpp = 0.971×**. В этом прогоне: `bpe_vocab`
  1.32×, `closure_pipeline` 1.23×, `attn_layernorm` 1.08×, `kmeans_3d` 1.02×;
  из-за `powersave`/батареи выбросы гуляют между прогонами. Прямые 21-прогонные медианы
  на `taskset -c 0`: `attn_layernorm` 1.04×, `kmeans_3d` 1.09× (после перевода на SoA).
- **`polybench-honest`** (small, runs=5, cold-runs=15, `--skip-http`, все 7 языков,
  все 15 задач cune, все checksum совпали; финальный прогон 2026-12-28 на батарее):
  максимальное отношение времени cune/C++ — **1.49×** (`cpu-sieve-primes`), ни одной
  задачи >1.5×. Индексы cune: `IDX-CPU 998`, `IDX-MEM 933`, `IDX-MEM-RSS 1482`,
  `IDX-IO 1116`, `IDX-CONC-PIPE 1035`, `IDX-START 773`, `IDX-START-RSS 1602`,
  `IDX-DEV-BUILD 4592`, `IDX-DEV-SIZE 60` (C++ = 1000). Как и для Rust, задача
  `str-regex-match` исключена из `IDX-IO` для cune и Blood: у них нет stdlib-regex,
  их реализации используют ручной матчер под фиксированные шаблоны (сырые времена
  остаются в таблице задач). Прямые 21-прогонные медианы после оптимизаций:
  `cpu-nbody-grid` 1.00×, `mem-kv-churn` 1.11×, `cpu-sieve-primes` 1.22×;
  остальные расхождения harness — шум батареи/powersave (частота ~1.05 ГГц).
- **Benchmarks Game** (10 задач, обычный `cune build --release`; отчёты —
  `bg-bench/compute/README.md`, `bg-bench/strings/README.md`): выводы совпали с C++.
  compute: `binary_trees` 0.67×, `nbody` 1.21×, `spectral_norm` 1.28×,
  `mandelbrot` 1.04×, `fannkuch_redux` 1.31×. strings: `fasta` 1.92×,
  `k-nucleotide` 1.46×, `pidigits` 1.16×, `regex-redux` 0.38×,
  `reverse-complement` 1.96×. Важно: `regex-redux` 0.38× — это **не сравнение
  regex-движков**: C++ использует `std::regex`, а у cune regex-движка нет, поэтому
  в `cune/regexredux.cn` реализован ручной побайтовый матчер под 9 фиксированных
  шаблонов длины 8 и 5 замен. Выход совпал байт-в-байт (279 байт, sha256
  `8cf24719…`), но такой замер показывает медленность `std::regex`, а не превосходство
  cune; RSS cune при этом значительно выше (42.9 МБ против 9.8 МБ). Строковые числа
  сняты до финальных правок кодогена и требуют перепроверки на финальном бинаре.

Подробная история изменений и замеров — в [`NOTES.md`](NOTES.md).
Собственный мини-набор — `bench/suite/run.py`.

## Известные ограничения

- **TSan + стабильный `rustc`**: `libcune_rt.a` собран стабильным `rustc` без
  `-Zsanitizer=thread`, поэтому TSan не видит happens-before через `std::sync::Mutex`.
  В TSan-сборках вокруг каналов вставляются `__tsan_release`/`__tsan_acquire`, а
  `tsan.supp` подавляет только `race:cune_chan_{send,recv}_{raw,str}`.
- **Строковые временные значения**: пул сбрасывается для чистых `print/eprint/assert/io.*`
  и безопасных тел циклов; общие временные строки живут в `STR_POOL` до сброса/выхода.
- **Размер staticlib**: `runtime/target/release/libcune_rt.a` ≈ 22 МБ из-за Rust `std`
  (в итоговый бинарник попадают только используемые символы; типичный бинарник ≈ 0.44 МБ).
- **Язык**: нет printf-форматирования (`%.3f`) — для float используется `.toFixed(n)`;
  нет встроенного regex-движка и bigint; `.bytes()` материализует каждый байт как `i64`.
  `const` поддерживается только на верхнем уровне. `async`-планировщик не реализован.
- **Память**: мутабельные классы task-local; между задачами можно передавать только
  sendable-значения (проверяется компилятором транзитивно).

## Правила для контрибьюторов и агентов

Строгие правила — в [`CONTRIBUTING.md`](CONTRIBUTING.md) и [`AGENTS.md`](AGENTS.md).
Коротко: сначала читать спецификацию и карту кода, не трогать чужие исходники задач
бенчмарков, не выдумывать числа, собирать с `-j 1`, запускать бенчмарки последовательно,
каждое изменение подтверждать тестами/замером.
