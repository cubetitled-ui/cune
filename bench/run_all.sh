#!/usr/bin/env bash
# Reproduce every memory-model test in this repo. Exit code 0 = all passed.
set -euo pipefail
cd "$(dirname "$0")"

echo "== 1. rc_icnt_v2: invariant + ASan/UBSan =="
gcc -std=c11 -O1 -g -DVERIFY_ICNT -static-libasan -fsanitize=address,undefined \
    -Wall -Wextra bench_rc_icnt_v2.c -o v2_verify
for wl in list_alias ui_tree guilds big_pause; do
    ./v2_verify rc_icnt_v2 "$wl"
done

echo "== 2. mixed edges: cyclic owns acyclic children + map edges =="
gcc -std=c11 -O1 -g -static-libasan -fsanitize=address,undefined \
    -Wall -Wextra mixed_edges_test.c -o mixed
./mixed

echo "== 3. multithreaded isolation: private cyclic pools + shared immutable blobs =="
gcc -std=c11 -O1 -g -DITERS=20000 -fsanitize=thread -pthread \
    -Wall -Wextra mt_isolation.c -o mt_tsan
./mt_tsan
gcc -std=c11 -O1 -g -DITERS=20000 -static-libasan -fsanitize=address,undefined -pthread \
    -Wall -Wextra mt_isolation.c -o mt_asan
./mt_asan
gcc -std=c11 -O2 -DITERS=20000 -pthread -Wall -Wextra mt_isolation.c -o mt_o2
./mt_o2

echo "== 4. slab allocator: per-task pages + cross-task free =="
gcc -std=c11 -O2 -pthread -Wall -Wextra slab_alloc.c -o slab
./slab
gcc -std=c11 -O1 -g -fsanitize=thread -pthread -Wall -Wextra slab_alloc.c -o slab_tsan
./slab_tsan
gcc -std=c11 -O1 -g -static-libasan -fsanitize=address,undefined -pthread -Wall -Wextra slab_alloc.c -o slab_asan
./slab_asan

echo "== 5. incremental sweep: pause budget + ASan/UBSan + O2 =="
gcc -std=c11 -O1 -g -static-libasan -fsanitize=address,undefined \
    -Wall -Wextra incremental_sweep.c -o inc_asan
./inc_asan test
gcc -std=c11 -O2 -Wall -Wextra incremental_sweep.c -o inc_sweep
./inc_sweep test
./inc_sweep stw
./inc_sweep inc

echo "== ALL TESTS PASSED =="
