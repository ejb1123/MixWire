//! Micro-benchmarks for the hot path. Run: cargo bench
//! Numbers to compare against: one 128-frame quantum at 48 kHz is 2667 µs.

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};

#[path = "../src/dsp/mod.rs"]
mod dsp;

use dsp::chain::{ChainParams, MicChain};

fn test_signal(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| {
            let t = i as f32 / 48000.0;
            0.3 * (2.0 * std::f32::consts::PI * 220.0 * t).sin()
                + 0.05 * (2.0 * std::f32::consts::PI * 3100.0 * t).sin()
        })
        .collect()
}

fn bench_chain(c: &mut Criterion) {
    let mut g = c.benchmark_group("mic_chain");
    for &frames in &[32usize, 64, 128, 256, 1024] {
        g.throughput(Throughput::Elements(frames as u64));
        g.bench_with_input(BenchmarkId::from_parameter(frames), &frames, |b, &frames| {
            let mut chain = MicChain::new(ChainParams::default(), 48000.0);
            let src = test_signal(frames);
            let mut block = src.clone();
            b.iter(|| {
                block.copy_from_slice(&src);
                black_box(chain.process_block(black_box(&mut block), 1.0));
            });
        });
    }
    g.finish();
}

fn bench_mix(c: &mut Criterion) {
    let mut g = c.benchmark_group("mix_3_buses_stereo");
    for &frames in &[32usize, 64, 128, 256, 1024] {
        g.throughput(Throughput::Elements(frames as u64));
        g.bench_with_input(BenchmarkId::from_parameter(frames), &frames, |b, &frames| {
            let buses: Vec<Vec<f32>> = (0..3).map(|_| test_signal(frames * 2)).collect();
            let gains = [0.8f32, 0.5, 1.0];
            let mut mix = vec![0.0f32; frames * 2];
            b.iter(|| {
                mix.fill(0.0);
                for (bus, g) in buses.iter().zip(gains) {
                    for (m, s) in mix.iter_mut().zip(bus) {
                        *m += g * *s;
                    }
                }
                let mut peak = 0.0f32;
                for s in mix.iter_mut() {
                    *s *= 0.9;
                    peak = peak.max(s.abs());
                }
                black_box(peak)
            });
        });
    }
    g.finish();
}

criterion_group!(benches, bench_chain, bench_mix);
criterion_main!(benches);
