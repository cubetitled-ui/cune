"""Multi-seed benchmark tasks for cune vs C++ (see run.py).

Every task reads `seed` from argv[1] (and an optional generated data file from
argv[2]), prints `time_ms=<float> CHK <int>` and must produce the same CHK in
both languages for the same seed.
"""

# ---------------------------------------------------------------------------
# common preambles
# ---------------------------------------------------------------------------

CUNE_PRE = """import core.fs;
import core.math;
import core.time;
import core.sys;

"""

CPP_PRE = """#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <string>
#include <unordered_map>
#include <vector>
using namespace std;

static inline int64_t now_ns() {
    return chrono::duration_cast<chrono::nanoseconds>(
        chrono::steady_clock::now().time_since_epoch()).count();
}
static void report(int64_t t0, int64_t t1, long long chk) {
    printf("time_ms=%.6f CHK %lld\\n", double(t1 - t0) / 1e6, chk);
}
"""

CUNE_MAIN = """fun main() -> ! {
    let args = sys.args();
    let seed = parseInt(args[1]) or 1;
__BODY__
}
"""

CPP_MAIN = """int main(int argc, char** argv) {
    long long seed = argc > 1 ? atoll(argv[1]) : 1;
    (void)argc;
__BODY__
}
"""

# ---------------------------------------------------------------------------
# 1. dot product of two float arrays
# ---------------------------------------------------------------------------

CUNE_DOT = """
    let n = 300000;
    var a: [float] = [];
    var b: [float] = [];
    var st = seed;
    for i in 0..n {
        st = (st * 1103515245 + 12345) % 2147483647;
        a.append(float(st % 1000) * 0.001);
        st = (st * 1103515245 + 12345) % 2147483647;
        b.append(float(st % 1000) * 0.001);
    }
    let t0 = time.monotonicNs();
    var dot = 0.0;
    for _r in 0..24 {
        for j in 0..a.len() {
            dot += a[j] * b[j];
        }
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {int(dot)}");
"""

CPP_DOT = """
    const int n = 300000;
    vector<double> a(n), b(n);
    long long st = seed;
    for (int i = 0; i < n; i++) {
        st = (st * 1103515245 + 12345) % 2147483647;
        a[i] = double(st % 1000) * 0.001;
        st = (st * 1103515245 + 12345) % 2147483647;
        b[i] = double(st % 1000) * 0.001;
    }
    int64_t t0 = now_ns();
    double dot = 0.0;
    for (int r = 0; r < 24; r++)
        for (int j = 0; j < n; j++)
            dot += a[j] * b[j];
    int64_t t1 = now_ns();
    report(t0, t1, (long long)dot);
"""

# ---------------------------------------------------------------------------
# 2. 160x160 matmul (flat arrays)
# ---------------------------------------------------------------------------

CUNE_MATMUL = """
    let n = 220;
    var a: [float] = [];
    var b: [float] = [];
    var c: [float] = [];
    for i in 0..(n * n) {
        a.append(float((i * seed + 3) % 17) * 0.1);
        b.append(float((i * seed + 7) % 13) * 0.1);
        c.append(0.0);
    }
    let t0 = time.monotonicNs();
    for i in 0..n {
        for k in 0..n {
            let aik = a[i * n + k];
            if aik != 0.0 {
                let kb = k * n;
                let ib = i * n;
                for j in 0..n {
                    c[ib + j] = c[ib + j] + aik * b[kb + j];
                }
            }
        }
    }
    var total = 0.0;
    for i in 0..(n * n) {
        total += c[i];
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {int(total * 1000.0)}");
"""

CPP_MATMUL = """
    const int n = 220;
    vector<double> a(n * n), b(n * n), c(n * n, 0.0);
    for (int i = 0; i < n * n; i++) {
        a[i] = double((i * seed + 3) % 17) * 0.1;
        b[i] = double((i * seed + 7) % 13) * 0.1;
    }
    int64_t t0 = now_ns();
    for (int i = 0; i < n; i++) {
        for (int k = 0; k < n; k++) {
            double aik = a[i * n + k];
            if (aik != 0.0) {
                int kb = k * n;
                int ib = i * n;
                for (int j = 0; j < n; j++)
                    c[ib + j] = c[ib + j] + aik * b[kb + j];
            }
        }
    }
    double total = 0.0;
    for (int i = 0; i < n * n; i++) total += c[i];
    int64_t t1 = now_ns();
    report(t0, t1, (long long)(total * 1000.0));
"""

# ---------------------------------------------------------------------------
# 3. sieve of Eratosthenes
# ---------------------------------------------------------------------------

CUNE_SIEVE = """
    let limit = 2000000 + (seed % 5) * 100000;
    let t0 = time.monotonicNs();
    var prime: [bool] = [];
    for _i in 0..limit {
        prime.append(true);
    }
    prime[0] = false;
    prime[1] = false;
    var p = 2;
    for p * p < limit {
        if prime[p] {
            var k = p * p;
            for k < limit {
                prime[k] = false;
                k += p;
            }
        }
        p += 1;
    }
    var cnt = 0;
    for i in 0..prime.len() {
        if prime[i] {
            cnt += 1;
        }
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {cnt}");
"""

CPP_SIEVE = """
    const int limit = 2000000 + (seed % 5) * 100000;
    int64_t t0 = now_ns();
    vector<unsigned char> prime(limit, 1);
    prime[0] = 0;
    prime[1] = 0;
    for (int p = 2; p * p < limit; p++) {
        if (prime[p]) {
            for (int k = p * p; k < limit; k += p) prime[k] = 0;
        }
    }
    long long cnt = 0;
    for (int i = 0; i < limit; i++) if (prime[i]) cnt++;
    int64_t t1 = now_ns();
    report(t0, t1, cnt);
"""

# ---------------------------------------------------------------------------
# 4. recursive fib
# ---------------------------------------------------------------------------

CUNE_FIB = """fun main() -> ! {
    let args = sys.args();
    let seed = parseInt(args[1]) or 1;
    let n = 36 + (seed % 3);
    let t0 = time.monotonicNs();
    let res = fib(n);
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {res}");
}

fun fib(n: int) -> int {
    if n < 2 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}
"""

CPP_FIB = """
    const int n = 36 + (seed % 3);
    auto fib = [](auto&& self, int x) -> long long {
        if (x < 2) return x;
        return self(self, x - 1) + self(self, x - 2);
    };
    int64_t t0 = now_ns();
    long long res = fib(fib, n);
    int64_t t1 = now_ns();
    report(t0, t1, res);
"""

# ---------------------------------------------------------------------------
# 5. n-body
# ---------------------------------------------------------------------------

CUNE_NBODY = """
    let nb = 128;
    var px: [float] = [];
    var py: [float] = [];
    var pz: [float] = [];
    var vx: [float] = [];
    var vy: [float] = [];
    var vz: [float] = [];
    var mass: [float] = [];
    for i in 0..nb {
        px.append(float(i % 16) * 0.5 + float(seed % 7) * 0.01);
        py.append(float(i / 16) * 0.5);
        pz.append(float(i % 7) * 0.2);
        vx.append(0.0);
        vy.append(0.0);
        vz.append(0.0);
        mass.append(1.0 + float(i % 5) * 0.25);
    }
    let t0 = time.monotonicNs();
    let dt = 0.01;
    for _step in 0..800 {
        for i in 0..nb {
            var fx = 0.0;
            var fy = 0.0;
            var fz = 0.0;
            let xi = px[i];
            let yi = py[i];
            let zi = pz[i];
            for j in 0..nb {
                let dx = px[j] - xi;
                let dy = py[j] - yi;
                let dz = pz[j] - zi;
                let d2 = dx * dx + dy * dy + dz * dz + 0.01;
                let inv = 1.0 / (d2 * math.sqrt(d2));
                let s = mass[j] * inv;
                fx += dx * s;
                fy += dy * s;
                fz += dz * s;
            }
            vx[i] = vx[i] + fx * dt;
            vy[i] = vy[i] + fy * dt;
            vz[i] = vz[i] + fz * dt;
        }
        for i in 0..nb {
            px[i] = px[i] + vx[i] * dt;
            py[i] = py[i] + vy[i] * dt;
            pz[i] = pz[i] + vz[i] * dt;
        }
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {int((px[0] + py[0] + pz[0]) * 1000.0)}");
"""

CPP_NBODY = """
    const int nb = 128;
    vector<double> px(nb), py(nb), pz(nb), vx(nb, 0.0), vy(nb, 0.0), vz(nb, 0.0), mass(nb);
    for (int i = 0; i < nb; i++) {
        px[i] = double(i % 16) * 0.5 + double(seed % 7) * 0.01;
        py[i] = double(i / 16) * 0.5;
        pz[i] = double(i % 7) * 0.2;
        mass[i] = 1.0 + double(i % 5) * 0.25;
    }
    int64_t t0 = now_ns();
    const double dt = 0.01;
    for (int step = 0; step < 800; step++) {
        for (int i = 0; i < nb; i++) {
            double fx = 0.0, fy = 0.0, fz = 0.0;
            double xi = px[i], yi = py[i], zi = pz[i];
            for (int j = 0; j < nb; j++) {
                double dx = px[j] - xi, dy = py[j] - yi, dz = pz[j] - zi;
                double d2 = dx*dx + dy*dy + dz*dz + 0.01;
                double inv = 1.0 / (d2 * sqrt(d2));
                double s = mass[j] * inv;
                fx += dx * s; fy += dy * s; fz += dz * s;
            }
            vx[i] += fx * dt; vy[i] += fy * dt; vz[i] += fz * dt;
        }
        for (int i = 0; i < nb; i++) {
            px[i] += vx[i] * dt; py[i] += vy[i] * dt; pz[i] += vz[i] * dt;
        }
    }
    int64_t t1 = now_ns();
    report(t0, t1, (long long)((px[0] + py[0] + pz[0]) * 1000.0));
"""

# ---------------------------------------------------------------------------
# 6. records: class allocation, filter, sort, top-10
# ---------------------------------------------------------------------------

CUNE_RECORDS = """
    let t0 = time.monotonicNs();
    var recs: [Record] = [];
    var st = seed;
    for i in 0..120000 {
        st = (st * 1103515245 + 12345) % 2147483647;
        recs.append(new Record(i, float(st % 10000) * 0.1, i % 3 != 0, "tag-{i % 10}"));
    }
    var scores: [float] = [];
    for i in 0..recs.len() {
        let r = recs[i];
        if r.active {
            scores.append(r.score);
        }
    }
    scores.sort();
    var top10 = 0.0;
    let n = scores.len();
    for i in (n - 10)..n {
        top10 += scores[i];
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {n}:{int(top10 * 10.0)}");
"""

CUNE_RECORDS_CLASS = """class Record(pub let id: int, pub let score: float, pub let active: bool, pub let tag: str);

"""

CPP_RECORDS = """
    struct Record { int id; double score; bool active; string tag; };
    int64_t t0 = now_ns();
    vector<Record> recs;
    recs.reserve(120000);
    long long st = seed;
    for (int i = 0; i < 120000; i++) {
        st = (st * 1103515245 + 12345) % 2147483647;
        recs.push_back({i, double(st % 10000) * 0.1, i % 3 != 0, "tag-" + to_string(i % 10)});
    }
    vector<double> scores;
    for (int i = 0; i < (int)recs.size(); i++) {
        const Record& r = recs[i];
        if (r.active) scores.push_back(r.score);
    }
    sort(scores.begin(), scores.end());
    double top10 = 0.0;
    int n = (int)scores.size();
    for (int i = n - 10; i < n; i++) top10 += scores[i];
    int64_t t1 = now_ns();
    printf("time_ms=%.6f CHK %d:%lld\\n", double(t1 - t0) / 1e6, n, (long long)(int(top10 * 10.0)));
"""

# ---------------------------------------------------------------------------
# 7. AST build + eval
# ---------------------------------------------------------------------------

CUNE_AST_CLASSES = """class Parser(pub var pos: int, pub let s: str);
class Node(pub let op: int, pub let val: int, pub let l: Node?, pub let r: Node?);

"""

CUNE_AST_FUNCS = """
fun skipSpaces(var p: Parser) {
    for p.pos < p.s.len() && p.s[p.pos] == " " {
        p.pos += 1;
    }
}

fun parseNum(var p: Parser) -> Node {
    skipSpaces(p);
    var v = 0;
    for p.pos < p.s.len() {
        let ch = p.s[p.pos];
        if ch >= "0" && ch <= "9" {
            v = v * 10 + (parseInt(ch) or 0);
            p.pos += 1;
        } else {
            break;
        }
    }
    return new Node(0, v, null, null);
}

fun parseMul(var p: Parser) -> Node {
    var left = parseNum(p);
    for true {
        skipSpaces(p);
        if p.pos >= p.s.len() || p.s[p.pos] != "*" {
            break;
        }
        p.pos += 1;
        let right = parseNum(p);
        left = new Node(3, 0, left, right);
    }
    return left;
}

fun parseAdd(var p: Parser) -> Node {
    var left = parseMul(p);
    for true {
        skipSpaces(p);
        if p.pos >= p.s.len() {
            break;
        }
        let ch = p.s[p.pos];
        if ch != "+" && ch != "-" {
            break;
        }
        p.pos += 1;
        let right = parseMul(p);
        if ch == "+" {
            left = new Node(1, 0, left, right);
        } else {
            left = new Node(2, 0, left, right);
        }
    }
    return left;
}

fun evalNode(n: Node) -> int {
    if n.op == 0 {
        return n.val;
    }
    var lv = 0;
    var rv = 0;
    if let l = n.l {
        lv = evalNode(l);
    }
    if let r = n.r {
        rv = evalNode(r);
    }
    if n.op == 1 {
        return lv + rv;
    }
    if n.op == 2 {
        return lv - rv;
    }
    return lv * rv;
}
"""

CUNE_AST_MAIN = """
    var st = seed;
    var acc = 0;
    let t0 = time.monotonicNs();
    for k in 0..12000 {
        st = (st * 1103515245 + 12345) % 2147483647;
        let a = st % 90 + 1;
        st = (st * 1103515245 + 12345) % 2147483647;
        let b = st % 90 + 1;
        st = (st * 1103515245 + 12345) % 2147483647;
        let c = st % 90 + 1;
        let s = "{a} + {b} * {c} - {a % 7 + 1}";
        let p = new Parser(0, s);
        let node = parseAdd(p);
        acc += evalNode(node);
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {acc}");
"""

CPP_AST = """
    struct Node { int op; long long val; Node* l; Node* r; };
    struct Parser { int pos; const string& s; };
    auto skip = [](Parser& p) {
        while (p.pos < (int)p.s.size() && p.s[p.pos] == ' ') p.pos++;
    };
    auto parseNum = [&](auto&& self, Parser& p) -> Node* {
        skip(p);
        long long v = 0;
        while (p.pos < (int)p.s.size()) {
            char ch = p.s[p.pos];
            if (ch >= '0' && ch <= '9') { v = v * 10 + (ch - '0'); p.pos++; } else break;
        }
        return new Node{0, v, nullptr, nullptr};
    };
    auto parseMul = [&](auto&& self, Parser& p) -> Node* {
        Node* left = parseNum(parseNum, p);
        while (true) {
            skip(p);
            if (p.pos >= (int)p.s.size() || p.s[p.pos] != '*') break;
            p.pos++;
            Node* right = parseNum(parseNum, p);
            left = new Node{3, 0, left, right};
        }
        return left;
    };
    auto parseAdd = [&](auto&& self, Parser& p) -> Node* {
        Node* left = parseMul(parseMul, p);
        while (true) {
            skip(p);
            if (p.pos >= (int)p.s.size()) break;
            char ch = p.s[p.pos];
            if (ch != '+' && ch != '-') break;
            p.pos++;
            Node* right = parseMul(parseMul, p);
            left = new Node{ch == '+' ? 1 : 2, 0, left, right};
        }
        return left;
    };
    auto evalNode = [&](auto&& self, Node* n) -> long long {
        if (n->op == 0) return n->val;
        long long lv = 0, rv = 0;
        if (n->l) lv = self(self, n->l);
        if (n->r) rv = self(self, n->r);
        if (n->op == 1) return lv + rv;
        if (n->op == 2) return lv - rv;
        return lv * rv;
    };
    auto freeNode = [&](auto&& self, Node* n) -> void {
        if (!n) return;
        self(self, n->l); self(self, n->r);
        delete n;
    };
    long long st = seed;
    long long acc = 0;
    int64_t t0 = now_ns();
    for (int k = 0; k < 12000; k++) {
        st = (st * 1103515245 + 12345) % 2147483647;
        long long a = st % 90 + 1;
        st = (st * 1103515245 + 12345) % 2147483647;
        long long b = st % 90 + 1;
        st = (st * 1103515245 + 12345) % 2147483647;
        long long c = st % 90 + 1;
        string s = to_string(a) + " + " + to_string(b) + " * " + to_string(c) + " - " + to_string(a % 7 + 1);
        Parser p{0, s};
        Node* node = parseAdd(parseAdd, p);
        acc += evalNode(evalNode, node);
        freeNode(freeNode, node);
    }
    int64_t t1 = now_ns();
    report(t0, t1, acc);
"""

# ---------------------------------------------------------------------------
# 8. Map<str, int> churn
# ---------------------------------------------------------------------------

CUNE_MAP = """
    var mp: [str: int] = [:];
    long_marker: {
    var st = seed;
    for i in 0..100000 {
        st = (st * 1103515245 + 12345) % 2147483647;
        let k = "k{st % 50000}";
        let prev = mp.get(k) or 0;
        mp[k] = prev + (st % 7) + 1;
    }
    var sum = 0;
    for i in 0..50000 {
        let k = "k{i}";
        sum += mp.get(k) or 0;
    }
    }
    let t0 = time.monotonicNs();
    var tsum = 0;
    for i in 0..50000 {
        let k = "k{i}";
        tsum += mp.get(k) or 0;
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {tsum + mp.len()}");
"""

CUNE_MAP_MAIN = """
    var mp: [str: int] = [:];
    var st = seed;
    for i in 0..200000 {
        st = (st * 1103515245 + 12345) % 2147483647;
        let k = "k{st % 50000}";
        let prev = mp.get(k) or 0;
        mp[k] = prev + (st % 7) + 1;
    }
    let t0 = time.monotonicNs();
    var sum = 0;
    for i in 0..100000 {
        let k = "k{i}";
        sum += mp.get(k) or 0;
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {sum + mp.len()}");
"""

CPP_MAP = """
    unordered_map<string, long long> mp;
    long long st = seed;
    for (int i = 0; i < 200000; i++) {
        st = (st * 1103515245 + 12345) % 2147483647;
        string k = "k" + to_string(st % 50000);
        mp[k] += (st % 7) + 1;
    }
    int64_t t0 = now_ns();
    long long sum = 0;
    for (int i = 0; i < 100000; i++) {
        string k = "k" + to_string(i);
        auto it = mp.find(k);
        if (it != mp.end()) sum += it->second;
    }
    int64_t t1 = now_ns();
    report(t0, t1, sum + (long long)mp.size());
"""

# ---------------------------------------------------------------------------
# 9. sort + graph BFS
# ---------------------------------------------------------------------------

CUNE_SORT_GRAPH = """
    var xs: [int] = [];
    var st = seed;
    for _i in 0..200000 {
        st = (st * 1103515245 + 12345) % 2147483647;
        xs.append(st);
    }
    let t0 = time.monotonicNs();
    xs.sort();
    var sum = xs[0] + xs[100000] + xs[199999];
    let vn = 40000;
    let deg = 6;
    var adj: [int] = [];
    st = seed * 3 + 1;
    for u in 0..vn {
        for _e in 0..deg {
            st = (st * 1103515245 + 12345) % 2147483647;
            let v = (u + 1 + st % 250) % vn;
            adj.append(v);
        }
    }
    var dist: [int] = [];
    for _i in 0..vn {
        dist.append(-1);
    }
    var q: [int] = [];
    dist[0] = 0;
    q.append(0);
    var head = 0;
    var maxd = 0;
    for head < q.len() {
        let u = q[head];
        head += 1;
        let du = dist[u];
        if du > maxd {
            maxd = du;
        }
        let base = u * deg;
        for e in 0..deg {
            let v = adj[base + e];
            if dist[v] == -1 {
                dist[v] = du + 1;
                q.append(v);
            }
        }
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {sum + head + maxd}");
"""

CPP_SORT_GRAPH = """
    vector<long long> xs;
    xs.reserve(200000);
    long long st = seed;
    for (int i = 0; i < 200000; i++) {
        st = (st * 1103515245 + 12345) % 2147483647;
        xs.push_back(st);
    }
    int64_t t0 = now_ns();
    sort(xs.begin(), xs.end());
    long long sum = xs[0] + xs[100000] + xs[199999];
    const int vn = 40000, deg = 6;
    vector<int> adj;
    adj.reserve(vn * deg);
    st = seed * 3 + 1;
    for (int u = 0; u < vn; u++) {
        for (int e = 0; e < deg; e++) {
            st = (st * 1103515245 + 12345) % 2147483647;
            int v = (u + 1 + st % 250) % vn;
            adj.push_back(v);
        }
    }
    vector<int> dist(vn, -1);
    vector<int> q;
    q.reserve(vn);
    dist[0] = 0;
    q.push_back(0);
    int head = 0, maxd = 0;
    while (head < (int)q.size()) {
        int u = q[head++];
        int du = dist[u];
        if (du > maxd) maxd = du;
        int base = u * deg;
        for (int e = 0; e < deg; e++) {
            int v = adj[base + e];
            if (dist[v] == -1) { dist[v] = du + 1; q.push_back(v); }
        }
    }
    int64_t t1 = now_ns();
    report(t0, t1, sum + head + maxd);
"""

# ---------------------------------------------------------------------------
# 10. CSV aggregation over a generated file
# ---------------------------------------------------------------------------

CUNE_CSV = """
    let path = args[2];
    let t0 = time.monotonicNs();
    let text = fs.read(path) or fail "read";
    let lines = text.lines();
    var sums: [str: float] = [:];
    var counts: [str: int] = [:];
    var total = 0.0;
    for i in 0..lines.len() {
        let parts = lines[i].split(",");
        if parts.len() < 4 {
            continue;
        }
        let reg = parts[1];
        let q = parseInt(parts[2]) or 0;
        let p = parseFloat(parts[3]) or 0.0;
        let v = float(q) * p;
        total += v;
        counts[reg] = (counts.get(reg) or 0) + 1;
        sums[reg] = (sums.get(reg) or 0.0) + v;
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {int(total) + counts.len() * 1000000 + lines.len()}");
"""

CPP_CSV = """
    const char* path = argv[2];
    int64_t t0 = now_ns();
    ifstream f(path);
    if (!f) { fprintf(stderr, "read fail\\n"); return 1; }
    unordered_map<string, double> sums;
    unordered_map<string, int> counts;
    string line;
    double total = 0.0;
    long long nlines = 0;
    while (getline(f, line)) {
        nlines++;
        size_t p1 = line.find(',');
        if (p1 == string::npos) continue;
        size_t p2 = line.find(',', p1 + 1);
        if (p2 == string::npos) continue;
        size_t p3 = line.find(',', p2 + 1);
        if (p3 == string::npos) continue;
        string reg = line.substr(p1 + 1, p2 - p1 - 1);
        long long q = 0;
        for (size_t i = p2 + 1; i < p3; i++) q = q * 10 + (line[i] - '0');
        double p = strtod(line.c_str() + p3 + 1, nullptr);
        double v = double(q) * p;
        total += v;
        counts[reg] += 1;
        sums[reg] += v;
    }
    int64_t t1 = now_ns();
    long long chk = (long long)total + (long long)counts.size() * 1000000LL + nlines;
    report(t0, t1, chk);
"""

# ---------------------------------------------------------------------------
# 11. log scan over a generated file
# ---------------------------------------------------------------------------

CUNE_LOG = """
    let path = args[2];
    let t0 = time.monotonicNs();
    let text = fs.read(path) or fail "read";
    let lines = text.lines();
    var counts: [str: int] = [:];
    var total = 0;
    var latSum = 0;
    for i in 0..lines.len() {
        let parts = lines[i].split(" ");
        if parts.len() < 5 {
            continue;
        }
        let st = parseInt(parts[3]) or 0;
        if st >= 400 {
            let ep = parts[2];
            counts[ep] = (counts.get(ep) or 0) + 1;
            total += 1;
            latSum += parseInt(parts[4]) or 0;
        }
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {total * 100000 + latSum + counts.len()}");
"""

CPP_LOG = """
    const char* path = argv[2];
    int64_t t0 = now_ns();
    ifstream f(path);
    if (!f) { fprintf(stderr, "read fail\\n"); return 1; }
    unordered_map<string, int> counts;
    string line;
    long long total = 0, latSum = 0;
    while (getline(f, line)) {
        // fields: ts GET path status lat
        size_t p = 0;
        int field = 0;
        size_t st_pos = 0, st_end = 0, ep_pos = 0, ep_end = 0, lat_pos = 0;
        size_t n = line.size();
        while (p <= n) {
            size_t sp = line.find(' ', p);
            if (sp == string::npos) sp = n;
            if (field == 2) { ep_pos = p; ep_end = sp; }
            if (field == 3) { st_pos = p; st_end = sp; }
            if (field == 4) { lat_pos = p; }
            field++;
            if (sp == n) break;
            p = sp + 1;
        }
        long long st = 0;
        for (size_t i = st_pos; i < st_end; i++) st = st * 10 + (line[i] - '0');
        if (st >= 400) {
            string ep = line.substr(ep_pos, ep_end - ep_pos);
            counts[ep]++;
            total++;
            long long lat = 0;
            for (size_t i = lat_pos; i < n; i++) lat = lat * 10 + (line[i] - '0');
            latSum += lat;
        }
    }
    int64_t t1 = now_ns();
    report(t0, t1, total * 100000 + latSum + (long long)counts.size());
"""

# ---------------------------------------------------------------------------
# 12. string ops
# ---------------------------------------------------------------------------

CUNE_STR = """
    var st = seed;
    var acc = 0;
    let t0 = time.monotonicNs();
    for _k in 0..80000 {
        st = (st * 1103515245 + 12345) % 2147483647;
        let a = st % 1000;
        st = (st * 1103515245 + 12345) % 2147483647;
        let b = st % 1000;
        let s = "  item-{a}-{b}  ";
        let t = s.trim();
        let u = t.upper();
        let l = t.lower();
        if u.startsWith("ITEM-") {
            acc += 1;
        }
        if l.contains("-{a}-") {
            acc += 2;
        }
        let parts = t.split("-");
        acc += parts.len();
        let r = t.replace("-", ":");
        acc += r.len();
        let joined = parts.join("/");
        acc += joined.len();
        let sl = t.slice(4, 8);
        acc += sl.len();
        if t.endsWith("{b}") {
            acc += 3;
        }
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {acc}");
"""

CPP_STR = """
    long long st = seed;
    long long acc = 0;
    int64_t t0 = now_ns();
    for (int k = 0; k < 80000; k++) {
        st = (st * 1103515245 + 12345) % 2147483647;
        long long a = st % 1000;
        st = (st * 1103515245 + 12345) % 2147483647;
        long long b = st % 1000;
        string s = "  item-" + to_string(a) + "-" + to_string(b) + "  ";
        size_t l = s.find_first_not_of(" \\t\\n\\r");
        size_t r0 = s.find_last_not_of(" \\t\\n\\r");
        string t = s.substr(l, r0 - l + 1);
        string u = t, lo = t;
        for (auto& ch : u) ch = toupper((unsigned char)ch);
        for (auto& ch : lo) ch = tolower((unsigned char)ch);
        if (u.rfind("ITEM-", 0) == 0) acc += 1;
        if (lo.find("-" + to_string(a) + "-") != string::npos) acc += 2;
        vector<string> parts;
        size_t p = 0;
        while (true) {
            size_t d = t.find('-', p);
            if (d == string::npos) { parts.push_back(t.substr(p)); break; }
            parts.push_back(t.substr(p, d - p));
            p = d + 1;
        }
        acc += (long long)parts.size();
        string r = t;
        for (size_t i = 0; i < r.size(); i++) if (r[i] == '-') r[i] = ':';
        acc += (long long)r.size();
        string joined;
        for (size_t i = 0; i < parts.size(); i++) { if (i) joined += '/'; joined += parts[i]; }
        acc += (long long)joined.size();
        string sl = t.substr(4, 4);
        acc += (long long)sl.size();
        string suf = to_string(b);
        if (t.size() >= suf.size() && t.compare(t.size() - suf.size(), suf.size(), suf) == 0) acc += 3;
    }
    int64_t t1 = now_ns();
    report(t0, t1, acc);
"""

# ---------------------------------------------------------------------------
# 13. word frequency
# ---------------------------------------------------------------------------

CUNE_WORDS = """
    let t0 = time.monotonicNs();
    var text = "";
    for i in 0..200000 {
        if i > 0 {
            text += " ";
        }
        text += "w{(i * 7 + seed) % 100}";
    }
    let words = text.split(" ");
    var freq: [str: int] = [:];
    for i in 0..words.len() {
        let w = words[i];
        let prev = freq.get(w) or 0;
        freq[w] = prev + 1;
    }
    var best = 0;
    for k in freq.keys() {
        let c = freq.get(k) or 0;
        if c > best {
            best = c;
        }
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {best * 1000 + freq.len()}");
"""

CPP_WORDS = """
    int64_t t0 = now_ns();
    string text;
    for (int i = 0; i < 200000; i++) {
        if (i > 0) text.push_back(' ');
        text += "w";
        text += to_string((long long)(i * 7 + seed) % 100);
    }
    unordered_map<string, long long> freq;
    size_t pos = 0;
    while (pos <= text.size()) {
        size_t sp = text.find(' ', pos);
        if (sp == string::npos) { freq[text.substr(pos)]++; break; }
        freq[text.substr(pos, sp - pos)]++;
        pos = sp + 1;
    }
    long long best = 0;
    for (auto& kv : freq) if (kv.second > best) best = kv.second;
    int64_t t1 = now_ns();
    report(t0, t1, best * 1000 + (long long)freq.size());
"""

# ---------------------------------------------------------------------------
# 14. JSON-lines extraction via string ops
# ---------------------------------------------------------------------------

CUNE_JSONL = """
    let path = args[2];
    let t0 = time.monotonicNs();
    let text = fs.read(path) or fail "read";
    let lines = text.lines();
    var totalMs = 0;
    var clicks = 0;
    var views = 0;
    for i in 0..lines.len() {
        let parts = lines[i].split("\\"");
        if parts.len() < 7 {
            continue;
        }
        let ty = parts[5];
        let msField = parts[6];
        let msStr = msField.slice(1, msField.len() - 1);
        let ms = parseInt(msStr) or 0;
        totalMs += ms;
        if ty == "click" {
            clicks += 1;
        } else {
            views += 1;
        }
    }
    let t1 = time.monotonicNs();
    print("time_ms={float(t1 - t0) / 1000000.0} CHK {totalMs + clicks * 100000 + views}");
"""

CPP_JSONL = """
    const char* path = argv[2];
    int64_t t0 = now_ns();
    ifstream f(path);
    if (!f) { fprintf(stderr, "read fail\\n"); return 1; }
    string line;
    long long totalMs = 0, clicks = 0, views = 0;
    while (getline(f, line)) {
        vector<string> parts;
        size_t p = 0;
        while (true) {
            size_t q = line.find('"', p);
            if (q == string::npos) { parts.push_back(line.substr(p)); break; }
            parts.push_back(line.substr(p, q - p));
            p = q + 1;
        }
        if (parts.size() < 7) continue;
        string ty = parts[5];
        string msField = parts[6];
        string msStr = msField.substr(1, msField.size() - 2);
        long long ms = atoll(msStr.c_str());
        totalMs += ms;
        if (ty == "click") clicks++; else views++;
    }
    int64_t t1 = now_ns();
    report(t0, t1, totalMs + clicks * 100000 + views);
"""

# ---------------------------------------------------------------------------
# registry
# ---------------------------------------------------------------------------

TASKS = {
    "dot": {
        "cune": CUNE_DOT,
        "cpp": CPP_DOT,
    },
    "matmul": {
        "cune": CUNE_MATMUL,
        "cpp": CPP_MATMUL,
    },
    "sieve": {
        "cune": CUNE_SIEVE,
        "cpp": CPP_SIEVE,
    },
    "fib": {
        "cune": CUNE_FIB,
        "cpp": CPP_FIB,
        "cune_append_after_main": True,
    },
    "nbody": {
        "cune": CUNE_NBODY,
        "cpp": CPP_NBODY,
    },
    "records": {
        "cune": CUNE_RECORDS,
        "cune_prefix": CUNE_RECORDS_CLASS,
        "cpp": CPP_RECORDS,
    },
    "ast_eval": {
        "cune": CUNE_AST_MAIN,
        "cune_prefix": CUNE_AST_CLASSES,
        "cune_append_after_main": CUNE_AST_FUNCS,
        "cpp": CPP_AST,
    },
    "map_kv": {
        "cune": CUNE_MAP_MAIN,
        "cpp": CPP_MAP,
    },
    "sort_graph": {
        "cune": CUNE_SORT_GRAPH,
        "cpp": CPP_SORT_GRAPH,
    },
    "csv_agg": {
        "cune": CUNE_CSV,
        "cpp": CPP_CSV,
        "data": "csv",
    },
    "log_scan": {
        "cune": CUNE_LOG,
        "cpp": CPP_LOG,
        "data": "log",
    },
    "str_ops": {
        "cune": CUNE_STR,
        "cpp": CPP_STR,
    },
    "word_freq": {
        "cune": CUNE_WORDS,
        "cpp": CPP_WORDS,
    },
    "json_lines": {
        "cune": CUNE_JSONL,
        "cpp": CPP_JSONL,
        "data": "jsonl",
    },
}


def cune_source(task):
    t = TASKS[task]
    body = t["cune"]
    pre = CUNE_PRE + t.get("cune_prefix", "")
    # `cune_append_after_main is True` means the body already contains a full
    # `fun main()` (e.g. fib, which also defines a helper function).
    if t.get("cune_append_after_main") is True:
        return pre + body
    src = pre + CUNE_MAIN.replace("__BODY__", body)
    if t.get("cune_append_after_main"):
        src += t["cune_append_after_main"]
    return src


def cpp_source(task):
    return CPP_PRE + CPP_MAIN.replace("__BODY__", TASKS[task]["cpp"])
