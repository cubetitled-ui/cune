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
        .unwrap_or(200_000);
    if n < 4 {
        n = 4;
    }
    const MOD: i64 = 1_000_000_007;

    let mut seed: i64 = 1_234_567;
    let nu = n as usize;
    let mut offsets: Vec<i64> = Vec::with_capacity(nu + 1);
    let mut edges: Vec<i64> = Vec::new();

    for _ in 0..nu {
        offsets.push(edges.len() as i64);
        let deg = 4 + (next_lcg(&mut seed) % 5);
        for _ in 0..deg {
            let v = next_lcg(&mut seed) % n;
            edges.push(v);
        }
    }
    offsets.push(edges.len() as i64);

    let mut dist: Vec<i64> = vec![-1; nu];
    let mut queue: Vec<i64> = Vec::new();
    let sources = [0_i64, n / 4, n / 2, (3 * n) / 4];

    let mut total_reached: i64 = 0;
    let mut total_dist: i64 = 0;
    let mut max_dist_all: i64 = 0;
    let mut weighted: i64 = 0;

    for &src in &sources {
        for d in &mut dist {
            *d = -1;
        }
        queue.clear();
        dist[src as usize] = 0;
        queue.push(src);

        let mut head = 0usize;
        while head < queue.len() {
            let u = queue[head] as usize;
            head += 1;
            let du = dist[u];
            let start = offsets[u] as usize;
            let end = offsets[u + 1] as usize;
            for e in start..end {
                let v = edges[e] as usize;
                if dist[v] == -1 {
                    dist[v] = du + 1;
                    queue.push(v as i64);
                }
            }
        }

        let reached = queue.len() as i64;
        let mut max_d: i64 = 0;
        let mut sum_d: i64 = 0;
        for i in 0..nu {
            let d = dist[i];
            if d >= 0 {
                sum_d += d;
                if d > max_d {
                    max_d = d;
                }
                weighted = (weighted + ((i as i64) % 997) * d) % MOD;
            }
        }
        total_reached += reached;
        total_dist += sum_d;
        if max_d > max_dist_all {
            max_dist_all = max_d;
        }
    }

    println!(
        "nodes={} edges={} reached={} max_dist={} dist_sum={} weighted={}",
        n,
        edges.len(),
        total_reached,
        max_dist_all,
        total_dist,
        weighted
    );
}
