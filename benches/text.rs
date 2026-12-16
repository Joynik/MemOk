#[path = "../src/text.rs"]
mod text;
use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;

fn benchmark(c: &mut Criterion) {
    let note = "текст example Σ ".repeat(40_000) + "needle";
    c.bench_function("index/split", |b| {
        b.iter(|| text::passages(black_box(&note)))
    });
    c.bench_function("search/late-match", |b| {
        b.iter(|| text::literal_matches(black_box(&note), "needle", 3))
    });
}
criterion_group!(benches, benchmark);
criterion_main!(benches);
