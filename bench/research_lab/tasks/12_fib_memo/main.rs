use std::collections::HashMap;
use std::env;

const MOD: i64 = 1_000_000_007;

#[inline]
fn next_lcg(seed: i64) -> i64 {
    (seed * 48271) % 2147483647
}

fn rec(k: i64, memo: &mut HashMap<i64, i64>) -> i64 {
    if k <= 2 {
        return k;
    }
    if let Some(&v) = memo.get(&k) {
        return v;
    }
    let a = rec(k / 2, memo);
    let b = rec(k / 3, memo);
    let c = rec((k * 2) / 3, memo);
    let val = (a + b + c + (k % 97)) % MOD;
    memo.insert(k, val);
    val
}

fn main() {
    let queries: i64 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(20_000)
        .max(1);

    let mut seed: i64 = 246_813_579;
    let mut memo: HashMap<i64, i64> = HashMap::new();
    let mut total: i64 = 0;

    for _ in 0..queries {
        seed = next_lcg(seed);
        let k = 1 + (seed % 10_000_000);
        total = (total + rec(k, &mut memo)) % MOD;
    }

    println!("queries={} unique={} sum={}", queries, memo.len(), total);
}
