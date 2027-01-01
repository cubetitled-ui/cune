use std::env;

fn main() {
    let n: usize = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(5_000_000);
    if n < 2 {
        println!("count=0 last=0 sum=0");
        return;
    }

    let mut is_prime: Vec<bool> = Vec::new();
    for _ in 0..=n {
        is_prime.push(true);
    }
    is_prime[0] = false;
    is_prime[1] = false;

    let mut p: usize = 2;
    while p * p <= n {
        if is_prime[p] {
            let mut m = p * p;
            while m <= n {
                is_prime[m] = false;
                m += p;
            }
        }
        p += 1;
    }

    let mut primes: Vec<i64> = Vec::new();
    for i in 2..=n {
        if is_prime[i] {
            primes.push(i as i64);
        }
    }

    let mut sum: i64 = 0;
    for &v in &primes {
        sum += v;
    }
    let last = *primes.last().unwrap_or(&0);
    println!("count={} last={} sum={}", primes.len(), last, sum);
}
