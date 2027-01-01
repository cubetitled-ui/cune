use std::collections::HashMap;
use std::env;

const MOD: i64 = 1_000_000_007;

#[inline]
fn norm(x: i64) -> i64 {
    let r = x % MOD;
    if r < 0 { r + MOD } else { r }
}

#[inline]
fn next_lcg(seed: &mut i64) -> i64 {
    *seed = (*seed * 48271) % 2147483647;
    *seed
}

fn main() {
    let num_lines: i64 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(60_000);
    let num_keys: i64 = 300;
    let mut seed: i64 = 555_666_777;

    let mut key_names: Vec<String> = Vec::with_capacity(num_keys as usize);
    for k in 0..num_keys {
        key_names.push(format!("key_{}", k));
    }

    let mut lines: Vec<String> = Vec::with_capacity(num_lines as usize);
    for _ in 0..num_lines {
        let mut parts: Vec<String> = Vec::with_capacity(3);
        for j in 0..3 {
            let k = &key_names[(next_lcg(&mut seed) % num_keys) as usize];
            let v = (next_lcg(&mut seed) % 20_000) - 5_000;
            if j == 0 {
                parts.push(format!("  {} , {} ", k, v));
            } else if j == 1 {
                parts.push(format!(" {}  ,  {} ", k, v));
            } else {
                parts.push(format!(" {},{}  ", k, v));
            }
        }
        lines.push(parts.join(";"));
    }

    let mut sums: HashMap<String, i64> = HashMap::new();
    let mut counts: HashMap<String, i64> = HashMap::new();
    let mut records: i64 = 0;
    let mut grand_sum: i64 = 0;

    for line in &lines {
        for part in line.split(';') {
            let kv: Vec<&str> = part.split(',').collect();
            if kv.len() == 2 {
                let k = kv[0].trim();
                let v: i64 = kv[1].trim().parse().unwrap_or(0);
                *sums.entry(k.to_string()).or_insert(0) += v;
                *counts.entry(k.to_string()).or_insert(0) += 1;
                records += 1;
                grand_sum += v;
            }
        }
    }

    let mut keys: Vec<String> = sums.keys().cloned().collect();
    keys.sort_unstable();

    let mut h: i64 = 0;
    for k in &keys {
        let sv = sums[k];
        let cv = counts[k];
        let term = norm(sv + cv * 7);
        h = (h * 31 + term) % MOD;
    }

    if let Some(k0) = keys.first() {
        println!(
            "records={} unique={} grand_sum={} hash={} first={}:{}:{}",
            records,
            keys.len(),
            grand_sum,
            h,
            k0,
            sums[k0],
            counts[k0]
        );
    } else {
        println!("records=0 unique=0 grand_sum=0 hash=0 first=none");
    }
}
