//! Synthetic URL-extraction workload (no prod data, no network).
//! Reuses the hand-rolled median-of-7 pattern of bench_emoji_analyzer:
//! `cargo run --locked --release --example bench_url_targets`

use std::hint::black_box;
use std::time::Instant;

use teloxide_url::{find, find_urls};

fn measure(label: &str, text: &str, iterations: usize) {
    let mut total = 0_usize;
    let mut samples = Vec::with_capacity(7);
    for _ in 0..7 {
        let started = Instant::now();
        for _ in 0..iterations {
            let found = find(black_box(text));
            total = total.saturating_add(found.len());
        }
        samples.push(started.elapsed());
    }
    samples.sort_unstable();
    let elapsed = samples[3];
    let bytes = text.len().saturating_mul(iterations);
    println!(
        "{label}: {} bytes, median of 7 x {iterations} iterations: {:?}, {:.1} MiB/s, {total} found across all samples",
        text.len(),
        elapsed,
        bytes as f64 / elapsed.as_secs_f64() / (1024.0 * 1024.0),
    );
}

fn main() {
    let sentences = [
        "Смотри https://example.com/news?from=chat#top и tg://resolve?domain=example_name ещё https://sub.example.org/a/b. ",
        "Обычный текст без ссылок, только слова и !!!! пунктуация........ ",
        "Почта user@example.com, хост example.net/path_(x), айпи http://[2001:db8::1]/u, 😀 эмодзи перед https://emoji.example/путь?q=😀. ",
    ];
    let mut text = String::new();
    while text.len() + sentences[0].len() <= 32 * 1024 {
        text.push_str(sentences[text.len() / sentences[0].len() % sentences.len()]);
    }
    let _ = find_urls(&text);
    measure("url-mixed-32k", &text, 200);

    let dense = "https://a.example/1 @user_name #tag $CASH /start ".repeat(700);
    measure("url-dense", &dense[..dense.len().min(32 * 1024)], 200);
}
