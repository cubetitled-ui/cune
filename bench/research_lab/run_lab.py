#!/usr/bin/env python3
"""Sequential multi-language benchmark lab runner with strict parity checks.

Compares idiomatic C++20 (g++ -O3, clang++ -O3 -march=native),
Rust (rustc -C opt-level=3), and cune (explicit cunec binary, never PATH default).
g++ -O2 remains selectable explicitly via --langs cpp_o2.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import math
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from typing import Any

LAB_DIR = Path(__file__).resolve().parent
TASKS_DIR = LAB_DIR / "tasks"
BUILD_DIR = LAB_DIR / "build"
RESULTS_DIR = LAB_DIR / "results"
DEFAULT_CUNE_BIN = "/home/cune/lang-research/compiler/target/release/cunec"

ALL_TASKS = [
    "01_sieve_vec",
    "02_graph_bfs",
    "03_word_freq",
    "04_ast_tree_churn",
    "05_cycle_graph_churn",
    "06_closure_pipeline",
    "07_kv_parse_agg",
    "08_matmul_f64",
    "09_ring_channels",
    "10_sort_objects",
    "11_dp_edit_dist",
    "12_fib_memo",
    "13_heapsort_i64",
    "14_substring_kmp",
]

ALL_LANGS = [
    "cpp_o3",
    "cpp_clang_native",
    "rust_o3",
    "cune",
]

SELECTABLE_LANGS = [
    "cpp_o2",
    *ALL_LANGS,
]

LANG_SOURCE_FILE = {
    "cpp_o2": "main.cpp",
    "cpp_o3": "main.cpp",
    "cpp_clang_native": "main.cpp",
    "rust_o3": "main.rs",
    "cune": "main.cn",
}

# Optional per-task CLI args / stdin (empty by default so binaries run standalone).
TASK_RUN_CONFIG: dict[str, dict[str, Any]] = {
    t: {"args": [], "stdin": ""} for t in ALL_TASKS
}


def percentile_linear(values: list[float], pct: float) -> float:
    """Linear-interpolated percentile (matches numpy default 'linear')."""
    if not values:
        return 0.0
    xs = sorted(values)
    if len(xs) == 1:
        return xs[0]
    k = (len(xs) - 1) * (pct / 100.0)
    lo = math.floor(k)
    hi = math.ceil(k)
    if lo == hi:
        return xs[lo]
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def detect_clang() -> str | None:
    return shutil.which("clang++-21") or shutil.which("clang++")


def compiler_command(
    lang: str, src: Path, out: Path, cune_bin: str
) -> tuple[list[str] | None, str | None]:
    if lang == "cpp_o2":
        exe = shutil.which("g++")
        if not exe:
            return None, "g++ not found"
        return [exe, "-std=c++20", "-O2", "-ffp-contract=off", "-pthread", str(src), "-o", str(out)], None
    if lang == "cpp_o3":
        exe = shutil.which("g++")
        if not exe:
            return None, "g++ not found"
        return [exe, "-std=c++20", "-O3", "-ffp-contract=off", "-pthread", str(src), "-o", str(out)], None
    if lang == "cpp_clang_native":
        exe = detect_clang()
        if not exe:
            return None, "clang++-21 / clang++ not found"
        return [
            exe,
            "-std=c++20",
            "-O3",
            "-march=native",
            "-ffp-contract=off",
            "-pthread",
            str(src),
            "-o",
            str(out),
        ], None
    if lang == "rust_o3":
        exe = shutil.which("rustc")
        if not exe:
            return None, "rustc not found"
        return [exe, "-C", "opt-level=3", str(src), "-o", str(out)], None
    if lang == "cune":
        cpath = Path(cune_bin)
        if not cpath.exists() or not os.access(cpath, os.X_OK):
            return None, f"cune binary missing or not executable: {cune_bin}"
        return [str(cpath), "build", str(src), "-o", str(out)], None
    return None, f"unknown language: {lang}"


def first_line_version(cmd: list[str]) -> str | None:
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=10)
    except (OSError, subprocess.TimeoutExpired):
        return None
    out = (proc.stdout or proc.stderr or "").strip()
    return out.splitlines()[0] if out else None


def collect_metadata(cune_bin: str) -> dict[str, Any]:
    cpu_model = platform.processor() or "unknown"
    cpuinfo = Path("/proc/cpuinfo")
    if cpuinfo.exists():
        for line in cpuinfo.read_text(errors="replace").splitlines():
            if line.lower().startswith("model name"):
                cpu_model = line.split(":", 1)[1].strip()
                break
    clang = detect_clang()
    return {
        "timestamp_utc": dt.datetime.now(dt.timezone.utc).isoformat(),
        "hostname": platform.node(),
        "kernel": platform.release(),
        "arch": platform.machine(),
        "cpu_model": cpu_model,
        "cpu_count": os.cpu_count(),
        "python": platform.python_version(),
        "time_bin": shutil.which("/usr/bin/time"),
        "cune_bin": cune_bin,
        "versions": {
            "g++": first_line_version(["g++", "--version"]) if shutil.which("g++") else None,
            "clang++": first_line_version([clang, "--version"]) if clang else None,
            "rustc": first_line_version(["rustc", "--version"]) if shutil.which("rustc") else None,
            "cune": first_line_version([cune_bin, "--version"])
            if Path(cune_bin).exists()
            else None,
        },
        "flags": {
            "cpp_o2": ["-std=c++20", "-O2", "-ffp-contract=off", "-pthread"],
            "cpp_o3": ["-std=c++20", "-O3", "-ffp-contract=off", "-pthread"],
            "cpp_clang_native": [
                "-std=c++20",
                "-O3",
                "-march=native",
                "-ffp-contract=off",
                "-pthread",
            ],
            "rust_o3": ["-C", "opt-level=3"],
            "cune": ["build"],
        },
        "rss_note": (
            "Measured via a dedicated /usr/bin/time -f %M probe run (KiB) so "
            "timed runs have no wrapper overhead and Python fork RSS does not pollute ru_maxrss."
        ),
        "percentile_method": "linear interpolation",
    }


def compile_one(
    task: str, lang: str, cune_bin: str, timeout_s: int
) -> tuple[dict[str, Any], Path | None]:
    src = TASKS_DIR / task / LANG_SOURCE_FILE[lang]
    if not src.exists():
        return {"status": "missing_source", "error": f"missing {src}"}, None

    out_dir = BUILD_DIR / lang
    out_dir.mkdir(parents=True, exist_ok=True)
    out_bin = out_dir / task
    if out_bin.exists():
        out_bin.unlink()

    cmd, err = compiler_command(lang, src, out_bin, cune_bin)
    if cmd is None:
        return {"status": "missing_compiler", "error": err}, None

    t0 = time.perf_counter()
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_s)
    except subprocess.TimeoutExpired:
        return {
            "status": "compile_timeout",
            "compile_cmd": cmd,
            "error": f"compile timed out after {timeout_s}s",
        }, None
    compile_s = time.perf_counter() - t0

    if proc.returncode != 0 or not out_bin.exists():
        snippet = (proc.stderr or proc.stdout or "").strip()
        return {
            "status": "compile_error",
            "compile_cmd": cmd,
            "compile_s": compile_s,
            "returncode": proc.returncode,
            "error": snippet[-4000:],
        }, None

    return {
        "status": "compiled",
        "compile_cmd": cmd,
        "compile_s": compile_s,
        "bin_bytes": out_bin.stat().st_size,
    }, out_bin


def measure_rss_probe(
    out_bin: Path, args: list[str], stdin_data: str, timeout_s: int
) -> tuple[int | None, str, str, int, str]:
    """Run binary once with /usr/bin/time -f %M to capture true peak RSS (KiB)."""
    time_bin = "/usr/bin/time"
    if Path(time_bin).exists():
        with tempfile.NamedTemporaryFile(prefix="lab_rss_", delete=False) as tf:
            rss_file = Path(tf.name)
        try:
            cmd = [time_bin, "-f", "%M", "-o", str(rss_file), "--", str(out_bin), *args]
            proc = subprocess.run(
                cmd,
                input=stdin_data,
                capture_output=True,
                text=True,
                timeout=timeout_s,
            )
            rss_kb: int | None = None
            raw = rss_file.read_text(errors="replace").strip().splitlines()
            if raw:
                try:
                    rss_kb = int(raw[-1].strip())
                except ValueError:
                    rss_kb = None
            return rss_kb, proc.stdout, proc.stderr, proc.returncode, "usr_bin_time"
        finally:
            rss_file.unlink(missing_ok=True)

    # Fallback when /usr/bin/time is unavailable (less accurate on Linux fork CoW).
    import resource

    before = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    proc = subprocess.run(
        [str(out_bin), *args],
        input=stdin_data,
        capture_output=True,
        text=True,
        timeout=timeout_s,
    )
    after = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    rss_kb = max(after, before) if after > 0 else None
    return rss_kb, proc.stdout, proc.stderr, proc.returncode, "rusage_children_fallback"


def run_benchmark(
    task: str,
    lang: str,
    out_bin: Path,
    base_info: dict[str, Any],
    warmup: int,
    runs: int,
    timeout_s: int,
    expected_stdout: str | None,
) -> dict[str, Any]:
    cfg = TASK_RUN_CONFIG[task]
    args: list[str] = list(cfg["args"])
    stdin_data: str = cfg["stdin"]
    res = dict(base_info)

    # Warmup runs (direct execution).
    for _ in range(warmup):
        try:
            proc = subprocess.run(
                [str(out_bin), *args],
                input=stdin_data,
                capture_output=True,
                text=True,
                timeout=timeout_s,
            )
        except subprocess.TimeoutExpired:
            res["status"] = "timeout"
            res["error"] = f"warmup timed out after {timeout_s}s"
            return res
        if proc.returncode != 0:
            res["status"] = "runtime_error"
            res["returncode"] = proc.returncode
            res["error"] = (proc.stderr or proc.stdout or "").strip()[-2000:]
            return res

    # Timed runs (direct execution, no /usr/bin/time wrapper overhead).
    samples: list[float] = []
    last_stdout = ""
    for run_idx in range(runs):
        t0 = time.perf_counter()
        try:
            proc = subprocess.run(
                [str(out_bin), *args],
                input=stdin_data,
                capture_output=True,
                text=True,
                timeout=timeout_s,
            )
        except subprocess.TimeoutExpired:
            res["status"] = "timeout"
            res["error"] = f"run {run_idx + 1} timed out after {timeout_s}s"
            return res
        elapsed = time.perf_counter() - t0
        if proc.returncode != 0:
            res["status"] = "runtime_error"
            res["returncode"] = proc.returncode
            res["error"] = (proc.stderr or proc.stdout or "").strip()[-2000:]
            return res
        if run_idx == 0:
            last_stdout = proc.stdout
        elif proc.stdout != last_stdout:
            res["status"] = "nondeterministic"
            res["stdout"] = proc.stdout
            res["error"] = (
                f"run {run_idx + 1} stdout differed from run 1: "
                f"{proc.stdout!r} vs {last_stdout!r}"
            )
            return res
        samples.append(elapsed)

    # Dedicated peak-RSS probe run (after timed runs, unpolluted by Python RSS).
    try:
        rss_kb, rss_stdout, rss_stderr, rss_rc, rss_method = measure_rss_probe(
            out_bin, args, stdin_data, timeout_s
        )
    except subprocess.TimeoutExpired:
        res["status"] = "timeout"
        res["error"] = f"RSS probe timed out after {timeout_s}s"
        return res
    if rss_rc != 0:
        res["status"] = "runtime_error"
        res["returncode"] = rss_rc
        res["error"] = (rss_stderr or rss_stdout or "").strip()[-2000:]
        return res
    if rss_stdout != last_stdout:
        res["status"] = "nondeterministic"
        res["error"] = f"RSS probe stdout differed: {rss_stdout!r} vs {last_stdout!r}"
        return res

    res["runs_s"] = samples
    res["median_s"] = statistics.median(samples)
    res["min_s"] = min(samples)
    res["max_s"] = max(samples)
    res["p95_s"] = percentile_linear(samples, 95.0)
    res["peak_rss_kb"] = rss_kb
    res["rss_method"] = rss_method
    res["stdout"] = last_stdout

    if expected_stdout is not None:
        if last_stdout != expected_stdout:
            res["status"] = "mismatch"
            res["expected_stdout"] = expected_stdout
            res["stdout_exact"] = False
            res["error"] = f"stdout mismatch: got {last_stdout!r}, expected {expected_stdout!r}"
            return res
        res["stdout_exact"] = True
    else:
        res["stdout_exact"] = None

    res["status"] = "ok"
    return res


def format_task_table(task: str, task_results: dict[str, dict[str, Any]], ref_lang: str) -> str:
    ref_med = task_results.get(ref_lang, {}).get("median_s")
    lines = [
        f"\n=== {task} (parity ref: {ref_lang}) ===",
        f"{'lang':<18} {'status':<14} {'med(ms)':>10} {'min':>9} {'p95':>9} {'max':>9} "
        f"{'vs ref':>8} {'rss(MiB)':>9} {'bin(KiB)':>9} {'cc(s)':>7}",
    ]
    for lang, r in task_results.items():
        st = r.get("status", "?")
        if st == "ok":
            med_ms = r["median_s"] * 1000.0
            min_ms = r["min_s"] * 1000.0
            p95_ms = r["p95_s"] * 1000.0
            max_ms = r["max_s"] * 1000.0
            ratio = (
                f"{r['median_s'] / ref_med:.2f}x"
                if ref_med and ref_med > 0
                else "n/a"
            )
            rss = f"{r['peak_rss_kb'] / 1024.0:.2f}" if r.get("peak_rss_kb") is not None else "n/a"
            bkb = f"{r['bin_bytes'] / 1024.0:.1f}"
            cc = f"{r['compile_s']:.2f}"
            lines.append(
                f"{lang:<18} {st:<14} {med_ms:>10.2f} {min_ms:>9.2f} {p95_ms:>9.2f} "
                f"{max_ms:>9.2f} {ratio:>8} {rss:>9} {bkb:>9} {cc:>7}"
            )
        else:
            err = (r.get("error") or "").splitlines()
            short_err = err[0][:90] if err else ""
            lines.append(f"{lang:<18} {st:<14} {short_err}")
    return "\n".join(lines)


def parse_csv_list(raw: list[str] | None, valid: list[str], label: str) -> list[str]:
    if not raw:
        return list(valid)
    out: list[str] = []
    for item in raw:
        for tok in item.split(","):
            name = tok.strip()
            if not name:
                continue
            matches = [v for v in valid if v == name or v.startswith(name)]
            if not matches:
                raise SystemExit(f"Unknown {label}: {name!r}. Valid: {', '.join(valid)}")
            if len(matches) > 1 and name not in valid:
                raise SystemExit(f"Ambiguous {label} prefix {name!r}: {matches}")
            chosen = name if name in valid else matches[0]
            if chosen not in out:
                out.append(chosen)
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description="Run the cune research_lab benchmark suite.")
    ap.add_argument(
        "--cune-bin",
        default=DEFAULT_CUNE_BIN,
        help=f"Path to cunec binary (default: {DEFAULT_CUNE_BIN})",
    )
    ap.add_argument("--tasks", nargs="+", help="Task names or prefixes (comma or space separated).")
    ap.add_argument(
        "--langs",
        nargs="+",
        help=f"Languages (comma or space separated). Default: {','.join(ALL_LANGS)}. Also selectable: cpp_o2.",
    )
    ap.add_argument("--runs", type=int, default=5, help="Timed runs per (task, lang) (default: 5).")
    ap.add_argument("--warmup", type=int, default=1, help="Warmup runs per (task, lang) (default: 1).")
    ap.add_argument("--timeout", type=int, default=120, help="Per-command timeout in seconds.")
    ap.add_argument(
        "--no-extra-ref",
        action="store_true",
        help="Do not compile/run cpp_o3 solely for parity when cpp_o3 is omitted from --langs.",
    )
    ap.add_argument("--out", help="Optional explicit JSON output path.")
    args = ap.parse_args()

    if args.runs < 1:
        raise SystemExit("--runs must be >= 1")
    if args.warmup < 0:
        raise SystemExit("--warmup must be >= 0")

    tasks = parse_csv_list(args.tasks, ALL_TASKS, "task")
    langs = (
        parse_csv_list(args.langs, SELECTABLE_LANGS, "language")
        if args.langs
        else list(ALL_LANGS)
    )

    meta = collect_metadata(args.cune_bin)
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    BUILD_DIR.mkdir(parents=True, exist_ok=True)

    print(f"CPU: {meta['cpu_model']} ({meta['cpu_count']} cores), kernel {meta['kernel']}")
    print(f"Tasks ({len(tasks)}): {', '.join(tasks)}")
    print(f"Langs ({len(langs)}): {', '.join(langs)}")
    print(f"Warmup={args.warmup}, Runs={args.runs}, Timeout={args.timeout}s")
    print(f"cune binary: {args.cune_bin}")

    all_results: dict[str, dict[str, Any]] = {}
    any_failure = False

    for task in tasks:
        task_results: dict[str, dict[str, Any]] = {}
        expected_stdout: str | None = None
        ref_lang = "cpp_o3"

        # Determine run order so parity reference (cpp_o3) always runs first when present.
        run_order = list(langs)
        extra_ref = False
        if "cpp_o3" in run_order:
            run_order.remove("cpp_o3")
            run_order.insert(0, "cpp_o3")
        elif not args.no_extra_ref:
            run_order.insert(0, "cpp_o3")
            extra_ref = True
        else:
            ref_lang = run_order[0]

        for lang in run_order:
            cinfo, out_bin = compile_one(task, lang, args.cune_bin, args.timeout)
            if out_bin is None:
                res = cinfo
            else:
                # Reference runs with expected_stdout=None and establishes parity baseline.
                expect = None if lang == ref_lang else expected_stdout
                res = run_benchmark(
                    task,
                    lang,
                    out_bin,
                    cinfo,
                    warmup=1 if (extra_ref and lang == "cpp_o3") else args.warmup,
                    runs=1 if (extra_ref and lang == "cpp_o3") else args.runs,
                    timeout_s=args.timeout,
                    expected_stdout=expect,
                )
                if lang == ref_lang and res.get("status") == "ok":
                    expected_stdout = res["stdout"]
                elif lang == ref_lang:
                    print(
                        f"WARNING: parity reference {ref_lang} failed for {task}: "
                        f"{res.get('status')} {res.get('error', '')}",
                        file=sys.stderr,
                    )

            if extra_ref and lang == "cpp_o3":
                if res.get("status") != "ok":
                    any_failure = True
                    task_results["cpp_o3_ref"] = res
                continue

            task_results[lang] = res
            if res.get("status") not in ("ok", "missing_compiler"):
                any_failure = True

        # Preserve display order from user's --langs (keeping any failed extra ref visible).
        ordered_task_results: dict[str, dict[str, Any]] = {}
        for lang in langs:
            if lang in task_results:
                ordered_task_results[lang] = task_results[lang]
        if "cpp_o3_ref" in task_results:
            ordered_task_results["cpp_o3_ref"] = task_results["cpp_o3_ref"]

        all_results[task] = ordered_task_results
        print(format_task_table(task, ordered_task_results, ref_lang))

    # Print aggregate geometric-mean ratio vs cpp_o3 over tasks where both succeeded.
    print("\n=== Geometric mean vs cpp_o3 (tasks with both ok) ===")
    for lang in langs:
        ratios: list[float] = []
        for task in tasks:
            tr = all_results[task]
            ref = tr.get("cpp_o3")
            cur = tr.get(lang)
            if (
                ref
                and cur
                and ref.get("status") == "ok"
                and cur.get("status") == "ok"
                and ref["median_s"] > 0
            ):
                ratios.append(cur["median_s"] / ref["median_s"])
        if ratios:
            geomean = math.exp(sum(math.log(r) for r in ratios) / len(ratios))
            print(f"  {lang:<18} {geomean:>6.2f}x  ({len(ratios)}/{len(tasks)} tasks)")
        else:
            print(f"  {lang:<18}    n/a  (0/{len(tasks)} tasks)")

    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out_path = Path(args.out) if args.out else RESULTS_DIR / f"lab_{stamp}.json"
    payload = {
        "metadata": meta,
        "config": {
            "tasks": tasks,
            "langs": langs,
            "runs": args.runs,
            "warmup": args.warmup,
            "timeout_s": args.timeout,
            "no_extra_ref": args.no_extra_ref,
        },
        "results": all_results,
        "any_failure": any_failure,
    }
    out_path.write_text(json.dumps(payload, indent=2) + "\n")
    print(f"\nWrote JSON results to: {out_path}")
    return 1 if any_failure else 0


if __name__ == "__main__":
    raise SystemExit(main())
