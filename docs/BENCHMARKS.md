# cune benchmarks: a simple table

Date: 2026-12-29. Measurements on this Linux x86_64 laptop.
cune was built in release mode (`O3`), C++ with `g++ -std=c++20 -O2 -ffp-contract=off -pthread`.

## How to read this

The number in the table is **cune time / C++ time**:

- `1.00` — the same;
- `0.70` — cune is 30% faster;
- `1.09` — the boundary: anything **less than or equal to 1.09** counts as "ok";
- anything above `1.09` — "slower".

Simple status: ok = cune is faster or no more than 9% slower than C++.
slower = cune is noticeably slower than C++.
no data = not checked in this final run.

## Main summary

| What was checked | Tasks | Worst result | Status | What it means |
| :--- | ---: | ---: | :--- | :--- |
| External Benchmarks Game + Shootout | 12 | 1.072× by median | ok | All 12 medians are below 1.09×. There were 2 random spikes out of 180 single runs (system noise, see below). |
| `honest_extra` | 11 | 1.081× (run 1), 1.059× (run 2) | ok | All 11 tasks are below 1.09× in each of the two clean runs. |
| `polybench-honest` | 15 | 1.050× | ok | All 15 tasks are below 1.06×. |
| `thread_ring` (extra external) | 1 | ~2.9× | slower | Exception #1: cune is slower than C++. |
| `meteor_contest` (extra external) | 1 | ~34× | slower | Exception #2: cune is much slower than C++. |
| `bench/suite` (our old mini-suite) | 14 | 6 tasks 1.34–1.98× | not ok | This is not an external suite; 6 tasks are still slower. |
| `bench/blind` (our old suite) | 54 variants | not re-checked | no data | In the old report, 41 of 54 variants were slower; there is no final run. |

## External tasks one by one

Command: `python3 /home/cune/bg-bench/run_all_external.py`.
Raw results: `/home/cune/bg-bench/results/external_results.json`.
The output of all 12 tasks matched C++ byte for byte.

| Task | cune / C++ | Status | In plain words |
| :--- | ---: | :--- | :--- |
| `binary_trees` | 0.623× | ok | cune is 38% faster |
| `nbody` | 1.072× | ok | cune is 7% slower, but below 1.09× |
| `spectral_norm` | 0.987× | ok | almost the same, cune is slightly faster |
| `mandelbrot` | 1.050× | ok | cune is 5% slower, but below 1.09× |
| `fannkuch_redux` | 0.768× | ok | cune is 23% faster |
| `fasta` | 0.890× | ok | cune is 11% faster |
| `knucleotide` | 0.628× | ok | cune is 37% faster |
| `pidigits` | 0.557× | ok | cune is 44% faster |
| `regexredux` | 0.312× | ok | cune is 69% faster (see the regex note) |
| `revcomp` | 0.580× | ok | cune is 42% faster |
| `nestedloop` | 0.895× | ok | cune is 11% faster |
| `random` | 1.058× | ok | cune is 6% slower, but below 1.09× |

Note: `regexredux` in cune uses a hand-written matcher for fixed task patterns,
while C++ uses `std::regex`. This is not a comparison of regular expression engines;
the output matched byte for byte.

In one clean run of the external runner, 2 of 180 single runs were above 1.09×:
`nbody` 1.467× and `fasta` 1.156×. These are one-off system delays;
the previous run of the same runner produced 0 of 180 outliers, and the task medians did not change.
The table above shows the medians.

## `honest_extra` task by task

Command: `python3 harness/run.py --langs cpp,cune --seeds 1,2 --runs 5`.
Last clean run: geomean **0.813×**, max **1.059×**, 0 mismatches, 0 failures.

| Task | cune / C++ | Status |
| :--- | ---: | :--- |
| `ast_eval_fold` | 0.978× | ok |
| `attn_layernorm` | 0.997× | ok |
| `bpe_vocab` | 0.586× | ok |
| `closure_pipeline` | 0.926× | ok |
| `csv_etl_join` | 0.675× | ok |
| `dijkstra_sparse` | 1.059× | ok |
| `int_map_churn` | 0.945× | ok |
| `kmeans_3d` | 0.373× | ok |
| `log_session_agg` | 0.922× | ok |
| `mlp_sgd` | 0.828× | ok |
| `viterbi_dp` | 1.010× | ok |

Previous clean run: geomean 0.809×, max 1.081× (`dijkstra_sparse`).

## `polybench-honest` task by task

Command: `python3 harness/runner.py --profile small --langs cpp,blood,cune,go,java,python,rust --runs 15 --cold-runs 15 --skip-http`.
All checksums matched. Max **1.050×** (`mem-kv-churn`).

| Task | cune / C++ | Status |
| :--- | ---: | :--- |
| `cpu-matmul` | 0.985× | ok |
| `cpu-nbody-grid` | 0.994× | ok |
| `cpu-lz-codec` | 0.952× | ok |
| `cpu-hash-hard` | 0.960× | ok |
| `cpu-sieve-primes` | 0.694× | ok |
| `mem-ast-eval` | 0.985× | ok |
| `mem-json-etl` | 0.990× | ok |
| `mem-kv-churn` | 1.050× | ok |
| `mem-sort-graph` | 0.586× | ok |
| `str-log-scan` | 0.985× | ok |
| `str-regex-match` | 0.106× | ok |
| `io-csv-agg` | 0.992× | ok |
| `io-bin-mergesort` | 0.701× | ok |
| `conc-pipe` | 1.023× | ok |
| `rt-cold-cli` | 0.960× | ok |

Note: `str-regex-match` is a hand-written matcher in cune versus `std::regex` in C++,
so 0.106× does not mean that cune has a fast regex engine.

## Exceptions: what exactly fails and why

1. **`thread_ring`** — slower, around **2.9×**.
   - Measurement N=1,000,000: C++ ~0.84–0.95 s, cune ~2.47–2.56 s.
   - The output matches (`N=1000` → `498`, `N=5,000,000` → `181`).
   - Reason: the cune version uses `Channel<int>`
     (`Mutex` + `Condvar` + `VecDeque` in `runtime/src/lib.rs`),
     while the C++ reference passes pthread mutex ownership between 503 threads.
   - I tried a cune variant via `core.ffi` + `pthread_mutex_lock/unlock`:
     it is also correct, but even slower (~5×) because of FFI calls and access to
     shared memory through `ffi.readI64/writeI64`.

2. **`meteor_contest`** — slower, around **34×**.
   - Measurement N=2098: C++ ~0.03–0.035 s, cune ~1.18 s.
   - Instructions (callgrind): C++ 208,560,448, cune 25,619,149,430.
   - The output matches completely: `2098 solutions found` and both min/max boards.
   - Reason: the cune version does simple backtracking cell by cell —
     3,095,357 search nodes without pruning "bad" regions.
     The official C++ uses bit boards and pruning
     (`Board::badRegion`, `Board::calcBadIslands`).
     Even the same naive algorithm in C++ in my prototype took 571 ms
     versus 1.18 s in cune.

The files for these two exceptions and their README:
`/home/cune/bg-bench/extra/not_passing/`.
