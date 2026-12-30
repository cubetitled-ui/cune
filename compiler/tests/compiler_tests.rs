use std::fs;
use std::path::PathBuf;
use std::process::Command;

use cunec::compile_to_llvm_ir_testing as compile_to_c;
use cunec::lexer::Lexer;
use cunec::parser::Parser;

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

#[test]
fn version_follows_release_code_scheme() {
    assert_eq!(cunec::release_letter_number('a'), Some(1));
    assert_eq!(cunec::release_letter_number('b'), Some(2));
    assert_eq!(cunec::release_letter_number('z'), Some(26));
    assert_eq!(cunec::release_letter_number('A'), None);
    assert_eq!(cunec::release_letter_number('1'), None);

    assert_eq!(cunec::parse_release_code("26.1a"), Some((26, 1, 'a')));
    assert_eq!(cunec::parse_release_code("26.1b"), Some((26, 1, 'b')));
    assert_eq!(cunec::parse_release_code("26.10z"), Some((26, 10, 'z')));
    assert_eq!(cunec::parse_release_code("27.1a"), Some((27, 1, 'a')));
    for bad in ["", "26.0a", "26.11a", "26.1A", "26.1ab", "26a", "6.1a", "26.a"] {
        assert_eq!(cunec::parse_release_code(bad), None, "should reject {bad:?}");
    }

    assert_eq!(cunec::release_cargo_version("26.1a").as_deref(), Some("26.1.1"));
    assert_eq!(cunec::release_cargo_version("26.1b").as_deref(), Some("26.1.2"));
    assert_eq!(cunec::release_cargo_version("26.10z").as_deref(), Some("26.10.26"));

    let code = cunec::RELEASE_CODE;
    assert_eq!(cunec::parse_release_code(code).map(|(_, _, letter)| letter), Some('a'));
    assert_eq!(
        cunec::release_cargo_version(code).as_deref(),
        Some(env!("CARGO_PKG_VERSION")),
        "Cargo version must match release code {code}"
    );
    assert!(!cunec::RELEASE_NAME.contains('\n'), "release name must be a single line");
}

#[test]
fn lex_tokenizes_bitwise_pipe() {
    let toks = Lexer::new("let x = 1 | 2;").tokenize().unwrap();
    assert!(toks.iter().any(|t| t.kind == cunec::lexer::TokenKind::Pipe));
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

    pub fun isDone() -> bool {
        return self.status == .Done;
    }

    pub var fun spend(m: int) -> int! {
        if m <= 0 {
            fail "minutes must be positive";
        }
        self.minutes += m;
        if self.minutes >= 60 {
            self.status = .Done;
        }
        return self.minutes;
    }

    pub fun peekOther(other: Task) -> str {
        return other.secret;
    }
}

fun main() -> ! {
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
fun getOpt() -> int? {
    return null;
}
fun main() {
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
fun normal() {
    fail "nope";
}
fun main() {}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("fail"), "expected fail error, got:\n{err}");
}

#[test]
fn sema_forbids_var_fn_on_let_var() {
    let src = r#"
class Counter(pub var n: int) {
    pub var fun inc() {
        self.n += 1;
    }
}
fun main() {
    let c = new Counter(0);
    c.inc();
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("var fun"), "expected var fun error, got:\n{err}");
}

#[test]
fn sema_forbids_direct_mutation_in_for() {
    let src = r#"
fun main() {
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
fun main() {
    let s = new Secret(42);
    print(s.code);
}
"#;
    let err = compile_to_c(src_bad).unwrap_err();
    assert!(err.contains("private"), "expected privacy error, got:\n{err}");

    let src_ok = r#"
class Secret(let code: int) {
    pub fun diff(other: Secret) -> int {
        return self.code - other.code;
    }
}
fun main() {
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

    pub fun isDone() -> bool {
        return self.status == .Done;
    }

    pub var fun spend(m: int) -> int! {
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

fun main() -> ! {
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
fun main() -> ! {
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
    let guard = TempDirGuard::new(&format!("{name}_asan"));
    let bin_path = guard.path().join("prog");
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

#[test]
fn e2e_ref_arrays_slices_and_negative_index() {
    let src = r#"
fun main() {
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
fun main() {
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
fun main() {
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
fun find(flag: bool) -> int? {
    if flag {
        return 42;
    }
    return null;
}
fun main() {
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

fun makeAcyclic() {
    let s = new Simple(123);
    print(s.v);
}

fun makeCycle() {
    var a = new Node(1);
    var b = new Node(2);
    a.next = b;
    b.next = a;
}

fun main() {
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

fun main() -> ! {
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

fun main() -> ! {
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
fun main() {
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
fun main() {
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
fun spawnCycle(i: int) {
    var a = new Node(i);
    var b = new Node(i + 1);
    a.next = b;
    b.next = a;
}
fun main() {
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
    let guard = TempDirGuard::new(&format!("{name}_tsan"));
    let bin_path = guard.path().join("prog");
    cunec::build_native_from_ir_sanitized(&ir, &bin_path, "tsan")
        .unwrap_or_else(|e| panic!("LLVM TSan build failed for {name}:\n{e}"));
    // libcune_rt.a is built with stable rustc without -Zsanitizer=thread, so TSan
    // cannot observe std::sync::Mutex's Linux futex happens-before edges inside
    // cune_chan_{send,recv}_{raw,str} while still intercepting memcpy/malloc inside them.
    let supp_path = guard.path().join("tsan.supp");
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
    let src = "fun main() {\n    fail \"nope\";\n}\n";
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("fail \"nope\";"), "err:\n{err}");
    assert!(err.contains("^"), "err:\n{err}");
}

#[test]
fn e2e_str_methods_and_parsing_asan() {
    let src = r#"
fun main() -> ! {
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

fun main() -> ! {{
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
        "pub fun doubleIt(x: int) -> int { return x * 2; }\n",
    )
    .unwrap();
    let main_src = "import math_util;\nfun main() { print(doubleIt(21)); }\n";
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
fun main() {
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
fun main() {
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
fun main() {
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
fun worker(ch: Channel<int>) {
    var sum = 0;
    for true {
        let x = ch.recv() or break;
        sum += x;
    }
    print(sum);
}

fun main() {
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

fun worker(ch: Channel<Msg>) {
    var total = 0;
    for true {
        let m = ch.recv() or break;
        total += m.id * m.weight;
    }
    print(total);
}

fun main() {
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
fun main() {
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

fun main() {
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
    pub fun close() {
        print("closed:{self.name}");
    }
}

fun work(cond: bool) -> int {
    let h = new Handle("db");
    defer h.close();
    if cond {
        defer print("cond-defer");
        return 7;
    }
    return 3;
}

fun main() {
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
fun lookup(ok: bool) -> int? {
    if ok {
        return 55;
    }
    return null;
}

fun getOrDefault(ok: bool) -> int {
    return lookup(ok) or 9;
}

fun main() {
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
fun main() {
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
    let bad_cls = "fun main() { let x = new NoSuchClass(); }\n";
    assert!(compile_to_c(bad_cls).unwrap_err().contains("unknown class"));

    let bad_arity = "class Pt(pub let x: int, pub let y: int);\nfun main() { let p = new Pt(1); }\n";
    assert!(compile_to_c(bad_arity).unwrap_err().contains("expects 2..=2"));

    let bad_sw = "enum Color { Red, Blue }\nfun f(c: Color) -> int { return switch c { .Red -> 1 }; }\nfun main() {}\n";
    assert!(compile_to_c(bad_sw).unwrap_err().contains("non-exhaustive switch"));

    let bad_var = "enum Color { Red, Blue }\nfun f(c: Color) -> int { return switch c { .Green -> 1, _ -> 0 }; }\nfun main() {}\n";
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

fun main() -> ! {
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
    let bad_ret = "fun f() -> int { return \"oops\"; }\nfun main() {}\n";
    assert!(compile_to_c(bad_ret).unwrap_err().contains("return type mismatch"));

    let bad_let = "fun main() { let x: int = \"oops\"; }\n";
    assert!(compile_to_c(bad_let).unwrap_err().contains("type mismatch"));

    let bad_assign = "fun main() { var x = 1; x = \"oops\"; }\n";
    assert!(compile_to_c(bad_assign).unwrap_err().contains("assignment type mismatch"));

    let bad_add = "fun main() { let x = 1 + \"oops\"; }\n";
    assert!(compile_to_c(bad_add).unwrap_err().contains("cannot apply '+'"));

    let bad_call = "fun add(a: int, b: int) -> int { return a + b; }\nfun main() { add(1); }\n";
    assert!(compile_to_c(bad_call).unwrap_err().contains("expects 2 argument"));

    let bad_arg_ty = "fun sq(a: int) -> int { return a * a; }\nfun main() { sq(\"hi\"); }\n";
    assert!(compile_to_c(bad_arg_ty).unwrap_err().contains("argument 'a'"));
}

#[test]
fn import_rejects_duplicate_symbol() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("e2e_import_dup");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a.cn"), "pub fun helper() -> int { return 1; }\n").unwrap();
    fs::write(dir.join("b.cn"), "pub fun helper() -> int { return 2; }\n").unwrap();
    let main_src = "import a;\nimport b;\nfun main() { print(helper()); }\n";
    let err = cunec::compile_to_llvm_ir_with_base(main_src, Some(&dir)).unwrap_err();
    assert!(err.contains("duplicate fun declaration 'helper'"), "got:\n{err}");
}

#[test]
fn e2e_slab_alloc_reuses_slots_under_load_asan() {
    let src = r#"
class Box(pub var x: int);
fun main() {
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
fun identity<T>(x: T) -> T {
    return x;
}

fun first<T>(xs: [T]) -> T? {
    return xs.get(0);
}

fun main() {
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
fun worker(ch: Channel<str>) {
    for i in 0..5 {
        let s = "msg-{i}";
        ch.send(s);
    }
    ch.close();
}

fun main() {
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

fun run() {
    let xs = [new Node(1), new Node(2), new Node(3)];
    let sub = xs[0..2];
    print("{sub.len()}:{sub[0].id}:{sub[1].id}");
}

fun main() {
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
fun sub(a: int, b: int) -> int {
    return a - b;
}
fun main() {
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
        "pub fun doubleIt(x: int) -> int { return x * 2; }\n",
    )
    .unwrap();
    let main_src = "import math_util;\nfun main() { print(math_util.doubleIt(21)); }\n";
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
    let src = "fun main() { print(noSuchVar + 1); }\n";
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
    pub fun add(x: int) -> int { return self.v + x; }
}
fun main() {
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
    pub fun add(x: int) -> int { return self.v + x; }
}
fun main() {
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
fun main() {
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
    fun describe() -> str;
    var fun bump(delta: int) -> int;
}

class Metric(pub let name: str, pub var value: int);

impl Describable for Metric {
    pub fun describe() -> str {
        return "{self.name}={self.value}";
    }
    pub var fun bump(delta: int) -> int {
        self.value += delta;
        return self.value;
    }
}

class Report(pub let metric: Metric) {
    pub fun line() -> str {
        return self.metric.describe();
    }
}

fun main() {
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
    fun name() -> str;
    fun tag() -> str;
}
class User(pub let id: int);
impl Named for User {
    pub fun name() -> str { return "u"; }
}
fun main() {}
"#;
    let err1 = compile_to_c(missing_src).unwrap_err();
    assert!(
        err1.contains("missing trait method 'tag'"),
        "unexpected error:\n{err1}"
    );

    let mismatch_src = r#"
trait Counter {
    var fun inc(n: int) -> int;
}
class Tally(pub var v: int);
impl Counter for Tally {
    pub fun inc(n: str) -> bool { return true; }
}
fun main() {}
"#;
    let err2 = compile_to_c(mismatch_src).unwrap_err();
    assert!(err2.contains("mismatched 'var fun'"), "err2:\n{err2}");
    assert!(err2.contains("expects Int, got Str"), "err2:\n{err2}");
    assert!(err2.contains("expects return type Int, got Bool"), "err2:\n{err2}");
}

#[test]
fn sema_trait_var_fn_marks_class_non_sendable() {
    let src = r#"
trait Resettable {
    var fun reset();
}
class BoxItem(pub let id: int);
impl Resettable for BoxItem {
    pub var fun reset() {}
}
fun main() {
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
fun main() {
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
fun findTwo(items: [int]) -> bool {
    for x in items {
        if x == 2 {
            return true;
        }
    }
    return false;
}

fun main() {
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
fun check(x: int) -> int! {
    if !(0 < x <= 10) {
        fail "out of range";
    }
    return x;
}

fun main() {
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
fun main() {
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

fun writeNote(p: Path, text: str) -> ! {{
    let f = openFile(p) or fail "open fail";
    defer f.close();
    f.write(text) or fail "write fail";
}}

fun main() -> ! {{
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
    fun describe() -> str;
}

class Alpha(pub let name: str) : Describable {
    pub fun describe() -> str {
        return "A:{name}";
    }
}

class Beta(pub let code: int) : Describable {
    pub fun describe() -> str {
        return "B:{code}";
    }
}

fun show(item: Describable) {
    print(item.describe());
}

fun main() {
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
fun main() {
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
fun mutateAlias(var xs: [int]) {
    xs.sort();
}

fun main() {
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
    pub fun label() -> str {
        let b = blockedBy or return "{title}:{minutes}";
        return "{title}:{minutes}<-{b.title}";
    }
}

fun main() {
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
    fun summary() -> str;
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

    pub fun isDone() -> bool {
        return done;
    }

    pub fun timeLeft() -> int {
        return minutes;
    }

    pub fun status() -> Status {
        if done { return .Done; }
        let blocker = blockedBy or return .Ready;
        if blocker.done { return .Ready; }
        return .Blocked;
    }

    pub fun summary() -> str {
        return "{title} ({minutes} min)";
    }

    pub var fun spend(amount: int, limit: int) -> int! {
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

fun sortByTime(var items: [Task]) {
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

fun printItem(item: Summarizable) {
    print("• {item.summary()}");
}

fun writeLog(path: Path, tasks: [Task]) -> ! {
    let file = openFile(path) or fail "Can't open {path}";
    defer file.close();

    for t in tasks {
        file.write("{t.title}: {t.status()}\n") or fail "Write error";
    }
}

fun main() {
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
    pub fun nextName() -> str {
        let n = next or return "none";
        return n.name;
    }

    pub var fun setNext(n: Node?) {
        next = n;
    }
}

fun main() {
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

    // Implicit self. reassignment inside var fun (non-null and null).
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
    fun describe() -> str;
}

class Dog(pub let name: str) : Describable {
    pub fun describe() -> str {
        return "dog:{name}";
    }
}

class Cat(pub let name: str) : Describable {
    pub fun describe() -> str {
        return "cat:{name}";
    }
}

fun makeDog(name: str) -> Describable {
    let d = new Dog(name);
    return d;
}

fun makeCat(name: str) -> Describable {
    return new Cat(name);
}

fun tryPet(ok: bool) -> Describable! {
    if !ok {
        fail "no pet";
    }
    let d = new Dog("Rex");
    return d;
}

fun main() {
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
fun main() {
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
    pub var fun bump(val: int) -> int {
        n += 1;
        return val;
    }
}

fun main() {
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
fun earlyFind(s: {int}, target: int) -> bool {
    for x in s {
        if x == target {
            return true;
        }
    }
    return false;
}

fun main() {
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
fun main() {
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
fun main() {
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

fun main() {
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

fun makeAndDrop(base: int) -> int {
    var tags: {Tag} = {new Tag(1), new Tag(2)};
    let t = new Tag(3);
    tags.add(t);
    tags.remove(t);
    let alias = tags;
    alias.add(new Tag(4));
    // all locals (tags, alias, t) released at function end
    return gc.live();
}

fun main() {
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
    let err1 = compile_to_c("fun main() { let s = {true, false}; }").unwrap_err();
    assert!(err1.to_lowercase().contains("set element type") || err1.to_lowercase().contains("unsupported"), "unexpected err1:\n{err1}");

    let err2 = compile_to_c("fun main() { let s: {bool} = {}; }").unwrap_err();
    assert!(err2.to_lowercase().contains("set element type") || err2.to_lowercase().contains("unsupported"), "unexpected err2:\n{err2}");

    let err3 = compile_to_c("fun main() { let s: {[int]} = {}; }").unwrap_err();
    assert!(err3.to_lowercase().contains("set element type") || err3.to_lowercase().contains("unsupported"), "unexpected err3:\n{err3}");
}

#[test]
fn e2e_map_iter_and_alias_panic_asan() {
    let src_ok = r#"
fun findKey(m: Map<str, int>, target: str) -> bool {
    for k in m {
        if k == target {
            return true;
        }
    }
    return false;
}

fun main() {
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
fun main() {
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
fun main() {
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

fun main() {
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
        "inside:4\nafter_null:3\nafter_reopt:4\nafter_scope:0"
    );
}

#[test]
fn e2e_opt_trait_asan() {
    let src = r#"
pub trait Label {
    fun label() -> str;
}

class Tag(pub let name: str) : Label {
    pub fun label() -> str {
        return "tag:{name}";
    }
}

fun maybeTag(flag: bool) -> Label? {
    if flag {
        return new Tag("ok");
    }
    return null;
}

fun main() {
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
    fun label() -> str;
}

class Tag(pub let name: str) : Label {
    pub fun label() -> str {
        return "tag:{name}";
    }
}

fun maybeTag(flag: bool) -> Label? {
    if flag {
        return new Tag("ok");
    }
    return null;
}

fun unwrapLabel(x: Label?) -> str {
    let l = x or return "none";
    return l.label();
}

fun main() {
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
    fun label() -> str;
}

class Tag(pub let name: str) : Label {
    pub fun label() -> str {
        return "tag:{name}";
    }
}

fun passOpt(x: Label?) -> Label?! {
    return x;
}

fun makeOpt(flag: bool) -> Label?! {
    if flag {
        let t = new Tag("owned");
        return t;
    }
    return null;
}

fun main() -> ! {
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
fun main() {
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

fun main() {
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

    let fnFiltered = nums.filter(fun(x: int) -> bool {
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
        let kept = high.map(fun(it: Item) -> Item {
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
fun main() {
    var nums = [1, 2, 3];
    nums.forEach(x => { nums.append(x); });
}
"#;
    let err = compile_to_c(src_mut).unwrap_err();
    assert!(err.contains("mutate collection"), "got:\n{err}");

    // Direct mutation inside `for x in set` must fail sema.
    let src_set_mut = r#"
fun main() {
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
fun main() {
    let s: {int} = {1, 2};
    let b = "a" in s;
    print(b);
}
"#;
    let err = compile_to_c(src_set_in).unwrap_err();
    assert!(err.contains("'in' type mismatch"), "got:\n{err}");

    // Non-bool filter predicate must fail sema.
    let src_filter = r#"
fun main() {
    let nums = [1, 2, 3];
    let bad = nums.filter(x => x + 1);
    print(bad.len());
}
"#;
    let err = compile_to_c(src_filter).unwrap_err();
    assert!(err.contains("'.filter' predicate must return bool"), "got:\n{err}");

    // Untyped standalone lambda must fail sema.
    let src_free = r#"
fun main() {
    let f = x => x + 1;
}
"#;
    let err = compile_to_c(src_free).unwrap_err();
    assert!(err.contains("cannot infer lambda parameter type"), "got:\n{err}");

    // `fail` inside lambda must fail sema.
    let src_fail = r#"
fun foo() -> ! {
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
    fun describe() -> str;
}

pub trait Tagged {
    fun tag() -> str;
}

class Point(pub let x: int, pub let y: int) : Describe, Tagged {
    pub fun describe() -> str {
        return "point({x},{y})";
    }
    pub fun tag() -> str {
        return "P";
    }
}

class Ring(pub let size: int);

impl Describe for Ring {
    pub fun describe() -> str {
        return "ring({size})";
    }
}

fun show<T: Describe>(v: T) -> str {
    return "<{v.describe()}>";
}

fun label<T: Describe + Tagged>(v: T) -> str {
    return "{v.tag()}:{v.describe()}";
}

fun main() {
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
    fun name() -> str;
}

class A(pub let n: str);

impl Named for A {
    pub fun name() -> str {
        return n;
    }
}

fun show<T: Named>(x: T) -> str {
    return x.name();
}

fun main() {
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
    fun name() -> str;
}

class B(pub let n: str) {
    pub fun name() -> str {
        return n;
    }
}

fun show<T: Named>(x: T) -> str {
    return x.name();
}

fun main() {
    print(show<B>(new B("no")));
}
"#;
    let err2 = compile_to_c(src2).unwrap_err();
    assert!(err2.contains("does not implement trait 'Named'"), "got:\n{err2}");

    // Unknown trait in a bound is rejected even if the function is never instantiated.
    let src3 = r#"
fun ident<T: NoSuchTrait>(x: T) -> T {
    return x;
}
fun main() {}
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
fun makeCycle() {
    var a = new Node(1);
    var b = new Node(2);
    a.children = [b];
    b.children = [a];
}
fun main() {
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
fun main() {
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
fun main() {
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
fun main() {
    var m: Map<str, [int]> = Map.new();
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("unsupported Map value type"), "got:\n{err}");

    let src2 = r#"
fun main() {
    var m: Map<bool, int> = Map.new();
}
"#;
    let err2 = compile_to_c(src2).unwrap_err();
    assert!(err2.contains("unsupported Map key type"), "got:\n{err2}");

    let src3 = r#"
fun main() {
    let m = ["k": {1, 2}];
}
"#;
    let err3 = compile_to_c(src3).unwrap_err();
    assert!(err3.contains("unsupported Map value type"), "got:\n{err3}");
}

#[test]
fn e2e_io_read_line_from_stdin_asan() {
    let src = r#"
import core.io;

fun main() {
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
fun main() {
    break;
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("only allowed inside a loop"), "got:\n{err}");

    let src2 = r#"
fun main() {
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
fun maybe(x: int) -> int? {
    if x % 2 == 0 { return null; }
    return x;
}
fun main() {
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

fun main() {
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

fun main() {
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
fun main() {
    let n = parseInt(42) or 0;
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(err.contains("parseInt expects a str"), "got:\n{err}");

    let src2 = r#"
fun main() {
    let b = int(true) or 0;
}
"#;
    let err2 = compile_to_c(src2).unwrap_err();
    assert!(err2.contains("int expects str, int or float"), "got:\n{err2}");
}

#[test]
fn gc_builtins_are_test_only() {
    let src = r#"
fun main() {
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
fun parsePos(s: str) -> int! {
    let n = int(s)?;
    if n <= 0 { fail "not positive"; }
    return n;
}
fun sum(a: str, b: str) -> int! {
    let x = parsePos(a)?;
    let y = parsePos(b)?;
    return x + y;
}
fun main() -> ! {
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
fun parsePos(s: str) -> int! {
    let n = int(s)?;
    if n <= 0 { fail "not positive"; }
    return n;
}
fun main() -> ! {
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
fun lookup(m: [str: int], k: str) -> int? {
    let v = m.get(k)?;
    return v * 2;
}
fun main() {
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
fun main() {
    let n = int("5")?;
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(
        err.contains("'?' on a fallible expression requires the enclosing function to return '!' or 'T!'"),
        "got:\n{err}"
    );

    let src2 = r#"
fun f(m: [str: int]) -> int! {
    let v = m.get("a")?;
    return v;
}
fun main() {}
"#;
    let err2 = compile_to_c(src2).unwrap_err();
    assert!(
        err2.contains("'?' on an optional expression requires the enclosing function to return 'T?'"),
        "got:\n{err2}"
    );

    let src3 = r#"
fun main() {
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
    pub fun makeAdder() -> fun(int) -> int {
        return (x: int) => x + self.v;
    }
    pub fun makeReader() -> fun() -> int {
        return () => self.v * 2;
    }
}

class Runner(
    pub let name: str,
    pub var cb: fun(int) -> int,
) {
    pub fun run(x: int) -> int {
        return self.cb(x);
    }
}

fun apply(f: fun(int) -> int, x: int) -> int {
    return f(x);
}

fun makeAdder(n: int) -> fun(int) -> int {
    return (x: int) => x + n;
}

fun makeNested(a: int) -> fun(int) -> fun(int) -> int {
    return (b: int) => (c: int) => a + b + c;
}

fun sumClosure(nums: [int]) -> fun() -> int {
    return () => {
        var total = 0;
        for n in nums {
            total += n;
        }
        return total;
    };
}

fun main() {
    let inc = (x: int) => x + 1;
    print(inc(5));
    print(apply((x: int) => x * 2, 7));

    let add10 = makeAdder(10);
    print(add10(32));

    let mul = fun(a: int, b: int) -> int { return a * b; };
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

fun makeCounterLike() -> fun(int) -> int {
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

fun makeOpt(flag: bool) -> fun() -> int {
    var n: Node? = null;
    if flag {
        n = new Node(7);
    }
    return () => {
        let x = n or new Node(0);
        return x.v;
    };
}

fun makeMapClosure() -> fun(str) -> int {
    let m = ["a": 1, "b": 2];
    return (k: str) => m.get(k) or 0;
}

fun makeSetClosure() -> fun(int) -> bool {
    let s = {1, 2, 3};
    return (x: int) => x in s;
}

fun compose(f: fun(int) -> int, g: fun(int) -> int) -> fun(int) -> int {
    return (x: int) => f(g(x));
}

fun main() {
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
fun main() {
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
fun main() {
    let f = x => x + 1;
}
"#;
    let err = compile_to_c(missing_ty).unwrap_err();
    assert!(err.contains("cannot infer lambda parameter type"), "got:\n{err}");

    let wrong_args = r#"
fun main() {
    let f = (x: int) => x + 1;
    print(f("nope"));
}
"#;
    let err2 = compile_to_c(wrong_args).unwrap_err();
    assert!(err2.contains("closure argument expects Int, got Str"), "got:\n{err2}");

    let wrong_count = r#"
fun main() {
    let f = (x: int) => x + 1;
    print(f(1, 2));
}
"#;
    let err3 = compile_to_c(wrong_count).unwrap_err();
    assert!(err3.contains("closure expects 1 argument(s), got 2"), "got:\n{err3}");

    let capture_assign = r#"
fun main() {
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
fun main() {
    let nums = [1, 2, 3];
    let out = nums.map(42);
}
"#;
    let err5 = compile_to_c(bad_map_arg).unwrap_err();
    assert!(err5.contains("'.map' expects an inline lambda or a fun(...) closure, got Int"), "got:\n{err5}");

    let fn_type_mismatch = r#"
fun apply(f: fun(int) -> int) -> int {
    return f(1);
}
fun main() {
    print(apply((x: str) => x.len()));
}
"#;
    let err6 = compile_to_c(fn_type_mismatch).unwrap_err();
    assert!(err6.contains("argument 'f' of 'apply' expects Fn"), "got:\n{err6}");

    let file_capture = r#"
fun main() {
    let f = openFile(Path("/tmp/opencode/cune_capture_test.txt")) or return;
    let g = () => { f.close(); };
}
"#;
    let err7 = compile_to_c(file_capture).unwrap_err();
    assert!(err7.contains("cannot capture File 'f' in a closure"), "got:\n{err7}");
}

#[test]
fn e2e_map_of_class_and_cycle_gc_asan() {
    let src = r#"
class Node(pub let name: str) {
    pub var children: Map<str, Node> = [:];
    pub var byId: Map<int, Node> = [:];
}

fun makeCycle() {
    var a = new Node("a");
    var b = new Node("b");
    a.children.set("next", b);
    b.children.set("back", a);
    a.byId.set(1, b);
    b.byId.set(2, a);
    let kept = a.children.get("next") or b;
    assert(kept.name == "b");
    a.children.set("next", b); // same pointer overwrite
    assert(a.children.len() == 1);
    assert(a.byId.values().len() == 1);
    var sum = 0;
    for k, v in a.byId {
        sum += k;
        assert(v.name == "b");
    }
    assert(sum == 1);
}

fun main() {
    let base = gc.live();
    var m: Map<str, Node> = ["x": new Node("x"), "y": new Node("y")];
    assert(m.len() == 2);
    assert(m.values().len() == 2);
    assert("x" in m);
    assert(!("z" in m));
    m.set("x", new Node("x2"));
    if true {
        let got = m.get("x") or new Node("bad");
        print(got.name);
    }
    assert(m.remove("y"));
    assert(!m.remove("y"));
    m.clear();
    assert(m.isEmpty());

    makeCycle();
    gc.sweep();
    print(gc.live() - base);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_map_class_cycle", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "x2\n0", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_class_set_cycle_and_algebra_asan() {
    let src = r#"
class Vertex(pub let id: int) {
    pub var peers: {Vertex} = {};
}

fun makeCycle() {
    var v1 = new Vertex(1);
    var v2 = new Vertex(2);
    v1.peers.add(v2);
    v2.peers.add(v1);
}

fun main() {
    let base = gc.live();
    makeCycle();
    gc.sweep();
    let afterCycle = gc.live() - base;

    var a: {int} = {1, 2, 3};
    var b: {int} = {3, 4, 5};
    let u = a.union(b);
    let inter = a.intersect(b);
    let d = a.diff(b);
    assert(u.len() == 5);
    assert(inter.len() == 1 && 3 in inter);
    assert(d.len() == 2 && 1 in d && 2 in d && !(3 in d));
    a.clear();
    assert(a.isEmpty());

    var c1 = new Vertex(10);
    var c2 = new Vertex(20);
    var c3 = new Vertex(30);
    var s1: {Vertex} = {c1, c2};
    var s2: {Vertex} = {c2, c3};
    let su = s1.union(s2);
    let si = s1.intersect(s2);
    let sd = s1.diff(s2);
    assert(su.len() == 3);
    assert(si.len() == 1 && c2 in si);
    assert(sd.len() == 1 && c1 in sd);
    s1.clear();
    assert(s1.isEmpty());

    print("{afterCycle}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_set_cycle_alg", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "0", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_field_collection_let_and_default_map_asan() {
    let src = r#"
class Bag {
    pub var items: [int] = [];
    pub var tags: {str} = {};
    pub var meta: [str: int] = [:];
}

fun main() {
    var b = new Bag();
    b.items.append(42);
    b.tags.add("rust");
    b.meta.set("score", 99);

    let itemsAlias = b.items;
    let tagsAlias = b.tags;
    let metaAlias = b.meta;
    itemsAlias.append(7);
    tagsAlias.add("llvm");
    metaAlias.set("bonus", 1);

    assert(b.items.len() == 2);
    assert(b.tags.len() == 2);
    assert(b.meta.len() == 2);
    print("{b.items[1]} {b.meta.get("score") or 0}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_field_col_let", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "7 99", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_spawn_heap_shutdown_drops_collections_tsan() {
    let src = r#"
class Boxed(pub let id: int) {
    pub var nums: [int] = [];
    pub var labels: {str} = {};
    pub var map: [str: int] = [:];
    pub var next: Boxed? = null;
}

fun worker(ch: Channel<int>) {
    var a = new Boxed(1);
    var b = new Boxed(2);
    a.nums.append(10);
    a.nums.append(20);
    a.labels.add("hello");
    a.map.set("k", 7);
    a.next = b;
    b.next = a; // cyclic objects holding Rust Vec/HashSet/HashMap buffers
    ch.send(a.nums[0] + a.nums[1] + (a.map.get("k") or 0));
    ch.close();
}

fun main() {
    var ch: Channel<int> = Channel.new();
    let t = spawn(worker, ch);
    let v = ch.recv() or -1;
    join(t);
    print(v);
}
"#;
    let (code, stdout, stderr) = run_c_program_tsan("e2e_spawn_shutdown_drop", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "37", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_try_with_generics_and_qualified_import_asan() {
    let guard = TempDirGuard::new("e2e_try_gen_import");
    fs::write(
        guard.path().join("mathlib.cn"),
        r#"pub fun parsePos(s: str) -> int! {
    let n = int(s)?;
    if n <= 0 { fail "non-positive"; }
    return n;
}
"#,
    )
    .unwrap();
    let main_src = r#"
import mathlib;

trait Val {
    fun get() -> int!;
}

class Holder(pub let s: str) : Val {
    pub fun get() -> int! {
        return mathlib.parsePos(self.s)?;
    }
}

fun readVal<T: Val>(x: T) -> int! {
    let v = x.get()?;
    return v + 100;
}

fun main() -> ! {
    let a = readVal<Holder>(new Holder("23"))?;
    print(a);
    let errMsg = readVal<Holder>(new Holder("-5")) or err e {
        print(e.message);
        return;
    };
    print(errMsg);
}
"#;
    let ir = cunec::compile_to_llvm_ir_with_base(main_src, Some(guard.path()))
        .expect("compile failed");
    let bin = guard.path().join("prog");
    cunec::build_native_from_ir_sanitized(&ir, &bin, "asan").expect("asan build failed");
    let out = Command::new(&bin).output().expect("run failed");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "123\nnon-positive", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_compound_assign_expr_fn_if_expr_and_value_switch_asan() {
    let src = r#"
class Item(pub let label: str);

fun square(x: int) -> int => x * x;
fun greet(name: str) -> str => "hi {name}";

fun main() {
    var n = 6;
    n *= 5;   // 30
    n /= 3;   // 10
    n %= 4;   // 2
    assert(n == 2);
    assert(square(7) == 49);
    assert(greet("cune") == "hi cune");

    let sign = if n > 0 {
        "pos"
    } else if n < 0 {
        "neg"
    } else {
        "zero"
    };
    assert(sign == "pos");

    let a = new Item("alpha");
    let b = new Item("beta");
    let chosen = if n == 2 { a } else { b };
    assert(chosen.label == "alpha");

    let http = switch 404 {
        200 -> "OK",
        404 -> "Not Found",
        -1 -> "Invalid",
        _ -> "Other",
    };
    let neg = switch -1 {
        -1 -> "neg",
        _ -> "other",
    };
    let cmd = switch "run" {
        "start" -> 1,
        "run" -> 2,
        _ -> 0,
    };
    let flag = switch true {
        true -> "yes",
        false -> "no",
    };
    print("{http}|{neg}|{cmd}|{flag}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_syntax_upgrades", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "Not Found|neg|2|yes", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_for_kv_str_slice_and_in_asan() {
    let src = r#"
fun main() {
    let xs = ["a", "b", "c"];
    var acc = "";
    for i, v in xs {
        acc = acc + "{i}:{v};";
    }
    assert(acc == "0:a;1:b;2:c;");

    let m: [str: int] = ["k1": 10, "k2": 20];
    var msum = 0;
    for k, v in m {
        assert(k in m);
        msum += v;
    }
    assert(msum == 30);

    // UTF-8 safe indexing & slicing (Cyrillic characters are 2 bytes each)
    let ru = "привет";
    assert(ru[0] == "п");
    assert(ru[-1] == "т");
    assert(ru[1..4] == "рив");
    assert(ru.slice(2, 5) == "иве");
    assert(ru.reverse() == "тевирп");
    assert(ru.chars().len() == 6);
    assert((ru.find("ив") or -1) == 2);
    assert((ru.find("я") or -1) == -1);
    assert("ив" in ru);
    assert(!("я" in ru));
    assert("ha".repeat(3) == "hahaha");
    assert("".isEmpty());
    assert(!"x".isEmpty());
    assert("a\nb\nc".lines().len() == 3);

    // `in` on array & chained `in`
    let nums = [10, 20, 30];
    assert(20 in nums);
    assert(!(99 in nums));
    assert("b" in xs);
    assert("hi" in ["hi": 1]);

    print("ok");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_for_kv_str_in", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "ok", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_array_methods_and_hofs_asan() {
    let src = r#"
class Box(pub let v: int);

fun main() {
    var nums = [1, 2, 3, 4, 5];
    assert(!nums.isEmpty());
    assert((nums.first() or -1) == 1);
    assert((nums.last() or -1) == 5);
    assert(nums.contains(3));
    assert(!nums.contains(9));
    assert((nums.indexOf(4) or -1) == 3);
    assert((nums.indexOf(99) or -1) == -1);

    let rev = nums.reversed();
    assert(rev[0] == 5 && rev[4] == 1 && nums[0] == 1);
    nums.reverse();
    assert(nums[0] == 5 && nums[4] == 1);
    let popped = nums.pop() or -1;
    assert(popped == 1 && nums.len() == 4);

    assert(nums.any(x => x == 4));
    assert(!nums.any(x => x == 99));
    assert(nums.all(x => x > 1));
    assert(!nums.all(x => x > 3));
    assert(nums.count(x => x % 2 == 0) == 2);
    assert((nums.find(x => x < 4) or -1) == 3);
    assert((nums.find(x => x > 100) or -1) == -1);
    let sum = nums.reduce(0, (acc, x) => acc + x);
    assert(sum == 14); // 5+4+3+2

    let isBig = (x: int) => x >= 4;
    let add = (acc: int, x: int) => acc + x;
    assert(nums.any(isBig));
    assert(!nums.all(isBig));
    assert(nums.count(isBig) == 2);
    assert((nums.find(isBig) or -1) == 5);
    assert(nums.reduce(10, add) == 24);

    // Object array ownership for pop / first / last / find / clear
    var boxes: [Box] = [new Box(1), new Box(2), new Box(3)];
    let bf = boxes.first() or new Box(-1);
    let bl = boxes.last() or new Box(-1);
    let hit = boxes.find(b => b.v == 2) or new Box(-1);
    let bp = boxes.pop() or new Box(-1);
    assert(bf.v == 1 && bl.v == 3 && hit.v == 2 && bp.v == 3);
    boxes.clear();
    assert(boxes.isEmpty());
    let emptyPop = boxes.pop() or new Box(-1);
    assert(emptyPop.v == -1);

    print("ok");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_arr_methods_hofs", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "ok", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_math_assert_eprint_asan() {
    let src = r#"
fun main() {
    assert(math.abs(-7) == 7);
    assert(math.abs(-2.5) == 2.5);
    assert(math.min(3, 9) == 3);
    assert(math.max(3, 9) == 9);
    assert(math.clamp(15, 0, 10) == 10);
    assert(math.sqrt(9.0) == 3.0);
    assert(math.pow(2.0, 3.0) == 8.0);
    assert(math.floor(3.9) == 3.0);
    assert(math.ceil(3.1) == 4.0);
    assert(math.round(3.6) == 4.0);
    assert(math.sin(0.0) == 0.0);
    assert(math.cos(0.0) == 1.0);
    assert(math.log(1.0) == 0.0);
    assert(math.pi() > 3.14 && math.pi() < 3.15);
    eprint("diag-stderr");
    print("ok");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_math_assert_eprint", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "ok");
    assert!(stderr.contains("diag-stderr"), "stderr:\n{stderr}");

    let fail_src = r#"
fun main() {
    assert(1 == 2, "custom boom");
}
"#;
    let (fcode, _fout, ferr) = run_c_program_asan("e2e_assert_fail", fail_src);
    assert_eq!(fcode, 101, "stderr:\n{ferr}");
    assert!(ferr.contains("custom boom"), "stderr:\n{ferr}");
}

#[test]
fn e2e_par_map_asan() {
    let src = r#"
fun main() {
    var nums: [int] = [];
    for i in 0..200 {
        nums.append(i);
    }
    let scale = 3;
    let out = nums.parMap(x => x * scale + 1);
    assert(out.len() == 200);
    assert(out[0] == 1 && out[10] == 31 && out[199] == 598);

    let prefix = "n=";
    let labels = nums[0..5].parMap(x => "{prefix}{x}");
    assert(labels.join(",") == "n=0,n=1,n=2,n=3,n=4");

    let empty: [int] = [];
    assert(empty.parMap(x => x + 1).isEmpty());
    let single = [7].parMap(x => x * 2);
    assert(single.len() == 1 && single[0] == 14);
    print("ok");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_par_map", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "ok", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_par_map_tsan() {
    let src = r#"
fun main() {
    var nums: [int] = [];
    for i in 0..100 {
        nums.append(i);
    }
    let k = 2;
    let sq = nums.parMap(x => x * x * k);
    let total = sq.reduce(0, (a, b) => a + b);
    // 2 * sum_{i=0}^{99} i^2 = 2 * 99 * 100 * 199 / 6 = 656700
    assert(total == 656700);
    print(total);
}
"#;
    let (code, stdout, stderr) = run_c_program_tsan("e2e_par_map_t", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "656700", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn sema_rejects_bad_par_map_and_new_features() {
    let mut_cls = r#"
class Counter(pub var n: int);
fun main() {
    let c = new Counter(1);
    let xs = [1, 2, 3];
    let out = xs.parMap(x => x + c.n);
}
"#;
    let err1 = compile_to_c(mut_cls).unwrap_err();
    assert!(err1.contains("non-sendable"), "got:\n{err1}");

    let arr_cap = r#"
fun main() {
    let a = [1, 2];
    let out = a.parMap(x => x + a.len());
}
"#;
    let err2 = compile_to_c(arr_cap).unwrap_err();
    assert!(err2.contains("non-sendable"), "got:\n{err2}");

    let non_inline = r#"
fun main() {
    let f = (x: int) => x + 1;
    let out = [1, 2].parMap(f);
}
"#;
    let err3 = compile_to_c(non_inline).unwrap_err();
    assert!(err3.contains("inline lambda"), "got:\n{err3}");

    let bad_if = r#"
fun main() {
    let x = if true { 1 } else { "no" };
}
"#;
    let err4 = compile_to_c(bad_if).unwrap_err();
    assert!(err4.contains("branch type mismatch"), "got:\n{err4}");

    let bad_switch = r#"
fun main() {
    let x = switch 1 {
        "one" -> 1,
        _ -> 0,
    };
}
"#;
    let err5 = compile_to_c(bad_switch).unwrap_err();
    assert!(err5.contains("does not match scrutinee type"), "got:\n{err5}");

    let bad_kv = r#"
fun main() {
    let s: {int} = {1, 2};
    for k, v in s { print(k); }
}
"#;
    let err6 = compile_to_c(bad_kv).unwrap_err();
    assert!(err6.contains("requires an array, Bytes, or Map"), "got:\n{err6}");

    let bad_for_mut = r#"
fun main() {
    var xs = [1, 2, 3];
    for x in xs {
        xs.reverse();
    }
}
"#;
    let err7 = compile_to_c(bad_for_mut).unwrap_err();
    assert!(err7.contains("cannot directly mutate"), "got:\n{err7}");
}

#[test]
fn e2e_local_collections_survive_gc_sweep_asan() {
    let src = r#"
class Node(pub let label: str) {
    pub var next: Node? = null;
}

class Holder {
    pub var arr: [Node] = [];
    pub var set: {Node} = {};
    pub var map: Map<str, Node> = [:];
}

fun main() {
    let base = gc.live();

    var localArr: [Node] = [new Node("a0")];
    var localSet: {Node} = {new Node("s0")};
    var localMap: Map<str, Node> = ["m0": new Node("m0")];
    var localIMap: Map<int, Node> = [7: new Node("i7")];

    var h = new Holder();
    h.arr.append(new Node("ha"));
    h.set.add(new Node("hs"));
    h.map.set("k", new Node("hm"));
    let aliasArr = h.arr;
    let aliasSet = h.set;
    let aliasMap = h.map;
    h.arr = [];
    h.set = {};
    h.map = [:];

    let readClos = () => {
        let svals = localSet.len();
        let mv = localMap.get("m0") or new Node("bad");
        return "{mv.label}:{svals}";
    };

    gc.sweep();

    assert(localArr[0].label == "a0");
    assert(localSet.len() == 1);
    assert((localMap.get("m0") or new Node("bad")).label == "m0");
    assert((localIMap.get(7) or new Node("bad")).label == "i7");
    assert(aliasArr[0].label == "ha");
    assert(aliasSet.len() == 1);
    assert((aliasMap.get("k") or new Node("bad")).label == "hm");
    assert(readClos() == "m0:1");
    assert(gc.live() - base >= 7);
    print("ok");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_local_cols_sweep", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "ok", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_switch_null_term_reduce_fallthrough_and_edges_asan() {
    let src = r#"
class Acc(pub let v: int);

fun pick(flag: bool) -> int? {
    return switch flag {
        true -> null,
        false -> 42,
    };
}

fun early(k: int) -> int! {
    let v = switch k {
        1 -> int("bad") or return 7,
        _ -> 9,
    };
    return v;
}

fun main() {
    assert((pick(true) or -1) == -1);
    assert((pick(false) or -1) == 42);
    assert((early(1) or -1) == 7);
    assert((early(2) or -1) == 9);

    // Block reduce lambda falling through without return on a Class accumulator.
    let kept = [1, 2, 3].reduce(new Acc(10), (acc, x) => {
        if x == 2 {
            return new Acc(acc.v + 5);
        }
    });
    assert(kept.v == 15);

    // Discarded pop on object array must not leak.
    var objs: [Acc] = [new Acc(1), new Acc(2)];
    objs.pop();
    assert(objs.len() == 1);

    // Nested array HOFs (clone/free symmetry).
    let nested: [[int]] = [[1], [2, 3], [4, 5, 6]];
    let big = nested.filter(xs => xs.len() >= 2);
    assert(big.len() == 2);
    assert(nested.any(xs => xs.len() == 3));
    let found = nested.find(xs => xs.len() == 2) or [];
    assert(found.len() == 2);

    // Float -0.0 == +0.0 consistency.
    let fs: [float] = [0.0, 1.5];
    assert(-0.0 in fs);
    assert((fs.indexOf(-0.0) or -1) == 0);

    // Defer inside Expr::If.
    let chosen = if true {
        defer print("if-defer");
        10
    } else {
        20
    };
    assert(chosen == 10);
    print("ok");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_audit_edge_fixes", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "ok\nif-defer", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn sema_audit_fixes_par_map_eprint_switch() {
    let bare_field = r#"
class C(pub var n: int) {
    pub var fun run() -> [int] {
        return [1, 2].parMap(x => x + n);
    }
}
fun main() {}
"#;
    let err1 = compile_to_c(bare_field).unwrap_err();
    assert!(err1.contains("non-sendable"), "got:\n{err1}");

    let mut_local = r#"
fun main() {
    var k = 2;
    let out = [1, 2].parMap(x => x + k);
}
"#;
    let err2 = compile_to_c(mut_local).unwrap_err();
    assert!(err2.contains("mutable 'var' variable"), "got:\n{err2}");

    let bad_eprint = r#"
fun main() {
    eprint("a", "b");
}
"#;
    let err3 = compile_to_c(bad_eprint).unwrap_err();
    assert!(err3.contains("eprint expects 1 argument"), "got:\n{err3}");

    let non_exh_switch = r#"
fun main() {
    let x = switch 1 {
        1 -> 10,
    };
}
"#;
    let err4 = compile_to_c(non_exh_switch).unwrap_err();
    assert!(err4.contains("non-exhaustive switch"), "got:\n{err4}");
}

#[test]
fn e2e_audit_p0_nested_arrays_compound_assign_chan_or_print_asan() {
    let src = r#"
class Node(pub let v: int);

fun main() {
    // Nested arrays: literal, for, append, index assign, first/last, inline map, discarded pop.
    let r1 = [1, 2];
    let r2 = [3, 4];
    var m = [r1, r2];
    let r3 = [5, 6];
    m.append(r3);
    var sum = 0;
    for row in m {
        for x in row {
            sum += x;
        }
    }
    let mapped = m.map(r => r);
    let f = mapped.first() or [];
    let l = mapped.last() or [];
    m[0] = [10, 20];
    m.pop();
    print("sum={sum} f={f[0]} l={l[1]} m0={m[0][0]} mlen={m.len()}");

    // Compound assignment on array elements & map index assign/compound.
    var nums = [10, 20, 30];
    nums[0] += 5;
    nums[1] *= 2;
    nums[2] -= 7;
    var mp: [str: int] = ["a": 3];
    mp["a"] += 4;
    mp["b"] = 9;
    let mpa = mp.get("a") or -1;
    let mpb = mp.get("b") or -1;
    print("nums={nums[0]},{nums[1]},{nums[2]} mp={mpa},{mpb}");

    // Self-assignment on object array must not leak.
    var nodes = [new Node(7), new Node(8)];
    nodes[0] = nodes[0];
    print("n0={nodes[0].v}");

    // print(arr) / Unicode str.len() matches chars().len() & find().
    print(nums);
    let uni = "привет";
    let uf = uni.find("т") or -1;
    print("ulen={uni.len()} ufind={uf}");

    // Channel reassignment & if-expr returning local Channel.
    var c1: Channel<int> = Channel.new();
    var c2: Channel<int> = Channel.new();
    c1 = c2;
    let c3 = if true {
        let tmp: Channel<int> = Channel.new();
        tmp
    } else {
        Channel.new()
    };
    c1.send(42);
    c3.send(99);
    print("ch={c1.recv() or -1},{c3.recv() or -1}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_audit_p0_batch", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "sum=21 f=1 l=6 m0=10 mlen=2\nnums=15,40,23 mp=7,9\nn0=7\n[15, 40, 23]\nulen=6 ufind=5\nch=42,99",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_audit_json_toml_csv_and_lambda_guards_asan() {
    let src = r#"
import core.json;
import core.toml;
import core.csv;

class Inner(pub let a: int);

class Outer(
    pub let name: str,
    pub let flag: bool,
    pub let inner: Inner?,
    pub let items: [Inner],
);

class TomlCfg(
    pub let title: str,
    pub let note: str?,
);

class CsvRow(
    pub let name: str,
    pub let count: int,
    pub let ok: bool,
) {
    pub let tag: str = "def";
}

fun main() -> ! {
    // Nested Sub? and [Sub] JSON roundtrip + unicode escape + bool zeroext.
    let raw = "\{\"name\":\"hi\\u0021\\uD83D\\uDE00\",\"flag\":true,\"inner\":\{\"a\":7\},\"items\":[\{\"a\":1\},\{\"a\":2\}]\}";
    let o = json.read<Outer>(raw)?;
    let in_a = o.inner or new Inner(-1);
    print("o={o.name} flag={o.flag} ia={in_a.a} ilen={o.items.len()} i1={o.items[1].a}");
    let written = json.write(o)?;
    let has_true = written.contains("true");
    print("jw_has_true={has_true}");

    // Truncated JSON rejected cleanly.
    let trunc_ok = match_trunc("\{\"name\":\"x\",\"flag\":true,\"inner\":null,\"items\":[\{\"a\":1");
    print("trunc_rejected={trunc_ok}");

    // Mismatched nested skip rejected.
    let bad_skip = match_trunc("\{\"name\":\"x\",\"flag\":true,\"extra\":[\},\"inner\":null,\"items\":[]\}");
    print("bad_skip_rejected={bad_skip}");

    // json.write(path, non-class) returns error instead of UB.
    let jw_bad = json.write("/tmp/cune_should_not_exist_jw.json", 42) or err e {
        let has_cls = e.message.contains("class");
        print("jw_bad_err={has_cls}");
    };

    // toml.read optional field.
    let tc = toml.read<TomlCfg>("title = \"demo\"\nnote = \"hello\"\n")?;
    let tnote = tc.note or "none";
    print("tc={tc.title}:{tnote}");

    // csv.read default pub body field + csv.write bool zeroext.
    let rows = csv.read<CsvRow>("name,count,ok\nalpha,5,true\n")?;
    print("csv={rows[0].name}:{rows[0].count}:{rows[0].ok}:{rows[0].tag}");
    let csv_out = csv.write(rows)?;
    let csv_has_true = csv_out.contains("true");
    print("csvw_ok={csv_has_true}");

    // csv.read rejects non-numeric int cell.
    let bad_csv = csv_bad_fails("name,count,ok\nbad,nope,true\n");
    print("bad_csv_rejected={bad_csv}");

    // return inside lambda with for-loop must not stick iter_count.
    var ys = [1, 2, 3];
    let res = [0].map(fun(x: int) -> int {
        for y in ys {
            if y == 2 {
                return y;
            }
        }
        return x;
    });
    ys.append(4);
    print("lam_guard={res[0]},{ys.len()}");
}

fun match_trunc(s: str) -> bool {
    let r = json.read<Outer>(s) or err _e {
        return true;
    };
    return false;
}

fun csv_bad_fails(s: str) -> bool {
    let r = csv.read<CsvRow>(s) or err _e {
        return true;
    };
    return false;
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_audit_serde_guards", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "o=hi!😀 flag=true ia=7 ilen=2 i1=2\njw_has_true=true\ntrunc_rejected=true\nbad_skip_rejected=true\njw_bad_err=true\ntc=demo:hello\ncsv=alpha:5:true:def\ncsvw_ok=true\nbad_csv_rejected=true\nlam_guard=2,4",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_closure_trait_opt_capture_and_cycle_asan() {
    let src = r#"
trait Show {
    fun show() -> str;
}

class Tag(pub let name: str) : Show {
    pub fun show() -> str => self.name;
}

class SelfBox {
    pub var cb: fun() -> int = () => 0;
    pub var x: int = 11;
}

fun main() {
    let s: Show? = new Tag("ok");
    let f = () => {
        let t = s or new Tag("no");
        return t.show();
    };
    print("opt_trait={f()}");
    var b = new SelfBox();
    b.cb = () => b.x;
    print("self_box={b.cb()}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_closure_trait_cycle", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(stdout.trim(), "opt_trait=ok\nself_box=11", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn sema_audit_new_soundness_checks() {
    let cases = [
        ("fun main() { var x = 1; x += \"a\"; }\n", "+="),
        ("fun main() { let x = [1, \"a\"]; }\n", "array element type mismatch"),
        ("fun main() { let x = switch 1 { 1 -> 10, _ -> \"hi\" }; }\n", "switch arm type mismatch"),
        ("fun main() { let x = switch 1 { 1 -> 10, 1 -> 20, _ -> 0 }; }\n", "duplicate switch arm"),
        ("fun main() { for i in 0..3 { let f = () => { break; }; } }\n", "only allowed inside a loop"),
        ("class M(pub let v: int);\nfun main() { var ch: Channel<M?> = Channel.new(); }\n", "unsupported Channel element type"),
        ("fun main() { var ch: Channel<str> = Channel.new(); ch.send(42); }\n", "type mismatch"),
        ("fun main() { for x in true { print(x); } }\n", "cannot iterate"),
        ("fun main() { let b = !\"s\"; }\n", "unary '!'"),
        ("fun main() { let b = 1 == \"s\"; }\n", "cannot compare"),
        ("fun f() -> int! { fail 123; }\nfun main() {}\n", "expects str message"),
        ("import core.bogus;\nfun main() {}\n", "unknown core module"),
        ("import core.math;\nfun main() { print(math.sqrt(\"x\")); }\n", "must be int or float"),
        ("import core.fs;\nfun main() { print(fs.exists()); }\n", "expects 1 argument"),
        ("fun id<T>(x: T) -> T => x;\nfun main() { print(id<int, str>(1)); }\n", "expects 1 type argument"),
    ];
    for (src, needle) in cases {
        let err = compile_to_c(src).unwrap_err();
        assert!(err.contains(needle), "source:\n{src}\nexpected '{needle}', got:\n{err}");
    }
}

#[test]
fn e2e_core_modules_asan() {
    let dir = TempDirGuard::new("e2e_core_modules");
    let root = dir.path().to_string_lossy().replace('\\', "/");
    let src = format!(
        r#"
import core.fs;
import core.io;
import core.sys;
import core.math;
import core.time;
import core.rand;
import core.path;

fun main() -> ! {{
    // core.path
    let joined = path.join("{root}", "sub/../data.txt");
    let norm = path.normalize(joined);
    print("p={{path.basename(norm)}}|{{path.stem(norm)}}|{{path.ext(norm)}}|{{path.isAbs(norm)}}");

    // core.fs
    let sub = path.join("{root}", "work");
    fs.mkdir(sub)?;
    let f1 = path.join(sub, "a.txt");
    let f2 = path.join(sub, "b.txt");
    fs.write(f1, "hi")?;
    fs.append(f1, "!")?;
    let sz = fs.size(f1)?;
    fs.copy(f1, f2)?;
    let f3 = path.join(sub, "c.txt");
    fs.rename(f2, f3)?;
    let listing = fs.listDir(sub)?;
    let abs_f1 = path.abs(f1)?;
    let fs_content = fs.read(f3)?;
    let listed = listing.join(",");
    let ends_a = abs_f1.endsWith("a.txt");
    print("fs={{fs.isDir(sub)}}|{{fs.isFile(f1)}}|{{sz}}|{{fs_content}}|{{listed}}|{{ends_a}}");
    fs.remove(f3)?;
    fs.removeAll(sub)?;
    print("rm={{fs.exists(sub)}}");

    // core.math
    print("m={{int(math.round(math.exp(0.0)))}}|{{int(math.round(math.log2(8.0)))}}|{{int(math.round(math.log10(100.0)))}}|{{int(math.round(math.hypot(3.0, 4.0)))}}|{{math.sign(-9)}}|{{int(math.trunc(-2.9))}}|{{math.e() > 2.7}}|{{math.tau() > 6.2}}");

    // core.time & core.rand
    let t0 = time.monotonicNs();
    time.sleepMs(2);
    let t1 = time.monotonicNs();
    print("t={{time.nowSecs() > 1700000000}}|{{time.nowMs() > 1700000000000}}|{{t1 >= t0}}");
    rand.seed(12345);
    let r1 = rand.int(10, 20);
    let rf = rand.float();
    let _rb = rand.bool();
    rand.seed(12345);
    let r2 = rand.int(10, 20);
    print("r={{r1 == r2}}|{{10 <= r1}}|{{r1 < 20}}|{{0.0 <= rf}}|{{rf < 1.0}}");

    // core.sys & core.io
    let cwd = sys.cwd()?;
    let cap = sys.capture("echo", ["cune-ok"])?;
    print("sys={{cwd.len() > 0}}|{{sys.platform().len() > 0}}|{{sys.arch().len() > 0}}|{{sys.pid() > 0}}|{{cap.trim()}}");
    io.write("io-");
    io.writeln("ok");
    io.flush();
}}
"#
    );
    let (code, stdout, stderr) = run_c_program_asan("e2e_core_modules", &src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "p=data.txt|data|txt|true\nfs=true|true|3|hi!|a.txt,c.txt|true\nrm=false\nm=1|3|2|5|-1|-2|true|true\nt=true|true|true\nr=true|true|true|true|true\nsys=true|true|true|true|cune-ok\nio-ok",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_package_import_and_shadowed_mod_name_asan() {
    let dir = TempDirGuard::new("e2e_pkg_deps");
    let pkg_src = dir.path().join("pkg/src");
    fs::create_dir_all(&pkg_src).unwrap();
    fs::write(
        pkg_src.join("lib.cn"),
        "pub fun greet(who: str) -> str => \"hi \" + who;\n",
    )
    .unwrap();
    fs::write(
        pkg_src.join("sub.cn"),
        "pub fun triple(x: int) -> int => x * 3;\n",
    )
    .unwrap();
    let app_dir = dir.path().join("app");
    fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("main.cn");
    let main_src = r#"
import mypkg;
import mypkg.sub;

class Box(pub let v: int) {
    pub fun get() -> int => self.v;
}

fun main() {
    let sub = new Box(9);
    print("{mypkg.greet("cune")}|{triple(4)}|{sub.get()}");
}
"#;
    fs::write(&entry, main_src).unwrap();
    let mut deps = std::collections::HashMap::new();
    deps.insert("mypkg".to_string(), pkg_src.join("lib.cn"));
    let ir = cunec::compile_to_llvm_ir_with_deps(main_src, Some(&app_dir), Some(&entry), &deps)
        .expect("compile with deps failed");
    let bin = dir.path().join("prog");
    cunec::build_native_from_ir(&ir, &bin, "O2").expect("build failed");
    let out = Command::new(&bin).output().expect("run failed");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hi cune|12|9");
}

#[test]
fn e2e_cyclic_import_with_root_does_not_duplicate() {
    let dir = TempDirGuard::new("e2e_cyclic_root");
    let main_path = dir.path().join("main.cn");
    let b_path = dir.path().join("b.cn");
    let main_src = "import b;\npub fun baseVal() -> int => 7;\nfun main() { print(fromB()); }\n";
    let b_src = "import main;\npub fun fromB() -> int => baseVal() + 1;\n";
    fs::write(&main_path, main_src).unwrap();
    fs::write(&b_path, b_src).unwrap();
    let deps = std::collections::HashMap::new();
    let ir = cunec::compile_to_llvm_ir_with_deps(main_src, Some(dir.path()), Some(&main_path), &deps)
        .expect("cyclic root import should succeed");
    assert!(ir.contains("define internal i64 @fromB()"), "missing fromB in IR");
}

#[test]
fn e2e_extern_ffi_libc_libm_and_buffers_asan() {
    let src = r#"
import core.ffi;

extern "c" {
    fun c_abs(x: i32) -> i32 as "abs";
    fun c_strlen(s: str) -> usize as "strlen";
}

extern "m" {
    fun c_cos(x: f64) -> f64 as "cos";
    fun c_hypot(x: f64, y: f64) -> f64 as "hypot";
}

extern "SDL2" fun SDL_GetVersion(ver: ptr);

fun main() -> ! {
    // Sign-extension check for negative i32 return & str argument.
    let neg = c_abs(-42);
    let slen = c_strlen("hello-ffi");
    print("c={neg},{slen}");

    // libm double ABI calls.
    let c0 = int(c_cos(0.0));
    let h = int(c_hypot(3.0, 4.0));
    print("m={c0},{h}");

    // core.ffi raw buffers (like Python ctypes).
    let buf = ffi.alloc(32);
    defer ffi.free(buf);
    ffi.writeI32(buf, 0, -123456);
    ffi.writeU32(buf, 4, 3000000000);
    ffi.writeF64(buf, 8, 2.5);
    let r_i32 = ffi.readI32(buf, 0);
    let r_u32 = ffi.readU32(buf, 4);
    let r_f64 = ffi.readF64(buf, 8);
    print("buf={r_i32},{r_u32},{r_f64}");

    // Bulk f64 array <-> C buffer roundtrip (for BLAS/NumPy-style packages).
    let fbuf = ffi.alloc(24);
    defer ffi.free(fbuf);
    ffi.writeF64Buf(fbuf, [1.5, 2.5, 3.5]);
    let back = ffi.readF64Buf(fbuf, 3);
    print("fbuf={back[0]},{back[1]},{back[2]}");

    // Dynamic symbol lookup (`ctypes.CDLL`).
    let sym_addr = ffi.sym("m", "sin")?;
    print("sym_nonzero={sym_addr != 0}");

    // Live SDL2 call with ZERO SDL2 code in compiler/runtime!
    let ver = ffi.alloc(4);
    defer ffi.free(ver);
    SDL_GetVersion(ver);
    let major = ffi.readU8(ver, 0);
    print("sdl_major_ok={major >= 2}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_extern_ffi", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "c=42,9\nm=1,5\nbuf=-123456,3000000000,2.5\nfbuf=1.5,2.5,3.5\nsym_nonzero=true\nsdl_major_ok=true",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_literals_pipe_notin_iflet_fallible_lambda_and_extras_asan() {
    let src = r#"
import core.io;
import core.math;

class Box(pub let v: int);

fun inc(x: int) -> int => x + 1;
fun addPair(x: int, y: int) -> int => x + y;

fun maybeBox(ok: bool, v: int) -> Box? {
    if ok {
        return new Box(v);
    }
    return null;
}

fun applyFallible(f: fun(int) -> int!, x: int) -> int! {
    let out = f(x)?;
    return out * 2;
}

fun main() -> ! {
    // Hex, binary, octal literals with `_` separators.
    let hx = 0xFF_00;
    let bn = 0b1010_0101;
    let oc = 0o755;
    print("lit={hx},{bn},{oc}");

    // i64::MIN literal.
    let mn = -9223372036854775808;
    print("min={mn}");

    // Pipe operator `|>` chaining left-to-right.
    let p = 10 |> inc |> addPair(5);
    print("pipe={p}");

    // `!in` operator on array, set, map, and str.
    let arr = [1, 2, 3];
    let st = {"a", "b"};
    let mp = ["k": 1];
    print("notin={4 !in arr},{2 !in arr},{"z" !in st},{"q" !in mp},{"xy" !in "hello"}");

    // `if let` with owned temp and borrowed optional class.
    if let b = maybeBox(true, 42) {
        print("iflet1={b.v}");
    } else {
        fail "unreachable";
    }
    let borrowed: Box? = new Box(7);
    if let b = borrowed {
        print("iflet2={b.v}");
    }
    let empty: Box? = null;
    if let b = empty {
        fail "unreachable";
    } else if let b2 = maybeBox(true, 9) {
        print("iflet3={b2.v}");
    }

    // Fallible lambdas (`-> int!` and `-> !`).
    let parsePos: fun(int) -> int! = fun(n: int) -> int! {
        if n < 0 {
            fail "negative:{n}";
        }
        return n + 10;
    };
    let okv = applyFallible(parsePos, 3)?;
    let bad = parsePos(-2) or err e {
        print("ferr={e}");
        -1
    };
    let checkUnit: fun(int) -> ! = fun(n: int) -> ! {
        if n == 0 {
            fail "zero";
        }
    };
    checkUnit(1)?;
    checkUnit(0) or err e {
        print("fu={e}");
    };
    print("flam={okv},{bad}");

    // str.{padLeft, padRight, count} and math.{deg, rad}.
    print("pad={"7".padLeft(4, "0")}|{"hi".padRight(5, ".")}|{"banana".count("an")}");
    let rad = math.rad(180.0);
    let deg = math.round(math.deg(rad));
    print("ang={int(deg)}");

    // io.writeln pool-wrapped in loop.
    var i = 0;
    for i < 200 {
        assert("ab".repeat(2) == "abab");
        i += 1;
    }
    io.writeln("done");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_new_features", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "lit=65280,165,493\nmin=-9223372036854775808\npipe=16\nnotin=true,false,true,true,true\niflet1=42\niflet2=7\niflet3=9\nferr=negative:-2\nfu=zero\nflam=26,-1\npad=0007|hi...|2\nang=180\ndone",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn positive_i64_min_magnitude_rejected() {
    let src = "fun main() { let x = 9223372036854775808; print(x); }\n";
    let err = cunec::compile_to_llvm_ir(src).expect_err("bare 9223372036854775808 must be rejected");
    assert!(err.contains("overflows i64"), "{err}");
}

#[test]
fn e2e_operator_overloading_and_inline_array_asan() {
    let src = r#"
class Vec(pub let x: int, pub let y: int) {
    pub fun __add__(o: Vec) -> Vec {
        return new Vec(self.x + o.x, self.y + o.y);
    }

    pub fun __sub__(o: Vec) -> Vec {
        return new Vec(self.x - o.x, self.y - o.y);
    }

    pub fun __mul__(s: int) -> Vec {
        return new Vec(self.x * s, self.y * s);
    }

    pub fun __neg__() -> Vec {
        return new Vec(-self.x, -self.y);
    }

    pub fun __eq__(o: Vec) -> bool {
        return self.x == o.x && self.y == o.y;
    }
}

fun makeArr(n: int) -> [int] {
    var xs: [int] = [];
    var i = 0;
    for i < n {
        xs.append(i * 2);
        i += 1;
    }
    return xs;
}

fun main() {
    let a = new Vec(1, 2);
    let b = new Vec(3, 4);
    let c = (a + b) * 2 - a;
    let d = -b;
    print("v={c.x},{c.y}|{d.x},{d.y}|{a == new Vec(1, 2)}|{a != b}");

    var xs = makeArr(5);
    xs[2] = 99;
    xs[4] += 1;
    print("a={xs[0]},{xs[2]},{xs[-1]}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_op_overload", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "v=7,10|-3,-4|true|true\na=0,99,9",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_bounds_elision_or_retry_and_arena_asan() {
    let src = r#"
class Counter(pub var n: int) {
    pub var fun flaky(failUntil: int) -> int! {
        self.n += 1;
        if self.n < failUntil {
            fail "attempt {self.n}";
        }
        return self.n * 10;
    }
}

fun main() -> ! {
    // 1. Bounds-check elimination in `for i in 0..xs.len()`.
    var xs: [int] = [];
    for i in 0..100 {
        xs.append(i + 1);
    }
    var sum = 0;
    for i in 0..xs.len() {
        sum += xs[i];
    }
    print("sum={sum}");

    // 2. Contextual `or retry N` (succeeds on 3rd attempt = 2 retries).
    var c = new Counter(0);
    let val = c.flaky(3) or retry 3;
    print("retry_ok={val},{c.n}");

    // 3. `arena { ... }` resets temporary STR_POOL allocations on exit.
    var totalLen = 0;
    for k in 0..5000 {
        arena {
            let tmp = "hello-{k}".repeat(4).upper();
            totalLen += tmp.len();
        }
    }
    print("arena_ok={totalLen > 0}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_bce_retry_arena", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "sum=5050\nretry_ok=30,3\narena_ok=true",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );

    // Exhausted retry exits non-zero with the last error message.
    let fail_src = r#"
class Counter(pub var n: int) {
    pub var fun alwaysFail() -> int! {
        self.n += 1;
        fail "boom-{self.n}";
    }
}
fun main() -> ! {
    var c = new Counter(0);
    let _x = c.alwaysFail() or retry 2;
}
"#;
    let (fcode, _fout, ferr) = run_c_program_asan("e2e_retry_exhaust", fail_src);
    assert_ne!(fcode, 0, "exhausted retry should fail");
    assert!(ferr.contains("boom-3"), "expected 3 total attempts (1 + 2 retries), got stderr:\n{ferr}");
}

#[test]
fn e2e_short_circuit_str_cmp_and_large_log_loop_asan() {
    let src = r#"
fun main() {
    // 1. Short-circuit `&&` and `||` prevent OOB array access.
    var pqD: [int] = [10, 20, 30];
    let sz = pqD.len();
    var hits = 0;
    for l in 0..6 {
        if l < sz && pqD[l] < 25 {
            hits += 1;
        }
    }
    var orHits = 0;
    for l in 0..6 {
        if l >= sz || pqD[l] >= 20 {
            orHits += 1;
        }
    }
    print("sc={hits},{orHits}");

    // 2. String ordering comparisons (<, <=, >, >=).
    let ch = "5";
    let d_ok = ch >= "0" && ch <= "9";
    let ord_ok = ("apple" < "banana") && ("zeta" > "alpha") && !("b" < "a") && ("a" <= "a") && ("z" >= "z");
    print("cmp={d_ok},{ord_ok}");

    // 3. Large loop appending strings + splitting + map counting (no stack overflow).
    var lines: [str] = [];
    for i in 0..120000 {
        let ep = i % 10;
        lines.append("2026-12-26 GET /api/r{ep} 200 {i % 99}");
    }
    var cnt: [str: int] = [:];
    for i in 0..lines.len() {
        let parts = lines[i].split(" ");
        let ep = parts[2];
        cnt[ep] = (cnt.get(ep) or 0) + 1;
    }
    print("log={lines.len()},{cnt.len()}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_sc_strcmp_log", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "sc=2,5\ncmp=true,true\nlog=120000,10",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_final_safety_audit_asan() {
    let src = r#"
class Counter(pub var n: int) {
    pub var fun tick(ret: bool) -> bool {
        self.n += 1;
        return ret;
    }
}

fun main() {
    // 1. Short-circuit side effects: RHS must not execute when LHS determines result.
    var c = new Counter(0);
    let r1 = c.tick(false) && c.tick(true);
    let r2 = c.tick(true) || c.tick(false);
    print("sc_calls={r1},{r2},{c.n}");

    // 2. String ordering: ASCII, empty, prefix, UTF-8.
    let s1 = "" < "a";
    let s2 = "a" < "ab";
    let s3 = "а" < "я";
    let s4 = !("я" < "а");
    print("utf8_cmp={s1},{s2},{s3},{s4}");

    // 3. String slice / index / len on ASCII, empty, negative indices, and UTF-8.
    let ascii = "0123456789";
    let u = "привет";
    let empty = "";
    let ok_s = ascii.slice(2, 5) == "234"
        && ascii.slice(-2, 10) == "89"
        && ascii.slice(5, 2) == ""
        && ascii[0] == "0"
        && ascii[-1] == "9"
        && empty.slice(0, 1) == ""
        && u.len() == 6
        && u.slice(1, 4) == "рив"
        && u[0] == "п"
        && u[-1] == "т";
    print("slice_ok={ok_s}");

    // 4. ForWhile and ForIn collection loop STR_POOL reset keeps outer map keys intact.
    var lines: [str] = [];
    for i in 0..2000 {
        lines.append("k{i % 7},{i}");
    }
    var m: [str: int] = [:];
    for line in lines {
        let p = line.split(",");
        let k = p[0];
        m[k] = (m.get(k) or 0) + 1;
    }
    var wi = 0;
    var wsum = 0;
    for wi < lines.len() {
        let p = lines[wi].split(",");
        wsum += parseInt(p[1]) or 0;
        wi += 1;
    }
    let k0 = "k0";
    print("pool_ok={m.len()},{m.get(k0) or 0},{wsum}");

    // 5. Affine BCE read/write correctness.
    let a: [int] = [1, 2, 3, 4, 5, 6];
    var b: [int] = [0, 0, 0, 0, 0, 0];
    let base = 2;
    for j in 0..4 {
        b[base + j] = a[base + j] * 10;
    }
    print("aff={b[2]},{b[5]}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_final_safety_audit", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "sc_calls=false,true,2\nutf8_cmp=true,true,true,true\nslice_ok=true\npool_ok=7,286,1999000\naff=30,60",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn sema_did_you_mean_hints_and_caret_alignment() {
    let err_ident = cunec::compile_to_llvm_ir("fun main() {\n  let counter = 1;\n  print(countr);\n}\n")
        .unwrap_err();
    assert!(
        err_ident.contains("did you mean 'counter'?"),
        "expected suggestion for typo, got:\n{err_ident}"
    );
    let err_str = cunec::compile_to_llvm_ir("fun main() {\n  let s = \"hi\";\n  print(s.spilt(\" \"));\n}\n")
        .unwrap_err();
    assert!(
        err_str.contains("did you mean 'split'?"),
        "expected suggestion for str method typo, got:\n{err_str}"
    );
    let err_arr = cunec::compile_to_llvm_ir("fun main() {\n  var xs: [int] = [1];\n  xs.revers();\n}\n")
        .unwrap_err();
    assert!(
        err_arr.contains("did you mean 'reverse'?"),
        "expected suggestion for Array method typo, got:\n{err_arr}"
    );
    // Caret gutter aligns on 3-digit line numbers.
    let src = "\n".repeat(99) + "let x = 1;\n";
    let diag = cunec::format_diagnostic(&src, "100:5: bad");
    assert!(
        diag.contains("\n  100 | let x = 1;\n      |     ^"),
        "unexpected alignment:\n{diag}"
    );
}

#[test]
fn e2e_aliased_array_mutation_safe_asan() {
    // When `b` shares `ArrBuf` with `a` (rc == 2), the loop pre-header must take the
    // checked slow path instead of hoisting `a`'s data pointer across `b.clear()`.
    let src = r#"
fun main() {
    var a: [int] = [10, 20, 30];
    var b = a;
    var n = a.len();
    var i = 0;
    for i < n {
        if i == 0 {
            b.clear();
            b.append(99);
            n = 1;
        }
        print(a[i]);
        i += 1;
    }
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_alias_arr_safe", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(stdout.trim(), "99", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_fs_foreach_line_inferred_lambda_and_capture_asan() {
    let path = std::env::temp_dir().join(format!("cune_foreach_lines_{}.txt", std::process::id()));
    std::fs::write(&path, "a 1\nb 2\na 3\nb 4\na 5\n").unwrap();
    let p = path.to_string_lossy().to_string();
    let src = r#"
import core.fs;

fun main() -> ! {
    var counts: [str: int] = [:];
    fs.forEachLine("__PATH__", line => {
        let parts = line.split(" ");
        counts[parts[0]] = (counts.get(parts[0]) or 0) + 1;
    }) or fail "foreach failed";
    print("a={counts.get("a") or 0} b={counts.get("b") or 0}");
    fs.forEachLine("/nonexistent/cune_foreach_missing.txt", line => {
        print("unexpected: {line}");
    }) or err e {
        print("missing_file_error={e.message.len() > 0}");
    };
}
"#
    .replace("__PATH__", &p);
    let (code, stdout, stderr) = run_c_program_asan("e2e_fs_foreach_lines", &src);
    let _ = std::fs::remove_file(&path);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(stdout.trim(), "a=3 b=2\nmissing_file_error=true", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_map_index_read_and_interp_fastpaths_asan() {
    let src = r#"
fun main() {
    var m: [str: int] = [:];
    m["a"] = 5;
    m["b"] = 7;
    m["a"] += 3;
    print("a={m["a"]} b={m["b"]} z={m["z"]}");
    let n = 42;
    let s = "x{n}";
    let t = "{n}y";
    let u = "{n}";
    let v = "{s}-{u}";
    print("{s}|{t}|{u}|{v}");
    let c = "5";
    let e = "";
    print(c >= "0" && c <= "9");
    print(e < "a");
    print(e == "");
    print("abc" > "ab");
    print("ab" <= "ab");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_map_index_interp_fast", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "a=8 b=7 z=0\nx42|42y|42|x42-42\ntrue\ntrue\ntrue\ntrue\ntrue",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_flow_string_grow_and_nested_pool_reset_asan() {
    let src = r#"
fun main() {
    let s = "ab,cd,ef";
    var fields: [str] = [];
    var cur = "";
    for i in 0..s.len() {
        let ch = s[i];
        if ch == "," {
            fields.append(cur);
            cur = "";
        } else {
            cur = cur + ch;
        }
    }
    fields.append(cur);
    for f in fields {
        print(f);
    }
    var total = 0;
    for row in 0..5 {
        if row == 2 {
            continue;
        }
        var t = "";
        for col in 0..4 {
            if col == 3 {
                break;
            }
            t = t + "x";
        }
        total += t.len();
    }
    print("total={total}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_flow_grow_pool", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(stdout.trim(), "ab\ncd\nef\ntotal=12", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_arr_append_inline_fastpath_asan() {
    let src = r#"
fun main() {
    var a: [int] = [];
    for i in 0..200 {
        a.append(i * 3);
    }
    var sum = 0;
    for x in a {
        sum += x;
    }
    var b = [1, 2];
    var c = b;
    c.append(3);
    b.append(4);
    var bs: [bool] = [];
    for i in 0..130 {
        bs.append(i % 3 == 0);
    }
    var bcount = 0;
    for v in bs {
        if v {
            bcount += 1;
        }
    }
    var fs: [float] = [];
    for i in 0..65 {
        fs.append(float(i) * 0.5);
    }
    var fsum = 0.0;
    for f in fs {
        fsum += f;
    }
    print("sum={sum} len={a.len()}");
    print("b={b[0]},{b[1]},{b[2]},{b[3]}");
    print("bcount={bcount} bslen={bs.len()}");
    print("fsum={fsum} fslen={fs.len()}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_arr_append_inline", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "sum=59700 len=200\nb=1,2,3,4\nbcount=44 bslen=130\nfsum=1040 fslen=65",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_fs_foreach_line_asan() {
    let tmp = std::env::temp_dir().join("cune_foreach_line_test.txt");
    let mut content = String::new();
    for i in 0..1000 {
        content.push_str(&format!("k{i},{}\n", i * 2));
    }
    std::fs::write(&tmp, &content).unwrap();
    let path_str = tmp.to_string_lossy().replace('\\', "/");
    let src = format!(
        r#"
import core.fs;

class Acc {{
    pub var total: int = 0;
    pub var count: int = 0;
}}

fun main() -> ! {{
    var acc = new Acc();
    fs.forEachLine("{path_str}", fun(line: str) {{
        let parts = line.split(",");
        if parts.len() == 2 {{
            acc.total += int(parts[1]) or 0;
            acc.count += 1;
        }}
    }});
    print("count={{acc.count}} total={{acc.total}}");
}}
"#
    );
    let (code, stdout, stderr) = run_c_program_asan("e2e_fs_foreach_line", &src);
    let _ = std::fs::remove_file(&tmp);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "count=1000 total=999000",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn sema_rejects_method_on_fallible_without_unwrap() {
    let src = r#"
import core.fs;

fun main() -> ! {
    let text = fs.read("missing.txt");
    let lines = text.lines();
    print(lines.len());
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(
        err.contains("fallible") && err.contains("lines"),
        "unexpected error:\n{err}"
    );
}

#[test]
fn sema_rejects_method_on_optional_without_unwrap() {
    let src = r#"
fun maybe_str(flag: bool) -> str? {
    if flag {
        return "hi";
    }
    return null;
}

fun main() {
    let s = maybe_str(true);
    print(s.len());
}
"#;
    let err = compile_to_c(src).unwrap_err();
    assert!(
        err.contains("optional") && err.contains("len"),
        "unexpected error:\n{err}"
    );
}

#[test]
fn e2e_str_lines_inplace_consume_asan() {
    let path = std::env::temp_dir().join(format!("cune_lines_inplace_{}.txt", std::process::id()));
    std::fs::write(&path, b"one\ntwo\r\nthree\n").unwrap();
    let empty = std::env::temp_dir().join(format!("cune_lines_empty_{}.txt", std::process::id()));
    std::fs::write(&empty, b"").unwrap();
    let p = path.to_string_lossy().to_string();
    let ep = empty.to_string_lossy().to_string();
    let src = format!(
        r#"
import core.fs;
fun main() -> ! {{
    let text = fs.read("{p}") or fail "read";
    let lines = text.lines();
    print("n={{lines.len()}} [{{lines[0]}}] [{{lines[1]}}] [{{lines[2]}}]");
    let lit = "x\ny";
    let l2 = lit.lines();
    print("lit={{lit.len()}} n2={{l2.len()}} [{{l2[0]}}] [{{l2[1]}}]");
    let a = fs.read("{p}") or fail "read";
    let b = a;
    let l3 = a.lines();
    print("alias={{b.len()}} n3={{l3.len()}} [{{l3[0]}}] [{{l3[1]}}]");
    let emptyText = fs.read("{ep}") or fail "read";
    let l4 = emptyText.lines();
    print("empty={{l4.len()}}");
}}
"#
    );
    let (code, stdout, stderr) = run_c_program_asan("e2e_lines_inplace", &src);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&empty);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "n=3 [one] [two] [three]\nlit=3 n2=2 [x] [y]\nalias=15 n3=3 [one] [two]\nempty=0",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_while_len_with_nested_loop_append_asan() {
    let src = r#"
fun main() {
    var q: [int] = [1];
    var seen: [int] = [];
    var head = 0;
    for head < q.len() {
        let u = q[head];
        head += 1;
        seen.append(u);
        for v in 0..2 {
            if u * 2 + v <= 9 {
                q.append(u * 2 + v);
            }
        }
    }
    var sum = 0;
    for x in seen {
        sum += x;
    }
    print("n={seen.len()} sum={sum}");
    var xs: [int] = [];
    for i in 0..3 {
        for j in 0..2 {
            xs.append(i * 2 + j);
        }
        print("xslen={xs.len()}");
    }
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_while_len_nested_append", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "n=9 sum=45\nxslen=2\nxslen=4\nxslen=6",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn selective_gc_type_desc_flags() {
    let src = r#"
class Leaf(pub let v: int);
class Mid(pub let leaf: Leaf);
class LeafList(pub var items: [Leaf]);
class Node(pub var v: int, pub var next: Node? = null);
class Holder(pub var n: Node?);
class NodeList(pub var items: [Node]);

fun main() {
    let p = new Leaf(1);
    let m = new Mid(p);
    let ll = new LeafList([p]);
    var n = new Node(2);
    n.next = n;
    let h = new Holder(n);
    let nl = new NodeList([n]);
    print("{m.leaf.v}:{ll.items.len()}:{h.n.v}:{nl.items.len()}");
}
"#;
    let ir = compile_to_c(src).expect("compile failed");
    let has = |name: &str, needs_gc: &str| {
        let needle = format!("ptr @{name}_visit, ptr @{name}_drop, i1 false, i1 {needs_gc}, i64");
        assert!(
            ir.contains(&needle),
            "expected {name} needs_gc={needs_gc}; IR desc line:\n{}",
            ir.lines()
                .filter(|l| l.contains(&format!("@{name}_DESC")))
                .collect::<Vec<_>>()
                .join("\n")
        );
    };
    has("Leaf", "false");
    has("Mid", "false");
    has("LeafList", "false");
    has("Node", "true");
    has("Holder", "true");
    has("NodeList", "true");
}

#[test]
fn e2e_selective_gc_acyclic_eager_and_cycle_collected_asan() {
    let src = r#"
class Leaf(pub let v: int);
class Mid(pub let leaf: Leaf);
class Node(pub var v: int, pub var next: Node? = null);
class Holder(pub var n: Node?);
class LeafList(pub var items: [Leaf]);

fun main() {
    let before = gc.live();
    if true {
        let p = new Leaf(3);
        let m = new Mid(p);
        let ll = new LeafList([p]);
        print("acyclic:{m.leaf.v}:{ll.items.len()}:{gc.live() - before}");
    }
    print("after_acyclic:{gc.live() - before}");

    var h: Holder? = null;
    if true {
        var n = new Node(1);
        n.next = n;
        h = new Holder(n);
    }
    print("cycle:{gc.live() - before}");
    h = null;
    print("before_sweep:{gc.live() - before}");
    gc.sweep();
    print("after_sweep:{gc.live() - before}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_selective_gc", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "acyclic:3:1:3\nafter_acyclic:0\ncycle:2\nbefore_sweep:1\nafter_sweep:0",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_class_trait_field_ownership_asan() {
    let src = r#"
trait Tag {
    fun tag() -> int;
}

class Item(pub let v: int) : Tag {
    pub fun tag() -> int {
        return self.v;
    }
}

class Holder(pub var t: Tag, pub var opt: Tag? = null);

fun main() {
    let before = gc.live();
    if true {
        let a = new Item(1);
        let b = new Item(2);
        var h = new Holder(a, b);
        print("a:{h.t.tag()}");
        let o = h.opt or return;
        print("opt:{o.tag()}");
        h.opt = a;
        let o2 = h.opt or return;
        print("opt2:{o2.tag()}");
        h.t = b;
        print("b:{h.t.tag()}");
        print("live:{gc.live() - before}");
        var f = new Holder(new Item(7), new Item(8));
        let fo = f.opt or return;
        print("fresh:{f.t.tag()}:{fo.tag()}");
        f.t = new Item(9);
        print("reassigned:{f.t.tag()}");
    }
    print("after:{gc.live() - before}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_class_trait_field_ownership", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "a:1\nopt:2\nopt2:1\nb:2\nlive:3\nfresh:7:8\nreassigned:9\nafter:0",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_cycle_through_trait_field_collected_asan() {
    let src = r#"
trait Tag {
    fun tag() -> int;
}

class Node(pub var v: int, pub var next: Node? = null) : Tag {
    pub fun tag() -> int {
        return self.v;
    }
}

class Box(pub var t: Tag? = null);

fun main() {
    let before = gc.live();
    var box: Box? = null;
    if true {
        var n = new Node(5);
        n.next = n;
        box = new Box(n);
    }
    print("live:{gc.live() - before}");
    box = null;
    print("before_sweep:{gc.live() - before}");
    gc.sweep();
    print("after_sweep:{gc.live() - before}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_cycle_through_trait_field", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "live:2\nbefore_sweep:1\nafter_sweep:0",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_split_sse2_and_unicode_asan() {
    let src = r#"
fun main() {
    let src = "0123456789abcdef0123456789abcdef|alpha|beta||gamma";
    let parts = src.split("|");
    print("n={parts.len()}");
    print("0={parts[0].len()}:{parts[0]}");
    print("1={parts[1]}");
    print("2={parts[2]}");
    print("3='{parts[3]}'");
    print("4={parts[4]}");
    let u = "привет мир";
    print("ulen={u.len()}");
    print("u0={u[0]}");
    print("uslice={u.slice(0, 6)}");
    var counted = 0;
    for p in parts {
        if p.len() == 4 {
            counted += 1;
        }
    }
    print("counted={counted}");
    let short = "a,b,c";
    let sp = short.split(",");
    print("short={sp.len()}:{sp[0]}:{sp[1]}:{sp[2]}");
    let multi = "a--b--c";
    let mp = multi.split("--");
    print("multi={mp.len()}:{mp[1]}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_split_sse2_unicode", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "n=5\n0=32:0123456789abcdef0123456789abcdef\n1=alpha\n2=beta\n3=''\n4=gamma\nulen=10\nu0=п\nuslice=привет\ncounted=1\nshort=3:a:b:c\nmulti=3:b",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_bce_sub_offset_asan() {
    let src = r#"
fun main() {
    var a: [int] = [10, 20, 30, 40];
    var sum = 0;
    for i in 0..a.len() {
        if i > 0 {
            sum += a[i - 1];
        }
    }
    print("neg={sum}");
    var b: [int] = [1, 2, 3, 4, 5];
    var s2 = 0;
    for i in 2..b.len() {
        s2 += b[i - 2];
    }
    print("off2={s2}");
    var c: [int] = [5, 6];
    var hits = 0;
    for i in 1..6 {
        if i < c.len() {
            hits += c[i - 1];
        }
    }
    print("short={hits}");
    var d: [int] = [1, 2, 3, 4, 5];
    for i in 1..d.len() {
        d[i - 1] = d[i - 1] + 10;
    }
    var ds = 0;
    for x in d {
        ds += x;
    }
    print("write={ds}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_bce_sub_offset", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "neg=60\noff2=6\nshort=5\nwrite=55",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_channel_field_ownership_asan() {
    let src = r#"
class Holder(pub var ch: Channel<int>);

fun main() {
    var h = new Holder(Channel.new());
    let c = h.ch;
    c.send(42);
    let v = c.recv() or -1;
    print("v={v}");
    h.ch = Channel.new();
    let c2 = h.ch;
    c2.send(7);
    let v2 = c2.recv() or -1;
    print("v2={v2}");
    var borrowed: Channel<int> = Channel.new();
    var h2 = new Holder(borrowed);
    borrowed.send(9);
    let b2 = h2.ch;
    print("b={b2.recv() or -1}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_channel_field_ownership", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "v=42\nv2=7\nb=9",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_pool_reset_with_user_helper_asan() {
    let src = r#"
fun parse(line: str) -> int {
    let parts = line.split(",");
    if parts.len() < 3 {
        return 0;
    }
    let a = parseInt(parts[1]) or 0;
    let b = parseInt(parts[2]) or 0;
    return a + b;
}

fun upperWrap(text: str) -> str {
    return text.upper();
}

fun main() {
    var total = 0;
    for i in 0..30000 {
        total += parse("a,{i % 7},3");
    }
    print("total={total}");
    var saved: [str] = [];
    for i in 0..1000 {
        saved.append(upperWrap("v{i}"));
    }
    print("v={saved[999]}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_pool_reset_user_helper", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "total=179995\nv=V999",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_recursive_helper_in_loop_asan() {
    let src = r#"
fun fib(n: int) -> int {
    if n < 2 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

fun rec(n: int) -> int {
    let s = "x{n}";
    if n <= 0 {
        return s.len();
    }
    return s.len() + rec(n - 1);
}

fun main() {
    var total = 0;
    for i in 0..10 {
        total += fib(i);
    }
    var total2 = 0;
    for i in 0..6 {
        total2 += rec(i);
    }
    print("fibsum={total} recsum={total2}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_recursive_helper_loop", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "fibsum=88 recsum=42",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn selective_gc_immutable_dag_eager_asan() {
    let src = r#"
class AstNode(pub let op: int, pub let val: int, pub let l: AstNode? = null, pub let r: AstNode? = null);
class ImmList(pub let items: [ImmList]);
class CycA(pub let b: CycB? = null);
class CycB(pub var a: CycA? = null);

fun eval(n: AstNode) -> int {
    if n.op == 0 {
        return n.val;
    }
    var acc = 0;
    if let l = n.l { acc += eval(l); }
    if let r = n.r { acc += eval(r); }
    return acc;
}

fun main() {
    var acc = 0;
    for i in 0..20 {
        let tree = new AstNode(1, 0, new AstNode(0, i), new AstNode(0, i + 1));
        acc += eval(tree);
    }
    let il = new ImmList([]);
    var b = new CycB();
    let a = new CycA(b);
    b.a = a;
    print("acc={acc} il={il.items.len()}");
}
"#;
    let ir = compile_to_c(src).expect("compile failed");
    let has = |name: &str, needs_gc: &str| {
        let needle = format!("ptr @{name}_visit, ptr @{name}_drop, i1 false, i1 {needs_gc}, i64");
        assert!(
            ir.contains(&needle),
            "expected {name} needs_gc={needs_gc} in IR"
        );
    };
    has("AstNode", "false");
    has("ImmList", "true");
    has("CycA", "true");
    has("CycB", "true");
    let (code, stdout, stderr) = run_c_program_asan("selective_gc_imm_dag", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "acc=400 il=0", "stdout:\n{stdout}\nstderr:\n{stderr}");
}

#[test]
fn e2e_map_add_fusion_asan() {
    let src = r#"
fun main() {
    var sm: [str: int] = [:];
    var sf: [str: float] = [:];
    var im: [int: int] = [:];
    var seen: {str} = {};
    var prev_sum = 0;
    for i in 0..100 {
        let k = "k{i % 5}";
        let p = sm.get(k) or 10;
        sm[k] = p + 2;
        prev_sum += p;
        sm[k] += 1;
        sm[k] = (sm.get(k) or 0) + 3;
        sm[k] -= 1;
        sf[k] = (sf.get(k) or 1.5) + 0.5;
        let ik = i % 4;
        let ip = im.get(ik) or 5;
        im[ik] = ip + 1;
        im[ik] += 2;
        seen.add(k);
    }
    var m2: [str: int] = [:];
    for i in 0..50 {
        let k = "x{i % 3}";
        m2.set(k, i);
        seen.add(k);
    }
    print("sm={sm["k0"]} sf={int(sf["k0"] * 10.0)} im={im[0]} prev={prev_sum} seen={seen.len()} m2={m2["x0"]}");
}
"#;
    let ir = compile_to_c(src).expect("compile failed");
    assert!(ir.contains("call i64 @cune_map_add_i64("), "missing cune_map_add_i64");
    assert!(ir.contains("call double @cune_map_add_f64("), "missing cune_map_add_f64");
    assert!(ir.contains("call i64 @cune_imap_add_i64("), "missing cune_imap_add_i64");
    let (code, stdout, stderr) = run_c_program_asan("e2e_map_add_fusion", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    // k0 appears 20 times: start 10, +2+1+3-1 = +5 per iter -> 110.
    // prev_sum per key: 10 + 15 + ... + 105 = 20*(10+105)/2 = 1150; 5 keys -> 5750.
    // sf k0: 1.5 + 20*0.5 = 11.5 -> 115.
    // im[0] appears 25 times: start 5, +3 per iter -> 80.
    // seen: 5 + 3 = 8. m2["x0"]: last i=48.
    assert_eq!(
        stdout.trim(),
        "sm=110 sf=115 im=80 prev=5750 seen=8 m2=48",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_str_cat_unique_tail_and_grow_buf_asan() {
    let src = r#"
fun main() {
    var cur = "";
    for i in 0..50 {
        cur += "abc"[i % 3];
    }
    var a = "";
    var b = "";
    for i in 0..1000 {
        let piece = "x{i % 7}";
        a += piece;
        if i % 2 == 0 {
            a += "w{i}";
        } else {
            a += "{i}q";
        }
        b += "p{i % 3}";
    }
    print("cur={cur.len()} a={a.len()} b={b.len()}");
}
"#;
    let ir = compile_to_c(src).expect("compile failed");
    assert!(
        ir.contains("@cune_str_cat_unique_lit_int("),
        "missing cune_str_cat_unique_lit_int"
    );
    assert!(
        ir.contains("@cune_str_cat_unique_int_lit("),
        "missing cune_str_cat_unique_int_lit"
    );
    let (code, stdout, stderr) = run_c_program_asan("e2e_str_cat_unique_grow_buf", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    // a: 1000 * 2 ("xN") + digits of 0..999 (10*1 + 90*2 + 900*3 = 2890) + 1000*1 ("w"/"q") = 5890.
    // b: 1000 * 2 = 2000.
    assert_eq!(
        stdout.trim(),
        "cur=50 a=5890 b=2000",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_ascii_str_loop_versioning_asan() {
    let src = r#"
fun countMatches(a: str, b: str, ch: str) -> int {
    var hits = 0;
    for j in 1..b.len() + 1 {
        if b[j - 1] == ch {
            hits += 1;
        }
        if j <= a.len() && b[j - 1] == a[j - 1] {
            hits += 10;
        }
    }
    return hits;
}

fun shadowCheck(s: str, ch: str) -> int {
    var hits = 0;
    for j in 0..s.len() {
        let ch = "b";
        if s[j] == ch {
            hits += 1;
        }
    }
    return hits;
}

fun main() {
    let r1 = countMatches("abca", "abxb", "b");
    let r2 = countMatches("αβ", "αx", "α");
    let r3 = countMatches("ab", "ab", "ab");
    let r4 = shadowCheck("abbb", "a");
    var r5 = 0;
    let s = "a b c ";
    for i in 0..s.len() {
        if s[i] == " " {
            r5 += 1;
        }
    }
    print("r1={r1} r2={r2} r3={r3} r4={r4} r5={r5}");
}
"#;
    let ir = compile_to_c(src).expect("compile failed");
    assert!(ir.contains("@cune_str_ascii_len("), "missing cune_str_ascii_len");
    let (code, stdout, stderr) = run_c_program_asan("e2e_ascii_str_loop_ver", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    // r1: ch='b' hits at j=2,4 -> 2; b==a at j=1,2 -> 20 => 22.
    // r2: ch='α' hits at j=1 -> 1; b==a at j=1 -> 10 => 11.
    // r3: ch='ab' never matches single char -> 0; b==a at j=1,2 -> 20 => 20.
    // r4: shadowed ch="b" hits 3 times -> 3.
    // r5: 3 spaces.
    assert_eq!(
        stdout.trim(),
        "r1=22 r2=11 r3=20 r4=3 r5=3",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_for_while_desc_versioning_asan() {
    let src = r#"
fun knap(cap: int, w: [int], v: [int]) -> int {
    var dp: [int] = [];
    for i in 0..cap + 1 { dp.append(0); }
    for i in 0..w.len() {
        let wi = w[i];
        let vi = v[i];
        var c = cap;
        for c >= wi {
            let cand = dp[c - wi] + vi;
            if cand > dp[c] {
                dp[c] = cand;
            }
            c -= 1;
        }
    }
    return dp[cap];
}

fun earlyDec(cap: int, wi: int) -> int {
    var dp: [int] = [0, 1, 2, 3, 4, 5];
    var c = cap;
    for c >= wi {
        c -= 1;
        dp[c] = dp[c] + 10;
    }
    var s = 0;
    for x in dp { s += x; }
    return s;
}

fun mutatedOff(cap: int) -> int {
    var dp: [int] = [1, 2, 3, 4, 5, 6];
    var wi = 2;
    var c = cap;
    for c >= wi {
        let t = dp[c - wi];
        dp[c] = dp[c] + t;
        wi = 1;
        c -= 1;
    }
    return dp[cap];
}

fun main() {
    let r1 = knap(10, [2, 3, 4, 5], [3, 4, 5, 6]);
    let r2 = earlyDec(5, 2);
    let r3 = mutatedOff(5);
    print("r1={r1} r2={r2} r3={r3}");
}
"#;
    let ir = compile_to_c(src).expect("compile failed");
    assert!(ir.contains("wl_fbody_"), "missing descending wl_fbody");
    let (code, stdout, stderr) = run_c_program_asan("e2e_for_while_desc_ver", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    // r1: items (2,3)+(3,4)+(5,6)=13 for cap 10
    // r2: c=5->4 (+10), c=4->3 (+10), c=3->2 (+10), c=2->1 (+10) => sum(0..5)+40 = 55
    // r3: c=5 wi=2 dp[5]+=dp[3]=6+4=10, wi=1; c=4 dp[4]+=dp[3]=9; c=3 dp[3]+=dp[2]=7;
    //     c=2 dp[2]+=dp[1]=5; c=1 dp[1]+=dp[0]=3 => 10
    assert_eq!(
        stdout.trim(),
        "r1=13 r2=55 r3=10",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_inclusive_range_and_while_le_versioning_asan() {
    let src = r#"
fun main() {
    var a: [int] = [];
    for i in 0..=5 { a.append(0); }
    let n = 6;
    for i in 0..=n - 1 { a[i] = i * 2; }
    var s1 = 0;
    for i in 0..=n - 1 { s1 += a[i]; }

    var i = 0;
    var s2 = 0;
    for i <= n - 1 {
        s2 += a[i];
        i += 1;
    }

    var counts: [int] = [];
    for k in 0..4 { counts.append(0); }
    let xs = [0, 1, 2, 1, 3, 1, 0, 0];
    for x in xs { counts[x] += 1; }

    var rev: [int] = [1, 2, 3, 4, 5, 6];
    var i = 0;
    var j = 5;
    for i < j {
        let t = rev[i];
        rev[i] = rev[j];
        rev[j] = t;
        i += 1;
        j -= 1;
    }
    print("s1={s1} s2={s2} c={counts[0]},{counts[1]},{counts[2]},{counts[3]} rev={rev[0]},{rev[1]},{rev[2]},{rev[3]},{rev[4]},{rev[5]}");
}
"#;
    let ir = compile_to_c(src).expect("compile failed");
    assert!(ir.contains("wl_fbody_"), "missing ascending wl_fbody");
    let (code, stdout, stderr) = run_c_program_asan("e2e_incl_while_le_ver", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "s1=30 s2=30 c=3,3,1,1 rev=6,5,4,3,2,1",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_batch_opts_math_tbaa_map_fusion_bool_append_asan() {
    let src = r#"
fun main() {
    var m: Map<int, int> = Map.new();
    var mf: Map<str, float> = Map.new();
    var bs: [bool] = [];
    var xs: [int] = [1, 2, 3, 4];
    for i in 0..20 {
        let k = i % 5;
        if m.has(k) {
            m[k] += 1;
        } else {
            m[k] = 1;
        }
        if let v = m.get(k) {
            m[k] = v + 2;
        } else {
            m[k] = 2;
        }
        if m.has(k) {
            m[k] = m[k] - 1;
        } else {
            m[k] = -1;
        }
        bs.append((i % 2) == 0);
    }
    if mf.has("x") {
        mf["x"] = mf["x"] + 1.5;
    } else {
        mf["x"] = 1.5;
    }
    let mi = math.min(math.max(-5, 3), math.clamp(12, 0, 10));
    let mf_val = math.min(math.max(-1.5, 2.5), math.clamp(9.5, 0.0, 4.0));
    let a = math.abs(-9);
    let s1 = math.sign(-4);
    let s2 = math.sign(0);
    let s3 = math.sign(7);
    xs[1] = xs[2] + mi;
    var bcount = 0;
    for b in bs {
        if b { bcount += 1; }
    }
    print("m0={m[0]} mfx={mf["x"]} mi={mi} mfv={mf_val} a={a} s={s1},{s2},{s3} x1={xs[1]} bc={bcount}");
}
"#;
    let ir = compile_to_c(src).expect("compile failed");
    assert!(ir.contains("cune_imap_add_i64"), "expected If/IfLet int map fusion");
    assert!(ir.contains("cune_map_add_f64"), "expected If str float map fusion");
    assert!(ir.contains("!tbaa"), "expected ArrBuf TBAA metadata");
    assert!(ir.contains("memory(read)"), "expected memory(read) runtime attrs");
    assert!(ir.contains("llvm.minnum.f64"), "expected inlined float min/max");
    assert!(ir.contains("zext i1"), "expected bool append zext i1 to i8");
    let (code, stdout, stderr) = run_c_program_asan("e2e_batch_opts_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "m0=8 mfx=1.5 mi=3 mfv=2.5 a=9 s=-1,0,1 x1=6 bc=10",
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn e2e_class_nosemi_sort_cmp_spawn2_asan() {
    let src = r#"
class Item(pub let k: int, pub let label: str)

fun pipe(inCh: Channel<int>, outCh: Channel<int>) {
    for true {
        if let v = inCh.recv() {
            outCh.send(v * 2);
        } else {
            break;
        }
    }
    outCh.close();
}

fun main() {
    var words: [str] = ["delta", "alpha", "charlie", "bravo"];
    words.sort();
    assert(words.join(",") == "alpha,bravo,charlie,delta");

    var items: [Item] = [new Item(3, "c"), new Item(1, "a"), new Item(2, "b")];
    items.sort((a, b) => a.k - b.k);
    assert(items[0].label == "a" && items[1].label == "b" && items[2].label == "c");

    let nums: [int] = [5, 1, 9, 3];
    let desc = nums.sorted((a, b) => b - a);
    assert(nums[0] == 5 && desc[0] == 9 && desc[3] == 1);

    let inCh: Channel<int> = Channel.new();
    let outCh: Channel<int> = Channel.new();
    let t = spawn(pipe, inCh, outCh);
    inCh.send(10);
    inCh.send(21);
    inCh.close();
    let r1 = outCh.recv() or -1;
    let r2 = outCh.recv() or -1;
    join(t);
    print("{r1},{r2}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_class_sort_spawn2_asan", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "20,42", "stdout:\n{stdout}\nstderr:\n{stderr}");

    let bad_spawn_class = r#"
class Ctx(pub let a: Channel<int>, pub let b: Channel<int>)
fun worker(c: Ctx) {}
fun main() {
    let ch1: Channel<int> = Channel.new();
    let ch2: Channel<int> = Channel.new();
    let c = new Ctx(ch1, ch2);
    let t = spawn(worker, c);
    join(t);
}
"#;
    let err1 = compile_to_c(bad_spawn_class).unwrap_err();
    assert!(err1.contains("Channel<T>"), "got:\n{err1}");

    let bad_spawn_arity = r#"
fun worker(a: Channel<int>) {}
fun main() {
    let t = spawn(worker);
    join(t);
}
"#;
    let err2 = compile_to_c(bad_spawn_arity).unwrap_err();
    assert!(err2.contains("expects 2 or 3 arguments"), "got:\n{err2}");
}

#[test]
fn e2e_ergonomics_path_join_tofixed_writebytes_let_mutation_asan() {
    let src = r#"
import core.io;
import core.path;

fun mutateParam(xs: [int]) {
    xs[0] = 77;
}

fun main() {
    let p = Path("Cargo.toml");
    print("path={p.exists()}");
    print("p={p}");

    // Reference collections may mutate elements through let and non-var params;
    // `var` is only needed to rebind the variable.
    let xs = [1, 2];
    xs[0] = 9;
    mutateParam(xs);
    print("xs={xs[0]},{xs[1]}");

    // join works for primitive arrays, not only [str].
    print("ints={[1, 2, 3].join("-")}");
    print("floats={[1.5, 2.5].join("|")}");
    print("bools={[true, false].join("/")}");

    // Fixed-point float formatting.
    print("fixed={(3.14159).toFixed(2)}|{(2.0).toFixed(0)}|{(7.0).toFixed(1)}");

    // Binary stdout without the /dev/stdout path hack.
    io.writeBytes([72, 105, 10]);
    print("done");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_ergonomics_fixes", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout,
        "path=true\np=Cargo.toml\nxs=77,2\nints=1-2-3\nfloats=1.5|2.5\nbools=true/false\nfixed=3.14|2|7.0\nHi\ndone\n",
        "stderr:\n{stderr}"
    );
}

#[test]
fn sema_rejects_unprintable_and_unknown_primitive_methods() {
    let cases = [
        ("fun main() { let ch: Channel<int> = Channel.new(); print(ch); }\n", "print does not support"),
        ("fun main() { let f = openFile(\"x\"); print(f); }\n", "print does not support"),
        ("fun main() { print((7).toFixed(1)); }\n", "unknown method 'toFixed' on value of type Int"),
        ("fun main() { print((1.5).unknown()); }\n", "unknown float method 'unknown'"),
    ];
    for (src, needle) in cases {
        match compile_to_c(src) {
            Ok(_) if needle == "join" => {}
            Ok(_) => panic!("source:\n{src}\nexpected error containing '{needle}', but compilation succeeded"),
            Err(err) => assert!(err.contains(needle), "source:\n{src}\nexpected '{needle}', got:\n{err}"),
        }
    }
}


#[test]
fn e2e_top_level_const_asan() {
    let src = r#"
const LIMIT = 10;
const NAME: str = "cune";
const GREETING = "hi " + NAME;
const FLAG: bool = true;
const SUM = LIMIT * 2 + 1;
const RATIO: float = 1.5;

fun main() {
    var xs: [int] = [];
    for i in 0..LIMIT {
        xs.append(i);
    }
    print("const={LIMIT},{NAME},{GREETING},{FLAG},{SUM},{RATIO},{xs.len()}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_top_level_const", src);
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(stdout.trim(), "const=10,cune,hi cune,true,21,1.5,10");

    let bad = "const X = Y + 1;\nconst Y = 2;\nfun main() { print(X); }\n";
    let err = compile_to_c(bad).unwrap_err();
    assert!(err.contains("undefined identifier 'Y'"), "got:\n{err}");
    let bad_ty = "const X: str = 1;\nfun main() { print(X); }\n";
    let err2 = compile_to_c(bad_ty).unwrap_err();
    assert!(err2.contains("constant 'X' declared as Str"), "got:\n{err2}");
}

#[test]
fn e2e_format_builtin_and_io_read_bytes_asan() {
    let src = r#"
import core.io;

fun main() -> ! {
    let b = io.readBytes()?;
    print(format("bytes=%d first=%s %.2f %% last=%d", b.len(), b[0] == 72, 3.14159, b[2]));
    print(format("no-specs"));
    print(format("%f", 2.5));
}
"#;
    let (code, stdout, stderr) = run_c_program_asan_stdin("e2e_format_read_bytes", src, "Hi\n");
    assert_eq!(code, 0, "stderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "bytes=3 first=true 3.14 % last=10\nno-specs\n2.5",
        "stderr:\n{stderr}"
    );

    let bad_cases = [
        ("fun main() { print(format(\"%d %d\", 1)); }\n", "expects 2 argument(s), got 1"),
        ("fun main() { print(format(\"%q\", 1)); }\n", "unknown format specifier"),
        ("fun main() { print(format(\"%.21f\", 1.0)); }\n", "too large"),
        ("fun main() { let t = \"%d\"; print(format(t, 1)); }\n", "must be a string literal"),
        ("fun main() { print(format(\"%d\", \"x\")); }\n", "format %d expects int"),
        ("fun main() { print(format(\"%f\", 1)); }\n", "format %f expects float"),
    ];
    for (src, needle) in bad_cases {
        let err = compile_to_c(src).unwrap_err();
        assert!(err.contains(needle), "source:\n{src}\nexpected '{needle}', got:\n{err}");
    }
}

#[test]
fn e2e_local_const_and_optional_fallible_printing_asan() {
    let src = r#"
fun maybe(ok: bool) -> int? {
    if ok {
        return 42;
    }
    return null;
}

fun twice(n: int) -> int! {
    if n < 0 {
        fail "negative";
    }
    return n * 2;
}

fun main() {
    const base = 20;
    const limit: int = base + 1;
    let a = maybe(true);
    let b = maybe(false);
    let c = twice(1);
    let d = twice(-1);
    print(limit);
    print(a);
    print(b);
    print(c);
    print(d);
    print(str(a));
    print(format("%s | %s", b, d));
    print({7});
    print(["k": 9]);
    print(str({3}));
    print("interp={a} {b} {c} {d}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_local_const_opt_res_print", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "21\n42\nnull\nok: 2\nerror: negative\n42\nnull | error: negative\n{7}\n{k: 9}\n{3}\ninterp=42 null ok: 2 error: negative",
        "stderr:\n{stderr}"
    );

    let bad = "fun main() { const x = 1; x = 2; print(x); }\n";
    let err = compile_to_c(bad).unwrap_err();
    assert!(err.contains("cannot assign to immutable 'let' variable 'x'"), "got:\n{err}");

    let bad_fs = "import core.fs;\nfun main() { let x = fs.readTxt(\"x\"); }\n";
    let err_fs = compile_to_c(bad_fs).unwrap_err();
    assert!(
        err_fs.contains("unknown fs function 'readTxt' (did you mean 'readText'?)"),
        "got:\n{err_fs}"
    );
}

#[test]
fn e2e_fs_text_aliases_asan() {
    let path = std::env::temp_dir().join(format!("cune_fs_text_alias_{}.txt", std::process::id()));
    let path_s = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"
import core.fs;

fun main() -> ! {{
    fs.writeText("{path_s}", "hello")?;
    fs.appendText("{path_s}", " world")?;
    let text = fs.readText("{path_s}")?;
    print(text);
    fs.remove("{path_s}")?;
}}
"#
    );
    let (code, stdout, stderr) = run_c_program_asan("e2e_fs_text_alias", &src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "hello world", "stderr:\n{stderr}");
    let _ = fs::remove_file(&path);
}

#[test]
fn e2e_fs_lines_asan() {
    let path = std::env::temp_dir().join(format!("cune_fs_lines_{}.txt", std::process::id()));
    fs::write(&path, "one\ntwo\n\nfour\n").unwrap();
    let path_s = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"
import core.fs;

fun main() -> ! {{
    let lines = fs.lines("{path_s}")?;
    print(lines.join("|"));
    let missing = fs.lines("{path_s}.missing");
    let fallback = missing or ["fallback"];
    print(fallback.join(","));
}}
"#
    );
    let (code, stdout, stderr) = run_c_program_asan("e2e_fs_lines", &src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "one|two||four\nfallback", "stderr:\n{stderr}");
    let _ = fs::remove_file(&path);
}

#[test]
fn e2e_bytes_type_asan() {
    let src = r#"
fun main() {
    let b = Bytes.new();
    b.append(65);
    b.append(66);
    b.append(67);
    let bs = b.toStr() or "ERR";
    print("len={b.len()} first={b[0]} s={bs}");
    let c = "hello".toBytes();
    let cs = c.toStr() or "ERR";
    print("fromstr={c.len()} {cs}");
    let d = b.slice(1, 3);
    let ds = d.toStr() or "ERR";
    print("slice={ds}");
    let p = b.pop() or -1;
    let left = b.toStr() or "ERR";
    print("pop={p} left={left}");
    print("interp={b.toStr()}");
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_bytes_type", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(
        stdout.trim(),
        "len=3 first=65 s=ABC\nfromstr=5 hello\nslice=BC\npop=67 left=AB\ninterp=ok: AB",
        "stderr:\n{stderr}"
    );
}

#[test]
fn e2e_memory_graph_stress_asan() {
    let src = r#"
class Node(pub let id: int) {
    pub var next: Node? = null;
    pub var peers: [Node] = [];
    pub var tags: {str} = {};
    pub var meta: [str: str] = [:];
}

fun main() {
    let before = gc.live();
    var i = 0;
    for i in 0..250 {
        var a = new Node(i);
        var b = new Node(i + 1);
        a.next = b;
        b.next = a;
        a.peers.append(b);
        b.peers.append(a);
        a.tags.add("a");
        b.tags.add("b");
        a.meta.set("k", "v");
        b.meta.set("k", "w");
        if i % 3 == 0 {
            a.next = null;
            b.next = null;
        } else if i % 3 == 1 {
            a.peers.append(a);
            b.next = null;
        }
    }
    gc.sweep();
    print(gc.live() - before);
}
"#;
    let (code, stdout, stderr) = run_c_program_asan("e2e_memory_graph_stress", src);
    assert_eq!(code, 0, "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout.trim(), "0", "stdout:\n{stdout}\nstderr:\n{stderr}");
}
