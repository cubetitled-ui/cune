use std::env;

const MOD: i64 = 1_000_000_007;

#[inline]
fn next_lcg(seed: i64) -> i64 {
    (seed * 48271) % 2147483647
}

fn main() {
    let n: usize = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1200)
        .max(1);

    let alpha = b"abcdefgh";
    let mut seed: i64 = 314_159_265;

    let mut a = String::with_capacity(n);
    let mut b = String::with_capacity(n);
    for _ in 0..n {
        seed = next_lcg(seed);
        a.push(alpha[(seed % 8) as usize] as char);
    }
    for _ in 0..n {
        seed = next_lcg(seed);
        b.push(alpha[(seed % 8) as usize] as char);
    }

    let ab = a.as_bytes();
    let bb = b.as_bytes();

    let mut prev: Vec<i64> = (0..=n as i64).collect();
    let mut cur: Vec<i64> = vec![0; n + 1];

    for i in 1..=n {
        cur[0] = i as i64;
        let ca = ab[i - 1];
        for j in 1..=n {
            let cost = if ca == bb[j - 1] { 0 } else { 1 };
            let del = prev[j] + 1;
            let ins = cur[j - 1] + 1;
            let sub = prev[j - 1] + cost;
            let mut best = if del < ins { del } else { ins };
            if sub < best {
                best = sub;
            }
            cur[j] = best;
        }
        std::mem::swap(&mut prev, &mut cur);
    }

    let mut checksum: i64 = 0;
    for j in 0..=n {
        checksum = (checksum + prev[j] * (((j as i64) % 97) + 1)) % MOD;
    }
    println!("n={} dist={} checksum={}", n, prev[n], checksum);
}
