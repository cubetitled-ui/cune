use std::collections::HashMap;
use std::env;

#[inline]
fn next_lcg(seed: &mut i64) -> i64 {
    *seed = (*seed * 48271) % 2147483647;
    *seed
}

struct WordCount {
    word: String,
    count: i64,
}

fn main() {
    let num_lines: i64 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(10_000);
    let vocab_size: i64 = 2000;
    let words_per_line: i64 = 20;
    let alpha: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
    let mut seed: i64 = 987_654_321;

    let mut vocab: Vec<String> = Vec::with_capacity(vocab_size as usize);
    for _ in 0..vocab_size {
        let wlen = 3 + (next_lcg(&mut seed) % 8);
        let mut w = String::with_capacity(wlen as usize);
        for _ in 0..wlen {
            let idx = (next_lcg(&mut seed) % 26) as usize;
            w.push(alpha[idx] as char);
        }
        vocab.push(w);
    }

    let mut lines: Vec<String> = Vec::with_capacity(num_lines as usize);
    for _ in 0..num_lines {
        let mut parts: Vec<&str> = Vec::with_capacity(words_per_line as usize);
        for _ in 0..words_per_line {
            let bucket = next_lcg(&mut seed) % 10;
            let idx = if bucket < 7 {
                next_lcg(&mut seed) % 100
            } else if bucket < 9 {
                100 + (next_lcg(&mut seed) % 400)
            } else {
                500 + (next_lcg(&mut seed) % 1500)
            };
            parts.push(&vocab[idx as usize]);
        }
        lines.push(parts.join(" "));
    }

    let mut counts: HashMap<String, i64> = HashMap::new();
    let mut total_words: i64 = 0;
    for line in &lines {
        for w in line.split(' ') {
            *counts.entry(w.to_string()).or_insert(0) += 1;
            total_words += 1;
        }
    }

    let mut entries: Vec<WordCount> = counts
        .into_iter()
        .map(|(word, count)| WordCount { word, count })
        .collect();
    entries.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.word.cmp(&b.word)));

    let top_k = entries.len().min(10);
    let top_str: Vec<String> = entries[..top_k]
        .iter()
        .map(|e| format!("{}:{}", e.word, e.count))
        .collect();
    println!(
        "unique={} total={} top={}",
        entries.len(),
        total_words,
        top_str.join(",")
    );
}
