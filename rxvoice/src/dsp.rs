//! Allocation-free DSP building blocks (all buffers are allocated at construction).

use std::f64::consts::PI;

#[inline]
pub fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db * 0.05)
}

#[inline]
pub fn lin_to_db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

#[inline]
pub fn pow_to_db(p: f32) -> f32 {
    10.0 * p.max(1e-14).log10()
}

/// One-pole smoothing coefficient for a time constant in ms.
#[inline]
pub fn tc(ms: f32, sr: f32) -> f32 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1.0 / (ms * 0.001 * sr)).exp()
    }
}

// ---------------------------------------------------------------------------
// Biquad (RBJ cookbook), transposed direct form II, f64 state.

#[derive(Clone, Copy, Debug)]
pub enum BqKind {
    Identity,
    Highpass,
    Lowpass,
    Bandpass, // constant 0 dB peak gain
    Peak,
    LowShelf,
    HighShelf,
}

#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Default for Biquad {
    fn default() -> Self {
        Biquad { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0, z1: 0.0, z2: 0.0 }
    }
}

impl Biquad {
    /// Updates coefficients, keeps filter state (no reset -> no click from state loss).
    pub fn design(&mut self, kind: BqKind, f: f32, q: f32, gain_db: f32, sr: f32) {
        let f = (f as f64).clamp(1.0, sr as f64 * 0.49);
        let q = (q as f64).max(0.05);
        let w0 = 2.0 * PI * f / sr as f64;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * q);
        let a = 10f64.powf(gain_db as f64 / 40.0);
        let (b0, b1, b2, a0, a1, a2) = match kind {
            BqKind::Identity => (1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            BqKind::Highpass => ((1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha),
            BqKind::Lowpass => ((1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha),
            BqKind::Bandpass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * c, 1.0 - alpha),
            BqKind::Peak => (1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a),
            BqKind::LowShelf => {
                let sa = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * c + sa),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * c),
                    a * ((a + 1.0) - (a - 1.0) * c - sa),
                    (a + 1.0) + (a - 1.0) * c + sa,
                    -2.0 * ((a - 1.0) + (a + 1.0) * c),
                    (a + 1.0) + (a - 1.0) * c - sa,
                )
            }
            BqKind::HighShelf => {
                let sa = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * c + sa),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
                    a * ((a + 1.0) + (a - 1.0) * c - sa),
                    (a + 1.0) - (a - 1.0) * c + sa,
                    2.0 * ((a - 1.0) - (a + 1.0) * c),
                    (a + 1.0) - (a - 1.0) * c - sa,
                )
            }
        };
        self.b0 = b0 / a0;
        self.b1 = b1 / a0;
        self.b2 = b2 / a0;
        self.a1 = a1 / a0;
        self.a2 = a2 / a0;
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y as f32
    }
}

// ---------------------------------------------------------------------------
// Fixed-capacity FIFO (single thread).

pub struct Fifo {
    buf: Vec<f32>,
    head: usize, // read index
    len: usize,
}

impl Fifo {
    pub fn new(cap: usize) -> Self {
        Fifo { buf: vec![0.0; cap], head: 0, len: 0 }
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    #[inline]
    pub fn free(&self) -> usize {
        self.buf.len() - self.len
    }
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }
    /// Pushes as much as fits; returns number pushed.
    pub fn push(&mut self, x: &[f32]) -> usize {
        let cap = self.buf.len();
        let n = x.len().min(self.free());
        let mut w = (self.head + self.len) % cap;
        for &v in &x[..n] {
            self.buf[w] = v;
            w += 1;
            if w == cap {
                w = 0;
            }
        }
        self.len += n;
        n
    }
    pub fn push_zeros(&mut self, n: usize) -> usize {
        let cap = self.buf.len();
        let n = n.min(self.free());
        let mut w = (self.head + self.len) % cap;
        for _ in 0..n {
            self.buf[w] = 0.0;
            w += 1;
            if w == cap {
                w = 0;
            }
        }
        self.len += n;
        n
    }
    /// Pops up to out.len(); returns number popped.
    pub fn pop(&mut self, out: &mut [f32]) -> usize {
        let cap = self.buf.len();
        let n = out.len().min(self.len);
        for o in &mut out[..n] {
            *o = self.buf[self.head];
            self.head += 1;
            if self.head == cap {
                self.head = 0;
            }
        }
        self.len -= n;
        n
    }
    pub fn discard(&mut self, n: usize) {
        let n = n.min(self.len);
        self.head = (self.head + n) % self.buf.len();
        self.len -= n;
    }
}

// ---------------------------------------------------------------------------
// Fixed delay line.

pub struct Delay {
    buf: Vec<f32>,
    pos: usize,
}

impl Delay {
    pub fn new(delay: usize) -> Self {
        Delay { buf: vec![0.0; delay.max(1)], pos: 0 }
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    /// Returns the sample written `delay` samples ago and stores x.
    #[inline]
    pub fn tick(&mut self, x: f32) -> f32 {
        let y = self.buf[self.pos];
        self.buf[self.pos] = x;
        self.pos += 1;
        if self.pos == self.buf.len() {
            self.pos = 0;
        }
        y
    }
}

// ---------------------------------------------------------------------------
// Linear ramp for click-free switching (bypass, mute, wet/dry).

pub struct Ramp {
    pub value: f32,
    step: f32,
}

impl Ramp {
    pub fn new(v: f32, ramp_samples: usize) -> Self {
        Ramp { value: v, step: 1.0 / ramp_samples.max(1) as f32 }
    }
    #[inline]
    pub fn next(&mut self, target: f32) -> f32 {
        if self.value < target {
            self.value = (self.value + self.step).min(target);
        } else if self.value > target {
            self.value = (self.value - self.step).max(target);
        }
        self.value
    }
}
