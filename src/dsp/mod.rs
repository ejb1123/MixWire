//! Pure DSP. No PipeWire, no allocation in the hot path, fully unit-testable
//! and benchmarkable (see `benches/dsp.rs`).

pub mod biquad;
pub mod chain;
pub mod compressor;
pub mod gate;

/// Linear amplitude to dBFS. Clamped so silence doesn't produce -inf.
#[inline]
pub fn lin_to_db(lin: f32) -> f32 {
    if lin <= 1e-9 {
        -180.0
    } else {
        20.0 * lin.log10()
    }
}

#[inline]
pub fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// One-pole smoothing coefficient for a time constant in milliseconds.
#[inline]
pub fn time_coef(ms: f32, rate: f32) -> f32 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1.0 / (ms * 0.001 * rate)).exp()
    }
}

/// Peak absolute sample value in a block.
#[inline]
pub fn block_peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0f32, |m, s| m.max(s.abs()))
}
