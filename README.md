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
  `cunec` → **LLVM 21 IR (`.ll`)** → `opt-21 -passes=default<O3>` (release; `O3` по умолчанию) →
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

Последняя проверка (2026-12-29):
- `compiler`: **1 unit + 157 integration tests passed** (ASan/LSan/TSan включены).
- `cune`: **9 unit + 8 CLI tests passed**.
- Примечание: `e2e_channel_shared_immutable_class_tsan` периодически падает с TSan
  data race при параллельном прогоне всего набора; отдельный повтор и последний полный
  прогон — passed. Это не скрывается и является известным нестабильным тестом.

## Бенчмарки (честно, воспроизводимо)

Методика: одинаковые входные данные, одинаковые checksum/вывод, один и тот же хост,
замеры последовательно, без параллельной нагрузки. Задачи сторонних наборов не
входят в репозиторий.

- **`honest_extra`** — команда:
  `python3 harness/run.py --langs cpp,cune --seeds 1,2 --runs 5`
  (`bench/honest_extra/harness/run.py`), два последовательных финальных прогона
  2026-12-29: geomean cune/cpp **0.809×** (max **1.081×**, `dijkstra_sparse`) и
  **0.813×** (max **1.059×**, `dijkstra_sparse`); 0 mismatches, 0 failures.
  Все 11 задач в каждом прогоне <1.09×.
- **`polybench-honest`** — команда:
  `python3 harness/runner.py --profile small --langs cpp,blood,cune,go,java,python,rust --runs 15 --cold-runs 15 --skip-http`,
  финальный прогон 2026-12-29: все 15 задач cune и все checksum совпали;
  максимальное отношение времени cune/C++ — **1.050×** (`mem-kv-churn`),
  дальше `conc-pipe` 1.023×, `str-log-scan` 0.985×, `mem-json-etl` 0.990×;
  все 15 задач <1.06×. Индексы cune: `IDX-CPU 1100`, `IDX-MEM 1136`,
  `IDX-MEM-RSS 1440`, `IDX-IO 1134`, `IDX-CONC-PIPE 978`, `IDX-START 1042`,
  `IDX-START-RSS 1604`, `IDX-DEV-BUILD 5052`, `IDX-DEV-SIZE 60` (C++ = 1000).
  Как и для Rust, задача `str-regex-match` исключена из `IDX-IO` для cune и Blood:
  у них нет stdlib-regex, их реализации используют ручной матчер под фиксированные
  шаблоны (сырые времена остаются в таблице задач).
- **Внешние Benchmarks Game + классические Shootout** (`/home/cune/bg-bench`):
  - 10 задач официального Benchmarks Game: `binary_trees`, `nbody`,
    `spectral_norm`, `mandelbrot`, `fannkuch_redux`, `fasta`, `knucleotide`,
    `pidigits`, `regexredux`, `revcomp`;
  - 2 дополнительные классические Shootout-задачи в `bg-bench/extra`
    (`nestedloop`, `random`), внешний раннер `bg-bench/run_all_external.py`.
  - Вывод всех 12 задач совпал с C++ байт-в-байт в каждом запуске.
    Финальный чистый прогон (`RUNS=15`, `pidigits=5`, `taskset -c 0`):
    `binary_trees` 0.62×, `nbody` 1.07×, `spectral_norm` 0.985×,
    `mandelbrot` 1.05×, `fannkuch_redux` 0.77×, `fasta` 0.90×,
    `knucleotide` 0.62×, `pidigits` 0.56×, `regexredux` 0.31×,
    `revcomp` 0.57×, `nestedloop` 0.90×, `random` 1.06×. Медианы всех 12 задач
    <1.09×; в финальном чистом прогоне 2 из 180 одиночных сэмплов были выбросами
    из-за системного джиттера (`nbody` 1.467×, `fasta` 1.156×), остальные 178 сэмплов
    <1.09× (см. `bg-bench/results/external_results.json`). Предыдущий прогон
    того же внешнего раннера дал 0/180 выбросов при тех же медианах.
  - Важно: `regexredux` 0.31× — это **не сравнение regex-движков**: C++ использует
    `std::regex`, а у cune regex-движка нет, поэтому в `cune/regexredux.cn` реализован
    ручной побайтовый матчер под 9 фиксированных шаблонов длины 8 и 5 замен. Выход
    совпал байт-в-байт (279 байт, sha256 `8cf24719…`), но такой замер показывает
    медленность `std::regex`, а не превосходство cune.
- Финальные harness-прогоны сняты при временно включённом CPU governor `performance`
  (после замеров возвращён `powersave`); остаточный экспериментальный процесс
  `meteor_piece`, вызвавший часть ранних выбросов, был найден и остановлен.

Простая таблица всех бенчмарков и статусов (ОК / МЕДЛЕННЕЕ / НЕТ ДАННЫХ) —
в [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md).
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
