use std::fs;
use std::path::PathBuf;
use std::process::Command;

use cunec::compile_to_llvm_ir_testing as compile_to_c;
use cunec::lexer::Lexer;
use cunec::parser::Parser;

fn run_c_program(name: &str, source: &str) -> (i32, String, String) {
    let ir = compile_to_c(source).unwrap_or_else(|e| panic!("compile failed for {name}:\n{e}"));
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&dir).unwrap();
    let bin_path = dir.join("prog");
    cunec::build_native_from_ir(&ir, &bin_path, "O2")
        .unwrap_or_else(|e| panic!("LLVM build failed for {name}:\n{e}"));
    let out = Command::new(&bin_path).output().expect("failed to run binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn lex_rejects_union_pipe() {
    let err = Lexer::new("fn f(x: Path | str) {}").tokenize().unwrap_err();
    assert!(err.message.contains("union"), "unexpected error: {err}");
}

#[test]
fn parse_user_sketch_features() {
    let src = r#"
import core.fs;

pub enum Status {
    Ready,
    Blocked,
    Done,
}

class Config(
    pub let appName: str,
    pub let maxMinutes: int = 480,
    pub let apiKey: str as "X-API-Key",
);

class Task(
    pub let title: str,
    let secret: str,
) {
    pub var status: Status = .Ready;
    pub var minutes: int = 0;

    pub fn isDone() -> bool {
        return self.status == .Done;
    }

    pub var fn spend(m: int) -> int! {
        if m <= 0 {
            fail "minutes must be positive";
        }
        self.minutes += m;
        if self.minutes >= 60 {
            self.status = .Done;
        }
        return self.minutes;
    }

    pub fn peekOther(other: Task) -> str {
        return other.secret;
    }
}

fn main() -> ! {
    let cfg = new Config("planner", 480, "k");
    let first = cfg.appName;
    let nums = [1, 2, 3, 4];
    let head = nums[..2];
    let last = nums[-1];
    print("{cfg.appName=} {first}");
    defer print("bye");
    var t = new Task("ship", "hidden");
    for !t.isDone() {
        let spent = t.spend(30) or err e {
            print(e.message);
            break;
        };
        print("spent={spent}");
    }
    let label = switch t.status {
        .Ready -> "ready",
        .Blocked -> "blocked",
        .Done -> "done",
    };
    print(label);
}
"#;
    let toks = Lexer::new(src).tokenize().expect("lex failed");
    let prog = Parser::new(toks).parse_program().expect("parse failed");
    assert_eq!(prog.imports.len(), 1);
    assert_eq!(prog.items.len(), 4);
}

#[test]
fn sema_forbids_or_err_on_optional() {
    let src = r#"
fn getOpt() -> int? {
    return null;
}
fn main() {
    let x = getOpt() or err e {
        print(e.message);
        return;
    };
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("or err"), "expected or err error, got:\n{err}");
}

#[test]
fn sema_forbids_fail_outside_fallible() {
    let src = r#"
fn normal() {
    fail "nope";
}
fn main() {}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("fail"), "expected fail error, got:\n{err}");
}

#[test]
fn sema_forbids_var_fn_on_let_var() {
    let src = r#"
class Counter(pub var n: int) {
    pub var fn inc() {
        self.n += 1;
    }
}
fn main() {
    let c = new Counter(0);
    c.inc();
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("var fn"), "expected var fn error, got:\n{err}");
}

#[test]
fn sema_forbids_direct_mutation_in_for() {
    let src = r#"
fn main() {
    var items = [1, 2, 3];
    for x in items {
        items.append(x);
    }
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("mutate collection"), "expected for-mutation error, got:\n{err}");
}

#[test]
fn sema_enforces_class_level_privacy() {
    let src_bad = r#"
class Secret(let code: int);
fn main() {
    let s = new Secret(42);
    print(s.code);
}
"#;
    let err = compile_to_c(src_bad).unwrap_err();
    assert!(err.contains("private"), "expected privacy error, got:\n{err}");

    let src_ok = r#"
class Secret(let code: int) {
    pub fn diff(other: Secret) -> int {
        return self.code - other.code;
    }
}
fn main() {
    let a = new Secret(10);
    let b = new Secret(3);
    print(a.diff(b));
}
"#;
    let (code, stdout, stderr) = run_c_program("class_privacy_ok", src_ok);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "7");
}

#[test]
fn e2e_task_loop_switch_debug_and_defer() {
    let src = r#"
pub enum Status {
    Ready,
    Blocked,
    Done,
}

class Task(
    pub let title: str,
    let secret: str,
) {
    pub var status: Status = .Ready;
    pub var minutes: int = 0;

    pub fn isDone() -> bool {
        return self.status == .Done;
    }

    pub var fn spend(m: int) -> int! {
        if m <= 0 {
            fail "bad minutes";
        }
        self.minutes += m;
        if self.minutes >= 60 {
            self.status = .Done;
        }
        return self.minutes;
    }
}

fn main() -> ! {
    defer print("defer-1");
    defer print("defer-2");
    var t = new Task("ship", "TOPSECRET");
    print("{t=}");
    for !t.isDone() {
        let spent = t.spend(30) or err e {
            print(e.message);
            break;
        };
        print("spent={spent}");
    }
    let label = switch t.status {
        .Ready -> "ready",
        .Blocked -> "blocked",
        .Done -> "done",
    };
    print("status={label}");
}
"#;
    let (code, stdout, stderr) = run_c_program("e2e_task_loop", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        !stdout.contains("TOPSECRET"),
        "private field leaked into debug output:\n{stdout}"
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec![
            "t=Task(title=\"ship\", status=Ready, minutes=0)",
            "spent=30",
            "spent=60",
            "status=done",
            "defer-2",
            "defer-1",
        ],
        "unexpected stdout:\n{stdout}"
    );
}

#[test]
fn e2e_main_fail_exits_1_and_runs_defers() {
    let src = r#"
fn main() -> ! {
    defer print("cleanup");
    fail "boom";
}
"#;
    let (code, stdout, stderr) = run_c_program("e2e_main_fail", src);
    assert_eq!(code, 1);
    assert_eq!(stdout.trim(), "cleanup");
    assert_eq!(stderr.trim(), "boom");
}


fn run_c_program_asan_stdin(name: &str, source: &str, input: &str) -> (i32, String, String) {
    use std::io::Write as _;
    let ir = compile_to_c(source).unwrap_or_else(|e| panic!("compile failed for {name}:\n{e}"));
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}_asan"));
    fs::create_dir_all(&dir).unwrap();
    let bin_path = dir.join("prog");
    cunec::build_native_from_ir_sanitized(&ir, &bin_path, "asan")
        .unwrap_or_else(|e| panic!("LLVM ASan build failed for {name}:\n{e}"));
    let mut child = Command::new(&bin_path)
        .env("ASAN_OPTIONS", "detect_leaks=1:halt_on_error=1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn ASan binary");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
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
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}_asan"));
    fs::create_dir_all(&dir).unwrap();
    let bin_path = dir.join("prog");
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

#[test]
fn e2e_ref_arrays_slices_and_negative_index() {
    let src = r#"
fn main() {
    var nums = [10, 20, 30, 40];
    var alias = nums;
    alias.append(99);
    print(nums.len());
    print(alias.len());
    print(nums[-1]);
    print(alias[-1]);

    let mid = nums[1..3];
    print(mid.len());
    print(mid[0]);
    print(mid[1]);

    let clamped = nums[2..100];
    print(clamped.len());

    let empty = nums[3..1];
    print(empty.len());

    let safe_ok = nums.get(1) or -1;
    let safe_oob = nums.get(99) or -1;
    print(safe_ok);
    print(safe_oob);

    var sum = 0;
    for x in nums {
        sum += x;
    }
    print(sum);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_ref_arrays", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec!["5", "5", "99", "99", "2", "20", "30", "3", "0", "20", "-1", "199"],
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_ref_maps_alias_shared_asan() {
    let src = r#"
fn main() {
    var m: Map<str, int> = Map.new();
    m.set("a", 1);
    var alias = m;
    alias.set("b", 2);
    print(m.len());
    print(m.get("b") or -1);

    var im: Map<int, int> = Map.new();
    im.set(1, 10);
    var ialias = im;
    ialias.set(2, 20);
    print(im.len());
    print(im.get(2) or -1);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_ref_maps", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["2", "2", "2", "20"], "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_array_oob_panics() {
    let src = r#"
fn main() {
    let nums = [1, 2, 3];
    print(nums[99]);
}
"#;
    let (code, _stdout, stderr) = run_c_program("e2e_array_oob", src);
    assert_eq!(code, 101);
    assert!(stderr.contains("array index out of bounds"), "stderr: {stderr}");
}

#[test]
fn e2e_optional_or_semantics() {
    let src = r#"
fn find(flag: bool) -> int? {
    if flag {
        return 42;
    }
    return null;
}
fn main() {
    let a = find(true) or -1;
    let b = find(false) or -1;
    let raw = find(false);
    print(a);
    print(b);
    print(raw == null);
    print(raw != null);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_optional_or", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["42", "-1", "true", "false"]);
}

#[test]
fn e2e_rc_and_cycle_collector_reclaims_cycles_asan() {
    let src = r#"
class Node(pub let id: int) {
    pub var next: Node? = null;
}
class Simple(pub let v: int);

fn makeAcyclic() {
    let s = new Simple(123);
    print(s.v);
}

fn makeCycle() {
    var a = new Node(1);
    var b = new Node(2);
    a.next = b;
    b.next = a;
}

fn main() {
    makeAcyclic();
    print(gc.live());

    makeCycle();
    print(gc.live());
    gc.sweep();
    print(gc.live());

    var root = new Node(10);
    var peer = new Node(20);
    root.next = peer;
    peer.next = root;
    gc.sweep();
    print(gc.live());
}
"#;
    // Wait: `Node.next` is typed `Node` (nullable pointer in C) for direct `cune_link_field` test.
    let src = src.replace("pub var next: Node? = null;", "pub var next: Node = null;");
    let (code, stdout, stderr) = run_c_program_asan("e2e_rc_cycles", &src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec!["123", "0", "2", "0", "2"],
        "unexpected lifecycle counts:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_json_write_and_read_rules() {
    let src = r#"
class Config(
    pub let appName: str,
    pub let apiKey: str as "X-API-Key",
    pub let maxMinutes: int = 480,
    let secret: str = "hidden",
);

class Cyc(pub let id: int) {
    pub var next: Cyc = null;
}

fn main() -> ! {
    let cfg = new Config("planner", "k123", 120, "TOPSECRET");
    let out = json.write(cfg) or fail "write failed";
    print(out);

    let parsed = json.read<Config>("\{\"app_name\":\"ok\",\"X-API-Key\":\"abc\",\"extra\":1\}") or fail "read failed";
    print("{parsed.appName}:{parsed.apiKey}:{parsed.maxMinutes}");

    let _strict = json.read<Config>("\{\"appName\":\"ok\",\"X-API-Key\":\"abc\",\"extra\":1\}", true) or err e {
        print("strict-err:{e.message}");
    };
    let _dup = json.read<Config>("\{\"appName\":\"a\",\"app_name\":\"b\",\"X-API-Key\":\"k\"\}") or err e {
        print("dup-err:{e.message}");
    };
    let _alias = json.read<Config>("\{\"appName\":\"a\",\"apiKey\":\"k\"\}") or err e {
        print("alias-err:{e.message}");
    };
    let _nullerr = json.read<Config>("\{\"appName\":null,\"X-API-Key\":\"k\"\}") or err e {
        print("null-err:{e.message}");
    };

    var a = new Cyc(1);
    a.next = a;
    let _cycerr = json.write(a) or err e {
        print("cyc-err:{e.message}");
    };
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_json_rw", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(!stdout.contains("TOPSECRET"), "private field leaked into JSON:\n{stdout}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec![
            "{\"appName\":\"planner\",\"X-API-Key\":\"k123\",\"maxMinutes\":120}",
            "ok:abc:480",
            "strict-err:unexpected key in strict JSON mode",
            "dup-err:duplicate key: both camelCase and snake_case present",
            "alias-err:missing required field 'apiKey'",
            "null-err:null not allowed for non-optional field 'appName'",
            "cyc-err:cycle detected in pub field graph",
        ],
        "unexpected JSON output:\n{stdout}"
    );
}

#[test]
fn e2e_toml_and_csv_roundtrip_asan() {
    let src = r##"
class Config(
    pub let appName: str,
    pub let apiKey: str as "X-API-Key",
    pub let maxMinutes: int = 480,
);

class RawTask(
    pub let title: str,
    pub let minutes: int,
    pub let done: bool,
);

fn main() -> ! {
    let toml_text = "# planner config\napp_name = \"cune\"\n\"X-API-Key\" = \"sek\"\nextra = 1\n";
    let cfg = toml.read<Config>(toml_text) or fail "toml read failed";
    print("{cfg.appName}:{cfg.apiKey}:{cfg.maxMinutes}");

    let _bad = toml.read<Config>(toml_text, true) or err e {
        print("strict:{e.message}");
    };

    let csv_text = "title,minutes,done\nspec,30,true\n\"build,test\",60,false\n";
    let rows = csv.read<RawTask>(csv_text) or fail "csv read failed";
    print("rows={rows.len()}");
    print("{rows[0].title}:{rows[0].minutes}:{rows[0].done}");
    print("{rows[1].title}:{rows[1].minutes}:{rows[1].done}");

    let out_csv = csv.write(rows) or fail "csv write failed";
    print(out_csv);
}
"##;
    let (code, stdout, stderr) = run_c_program_asan("e2e_toml_csv", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let expected = [
        "cune:sek:480",
        "strict:unexpected key in strict TOML mode",
        "rows=2",
        "spec:30:true",
        "build,test:60:false",
        "title,minutes,done",
        "spec,30,true",
        "\"build,test\",60,false",
    ];
    let got: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(got, expected, "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_map_operations_asan() {
    let src = r#"
fn main() {
    var m: Map<str, int> = Map.new();
    m.set("a", 10);
    m.set("b", 20);
    m.set("a", 42);
    print(m.len());
    print(m.has("a"));
    print(m.has("z"));
    let va = m.get("a") or -1;
    let vz = m.get("z") or -1;
    print(va);
    print(vz);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_map_ops", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["2", "true", "false", "42", "-1"], "stdout:\n{stdout}");
}

#[test]
fn e2e_if_block_releases_locals_asan() {
    let src = r#"
class Temp(pub var v: int);
fn main() {
    let flag = true;
    if flag {
        let t = new Temp(9);
        print(t.v);
        print(gc.live());
    }
    print(gc.live());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_if_drop", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["9", "1", "0"], "stdout:\n{stdout}");
}

#[test]
fn e2e_auto_incremental_sweep_bounds_cycles_asan() {
    let src = r#"
class Node(pub let id: int) {
    pub var next: Node = null;
}
fn spawnCycle(i: int) {
    var a = new Node(i);
    var b = new Node(i + 1);
    a.next = b;
    b.next = a;
}
fn main() {
    for i in 0..20000 {
        spawnCycle(i);
    }
    let live_after = gc.live();
    print(live_after < 40000);
    gc.sweep();
    print(gc.live());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_auto_sweep", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["true", "0"], "stdout:\n{stdout}");
}

fn run_c_program_tsan(name: &str, source: &str) -> (i32, String, String) {
    let ir = compile_to_c(source).unwrap_or_else(|e| panic!("compile failed for {name}:\n{e}"));
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}_tsan"));
    fs::create_dir_all(&dir).unwrap();
    let bin_path = dir.join("prog");
    cunec::build_native_from_ir_sanitized(&ir, &bin_path, "tsan")
        .unwrap_or_else(|e| panic!("LLVM TSan build failed for {name}:\n{e}"));
    // libcune_rt.a is built with stable rustc without -Zsanitizer=thread, so TSan
    // cannot observe std::sync::Mutex's Linux futex happens-before edges inside
    // cune_chan_{send,recv}_{raw,str} while still intercepting memcpy/malloc inside them.
    let supp_path = dir.join("tsan.supp");
    fs::write(
        &supp_path,
        "race:cune_chan_send_raw\nrace:cune_chan_recv_raw\nrace:cune_chan_send_str\nrace:cune_chan_recv_str\n",
    )
    .unwrap();
    let tsan_opts = format!(
        "halt_on_error=1:second_deadlock_stack=1:suppressions={}",
        supp_path.display()
    );
    let out = Command::new(&bin_path)
        .env("TSAN_OPTIONS", tsan_opts)
        .output()
        .expect("failed to run TSan binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn diagnostic_shows_source_line_and_caret() {
    let src = "fn main() {\n    fail \"nope\";\n}\n";
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("fail \"nope\";"), "err:\n{err}");
    assert!(err.contains("^"), "err:\n{err}");
}

#[test]
fn e2e_str_methods_and_parsing_asan() {
    let src = r#"
fn main() -> ! {
    let raw = "  Hello,Cune,Lang  ";
    let t = raw.trim();
    print(t.len());
    print(t.upper());
    print(t.lower());
    print(t.contains("Cune"));
    print(t.startsWith("Hello"));
    print(t.endsWith("Lang"));
    print(t.replace("Cune", "Fast"));
    let parts = t.split(",");
    print("{parts.len()}:{parts[1]}");
    let joined = parts[0] + "!" + parts[2];
    print(joined);

    let n = parseInt("42") or fail "bad int";
    let f = parseFloat("3.5") or fail "bad float";
    print("{n}:{f}");
    let _bad = parseInt("xyz") or err e {
        print("parse-err:{e.message}");
    };
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_str_methods", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec![
            "15",
            "HELLO,CUNE,LANG",
            "hello,cune,lang",
            "true",
            "true",
            "true",
            "Hello,Fast,Lang",
            "3:Cune",
            "Hello!Lang",
            "42:3.5",
            "parse-err:invalid integer",
        ],
        "stdout:\n{stdout}"
    );
}

#[test]
fn e2e_fs_sys_and_args_asan() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("e2e_fs_sys");
    fs::create_dir_all(&dir).unwrap();
    let target = dir.join("sample.txt");
    let missing = dir.join("does_not_exist.txt");
    let src = format!(
        r#"
import core.fs;
import core.sys;

fn main() -> ! {{
    let p = "{target}";
    fs.write(p, "hello disk") or fail "write failed";
    print(fs.exists(p));
    let body = fs.read(p) or fail "read failed";
    print(body);
    let _miss = fs.read("{missing}") or err e {{
        print("miss:{{e.message}}");
    }};
    let args = sys.args();
    print(args.len() >= 1);
    let env_val = sys.env("CUNE_TEST_ENV") or "unset";
    print(env_val);
}}
"#,
        target = target.display(),
        missing = missing.display(),
    );
    let ir = compile_to_c(&src).expect("compile failed");
    let bin_path = dir.join("prog");
    cunec::build_native_from_ir(&ir, &bin_path, "O2").expect("LLVM build failed");
    let out = Command::new(&bin_path)
        .env("CUNE_TEST_ENV", "ok-env")
        .args(["a", "b"])
        .output()
        .expect("run failed");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec![
            "true",
            "hello disk",
            "miss:No such file or directory (os error 2)",
            "true",
            "ok-env",
        ],
        "stdout:\n{stdout}"
    );
}

#[test]
fn e2e_multifile_import_asan() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("e2e_import");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("math_util.cn"),
        "pub fn doubleIt(x: int) -> int { return x * 2; }\n",
    )
    .unwrap();
    let main_src = "import math_util;\nfn main() { print(doubleIt(21)); }\n";
    let ir = cunec::compile_to_llvm_ir_with_base(main_src, Some(&dir)).expect("compile failed");
    let bin_path = dir.join("prog");
    cunec::build_native_from_ir(&ir, &bin_path, "O2").expect("LLVM build failed");
    let out = Command::new(&bin_path).output().expect("run failed");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");
}

#[test]
fn e2e_hashmap_resize_remove_keys_asan() {
    let src = r#"
fn main() {
    var m: Map<str, int> = Map.new();
    for i in 0..2000 {
        let k = "k{i}";
        m.set(k, i);
    }
    print(m.len());
    let v0 = m.get("k0") or -1;
    let v999 = m.get("k999") or -1;
    let v1999 = m.get("k1999") or -1;
    print("{v0}:{v999}:{v1999}");
    print(m.remove("k999"));
    print(m.remove("k999"));
    print(m.has("k999"));
    print(m.len());
    let ks = m.keys();
    print(ks.len());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_hashmap_big", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec!["2000", "0:999:1999", "true", "false", "false", "1999", "1999"],
        "stdout:\n{stdout}"
    );
}

#[test]
fn e2e_for_loop_releases_locals_asan() {
    let src = r#"
class Item(pub let id: int);
fn main() {
    for i in 0..10000 {
        let it = new Item(i);
        if i == 9999 {
            print(it.id);
        }
    }
    print(gc.live());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_for_drop", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["9999", "0"], "stdout:\n{stdout}");
}

#[test]
fn sema_forbids_sending_mutable_class_on_channel() {
    let src = r#"
class MutableTask(pub var minutes: int);
fn main() {
    var ch: Channel<MutableTask> = Channel.new();
    let t = new MutableTask(10);
    ch.send(t);
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("non-sendable"), "expected sendable error, got:\n{err}");
}

#[test]
fn e2e_spawn_and_channel_tsan() {
    let src = r#"
fn worker(ch: Channel<int>) {
    var sum = 0;
    for true {
        let x = ch.recv() or break;
        sum += x;
    }
    print(sum);
}

fn main() {
    var ch: Channel<int> = Channel.new();
    let task = spawn(worker, ch);
    for i in 1..101 {
        ch.send(i);
    }
    ch.close();
    join(task);
}
"#;
    let (code, stdout, stderr) = run_c_program_tsan("e2e_spawn_chan", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "5050", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_channel_shared_immutable_class_tsan() {
    let src = r#"
class Msg(pub let id: int, pub let weight: int);

fn worker(ch: Channel<Msg>) {
    var total = 0;
    for true {
        let m = ch.recv() or break;
        total += m.id * m.weight;
    }
    print(total);
}

fn main() {
    var ch: Channel<Msg> = Channel.new();
    let t = spawn(worker, ch);
    for i in 1..101 {
        let m = new Msg(i, 2);
        ch.send(m);
    }
    ch.close();
    join(t);
}
"#;
    let (code, stdout, stderr) = run_c_program_tsan("e2e_spawn_chan_cls", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "10100", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_map_int_keys_asan() {
    let src = r#"
fn main() {
    var m: Map<int, int> = Map.new();
    for i in 0..1500 {
        m.set(i, i * 3);
    }
    print(m.len());
    let v0 = m.get(0) or -1;
    let v777 = m.get(777) or -1;
    print("{v0}:{v777}");
    print(m.remove(777));
    print(m.has(777));
    let ks = m.keys();
    print(ks.len());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_imap_big", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["1500", "0:2331", "true", "false", "1499"], "stdout:\n{stdout}");
}

#[test]
fn e2e_audit_regressions_asan() {
    let src = r#"
class Child(pub var v: int);
class Parent(pub var child: Child);

fn main() {
    // 1. Map deep clone on alias (no double-free / UAF).
    var m1: Map<str, int> = Map.new();
    m1.set("x", 10);
    var m2 = m1;
    m2.set("x", 99);
    let v1 = m1.get("x") or -1;
    let v2 = m2.get("x") or -1;
    print("{v1}:{v2}");

    // 2. Field class binding retains properly (no premature free).
    let c = new Child(7);
    let p = new Parent(c);
    let ref_c = p.child;
    print(ref_c.v);

    // 3. Map<int, int>.keys() returns [int], not [str].
    var im: Map<int, int> = Map.new();
    im.set(42, 100);
    let ik = im.keys();
    let k0: int = ik[0];
    print(k0);

    // 4. `or return` inside main() exits cleanly with 0.
    let ok = im.get(42) or return;
    print(ok);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_audit_regressions", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["99:99", "7", "42", "100"], "stdout:\n{stdout}");
}

#[test]
fn e2e_defer_captures_locals_and_conditional_asan() {
    let src = r#"
class Handle(pub var name: str) {
    pub fn close() {
        print("closed:{self.name}");
    }
}

fn work(cond: bool) -> int {
    let h = new Handle("db");
    defer h.close();
    if cond {
        defer print("cond-defer");
        return 7;
    }
    return 3;
}

fn main() {
    print(work(true));
    print(work(false));
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_defer_capture", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec!["cond-defer", "closed:db", "7", "closed:db", "3"],
        "stdout:\n{stdout}"
    );
}

#[test]
fn e2e_or_in_return_and_assign_asan() {
    let src = r#"
fn lookup(ok: bool) -> int? {
    if ok {
        return 55;
    }
    return null;
}

fn getOrDefault(ok: bool) -> int {
    return lookup(ok) or 9;
}

fn main() {
    var x = 0;
    x = lookup(false) or 12;
    print(getOrDefault(true));
    print(getOrDefault(false));
    print(x);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_or_return_assign", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["55", "9", "12"], "stdout:\n{stdout}");
}

#[test]
fn e2e_chan_drops_unread_classes_tsan() {
    let src = r#"
class Payload(pub let v: int);
fn main() {
    var ch: Channel<Payload> = Channel.new();
    for i in 0..50 {
        let p = new Payload(i);
        ch.send(p);
    }
    ch.close();
    print("done");
}
"#;
    let (code, stdout, stderr) = run_c_program_tsan("e2e_chan_unread_drop", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "done");
}

#[test]
fn sema_checks_new_and_switch_exhaustiveness() {
    let bad_cls = "fn main() { let x = new NoSuchClass(); }\n";
    assert!(compile_to_c(bad_cls).unwrap_err().contains("unknown class"));

    let bad_arity = "class Pt(pub let x: int, pub let y: int);\nfn main() { let p = new Pt(1); }\n";
    assert!(compile_to_c(bad_arity).unwrap_err().contains("expects 2..=2"));

    let bad_sw = "enum Color { Red, Blue }\nfn f(c: Color) -> int { return switch c { .Red -> 1 }; }\nfn main() {}\n";
    assert!(compile_to_c(bad_sw).unwrap_err().contains("non-exhaustive switch"));

    let bad_var = "enum Color { Red, Blue }\nfn f(c: Color) -> int { return switch c { .Green -> 1, _ -> 0 }; }\nfn main() {}\n";
    assert!(compile_to_c(bad_var).unwrap_err().contains("unknown variant"));
}

#[test]
fn e2e_nested_json_class_and_array_asan() {
    let src = r#"
class Inner(pub let host: str, pub let port: int);
class Outer(
    pub let name: str,
    pub let inner: Inner,
    pub let nums: [int],
    pub let tags: [str],
);

fn main() -> ! {
    let raw = "\{\"name\":\"svc\",\"inner\":\{\"host\":\"127.0.0.1\",\"port\":8080\},\"nums\":[1,2,3],\"tags\":[\"a\",\"b\"]\}";
    let obj = json.read<Outer>(raw) or fail "read failed";
    print("{obj.name}:{obj.inner.host}:{obj.inner.port}:{obj.nums.len()}:{obj.nums[2]}:{obj.tags[1]}");
    let dumped = json.write(obj) or fail "write failed";
    print(dumped);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_nested_json", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec![
            "svc:127.0.0.1:8080:3:3:b",
            "{\"name\":\"svc\",\"inner\":{\"host\":\"127.0.0.1\",\"port\":8080},\"nums\":[1,2,3],\"tags\":[\"a\",\"b\"]}",
        ],
        "stdout:\n{stdout}"
    );
}

#[test]
fn sema_catches_type_mismatches() {
    let bad_ret = "fn f() -> int { return \"oops\"; }\nfn main() {}\n";
    assert!(compile_to_c(bad_ret).unwrap_err().contains("return type mismatch"));

    let bad_let = "fn main() { let x: int = \"oops\"; }\n";
    assert!(compile_to_c(bad_let).unwrap_err().contains("type mismatch"));

    let bad_assign = "fn main() { var x = 1; x = \"oops\"; }\n";
    assert!(compile_to_c(bad_assign).unwrap_err().contains("assignment type mismatch"));

    let bad_add = "fn main() { let x = 1 + \"oops\"; }\n";
    assert!(compile_to_c(bad_add).unwrap_err().contains("cannot apply '+'"));

    let bad_call = "fn add(a: int, b: int) -> int { return a + b; }\nfn main() { add(1); }\n";
    assert!(compile_to_c(bad_call).unwrap_err().contains("expects 2 argument"));

    let bad_arg_ty = "fn sq(a: int) -> int { return a * a; }\nfn main() { sq(\"hi\"); }\n";
    assert!(compile_to_c(bad_arg_ty).unwrap_err().contains("argument 'a'"));
}

#[test]
fn import_rejects_duplicate_symbol() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("e2e_import_dup");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a.cn"), "pub fn helper() -> int { return 1; }\n").unwrap();
    fs::write(dir.join("b.cn"), "pub fn helper() -> int { return 2; }\n").unwrap();
    let main_src = "import a;\nimport b;\nfn main() { print(helper()); }\n";
    let err = cunec::compile_to_llvm_ir_with_base(main_src, Some(&dir)).unwrap_err();
    assert!(err.contains("duplicate fn declaration 'helper'"), "got:\n{err}");
}

#[test]
fn e2e_slab_alloc_reuses_slots_under_load_asan() {
    let src = r#"
class Box(pub var x: int);
fn main() {
    var acc = 0;
    for i in 0..50000 {
        let b = new Box(i);
        acc += b.x;
    }
    print(acc);
    print(gc.live());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_slab_reuse", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["1249975000", "0"], "stdout:\n{stdout}");
}

#[test]
fn asan_canary_actually_catches_oob() {
    let bad_ir = r#"
define i32 @main() {
entry:
  %buf = alloca [4 x i8], align 1
  %p = getelementptr inbounds [4 x i8], ptr %buf, i64 0, i64 16
  store i8 42, ptr %p, align 1
  ret i32 0
}
"#;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("asan_canary");
    fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("prog");
    cunec::build_native_from_ir_sanitized(bad_ir, &bin, "asan")
        .expect("canary ASan build failed");
    let out = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=0:halt_on_error=1")
        .output()
        .expect("failed to run canary");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code().unwrap_or(0), 0, "ASan failed to catch stack-buffer-overflow");
    assert!(
        stderr.contains("stack-buffer-overflow") || stderr.contains("AddressSanitizer"),
        "expected ASan report, got:\n{stderr}"
    );
}

#[test]
fn e2e_user_generics_monomorphized_asan() {
    let src = r#"
fn identity<T>(x: T) -> T {
    return x;
}

fn first<T>(xs: [T]) -> T? {
    return xs.get(0);
}

fn main() {
    let a = identity<int>(42);
    let b = identity<str>("ok");
    let nums = [10, 20, 30];
    let f = first<int>(nums) or -1;
    let empty: [int] = [];
    let miss = first<int>(empty) or -99;
    print("{a}:{b}:{f}:{miss}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_generics", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "42:ok:10:-99");
}

#[test]
fn e2e_channel_dynamic_str_cross_thread_tsan() {
    let src = r#"
fn worker(ch: Channel<str>) {
    for i in 0..5 {
        let s = "msg-{i}";
        ch.send(s);
    }
    ch.close();
}

fn main() {
    var ch: Channel<str> = Channel.new();
    let t = spawn(worker, ch);
    join(t);
    for i in 0..5 {
        let got = ch.recv() or "NONE";
        print(got);
    }
}
"#;
    let (code, stdout, stderr) = run_c_program_tsan("e2e_chan_dyn_str", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["msg-0", "msg-1", "msg-2", "msg-3", "msg-4"]);
}

#[test]
fn e2e_class_array_slice_refcount_asan() {
    let src = r#"
class Node(pub let id: int);

fn run() {
    let xs = [new Node(1), new Node(2), new Node(3)];
    let sub = xs[0..2];
    print("{sub.len()}:{sub[0].id}:{sub[1].id}");
}

fn main() {
    run();
    print(gc.live());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_class_arr_slice", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["2:1:2", "0"], "stdout:\n{stdout}");
}

#[test]
fn e2e_named_call_args_asan() {
    let src = r#"
fn sub(a: int, b: int) -> int {
    return a - b;
}
fn main() {
    print(sub(b: 3, a: 10));
    print(sub(20, b: 5));
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_named_args", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["7", "15"]);
}

#[test]
fn e2e_qualified_import_asan() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("e2e_qual_import");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("math_util.cn"),
        "pub fn doubleIt(x: int) -> int { return x * 2; }\n",
    )
    .unwrap();
    let main_src = "import math_util;\nfn main() { print(math_util.doubleIt(21)); }\n";
    let ir = cunec::compile_to_llvm_ir_with_base(main_src, Some(&dir)).unwrap();
    let bin = dir.join("prog");
    cunec::build_native_from_ir_sanitized(&ir, &bin, "asan").unwrap();
    let out = Command::new(&bin)
        .env("ASAN_OPTIONS", "detect_leaks=0:halt_on_error=1")
        .output()
        .unwrap();
    assert_eq!(out.status.code().unwrap_or(-1), 0, "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");
}

#[test]
fn sema_forbids_undefined_identifier() {
    let src = "fn main() { print(noSuchVar + 1); }\n";
    let err = compile_to_c(src).unwrap_err();
    assert!(
        err.contains("undefined identifier 'noSuchVar'"),
        "unexpected error:\n{err}"
    );
}

#[test]
fn sema_checks_method_arity_and_arg_types() {
    let src_arity = r#"
class Boxed(pub let v: int) {
    pub fn add(x: int) -> int { return self.v + x; }
}
fn main() {
    let b = new Boxed(1);
    print(b.add(1, 2));
}
"#;
    let err1 = compile_to_c(src_arity).unwrap_err();
    assert!(
        err1.contains("method 'Boxed.add' expects 1 argument(s), got 2"),
        "unexpected error:\n{err1}"
    );

    let src_ty = r#"
class Boxed(pub let v: int) {
    pub fn add(x: int) -> int { return self.v + x; }
}
fn main() {
    let b = new Boxed(1);
    print(b.add("oops"));
}
"#;
    let err2 = compile_to_c(src_ty).unwrap_err();
    assert!(
        err2.contains("argument 'x' of method 'Boxed.add' expects Int, got Str"),
        "unexpected error:\n{err2}"
    );
}

#[test]
fn sema_checks_new_constructor_arg_types() {
    let src = r#"
class Pair(pub let a: int, pub let b: str);
fn main() {
    let p = new Pair("wrong", 42);
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(
        err.contains("constructor argument 'a' of class 'Pair' expects Int, got Str"),
        "unexpected error:\n{err}"
    );
    assert!(
        err.contains("constructor argument 'b' of class 'Pair' expects Str, got Int"),
        "unexpected error:\n{err}"
    );
}

#[test]
fn e2e_traits_impl_composition_asan() {
    let src = r#"
pub trait Describable {
    fn describe() -> str;
    var fn bump(delta: int) -> int;
}

class Metric(pub let name: str, pub var value: int);

impl Describable for Metric {
    pub fn describe() -> str {
        return "{self.name}={self.value}";
    }
    pub var fn bump(delta: int) -> int {
        self.value += delta;
        return self.value;
    }
}

class Report(pub let metric: Metric) {
    pub fn line() -> str {
        return self.metric.describe();
    }
}

fn main() {
    var m = new Metric("hits", 10);
    let r = new Report(m);
    print(r.line());
    print(m.bump(5));
    print(r.line());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_traits_impl", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["hits=10", "15", "hits=15"], "stdout:\n{stdout}");
}

#[test]
fn sema_catches_missing_and_mismatched_trait_impl() {
    let missing_src = r#"
trait Named {
    fn name() -> str;
    fn tag() -> str;
}
class User(pub let id: int);
impl Named for User {
    pub fn name() -> str { return "u"; }
}
fn main() {}
"#;
    let err1 = compile_to_c(missing_src).unwrap_err();
    assert!(
        err1.contains("missing trait method 'tag'"),
        "unexpected error:\n{err1}"
    );

    let mismatch_src = r#"
trait Counter {
    var fn inc(n: int) -> int;
}
class Tally(pub var v: int);
impl Counter for Tally {
    pub fn inc(n: str) -> bool { return true; }
}
fn main() {}
"#;
    let err2 = compile_to_c(mismatch_src).unwrap_err();
    assert!(err2.contains("mismatched 'var fn'"), "err2:\n{err2}");
    assert!(err2.contains("expects Int, got Str"), "err2:\n{err2}");
    assert!(err2.contains("expects return type Int, got Bool"), "err2:\n{err2}");
}

#[test]
fn sema_trait_var_fn_marks_class_non_sendable() {
    let src = r#"
trait Resettable {
    var fn reset();
}
class BoxItem(pub let id: int);
impl Resettable for BoxItem {
    pub var fn reset() {}
}
fn main() {
    var ch: Channel<BoxItem> = Channel.new();
    let item = new BoxItem(1);
    ch.send(item);
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(
        err.contains("cannot send non-sendable value"),
        "unexpected error:\n{err}"
    );
}

#[test]
fn e2e_for_alias_mutation_panics_asan() {
    let src = r#"
fn main() {
    var items: [int] = [1, 2, 3];
    var alias = items;
    for x in items {
        if x == 2 {
            alias.append(4);
        }
    }
    print("unreachable");
}
"#;
    let (code, _stdout, stderr) = run_c_program_asan("e2e_for_alias_mut_panic", src);
    assert_ne!(code, 0, "expected runtime panic, got exit 0");
    assert!(
        stderr.contains("cannot mutate collection while iterating"),
        "stderr:\n{stderr}"
    );
}

#[test]
fn e2e_for_early_return_clears_iter_guard_asan() {
    let src = r#"
fn findTwo(items: [int]) -> bool {
    for x in items {
        if x == 2 {
            return true;
        }
    }
    return false;
}

fn main() {
    var items: [int] = [1, 2, 3];
    let found = findTwo(items);
    items.append(4);
    print("{found}:{items.len()}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_for_early_ret_guard", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "true:4");
}

#[test]
fn e2e_inclusive_range_chained_cmp_asan() {
    let src = r#"
fn check(x: int) -> int! {
    if !(0 < x <= 10) {
        fail "out of range";
    }
    return x;
}

fn main() {
    var sum = 0;
    for i in 0..=5 {
        sum += i;
    }
    let a = check(5) or err {
        print(err.message);
        return;
    };
    let b = check(11) or err {
        print("sum={sum} a={a} err={err.message}");
        return;
    };
    print("unexpected {b}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_incl_range_chain", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "sum=15 a=5 err=out of range");
}

#[test]
fn e2e_array_swap_join_and_str_strip_asan() {
    let src = r#"
fn main() {
    var words: [str] = ["  a ", "b", " c  "];
    words.swap(0, 2);
    let first = words[0].strip();
    let last = words[-1].strip();
    var clean: [str] = [first, words[1], last];
    print(clean.join("-"));
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_swap_join_strip", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "c-b-a");
}

#[test]
fn e2e_path_and_file_defer_asan() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("e2e_path_file_defer");
    fs::create_dir_all(&dir).unwrap();
    let log_path = dir.join("note.txt");
    let src = format!(
        r#"
import core.fs;

fn writeNote(p: Path, text: str) -> ! {{
    let f = openFile(p) or fail "open fail";
    defer f.close();
    f.write(text) or fail "write fail";
}}

fn main() -> ! {{
    let base = new Path("{base}");
    let p = base / "note.txt";
    print(p.exists());
    writeNote(p, "alpha\nbeta") or fail "note fail";
    print(p.exists());
    let body = p.readText() or fail "read fail";
    print(body);
    let p2 = base / "direct.txt";
    p2.writeText("ok-direct") or fail "direct write fail";
    let b2 = p2.readText() or fail "direct read fail";
    print(b2);
}}
"#,
        base = dir.display()
    );
    let _ = fs::remove_file(&log_path);
    let _ = fs::remove_file(dir.join("direct.txt"));
    let (code, stdout, stderr) = run_c_program_asan("e2e_path_file_defer", &src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["false", "true", "alpha", "beta", "ok-direct"]);
}

#[test]
fn e2e_inline_trait_dyn_dispatch_asan() {
    let src = r#"
pub trait Describable {
    fn describe() -> str;
}

class Alpha(pub let name: str) : Describable {
    pub fn describe() -> str {
        return "A:{name}";
    }
}

class Beta(pub let code: int) : Describable {
    pub fn describe() -> str {
        return "B:{code}";
    }
}

fn show(item: Describable) {
    print(item.describe());
}

fn main() {
    let a = new Alpha("one");
    let b = new Beta(42);
    show(a);
    show(b);
    let d: Describable = a;
    print(d.describe());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_inline_trait_dyn", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["A:one", "B:42", "A:one"]);
}

#[test]
fn e2e_array_sort_and_sorted_asan() {
    let src = r#"
fn main() {
    var nums: [int] = [5, 1, 4, 2, 3];
    let s = nums.sorted();
    print(nums[0]);
    print(s[0]);
    print(s[-1]);
    nums.sort();
    print("{nums[0]},{nums[1]},{nums[2]},{nums[3]},{nums[4]}");

    var words: [str] = ["pear", "apple", "fig"];
    let ws = words.sorted();
    print(ws.join(","));
    words.sort();
    print(words.join(","));
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_arr_sort_sorted", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        vec!["5", "1", "5", "1,2,3,4,5", "apple,fig,pear", "apple,fig,pear"]
    );

    let panic_src = r#"
fn mutateAlias(var xs: [int]) {
    xs.sort();
}

fn main() {
    var nums: [int] = [3, 1, 2];
    for x in nums {
        print(x);
        mutateAlias(var nums);
    }
}
"#;
    let (pcode, _pout, perr) = run_c_program_asan_inner("e2e_arr_sort_alias_panic", panic_src, false);
    assert_eq!(pcode, 101, "stderr: {perr}");
    assert!(perr.contains("cannot mutate"), "stderr: {perr}");
}

#[test]
fn e2e_named_eq_args_and_class_task_asan() {
    let src = r#"
class Task(
    pub let title: str,
    var minutes: int,
    var blockedBy: Task? = null,
) {
    pub fn label() -> str {
        let b = blockedBy or return "{title}:{minutes}";
        return "{title}:{minutes}<-{b.title}";
    }
}

fn main() {
    let t1 = new Task(minutes = 30, title = "Write");
    let t2 = new Task(title = "Review", minutes = 15, blockedBy = t1);
    print(t1.label());
    print(t2.label());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_named_eq_class_task", src);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["Write:30", "Review:15<-Write"]);
}

#[test]
fn e2e_user_demo_snippet_asan() {
    let src = r#"
import core.fs;
import core.io;
import core.toml;
import core.csv;
import core.json;

pub enum Status { Ready, Blocked, Done }

pub trait Summarizable {
    fn summary() -> str;
}

class Config(
    pub let appName: str,
    pub let maxMinutes: int = 480,
    pub let apiKey: str as "X-API-Key"
);

class RawTask(
    pub let title: str,
    pub let minutes: int
);

pub class Task(
    pub let title: str,
    var minutes: int,
    var blockedBy: Task? = null
) : Summarizable {
    var done: bool = false;

    pub fn isDone() -> bool {
        return done;
    }

    pub fn timeLeft() -> int {
        return minutes;
    }

    pub fn status() -> Status {
        if done { return .Done; }
        let blocker = blockedBy or return .Ready;
        if blocker.done { return .Ready; }
        return .Blocked;
    }

    pub fn summary() -> str {
        return "{title} ({minutes} min)";
    }

    pub var fn spend(amount: int, limit: int) -> int! {
        if !(0 < amount <= limit) {
            fail "Invalid amount: {amount}";
        }

        minutes -= amount;
        if minutes <= 0 {
            minutes = 0;
            done = true;
        }
        return minutes;
    }
}

fn sortByTime(var items: [Task]) {
    let n = items.len();

    for i in 0..n {
        var swapped = false;

        for j in 0..n - i - 1 {
            if items[j].timeLeft() > items[j + 1].timeLeft() {
                items.swap(j, j + 1);
                swapped = true;
            }
        }

        if !swapped {
            break;
        }
    }
}

fn printItem(item: Summarizable) {
    print("• {item.summary()}");
}

fn writeLog(path: Path, tasks: [Task]) -> ! {
    let file = openFile(path) or fail "Can't open {path}";
    defer file.close();

    for t in tasks {
        file.write("{t.title}: {t.status()}\n") or fail "Write error";
    }
}

fn main() {
    let dataDir = new Path("data");
    let cfgPath = dataDir / "config.toml";

    if !cfgPath.exists() {
        print("Config not found: {cfgPath}");
        return;
    }

    let cfg = toml.read<Config>(cfgPath) or err {
        print("Bad config: {err.message}");
        return;
    }

    let rows = csv.read<RawTask>("data/tasks.csv") or err {
        print("Bad CSV: {err.message}");
        return;
    }

    var tasks: [Task] = [];
    for r in rows {
        let cleanTitle = r.title.strip();
        if cleanTitle.len() > 0 {
            tasks.append(new Task(title = cleanTitle, minutes = r.minutes));
        }
    }

    if tasks.len() == 0 {
        print("Nothing to do");
        return;
    }

    sortByTime(var tasks);

    var shortest = tasks[0];
    let longest  = tasks[-1];
    let topTwo   = tasks[..2];
    print("{cfg.appName=}, {topTwo=}");

    for !shortest.isDone() {
        shortest.spend(15, cfg.maxMinutes) or err {
            print("Spend error: {err.message}");
            return;
        }
    }

    for t in tasks {
        printItem(t);
        switch t.status() {
            .Ready   -> print("  [GO] — {t.timeLeft()} min");
            .Blocked -> print("  [WAIT]");
            .Done    -> print("  [DONE]");
        }
    }

    print("Longest: {longest.title}");

    writeLog(dataDir / "run.log", tasks) or err {
        print("Log failed: {err.message}");
    }

    json.write(dataDir / "report.json", tasks, pretty = true) or err {
        print("JSON save failed: {err.message}");
    }
}
"#;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("e2e_user_demo_asan");
    let data_dir = dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(
        data_dir.join("config.toml"),
        "app_name = \"Focus\"\nmax_minutes = 60\nX-API-Key = \"secret-key\"\n",
    )
    .unwrap();
    fs::write(
        data_dir.join("tasks.csv"),
        "title,minutes\n  Write docs ,45\nFix bug,25\n   ,10\nShip release,60\n",
    )
    .unwrap();

    let ir = compile_to_c(src).unwrap_or_else(|e| panic!("user demo compile failed:\n{e}"));
    let bin_path = dir.join("prog");
    cunec::build_native_from_ir_sanitized(&ir, &bin_path, "asan")
        .unwrap_or_else(|e| panic!("user demo ASan build failed:\n{e}"));
    let out = Command::new(&bin_path)
        .current_dir(&dir)
        .env("ASAN_OPTIONS", "detect_leaks=1:halt_on_error=1")
        .output()
        .expect("failed to run user demo binary");
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("cfg.appName=\"Focus\""), "stdout:\n{stdout}");
    assert!(stdout.contains("topTwo=["), "stdout:\n{stdout}");
    assert!(stdout.contains("• Fix bug (0 min)"), "stdout:\n{stdout}");
    assert!(stdout.contains("[DONE]"), "stdout:\n{stdout}");
    assert!(stdout.contains("• Write docs (45 min)"), "stdout:\n{stdout}");
    assert!(stdout.contains("[GO] — 45 min"), "stdout:\n{stdout}");
    assert!(stdout.contains("Longest: Ship release"), "stdout:\n{stdout}");

    let run_log = fs::read_to_string(data_dir.join("run.log")).expect("missing run.log");
    assert!(run_log.contains("Fix bug: Done"), "run.log:\n{run_log}");
    assert!(run_log.contains("Write docs: Ready"), "run.log:\n{run_log}");
    assert!(run_log.contains("Ship release: Ready"), "run.log:\n{run_log}");

    let report = fs::read_to_string(data_dir.join("report.json")).expect("missing report.json");
    assert!(report.contains('\n'), "report.json not prettified:\n{report}");
    assert!(report.contains("\"title\": \"Fix bug\""), "report.json:\n{report}");
    assert!(report.contains("\"title\": \"Write docs\""), "report.json:\n{report}");
    assert!(report.contains("\"title\": \"Ship release\""), "report.json:\n{report}");
    assert!(!report.contains("\"done\""), "private field leaked:\n{report}");
}

#[test]
fn e2e_opt_class_field_reassign_link_asan() {
    let src = r#"
class Node(
    pub let name: str,
    pub var next: Node? = null
) {
    pub fn nextName() -> str {
        let n = next or return "none";
        return n.name;
    }

    pub var fn setNext(n: Node?) {
        next = n;
    }
}

fn main() {
    var a = new Node("a");
    var b = new Node("b");
    var c = new Node("c");

    // Reassign T? field to non-null, another node, then null.
    a.next = b;
    print("1:{a.nextName()}");
    a.next = c;
    print("2:{a.nextName()}");
    a.next = null;
    print("3:{a.nextName()}");

    // Implicit self. reassignment inside var fn (non-null and null).
    a.setNext(b);
    print("4:{a.nextName()}");
    a.setNext(null);
    print("5:{a.nextName()}");

    // Form a cycle via T? field reassignment, verify links, break, and leave another cycle for sweep/shutdown.
    a.next = b;
    b.next = a;
    print("6:{a.nextName()},{b.nextName()}");
    a.next = null;
    print("7:{a.nextName()},{b.nextName()}");

    // Leave a 2-node cycle rooted only in each other inside a block.
    if true {
        var x = new Node("x");
        var y = new Node("y");
        x.next = y;
        y.next = x;
        print("8:{x.nextName()},{y.nextName()}");
    }

    // Also construct directly with Some(node) in header.
    let d = new Node("d", c);
    print("9:{d.nextName()}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_opt_class_field_reassign_link_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "1:b\n2:c\n3:none\n4:b\n5:none\n6:b,a\n7:none,a\n8:y,x\n9:c"
    );
}

#[test]
fn e2e_trait_local_retain_release_asan() {
    let src = r#"
trait Describable {
    fn describe() -> str;
}

class Dog(pub let name: str) : Describable {
    pub fn describe() -> str {
        return "dog:{name}";
    }
}

class Cat(pub let name: str) : Describable {
    pub fn describe() -> str {
        return "cat:{name}";
    }
}

fn makeDog(name: str) -> Describable {
    let d = new Dog(name);
    return d;
}

fn makeCat(name: str) -> Describable {
    return new Cat(name);
}

fn tryPet(ok: bool) -> Describable! {
    if !ok {
        fail "no pet";
    }
    let d = new Dog("Rex");
    return d;
}

fn main() {
    var d: Describable = makeDog("Buddy");
    print("1:{d.describe()}");

    // Trait local outlives the inner block where the concrete class local is dropped.
    if true {
        let tmp = new Cat("Mittens");
        d = tmp;
    }
    print("2:{d.describe()}");

    // Self-assignment must retain before releasing.
    d = d;
    print("3:{d.describe()}");

    // Rebind from another trait local.
    let d2: Describable = d;
    d = makeCat("Luna");
    print("4:{d.describe()},{d2.describe()}");

    // Fallible return of trait.
    let p = tryPet(true) or err {
        print("unexpected:{err.message}");
        return;
    };
    print("5:{p.describe()}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_trait_local_retain_release_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "1:dog:Buddy\n2:cat:Mittens\n3:cat:Mittens\n4:cat:Luna,cat:Mittens\n5:dog:Rex"
    );
}

#[test]
fn e2e_set_operations_and_ref_semantics_asan() {
    let src = r#"
fn main() {
    var nums: {int} = {1, 2, 2, 3};
    print("len1:{nums.len()}");
    nums.add(4);
    nums.add(2);
    print("len2:{nums.len()}");
    print("has3:{nums.contains(3)}");
    print("in4:{4 in nums}");
    print("in9:{9 in nums}");
    print("notin9:{!(9 in nums)}");
    let rm1 = nums.remove(2);
    let rm2 = nums.remove(99);
    print("rm:{rm1},{rm2},{nums.len()}");

    // Reference semantics (no CoW): mutating alias mutates original.
    let alias = nums;
    alias.add(42);
    print("alias:{nums.contains(42)},{42 in nums},{nums.len()},{alias.len()}");

    // Empty typed sets.
    var emptyInts: {int} = {};
    emptyInts.add(7);
    print("eint:{emptyInts.len()},{7 in emptyInts}");

    var tags: {str} = {"alpha", "beta", "alpha"};
    print("slen1:{tags.len()}");
    tags.add("gamma");
    let salias = tags;
    salias.add("delta");
    let shas = tags.contains("delta");
    let bin = "beta" in tags;
    let zin = "zeta" in tags;
    print("shas:{shas},{bin},{zin}");
    let srm = tags.remove("alpha");
    print("srm:{srm},{tags.len()}");

    var emptyStrs: {str} = {};
    emptyStrs.add("ok");
    let okin = "ok" in emptyStrs;
    print("estr:{emptyStrs.len()},{okin}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_set_operations_and_ref_semantics_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "len1:3\nlen2:4\nhas3:true\nin4:true\nin9:false\nnotin9:true\nrm:true,false,3\nalias:true,true,4,4\neint:1,true\nslen1:2\nshas:true,true,false\nsrm:true,3\nestr:1,true"
    );
}

#[test]
fn e2e_chained_cmp_caches_middle_operand_asan() {
    let src = r#"
class Counter(pub var n: int) {
    pub var fn bump(val: int) -> int {
        n += 1;
        return val;
    }
}

fn main() {
    var c = new Counter(0);

    let r1 = 0 < c.bump(5) <= 10;
    print("r1:{r1},n:{c.n}");

    let r2 = 0 < c.bump(20) <= 30;
    print("r2:{r2},n:{c.n}");

    let r3 = 0 < c.bump(20) <= 10;
    print("r3:{r3},n:{c.n}");

    let r4 = 0 < c.bump(5) <= c.bump(8) < 10;
    print("r4:{r4},n:{c.n}");

    // Short-circuit: c.bump(99) must NOT be called.
    let r5 = 10 < c.bump(5) <= c.bump(99);
    print("r5:{r5},n:{c.n}");

    // Mixed chained comparison with `in`.
    let allowed: {int} = {5, 6};
    let r6 = 0 < c.bump(5) in allowed;
    print("r6:{r6},n:{c.n}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_chained_cmp_caches_middle_operand_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "r1:true,n:1\nr2:true,n:2\nr3:false,n:3\nr4:true,n:5\nr5:false,n:6\nr6:true,n:7"
    );
}

#[test]
fn e2e_set_iter_reassign_and_alias_panic_asan() {
    let src_ok = r#"
fn earlyFind(s: {int}, target: int) -> bool {
    for x in s {
        if x == target {
            return true;
        }
    }
    return false;
}

fn main() {
    var nums: {int} = {10, 20, 30};
    var sum = 0;
    for x in nums {
        sum += x;
    }
    print("sum:{sum}");
    print("found:{earlyFind(nums, 20)},miss:{earlyFind(nums, 99)}");

    // Reassignment frees old handle cleanly under LSan.
    nums = {1, 2};
    let other: {int} = {100, 200};
    nums = other;
    nums = nums;
    print("after_reassign:{nums.len()},{100 in nums}");

    var tags: {str} = {"a", "b", "c"};
    var count = 0;
    for t in tags {
        count += t.len();
        if count == 2 {
            break;
        }
    }
    print("str_count:{count}");
    tags = {"x", "y"};
    print("tags_len:{tags.len()}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_set_iter_reassign_and_alias_panic_asan_ok", src_ok);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "sum:60\nfound:true,miss:false\nafter_reassign:2,true\nstr_count:2\ntags_len:2"
    );

    let src_panic = r#"
fn main() {
    var s: {int} = {1, 2, 3};
    let alias = s;
    for x in s {
        alias.add(99);
        print(x);
    }
}
"#;
    let (code, _stdout, stderr) = run_c_program_asan("e2e_set_iter_reassign_and_alias_panic_asan_panic", src_panic);
    assert_ne!(code, 0, "expected panic when mutating set alias during iteration");
    assert!(
        stderr.contains("cannot mutate collection while iterating"),
        "unexpected stderr:\n{stderr}"
    );
}

#[test]
fn e2e_float_set_operations_and_ref_semantics_asan() {
    let src = r#"
fn main() {
    var nums: {float} = {1.5, 2.0, 2.0, -0.0};
    print("len1:{nums.len()}");
    print("has0:{nums.contains(0.0)}");
    print("hasm0:{nums.contains(-0.0)}");
    nums.add(4.25);
    nums.add(2.0);
    print("len2:{nums.len()}");
    print("in4:{4.25 in nums}");
    print("in9:{9.0 in nums}");
    let rm1 = nums.remove(2.0);
    let rm2 = nums.remove(99.0);
    print("rm:{rm1},{rm2},{nums.len()}");

    let alias = nums;
    alias.add(42.0);
    print("alias:{nums.contains(42.0)},{42.0 in nums},{nums.len()},{alias.len()}");

    var sum = 0.0;
    var count = 0;
    for x in nums {
        sum += x;
        count += 1;
    }
    print("iter:{count},{sum > 40.0}");

    var empty: {float} = {};
    empty.add(7.5);
    print("empty:{empty.len()},{7.5 in empty}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_float_set_operations_and_ref_semantics_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    // nums starts as {1.5, 2.0, -0.0} but -0.0 normalized to 0.0 => len 3
    // after add 4.25, add 2.0 => {1.5,2.0,0.0,4.25} len 4
    // remove 2.0 => true, remove 99.0 => false, len 3
    // alias add 42.0 => len 4
    // iter sum 0.0+1.5+4.25+42.0 = 47.75 > 40.0
    assert_eq!(
        stdout.trim(),
        "len1:3\nhas0:true\nhasm0:true\nlen2:4\nin4:true\nin9:false\nrm:true,false,3\nalias:true,true,4,4\niter:4,true\nempty:1,true"
    );
}

#[test]
fn e2e_class_set_identity_and_gc_asan() {
    let src = r#"
class Tag(pub let id: int) {}

fn main() {
    let base = gc.live();

    // literal with fresh class objects
    var tags: {Tag} = {new Tag(1), new Tag(2)};
    print("len1:{tags.len()}");

    // identity: different object with same id is NOT contained
    let probe = new Tag(1);
    print("probe_in:{tags.contains(probe)}");

    // add borrowed ref (ident) and alias semantics
    let t3 = new Tag(3);
    tags.add(t3);
    print("len2:{tags.len()},{tags.contains(t3)}");
    var alias = tags;
    let t4 = new Tag(4);
    alias.add(t4);
    print("alias:{tags.contains(t4)},{tags.len()},{alias.len()}");

    // remove by identity
    let rm1 = tags.remove(t3);
    let rm2 = tags.remove(new Tag(4)); // different object, same id
    print("rm:{rm1},{rm2},{tags.len()}");

    // iteration
    var sum = 0;
    var n = 0;
    for t in tags {
        sum += t.id;
        n += 1;
    }
    print("iter:{n},{sum}");

    // cleanup / no leaks: drop refs and let set be collected
    tags = {};
    alias = {};
    print("ok:true");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_class_set_identity_and_gc_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert_eq!(lines[0], "len1:2");
    assert_eq!(lines[1], "probe_in:false");
    assert_eq!(lines[2], "len2:3,true");
    assert_eq!(lines[3], "alias:true,4,4");
    assert_eq!(lines[4], "rm:true,false,3");
    assert_eq!(lines[5], "iter:3,7"); // remaining: Tag(1),Tag(2),Tag(4) sum 7
    assert_eq!(lines[6], "ok:true");
}

#[test]
fn e2e_class_set_gc_clears_after_scope_asan() {
    let src = r#"
class Tag(pub let id: int) {}

fn makeAndDrop(base: int) -> int {
    var tags: {Tag} = {new Tag(1), new Tag(2)};
    let t = new Tag(3);
    tags.add(t);
    tags.remove(t);
    let alias = tags;
    alias.add(new Tag(4));
    // all locals (tags, alias, t) released at function end
    return gc.live();
}

fn main() {
    let base = gc.live();
    let mid = makeAndDrop(base);
    // after function returns, temp/live objects from makeAndDrop should be released
    gc.sweep();
    let after = gc.live();
    print("base:{base}");
    print("after_le_mid:{after <= mid}");
    print("after_eq_base:{after == base}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_class_set_gc_clears_after_scope_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    let lines: Vec<&str> = stdout.trim().lines().collect();
    // base is some int; after scope+ sweep should be <= mid and == base
    assert!(lines[1].ends_with("true"), "stdout:\n{stdout}");
    assert!(lines[2].ends_with("true"), "stdout:\n{stdout}");
}

#[test]
fn sema_rejects_unsupported_set_element_types() {
    let err1 = compile_to_c("fn main() { let s = {true, false}; }").unwrap_err();
    assert!(err1.to_lowercase().contains("set element type") || err1.to_lowercase().contains("unsupported"), "unexpected err1:\n{err1}");

    let err2 = compile_to_c("fn main() { let s: {bool} = {}; }").unwrap_err();
    assert!(err2.to_lowercase().contains("set element type") || err2.to_lowercase().contains("unsupported"), "unexpected err2:\n{err2}");

    let err3 = compile_to_c("fn main() { let s: {[int]} = {}; }").unwrap_err();
    assert!(err3.to_lowercase().contains("set element type") || err3.to_lowercase().contains("unsupported"), "unexpected err3:\n{err3}");
}

#[test]
fn e2e_map_iter_and_alias_panic_asan() {
    let src_ok = r#"
fn findKey(m: Map<str, int>, target: str) -> bool {
    for k in m {
        if k == target {
            return true;
        }
    }
    return false;
}

fn main() {
    var m: Map<str, int> = Map.new();
    m.set("a", 1);
    m.set("b", 2);
    m.set("c", 3);
    var total = 0;
    for k in m {
        total += m.get(k) or 0;
    }
    print("str_map_total:{total}");
    print("found:{findKey(m, "b")},miss:{findKey(m, "z")}");
    var m2: Map<str, int> = Map.new();
    m2.set("x", 10);
    m = m2;
    m = m;
    print("m_len:{m.len()}");

    var im: Map<int, int> = Map.new();
    im.set(1, 10);
    im.set(2, 20);
    var itotal = 0;
    for k in im {
        itotal += im.get(k) or 0;
    }
    print("int_map_total:{itotal}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_map_iter_and_alias_panic_asan_ok", src_ok);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "str_map_total:6\nfound:true,miss:false\nm_len:1\nint_map_total:30"
    );

    let src_panic = r#"
fn main() {
    var m: Map<str, int> = Map.new();
    m.set("a", 1);
    m.set("b", 2);
    let alias = m;
    for k in m {
        alias.set("c", 3);
        print(k);
    }
}
"#;
    let (code, _stdout, stderr) = run_c_program_asan("e2e_map_iter_and_alias_panic_asan_panic", src_panic);
    assert_ne!(code, 0, "expected panic when mutating map alias during iteration");
    assert!(
        stderr.contains("cannot mutate collection while iterating"),
        "unexpected stderr:\n{stderr}"
    );
}

#[test]
fn e2e_map_literal_and_type_syntax_asan() {
    let src = r#"
fn main() {
    let scores: [str: int] = ["alice": 10, "bob": 20,];
    print("len:{scores.len()} alice:{scores.get("alice") or 0} bob:{scores.get("bob") or 0} z:{scores.get("z") or -1}");
    var im: [int: str] = [1: "one", 2: "two"];
    im.set(3, "three");
    print("im:{im.len()} k1:{im.get(1) or "?"} k3:{im.get(3) or "?"}");
    let empty: [str: int] = [:];
    print("empty:{empty.len()} has:{empty.has("x")}");
    let inferred = ["k": 7];
    print("inf:{inferred.get("k") or 0}");
    var total = 0;
    for k in scores {
        total += scores.get(k) or 0;
    }
    print("total:{total}");
    var alias = scores;
    alias.set("alice", 99);
    print("alias:{scores.get("alice") or 0}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_map_literal_and_type_syntax_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "len:2 alice:10 bob:20 z:-1\nim:3 k1:one k3:three\nempty:0 has:false\ninf:7\ntotal:30\nalias:99"
    );
}

#[test]
fn e2e_drop_unlinks_child_eagerly_asan() {
    let src = r#"
class Child(pub var id: int);
class ImmChild(pub let id: int);
class Parent(pub var direct: Child, pub var opt: Child? = null, pub var imm: ImmChild? = null);

fn main() {
    let before = gc.live();
    if true {
        var p = new Parent(new Child(1), new Child(2), new ImmChild(9));
        print("inside:{gc.live() - before}");
        p.opt = null;
        print("after_null:{gc.live() - before}");
        p.opt = new Child(3);
        print("after_reopt:{gc.live() - before}");
        p.imm = null;
        p.imm = new ImmChild(10);
    }
    // Without calling gc.sweep(), parent and both children must be eagerly freed!
    print("after_scope:{gc.live() - before}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_drop_unlinks_child_eagerly_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "inside:3\nafter_null:2\nafter_reopt:3\nafter_scope:0"
    );
}

#[test]
fn e2e_opt_trait_asan() {
    let src = r#"
pub trait Label {
    fn label() -> str;
}

class Tag(pub let name: str) : Label {
    pub fn label() -> str {
        return "tag:{name}";
    }
}

fn maybeTag(flag: bool) -> Label? {
    if flag {
        return new Tag("ok");
    }
    return null;
}

fn main() {
    let a: Label? = null;
    let b: Label? = new Tag("hi");
    var c: Label? = maybeTag(true);
    let d: Label? = maybeTag(false);

    let la = a or return;
    print(la.label());
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_opt_trait_asan_null_return", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "");

    let src2 = r#"
pub trait Label {
    fn label() -> str;
}

class Tag(pub let name: str) : Label {
    pub fn label() -> str {
        return "tag:{name}";
    }
}

fn maybeTag(flag: bool) -> Label? {
    if flag {
        return new Tag("ok");
    }
    return null;
}

fn unwrapLabel(x: Label?) -> str {
    let l = x or return "none";
    return l.label();
}

fn main() {
    let a: Label? = null;
    let b: Label? = new Tag("hi");
    print(unwrapLabel(a));
    print(unwrapLabel(b));
    print(unwrapLabel(maybeTag(true)));
    print(unwrapLabel(maybeTag(false)));
    var c: Label? = maybeTag(true);
    c = null;
    print(unwrapLabel(c));
    c = new Tag("re");
    print(unwrapLabel(c));
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_opt_trait_asan", src2);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "none\ntag:hi\ntag:ok\nnone\nnone\ntag:re"
    );
}

#[test]
fn e2e_opt_trait_fallible_return_asan() {
    let src = r#"
pub trait Label {
    fn label() -> str;
}

class Tag(pub let name: str) : Label {
    pub fn label() -> str {
        return "tag:{name}";
    }
}

fn passOpt(x: Label?) -> Label?! {
    return x;
}

fn makeOpt(flag: bool) -> Label?! {
    if flag {
        let t = new Tag("owned");
        return t;
    }
    return null;
}

fn main() -> ! {
    let before = gc.live();
    if true {
        let a: Label? = new Tag("a");
        let r = passOpt(a) or fail "passOpt failed";
        let u = r or fail "none";
        print("pass:{u.label()}");
        let m = makeOpt(true) or fail "makeOpt failed";
        let mu = m or fail "none2";
        print("make:{mu.label()}");
        let n = passOpt(null) or fail "null failed";
        let nu = n or new Tag("fallback");
        print("null:{nu.label()}");
        let f = makeOpt(false) or fail "false failed";
        print("false_null:{f == null}");
    }
    print("freed:{gc.live() - before}");
    return;
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_opt_trait_fallible_return_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "pass:tag:a\nmake:tag:owned\nnull:tag:fallback\nfalse_null:true\nfreed:0"
    );
}

#[test]
fn e2e_str_pool_loop_flat_asan() {
    let src = r#"
fn main() {
    var i = 0;
    for i < 50000 {
        print("iter-{i}");
        i += 1;
    }
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_str_pool_loop_flat_asan", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 50000);
    assert_eq!(lines[0], "iter-0");
    assert_eq!(lines[49999], "iter-49999");
}

#[test]
fn e2e_lambdas_filter_map_foreach_asan() {
    let src = r#"
class Item(pub let name: str, pub let score: int);

fn main() {
    let nums = [1, 2, 3, 4, 5, 6];
    let min = 2;
    let big = nums.filter(x => x > min);
    print("big:{big.len()},{big[0]},{big[-1]}");

    let doubled = big.map(x => x * 2);
    print("doubled:{doubled[0]},{doubled[-1]}");

    var sum = 0;
    nums.filter(x => x > 1).map(x => x * 10).forEach(x => {
        sum += x;
    });
    print("chain_sum:{sum}");

    let fnFiltered = nums.filter(fn(x: int) -> bool {
        if x == 3 { return false; }
        return x >= 2;
    });
    print("fn_filt:{fnFiltered.len()}");

    // Nested lambda shadowing.
    let grid = [[1, 2, 3], [4, 5, 6]];
    var flat = 0;
    grid.map(row => row.filter(x => x % 2 == 0)).forEach(row => {
        row.forEach(x => { flat += x; });
    });
    print("nested:{flat}");

    // Temporary array literal receiver cleanup.
    var litSum = 0;
    ([10, 20, 30]).filter(x => x >= 20).forEach(x => { litSum += x; });
    print("lit:{litSum}");

    // Class elements with RC retain/release under ASan/LSan.
    let before = gc.live();
    if true {
        let items = [new Item("a", 1), new Item("b", 5), new Item("c", 9)];
        let high = items.filter(it => it.score >= 5);
        let names = high.map(it => it.name);
        print("items:{high.len()},{names.join(",")}");
        let kept = high.map(fn(it: Item) -> Item {
            return it;
        });
        print("kept:{kept.len()},{kept[0].name},{kept[-1].name}");
    }
    print("leaked_objs:{gc.live() - before}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_lambdas_filter_map_foreach_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "big:4,3,6\ndoubled:6,12\nchain_sum:200\nfn_filt:4\nnested:12\nlit:50\nitems:2,b,c\nkept:2,b,c\nleaked_objs:0"
    );
}

#[test]
fn sema_forbids_invalid_lambdas_and_set_mutations() {
    // Direct mutation inside .forEach lambda must fail sema.
    let src_mut = r#"
fn main() {
    var nums = [1, 2, 3];
    nums.forEach(x => { nums.append(x); });
}
"#;
    let err = compile_to_c(src_mut).unwrap_err();
    assert!(err.contains("mutate collection"), "got:\n{err}");

    // Direct mutation inside `for x in set` must fail sema.
    let src_set_mut = r#"
fn main() {
    var s: {int} = {1, 2};
    for x in s {
        s.add(x);
    }
}
"#;
    let err = compile_to_c(src_set_mut).unwrap_err();
    assert!(err.contains("mutate collection"), "got:\n{err}");

    // Wrong element type in `in` check must fail sema.
    let src_set_in = r#"
fn main() {
    let s: {int} = {1, 2};
    let b = "a" in s;
    print(b);
}
"#;
    let err = compile_to_c(src_set_in).unwrap_err();
    assert!(err.contains("'in' type mismatch"), "got:\n{err}");

    // Non-bool filter predicate must fail sema.
    let src_filter = r#"
fn main() {
    let nums = [1, 2, 3];
    let bad = nums.filter(x => x + 1);
    print(bad.len());
}
"#;
    let err = compile_to_c(src_filter).unwrap_err();
    assert!(err.contains("'.filter' predicate must return bool"), "got:\n{err}");

    // Untyped standalone lambda must fail sema.
    let src_free = r#"
fn main() {
    let f = x => x + 1;
}
"#;
    let err = compile_to_c(src_free).unwrap_err();
    assert!(err.contains("cannot infer lambda parameter type"), "got:\n{err}");

    // `fail` inside lambda must fail sema.
    let src_fail = r#"
fn foo() -> ! {
    let nums = [1, 2];
    nums.forEach(x => { fail "nope"; });
}
"#;
    let err = compile_to_c(src_fail).unwrap_err();
    assert!(err.contains("'fail' is only allowed"), "got:\n{err}");
}

#[test]
fn e2e_trait_bounds_on_generics_asan() {
    let src = r#"
pub trait Describe {
    fn describe() -> str;
}

pub trait Tagged {
    fn tag() -> str;
}

class Point(pub let x: int, pub let y: int) : Describe, Tagged {
    pub fn describe() -> str {
        return "point({x},{y})";
    }
    pub fn tag() -> str {
        return "P";
    }
}

class Ring(pub let size: int);

impl Describe for Ring {
    pub fn describe() -> str {
        return "ring({size})";
    }
}

fn show<T: Describe>(v: T) -> str {
    return "<{v.describe()}>";
}

fn label<T: Describe + Tagged>(v: T) -> str {
    return "{v.tag()}:{v.describe()}";
}

fn main() {
    let p = new Point(1, 2);
    let r = new Ring(3);
    print(show<Point>(p));
    print(show<Ring>(r));
    print(label<Point>(p));
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_trait_bounds_on_generics_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "<point(1,2)>\n<ring(3)>\nP:point(1,2)");
}

#[test]
fn generic_trait_bounds_are_enforced() {
    let src = r#"
pub trait Named {
    fn name() -> str;
}

class A(pub let n: str);

impl Named for A {
    pub fn name() -> str {
        return n;
    }
}

fn show<T: Named>(x: T) -> str {
    return x.name();
}

fn main() {
    print(show<A>(new A("ok")));
    print(show<int>(5));
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("does not implement trait 'Named'"), "got:\n{err}");
    assert!(err.contains("type argument 'int'"), "got:\n{err}");
    assert!(err.contains("^"), "expected caret diagnostic:\n{err}");

    // Class that has a method with the same name but does not implement the trait.
    let src2 = r#"
pub trait Named {
    fn name() -> str;
}

class B(pub let n: str) {
    pub fn name() -> str {
        return n;
    }
}

fn show<T: Named>(x: T) -> str {
    return x.name();
}

fn main() {
    print(show<B>(new B("no")));
}
"#;
    let err2 = compile_to_c(src2).unwrap_err();
    assert!(err2.contains("does not implement trait 'Named'"), "got:\n{err2}");

    // Unknown trait in a bound is rejected even if the function is never instantiated.
    let src3 = r#"
fn ident<T: NoSuchTrait>(x: T) -> T {
    return x;
}
fn main() {}
"#;
    let err3 = compile_to_c(src3).unwrap_err();
    assert!(err3.contains("unknown trait 'NoSuchTrait'"), "got:\n{err3}");
}

#[test]
fn e2e_cycle_owning_array_released_on_sweep_asan() {
    let src = r#"
class Node(pub let id: int) {
    pub var children: [Node] = [];
}
fn makeCycle() {
    var a = new Node(1);
    var b = new Node(2);
    a.children = [b];
    b.children = [a];
}
fn main() {
    let before = gc.live();
    makeCycle();
    gc.sweep();
    print(gc.live() - before);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_cycle_array", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "0", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_cycle_external_child_not_leaked_asan() {
    let src = r#"
class Child(pub let id: int);
class Node(pub let id: int, pub var child: Child?) {
    pub var peer: Node? = null;
}
fn main() {
    let before = gc.live();
    if true {
        var keep = new Child(7);
        var a = new Node(1, keep);
        var b = new Node(2, null);
        a.peer = b;
        b.peer = a;
        print(keep.id);
    }
    gc.sweep();
    print(gc.live() - before);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_cycle_ext_child", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "7\n0", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_heap_slot_churn_and_live_count_asan() {
    let src = r#"
class Item(pub let id: int);
fn main() {
    let before = gc.live();
    var i = 0;
    for i in 0..20000 {
        let x = new Item(i);
        if x.id % 2 == 0 {
            continue;
        }
    }
    gc.sweep();
    print(gc.live() - before);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_heap_churn", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "0", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn sema_rejects_unsupported_map_types() {
    let src = r#"
class A(pub let v: int);
fn main() {
    var m: Map<str, A> = Map.new();
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("unsupported Map value type"), "got:\n{err}");

    let src2 = r#"
fn main() {
    var m: Map<bool, int> = Map.new();
}
"#;
    let err2 = compile_to_c(src2).unwrap_err();
    assert!(err2.contains("unsupported Map key type"), "got:\n{err2}");

    let src3 = r#"
class A(pub let v: int);
fn main() {
    let m = ["k": new A(1)];
}
"#;
    let err3 = compile_to_c(src3).unwrap_err();
    assert!(err3.contains("unsupported Map value type"), "got:\n{err3}");
}

#[test]
fn e2e_io_read_line_from_stdin_asan() {
    let src = r#"
import core.io;

fn main() {
    var lines = 0;
    for true {
        let line = io.readLine() or break;
        lines += 1;
        print("[{lines}] {line}");
    }
    print("done:{lines}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan_stdin("e2e_io_read_line", src, "alpha\nbeta gamma\n\nlast\n");
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "[1] alpha\n[2] beta gamma\n[3] \n[4] last\ndone:4");
}

#[test]
fn sema_rejects_break_outside_loop() {
    let src = r#"
fn main() {
    break;
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("only allowed inside a loop"), "got:\n{err}");

    let src2 = r#"
fn main() {
    let o: int? = null;
    let v = o or break;
}
"#;
    let err2 = compile_to_c(src2).unwrap_err();
    assert!(err2.contains("only allowed inside a loop"), "got:\n{err2}");
}

#[test]
fn e2e_or_continue_and_break_in_loop_asan() {
    let src = r#"
fn maybe(x: int) -> int? {
    if x % 2 == 0 { return null; }
    return x;
}
fn main() {
    var sum = 0;
    for i in 0..10 {
        let v = maybe(i) or continue;
        sum += v;
        if sum > 10 { break; }
    }
    print(sum);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_or_loop", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "16");
}

#[test]
fn e2e_read_line_with_number_conversions_asan() {
    let src = r#"
import core.io;

fn main() {
    var sum = 0;
    var count = 0;
    for true {
        let line = io.readLine() or break;
        let n = parseInt(line) or err e {
            print("skip '{line}': {e.message}");
            continue;
        };
        sum += n;
        count += 1;
    }
    let f = parseFloat("2.5") or 0.0;
    print("count={count} sum={sum} f={f}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan_stdin("e2e_read_line_convert", src, "10\n20\nnope\n5\n");
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "skip 'nope': invalid integer\ncount=3 sum=35 f=2.5");
}

#[test]
fn e2e_python_like_conversions_asan() {
    let src = r#"
import core.io;

fn main() {
    let line = io.readLine() or "";
    let n = int(line) or err e {
        print("bad: {e.message}");
        return;
    };
    let f = float("2.5") or 0.0;
    let t = int(3.7);
    let w = float(4);
    print("n={n} f={f} t={t} w={w}");
    print(str(42) + "|" + str(true) + "|" + str([1, 2]));
}
"#;
    let (code, stdout, stderr) = run_c_program_asan_stdin("e2e_py_conv", src, " 41 \n");
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "n=41 f=2.5 t=3 w=4\n42|true|[1, 2]");

    let (code2, stdout2, stderr2) = run_c_program_asan_stdin("e2e_py_conv_bad", src, "abc\n");
    assert_eq!(code2, 0, "stdout:\n{stdout2}\nstderr:\n{stderr2}");
    assert_eq!(stdout2.trim(), "bad: invalid integer");
}

#[test]
fn sema_rejects_bad_conversion_arguments() {
    let src = r#"
fn main() {
    let n = parseInt(42) or 0;
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("parseInt expects a str"), "got:\n{err}");

    let src2 = r#"
fn main() {
    let b = int(true) or 0;
}
"#;
    let err2 = compile_to_c(src2).unwrap_err();
    assert!(err2.contains("int expects str, int or float"), "got:\n{err2}");
}

#[test]
fn gc_builtins_are_test_only() {
    let src = r#"
fn main() {
    print(gc.live());
    gc.sweep();
}
"#;
    let err = cunec::compile_to_llvm_ir(src).unwrap_err();
    assert!(err.contains("undefined identifier 'gc'"), "got:\n{err}");
    assert!(compile_to_c(src).is_ok());
}

#[test]
fn e2e_try_operator_propagates_errors_asan() {
    let src = r#"
fn parsePos(s: str) -> int! {
    let n = int(s)?;
    if n <= 0 { fail "not positive"; }
    return n;
}
fn sum(a: str, b: str) -> int! {
    let x = parsePos(a)?;
    let y = parsePos(b)?;
    return x + y;
}
fn main() -> ! {
    print(sum("2", "3")?);
    print(sum("-1", "3") or -1);
    print(sum("x", "3") or -1);
    let n = int("41")?;
    print(n);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_try_fallible", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "5\n-1\n-1\n41");

    // Propagated error escapes main -> ! with the original message.
    let src_fail = r#"
fn parsePos(s: str) -> int! {
    let n = int(s)?;
    if n <= 0 { fail "not positive"; }
    return n;
}
fn main() -> ! {
    let n = parsePos("-1")?;
    print(n);
}
"#;
    let (code2, stdout2, stderr2) = run_c_program_asan("e2e_try_fail_main", src_fail);
    assert_eq!(code2, 1, "stdout:\n{stdout2}\nstderr:\n{stderr2}");
    assert!(stderr2.contains("not positive"), "stderr:\n{stderr2}");
}

#[test]
fn e2e_try_operator_propagates_optional_asan() {
    let src = r#"
fn lookup(m: [str: int], k: str) -> int? {
    let v = m.get(k)?;
    return v * 2;
}
fn main() {
    let m = ["a": 5, "b": 0];
    print(lookup(m, "a") or -1);
    print(lookup(m, "b") or -1);
    print(lookup(m, "z") or -1);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_try_optional", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "10\n0\n-1");
}

#[test]
fn sema_rejects_misused_try_operator() {
    let src = r#"
fn main() {
    let n = int("5")?;
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(
        err.contains("'?' on a fallible expression requires the enclosing function to return '!' or 'T!'"),
        "got:\n{err}"
    );

    let src2 = r#"
fn f(m: [str: int]) -> int! {
    let v = m.get("a")?;
    return v;
}
fn main() {}
"#;
    let err2 = compile_to_c(src2).unwrap_err();
    assert!(
        err2.contains("'?' on an optional expression requires the enclosing function to return 'T?'"),
        "got:\n{err2}"
    );

    let src3 = r#"
fn main() {
    let x = 5?;
}
"#;
    let err3 = compile_to_c(src3).unwrap_err();
    assert!(
        err3.contains("'?' can only be applied to a fallible 'T!' or optional 'T?' expression, got Int"),
        "got:\n{err3}"
    );
}

#[test]
fn e2e_first_class_closures_asan() {
    let src = r#"
class Box(pub var v: int) {
    pub fn makeAdder() -> fn(int) -> int {
        return (x: int) => x + self.v;
    }
    pub fn makeReader() -> fn() -> int {
        return () => self.v * 2;
    }
}

class Runner(
    pub let name: str,
    pub var cb: fn(int) -> int,
) {
    pub fn run(x: int) -> int {
        return self.cb(x);
    }
}

fn apply(f: fn(int) -> int, x: int) -> int {
    return f(x);
}

fn makeAdder(n: int) -> fn(int) -> int {
    return (x: int) => x + n;
}

fn makeNested(a: int) -> fn(int) -> fn(int) -> int {
    return (b: int) => (c: int) => a + b + c;
}

fn sumClosure(nums: [int]) -> fn() -> int {
    return () => {
        var total = 0;
        for n in nums {
            total += n;
        }
        return total;
    };
}

fn main() {
    let inc = (x: int) => x + 1;
    print(inc(5));
    print(apply((x: int) => x * 2, 7));

    let add10 = makeAdder(10);
    print(add10(32));

    let mul = fn(a: int, b: int) -> int { return a * b; };
    print(mul(6, 7));

    let b = new Box(5);
    let f = b.makeAdder();
    print(f(3));
    let r = b.makeReader();
    print(r());

    var run = new Runner("r", (x: int) => x + 100);
    print(run.run(5));
    run.cb = (x: int) => x * 3;
    print(run.run(5));

    print(makeNested(1)(2)(3));
    let data = [1, 2, 3, 4];
    let s = sumClosure(data);
    print(s());

    let g = makeCounterLike();
    print(g(1));
}

fn makeCounterLike() -> fn(int) -> int {
    let base = 10;
    return (x: int) => x + base;
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_closures", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    let expected = "6\n14\n42\n42\n8\n10\n105\n15\n6\n10\n11";
    assert_eq!(stdout.trim(), expected);
}

#[test]
fn e2e_closures_capture_and_hof_callbacks_asan() {
    let src = r#"
class Node(pub let v: int) {}
class Item(pub let name: str, pub let v: int) {}

fn makeOpt(flag: bool) -> fn() -> int {
    var n: Node? = null;
    if flag {
        n = new Node(7);
    }
    return () => {
        let x = n or new Node(0);
        return x.v;
    };
}

fn makeMapClosure() -> fn(str) -> int {
    let m = ["a": 1, "b": 2];
    return (k: str) => m.get(k) or 0;
}

fn makeSetClosure() -> fn(int) -> bool {
    let s = {1, 2, 3};
    return (x: int) => x in s;
}

fn compose(f: fn(int) -> int, g: fn(int) -> int) -> fn(int) -> int {
    return (x: int) => f(g(x));
}

fn main() {
    print(makeOpt(true)());
    print(makeOpt(false)());
    let mc = makeMapClosure();
    print(mc("a"));
    print(mc("z"));
    let sc = makeSetClosure();
    print(sc(2));
    print(sc(9));
    let add1 = (x: int) => x + 1;
    let dbl = (x: int) => x * 2;
    print(compose(add1, dbl)(10));

    let nums = [1, 2, 3, 4, 5];
    let isEven = (x: int) => x % 2 == 0;
    let evens = nums.filter(isEven);
    print(evens.len());
    for x in evens { print(x); }
    let doubled = nums.map(dbl);
    for x in doubled { print(x); }
    nums.forEach((x: int) => { print("visit {x}"); });

    let items = [new Item("a", 1), new Item("b", 2), new Item("c", 3)];
    let big = (it: Item) => it.v >= 2;
    let kept = items.filter(big);
    print(kept.len());
    let bump = (it: Item) => it.v + 10;
    let vals = items.map(bump);
    for v in vals { print(v); }
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_closures_capture_hof", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    let expected = "7\n0\n1\n0\ntrue\nfalse\n21\n2\n2\n4\n2\n4\n6\n8\n10\nvisit 1\nvisit 2\nvisit 3\nvisit 4\nvisit 5\n2\n11\n12\n13";
    assert_eq!(stdout.trim(), expected);
}

#[test]
fn e2e_closure_arrays_asan() {
    let src = r#"
fn main() {
    let fns = [(x: int) => x + 1, (x: int) => x * 2];
    for f in fns {
        print(f(5));
    }
    print(fns[0](10));
    var more = [fns[0]];
    more.append((x: int) => x + 100);
    for f in more {
        print(f(1));
    }
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_closure_arrays", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "6\n10\n11\n2\n101");
}

#[test]
fn sema_checks_closures() {
    let missing_ty = r#"
fn main() {
    let f = x => x + 1;
}
"#;
    let err = compile_to_c(missing_ty).unwrap_err();
    assert!(err.contains("cannot infer lambda parameter type"), "got:\n{err}");

    let wrong_args = r#"
fn main() {
    let f = (x: int) => x + 1;
    print(f("nope"));
}
"#;
    let err2 = compile_to_c(wrong_args).unwrap_err();
    assert!(err2.contains("closure argument expects Int, got Str"), "got:\n{err2}");

    let wrong_count = r#"
fn main() {
    let f = (x: int) => x + 1;
    print(f(1, 2));
}
"#;
    let err3 = compile_to_c(wrong_count).unwrap_err();
    assert!(err3.contains("closure expects 1 argument(s), got 2"), "got:\n{err3}");

    let capture_assign = r#"
fn main() {
    var x = 1;
    let f = () => {
        x = 2;
        return x;
    };
    print(f());
}
"#;
    let err4 = compile_to_c(capture_assign).unwrap_err();
    assert!(err4.contains("cannot assign to captured variable 'x'"), "got:\n{err4}");

    let bad_map_arg = r#"
fn main() {
    let nums = [1, 2, 3];
    let out = nums.map(42);
}
"#;
    let err5 = compile_to_c(bad_map_arg).unwrap_err();
    assert!(err5.contains("'.map' expects an inline lambda or a fn(...) closure, got Int"), "got:\n{err5}");

    let fn_type_mismatch = r#"
fn apply(f: fn(int) -> int) -> int {
    return f(1);
}
fn main() {
    print(apply((x: str) => x.len()));
}
"#;
    let err6 = compile_to_c(fn_type_mismatch).unwrap_err();
    assert!(err6.contains("argument 'f' of 'apply' expects Fn"), "got:\n{err6}");

    let file_capture = r#"
fn main() {
    let f = openFile(Path("/tmp/opencode/cune_capture_test.txt")) or return;
    let g = () => { f.close(); };
}
"#;
    let err7 = compile_to_c(file_capture).unwrap_err();
    assert!(err7.contains("cannot capture File 'f' in a closure"), "got:\n{err7}");
}
