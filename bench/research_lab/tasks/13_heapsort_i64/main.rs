use std::env;

const MOD: i64 = 1_000_000_007;

#[inline]
fn next_lcg(seed: i64) -> i64 {
    (seed * 48271) % 2147483647
}

#[inline]
fn norm(x: i64) -> i64 {
    let r = x % MOD;
    if r < 0 { r + MOD } else { r }
}

fn sift_down(a: &mut [i64], start: usize, end: usize) {
    let mut root = start;
    loop {
        let child = 2 * root + 1;
        if child >= end {
            break;
        }
        let mut swap_idx = root;
        if a[swap_idx] < a[child] {
            swap_idx = child;
        }
        let right = child + 1;
        if right < end && a[swap_idx] < a[right] {
            swap_idx = right;
        }
        if swap_idx == root {
            break;
        }
        a.swap(root, swap_idx);
        root = swap_idx;
    }
}

fn main() {
    let n: usize = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(200_000)
        .max(1);

    let mut seed: i64 = 112_233_445;
    let mut a: Vec<i64> = Vec::with_capacity(n);
    for _ in 0..n {
        seed = next_lcg(seed);
        let val = ((seed * 1_000_003) % MOD) - 500_000_003;
        a.push(val);
    }

    let mut start = n / 2;
    while start > 0 {
        start -= 1;
        sift_down(&mut a, start, n);
    }
    let mut end = n - 1;
    while end > 0 {
        a.swap(0, end);
        sift_down(&mut a, 0, end);
        end -= 1;
    }

    let mut violations: i64 = 0;
    let mut hash: i64 = 0;
    for i in 0..n {
        if i > 0 && a[i - 1] > a[i] {
            violations += 1;
        }
        hash = norm(hash + norm(a[i]) * (((i as i64) % 97) + 1));
    }

    println!(
        "n={} violations={} hash={} first={} mid={} last={}",
        n,
        violations,
        hash,
        a[0],
        a[n / 2],
        a[n - 1]
    );
}
