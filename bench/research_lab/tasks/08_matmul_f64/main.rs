use std::env;

#[inline]
fn next_lcg(seed: &mut i64) -> i64 {
    *seed = (*seed * 48271) % 2147483647;
    *seed
}

fn main() {
    let mut n: i64 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(384);
    if n < 1 {
        n = 1;
    }
    let nu = n as usize;
    let total_elems = nu * nu;
    let mut seed: i64 = 13_579_135;

    let mut a: Vec<f64> = vec![0.0; total_elems];
    let mut b: Vec<f64> = vec![0.0; total_elems];
    let mut c: Vec<f64> = vec![0.0; total_elems];

    for x in &mut a {
        *x = (next_lcg(&mut seed) % 10_000) as f64 / 10_000.0;
    }
    for x in &mut b {
        *x = (next_lcg(&mut seed) % 10_000) as f64 / 10_000.0;
    }

    // Cache-friendly i-k-j order preserves left-to-right k summation order.
    for i in 0..nu {
        let row_a = i * nu;
        for k in 0..nu {
            let aik = a[row_a + k];
            let row_b = k * nu;
            for j in 0..nu {
                c[row_a + j] = c[row_a + j] + aik * b[row_b + j];
            }
        }
    }

    let mut trace: f64 = 0.0;
    for i in 0..nu {
        trace += c[i * nu + i];
    }
    let mut sum: f64 = 0.0;
    for &v in &c {
        sum += v;
    }
    let corner = c[(nu - 1) * nu + (nu - 1)];

    println!(
        "n={} trace={:.4} sum={:.4} corner={:.4}",
        n, trace, sum, corner
    );
}
