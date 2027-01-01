# Research Lab Benchmark Suite

A self-contained, idiomatic 10-task benchmark suite comparing C++20 (`g++ -O2`,
`g++ -O3`, optional `clang++ -O3 -march=native`), Rust (`rustc -C opt-level=3`),
and cune (`cunec build`). Every task uses the same algorithm, the same Park-Miller
LCG (`seed = (seed * 48271) % 2147483647`), and exact stdout parity checking
against `g++ -O3`. No compiler-specific intrinsics, bit-packing tricks, or
hand-tuned hash tables are used.

## Running

```bash
python3 /home/cune/lang-research/bench/research_lab/run_lab.py
```

Useful flags:

```bash
# Subset of tasks/languages while debugging or spot-checking
python3 /home/cune/lang-research/bench/research_lab/run_lab.py \
  --tasks 01_sieve_vec 08_matmul_f64 --langs cpp_o3 rust_o3 cune --runs 5

# Override the cunec binary (default is /home/cune/lang-research/compiler/target/release/cunec,
# never stale ~/.local/bin/cunec)
python3 /home/cune/lang-research/bench/research_lab/run_lab.py \
  --cune-bin /path/to/cunec --runs 7 --warmup 2
```

All binaries are compiled and executed sequentially. Peak RSS is collected with
a dedicated `/usr/bin/time -f %M` probe run after timed runs so wrapper overhead
does not affect wall time and Python's RSS after `fork()` does not pollute
`ru_maxrss`. Results are written to `results/lab_<timestamp>.json`. Any compile
failure, runtime failure, timeout, nondeterminism, or stdout mismatch fails the
run with a non-zero exit code.

## Compiler Flags

- `cpp_o2`: `g++ -std=c++20 -O2 -ffp-contract=off -pthread`
- `cpp_o3`: `g++ -std=c++20 -O3 -ffp-contract=off -pthread`
- `cpp_clang_native`: `clang++-21` (or `clang++`) `-std=c++20 -O3 -march=native -ffp-contract=off -pthread`
- `rust_o3`: `rustc -C opt-level=3` (no `-C target-cpu=native`)
- `cune`: `/home/cune/lang-research/compiler/target/release/cunec build <src> -o <out>`

## Tasks

| Task | Workload & default size | Primary stress |
| --- | --- | --- |
| `01_sieve_vec` | Sieve of Eratosthenes up to `N = 5,000,000`, pushing flags and primes into dynamically grown arrays (no pre-reserve). | Dynamic array growth, byte indexing, loop bounds checks |
| `02_graph_bfs` | Directed sparse graph (`N = 200,000` nodes, out-degree 4..8, `~1.2M` edges) stored as flat CSR arrays, 4 BFS passes with flat queue. | Random DRAM gathers, flat array mutation, cache misses |
| `03_word_freq` | Synthetic vocabulary (2,000 ASCII words), 10,000 lines × 20 Zipf-skewed words, split by `" "`, count in hash map, sort `(word, count)` by `(count desc, word asc)`. | String allocation/split, hash map updates, comparator sort |
| `04_ast_tree_churn` | Build 400 random expression trees (depth 11), evaluate mod `1e9+7`, construct a new constant-folded tree, re-evaluate, verify equality, drop both. | Recursive heap allocation, RC vs `unique_ptr`/`Box` |
| `05_cycle_graph_churn` | Build 400 cyclic graphs of 500 nodes each (`next` ring + `peer` chord + `extra` list back-edges), traverse, and drop. | Cycle collector throughput and peak RSS |
| `06_closure_pipeline` | 30 rounds over 100,000 ints: capturing `map -> filter -> map -> reduce` pipeline with varying parameters. | Closures, higher-order loops, eager vs lazy pipelines |
| `07_kv_parse_agg` | Generate 60,000 padded `k,v;k,v;k,v` lines, split on `;` and `,`, trim, parse signed `int`, aggregate sums & counts over 300 keys, sort keys and checksum. | String splitting/trimming, `parseInt`, arena resets, map churn |
| `08_matmul_f64` | Dense `384 × 384` `f64` matrix multiply in `i, k, j` order with exact left-to-right accumulation. | Cache locality, auto-vectorization, strict IEEE-754 FP |
| `09_ring_channels` | 16-thread ring (main + 15 relay workers) passing 1 token for 200,000 total hops (`12,500` rounds). | Thread spawn/join, condvar/channel latency |
| `10_sort_objects` | Generate 100,000 `(id, score, tag)` objects with many score ties and sort by `(score desc, id asc)`. | Unstable sort throughput, comparator call overhead, value vs ref layout |

Every task accepts zero required CLI arguments and optionally accepts its main
size parameter as `argv[1]`.

## Fairness Caveats (Honest Differences)

- **FP contraction**: C++ builds pass `-ffp-contract=off` explicitly. `cunec`
  controls its own LLVM pass flags; if `cunec` enables FMA contraction on some
  targets, `08_matmul_f64` could differ in the last digits, which strict parity
  checking will flag immediately.
- **CPU target**: `cpp_clang_native` uses `-march=native` as an upper-bound
  reference, while `cpp_o2`, `cpp_o3`, and `rust_o3` target generic baseline ISA.
- **Sieve element width**: C++ uses `std::vector<uint8_t>` rather than the
  bit-packed `std::vector<bool>` specialization so all three languages store
  1 byte per sieve entry (`uint8_t`, Rust `Vec<bool>`, cune `[bool]`).
- **AST ownership (`04_ast_tree_churn`)**: C++ uses `std::unique_ptr<Expr>` and
  Rust uses `Box<Expr>` (non-atomic single-owner heap nodes), whereas cune uses
  RC-managed `class Expr` (automatic `needs_gc = false`, still pays RC header +
  retain/release traffic).
- **Cycle teardown (`05_cycle_graph_churn`)**: Neither C++ (`std::shared_ptr`)
  nor Rust (`Rc<RefCell<Node>>`) has a built-in cycle collector, so both perform
  an explicit cycle-breaking pass (`next`/`peer`/`extra` cleared) before drop to
  avoid leaking memory. cune does **not** break cycles manually; it drops the
  graph and relies on its incremental cycle collector.
- **Closure pipeline (`06_closure_pipeline`)**: Rust's `.iter().map().filter().map().fold()`
  and C++20's `std::views` pipeline are lazy and fuse without intermediate
  allocations. cune's `.map()` and `.filter()` are eager and allocate
  intermediate arrays. That difference is part of the idiomatic comparison.
- **Channels (`09_ring_channels`)**: Rust uses `std::sync::mpsc::channel` and
  cune uses `Channel<int>`. Standard C++20 has no built-in channel type, so C++
  uses a minimal `std::mutex` + `std::condition_variable` + `std::deque<int64_t>`
  unbounded queue.
- **Object layout (`10_sort_objects`)**: C++ `std::vector<Item>` and Rust
  `Vec<Item>` store structs inline by value; cune `[Item]` stores RC pointers to
  heap-allocated `class Item` instances. Both Rust (`sort_unstable_by`) and cune
  (`sort`) use unstable sorting; C++ uses `std::sort` (introsort).
- **String generation (`07_kv_parse_agg`)**: Synthetic CSV/KV lines are built in
  memory before parsing, so both generation and parsing time contribute to the
  measurement.
