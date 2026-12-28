# Язык cune — справочник

> Статус: v1-прототип (2026-12-28). Компилятор `cunec` (Rust + LLVM 21), рантайм `libcune_rt.a` (Rust).
> Этот документ описывает **реализованное** подмножество, а не задумку. Ограничения перечислены в конце.

## 1. Запуск

```bash
cd runtime  && cargo build --release     # один раз: libcune_rt.a
cd compiler && cargo build --release     # cunec
./target/release/cunec run ../examples/hello.cn
```

Удобнее через проектную утилиту `cune` (аналог cargo):

```bash
cune new hello && cd hello && cune run
cune doc            # полный мануал по командам и cune.toml
```

`cune` должен быть в `PATH` (например, `~/.local/bin/cune`).

## 2. Структура программы

- Файл `.cn` состоит из `import core.x;`, объявлений (`const`, `fun`, `class`, `enum`, `trait`, `impl`) и `fun main()`.
- Точка входа: `fun main()` (exit code 0) или `fun main() -> !` для ошибок.
- Комментарии: `// строка` и `/* блок */`.
- `;` обязательна после обычных инструкций (`let`, `var`, выражение, `return`, `const` и т.п.). После блочных выражений (`if`, `switch`, `or { ... }`, `or err { ... }`) `;` можно опустить.

```cune
import core.fs;

fun main() {
    print("hello");
}
```

## 3. Типы

| Тип | Запись | Пример |
| :-- | :-- | :-- |
| Целые | `int` (i64) | `42`, `-7` |
| Дробные | `float` (f64) | `3.5` |
| Логический | `bool` | `true`, `false` |
| Строка | `str` | `"text"` |
| Путь | `Path` | `Path("file.txt")` |
| Массив | `[T]` | `[1, 2, 3]`, `[]` |
| Множество | `{T}` | `{1, 2}`, `{}` |
| Словарь | `Map<K, V>` или `[K: V]` | `["a": 1]`, `[:]` |
| Опциональное | `T?` | `int?`, `Node?`, `null` |
| Ошибочное | `T!` | `int!`, `!` (unit-ошибка) |
| Класс | имя класса | `Task` |
| Trait | имя trait | `Describable` |
| Enum | имя enum | `Status` |
| Канал | `Channel<T>` | `Channel<int>` |
| Файл | `File` | `core.fs` |

Ключи `Map` — `int` или `str`; значения — value-типы (`int`, `float`, `bool`, `str`, `enum`, `Path`) и классы (`Class`).
Классы внутри `[Class]`, `{Class}` и `Map<K, Class>` участвуют в графе циклов и собираются автоматически.

## 4. Переменные и изменяемость

```cune
let name = "cune";      // неизменяемая
var count = 0;          // изменяемая
count += 1;
count *= 3;
count /= 2;
count %= 5;
```

`let`-переменная класса всё равно позволяет мутировать объект через поля (`var`-поля), но не переприсвоить саму ссылку.
Массивы, `Set` и `Map` — ссылочные коллекции: изменять их элементы и вызывать мутирующие методы можно и через `let`-переменную или обычный параметр функции; `var` нужен только для переприсваивания самой переменной.

### Константы

```cune
const LIMIT = 10;
const NAME: str = "cune";
const GREETING = "hi " + NAME;

fun main() {
    print("{GREETING}: {LIMIT}");
}
```

`const` объявляется на верхнем уровне, вычисляется во время компиляции (LLVM сворачивает выражение) и не создаёт накладных расходов в рантайме. Константа может ссылаться на литералы и ранее объявленные константы; `pub const` доступна при импорте модуля. Тип можно указать явно (`const X: int = 1;`).

## 5. Операторы

Арифметика `+ - * / %`, битовые `& | ^ << >> >>> ~` (для `int`, есть составные `&= |= ^= <<= >>= >>>=`), сравнение `== != < <= > >=`, логика `&& || !`, диапазоны `a..b` и `a..=b`.
Цепочки сравнений допустимы: `0 < x <= 10`.
`+` конкатенирует строки.

```cune
let s = "a" + "b";
let in_range = 0 < n <= 100;
```

## 6. Строки и интерполяция

```cune
let who = "world";
print("hello, {who}!");        // hello, world!
print("{who=}");              // who=world  (отладочная форма)
```

Строковые методы: `.trim()`, `.strip()`, `.upper()`, `.lower()`, `.split(sep)`, `.replace(from, to)`,
`.contains(sub)`, `.startsWith(p)`, `.endsWith(s)`, `.len()`, `.byteLen()`, `.byteAt(i)`, `.byteSlice(start, end)`, `.u64At(byteOffset)`, `.bytes() -> [int]`, `.isEmpty()`, `.find(sub) -> int?`, `.findFrom(sub, start) -> int?`,
`.slice(start, end)`, `.repeat(n)`, `.reverse()`, `.chars() -> [str]`, `.lines() -> [str]`.
У `float` есть `.toFixed(digits: int) -> str` — фиксированное число знаков после точки, например `(3.14159).toFixed(2)` → `"3.14"`.
Индексация `s[i]`, `s[-1]` и срез `s[i..j]` работают по Unicode-символам (UTF-8 безопасно).
Оператор `in` работает для `{T}`, `[T]`, `Map` (по ключам) и `str` (подстрока).

## 7. Управление потоком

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
for i, item in items { }  // индекс и элемент массива
for k, v in map { }       // ключ и значение словаря
while cond { }            // цикл с условием (алиас `for cond { }`)
for true {               // «пока»: цикл с условием (`for !cond` = while !cond)
    break;
}
```

`if` работает и как выражение (обязателен `else`):

```cune
let sign = if x > 0 { "pos" } else if x < 0 { "neg" } else { "zero" };
```

`break` и `continue` работают из вложенных блоков (локальные значения освобождаются корректно).

`switch` работает по `enum`, `int`, `str` и `bool`:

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

## 8. Ошибки как значения

Функция с `T!` возвращает значение или ошибку. Обработка через `or`:

```cune
fun parse(n: int) -> int! {
    if n < 0 { fail "negative"; }
    return n;
}

let x = parse(3) or -1;            // значение по умолчанию
let y = parse(-1) or err e {       // блок по ошибке
    print(e.message);
    return;
};
parse(5) or fail;                 // пробросить ошибку дальше
parse(5) or return;               // выйти из функции
```

`fail "msg"` в `main() -> !` завершает программу с ненулевым кодом.
Опциональное значение распаковывается так же: `opt or 0`, `opt or err e { ... }`, `opt or return`.

Оператор `?` пробрасывает ошибку (или `null` для `T?`) из текущей функции:

```cune
fun parsePositive(text: str) -> int! {
    let n = int(text)?;          // ошибка из int() уходит из parsePositive
    if n <= 0 { fail "not positive"; }
    return n;
}

fun lookup(m: [str: int], k: str) -> int? {
    let v = m.get(k)?;           // null уходит из lookup
    return v * 2;
}

fun main() -> ! {
    let n = parsePositive("42")?;   // в main() -> ! ошибка печатается и даёт код 1
    print(n);
}
```

`?` на `T!` требует, чтобы объемлющая функция возвращала `!` или `T!`; `?` на `T?` требует возврата `T?`.
Оператор `or` имеет низкий приоритет: в сравнении результат нужно брать в скобки — `(m.get(k) or 0) == 1`, иначе `0` сравнение уйдёт в правую часть `or`.

## 9. Функции

```cune
fun add(a: int, b: int) -> int {
    return a + b;
}

fun square(x: int) -> int => x * x;   // однострочная форма
```

- Именованные аргументы при вызове: `new Config(appName = "x")` (см. классы).
- `defer expr;` выполняет выражение при выходе из области.
- Замыкания — значения первого класса. Тип функции пишется как `fun(int, int) -> int` (без `->` — возврат `unit`):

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

  - Захват внешних переменных — **по значению** на момент создания замыкания; присваивать захваченной переменной внутри нельзя (`cannot assign to captured variable`).
  - Захваченные классы удерживаются через RC, массивы/Set/Map/каналы клонируются; `File` захватывать нельзя.
  - Параметры вне инлайн-лямбд должны быть с явными типами. Инлайн-лямбды без типов работают в `.filter(x => ...)`, `.map(x => ...)`, `.forEach(x => ...)`, `.any(x => ...)`, `.all(x => ...)`, `.find(x => ...)`, `.count(x => ...)`, `.reduce(init, (acc, x) => ...)` и `.parMap(x => ...)`.
  - `.parMap(x => ...)` выполняет отображение параллельно на пуле потоков ОС (результат детерминирован). Компилятор требует sendable-тип элементов, sendable-захваты и возвращаемый тип `int`, `float`, `bool`, `str` или `enum`.

## 10. Generics

```cune
fun show<T: Describe>(v: T) -> str {
    return "<{v.describe()}>";
}
```

Мономорфизация на этапе компиляции; trait bounds проверяются статически (неизвестный trait или класс без `impl`/`: Trait` — ошибка).

## 11. Классы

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

- Поля в заголовке конструктора и в теле класса; `pub` открывает наружу, по умолчанию приватно.
- `new Task(...)` создаёт объект; аргументы заголовка можно пропускать при наличии дефолтов.
- `self` доступен в методах; `var fun` может мутировать объект.
- Класс может реализовать trait: `class Dog(...) : Describable { ... }` или `impl Describable for Dog { ... }`.
- `class`-объект нельзя передать между задачами, если он не глубоко иммутабелен.

## 12. Traits и enums

```cune
pub trait Describe {
    fun describe() -> str;
}

pub enum Status { Ready, Blocked, Done }
```

Trait-значение (`Describe` как тип параметра/переменной) диспетчеризуется через fat pointer.
Enum в `switch` сравнивается по вариантам `.Ready`.

## 13. Коллекции

```cune
var xs = [1, 2, 3];
xs.append(4);
let n = xs.len();
let head = xs[0];
let tail = xs[1..];
xs[0] = 10;
let idx = xs.get(1) or -1;    // безопасный доступ: T?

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

Методы массивов: `.len()`, `.isEmpty()`, `.append(x)`, `.pop() -> T?`, `.clear()`, `.first() -> T?`, `.last() -> T?`, `.u64At(byteOffset)` (LE u64 из массива байт `[int]`), `.sortPairs(vals)` (параллельная сортировка двух `[int]` по `(key, val)` как беззнаковые), `.reserve(n)`, `.appendU64(v)` (дописывает 8 LE-байт в `[int]`),
`.get(i) -> T?`, `.contains(x)`, `.indexOf(x) -> int?`, `.swap(i, j)`, `.reverse()`, `.reversed()`, `.sort()`, `.sorted()`,
`.join(sep)` (для `[str]`, `[int]`, `[float]`, `[bool]`), `.filter`, `.map`, `.forEach`, `.any`, `.all`, `.find`, `.count`, `.reduce`, `.parMap`.
Методы `Set`: `.add(x)`, `.remove(x)`, `.contains(x)`, `.len()`, `.isEmpty()`, `.clear()`, `.union(other)`, `.intersect(other)`, `.diff(other)`.
Методы `Map`: `.set(k, v)`, `.get(k) -> V?`, `.has(k)`, `.remove(k)`, `.len()`, `.isEmpty()`, `.clear()`, `.keys()`, `.values()`.

Массивы, Set и Map — ссылочные (без CoW): алиас видит мутации. Мутация коллекции во время `for` по ней аварийно завершает программу.

## 14. Задачи и каналы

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

Сообщения должны быть sendable (значения, enum, глубоко иммутабельные классы); мутабельный `class` через канал передать нельзя.
- `Channel.new()` создаёт неограниченный канал, `Channel.new(cap)` (например `Channel.new(256)`) — канал с ограниченной ёмкостью: `send` блокируется, пока очередь заполнена.

## 15. Встроенное и модули

- `print(x)`, `eprint(x)`, `assert(cond)` / `assert(cond, msg)`, `format(template, ...)`, `sys.args() -> [str]`, `sys.env(key) -> str?`, `sys.exit(code)`. `print`/`eprint` принимают `int`, `float`, `bool`, `str`, `Path`, `enum`, `class`, `[T]`, `fun`; для `T?`/`T!` сначала нужно распаковать значение (`or`, `?`, `if let`) — иначе ошибка компиляции.
- `math`: `math.abs`, `math.min`, `math.max`, `math.clamp`, `math.sqrt`, `math.pow`, `math.floor`, `math.ceil`, `math.round`, `math.sin`, `math.cos`, `math.tan`, `math.log`, `math.pi()`.
- Python-подобные преобразования:
  - `int(text) -> int!` — разбор строки (ошибка на нечисле); алиас `parseInt(text)`.
  - `int(n)` для `int` — как есть; `int(f)` для `float` — отбрасывание дробной части (к нулю).
  - `float(text) -> float!` — разбор строки; алиас `parseFloat(text)`. `float(4)` → `4.0`.
  - `str(x)` — в строку для `int`, `float`, `bool`, `str`, `enum`, `class`, `[T]`.
- `import core.fs;` / `core.io;` / `core.json;` / `core.toml;` / `core.csv;` / `core.sys;` / `core.math;` / `core.time;` / `core.rand;` / `core.path;` (неизвестный `core.*` отклоняется при компиляции).
- `fs`: `read`, `readBytes` (`[int]!`, байты 0..255), `readRaw` (`str!`, сырые байты для `byteLen`/`byteAt`/`u64At`), `write`, `writeBytes(path, bytes: [int])`, `writeInts(path, values: [int])` (8 LE-байт на элемент), `append`, `exists`, `isDir`, `isFile`, `size`, `listDir`, `mkdir`, `copy`, `rename`, `remove`, `removeAll` (принимают `str` или `Path`).
- `io`: `readLine() -> str?`, `readAll() -> str!`, `readBytes() -> [int]!` (все байты stdin, 0..255), `write(s)`, `writeln(s)`, `ewrite(s)`, `writeBytes(bytes: [int])` (побайтовая запись в stdout без пути `/dev/stdout`), `flush()`.
- `sys`: `args() -> [str]`, `env(key) -> str?`, `home() -> str?`, `cwd() -> str!`, `chdir(p) -> !`, `platform() -> str`, `arch() -> str`, `pid() -> int`, `exec(cmd, args) -> int!`, `capture(cmd, args) -> str!`, `exit(code)`.
- `math`: `abs`, `sign`, `min`, `max`, `clamp`, `sqrt`, `pow`, `floor`, `ceil`, `round`, `trunc`, `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `hypot`, `exp`, `log`, `log2`, `log10`, `pi()`, `e()`, `tau()`.
- `time`: `nowMs() -> int`, `nowSecs() -> int`, `monotonicNs() -> int`, `sleepMs(ms: int)`.
- `rand`: `seed(s: int)`, `int(lo: int, hi: int) -> int`, `float() -> float`, `bool() -> bool`.
- `path`: `join(a, b)`, `dirname(p)`, `basename(p)`, `stem(p)`, `ext(p)`, `normalize(p)`, `isAbs(p) -> bool`, `abs(p) -> str!`.
- `Path("...")` или `new Path("...")` для путей (`Path` — неизменяемое строковое значение; методы `.exists()`, `.readText() -> str!`, `.writeText(text) -> !`).
- JSON/TOML/CSV: парсинг в классы и сериализация (`json.read<T>(text)`, `json.write(obj)` и т.п. — см. `examples/planner.cn`).

## 15a. Пакетный менеджер (`cune`)

```bash
cune new --lib mylib && cd mylib
cune publish                         # в $CUNE_HOME/registry/mylib/0.1.0 (по умолчанию ~/.cune/registry)

cune new myapp && cd myapp
cune add mylib@0.1.0                 # из локального реестра
cune add mylib --path ../mylib       # локальная path-зависимость
cune add other --git https://...     # git-зависимость (--rev / --tag / --branch)
cune install                         # разрешить и обновить cune.lock
cune list                            # список зависимостей и пакетов в реестре
cune remove mylib
```

В `cune.toml`:

```toml
[dependencies]
mylib = { path = "../mylib" }
shared = "0.1.0"
```

Импорт: `import mylib;` (точка входа `src/lib.cn` или `entry` из `cune.toml`) и `import mylib.sub;` (`src/sub.cn`). `cune.lock` фиксирует версии и контрольные суммы `fnv64:`.

## 15b. Нативный FFI (`extern "lib"` и `core.ffi`)

Любая библиотека (SDL2, OpenBLAS, SQLite, libc и т.д.) подключается из **обычного `.cn`-пакета** через `dlopen`/`dlsym` (как Python `ctypes`), без правок компилятора или рантайма:

```cune
import core.ffi;

extern "SDL2" {
    fun SDL_Init(flags: u32) -> i32;
    fun SDL_GetVersion(ver: ptr);
    fun SDL_Quit();
}

extern "c" fun c_strlen(s: str) -> usize as "strlen";
```

Поддерживаемые C-типы в `extern`: `int`/`i64`/`u64`/`usize`, `i32`/`u32`, `i16`/`u16`, `i8`/`u8`, `ptr` (в `cune` — `int`), `float`/`f64`/`f32`, `bool`, `str`.
В `core.ffi`: `alloc(n)`, `free(p)`, `readU8/I32/U32/I64(p, off)`, `writeU8/I32/U32/I64(p, off, v)`, `readF32/F64(p, off)`, `writeF32/F64(p, off, v)`, `readCStr(p)`, `writeF64Buf(p, xs)`, `readF64Buf(p, n)`, `writeU32Buf(p, xs)`, `sym(lib, name) -> int!`.

## 15c. Удобства и синтаксический сахар

- **Литералы**: шестнадцатеричные `0xFF_00`, двоичные `0b1010_0101`, восьмеричные `0o755` (с разделителем `_`), минимальный `i64`: `-9223372036854775808` (голый `9223372036854775808` отклоняется).
- **Конвейер `|>`**: `x |> f |> g(y)` разворачивается в `g(f(x), y)` (связывается теснее `or`, свободнее `||`). Одиночный `|` по-прежнему запрещён.
- **Отрицательное вхождение `!in`**: `x !in arr`, `k !in map`, `"xy" !in s` разворачивается в `!(x in ...)`.
- **`if let`**: распаковка опционала `T?`: `if let b = maybeBox(true) { ... } else if let b2 = other { ... } else { ... }`.
- **Ошибочные функции и лямбды**: типы `fun(T) -> R!` и `fun(T) -> !`, а также лямбды `fun(x: int) -> int! { ... }` и `fun(x: int) -> ! { ... }`. Внутри работают `fail` и `?`.
- **Блоки `or { ... }` и `or err e { ... }`**: последнее выражение в блоке теперь возвращается как fallback-значение (в т.ч. `let x = f() or err e { print(e); -1 };`).
- **Строки и математика**: `str.{padLeft(w, pad), padRight(w, pad), count(sub)}`, `math.{deg(rad), rad(deg)}`.
- **`format(template, ...)`**: printf-подобное форматирование по строковому литералу: `%d` (int), `%s` (любое печатаемое значение), `%f` (float), `%.Nf` (float с N знаками, 0..=20), `%%` (процент). Шаблон должен быть строковым литералом; число и типы аргументов проверяются компилятором, в рантайме шаблон не парсится. Пример: `format("cpu=%.2f ms, n=%d, %%", x, n)`.
- **Интерактивный REPL**: `cune repl` (поддерживает многострочный ввод, `:help`, `:list`, `:ir`, `:reset`, `:quit`, а также зависимости текущего `cune.toml`).
- **Перегрузка операторов**: на классах можно определять `__add__`, `__sub__`, `__mul__`, `__div__`, `__mod__`, `__neg__`, `__eq__` (`!=` отрицается автоматически).
- **`or retry N`**: контекстный повтор падающего выражения `let x = flaky() or retry 3;` (до `N` дополнительных попыток; если все неудачны — ошибка уходит дальше).
- **`arena { ... }`**: блок с O(1)-сбросом временных строк `STR_POOL` на нормальном выходе (удобно для кадров игр, парсеров и циклов).
- **Устранение bounds-check**: в циклах `for i in 0..xs.len()` без мутации `xs` и переприсваивания `i` компилятор автоматически убирает проверки границ для `xs[i]`. Для циклов `for i in start..end` также поддерживаются индексы `xs[i - k]` (константа `k >= 0`): перед циклом один раз проверяется `start >= k && end <= xs.len()`, после чего проверки границ и загрузки указателя данных для `xs` выносятся из горячего цикла.

### Чтение с клавиатуры

```cune
import core.io;

fun main() {
    for true {
        let line = io.readLine() or break;   // str?; null = конец ввода (EOF)
        print("you said: {line}");
    }
}
```

`io.readLine()` читает одну строку из stdin (без завершающего `\n`), возвращает `str?`:
`null` при EOF. Работает и с терминалом, и с пайпом: `echo hi | cune run`.

Числа из ввода:

```cune
import core.io;

fun main() {
    var sum = 0;
    for true {
        let line = io.readLine() or break;
        let n = int(line) or err e {        // int!: ошибка на нечисле
            print("skip '{line}': {e.message}");
            continue;
        };
        sum += n;
    }
    print("sum={sum}");
}
```

## 16. Память и сборщик (кратко)

Автоматическая: подсчёт ссылок (RC) + локальный инкрементальный сборщик циклов; классы живут в куче задачи, значения копируются, между задачами летают только значения. В коде нет `malloc/free`, `Rc`, лайфтаймов или `unsafe`.

Как это устроено:

- **Заголовок объекта** (24 байта): `rc`, `icnt_flags` (флаги + число входящих рёбер из полей/коллекций), `slot` (индекс в таблице GC-слотов) и `desc` (указатель на `CuneTypeDesc` с `visit`/`drop`/`is_sendable`/`needs_gc`/`obj_size`).
- **Выборочное отслеживание циклов**: компилятор строит граф ссылок типов классов (поля `Class`, `Opt`, `Array`, `Set`, `Map`; `Trait`/`fun`/`Channel` считаются потенциально отслеживаемыми). Классы, которые не могут находиться на цикле или вести к такому классу, получают `needs_gc = false` и не попадают в таблицу сборщика (`FLAG_NO_GC`): они освобождаются сразу при `rc == 0 && icnt == 0`. Циклы и всё, что на них ведёт, отслеживаются как раньше.
- **Сборка циклов**: инкрементальный mark-sweep по локальной куче задачи. Корни — объекты с `rc > icnt`, а также элементы коллекций, имеющих владельцев вне полей классов. Недостижимые объекты вызывают `drop` (освобождают коллекции и уменьшают `icnt`/`rc` детей) и возвращаются в slab. Глобальной остановки мира и сканирования стека нет.
- **Коллекции**: массивы, `Set<Class>` и `Map<K, Class>` участвуют в графе владения (`icnt` для элементов, `obj_cols` для временных владельцев). Поля классов типа `Trait`/`Trait?` удерживаются/освобождаются как объекты; `Channel`-поля клонируются при записи и освобождаются в `drop`.
- **Строки**: bump-арена на поток. Временные строки сбрасываются вокруг чистых `print`/`eprint`/`assert`/`io.*` и в циклах, где компилятор доказал, что строки не убегают (включая вызовы пользовательских функций со скалярными/строковыми аргументами и скалярным результатом). Кэш длин/ASCII строк инвалидируется сменой поколения за O(1). Разбор строк (`split` на 1-байтовом разделителе для строк до 64 КБ) использует SSE2-скан; `lines()` умеет разбивать файл на месте, без второй копии.
- **Предел памяти для `fs.read` + `lines()`**: файл остаётся в арене целиком, а массив строк содержит указатели на него; для потоковой обработки больших файлов используйте `fs.forEachLine`, чтобы не держать весь файл в памяти.

## 17. Ограничения (честно)

- Нет async-планировщика; задача = поток ОС (параллельный `.parMap` реализован поверх потоков ОС с проверкой sendable-захватов).
- Нет встроенного regex-движка, bigint и printf-форматирования (`printf("%.3f")`); для float есть `.toFixed(n)`, для строк — `.padLeft`/`.padRight`/интерполяция.
- Нет `const` внутри функций — только top-level `const`; константа может ссылаться только на литералы и ранее объявленные константы.
- `print`/`str` не форматируют `Optional`/`Fallible`/`Set`/`Map`/`Channel`/`File`; для них нужно распаковать/преобразовать значение.
- `.bytes()` материализует каждый байт как `i64` (8 байт на байт входа) — для больших данных предпочтительны `byteLen`/`byteAt`/`byteSlice`/`u64At`/`readRaw`.
- Замыкания захватывают переменные по значению (не по ссылке); захват `File` запрещён.
- `Set` поддерживает `int`, `float`, `str`, `class`; `Map` не поддерживает вложенные коллекции, `trait`, `optional` и `fun` в значениях.
- Временные строки вне чистых `print`/`eprint`/`assert`/`io.*` и циклов с доказанным не-убеганием живут до конца потока.
- Поля классов типа `File` не имеют клонирования: передача локального `File` в поле класса не поддерживает разделение владения; используйте `defer f.close()` в том же scope.
- `fs.read` + `.lines()` держит весь файл и массив указателей в памяти (для больших файлов используйте `fs.forEachLine`).
- Нет наследования классов (композиция + traits), нет исключений (ошибки значениями).
