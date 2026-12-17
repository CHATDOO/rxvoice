//! Post-noise-suppression voice chain: HPF, soft expander, AGC, EQ, de-esser,
//! RMS soft-knee compressor, lookahead "true-peak-ish" limiter.
//! Everything runs per sample at 48 kHz mono; no allocation after construction.

use crate::dsp::*;

const SR: f32 = crate::SAMPLE_RATE as f32;

// ---------------------------------------------------------------------------
/// 4th-order Butterworth high-pass (two cascaded biquads, Q 0.541 / 1.307).
pub struct HighPass {
    s1: Biquad,
    s2: Biquad,
}

impl HighPass {
    pub fn new() -> Self {
        let mut h = HighPass { s1: Biquad::default(), s2: Biquad::default() };
        h.set(90.0);
        h
    }
    pub fn set(&mut self, f: f32) {
        self.s1.design(BqKind::Highpass, f, 0.541_196_1, 0.0, SR);
        self.s2.design(BqKind::Highpass, f, 1.306_563, 0.0, SR);
    }
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        self.s2.process(self.s1.process(x))
    }
}

// ---------------------------------------------------------------------------
/// Soft downward expander with hysteresis, hold and slow release.
/// Never closes fully: gain reduction is bounded by `range_db`.
pub struct Expander {
    env: f32, // mean square
    env_a: f32,
    open: bool,
    hold_left: u32,
    gain_db: f32,
    pub thresh: f32,
    pub ratio: f32,
    pub range: f32,
    pub hyst: f32,
    att: f32,
    rel: f32,
    hold: u32,
}

impl Expander {
    pub fn new() -> Self {
        Expander {
            env: 0.0,
            env_a: tc(8.0, SR),
            open: false,
            hold_left: 0,
            gain_db: 0.0,
            thresh: -50.0,
            ratio: 2.0,
            range: 12.0,
            hyst: 4.0,
            att: tc(3.0, SR),
            rel: tc(250.0, SR),
            hold: 0,
        }
    }
    pub fn set(&mut self, thresh: f32, ratio: f32, range: f32, hyst: f32, att_ms: f32, hold_ms: f32, rel_ms: f32) {
        self.thresh = thresh;
        self.ratio = ratio;
        self.range = range;
        self.hyst = hyst;
        self.att = tc(att_ms, SR);
        self.rel = tc(rel_ms, SR);
        self.hold = (hold_ms * 0.001 * SR) as u32;
    }
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn gr_db(&self) -> f32 {
        self.gain_db
    }
    /// Returns linear gain for the current sample (detector fed with x).
    #[inline]
    pub fn gain(&mut self, x: f32) -> f32 {
        self.env = self.env_a * self.env + (1.0 - self.env_a) * x * x;
        let lvl = pow_to_db(self.env);
        // hysteresis: opening needs `thresh`, closing needs `thresh - hyst`
        if self.open {
            if lvl < self.thresh - self.hyst {
                if self.hold_left == 0 {
                    self.open = false;
                } else {
                    self.hold_left -= 1;
                }
            } else {
                self.hold_left = self.hold;
            }
        } else if lvl > self.thresh {
            self.open = true;
            self.hold_left = self.hold;
        }
        let target = if self.open {
            0.0
        } else {
            let knee = self.thresh - self.hyst;
            ((lvl - knee).min(0.0) * (self.ratio - 1.0)).max(-self.range)
        };
        // fast attack when gain goes up (opening), slow release when going down
        let c = if target > self.gain_db { self.att } else { self.rel };
        self.gain_db = target + c * (self.gain_db - target);
        db_to_lin(self.gain_db)
    }
}

// ---------------------------------------------------------------------------
/// Slow speech-gated leveller (optional).
pub struct Agc {
    lvl: f32, // speech mean-square estimate
    lvl_a: f32,
    gain_db: f32,
    adapt: f32,
    pub target: f32,
    pub max_gain: f32,
}

impl Agc {
    pub fn new() -> Self {
        Agc { lvl: 0.0, lvl_a: tc(400.0, SR), gain_db: 0.0, adapt: tc(3000.0, SR), target: -20.0, max_gain: 12.0 }
    }
    pub fn gain_db(&self) -> f32 {
        self.gain_db
    }
    #[inline]
    pub fn gain(&mut self, x: f32, speech: bool) -> f32 {
        if speech {
            self.lvl = self.lvl_a * self.lvl + (1.0 - self.lvl_a) * x * x;
            let l = pow_to_db(self.lvl);
            if l > -60.0 {
                let want = (self.target - l).clamp(-self.max_gain, self.max_gain);
                self.gain_db = want + self.adapt * (self.gain_db - want);
            }
        }
        db_to_lin(self.gain_db)
    }
}

// ---------------------------------------------------------------------------
/// Voice EQ presets: 0 Neutre, 1 Clair, 2 Chaud, 3 Radio.
pub struct VoiceEq {
    bands: [Biquad; 4],
    active: usize,
}

impl VoiceEq {
    pub fn new() -> Self {
        VoiceEq { bands: [Biquad::default(); 4], active: 0 }
    }
    pub fn set(&mut self, preset: u32, amount: f32) {
        // (kind, freq, q/slope, gain dB)
        let table: &[(BqKind, f32, f32, f32)] = match preset {
            1 => &[
                // Clair: less mud, presence, air
                (BqKind::Peak, 300.0, 1.0, -2.5),
                (BqKind::Peak, 3500.0, 0.9, 3.0),
                (BqKind::HighShelf, 9000.0, 0.7, 3.0),
            ],
            2 => &[
                // Chaud: body, softer top
                (BqKind::LowShelf, 180.0, 0.7, 3.0),
                (BqKind::Peak, 2800.0, 1.2, -1.5),
                (BqKind::HighShelf, 7500.0, 0.7, -2.5),
            ],
            3 => &[
                // Radio (broadcast): proximity, less box, presence, air
                (BqKind::LowShelf, 120.0, 0.7, 4.0),
                (BqKind::Peak, 450.0, 1.1, -3.0),
                (BqKind::Peak, 3000.0, 0.8, 3.5),
                (BqKind::HighShelf, 10000.0, 0.7, 3.0),
            ],
            _ => &[],
        };
        for (i, &(k, f, q, g)) in table.iter().enumerate() {
            self.bands[i].design(k, f, q, g * amount, SR);
        }
        self.active = table.len();
    }
    #[inline]
    pub fn process(&mut self, mut x: f32) -> f32 {
        for b in &mut self.bands[..self.active] {
            x = b.process(x);
        }
        x
    }
}

// ---------------------------------------------------------------------------
/// Split-band de-esser: y = x - (1-g)*bandpass(x). Exactly transparent when g = 1.
/// Detection is relative (HF band level vs full band level), so it is
/// independent of the speaking level.
pub struct DeEsser {
    bp: Biquad,
    det: Biquad,
    env_full: f32,
    env_hf: f32,
    env_a: f32,
    gain_db: f32,
    att: f32,
    rel: f32,
    pub thresh: f32,
    pub range: f32,
}

impl DeEsser {
    pub fn new() -> Self {
        let mut d = DeEsser {
            bp: Biquad::default(),
            det: Biquad::default(),
            env_full: 0.0,
            env_hf: 0.0,
            env_a: tc(4.0, SR),
            gain_db: 0.0,
            att: tc(1.0, SR),
            rel: tc(60.0, SR),
            thresh: -14.0,
            range: 6.0,
        };
        d.set(6500.0, -14.0, 6.0);
        d
    }
    pub fn set(&mut self, f: f32, thresh: f32, range: f32) {
        self.bp.design(BqKind::Bandpass, f, 0.9, 0.0, SR);
        self.det.design(BqKind::Highpass, f * 0.7, 0.707, 0.0, SR);
        self.thresh = thresh;
        self.range = range;
    }
    pub fn gr_db(&self) -> f32 {
        self.gain_db
    }
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let band = self.bp.process(x);
        let hf = self.det.process(x);
        self.env_full = self.env_a * self.env_full + (1.0 - self.env_a) * x * x;
        self.env_hf = self.env_a * self.env_hf + (1.0 - self.env_a) * hf * hf;
        let hf_db = pow_to_db(self.env_hf);
        let rel = hf_db - pow_to_db(self.env_full);
        let target = if hf_db > -55.0 { (-(rel - self.thresh).max(0.0) * 0.8).max(-self.range) } else { 0.0 };
        let c = if target < self.gain_db { self.att } else { self.rel };
        self.gain_db = target + c * (self.gain_db - target);
        let g = db_to_lin(self.gain_db);
        x - (1.0 - g) * band
    }
}

// ---------------------------------------------------------------------------
/// Feed-forward RMS compressor, soft knee, log-domain gain smoothing, auto make-up.
pub struct Compressor {
    ms: f32,
    ms_a: f32,
    gr: f32, // current gain reduction in dB (<= 0)
    att: f32,
    rel: f32,
    thresh: f32,
    ratio: f32,
    knee: f32,
    makeup: f32,
}

impl Compressor {
    pub fn new() -> Self {
        Compressor { ms: 0.0, ms_a: tc(10.0, SR), gr: 0.0, att: tc(8.0, SR), rel: tc(150.0, SR), thresh: -22.0, ratio: 3.0, knee: 6.0, makeup: 0.0 }
    }
    pub fn set(&mut self, thresh: f32, ratio: f32, knee: f32, att_ms: f32, rel_ms: f32, auto_makeup: bool, makeup_db: f32) {
        self.thresh = thresh;
        self.ratio = ratio.max(1.0);
        self.knee = knee.max(0.0);
        self.att = tc(att_ms, SR);
        self.rel = tc(rel_ms, SR);
        let auto = if auto_makeup { (0.5 * -thresh * (1.0 - 1.0 / self.ratio)).min(12.0) } else { 0.0 };
        self.makeup = auto + makeup_db;
    }
    #[inline]
    fn static_gr(&self, x: f32) -> f32 {
        let slope = 1.0 / self.ratio - 1.0;
        let d = x - self.thresh;
        if 2.0 * d < -self.knee {
            0.0
        } else if self.knee > 0.0 && 2.0 * d.abs() <= self.knee {
            let t = d + self.knee * 0.5;
            slope * t * t / (2.0 * self.knee)
        } else {
            slope * d
        }
    }
    pub fn gr_db(&self) -> f32 {
        self.gr
    }
    #[inline]
    pub fn gain(&mut self, x: f32) -> f32 {
        self.ms = self.ms_a * self.ms + (1.0 - self.ms_a) * x * x;
        let target = self.static_gr(pow_to_db(self.ms));
        let c = if target < self.gr { self.att } else { self.rel };
        self.gr = target + c * (self.gr - target);
        db_to_lin(self.gr + self.makeup)
    }
}

// ---------------------------------------------------------------------------
/// Lookahead brick-wall limiter with inter-sample peak estimation
/// (4-point cubic interpolation at 3 points between samples).
/// Gain path: target -> min-hold(L+1) -> release smoothing -> box average(L).
/// This guarantees the gain is fully applied when the peak reaches the output.
pub const LIM_LOOKAHEAD: usize = 72; // 1.5 ms
pub const LIM_DELAY: usize = LIM_LOOKAHEAD + 1;

pub struct Limiter {
    hist: [f32; 4],
    // monotonic min-deque over a window of HOLD samples (fixed ring of (index, value))
    dq_idx: [u64; LIM_LOOKAHEAD + 2],
    dq_val: [f32; LIM_LOOKAHEAD + 2],
    dq_head: usize,
    dq_len: usize,
    t: u64,
    rel_state: f32,
    rel: f32,
    box_buf: [f32; LIM_LOOKAHEAD],
    box_pos: usize,
    box_sum: f64,
    delay: Delay,
    ceiling: f32,
    last_gain: f32,
}

const HOLD: usize = LIM_LOOKAHEAD + 1;
const DQ_CAP: usize = LIM_LOOKAHEAD + 2;

impl Limiter {
    pub fn new() -> Self {
        Limiter {
            hist: [0.0; 4],
            dq_idx: [0; DQ_CAP],
            dq_val: [1.0; DQ_CAP],
            dq_head: 0,
            dq_len: 0,
            t: 0,
            rel_state: 1.0,
            rel: tc(60.0, SR),
            box_buf: [1.0; LIM_LOOKAHEAD],
            box_pos: 0,
            box_sum: LIM_LOOKAHEAD as f64,
            delay: Delay::new(LIM_DELAY),
            ceiling: db_to_lin(-1.0),
            last_gain: 1.0,
        }
    }
    pub fn set(&mut self, ceiling_db: f32, rel_ms: f32) {
        self.ceiling = db_to_lin(ceiling_db);
        self.rel = tc(rel_ms, SR);
    }
    pub fn gr_db(&self) -> f32 {
        lin_to_db(self.last_gain)
    }
    #[inline]
    fn isp_peak(&self) -> f32 {
        // segment between hist[1] and hist[2] (hist[3] is newest)
        let [y0, y1, y2, y3] = self.hist;
        let mut p = y1.abs().max(y2.abs());
        for &t in &[0.25f32, 0.5, 0.75] {
            // Catmull-Rom
            let a = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
            let b = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
            let c = -0.5 * y0 + 0.5 * y2;
            let v = ((a * t + b) * t + c) * t + y1;
            p = p.max(v.abs());
        }
        p
    }
    /// `enabled=false` keeps the latency identical (pure delay) so toggling is seamless.
    #[inline]
    pub fn process(&mut self, x: f32, enabled: bool) -> f32 {
        self.hist = [self.hist[1], self.hist[2], self.hist[3], x];
        let peak = self.isp_peak();
        let target = if enabled && peak > self.ceiling { self.ceiling / peak } else { 1.0 };

        // sliding minimum over HOLD samples
        self.t += 1;
        while self.dq_len > 0 {
            let back = (self.dq_head + self.dq_len - 1) % DQ_CAP;
            if self.dq_val[back] >= target {
                self.dq_len -= 1;
            } else {
                break;
            }
        }
        let w = (self.dq_head + self.dq_len) % DQ_CAP;
        self.dq_idx[w] = self.t;
        self.dq_val[w] = target;
        self.dq_len += 1;
        while self.t - self.dq_idx[self.dq_head] >= HOLD as u64 {
            self.dq_head = (self.dq_head + 1) % DQ_CAP;
            self.dq_len -= 1;
        }
        let held = self.dq_val[self.dq_head];

        // instant attack (handled by the box filter), smooth release
        self.rel_state = if held < self.rel_state { held } else { held + self.rel * (self.rel_state - held) };

        // box average over LOOKAHEAD
        self.box_sum += self.rel_state as f64 - self.box_buf[self.box_pos] as f64;
        self.box_buf[self.box_pos] = self.rel_state;
        self.box_pos += 1;
        if self.box_pos == LIM_LOOKAHEAD {
            self.box_pos = 0;
            // re-sum periodically to kill float drift
            self.box_sum = self.box_buf.iter().map(|&v| v as f64).sum();
        }
        let g = (self.box_sum / LIM_LOOKAHEAD as f64) as f32;
        self.last_gain = g.min(1.0);
        let y = self.delay.tick(x) * self.last_gain;
        if enabled {
            // safety net, practically never engaged
            y.clamp(-self.ceiling, self.ceiling)
        } else {
            y
        }
    }
}
