use std::env;
use std::sync::mpsc;
use std::thread;

fn main() {
    const NUM_THREADS: usize = 16;
    let total_msgs: i64 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(200_000)
        .max(0);
    let rounds = total_msgs / (NUM_THREADS as i64);

    let (tx0, mut prev_rx) = mpsc::channel::<i64>();
    let mut handles = Vec::with_capacity(NUM_THREADS - 1);

    for _ in 0..(NUM_THREADS - 1) {
        let rx = prev_rx;
        let (tx, next_rx) = mpsc::channel::<i64>();
        handles.push(thread::spawn(move || loop {
            match rx.recv() {
                Ok(v) if v >= 0 => {
                    if tx.send(v + 1).is_err() {
                        break;
                    }
                }
                _ => {
                    let _ = tx.send(-1);
                    break;
                }
            }
        }));
        prev_rx = next_rx;
    }
    let rx_last = prev_rx;

    let mut token: i64 = 0;
    for _ in 0..rounds {
        tx0.send(token).unwrap();
        let got = rx_last.recv().unwrap();
        token = got + 1;
    }
    tx0.send(-1).unwrap();
    let _ = rx_last.recv().unwrap();

    for h in handles {
        h.join().unwrap();
    }

    println!("hops={} rounds={} threads={}", token, rounds, NUM_THREADS);
}
