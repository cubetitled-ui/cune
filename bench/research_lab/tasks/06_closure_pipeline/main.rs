use std::env;

const MOD: i64 = 1_000_000_007;

#[inline]
fn next_lcg(seed: &mut i64) -> i64 {
    *seed = (*seed * 48271) % 2147483647;
    *seed
}

fn main() {
    let rounds: i64 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);
    let n: usize = 100_000;
    let mut seed: i64 = 20_261_229;

    let mut xs: Vec<i64> = Vec::with_capacity(n);
    for _ in 0..n {
        xs.push((next_lcg(&mut seed) % 100_000) + 1);
    }

    let mut total: i64 = 0;
    for r in 0..rounds {
        let scale = 3 + (r % 7);
        let offset = 11 + ((r * 13) % 97);
        let modulus = 10_007 + (r % 5) * 100;
        let thresh = 2_500 + ((r * 211) % 5_000);
        let bias = 5 + (r % 19);
        let factor = 2 + (r % 5);

        let acc = xs
            .iter()
            .copied()
            .map(|x| ((x * scale + offset) % modulus) + bias)
            .filter(|&x| (x % 2 == 0) || (x > thresh))
            .map(|x| (x * (scale + 1) + bias) % 100_003)
            .fold(0_i64, |acc, x| (acc + x * factor) % MOD);

        total = (total + acc) % MOD;
    }

    println!("n={} rounds={} total={}", n, rounds, total);
}
