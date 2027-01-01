use std::env;

const MOD: i64 = 1_000_000_007;

#[inline]
fn next_lcg(seed: i64) -> i64 {
    (seed * 48271) % 2147483647
}

fn build_lps(pat: &[u8]) -> Vec<usize> {
    let m = pat.len();
    let mut lps = vec![0usize; m];
    let mut len = 0usize;
    let mut i = 1usize;
    while i < m {
        if pat[i] == pat[len] {
            len += 1;
            lps[i] = len;
            i += 1;
        } else if len != 0 {
            len = lps[len - 1];
        } else {
            lps[i] = 0;
            i += 1;
        }
    }
    lps
}

fn kmp_search(text: &[u8], pat: &[u8]) -> (i64, i64) {
    let n = text.len();
    let m = pat.len();
    let lps = build_lps(pat);
    let mut i = 0usize;
    let mut j = 0usize;
    let mut count: i64 = 0;
    let mut first_idx: i64 = -1;
    while i < n {
        if text[i] == pat[j] {
            i += 1;
            j += 1;
            if j == m {
                if first_idx < 0 {
                    first_idx = (i - j) as i64;
                }
                count += 1;
                j = lps[j - 1];
            }
        } else if j != 0 {
            j = lps[j - 1];
        } else {
            i += 1;
        }
    }
    (count, first_idx)
}

fn main() {
    let n: usize = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(2_000_000)
        .max(1);

    let alpha = b"abcd";
    let mut seed: i64 = 998_877_665;
    let mut text = String::with_capacity(n);
    for _ in 0..n {
        seed = next_lcg(seed);
        text.push(alpha[(seed % 4) as usize] as char);
    }
    let tb = text.as_bytes();

    let patterns = ["abacaba", "ababa", "abcab", "aabaab", "bcda", "dcba"];

    let mut total: i64 = 0;
    let mut first_sum: i64 = 0;
    let mut hash: i64 = 0;
    for pat in &patterns {
        let (cnt, first_idx) = kmp_search(tb, pat.as_bytes());
        total += cnt;
        if first_idx >= 0 {
            first_sum += first_idx;
        }
        hash = (hash * 31 + cnt * 7 + (first_idx + 1)) % MOD;
    }

    println!("n={} total={} first_sum={} hash={}", n, total, first_sum, hash);
}
