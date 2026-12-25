# NOTES — lang-research

Состояние на 2026-12-23 (продолжение сессии Antigravity CLI b5ff8087).

## Что это
Исследование и прототипы для нового языка cune: простой, компилируемый, без VM и глобального GC,
без слов про память в коде, ООП + многопоточность, микро-рантайм разрешён.

## Где что
- `docs/memory_architecture_research.md` — предыдущее исследование памяти (AQ-FEO/SPCE, теоремы, литература).
- `docs/DESIGN_v2.md` — спека v2: одно правило, виды данных, критерии простоты, сквозной пример.
- `docs/CONCURRENCY_OOP_RESEARCH.md` — исследование MT/ООП/простоты + результаты тестов.
- `bench/bench_rc_icnt_v2.c` — старый C11-прототип rc_icnt_v2 (скопирован из brain-сессии).
- `bench/bench_models.c` — Round 1 (5 моделей).
- `bench/mixed_edges_test.c` — новый тест: цикл владеет ацикличными детьми + Map-рёбра.
- `bench/mt_isolation.c` — новый MT-прототип: приватные пулы циклов на задачу + общие immutable blobs.
- `bench/run_all.sh` — воспроизведение всех тестов одной командой (exit 0 = всё прошло).

## Зафиксированные решения
1. Одно правило: задача владеет объектами, между задачами летают значения.
2. `class` никогда не пересекает границу задачи (ни копией, ни ссылкой). Мутабельные объекты task-local.
3. Внутри задачи: RC + локальный пул циклов (`rc > icnt`), sweep только по своей задаче → нет глобального STW.
4. Shared immutable (`String`, immutable struct/array) может разделяться между задачами через атомарный rc.
5. ООП: **зафиксировано** (2026-12-24) — без наследования классов; **композиция + `trait` + `impl Trait for Class` + `enum`/`switch`**. Реализованы `trait` и `impl` с проверкой сигнатур и `var fn` в `sema.rs` и нулевыми накладными расходами (статическая диспетчеризация через дешугаринг методов на класс).
6. Сообщения = значения; каналы типизированы; sendable проверяется компилятором транзитивно.
7. v1: задача = поток ОС; `par for` позже; `async`/планировщик отложены.
8. Синтаксис временно Rust-подобный, поверхность задаёт cune.

## Проверено (мой прогон, не чужие отчёты)
- `rc_icnt_v2` под `-DVERIFY_ICNT` + ASan/UBSan: list_alias, ui_tree, guilds, big_pause → live_exit=0.
- `-O2` цифры в диапазоне прошлого отчёта (разброс есть): guilds 11.4 мс vs c_manual 15.7 мс; huge_1m 59.7 мс vs 38.8 мс, max pause 11 мс.
- `mixed_edges_test`: PASSED под ASan/UBSan, строки освобождены ровно один раз, инвариант точный.
- `mt_isolation`: TSan без гонок, ASan чисто, 160008 blobs создано = освобождено, max локальный sweep < 1 мс.
- `slab_alloc`: 8 задач × 60k операций, 480k аллокаций, 320k межпоточных освобождений; TSan/ASan чисто; все страницы вернулись в пул, 0 утечек. По пути найден и исправлен реальный баг итерации списка страниц.
- `incremental_sweep`: добавлен в `bench/run_all.sh` (ASan/UBSan + `-O2`). `live=0`, одинаковый `checksum=52502800000`. В последнем прогоне `run_all.sh`: `stw` `max_pause_ms=1.310` vs `inc` `max_pause_ms=0.350` (~3.7× снижение макс. паузы).
- `perf_micro`: на bintree 1M узлов malloc/free 34.9 мс vs slab+RC 19.3–20.4 мс vs flat_index 4.8 мс; inc/dec на горячем пути в пределах шума, владеющее чтение ~0.8 мс/1M; CoW-копия 64 МБ = 25 мс, уникальная запись = 0.
- `bench_models` bintree перепроверен мной: c_manual 34.9 / rc_slab 20.4 / rc_icnt 19.3 / ms_gc 24.7 / flat_index 4.8 мс, checksum одинаковый.
- Компилятор `compiler/` (`cunec` на Rust, edition 2024, без внешних зависимостей):
  - `lexer.rs` / `ast.rs` / `parser.rs` / `sema.rs` / `runtime_c.rs` / `codegen.rs` → C11 + микро-рантайм `CUNE_RUNTIME_C`.
  - В `CUNE_RUNTIME_C` реализованы:
    - `_Thread_local` `CuneHeap` (8-байтный `CuneObjHeader` `rc`/`icnt_flags`, `rc > icnt` пул циклов, авто-триггер инкрементального sweep `live/2 + 16384`, шаг `cune_heap_step(256)`, `cune_link_field` resurrection barrier) и `_Thread_local` `CuneStrPool`.
    - `pthread`-каналы `CuneChan` (`Channel<T>`) + `spawn(fn, ch)` / `join(task)`.
    - CoW-массивы `CuneArr`, открытая адресация FNV-1a хеш-таблица `CuneMap` (ресайз при 0.7, томбстоуны на `remove`, `keys()`), `CuneOpt_*`/`CuneRes_*`, LIFO `CuneDeferStack`.
    - Реальный файловый I/O `fs.read`/`fs.write`/`fs.exists`, `sys.args`/`sys.env`/`sys.exit`, строковые методы (`len`, `trim`, `upper`, `lower`, `contains`, `startsWith`, `endsWith`, `replace`, `split`, `s + s2`), `parseInt`/`parseFloat`.
    - JSON/TOML/CSV хелперы.
  - В `lib.rs` / `main.rs`: рекурсивный `import` пользовательских `.cn` файлов и диагностика с строкой исходника и указателем `^`.
  - В `sema.rs`: правила §3/§3a + транзитивная проверка `sendable` для `Channel.send`.
  - В `codegen.rs`: автоматический `cune_release`/`cune_arr_free`/`cune_map_free`/`cune_chan_release` на выходе из функций, `if`- и `for`-блоков; `json.write`/`json.read<T>`, `toml.read<T>`, `csv.read<T>`/`csv.write`.
  - **Release-бинарник**: `compiler/target/release/cunec` собран (`cargo build --release`).
  - **Встроенный C-рантайм `CUNE_RUNTIME_C`**:
    - 8-байтный `CuneObjHeader` (`rc`/`icnt_flags`), `_Thread_local` `CuneHeap` (`rc > icnt`, авто-триггер `live/2 + 16384`, шаг `256`), исправлен resurrection barrier в фазе `CUNE_SWEEP_RECLAIM`.
    - `CuneSlabAlloc` (64KB страницы + freelist по классам размеров) для локальных мутабельных классов.
    - Глубоко неизменяемые классы (`CUNE_FLAG_SHARED`): атомарный RC + `type_id` в неиспользуемых битах `icnt` (8-байтный заголовок сохранён), `cune_shared_free` вызывает `drop()` и в `cune_release`, и в `cune_link_field`.
    - `Map<str, V>` (FNV-1a) и `Map<int, V>` (SplitMix64) с `clone`, `remove`, `keys()`, `has`, `len`.
    - `fs.read`/`fs.write`/`fs.exists` (проверки `fseek`/`ftell`/`ferror`/`fclose`), `sys.args`/`sys.env`/`sys.exit`, `parseInt`/`parseFloat`, строковые методы, `pthread` `Channel<T>` (закрытый канал отклоняет `send`).
    - Вложенные классы и массивы примитивов в `json.write` и `json.read<T>` (с транзитивной кодогенерацией хелперов и освобождением `obj` на всех error-путях).
  - **Семантика (`sema.rs`)**: правила §3/§3a, строгие проверки несовместимости типов (`let`, `=`, `return`, `return;` в non-unit, бинарные операторы, арность и типы аргументов функций), транзитивный `sendable` (запрещены `Map`, `Array` с неатомарным CoW RC, `Unknown`, мутабельные классы), проверка дубликатов объявлений между импортируемыми модулями.
  - **Независимый баг-аудит** (`research`-сабагент) выявил 15 пунктов; исправлены критичные/высокие: #1 (`sendable` и закрытый канал), #2 (resurrection barrier в `RECLAIM`), #3 (`Map` deep clone при алиасе), #4 (`cune_retain` при чтении поля класса и в `for x in class_arr`), #5 (`Map<int, T>.keys()` → `[int]`), #6 (`is_main` внутри `or return`/`or {}`/`or err {}`), #9 (`cune_shared_free` вызывает `drop()`), #10 (убрана двойная оценка в `FallibleValue` `return`, добавлены scope release на `return`/`fail`), #12 (проверки делимитеров в `bool` и `fseek`/`ftell`/`fclose`), #13 (`return;` в non-unit), #14 (обработка `-o` без паники и `./prog`).
  - `cargo test` → **33/33 passed** (`1.66s`), **0 warnings** (`rustc` и `gcc`), ASan+UBSan+LSan чисто, TSan чисто (включая `e2e_channel_shared_immutable_class_tsan`!).
- **Миграция на 100% Rust + LLVM 21 и верификация (2026-12-24, C11 полностью удалён)**:
  - Удалены `compiler/src/codegen.rs` и `compiler/src/runtime_c.rs`.
  - Pure-Rust рантайм `runtime/` (`cune_rt`, `staticlib` → `libcune_rt.a`, `src/lib.rs` + `src/serde_rt.rs`, 0 строк C).
  - LLVM 21 IR бэкенд `compiler/src/llvm_codegen.rs` (opaque pointers `ptr`, пайплайн `cunec` → `.ll` → `opt-21` → `llc-21` → `clang-21 -fuse-ld=lld` + `libcune_rt.a`, команда `cunec emit-ll`).
  - Реальные LLVM 21 санитайзеры в `compiler/src/lib.rs`: `inject_ir_sanitizer_attr` (`sanitize_address`/`sanitize_thread`) + `opt-21 -passes=asan|tsan` + `llc-21 -O1` + `clang-21 -fsanitize=address|thread`. Канарейка `asan_canary_actually_catches_oob` подтверждает реальный перехват stack-buffer-overflow.
  - Исправлен реальный ABI-баг под ASan: `i1` передавался без `zeroext` в Rust `extern "C" fn(..., bool)` (`cune_fmt_bool`, `cune_println_bool`) → SEGV в `memrchr`. Исправлено добавлением `zeroext` в `llvm_codegen.rs`.
  - `CuneChan` оставлен на pure safe Rust `Arc<(Mutex<ChanState>, Condvar)>` (попытка с raw `pthread_mutex_t`/`pthread_cond_t` FFI воспроизводимо зависала в `futex(FUTEX_WAIT_BITSET)` под `libtsan` на glibc 2.43 и была отменена).
  - Добавлен `cune_chan_sync_token` (`Arc::as_ptr`) в `runtime/src/lib.rs` и `inject_tsan_chan_happens_before` (только для `tsan`-сборок) в `compiler/src/lib.rs` для аннотирования `__tsan_release`/`__tsan_acquire` вокруг отправки/приёма по каналам. В `run_c_program_tsan` используется минимальный `tsan.supp` только для `race:cune_chan_{send,recv}_{raw,str}` (из-за неинструментированного `std::sync::Mutex` в `libcune_rt.a`, собранном стабильным `rustc` без `-Zsanitizer=thread`).
  - В `sema.rs` добавлены проверки: неопределённых идентификаторов (с allowlist встроенных функций/модулей включая `gc`), арности/типов/именованных аргументов методов классов, типов/именованных аргументов конструкторов `new ClassName(...)`.
  - **Коллекции ссылочные без CoW (2026-12-24)**: по требованию пользователя убран `ensure_unique` из `CuneArr` (`cune_arr_push_raw`/`cune_arr_set_raw` мутируют общий `ArrBuf` на месте), `CuneMap` и `CuneIMap` переведены на `Rc<RefCell<HashMap>>` (`cune_map_clone`/`cune_imap_clone` — O(1) алиас без глубокого копирования). Срез `a[i..j]` по-прежнему создаёт новую копию по правилу §3a.
  - Свежий прогон: `runtime` `cargo build --release` (0.83s), `compiler` `cargo test` **50/50 passed** (1.02s), `planner.cn` (`ref orig=5 alias=5 mid0=20 last=50`).
  - Smoke-test release `cunec`: `hello.cn`, `planner.cn`, `task_cli.cn -- ../examples/tasks.csv` (`tasks=3 done=2 total_minutes=195`), exit 0.
  - Временные файлы из `/tmp` удалены.
  - **Обновление 2026-12-24 (мини-дизайн и безопасность итерации)**:
    - В `ArrBuf` (`runtime/src/lib.rs`) добавлен `iter_count: u32` + `cune_arr_iter_enter`/`cune_arr_iter_exit` (вызываются в `ForIn` и при раннем `return`/`fail` через `active_iter_guards` в `llvm_codegen.rs`). Мутация массива через алиас во время `for x in arr` вызывает runtime `panic: cannot mutate collection while iterating`.
    - Добавлены: включительные диапазоны `0..=n` (`TokenKind::DotDotEq`, `Expr::Range { inclusive }`), цепочки сравнений (`0 < amount <= limit`, дешугаринг в `&&`), методы `.swap(i, j)` и `.join(sep)` на массивах, алиас `.strip()` для `str.trim()`.
    - Исправлен баг парсера: `KwErr` в позиции выражения теперь разбирается как `Ident("err")`, поэтому неявный биндинг `or err { print(err.message); }` работает.
    - Удалены устаревшие артефакты `examples/{hello,planner,task_cli}.c` от удалённого C11-бэкенда.
    - Свежий прогон: `runtime` `cargo build --release` (1.12s), `compiler` `cargo test` **54/54 passed** (1.00s), `compiler` `cargo build --release` (4.95s), smoke-run `hello.cn`, `planner.cn`, `task_cli.cn -- ../examples/tasks.csv` (exit 0).
  - **Обновление 2026-12-24 (мини-дизайн доведён до полного прохождения демо)**:
    - В `runtime/src/lib.rs` добавлены: `cune_arr_sort_{int,float,str}` (с `iter_count` guard), `cune_arr_sorted_{int,float,str}`, `cune_path_join`, `CuneFile` (`cune_file_open_write`, `cune_file_write`, `cune_file_close`, `cune_file_free`), `cune_csv_resolve_input`, `cune_json_prettify`.
    - В `compiler/src/{ast,parser,sema,llvm_codegen}.rs` добавлены: `Path` (`/` join, `.exists()`, `.readText()`, `.writeText()`), `openFile`/`File` (с `defer f.close()`), `.sort()`/`.sorted()` на массивах, инлайн-синтаксис `class Name(...) : Trait` + fat-pointer vtable dispatch для trait-параметров/локальных, именованные аргументы через `=`, опциональная `;` после `or { ... }` / `or err { ... }` / `switch { ... }`, `json.write(path, val, pretty = true)` для классов и `[Class]`, `csv.read<T>(str|Path)`, `toml.read<T>(Path)`, `json.read<T>(str|Path)`, неявный `self.` в методах, форматирование `[T]` и `Path` в `{x=}`, исправлена коллизия `class Task` vs `LTy::Task`.
    - Пойманы и исправлены 3 реальных бага при прогоне тестов: (1) `Stmt::Let` использовал `self.infer_lty(init)` вместо `init_ty`, теряя `LTy::Opt`/`LTy::Res` на `let raw = find(false);`; (2) `Stmt::Let`/`Expr::Array` делали лишний `cune_retain` на `Expr::Or` от owned-вызова (`json.read<T>(...) or fail`), что вызывало утечки под LSan — заменено на `is_borrowed_class_expr`; (3) парсер требовал `;` после `or err { ... }`.
    - Добавлены 5 ASan/LSan тестов: `e2e_path_and_file_defer_asan`, `e2e_inline_trait_dyn_dispatch_asan`, `e2e_array_sort_and_sorted_asan` (включая alias-mutation panic), `e2e_named_eq_args_and_class_task_asan`, `e2e_user_demo_snippet_asan` (демо из мини-дизайна целиком на временных `data/config.toml` и `data/tasks.csv`).
    - Свежий прогон: `compiler` `cargo test` **59/59 passed** (`1.39s`), `compiler` `cargo build --release` (`7.63s`), smoke-run release `cunec` на `examples/hello.cn`, `examples/planner.cn`, `examples/task_cli.cn -- ../examples/tasks.csv` (exit 0).
  - **Обновление 2026-12-24 (закрыты 4 пробела перед лямбдами)**:
    - В `runtime/src/lib.rs` добавлены ссылочные множества без CoW: `CuneSet` (`Rc<RefCell<HashSet<String>>>`, `cune_set_{new,clone,free,add,remove,contains,len}`) и `CuneISet` (`Rc<RefCell<HashSet<i64>>>`, `cune_iset_{new,clone,free,add,remove,contains,len}`).
    - **1. `T?` поля класса через `cune_link_field`**: добавлен helper `fmt_link_opt_class_field` в `compiler/src/llvm_codegen.rs`, используется в `emit_class_ctor` (header и body defaults), `Stmt::Assign(Expr::Field)` и `Stmt::Assign(Expr::Ident)` (неявный `self.`), включая `null` и `Task -> Task?` через `emit_opt_wrap`.
    - **2. `cune_retain`/`cune_release` для trait-локалов**: добавлены release в `emit_release_slot`, retain в `Stmt::Let` (для заимствованных выражений), retain-before-release в `Stmt::Assign(Expr::Ident)` (работает самоприсваивание `d = d`), retain-if-borrowed в `emit_return` (`RetType::Value` и `RetType::FallibleValue`), а также `%CuneOpt_trait` / `%CuneRes_trait` (пойман реальный баг при компиляции `tryPet() -> Describable!`).
    - **3. Базовый ссылочный `Set` (`{T}`)**: добавлены `TypeExpr::Set`, `Expr::Set`, `BinOp::In` в AST/parser/sema/generics/llvm_codegen, `.add()`, `.remove()`, `.contains()`, `.len()`, `x in s`, O(1) `clone` при биндинге `let alias = s` и `add` в `for` direct-mutation guard.
    - **4. Кэширование среднего операнда в цепочках сравнений**: добавлен `Expr::ChainedCmp` в AST/parser/sema/generics/llvm_codegen; каждый операнд вычисляется ровно один раз с short-circuit переходом (`br i1 ok, label %next, label %end`), поддерживается и `in` внутри цепочки.
    - Добавлены 4 E2E ASan/LSan теста: `e2e_opt_class_field_reassign_link_asan`, `e2e_trait_local_retain_release_asan`, `e2e_set_operations_and_ref_semantics_asan`, `e2e_chained_cmp_caches_middle_operand_asan`.
    - Свежий прогон: `runtime` `cargo build --release` (`1.51s`), `compiler` `cargo test` **63/63 passed** (`1.46s`), `compiler` `cargo build --release` (`6.16s`).
  - **Обновление 2026-12-24 (закрытие пробелов: лямбды на списках, `for` по `Set`/`Map`, `STR_POOL`, eager unlink drop, `Trait?`)**:
    - В `runtime/src/lib.rs`:
      - Добавлены `cune_str_pool_mark()` / `cune_str_pool_reset(mark)`.
      - Добавлены `release_header(ptr, dec_icnt)` и `cune_unlink_release(ptr)`.
      - В `cune_link_field` запись `*slot = nv` перенесена до вызова `release_header(old_val.cast(), true)`, чтобы дети при `p.opt = null` / переприсваивании освобождались сразу при `rc == 0 && icnt == 0` (а не оставались до sweep).
      - Общий `iter_count: u32` внутри `Rc<RefCell<MapInner/SetInner>>` для алиасов, `cune_{map,imap,set,iset}_iter_{enter,exit}`, panic при мутации во время обхода (`"cannot mutate collection while iterating"`), `cune_set_values` / `cune_iset_values`.
    - В `compiler/src/{sema,llvm_codegen}.rs`:
      - Инлайн-лямбды для массивов `.filter` / `.map` / `.forEach` (включая `fn(...)` с `return`, вложенное затенение, `Class`-элементы, очистку временного массива-приёмника) и запрет нетипизированных standalone-лямбд в sema (синтаксис `|` не используется из-за `lex_rejects_union_pipe`).
      - В `emit_stmt(Stmt::Expr)` вызовы `print(...)` с аргументами, проходящими `is_pure_str_pool_expr`, оборачиваются в `cune_str_pool_mark()` / `cune_str_pool_reset(mark)`.
      - В `%{Class}_drop` подключён `cune_unlink_release`.
      - Для `LTy::Opt(Class|Trait)`: `emit_opt_retain_val` / `emit_opt_release_val`, освобождение свежих `Class`/`Trait`/`Opt(Class|Trait)` временных аргументов после вызовов пользовательских `fn`, retain при `return` заимствованных `Opt(Class|Trait)` в функциях и лямбдах.
      - В `e2e_lambdas_filter_map_foreach_asan` исправлен порядок `env_depth = self.env.len()` до `push_env()`, чтобы `return` внутри лямбды освобождал параметры лямбды.
    - Добавлены 7 E2E/sema тестов: `e2e_set_iter_reassign_and_alias_panic_asan`, `e2e_map_iter_and_alias_panic_asan`, `e2e_str_pool_loop_flat_asan`, `e2e_lambdas_filter_map_foreach_asan`, `e2e_drop_unlinks_child_eagerly_asan`, `e2e_opt_trait_asan`, `sema_forbids_invalid_lambdas_and_set_mutations`.
    - Свежий прогон:
      - `runtime` `cargo build --release` → exit 0 (`4.18s`, 0 warnings), `libcune_rt.a` = `22M`.
      - `compiler` `cargo test` → **70 passed; 0 failed** (`4.97s`, 0 warnings).
      - `compiler` `cargo build --release` → exit 0 (`24.40s`, 0 warnings), `cunec` = `1.5M`.
      - Smoke-run release `cunec`: `hello.cn` (exit 0), `planner.cn` (exit 0), `task_cli.cn -- ../examples/tasks.csv` (`tasks=3 done=2 total_minutes=195`, exit 0).
  - Обновлены `README.md` и `NOTES.md`.

  - **Обновление 2026-12-24 (память, `Set<float/Class>`, `[K: V]`, trait bounds, `cune`)**:
    - `runtime`: O(1) удаление слота из heap (`slot_of`), write-barrier в `cune_retain` во время sweep, drop-хуки при reclaim (освобождение буферов коллекций и unlink детей), icnt-учёт элементов объектных массивов + `cune_arr_visit` (цикл через `[Class]` теперь собирается), shutdown чистит `pending_drops`.
    - `compiler`: исправлено освобождение локальных переменных на `break`/`continue` из вложенных блоков (release всех scope до тела цикла), корректная инициализация дефолтов `[]`/`{}` (раньше был невалидный IR `store ptr 0`), клонирование коллекций при записи в поля и передаче в конструктор, retain для `arr[i] = class`, sema-ограничения для `Map` (ключи `int/str`, значения value-типов) и `Set`.
    - Новые тесты: `e2e_float_set_operations_and_ref_semantics_asan`, `e2e_class_set_identity_and_gc_asan`, `e2e_class_set_gc_clears_after_scope_asan`, `e2e_cycle_owning_array_released_on_sweep_asan`, `e2e_cycle_external_child_not_leaked_asan`, `e2e_heap_slot_churn_and_live_count_asan`, `sema_rejects_unsupported_set_element_types`, `sema_rejects_unsupported_map_types`, `e2e_trait_bounds_on_generics_asan`, `generic_trait_bounds_are_enforced`.
    - Свежий прогон:
      - `runtime` `cargo build --release` → exit 0, 0 warnings.
      - `compiler` `cargo test` → **82 passed; 0 failed**.
      - `compiler` `cargo build --release` → exit 0.
      - `cune` `cargo test` → 5 unit + 4 CLI passed.
      - Smoke release `cunec`: `hello.cn`, `planner.cn`, `task_cli.cn -- tasks.csv` (exit 0).

## Обновление 2026-12-25 (first-class замыкания и `?`-оператор)
- `compiler/src/ast.rs`: добавлены `TypeExpr::Fn { params, ret }`, `Expr::Try`, общий `lambda_free_vars`.
- `compiler/src/parser.rs`: парсинг типа `fn(T1, T2) -> R`, постфиксного `expr?`.
- `compiler/src/sema.rs`: тип `Ty::Fn`, проверка вызова замыканий (переменные, поля классов, результаты вызовов), захват по значению с запретом присваивания захваченным переменным и захвата `File`, вывод типа `Expr::Lambda`, проверки `?` для `T!`/`T?`, проверка `fn`-коллбэков для `.filter/.map/.forEach`.
- `compiler/src/llvm_codegen.rs`:
  - `LTy::Fn`, кодогенерация замыкания как heap-объекта `{ %CuneObjHeader, fn_ptr, captures... }` с `CuneTypeDesc` (visit/drop), сохранением/клонированием захваченных значений и освобождением при уничтожении; косвенный вызов через `%CuneClosure`.
  - Захват классов/замыканий через `cune_retain`/`cune_release`, массивов/Set/Map/каналов через `*_clone`/`*_free`; поддержка `fn`-полей классов, массивов замыканий, передачи замыканий в `.filter`/`.map`/`.forEach`.
  - `emit_try_expr`: проброс ошибки/`null` через `RetType` текущей функции; исправлен лишний retain при возврате свежего класса/замыкания из функции (retain только для заимствованных выражений).
  - `print`/интерполяция для `LTy::Fn` печатают `<fn>`.
- Тесты: `e2e_try_operator_propagates_errors_asan`, `e2e_try_operator_propagates_optional_asan`, `sema_rejects_misused_try_operator`, `e2e_first_class_closures_asan`, `e2e_closures_capture_and_hof_callbacks_asan`, `e2e_closure_arrays_asan`, `sema_checks_closures`.
- Свежий прогон: `compiler` `cargo test` → **96 integration + 1 unit passed, 0 failed**; `cune` `cargo test` → 5 unit + 5 CLI passed; smoke `examples/{hello,planner,task_cli,tour}.cn` exit 0; живой `cune run` с `?` и замыканием на ввод `17`/`abc` проверен.

## Остающиеся честные пробелы
- `STR_POOL` пока сбрасывается mark/reset только вокруг чистых `print(...)` statement-выражений (`is_pure_str_pool_expr`); остальные временные строки очищаются при завершении потока/процесса.
- `Map` значения ограничены value-типами (`int/float/bool/str/enum`): рантайм хранит сырые байты без retain/release, поэтому `Map<str, Class>` и вложенные коллекции в значениях запрещены компилятором.
- Для `Set` поддерживаются `{int}`, `{float}`, `{str}`, `{Class}` (идентичность указателя); `Set<trait>`, `Set<optional>`, `Set<[T]>`, `Set<fn>` запрещены.
- `Set<Class>`/`Map`-элементы не участвуют в графе циклов (в отличие от `[Class]`-массивов): цикл через Set может не собраться (утечка, не UAF).
- Замыкания захватывают переменные по значению; захват `File` запрещён; замыкания не могут возвращать `T!` (нет fallible-лямбд).
- Не реализованы: `par for`, async-планировщик.
- `libcune_rt.a` собран стабильным `rustc` без `-Zsanitizer=thread`, поэтому в TSan-тестах нужен минимальный `tsan.supp` для `cune_chan_{send,recv}_{raw,str}` + `__tsan_release`/`__tsan_acquire` вокруг send/recv.
- `libcune_rt.a` весит `22M` (unstripped Rust `std`).

## Следующий шаг
1. `par for` и async-планировщик.
2. Память: `Set`/`Map` в графе циклов, `Map<str, Class>`, `STR_POOL` scopes вне `print`, shutdown потоков с drop.
3. Fallible-лямбды (`fn(...) -> T!`) при необходимости.
