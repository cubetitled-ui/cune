# Язык cune — справочник

> Статус: v1-прототип (2026-12-24). Компилятор `cunec` (Rust + LLVM 21), рантайм `libcune_rt.a` (Rust).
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

- Файл `.cn` состоит из `import core.x;`, объявлений (`fn`, `class`, `enum`, `trait`, `impl`) и `fn main()`.
- Точка входа: `fn main()` (exit code 0) или `fn main() -> !` для ошибок.
- Комментарии: `// строка` и `/* блок */`.
- Инструкции разделяются переводами строк; `;` не обязательна.

```cune
import core.fs;

fn main() {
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

Ключи `Map` — `int` или `str`; значения — только value-типы (`int`, `float`, `bool`, `str`, `enum`).

## 4. Переменные и изменяемость

```cune
let name = "cune";      // неизменяемая
var count = 0;          // изменяемая
count += 1;
count = count * 2;
```

`let`-переменная класса всё равно позволяет мутировать объект через поля (`var`-поля), но не переприсвоить саму ссылку.

## 5. Операторы

Арифметика `+ - * / %`, сравнение `== != < <= > >=`, логика `&& || !`, диапазоны `a..b` и `a..=b`.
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
`.contains(sub)`, `.startsWith(p)`, `.endsWith(s)`, `.len()`.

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
for true {               // «пока»: цикл с условием (`for !cond` = while !cond)
    break;
}
```

`break` и `continue` работают из вложенных блоков (локальные значения освобождаются корректно).

`switch` по enum:

```cune
let label = switch status {
    .Ready -> "ready",
    .Blocked -> "blocked",
    .Done -> "done",
};
```

## 8. Ошибки как значения

Функция с `T!` возвращает значение или ошибку. Обработка через `or`:

```cune
fn parse(n: int) -> int! {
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
fn parsePositive(text: str) -> int! {
    let n = int(text)?;          // ошибка из int() уходит из parsePositive
    if n <= 0 { fail "not positive"; }
    return n;
}

fn lookup(m: [str: int], k: str) -> int? {
    let v = m.get(k)?;           // null уходит из lookup
    return v * 2;
}

fn main() -> ! {
    let n = parsePositive("42")?;   // в main() -> ! ошибка печатается и даёт код 1
    print(n);
}
```

`?` на `T!` требует, чтобы объемлющая функция возвращала `!` или `T!`; `?` на `T?` требует возврата `T?`.

## 9. Функции

```cune
fn add(a: int, b: int) -> int {
    return a + b;
}

fn greet(who: str) -> str {
    return "hello, {who}!";
}
```

- Именованные аргументы при вызове: `new Config(appName = "x")` (см. классы).
- `defer expr;` выполняет выражение при выходе из области.
- Замыкания — значения первого класса. Тип функции пишется как `fn(int, int) -> int` (без `->` — возврат `unit`):

```cune
fn apply(f: fn(int) -> int, x: int) -> int {
    return f(x);
}

fn makeAdder(n: int) -> fn(int) -> int {
    return (x: int) => x + n;
}

fn main() {
    let inc = (x: int) => x + 1;
    let add10 = makeAdder(10);
    print(inc(5));              // 6
    print(add10(32));           // 42
    print(apply((x: int) => x * 2, 7)); // 14
}
```

  - Захват внешних переменных — **по значению** на момент создания замыкания; присваивать захваченной переменной внутри нельзя (`cannot assign to captured variable`).
  - Захваченные классы удерживаются через RC, массивы/Set/Map/каналы клонируются; `File` захватывать нельзя.
  - Параметры вне инлайн-лямбд должны быть с явными типами. Инлайн-лямбды без типов по-прежнему работают в `.filter(x => ...)`, `.map(x => ...)`, `.forEach(x => ...)`; туда же можно передать переменную-замыкание.

## 10. Generics

```cune
fn show<T: Describe>(v: T) -> str {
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

    pub fn isDone() -> bool {
        return self.status == .Done;
    }

    pub var fn spend(m: int) -> int! {
        if m <= 0 { fail "minutes must be positive"; }
        self.minutes += m;
        return self.minutes;
    }
}

fn main() {
    var t = new Task("ship", "hidden");
    t.spend(30) or err e { print(e.message); };
}
```

- Поля в заголовке конструктора и в теле класса; `pub` открывает наружу, по умолчанию приватно.
- `new Task(...)` создаёт объект; аргументы заголовка можно пропускать при наличии дефолтов.
- `self` доступен в методах; `var fn` может мутировать объект.
- Класс может реализовать trait: `class Dog(...) : Describable { ... }` или `impl Describable for Dog { ... }`.
- `class`-объект нельзя передать между задачами, если он не глубоко иммутабелен.

## 12. Traits и enums

```cune
pub trait Describe {
    fn describe() -> str;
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

Массивы, Set и Map — ссылочные (без CoW): алиас видит мутации. Мутация коллекции во время `for` по ней аварийно завершает программу.

## 14. Задачи и каналы

```cune
fn worker(ch: Channel<int>) {
    for true {
        let x = ch.recv() or break;
        print(x);
    }
}

fn main() {
    var ch: Channel<int> = Channel.new();
    let task = spawn(worker, ch);
    ch.send(1);
    ch.close();
    join(task);
}
```

Сообщения должны быть sendable (значения, enum, глубоко иммутабельные классы); мутабельный `class` через канал передать нельзя.

## 15. Встроенное и модули

- `print(x)`, `sys.args() -> [str]`, `sys.env(key) -> str?`, `sys.exit(code)`.
- Python-подобные преобразования:
  - `int(text) -> int!` — разбор строки (ошибка на нечисле); алиас `parseInt(text)`.
  - `int(n)` для `int` — как есть; `int(f)` для `float` — отбрасывание дробной части (к нулю).
  - `float(text) -> float!` — разбор строки; алиас `parseFloat(text)`. `float(4)` → `4.0`.
  - `str(x)` — в строку для `int`, `float`, `bool`, `str`, `enum`, `class`, `[T]`.
- `import core.fs;` / `core.io;` / `core.json;` / `core.toml;` / `core.csv;` / `core.sys;`.
- `Path("...")` для путей.
- JSON/TOML/CSV: парсинг в классы и сериализация (`json.read<T>(text)`, `json.write(obj)` и т.п. — см. `examples/planner.cn`).

### Чтение с клавиатуры

```cune
import core.io;

fn main() {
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

fn main() {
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

## 16. Память (кратко)

Автоматическая: подсчёт ссылок + локальный инкрементальный сборщик циклов; классы живут в куче задачи, значения копируются, между задачами летают только значения. В коде нет `malloc/free`, `Rc`, лайфтаймов или `unsafe`.

## 17. Ограничения (честно)

- Нет `par for` и async-планировщика; задача = поток ОС.
- Замыкания захватывают переменные по значению (не по ссылке); захват `File` запрещён.
- `Set` поддерживает `int`, `float`, `str`, `class`; `Map` значения ограничены value-типами.
- Временные строки вне чистых `print(...)` живут до конца потока.
- Нет наследования классов (композиция + traits), нет исключений (ошибки значениями).
