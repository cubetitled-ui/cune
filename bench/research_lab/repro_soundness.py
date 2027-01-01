#!/usr/bin/env python3
"""Sequential soundness reproducer harness for cune.

Compiles and runs 16 minimal `.cn` reproducers using an explicit `cunec` binary.
Supports optional ASan / TSan instrumentation by driving `cunec emit-ll` plus
`opt-21`, `llc-21`, and `clang-21` linked against `libcune_rt.a` (matching
`compiler/src/lib.rs:build_native_from_ir_sanitized`).

Statuses:
  OK               Compiled, ran with exit code 0, expected output matched, no sanitizer error.
  BUG_REPRODUCED   Compiled and ran (exit code 0) with wrong/corrupted output, or unsafe compile accepted.
  CRASHED/OOB      Runtime crash/signal, non-zero exit, timeout, or ASan/TSan error.
  COMPILE_REJECTED Compiler rejected the source (expected for 12_spawn_type_confusion).
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Any

DEFAULT_CUNE_BIN = "/home/cune/lang-research/compiler/target/release/cunec"


@dataclass(frozen=True)
class ReproCase:
    name: str
    source: str
    expected_stdout: str | None
    expect_compile_reject: bool = False
    expect_trap: bool = False
    temp_file_content: str | None = None
    note: str = ""


REPRO_CASES: list[ReproCase] = [
    ReproCase(
        name="01_pool_alias",
        source="""class Box(pub var s: str);

fun main() {
    let outer = new Box("init");
    for i in 0..2000 {
        var alias = outer;
        alias.s = "item-{i}";
    }
    var churn = "";
    for i in 0..2000 {
        churn = "junk-{i}-padding-padding";
    }
    print(outer.s);
}
""",
        expected_stdout="item-1999",
        note="alias mutation inside loop must update outer.s to item-19",
    ),
    ReproCase(
        name="02_fs_lines_return",
        source="""import core.fs;
import core.sys;

fun firstLine(path: str) -> str {
    for line in fs.lines(path) or [] {
        return line;
    }
    return "";
}

fun main() {
    let args = sys.args();
    let r = firstLine(args[1]);
    var churn = "";
    for i in 0..20 {
        churn = churn + "xxxx";
    }
    print(r);
}
""",
        expected_stdout="alpha",
        temp_file_content="alpha\nbeta\ngamma\n",
        note="returning line from fs.lines loop must remain valid after loop/churn",
    ),
    ReproCase(
        name="03_scratch_trim_escape",
        source="""fun main() {
    var out: [str] = [];
    for i in 0..40 {
        let pad = if i % 2 == 0 { "  " } else { "      " };
        let line = "{pad}val_{i}_len_{i * 17}{pad},rest";
        let parts = line.split(",");
        out.append(parts[0].trim());
    }
    var big = "xxxx";
    for j in 0..10 {
        big = big + big;
    }
    let _clob = "{big},tail".split(",");
    var bad = 0;
    for i in 0..40 {
        let exp = "val_{i}_len_{i * 17}";
        if out[i] != exp {
            bad += 1;
        }
    }
    print("bad={bad} last={out[39]}");
}
""",
        expected_stdout="bad=0 last=val_39_len_663",
        note="trimmed split slices escaping loop must stay intact",
    ),
    ReproCase(
        name="04_grow_trim_uaf",
        source="""fun main() {
    var s = "   ";
    for i in 0..500 {
        s += "abcdefghij";
    }
    let t = s.trim();
    let tLen = t.len();
    for i in 0..10000 {
        s += "0123456789";
    }
    if t.len() == tLen && t.byteAt(0) == 97 && t.byteAt(tLen - 1) == 106 {
        print("ok len={t.len()}");
    } else {
        print("corrupt len={t.len()} expected={tLen}");
    }
}
""",
        expected_stdout="ok len=5000",
        note="trim slice must not dangle when original string grows past 4096B",
    ),
    ReproCase(
        name="05_id_lines_clobber",
        source="""fun id(x: str) -> str {
    return x;
}

fun main() {
    let orig = "a{1}\\nb{2}";
    let s = id(orig);
    var count = 0;
    for line in s.lines() {
        count += line.len();
    }
    if orig == "a1\\nb2" {
        print("ok count={count}");
    } else {
        print("clobbered count={count} orig={orig}");
    }
}
""",
        expected_stdout="ok count=4",
        note="iterating id(orig).lines() must not clobber orig",
    ),
    ReproCase(
        name="06_borrow_alias_uaf",
        source="""class Node(pub var v: int);

fun main() {
    var a: [Node] = [new Node(42)];
    let b = a;
    let n = a[0];
    b.clear();
    var clutter: [Node] = [];
    for i in 0..200 {
        clutter.append(new Node(999));
    }
    print("v={n.v}");
}
""",
        expected_stdout="v=42",
        note="borrowed element n must remain alive after aliased b.clear()",
    ),
    ReproCase(
        name="07_while_step_first_oob",
        source="""fun main() {
    var a: [int] = [1, 2, 3, 4];
    var i = 0;
    for i < a.len() {
        i += 1;
        a[i] = 99;
    }
    print("done len={a.len()}");
}
""",
        expected_stdout=None,
        expect_trap=True,
        note="incrementing index before a[i] must trap on bounds check (no silent OOB)",
    ),
    ReproCase(
        name="08_while_i64_overflow_oob",
        source="""fun main() {
    var a: [int] = [0, 1, 2, 3];
    let lim = a.len();
    let step = 9223372036854775807;
    var i = 1;
    var iters = 0;
    for i < lim {
        a[i] = 42;
        i += step;
        iters += 1;
        if iters > 4 {
            break;
        }
    }
    print("iters={iters} a1={a[1]}");
}
""",
        expected_stdout=None,
        expect_trap=True,
        note="i64 overflow in step must trap (not wrap negative and write OOB)",
    ),
    ReproCase(
        name="09_pos_off_interp_oob",
        source="""fun main() {
    var a: [int] = [10, 20, 30, 40];
    let lim = 2;
    var i = 0;
    for i < lim {
        let _x = a[i + 1];
        print("{a[i + 1000]}");
        i += 1;
    }
    print("done");
}
""",
        expected_stdout=None,
        expect_trap=True,
        note="a[i + 1000] inside interpolation must trap on bounds check",
    ),
    ReproCase(
        name="10_or_mutate_lim_oob",
        source="""fun maybe() -> int? {
    return null;
}

fun main() {
    var a: [int] = [1, 2, 3, 4];
    var lim = 2;
    var i = 0;
    for i < lim {
        let _ = maybe() or { lim = 10000; 0 };
        a[i] = 7;
        i += 1;
        if i > 10 {
            break;
        }
    }
    print("done i={i}");
}
""",
        expected_stdout=None,
        expect_trap=True,
        note="mutating lim in or-block must not let BCE skip bounds check on a[i]",
    ),
    ReproCase(
        name="11_for_alias_clear_oob",
        source="""fun main() {
    var a: [int] = [10, 20, 30, 40];
    let b = a;
    for i in 0..a.len() {
        b.clear();
        print("{a[i]}");
    }
    print("done");
}
""",
        expected_stdout=None,
        expect_trap=True,
        note="b.clear() inside for-range loop must trap on a[i] bounds check",
    ),
    ReproCase(
        name="12_spawn_type_confusion",
        source="""fun workerStr(ch: Channel<str>) {
    let s = ch.recv() or "";
    print("got={s.len()}");
}

fun main() {
    let intCh: Channel<int> = Channel.new();
    intCh.send(42);
    let t = spawn(workerStr, intCh);
    join(t);
}
""",
        expected_stdout=None,
        expect_compile_reject=True,
        note="spawn(workerStr, intCh) must be rejected by type checker",
    ),
    ReproCase(
        name="13_cross_thread_msg_str",
        source="""class Msg(pub let text: str);

fun main() {
    let xs: [int] = [1, 2, 3, 4, 5, 6, 7, 8];
    let ch: Channel<Msg> = Channel.new();
    let _res = xs.parMap(x => {
        let m = new Msg("worker-{x}");
        ch.send(m);
        return x;
    });
    var ok = 0;
    for _ in 0..xs.len() {
        let m = ch.recv() or new Msg("");
        if m.text.len() == 8 && m.text.byteAt(0) == 119 {
            ok += 1;
        }
    }
    print("ok={ok}");
}
""",
        expected_stdout="ok=8",
        note="Msg string sent from parMap worker over Channel<Msg> must survive return",
    ),
    ReproCase(
        name="14_channel_opt_msg",
        source="""class Msg(pub let v: int);

fun sendOpt(ch: Channel<Msg?>) {
    let m: Msg? = new Msg(7);
    ch.send(m);
}

fun main() {
    let ch: Channel<Msg?> = Channel.new();
    let t = spawn(sendOpt, ch);
    join(t);
    let got = ch.recv() or none;
    if let m = got {
        print("v={m.v}");
    } else {
        print("none");
    }
}
""",
        expected_stdout="v=7",
        note="optional class Msg? sent over Channel<Msg?> must remain valid on receiver",
    ),
    ReproCase(
        name="15_sort_fn_var_drop",
        source="""fun main() {
    var xs: [int] = [3, 1, 4, 1, 5, 9, 2, 6];
    let cmp = (a: int, b: int) => b - a;
    xs.sort(cmp);
    print("out={xs[0]},{xs[1]},{xs[2]},{xs[3]},{xs[4]},{xs[5]},{xs[6]},{xs[7]}");
}
""",
        expected_stdout="out=9,6,5,4,3,2,1,1",
        note="sorting with closure stored in variable must produce descending order",
    ),
    ReproCase(
        name="16_map_values_non8",
        source="""fun main() {
    var m: Map<str, bool> = Map.new();
    m.set("a", true);
    m.set("b", false);
    m.set("c", true);
    let vs = m.values();
    var t = 0;
    var f = 0;
    for v in vs {
        if v {
            t += 1;
        } else {
            f += 1;
        }
    }
    print("len={vs.len()} t={t} f={f}");
}
""",
        expected_stdout="len=3 t=2 f=1",
        note="Map<str, bool>.values() must return non-empty array with exact bool values",
    ),
]


def find_runtime_lib(cune_bin: Path, explicit: str | None) -> Path | None:
    if explicit:
        p = Path(explicit)
        return p if p.exists() else None
    bin_dir = cune_bin.resolve().parent
    candidates = [
        bin_dir / "libcune_rt.a",
        bin_dir / "../lib/cune/libcune_rt.a",
        bin_dir / "../lib/libcune_rt.a",
        Path("/home/cune/lang-research/runtime/target/release/libcune_rt.a"),
        Path("/home/cune/lang-research/runtime/target/debug/libcune_rt.a"),
    ]
    for c in candidates:
        rc = c.resolve()
        if rc.exists():
            return rc
    return None


def inject_ir_sanitizer_attr(ir: str, attr: str) -> str:
    """Mirror compiler/src/lib.rs:inject_ir_sanitizer_attr."""
    out: list[str] = []
    for line in ir.splitlines():
        if line.startswith("define ") and line.endswith(" {"):
            out.append(line[:-2] + " #0 {")
        else:
            out.append(line)
    out.append("")
    out.append(f"attributes #0 = {{ {attr} }}")
    out.append("")
    return "\n".join(out)


def inject_tsan_chan_happens_before(ir: str) -> str:
    """Mirror compiler/src/lib.rs:inject_tsan_chan_happens_before."""
    out: list[str] = []
    counter = 0
    for line in ir.splitlines():
        trimmed = line.strip()
        is_send = trimmed.startswith("call void @cune_chan_send_raw(ptr ") or trimmed.startswith(
            "call void @cune_chan_send_str(ptr "
        )
        is_recv = "= call i1 @cune_chan_recv_raw(ptr " in trimmed or (
            "= call i1 @cune_chan_recv_str(ptr " in trimmed
        )
        if is_send:
            parts = trimmed.split("(ptr ", 1)
            if len(parts) == 2:
                ch_arg = parts[1].split(",", 1)[0]
                tok = f"%__tsan_tok_{counter}"
                counter += 1
                out.append(f"  {tok} = call ptr @cune_chan_sync_token(ptr {ch_arg})")
                out.append(f"  call void @__tsan_release(ptr {tok})")
            out.append(line)
        elif is_recv:
            out.append(line)
            parts = trimmed.split("(ptr ", 1)
            if len(parts) == 2:
                ch_arg = parts[1].split(",", 1)[0]
                tok = f"%__tsan_tok_{counter}"
                counter += 1
                out.append(f"  {tok} = call ptr @cune_chan_sync_token(ptr {ch_arg})")
                out.append(f"  call void @__tsan_acquire(ptr {tok})")
        else:
            out.append(line)
    out.extend(
        [
            "",
            "declare ptr @cune_chan_sync_token(ptr)",
            "declare void @__tsan_release(ptr)",
            "declare void @__tsan_acquire(ptr)",
            "",
        ]
    )
    return "\n".join(out)


def has_sanitizer_report(text: str) -> bool:
    markers = (
        "ERROR: AddressSanitizer",
        "ERROR: LeakSanitizer",
        "WARNING: ThreadSanitizer",
        "SUMMARY: AddressSanitizer",
        "SUMMARY: ThreadSanitizer",
        "runtime error:",
    )
    return any(m in text for m in markers)


def compile_case(
    case: ReproCase,
    src_path: Path,
    out_bin: Path,
    cune_bin: Path,
    sanitizer: str | None,
    rt_lib: Path | None,
    timeout_s: int,
) -> tuple[bool, str]:
    if sanitizer is None:
        cmd = [str(cune_bin), "build", str(src_path), "-o", str(out_bin)]
        try:
            proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_s)
        except subprocess.TimeoutExpired:
            return False, f"compile timed out after {timeout_s}s"
        if proc.returncode != 0 or not out_bin.exists():
            return False, (proc.stderr or proc.stdout or "").strip()[-1000:]
        return True, ""

    # Sanitizer path: emit-ll -> annotate -> opt-21 -> llc-21 -> clang-21
    assert rt_lib is not None
    opt_bin = shutil.which("opt-21")
    llc_bin = shutil.which("llc-21")
    clang_bin = shutil.which("clang-21")
    for name, found in (("opt-21", opt_bin), ("llc-21", llc_bin), ("clang-21", clang_bin)):
        if not found:
            return False, f"missing required sanitizer tool: {name}"

    try:
        emit = subprocess.run(
            [str(cune_bin), "emit-ll", str(src_path)],
            capture_output=True,
            text=True,
            timeout=timeout_s,
        )
    except subprocess.TimeoutExpired:
        return False, f"emit-ll timed out after {timeout_s}s"
    if emit.returncode != 0:
        return False, (emit.stderr or emit.stdout or "").strip()[-1000:]

    if sanitizer == "asan":
        attr, opt_pass, clang_flag = "sanitize_address", "asan", "-fsanitize=address"
    elif sanitizer == "tsan":
        attr, opt_pass, clang_flag = "sanitize_thread", "tsan", "-fsanitize=thread"
    else:
        return False, f"unsupported sanitizer: {sanitizer}"

    ir = inject_ir_sanitizer_attr(emit.stdout, attr)
    if sanitizer == "tsan":
        ir = inject_tsan_chan_happens_before(ir)

    ll_path = out_bin.with_suffix(".ll")
    bc_path = out_bin.with_suffix(".bc")
    obj_path = out_bin.with_suffix(".o")
    ll_path.write_text(ir, encoding="utf-8")

    steps = [
        ("opt-21", [opt_bin, f"-passes={opt_pass}", str(ll_path), "-o", str(bc_path)]),
        (
            "llc-21",
            [llc_bin, "-O1", "-filetype=obj", "-relocation-model=pic", str(bc_path), "-o", str(obj_path)],
        ),
        (
            "clang-21",
            [
                clang_bin,
                "-O1",
                "-g",
                clang_flag,
                "-fuse-ld=lld",
                str(obj_path),
                str(rt_lib),
                "-lpthread",
                "-ldl",
                "-lm",
                "-lgcc_s",
                "-lc",
                "-o",
                str(out_bin),
            ],
        ),
    ]
    for step_name, cmd in steps:
        try:
            proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_s)
        except subprocess.TimeoutExpired:
            return False, f"{step_name} timed out after {timeout_s}s"
        if proc.returncode != 0:
            return False, f"{step_name} failed: {(proc.stderr or proc.stdout or '').strip()[-800:]}"

    return (out_bin.exists(), "" if out_bin.exists() else "missing output binary")


def run_one(
    case: ReproCase,
    work_dir: Path,
    cune_bin: Path,
    sanitizer: str | None,
    rt_lib: Path | None,
    timeout_s: int,
) -> dict[str, Any]:
    case_dir = work_dir / case.name
    case_dir.mkdir(parents=True, exist_ok=True)
    src_path = case_dir / "main.cn"
    out_bin = case_dir / case.name
    src_path.write_text(case.source, encoding="utf-8")

    t0 = time.perf_counter()
    compiled, compile_err = compile_case(case, src_path, out_bin, cune_bin, sanitizer, rt_lib, timeout_s)
    compile_s = time.perf_counter() - t0

    if not compiled:
        status = "COMPILE_REJECTED"
        detail = compile_err.splitlines()[0] if compile_err else "compile failed"
        return {
            "name": case.name,
            "status": status,
            "expected_compile_reject": case.expect_compile_reject,
            "compile_s": round(compile_s, 4),
            "detail": detail,
            "error": compile_err,
            "note": case.note,
        }

    run_args: list[str] = []
    temp_input: Path | None = None
    if case.temp_file_content is not None:
        temp_input = case_dir / "input.txt"
        temp_input.write_text(case.temp_file_content, encoding="utf-8")
        run_args.append(str(temp_input))

    env = dict(os.environ)
    if sanitizer == "asan":
        env.setdefault("ASAN_OPTIONS", "detect_leaks=0:abort_on_error=0:halt_on_error=1")
    elif sanitizer == "tsan":
        env.setdefault("TSAN_OPTIONS", "halt_on_error=1:second_deadlock_stack=1")

    t1 = time.perf_counter()
    try:
        proc = subprocess.run(
            [str(out_bin), *run_args],
            capture_output=True,
            text=True,
            timeout=timeout_s,
            env=env,
        )
    except subprocess.TimeoutExpired:
        return {
            "name": case.name,
            "status": "CRASHED/OOB",
            "compile_s": round(compile_s, 4),
            "detail": f"runtime timeout after {timeout_s}s",
            "note": case.note,
        }
    finally:
        if temp_input is not None:
            temp_input.unlink(missing_ok=True)
    run_s = time.perf_counter() - t1

    stdout = proc.stdout.strip()
    stderr = proc.stderr.strip()
    combined = f"{stdout}\n{stderr}"
    san_hit = has_sanitizer_report(combined)

    if san_hit:
        status = "CRASHED/OOB"
        detail = f"sanitizer report (rc={proc.returncode})"
    elif proc.returncode != 0:
        if case.expect_trap and proc.returncode > 0 and "panic" in combined.lower() or (
            case.expect_trap and proc.returncode > 0 and "bounds" in combined.lower()
        ):
            status = "OK"
            detail = f"trapped cleanly (rc={proc.returncode}): {(stderr or stdout).splitlines()[0][:120]}"
        elif case.expect_trap and proc.returncode > 0 and "overflow" in combined.lower():
            status = "OK"
            detail = f"overflow trapped cleanly (rc={proc.returncode}): {(stderr or stdout).splitlines()[0][:120]}"
        else:
            status = "CRASHED/OOB"
            first_err = (stderr or stdout).splitlines()[0][:160] if (stderr or stdout) else ""
            detail = f"rc={proc.returncode} {first_err}".strip()
    elif case.expect_compile_reject:
        status = "BUG_REPRODUCED"
        detail = f"expected compile reject, but compiled & ran rc=0 stdout={stdout!r}"
    elif case.expect_trap:
        status = "BUG_REPRODUCED"
        detail = f"expected bounds/overflow trap, but exited rc=0 stdout={stdout!r}"
    elif case.expected_stdout is not None and stdout != case.expected_stdout:
        status = "BUG_REPRODUCED"
        detail = f"stdout={stdout!r} expected={case.expected_stdout!r}"
    else:
        status = "OK"
        detail = f"stdout={stdout!r}"

    return {
        "name": case.name,
        "status": status,
        "returncode": proc.returncode,
        "sanitizer_hit": san_hit,
        "compile_s": round(compile_s, 4),
        "run_s": round(run_s, 4),
        "stdout": stdout,
        "stderr": stderr[-1000:],
        "detail": detail,
        "note": case.note,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Sequential soundness reproducer harness for cune.")
    parser.add_argument(
        "--cune-bin",
        default=DEFAULT_CUNE_BIN,
        help=f"Path to cunec binary (default: {DEFAULT_CUNE_BIN})",
    )
    san_group = parser.add_mutually_exclusive_group()
    san_group.add_argument(
        "--asan",
        action="store_true",
        help="Instrument LLVM IR with ASan (emit-ll -> opt-21 -> llc-21 -> clang-21).",
    )
    san_group.add_argument(
        "--tsan",
        action="store_true",
        help="Instrument LLVM IR with TSan (emit-ll -> opt-21 -> llc-21 -> clang-21).",
    )
    parser.add_argument(
        "--rt-lib",
        default=None,
        help="Explicit path to libcune_rt.a (used with --asan/--tsan).",
    )
    parser.add_argument(
        "--cases",
        nargs="*",
        default=None,
        help="Optional subset of case names or prefixes to run.",
    )
    parser.add_argument(
        "--timeout",
        type=int,
        default=15,
        help="Timeout in seconds per compile or run step (default: 15).",
    )
    parser.add_argument(
        "--json",
        default=None,
        help="Optional path to write full JSON results.",
    )
    args = parser.parse_args(argv)

    cune_bin = Path(args.cune_bin)
    if not cune_bin.exists() or not os.access(cune_bin, os.X_OK):
        print(f"error: cunec binary missing or not executable: {cune_bin}", file=sys.stderr)
        return 2

    sanitizer: str | None = "asan" if args.asan else ("tsan" if args.tsan else None)
    rt_lib: Path | None = None
    if sanitizer is not None:
        rt_lib = find_runtime_lib(cune_bin, args.rt_lib)
        if rt_lib is None:
            print("error: could not locate libcune_rt.a; pass --rt-lib", file=sys.stderr)
            return 2

    selected = REPRO_CASES
    if args.cases:
        prefixes = tuple(args.cases)
        selected = [c for c in REPRO_CASES if c.name in prefixes or c.name.startswith(prefixes)]
        if not selected:
            print(f"error: no cases matched {args.cases}", file=sys.stderr)
            return 2

    mode = sanitizer or "normal"
    print(f"cune_bin={cune_bin} mode={mode} cases={len(selected)}")
    if rt_lib is not None:
        print(f"rt_lib={rt_lib}")

    results: list[dict[str, Any]] = []
    counts: dict[str, int] = {"OK": 0, "BUG_REPRODUCED": 0, "CRASHED/OOB": 0, "COMPILE_REJECTED": 0}

    with tempfile.TemporaryDirectory(prefix="cune_repro_") as tmp:
        work_dir = Path(tmp)
        for case in selected:
            res = run_one(case, work_dir, cune_bin, sanitizer, rt_lib, args.timeout)
            results.append(res)
            status = res["status"]
            counts[status] = counts.get(status, 0) + 1
            print(f"{case.name:<28} {status:<17} {res['detail']}")

    print(
        f"summary: OK={counts['OK']} BUG_REPRODUCED={counts['BUG_REPRODUCED']} "
        f"CRASHED/OOB={counts['CRASHED/OOB']} COMPILE_REJECTED={counts['COMPILE_REJECTED']}"
    )

    if args.json:
        out_path = Path(args.json)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "cune_bin": str(cune_bin),
            "mode": mode,
            "rt_lib": str(rt_lib) if rt_lib else None,
            "counts": counts,
            "results": results,
        }
        out_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
