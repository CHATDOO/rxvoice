//! Streaming arbitrary-ratio resampler: Kaiser-windowed sinc, polyphase table
//! with linear interpolation between phases. Allocation happens only in `new`.

pub struct Resampler {
    ratio: f64, // input samples per output sample
    half: usize,
    taps: usize,
    phases: usize,
    table: Vec<f32>, // (phases + 1) * taps
    buf: Vec<f32>,
    len: usize,
    pos: f64,
    in_rate: u32,
    out_rate: u32,
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let y = x * x / 4.0;
    for k in 1..64 {
        term *= y / (k as f64 * k as f64);
        sum += term;
        if term < 1e-12 * sum {
            break;
        }
    }
    sum
}

impl Resampler {
    /// `max_input_chunk`: largest slice passed to `process`.
    pub fn new(in_rate: u32, out_rate: u32, max_input_chunk: usize) -> Self {
        let ratio = in_rate as f64 / out_rate as f64;
        let scale = (1.0 / ratio).min(1.0); // < 1 when downsampling
        let half0 = 32usize;
        let half = ((half0 as f64 / scale).ceil() as usize).min(256);
        let taps = 2 * half;
        let phases = 256usize;
        // passband edge ~0.91 * Nyquist of the lower rate (20 kHz for 44.1k)
        let fc = 0.5 * scale * 0.91; // cycles per input sample
        let beta = 8.6;
        let i0b = bessel_i0(beta);
        let mut table = vec![0f32; (phases + 1) * taps];
        for p in 0..=phases {
            let frac = p as f64 / phases as f64;
            let row = &mut table[p * taps..(p + 1) * taps];
            let mut sum = 0.0;
            for (j, r) in row.iter_mut().enumerate() {
                let k = j as f64 - half as f64 + 1.0;
                let t = frac - k;
                let sinc = if t.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * 2.0 * fc * t).sin() / (std::f64::consts::PI * 2.0 * fc * t) };
                let u = t / half as f64;
                let w = if u.abs() >= 1.0 { 0.0 } else { bessel_i0(beta * (1.0 - u * u).sqrt()) / i0b };
                let v = 2.0 * fc * sinc * w;
                *r = v as f32;
                sum += v;
            }
            for r in row.iter_mut() {
                *r = (*r as f64 / sum) as f32;
            }
        }
        let cap = taps * 2 + max_input_chunk + 64;
        let mut r = Resampler { ratio, half, taps, phases, table, buf: vec![0.0; cap], len: 0, pos: 0.0, in_rate, out_rate };
        r.reset();
        r
    }

    pub fn reset(&mut self) {
        // prefill so that output count tracks input count from the first call
        self.len = self.taps - 1;
        self.buf[..self.len].fill(0.0);
        self.pos = (self.half - 1) as f64;
    }

    pub fn rates(&self) -> (u32, u32) {
        (self.in_rate, self.out_rate)
    }

    /// Signal delay, in input samples.
    pub fn delay_in_samples(&self) -> usize {
        self.half
    }

    /// Max number of outputs produced for `n` inputs.
    pub fn max_out(&self, n: usize) -> usize {
        (n as f64 / self.ratio).ceil() as usize + 2
    }

    /// Consumes all of `input`, writes outputs into `out`, returns count written.
    /// `out` must hold at least `max_out(input.len())`.
    pub fn process(&mut self, input: &[f32], out: &mut [f32]) -> usize {
        // compact history
        let keep_from = (self.pos.floor() as usize).saturating_sub(self.half - 1);
        if keep_from > 0 {
            self.buf.copy_within(keep_from..self.len, 0);
            self.len -= keep_from;
            self.pos -= keep_from as f64;
        }
        let n = input.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&input[..n]);
        self.len += n;

        let mut produced = 0;
        let taps = self.taps;
        while produced < out.len() {
            let i = self.pos.floor() as usize;
            if i + self.half >= self.len {
                break;
            }
            let frac = self.pos - i as f64;
            let fp = frac * self.phases as f64;
            let pi = (fp.floor() as usize).min(self.phases - 1);
            let w = (fp - pi as f64) as f32;
            let r0 = &self.table[pi * taps..(pi + 1) * taps];
            let r1 = &self.table[(pi + 1) * taps..(pi + 2) * taps];
            let x = &self.buf[i + 1 - self.half..i + 1 + self.half];
            let mut a0 = 0f32;
            let mut a1 = 0f32;
            for j in 0..taps {
                a0 += x[j] * r0[j];
                a1 += x[j] * r1[j];
            }
            out[produced] = a0 + w * (a1 - a0);
            produced += 1;
            self.pos += self.ratio;
        }
        produced
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sine_roundtrip_count_and_level() {
        for &(fi, fo) in &[(44100u32, 48000u32), (48000, 44100), (16000, 48000), (96000, 48000)] {
            let mut r = Resampler::new(fi, fo, 512);
            let n_in = fi as usize; // 1 s
            let f = 1000.0;
            let input: Vec<f32> = (0..n_in).map(|i| (2.0 * std::f32::consts::PI * f * i as f32 / fi as f32).sin() * 0.5).collect();
            let mut out = vec![0f32; fo as usize + 4096];
            let mut total = 0;
            let mut tmp = vec![0f32; 4096];
            for c in input.chunks(500) {
                let m = r.process(c, &mut tmp[..r.max_out(c.len())]);
                out[total..total + m].copy_from_slice(&tmp[..m]);
                total += m;
            }
            assert!((total as i64 - fo as i64).abs() <= 2, "{}->{} produced {}", fi, fo, total);
            let peak = out[fo as usize / 2..total - 100].iter().fold(0f32, |a, &b| a.max(b.abs()));
            assert!((peak - 0.5).abs() < 0.01, "{}->{} peak {}", fi, fo, peak);
        }
    }
}
