use std::env;

const MOD: i64 = 1_000_000_007;

#[inline]
fn next_lcg(seed: &mut i64) -> i64 {
    *seed = (*seed * 48271) % 2147483647;
    *seed
}

struct Item {
    id: i64,
    score: i64,
    tag: i64,
}

fn main() {
    let mut n: i64 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(100_000);
    if n < 1 {
        n = 1;
    }
    let mut seed: i64 = 777_888_999;

    let mut items: Vec<Item> = Vec::with_capacity(n as usize);
    for i in 0..n {
        let score = next_lcg(&mut seed) % 10_000;
        let tag = next_lcg(&mut seed) % 1_000;
        items.push(Item { id: i, score, tag });
    }

    items.sort_unstable_by(|a, b| b.score.cmp(&a.score).then_with(|| a.id.cmp(&b.id)));

    let mut violations: i64 = 0;
    let mut hash: i64 = 0;
    for i in 0..items.len() {
        if i > 0 {
            let prev = &items[i - 1];
            let cur = &items[i];
            if prev.score < cur.score || (prev.score == cur.score && prev.id > cur.id) {
                violations += 1;
            }
        }
        let it = &items[i];
        let val = it.id * 3 + it.score * 7 + it.tag * 13;
        hash = (hash + val * ((i as i64 % 97) + 1)) % MOD;
    }

    let first = &items[0];
    let mid = &items[items.len() / 2];
    let last = &items[items.len() - 1];
    println!(
        "n={} violations={} hash={} first={}:{} mid={}:{} last={}:{}",
        n, violations, hash, first.score, first.id, mid.score, mid.id, last.score, last.id
    );
}
