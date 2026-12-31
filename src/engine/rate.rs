// Streaming, two-channel linear interpolation. Integer phase keeps frame
// counts stable across variable callback sizes and non-integral rate ratios.
pub(super) struct Rate {
    from: u64,
    to: u64,
    phase: u64,
    last: Option<[f32; 2]>,
}
impl Rate {
    pub fn new(from: u32, to: u32) -> Self {
        assert!(from > 0 && to > 0);
        Self {
            from: from.into(),
            to: to.into(),
            phase: 0,
            last: None,
        }
    }
    pub fn push(&mut self, x: [f32; 2], mut emit: impl FnMut([f32; 2])) {
        let last = self.last.replace(x).unwrap_or(x);
        if self.from == self.to {
            emit(x);
            return;
        }
        self.phase += self.to;
        while self.phase >= self.from {
            self.phase -= self.from;
            let t = 1. - self.phase as f32 / self.to as f32;
            emit([
                last[0] + (x[0] - last[0]) * t,
                last[1] + (x[1] - last[1]) * t,
            ]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_frame_counts_and_channel_balance() {
        for (a, b) in [
            (44100, 48000),
            (48000, 44100),
            (96000, 48000),
            (48000, 48000),
        ] {
            let mut r = Rate::new(a, b);
            let mut count = 0;
            for i in 0..a {
                let x = i as f32 / a as f32;
                r.push([x, -x], |v| {
                    assert_eq!(v[0], -v[1]);
                    assert!(v[0] >= 0. && v[0] <= x);
                    count += 1;
                });
            }
            assert_eq!(count, b);
        }
    }
}
