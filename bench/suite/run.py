#!/usr/bin/env python3
"""Multi-seed, honest benchmark suite: cune vs C++.

Usage:
    python3 bench/suite/run.py [--tasks dot,matmul,...] [--seeds 1,2,3] [--runs 3]

The suite deliberately mixes many workloads (numeric, strings, IO, maps,
classes, recursion) and seeds so optimisations are not tuned to one fixed
dataset. Every task is compiled once per language and run once per seed; the
checksums must match between cune and C++ for every seed.
"""
import argparse
import os
import random
import re
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import tasks as T  # noqa: E402

ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
DEFAULT_CUNE = os.path.join(ROOT, "compiler", "target", "release", "cunec")
DEFAULT_CXX = "g++"
DEFAULT_CXXFLAGS = ["-std=c++20", "-O2", "-ffp-contract=off", "-Wall", "-Wextra"]

CHK_RE = re.compile(r"CHK (-?\d+)")
RSS_RE = re.compile(r"RSS_KB=(\d+)")
TIME_RE = re.compile(r"time_ms=([0-9.]+)")


def gen_data(kind, seed, path):
    with open(path, "w") as f:
        if kind == "csv":
            for i in range(250000):
                reg = (i * 7 + seed) % 16
                qty = (i * 37 + seed * 13) % 100 + 1
                price = ((i * 13 + seed * 7) % 10000) / 100.0
                f.write(f"{i},region{reg},{qty},{price:.2f}\n")
        elif kind == "log":
            for i in range(300000):
                ep = (i * 5 + seed) % 12
                st = 500 if (i + seed) % 19 == 0 else (404 if (i + seed) % 7 == 0 else 200)
                lat = 5 + (i * 13 + seed) % 120
                f.write(f"2026-12-26T10:00:00Z GET /api/r{ep} {st} {lat}\n")
        elif kind == "jsonl":
            for i in range(150000):
                ty = "click" if (i + seed) % 3 == 0 else "view"
                ms = (i * 17 + seed) % 200
                f.write(f'{{"id":{i},"type":"{ty}","ms":{ms}}}\n')
        else:
            raise ValueError(kind)


def run_bin(cmd):
    """One run: returns (wall_ms, rss_kib, chk, out)."""
    t0 = time.perf_counter()
    r = subprocess.run(
        ["/usr/bin/time", "-f", "RSS_KB=%M"] + cmd,
        capture_output=True, text=True, timeout=180,
    )
    wall_ms = (time.perf_counter() - t0) * 1000.0
    if r.returncode != 0:
        raise RuntimeError(f"command failed ({r.returncode}): {' '.join(cmd)}\nstdout:\n{r.stdout}\nstderr:\n{r.stderr}")
    m = CHK_RE.search(r.stdout)
    if not m:
        raise RuntimeError(f"no CHK in output: {' '.join(cmd)}\n{r.stdout}\n{r.stderr}")
    chk = int(m.group(1))
    tm = TIME_RE.search(r.stdout)
    inner_ms = float(tm.group(1)) if tm else wall_ms
    rss = 0
    for line in r.stderr.splitlines():
        rm = RSS_RE.search(line)
        if rm:
            rss = int(rm.group(1))
    return wall_ms, inner_ms, rss, chk, r.stdout.strip()


def build_cune(cunec, src, out):
    r = subprocess.run([cunec, "build", src, "-o", out], capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(f"cune build failed for {src}:\n{r.stdout}\n{r.stderr}")


def build_cpp(cxx, flags, src, out):
    cmd = [cxx] + flags + [src, "-o", out]
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(f"cpp build failed for {src}:\n{r.stdout}\n{r.stderr}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tasks", default="all")
    ap.add_argument("--seeds", default="1,2,3")
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--cune", default=DEFAULT_CUNE)
    ap.add_argument("--cxx", default=DEFAULT_CXX)
    ap.add_argument("--cxxflags", default=" ".join(DEFAULT_CXXFLAGS))
    ap.add_argument("--workdir", default="")
    ap.add_argument("--keep", action="store_true")
    args = ap.parse_args()

    task_names = list(T.TASKS.keys()) if args.tasks == "all" else [t.strip() for t in args.tasks.split(",")]
    seeds = [int(s) for s in args.seeds.split(",")]
    for t in task_names:
        if t not in T.TASKS:
            raise SystemExit(f"unknown task: {t}")

    cxxflags = args.cxxflags.split()
    work = args.workdir or tempfile.mkdtemp(prefix="cune_suite_")
    os.makedirs(work, exist_ok=True)

    print(f"workdir: {work}")
    print(f"cunec: {args.cune}")
    print(f"cxx: {args.cxx} {' '.join(cxxflags)}")
    print()
    header = f"{'task':11s} {'seed':>4s} {'cune_ms':>9s} {'cpp_ms':>9s} {'ratio':>7s} {'cune_rss':>9s} {'cpp_rss':>9s} {'rss_ratio':>9s} checksum"
    print(header)
    print("-" * len(header))

    rows = []
    any_fail = False
    for task in task_names:
        spec = T.TASKS[task]
        tdir = os.path.join(work, task)
        os.makedirs(tdir, exist_ok=True)
        cn_src = os.path.join(tdir, "main.cn")
        cpp_src = os.path.join(tdir, "main.cpp")
        with open(cn_src, "w") as f:
            f.write(T.cune_source(task))
        with open(cpp_src, "w") as f:
            f.write(T.cpp_source(task))
        cn_bin = os.path.join(tdir, "prog_cune")
        cpp_bin = os.path.join(tdir, "prog_cpp")
        try:
            build_cune(args.cune, cn_src, cn_bin)
            build_cpp(args.cxx, cxxflags, cpp_src, cpp_bin)
        except Exception as e:
            print(f"{task:11s} BUILD FAILED: {e}")
            any_fail = True
            continue
        for seed in seeds:
            data_path = os.path.join(tdir, f"data_{seed}.dat")
            if spec.get("data"):
                gen_data(spec["data"], seed, data_path)
            argv = [str(seed), data_path]
            cn_runs, cpp_runs = [], []
            try:
                for _ in range(args.runs):
                    cn_runs.append(run_bin([cn_bin] + argv))
                for _ in range(args.runs):
                    cpp_runs.append(run_bin([cpp_bin] + argv))
            except Exception as e:
                print(f"{task:11s} {seed:4d} RUN FAILED: {e}")
                any_fail = True
                continue
            cn_chk = {r[3] for r in cn_runs}
            cpp_chk = {r[3] for r in cpp_runs}
            if len(cn_chk) != 1 or len(cpp_chk) != 1 or cn_chk != cpp_chk:
                print(f"{task:11s} {seed:4d} CHECKSUM MISMATCH cune={cn_chk} cpp={cpp_chk}")
                any_fail = True
            cn_ms = statistics.median(r[1] for r in cn_runs)
            cpp_ms = statistics.median(r[1] for r in cpp_runs)
            cn_rss = statistics.median(r[2] for r in cn_runs)
            cpp_rss = statistics.median(r[2] for r in cpp_runs)
            ratio = cn_ms / cpp_ms if cpp_ms else float("inf")
            rss_ratio = cn_rss / cpp_rss if cpp_rss else float("inf")
            chk = sorted(cn_chk)[0] if cn_chk else "?"
            print(f"{task:11s} {seed:4d} {cn_ms:9.2f} {cpp_ms:9.2f} {ratio:7.2f} {cn_rss:8.0f}K {cpp_rss:8.0f}K {rss_ratio:9.2f} {chk}"
                  + ("" if cn_chk == cpp_chk else "  MISMATCH"), flush=True)
            rows.append(dict(task=task, seed=seed, cn_ms=cn_ms, cpp_ms=cpp_ms,
                             ratio=ratio, cn_rss=cn_rss, cpp_rss=cpp_rss, rss_ratio=rss_ratio,
                             ok=(cn_chk == cpp_chk)))

    print()
    if rows:
        faster = sum(1 for r in rows if r["ratio"] < 1.0)
        slower = sum(1 for r in rows if r["ratio"] >= 1.0)
        mem_ok = sum(1 for r in rows if r["rss_ratio"] <= 1.0)
        print(f"speed: cune faster on {faster}/{len(rows)}, slower/equal on {slower}/{len(rows)}")
        print(f"memory: cune <= cpp on {mem_ok}/{len(rows)}")
        by_task = {}
        for r in rows:
            by_task.setdefault(r["task"], []).append(r)
        print("\nper-task medians (seeds):")
        for t, rs in by_task.items():
            print(f"  {t:11s} speed_ratio={statistics.median(r['ratio'] for r in rs):5.2f}  rss_ratio={statistics.median(r['rss_ratio'] for r in rs):5.2f}")
    print("\nRESULT:", "FAIL" if any_fail else "OK")
    if not args.keep and not args.workdir:
        pass  # temp dir left for inspection; caller can pass --workdir
    return 1 if any_fail else 0


if __name__ == "__main__":
    sys.exit(main())
