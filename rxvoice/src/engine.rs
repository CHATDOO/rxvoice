//! The real-time engine: device-rate I/O, resampling, 480-sample hop framing,
//! DeepFilterNet3 streaming, voice chain, meters.

use std::sync::Arc;

use df::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::{ArrayView2, ArrayViewMut2};

use crate::chain::*;
use crate::dsp::*;
use crate::params::*;
use crate::resampler::Resampler;
use crate::{HOP, SAMPLE_RATE};

const CHUNK: usize = 256; // device frames handled per inner iteration
const SUPER: usize = 8 * HOP; // device frames consumed before any output is produced
const RAMP_SAMPLES: usize = 480; // 10 ms switching ramps
const DF_FADE_SAMPLES: usize = 960; // 20 ms NS on/off crossfade
const DF_WARMUP_HOPS: u32 = 4;

struct DfStage {
    model: DfTract,
    latency: usize,
    inp: [f32; HOP],
    out: [f32; HOP],
    dry: Delay,
    mix: Ramp,
    running: bool,
    warm: u32,
    lsnr: f32,
    errors: u32,
}

impl DfStage {
    fn new() -> anyhow::Result<Self> {
        let rp = RuntimeParams::default_with_ch(1)
            .with_atten_lim(40.0)
            .with_post_filter(0.0)
            .with_thresholds(-15.0, 35.0, 35.0)
            .with_mask_reduce(df::tract::ReduceMask::MEAN);
        let model = DfTract::new(DfParams::default(), &rp)?;
        anyhow::ensure!(model.sr == SAMPLE_RATE as usize, "model sr {}", model.sr);
        anyhow::ensure!(model.hop_size == HOP, "model hop {}", model.hop_size);
        let latency = model.fft_size - model.hop_size + model.lookahead * model.hop_size;
        Ok(DfStage {
            model,
            latency,
            inp: [0.0; HOP],
            out: [0.0; HOP],
            dry: Delay::new(latency),
            mix: Ramp::new(1.0, DF_FADE_SAMPLES),
            running: true,
            warm: 0,
            lsnr: 0.0,
            errors: 0,
        })
    }

    /// Processes one hop in place. Output is always delayed by `latency`.
    /// The model state is never reset: on/off only crossfades with a delayed dry path.
    fn process(&mut self, hop: &mut [f32; HOP], enabled: bool) {
        if enabled && !self.running {
            self.running = true;
            self.warm = DF_WARMUP_HOPS;
        }
        if self.running {
            self.inp.copy_from_slice(hop);
            let noisy = ArrayView2::from_shape((1, HOP), &self.inp[..]).unwrap();
            let enh = ArrayViewMut2::from_shape((1, HOP), &mut self.out[..]).unwrap();
            match self.model.process(noisy, enh) {
                Ok(l) => {
                    self.lsnr = l;
                    // never let a NaN/inf leave the model
                    if !self.out.iter().all(|v| v.is_finite()) {
                        self.errors += 1;
                        self.out.fill(0.0);
                    }
                }
                Err(_) => {
                    self.errors += 1;
                    self.out.fill(0.0);
                }
            }
        }
        let target = if enabled && self.warm == 0 { 1.0 } else { 0.0 };
        for (i, s) in hop.iter_mut().enumerate() {
            let d = self.dry.tick(*s);
            let m = self.mix.next(target);
            *s = if self.running { d + m * (self.out[i] - d) } else { d };
        }
        if self.warm > 0 {
            self.warm -= 1;
        }
        if !enabled && self.mix.value == 0.0 {
            self.running = false; // stop spending CPU; model state is kept as is
        }
    }
}

pub struct Engine {
    shared: Arc<Shared>,
    p: [f32; PARAM_COUNT],
    gen: u32,
    // device side
    rate: u32,
    prefill_decided: bool,
    in_rs: Option<Resampler>,
    out_rs: Option<Resampler>,
    fifo_in: Fifo,  // 48 kHz
    fifo_out: Fifo, // device rate
    mono: [f32; CHUNK],
    tmp48: Vec<f32>,
    tmpdev: Vec<f32>,
    hop: [f32; HOP],
    prefill: usize,
    underruns: u32,
    // 48 kHz processing
    df: DfStage,
    hpf: HighPass,
    exp: Expander,
    agc: Agc,
    eq: VoiceEq,
    deess: DeEsser,
    comp: Compressor,
    lim: Limiter,
    bypass_dry: Delay,
    bypass: Ramp,
    mute: Ramp,
    in_gain: f32,
    out_gain: f32,
    // meters
    in_peak: f32,
    out_peak: f32,
    noise_floor: f32,
    ns_red: f32,
}

impl Engine {
    pub fn new(shared: Arc<Shared>) -> anyhow::Result<Self> {
        let df = DfStage::new()?;
        let internal = df.latency + LIM_DELAY;
        let mut e = Engine {
            shared,
            p: [0.0; PARAM_COUNT],
            gen: 0,
            rate: SAMPLE_RATE,
            prefill_decided: false,
            in_rs: None,
            out_rs: None,
            fifo_in: Fifo::new(32768),
            fifo_out: Fifo::new(32768),
            mono: [0.0; CHUNK],
            tmp48: vec![0.0; 8192],
            tmpdev: vec![0.0; 8192],
            hop: [0.0; HOP],
            prefill: 0,
            underruns: 0,
            df,
            hpf: HighPass::new(),
            exp: Expander::new(),
            agc: Agc::new(),
            eq: VoiceEq::new(),
            deess: DeEsser::new(),
            comp: Compressor::new(),
            lim: Limiter::new(),
            bypass_dry: Delay::new(internal),
            bypass: Ramp::new(0.0, RAMP_SAMPLES),
            mute: Ramp::new(0.0, RAMP_SAMPLES),
            in_gain: 1.0,
            out_gain: 1.0,
            in_peak: 0.0,
            out_peak: 0.0,
            noise_floor: -60.0,
            ns_red: 0.0,
        };
        e.update_params(true);
        Ok(e)
    }

    /// Latency added inside the 48 kHz domain (DF + limiter lookahead), in samples.
    pub fn internal_latency_48k(&self) -> usize {
        self.df.latency + LIM_DELAY
    }

    /// Total input->output latency at the current device rate, in device samples.
    /// Includes block framing (prefill) once the first buffer was seen.
    pub fn latency_samples(&self) -> usize {
        let r = self.rate as f64;
        let mut lat48 = self.internal_latency_48k() as f64;
        if let Some(o) = &self.out_rs {
            lat48 += o.delay_in_samples() as f64;
        }
        let mut dev = lat48 * r / SAMPLE_RATE as f64;
        if let Some(i) = &self.in_rs {
            dev += i.delay_in_samples() as f64;
        }
        dev += self.prefill as f64;
        dev.round() as usize
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Non-real-time preparation for a device rate (allocates resamplers).
    pub fn prepare(&mut self, rate: u32) {
        if rate == self.rate && self.prefill_decided {
            return;
        }
        self.rate = rate;
        if rate == SAMPLE_RATE {
            self.in_rs = None;
            self.out_rs = None;
        } else {
            self.in_rs = Some(Resampler::new(rate, SAMPLE_RATE, CHUNK));
            self.out_rs = Some(Resampler::new(SAMPLE_RATE, rate, HOP));
        }
        self.fifo_in.clear();
        self.fifo_out.clear();
        self.prefill = 0;
        self.prefill_decided = false;
    }

    fn decide_prefill(&mut self, frames: usize) {
        let r = self.rate as u64;
        let aligned = if self.rate == SAMPLE_RATE {
            frames % HOP == 0
        } else {
            // frames corresponds to an integer number of hops at 48 kHz
            (frames as u64 * SAMPLE_RATE as u64) % (r * HOP as u64) == 0
        };
        self.prefill = if aligned {
            if self.rate == SAMPLE_RATE { 0 } else { 8 }
        } else {
            (HOP as u64 * r).div_ceil(SAMPLE_RATE as u64) as usize + if self.rate == SAMPLE_RATE { 0 } else { 8 }
        };
        self.fifo_out.push_zeros(self.prefill);
        self.prefill_decided = true;
    }

    fn update_params(&mut self, force: bool) {
        let g = self.shared.generation();
        if !force && g == self.gen {
            return;
        }
        self.gen = g;
        self.shared.snapshot(&mut self.p);
        let p = &self.p;
        let v = |id: P| p[id as usize];
        self.in_gain = db_to_lin(v(P::INPUT_GAIN_DB));
        self.out_gain = db_to_lin(v(P::OUTPUT_GAIN_DB));
        self.df.model.set_atten_lim(v(P::DF_ATTEN_LIM_DB));
        self.df.model.set_pf_beta(v(P::DF_POSTFILTER));
        self.df.model.min_db_thresh = v(P::DF_MIN_THRESH_DB);
        self.df.model.max_db_erb_thresh = v(P::DF_MAX_ERB_DB);
        self.df.model.max_db_df_thresh = v(P::DF_MAX_DF_DB);
        self.hpf.set(v(P::HPF_FREQ_HZ));
        self.exp.set(
            v(P::EXP_THRESH_DB),
            v(P::EXP_RATIO),
            v(P::EXP_RANGE_DB),
            v(P::EXP_HYST_DB),
            v(P::EXP_ATTACK_MS),
            v(P::EXP_HOLD_MS),
            v(P::EXP_RELEASE_MS),
        );
        self.agc.target = v(P::AGC_TARGET_DB);
        self.agc.max_gain = v(P::AGC_MAX_GAIN_DB);
        self.eq.set(v(P::EQ_PRESET).round() as u32, v(P::EQ_AMOUNT));
        self.deess.set(v(P::DEESS_FREQ_HZ), v(P::DEESS_THRESH_DB), v(P::DEESS_RANGE_DB));
        self.comp.set(
            v(P::COMP_THRESH_DB),
            v(P::COMP_RATIO),
            v(P::COMP_KNEE_DB),
            v(P::COMP_ATTACK_MS),
            v(P::COMP_RELEASE_MS),
            v(P::COMP_AUTO_MAKEUP) >= 0.5,
            v(P::COMP_MAKEUP_DB),
        );
        self.lim.set(v(P::LIM_CEILING_DB), v(P::LIM_RELEASE_MS));
    }

    #[inline]
    fn on(&self, id: P) -> bool {
        self.p[id as usize] >= 0.5
    }

    /// One 10 ms hop at 48 kHz, in place.
    fn process_hop(&mut self) {
        self.update_params(false);
        let mut hop_buf = self.hop;
        let hop = &mut hop_buf;

        // sanitize: a single NaN/inf would poison the recurrent model state forever
        for s in hop.iter_mut() {
            *s = if s.is_finite() { s.clamp(-8.0, 8.0) } else { 0.0 };
        }
        // input meters (before gain)
        let mut pk = 0f32;
        let mut e_in = 0f32;
        for &s in hop.iter() {
            pk = pk.max(s.abs());
            e_in += s * s;
        }
        let in_rms_db = pow_to_db(e_in / HOP as f32);
        self.in_peak = pk.max(self.in_peak * 0.89); // ~ -1 dB per hop decay (100 dB/s)
        // minimum-statistics style noise floor: fast down, slow up (3 dB/s)
        self.noise_floor = if in_rms_db < self.noise_floor { 0.7 * self.noise_floor + 0.3 * in_rms_db } else { self.noise_floor + 0.03 };

        // keep a dry copy for bypass, then input gain
        let mut dry = [0f32; HOP];
        dry.copy_from_slice(hop);
        let ig = self.in_gain;
        for s in hop.iter_mut() {
            *s *= ig;
        }

        // ---- noise suppression (DeepFilterNet3, streaming, never reset)
        let df_on = self.p[P::DF_ENABLED as usize] >= 0.5;
        let e_pre: f32 = hop.iter().map(|s| s * s).sum();
        self.df.process(hop, df_on);
        let e_post: f32 = hop.iter().map(|s| s * s).sum();
        // reduction meter (energy ratio; DF delay makes it approximate per hop)
        let red = if e_pre > 1e-9 { (pow_to_db(e_pre) - pow_to_db(e_post)).clamp(0.0, 60.0) } else { 0.0 };
        self.ns_red = 0.8 * self.ns_red + 0.2 * red;

        // ---- voice chain
        let hpf_on = self.on(P::HPF_ENABLED);
        let exp_on = self.on(P::EXP_ENABLED);
        let agc_on = self.on(P::AGC_ENABLED);
        let deess_on = self.on(P::DEESS_ENABLED);
        let comp_on = self.on(P::COMP_ENABLED);
        let lim_on = self.on(P::LIM_ENABLED);
        let bypass_t = if self.on(P::BYPASS) { 1.0 } else { 0.0 };
        let mute_t = if self.on(P::MUTE) { 1.0 } else { 0.0 };
        let og = self.out_gain;

        let mut pk_o = 0f32;
        let mut e_o = 0f32;
        let mut gr_lim_min = 1f32;
        for (s, &d) in hop.iter_mut().zip(dry.iter()) {
            let mut x = *s;
            if hpf_on {
                x = self.hpf.process(x);
            }
            if exp_on {
                x *= self.exp.gain(x);
            }
            if agc_on {
                x *= self.agc.gain(x, !exp_on || self.exp.is_open());
            }
            x = self.eq.process(x);
            if deess_on {
                x = self.deess.process(x);
            }
            if comp_on {
                x *= self.comp.gain(x);
            }
            x *= og;
            x = self.lim.process(x, lim_on);
            gr_lim_min = gr_lim_min.min(db_to_lin(self.lim.gr_db()));
            // bypass crossfade against a latency-matched dry signal
            let dd = self.bypass_dry.tick(d);
            let b = self.bypass.next(bypass_t);
            x = x + b * (dd - x);
            let m = self.mute.next(mute_t);
            x *= 1.0 - m;
            // last line of defence: never emit NaN/inf/denormal
            if !x.is_finite() {
                x = 0.0;
            }
            *s = x;
            pk_o = pk_o.max(x.abs());
            e_o += x * x;
        }
        self.out_peak = pk_o.max(self.out_peak * 0.89);
        self.hop = hop_buf;

        let sh = &self.shared;
        let gr_exp = if exp_on { self.exp.gr_db() } else { 0.0 };
        let gr_de = if deess_on { self.deess.gr_db() } else { 0.0 };
        let gr_comp = if comp_on { self.comp.gr_db() } else { 0.0 };
        let gr_lim = lin_to_db(gr_lim_min);
        sh.set_meter(M_IN_PEAK_DB, lin_to_db(self.in_peak));
        sh.set_meter(M_IN_RMS_DB, in_rms_db);
        sh.set_meter(M_OUT_PEAK_DB, lin_to_db(self.out_peak));
        sh.set_meter(M_OUT_RMS_DB, pow_to_db(e_o / HOP as f32));
        sh.set_meter(M_GR_EXP_DB, gr_exp);
        sh.set_meter(M_GR_DEESS_DB, gr_de);
        sh.set_meter(M_GR_COMP_DB, gr_comp);
        sh.set_meter(M_GR_LIM_DB, gr_lim);
        sh.set_meter(M_GR_TOTAL_DB, gr_exp + gr_comp + gr_lim);
        sh.set_meter(M_NOISE_FLOOR_DB, self.noise_floor);
        sh.set_meter(M_NS_REDUCTION_DB, if df_on { self.ns_red } else { 0.0 });
        sh.set_meter(M_NS_LSNR_DB, self.df.lsnr);
        sh.set_meter(M_AGC_GAIN_DB, if agc_on { self.agc.gain_db() } else { 0.0 });
        sh.set_meter(M_VOICE_ACTIVE, if self.exp.is_open() { 1.0 } else { 0.0 });
        sh.set_meter(M_UNDERRUNS, self.underruns as f32);
        sh.set_meter(M_DF_ERRORS, self.df.errors as f32);
    }

    /// Interleaved processing at any rate / channel count.
    ///
    /// # Safety
    /// `input` and `output` must be valid for `frames * channels` floats.
    /// They may alias (in-place processing is supported).
    pub unsafe fn process_raw(&mut self, input: *const f32, output: *mut f32, frames: usize, channels: usize, rate: u32) {
        if channels == 0 || frames == 0 {
            return;
        }
        if rate != self.rate {
            self.prepare(rate); // allocates only on a rate change
        }
        if !self.prefill_decided {
            self.decide_prefill(frames);
        }
        let ch_mode = self.p[P::INPUT_CHANNEL as usize].round() as usize;
        // Super-chunks of 8 hops: all input of a super-chunk is consumed before
        // any output is written (in-place safe, and a 480-multiple block size
        // at 48 kHz gets zero extra framing latency).
        let mut sdone = 0;
        while sdone < frames {
            let sn = (frames - sdone).min(SUPER);
            let mut done = sdone;
            while done < sdone + sn {
                let n = (sdone + sn - done).min(CHUNK);
                self.ingest(input, done, n, channels, ch_mode);
                done += n;
            }
            self.run_hops();
            let mut done = sdone;
            while done < sdone + sn {
                let n = (sdone + sn - done).min(CHUNK);
                self.emit(output, done, n, channels);
                done += n;
            }
            sdone += sn;
        }
    }

    unsafe fn ingest(&mut self, input: *const f32, done: usize, n: usize, channels: usize, ch_mode: usize) {
        {
            // 1. downmix
            for i in 0..n {
                let base = input.add((done + i) * channels);
                self.mono[i] = if channels == 1 {
                    *base
                } else {
                    match ch_mode {
                        1 => *base,
                        2 => *base.add(1),
                        _ => {
                            let mut acc = 0.0;
                            for c in 0..channels {
                                acc += *base.add(c);
                            }
                            acc / channels as f32
                        }
                    }
                };
            }
            // 2. to 48 kHz
            match &mut self.in_rs {
                Some(rs) => {
                    let m = rs.process(&self.mono[..n], &mut self.tmp48);
                    self.fifo_in.push(&self.tmp48[..m]);
                }
                None => {
                    self.fifo_in.push(&self.mono[..n]);
                }
            }
        }
    }

    fn run_hops(&mut self) {
        {
            while self.fifo_in.len() >= HOP {
                let mut h = [0f32; HOP];
                self.fifo_in.pop(&mut h);
                self.hop = h;
                self.process_hop();
                match &mut self.out_rs {
                    Some(rs) => {
                        let m = rs.process(&self.hop, &mut self.tmpdev);
                        if self.fifo_out.free() < m {
                            self.fifo_out.discard(m - self.fifo_out.free());
                        }
                        self.fifo_out.push(&self.tmpdev[..m]);
                    }
                    None => {
                        if self.fifo_out.free() < HOP {
                            self.fifo_out.discard(HOP);
                        }
                        let hop = self.hop;
                        self.fifo_out.push(&hop);
                    }
                }
            }
        }
    }

    unsafe fn emit(&mut self, output: *mut f32, done: usize, n: usize, channels: usize) {
        {
            let got = self.fifo_out.pop(&mut self.mono[..n]);
            if got < n {
                // underrun: emit silence; this permanently grows the latency by the gap
                self.mono[got..n].fill(0.0);
                self.underruns += 1;
                self.prefill += n - got;
            }
            for i in 0..n {
                let base = output.add((done + i) * channels);
                for c in 0..channels {
                    *base.add(c) = self.mono[i];
                }
            }
        }
    }

    pub fn process(&mut self, input: &[f32], output: &mut [f32], channels: usize, rate: u32) {
        let frames = input.len().min(output.len()) / channels.max(1);
        unsafe { self.process_raw(input.as_ptr(), output.as_mut_ptr(), frames, channels, rate) }
    }

    pub fn df_latency_48k(&self) -> usize {
        self.df.latency
    }
}
