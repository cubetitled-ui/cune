use std::fs;
use std::path::PathBuf;
use std::process::Command;

use cunec::compile_to_llvm_ir_testing as compile_to_c;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if std::env::var_os("CUNE_KEEP_TEST_TMP").is_none() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn run_c_program(name: &str, source: &str) -> (i32, String, String) {
    let ir = compile_to_c(source).unwrap_or_else(|e| panic!("compile failed for {name}:\n{e}"));
    let guard = TempDirGuard::new(name);
    let bin_path = guard.path().join("prog");
    cunec::build_native_from_ir(&ir, &bin_path, "O2")
        .unwrap_or_else(|e| panic!("LLVM build failed for {name}:\n{e}"));
    let out = Command::new(&bin_path).output().expect("failed to run binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run_c_program_asan(name: &str, source: &str) -> (i32, String, String) {
    run_c_program_asan_inner(name, source, true)
}

fn run_c_program_asan_inner(name: &str, source: &str, detect_leaks: bool) -> (i32, String, String) {
    let ir = compile_to_c(source).unwrap_or_else(|e| panic!("compile failed for {name}:\n{e}"));
    let guard = TempDirGuard::new(&format!("{name}_asan"));
    let bin_path = guard.path().join("prog");
    cunec::build_native_from_ir_sanitized(&ir, &bin_path, "asan")
        .unwrap_or_else(|e| panic!("LLVM ASan build failed for {name}:\n{e}"));
    let mut cmd = Command::new(&bin_path);
    cmd.env(
        "ASAN_OPTIONS",
        if detect_leaks {
            "detect_leaks=1:halt_on_error=1"
        } else {
            "detect_leaks=0:halt_on_error=1"
        },
    );
    let out = cmd.output().expect("failed to run ASan binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn compile_err(name: &str, source: &str) -> String {
    match compile_to_c(source) {
        Ok(_) => panic!("expected compile error for {name}, but compilation succeeded"),
        Err(e) => e,
    }
}

fn assert_clean_trap(code: i32, stdout: &str, stderr: &str) {
    assert_ne!(
        code, 0,
        "expected non-zero trap exit code, got 0.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("AddressSanitizer"),
        "expected clean runtime trap, got AddressSanitizer error.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn reg_pool_alias_no_dangling() {
    let src = r#"
class Box(pub var s: str);

fun churn() {
    var acc: [str] = [];
    for j in 0..500 {
        acc.append("churn-{j}-payload");
    }
    assert(acc.len() == 500);
}

fun main() {
    var outer = new Box("init");
    for i in 0..2000 {
        var alias = outer;
        alias.s = "item-{i}";
    }
    churn();
    print(outer.s);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("reg_pool_alias_no_dangling", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "item-1999", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn reg_fs_lines_return_no_dangling() {
    let guard = TempDirGuard::new("reg_fs_lines_return_data");
    let path = guard.path().join("sample.txt");
    fs::write(&path, "first-line\nsecond-line\nthird-line\n").unwrap();
    let path_s = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"
import core.fs;

fun pickLine(p: str, idx: int) -> str {{
    let ls = fs.lines(p) or [];
    if idx < ls.len() {{
        return ls[idx];
    }}
    return "";
}}

fun churn() {{
    var junk: [str] = [];
    for i in 0..600 {{
        junk.append("junk-string-{{i}}-abcdefghij");
    }}
    assert(junk.len() == 600);
}}

fun main() {{
    let a = pickLine("{path_s}", 0);
    let b = pickLine("{path_s}", 2);
    churn();
    print("{{a}}|{{b}}");
}}
"#
    );
    let (code, stdout, stderr) = run_c_program_asan("reg_fs_lines_return_no_dangling", &src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "first-line|third-line",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn reg_id_lines_no_clobber() {
    let src = r#"
fun id(s: str) -> str {
    return s;
}

fun main() {
    let orig = "alpha\nbeta\ngamma";
    let ls = id(orig).lines();
    assert(ls.len() == 3);
    assert(ls[0] == "alpha");
    assert(ls[1] == "beta");
    assert(ls[2] == "gamma");
    print(orig);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("reg_id_lines_no_clobber", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "alpha\nbeta\ngamma",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn reg_while_step_first_traps() {
    let src = r#"
fun main() {
    var a: [int] = [1, 2, 3, 4];
    var i = 0;
    for i < a.len() {
        i += 1;
        a[i] = 99;
    }
    print(a[0]);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan_inner("reg_while_step_first_traps", src, false);
    assert_clean_trap(code, &stdout, &stderr);
}

#[test]
fn reg_while_i64_overflow_traps() {
    let src = r#"
fun main() {
    var a: [int] = [10, 20, 30];
    var i = 1;
    for i < a.len() {
        print(a[i]);
        i += 9223372036854775807;
    }
}
"#;
    let (code, stdout, stderr) =
        run_c_program_asan_inner("reg_while_i64_overflow_traps", src, false);
    assert_clean_trap(code, &stdout, &stderr);
}

#[test]
fn reg_pos_off_interp_traps() {
    let src = r#"
fun main() {
    let a: [int] = [1, 2, 3, 4, 5];
    for i in 0..(a.len() - 1) {
        let x = a[i + 1];
        print("{x} {a[i + 1000]}");
    }
}
"#;
    let (code, stdout, stderr) = run_c_program_asan_inner("reg_pos_off_interp_traps", src, false);
    assert_clean_trap(code, &stdout, &stderr);
}

#[test]
fn reg_or_mutate_lim_traps() {
    let src = r#"
fun maybe(flag: bool) -> int? {
    if flag {
        return 1;
    }
    return null;
}

fun main() {
    let a: [int] = [10, 20, 30];
    var lim = a.len();
    var i = 0;
    for i < lim {
        let v = maybe(i == 0) or {
            lim = 10000;
            0
        };
        print(a[i] + v);
        i += 1;
    }
}
"#;
    let (code, stdout, stderr) = run_c_program_asan_inner("reg_or_mutate_lim_traps", src, false);
    assert_clean_trap(code, &stdout, &stderr);
}

#[test]
fn reg_for_alias_clear_traps() {
    let src = r#"
fun main() {
    var a: [int] = [10, 20, 30, 40];
    let b = a;
    for i in 0..a.len() {
        b.clear();
        print("{a[i]}");
    }
}
"#;
    let (code, stdout, stderr) = run_c_program_asan_inner("reg_for_alias_clear_traps", src, false);
    assert_clean_trap(code, &stdout, &stderr);
}

#[test]
fn reg_spawn_type_confusion_rejected() {
    let mismatched_chan = r#"
fun worker(ch: Channel<int>) {
    let v = ch.recv() or return;
    print(v);
}

fun main() {
    var ch: Channel<str> = Channel.new();
    let t = spawn(worker, ch);
    ch.send("oops");
    ch.close();
    join(t);
}
"#;
    let err1 = compile_err("reg_spawn_type_confusion_chan", mismatched_chan);
    assert!(
        err1.contains("Chan") || err1.contains("mismatch") || err1.contains("type"),
        "unexpected error for mismatched channel spawn: {err1}"
    );

    let non_chan = r#"
fun worker(x: int) {
    print(x);
}

fun main() {
    let t = spawn(worker, 42);
    join(t);
}
"#;
    let err2 = compile_err("reg_spawn_type_confusion_non_chan", non_chan);
    assert!(
        err2.contains("Channel"),
        "unexpected error for non-channel spawn: {err2}"
    );
}

#[test]
fn reg_cross_thread_msg_str_asan() {
    let src = r#"
class Msg(pub let text: str);

fun main() {
    let xs: [int] = [0, 1, 2, 3, 4, 5, 6, 7];
    let ch: Channel<Msg> = Channel.new();
    let _res = xs.parMap(x => {
        let m = new Msg("worker-{x}");
        ch.send(m);
        return x;
    });
    ch.close();
    var ok = 0;
    for true {
        let m = ch.recv() or break;
        if m.text.startsWith("worker-") {
            ok += 1;
        }
    }
    print("ok={ok}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("reg_cross_thread_msg_str_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "ok=8", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn reg_cross_thread_msg_return_field_asan() {
    let src = r#"
class Msg(pub let text: str);

fun sender(ch: Channel<Msg>) {
    for i in 0..4 {
        ch.send(new Msg("payload-{i}-from-worker"));
    }
    ch.close();
}

fun getText(ch: Channel<Msg>) -> str {
    let m = ch.recv() or return "";
    return m.text;
}

fun churn() {
    var tmp: [str] = [];
    for i in 0..500 {
        tmp.append("overwrite-{i}-xxxxxxxxxxxxxxxx");
    }
    assert(tmp.len() == 500);
}

fun main() {
    let ch: Channel<Msg> = Channel.new();
    let t = spawn(sender, ch);
    let s0 = getText(ch);
    let s1 = getText(ch);
    let s2 = getText(ch);
    let s3 = getText(ch);
    join(t);
    churn();
    print("{s0}|{s1}|{s2}|{s3}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("reg_cross_thread_msg_return_field_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "payload-0-from-worker|payload-1-from-worker|payload-2-from-worker|payload-3-from-worker",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn reg_sendable_class_json_serde_asan() {
    let src = r#"
class Job(
    pub let name: str,
    pub let tag: str = "default-tag",
    pub let n: int = 1,
);

fun main() -> ! {
    let base = new Job("alpha");
    let raw_default = "\{\"name\":\"beta\"\}";
    let parsed_default = json.read<Job>(raw_default)?;
    let encoded = json.write(base)?;
    let parsed_rt = json.read<Job>(encoded)?;

    let ch: Channel<Job> = Channel.new();
    let xs: [int] = [0, 1, 2, 3];
    let _out = xs.parMap(i => {
        let j = new Job("w-{i}", "t-{i}", i);
        ch.send(j);
        return i;
    });
    ch.close();
    var count = 0;
    for true {
        let j = ch.recv() or break;
        if j.name.startsWith("w-") && j.tag.startsWith("t-") {
            count += 1;
        }
    }
    print("{parsed_default.name}:{parsed_default.tag}:{parsed_default.n}|{parsed_rt.name}:{parsed_rt.tag}:{parsed_rt.n}|c={count}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("reg_sendable_class_json_serde_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "beta:default-tag:1|alpha:default-tag:1|c=4",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn reg_sort_fn_var_and_non8_asan() {
    let src = r#"
enum Rank {
    Low,
    Mid,
    High,
}

fun rankVal(r: Rank) -> int {
    return switch r {
        .Low -> 1,
        .Mid -> 2,
        .High -> 3,
    };
}

fun main() {
    var xs: [int] = [3, 1, 4, 1, 5];
    let cmp = (a: int, b: int) => b - a;
    xs.sort(cmp);
    assert(xs[0] == 5 && xs[1] == 4 && xs[2] == 3 && xs[3] == 1 && xs[4] == 1);

    var bs: [bool] = [false, true, false, true];
    bs.sort((a, b) => {
        let ai = if a { 1 } else { 0 };
        let bi = if b { 1 } else { 0 };
        return bi - ai;
    });
    assert(bs[0] && bs[1] && !bs[2] && !bs[3]);

    var rs: [Rank] = [.High, .Low, .Mid, .Low];
    rs.sort((a, b) => rankVal(a) - rankVal(b));
    print("{rankVal(rs[0])},{rankVal(rs[1])},{rankVal(rs[2])},{rankVal(rs[3])}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("reg_sort_fn_var_and_non8_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "1,1,2,3", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn reg_sort_comparator_mutates_arr_traps() {
    let src = r#"
fun main() {
    var xs: [int] = [3, 1, 2, 4];
    xs.sort((a, b) => {
        xs.append(99);
        return a - b;
    });
    print(xs.len());
}
"#;
    let (code, stdout, stderr) =
        run_c_program_asan_inner("reg_sort_comparator_mutates_arr_traps", src, false);
    assert_clean_trap(code, &stdout, &stderr);
    assert!(
        stderr.contains("cannot mutate collection while iterating"),
        "expected mutation-while-iterating message, got stderr:\n{stderr}"
    );
}

#[test]
fn reg_map_values_non8() {
    let src = r#"
fun main() {
    var ms: Map<str, bool> = Map.new();
    ms.set("a", true);
    ms.set("b", false);
    ms.set("c", true);
    var st = 0;
    for v in ms.values() {
        if v { st += 1; }
    }

    var mi: Map<int, bool> = Map.new();
    mi.set(1, false);
    mi.set(2, true);
    mi.set(3, true);
    mi.set(4, true);
    var it = 0;
    for v in mi.values() {
        if v { it += 1; }
    }
    print("ms={ms.values().len()}:{st} mi={mi.values().len()}:{it}");
}
"#;
    let (code, stdout, stderr) = run_c_program("reg_map_values_non8", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "ms=3:2 mi=4:3", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn reg_pipeline_fusion_semantics() {
    let src = r#"
fun main() {
    let nums: [int] = [1, 2, 3, 4, 5, 6];

    // Shadowing x => across chained stages.
    let chained = nums
        .map(x => x + 1)
        .filter(x => x % 2 == 0)
        .map(x => x * 10);
    assert(chained.len() == 3);
    assert(chained[0] == 20 && chained[1] == 40 && chained[2] == 60);

    // Single-use intermediate vs double-use intermediate.
    let single = nums.map(x => x * 2);
    let single_sum = single.filter(x => x > 6).reduce(0, (acc, x) => acc + x);
    assert(single_sum == 30);

    let reused = nums.map(x => x + 10);
    let reused_a = reused.filter(x => x % 2 == 0).reduce(0, (acc, x) => acc + x);
    let reused_b = reused.len();
    assert(reused_a == 42 && reused_b == 6);

    // any / all / find short-circuit verification (via helper counting).
    let has_three = nums.any(x => x == 3);
    let no_ten = !nums.any(x => x == 10);
    assert(has_three && no_ten);

    let all_small = nums.all(x => x < 3);
    let all_pos = nums.all(x => x > 0);
    assert(!all_small && all_pos);

    let found = nums.find(x => x == 4) or -1;
    let missing = nums.find(x => x == 99) or -1;
    assert(found == 4 && missing == -1);

    // reduce with non-zero initial accumulator.
    let reduced = nums.filter(x => x % 2 == 1).reduce(100, (acc, x) => acc + x);
    print("ok:{reduced}");
}
"#;
    let (code, stdout, stderr) = run_c_program("reg_pipeline_fusion_semantics", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "ok:109", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn reg_fallible_return_forwarding_asan() {
    let src = r#"
class Box(pub let v: int) {}

fun makeBox(ok: bool, v: int) -> Box! {
    if !ok {
        fail "box failed";
    }
    return new Box(v);
}

fun forwardBoxCall(ok: bool, v: int) -> Box! {
    return makeBox(ok, v);
}

fun forwardBoxLocal(ok: bool, v: int) -> Box! {
    let r = makeBox(ok, v);
    return r;
}

fun innerInt(ok: bool) -> int! {
    if !ok {
        fail "int failed";
    }
    return 42;
}

fun forwardInt(ok: bool) -> int! {
    return innerInt(ok);
}

fun innerUnit(ok: bool) -> ! {
    if !ok {
        fail "unit failed";
    }
}

fun forwardUnit(ok: bool) -> ! {
    return innerUnit(ok);
}

fun main() -> ! {
    let b1 = forwardBoxCall(true, 7)?;
    let b2 = forwardBoxLocal(true, 9)?;
    let e1 = forwardBoxCall(false, 0) or err e {
        print("b1err:{e.message}");
        new Box(-1)
    };
    let i1 = forwardInt(true)?;
    let i2 = forwardInt(false) or err e {
        print("ierr:{e.message}");
        -1
    };
    forwardUnit(true)?;
    forwardUnit(false) or err e {
        print("uerr:{e.message}");
    };
    print("ok:{b1.v},{b2.v},{e1.v},{i1},{i2}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("reg_fallible_return_forwarding_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "b1err:box failed\nierr:int failed\nuerr:unit failed\nok:7,9,-1,42,-1",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn reg_fallible_return_mismatch_rejected() {
    let src1 = r#"
fun inner() -> str! { return "hi"; }
fun outer() -> int! { return inner(); }
fun main() {}
"#;
    let err1 = compile_err("reg_fallible_return_mismatch_inner_ty", src1);
    assert!(
        err1.contains("return type mismatch"),
        "expected return type mismatch, got:\n{err1}"
    );

    let src2 = r#"
fun inner() -> int! { return 1; }
fun outer() -> int { return inner(); }
fun main() {}
"#;
    let err2 = compile_err("reg_fallible_return_into_infallible", src2);
    assert!(
        err2.contains("return type mismatch"),
        "expected return type mismatch, got:\n{err2}"
    );
}

#[test]
fn reg_bounded_cursor_loop_soundness_asan() {
    let src = r#"
fun siftDown(a: [int], start: int, end: int) {
    var root = start;
    for true {
        let child = 2 * root + 1;
        if child >= end {
            break;
        }
        var swapIdx = root;
        if a[swapIdx] < a[child] {
            swapIdx = child;
        }
        let right = child + 1;
        if right < end && a[swapIdx] < a[right] {
            swapIdx = right;
        }
        if swapIdx == root {
            break;
        }
        let tmp = a[root];
        a[root] = a[swapIdx];
        a[swapIdx] = tmp;
        root = swapIdx;
    }
}

fun main() {
    var a: [int] = [3, 1, 4, 1, 5, 9, 2, 6, 5, 3, 5];
    let n = a.len();
    var start = n / 2;
    for start > 0 {
        start -= 1;
        siftDown(a, start, n);
    }
    var end = n - 1;
    for end > 0 {
        let tmp = a[0];
        a[0] = a[end];
        a[end] = tmp;
        siftDown(a, 0, end);
        end -= 1;
    }
    print("{a[0]},{a[1]},{a[n - 2]},{a[n - 1]}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("reg_bounded_cursor_loop_soundness_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "1,1,6,9", "stdout:\n{stdout}\nstderr:\n{stderr}");

    // Out-of-bounds start must still fall back to the slow checked path and trap cleanly.
    let bad_src = r#"
fun siftDown(a: [int], start: int, end: int) {
    var root = start;
    for true {
        let child = 2 * root + 1;
        if child >= end {
            break;
        }
        var swapIdx = root;
        if a[swapIdx] < a[child] {
            swapIdx = child;
        }
        root = swapIdx;
    }
}
fun main() {
    var a: [int] = [1, 2, 3];
    siftDown(a, -10, 3);
}
"#;
    let (bcode, bstdout, bstderr) =
        run_c_program_asan_inner("reg_bounded_cursor_oob_traps", bad_src, false);
    assert_clean_trap(bcode, &bstdout, &bstderr);
}
