# cune examples

Run any example with the built compiler from the repository root:

```bash
./compiler/target/release/cunec run examples/hello.cn
```

| File | What it shows |
| :--- | :--- |
| [`hello.cn`](hello.cn) | The smallest program: enums, a class with a `var fun`, errors with `fail` / `or err`. |
| [`ergonomics.cn`](ergonomics.cn) | Local `const`, printable `Optional`/`Fallible`, `Set`/`Map` printing. |
| [`tour.cn`](tour.cn) | The full feature tour: types, traits, generics, closures, channels, tasks, JSON/CSV and more. |
| [`planner.cn`](planner.cn) | A small planner: classes, JSON/TOML/CSV, file input and command handling. |
| [`task_cli.cn`](task_cli.cn) | Reads [`tasks.csv`](tasks.csv) and prints a task summary: run `cunec run examples/task_cli.cn -- examples/tasks.csv`. |

The compiler, runtime and `cune` project tool must be built first; see the
"Quick start" section of the main [`README.md`](../README.md).

Some examples accept command-line arguments after `--`. The arguments are
available through `sys.args()`, with the program name at index 0.
