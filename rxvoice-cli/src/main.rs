//! rxvoice-cli: offline WAV processing, benchmarks, test-material generation,
//! objective evaluation and a live WASAPI monitor (cpal).

use std::alloc::{GlobalAlloc, Layout};
#[cfg(not(feature = "mimalloc"))]
use std::alloc::System;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use rxvoice::params::{self, param_by_name, P};
use rxvoice::resampler::Resampler;
use rxvoice::RxVoice;

// ---------------------------------------------------------------------------
// allocation counter (to verify the real-time path)

#[cfg(feature = "mimalloc")]
static BACKEND: mimalloc::MiMalloc = mimalloc::MiMalloc;
#[cfg(not(feature = "mimalloc"))]
static BACKEND: System = System;

struct Counting;
static ALLOCS: AtomicU64 = AtomicU64::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BACKEND.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        BACKEND.dealloc(p, l)
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BACKEND.alloc_zeroed(l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BACKEND.realloc(p, l, n)
    }
}
#[global_allocator]
static GA: Counting = Counting;

// CPU cycles actually consumed by this thread (immune to preemption by other processes)
#[cfg(windows)]
mod cycles {
    #[link(name = "kernel32")]
    extern "system" {
        fn QueryThreadCycleTime(h: isize, c: *mut u64) -> i32;
        fn GetCurrentThread() -> isize;
    }
    pub fn now() -> u64 {
        let mut c = 0u64;
        unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut c) };
        c
    }
    #[link(name = "avrt")]
    extern "system" {
        fn AvSetMmThreadCharacteristicsW(task: *const u16, idx: *mut u32) -> isize;
    }
    /// Registers the calling thread with MMCSS "Pro Audio" (like audiodg's APO thread).
    pub fn mmcss_pro_audio() -> bool {
        let name: Vec<u16> = "Pro Audio".encode_utf16().chain(std::iter::once(0)).collect();
        let mut idx = 0u32;
        unsafe { AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut idx) != 0 }
    }
}
#[cfg(not(windows))]
mod cycles {
    pub fn now() -> u64 {
        0
    }
    pub fn mmcss_pro_audio() -> bool {
        false
    }
}

thread_local! {
    static TSC_HZ: f64 = tsc_hz();
}

/// TSC frequency estimate (cycles counted by QueryThreadCycleTime are TSC ticks).
fn tsc_hz() -> f64 {
    #[cfg(target_arch = "x86_64")]
    {
        let t = Instant::now();
        let c0 = unsafe { std::arch::x86_64::_rdtsc() };
        std::thread::sleep(Duration::from_millis(100));
        let c1 = unsafe { std::arch::x86_64::_rdtsc() };
        (c1 - c0) as f64 / t.elapsed().as_secs_f64()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        1e9
    }
}

// ---------------------------------------------------------------------------
// tiny argument parser

struct Args {
    pos: Vec<String>,
    opts: Vec<(String, String)>,
    flags: Vec<String>,
}

const FLAGS: &[&str] = &["ns-only", "no-ns", "no-playback", "no-compensate", "help", "dsp-only"];

impl Args {
    fn parse(v: &[String]) -> Result<Self> {
        let mut a = Args { pos: vec![], opts: vec![], flags: vec![] };
        let mut i = 0;
        while i < v.len() {
            if let Some(k) = v[i].strip_prefix("--") {
                if FLAGS.contains(&k) {
                    a.flags.push(k.to_string());
                } else {
                    let val = v.get(i + 1).ok_or_else(|| anyhow!("--{} needs a value", k))?;
                    a.opts.push((k.to_string(), val.clone()));
                    i += 1;
                }
            } else {
                a.pos.push(v[i].clone());
            }
            i += 1;
        }
        Ok(a)
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.opts.iter().rev().find(|o| o.0 == k).map(|o| o.1.as_str())
    }
    fn all(&self, k: &str) -> Vec<&str> {
        self.opts.iter().filter(|o| o.0 == k).map(|o| o.1.as_str()).collect()
    }
    fn flag(&self, k: &str) -> bool {
        self.flags.iter().any(|f| f == k)
    }
    fn num<T: std::str::FromStr>(&self, k: &str, d: T) -> Result<T> {
        match self.get(k) {
            Some(s) => s.parse().map_err(|_| anyhow!("bad value for --{}: {}", k, s)),
            None => Ok(d),
        }
    }
}

fn preset_id(s: &str) -> Result<u32> {
    Ok(match s.to_lowercase().as_str() {
        "leger" | "léger" | "light" | "0" => 0,
        "normal" | "1" => 1,
        "fort" | "strong" | "2" => 2,
        _ => bail!("preset inconnu: {} (leger|normal|fort)", s),
    })
}

fn eq_id(s: &str) -> Result<f32> {
    Ok(match s.to_lowercase().as_str() {
        "neutre" | "flat" | "0" => 0.0,
        "clair" | "1" => 1.0,
        "chaud" | "2" => 2.0,
        "radio" | "3" => 3.0,
        _ => bail!("EQ inconnu: {} (neutre|clair|chaud|radio)", s),
    })
}

fn configure(v: &RxVoice, a: &Args) -> Result<()> {
    if let Some(p) = a.get("preset") {
        v.set_preset(preset_id(p)?);
    }
    if let Some(e) = a.get("eq") {
        v.set_param(P::EQ_PRESET, eq_id(e)?);
    }
    if a.flag("ns-only") {
        for p in [P::HPF_ENABLED, P::EXP_ENABLED, P::DEESS_ENABLED, P::COMP_ENABLED, P::AGC_ENABLED, P::LIM_ENABLED] {
            v.set_param(p, 0.0);
        }
        v.set_param(P::EQ_PRESET, 0.0);
    }
    if a.flag("no-ns") {
        v.set_param(P::DF_ENABLED, 0.0);
    }
    for s in a.all("set") {
        let (k, val) = s.split_once('=').ok_or_else(|| anyhow!("--set attend nom=valeur"))?;
        let p = param_by_name(k).ok_or_else(|| anyhow!("parametre inconnu: {}", k))?;
        let x: f32 = val.parse().map_err(|_| anyhow!("valeur invalide: {}", val))?;
        v.set_param(p, x);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// WAV I/O

fn read_wav(p: &Path) -> Result<(Vec<f32>, usize, u32)> {
    let mut r = hound::WavReader::open(p).with_context(|| format!("ouverture {}", p.display()))?;
    let s = r.spec();
    let data: Vec<f32> = match s.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let k = 1.0 / (1i64 << (s.bits_per_sample - 1)) as f32;
            r.samples::<i32>().map(|x| x.map(|v| v as f32 * k)).collect::<Result<_, _>>()?
        }
    };
    Ok((data, s.channels as usize, s.sample_rate))
}

fn write_wav(p: &Path, data: &[f32], ch: usize, rate: u32) -> Result<()> {
    if let Some(d) = p.parent() {
        if !d.as_os_str().is_empty() {
            std::fs::create_dir_all(d)?;
        }
    }
    let spec = hound::WavSpec { channels: ch as u16, sample_rate: rate, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(p, spec)?;
    for &x in data {
        w.write_sample(x)?;
    }
    w.finalize()?;
    Ok(())
}

fn to_mono(x: &[f32], ch: usize) -> Vec<f32> {
    if ch == 1 {
        return x.to_vec();
    }
    x.chunks(ch).map(|f| f.iter().sum::<f32>() / ch as f32).collect()
}

fn resample_all(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to {
        return x.to_vec();
    }
    let mut r = Resampler::new(from, to, 1024);
    let mut out = Vec::with_capacity(x.len() * to as usize / from as usize + 16);
    let mut tmp = vec![0f32; r.max_out(1024) + 8];
    let d = r.delay_in_samples() * to as usize / from as usize;
    for c in x.chunks(1024).chain(std::iter::once(&vec![0f32; 1024][..])) {
        let m = r.process(c, &mut tmp);
        out.extend_from_slice(&tmp[..m]);
    }
    let n = (x.len() as u64 * to as u64 / from as u64) as usize;
    out.drain(..d.min(out.len()));
    out.truncate(n);
    out
}

// ---------------------------------------------------------------------------
// offline processing + statistics

struct RunStats {
    times: Vec<f64>, // seconds per callback (wall clock)
    cyc: Vec<f64>,   // seconds per callback (thread CPU time from cycle counter)
    block_secs: f64,
    steady_allocs: u64,
    steady_calls: u64,
    latency: u32,
    rate: u32,
}

impl RunStats {
    fn print(&self, label: &str) {
        let mut t = self.times.clone();
        t.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let n = t.len().max(1);
        let mean = t.iter().sum::<f64>() / n as f64;
        let p = |q: f64| t[((n as f64 - 1.0) * q) as usize];
        let audio = self.block_secs * n as f64;
        let total: f64 = t.iter().sum();
        println!("[{}] {} appels de {:.2} ms", label, n, self.block_secs * 1e3);
        println!(
            "  RTF {:.4}  | CPU moyen {:.2} % d'un coeur | par appel: moy {:.0} us, p50 {:.0} us, p99 {:.0} us, max {:.0} us",
            total / audio,
            mean / self.block_secs * 100.0,
            mean * 1e6,
            p(0.5) * 1e6,
            p(0.99) * 1e6,
            p(1.0) * 1e6
        );
        let mut c = self.cyc.clone();
        c.sort_by(|a, b| a.partial_cmp(b).unwrap());
        if !c.is_empty() {
            let cm = c.iter().sum::<f64>() / c.len() as f64;
            let cp = |q: f64| c[((c.len() as f64 - 1.0) * q) as usize];
            println!(
                "  temps CPU du thread (hors preemption): moy {:.0} us = {:.2} % d'un coeur | p50 {:.0} us, p99 {:.0} us, max {:.0} us",
                cm * 1e6,
                cm / self.block_secs * 100.0,
                cp(0.5) * 1e6,
                cp(0.99) * 1e6,
                cp(1.0) * 1e6
            );
        }
        println!(
            "  latence {} echantillons = {:.1} ms @ {} Hz | allocations en regime etabli: {:.2} / appel",
            self.latency,
            self.latency as f64 * 1000.0 / self.rate as f64,
            self.rate,
            self.steady_allocs as f64 / self.steady_calls.max(1) as f64
        );
    }
}

/// Processes interleaved `x` in blocks, returns latency-compensated output (same length).
fn run(v: &mut RxVoice, x: &[f32], ch: usize, rate: u32, block: usize, compensate: bool) -> (Vec<f32>, RunStats) {
    let frames = x.len() / ch;
    // 1 s of zeros to flush the latency, rounded so every call has `block` frames
    // (a short final call would underrun and distort the latency reading)
    let pad = rate as usize + (block - (frames + rate as usize) % block) % block;
    let mut input = x.to_vec();
    input.resize((frames + pad) * ch, 0.0);
    let mut out = vec![0f32; input.len()];
    let mut times = Vec::with_capacity(input.len() / (block * ch) + 2);
    let mut cyc = Vec::with_capacity(input.len() / (block * ch) + 2);
    let hz = TSC_HZ.with(|h| *h);
    let mut steady_allocs = 0;
    let mut steady_calls = 0;
    let mut i = 0;
    let mut call = 0u64;
    while i < frames + pad {
        let n = block.min(frames + pad - i);
        let a0 = ALLOCS.load(Ordering::Relaxed);
        let c0 = cycles::now();
        let t0 = Instant::now();
        v.process(&input[i * ch..(i + n) * ch], &mut out[i * ch..(i + n) * ch], ch, rate);
        let dt = t0.elapsed().as_secs_f64();
        let dc = (cycles::now() - c0) as f64 / hz;
        let da = ALLOCS.load(Ordering::Relaxed) - a0;
        if i < frames {
            times.push(dt);
            cyc.push(dc);
            if call >= 50 {
                steady_allocs += da;
                steady_calls += 1;
            }
        }
        call += 1;
        i += n;
    }
    let (lat, r) = v.latency();
    let start = if compensate { lat as usize } else { 0 };
    let res = out[start * ch..(start + frames) * ch].to_vec();
    (res, RunStats { times, cyc, block_secs: block as f64 / rate as f64, steady_allocs, steady_calls, latency: lat, rate: r })
}

struct SigStats {
    peak: f32,
    true_peak: f32,
    over_1: usize,
    nonfinite: usize,
    subnormal: usize,
}

fn sig_stats(x: &[f32], ch: usize, rate: u32) -> SigStats {
    let mut s = SigStats { peak: 0.0, true_peak: 0.0, over_1: 0, nonfinite: 0, subnormal: 0 };
    for &v in x {
        if !v.is_finite() {
            s.nonfinite += 1;
            continue;
        }
        if v != 0.0 && v.abs() < f32::MIN_POSITIVE {
            s.subnormal += 1;
        }
        if v.abs() >= 1.0 {
            s.over_1 += 1;
        }
        s.peak = s.peak.max(v.abs());
    }
    // 4x oversampled peak of channel 0
    let m: Vec<f32> = x.iter().step_by(ch).copied().collect();
    let up = resample_all(&m, rate, rate * 4);
    s.true_peak = up.iter().fold(0f32, |a, &b| a.max(b.abs()));
    s
}

fn db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

fn print_sig(label: &str, s: &SigStats) {
    println!(
        "  {}: crete {:.2} dBFS, true-peak(4x) {:.2} dBTP, echantillons >= 0 dBFS: {}, NaN/inf: {}, denormaux: {}",
        label,
        db(s.peak),
        db(s.true_peak),
        s.over_1,
        s.nonfinite,
        s.subnormal
    );
}

fn new_voice(a: &Args) -> Result<RxVoice> {
    let t = Instant::now();
    let v = RxVoice::new()?;
    configure(&v, a)?;
    eprintln!("modele charge en {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
    Ok(v)
}

fn cmd_process(a: &Args) -> Result<()> {
    let inp = PathBuf::from(a.pos.get(1).ok_or_else(|| anyhow!("usage: process <in.wav> <out.wav>"))?);
    let outp = PathBuf::from(a.pos.get(2).ok_or_else(|| anyhow!("usage: process <in.wav> <out.wav>"))?);
    let (x, ch, rate) = read_wav(&inp)?;
    let block: usize = a.num("block", (rate as usize) / 100)?;
    let mut v = new_voice(a)?;
    let (y, st) = run(&mut v, &x, ch, rate, block, !a.flag("no-compensate"));
    write_wav(&outp, &y, ch, rate)?;
    println!("{} -> {} ({} Hz, {} canal(aux), {:.1} s)", inp.display(), outp.display(), rate, ch, x.len() as f64 / ch as f64 / rate as f64);
    st.print("traitement");
    print_sig("entree", &sig_stats(&x, ch, rate));
    print_sig("sortie", &sig_stats(&y, ch, rate));
    if let Some(ab) = a.get("ab") {
        // A/B: original, 0.5 s silence, processed (mono)
        let xm = to_mono(&x, ch);
        let ym = to_mono(&y, ch);
        let mut abv = xm.clone();
        abv.extend(std::iter::repeat(0.0).take(rate as usize / 2));
        abv.extend_from_slice(&ym);
        write_wav(Path::new(ab), &abv, 1, rate)?;
        println!("A/B ecrit: {} (original puis traite)", ab);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// test material

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn uni(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
    fn bip(&mut self) -> f32 {
        self.uni() * 2.0 - 1.0
    }
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
}

/// RMS over 10 ms frames above (max - 40 dB): "active speech level".
fn active_rms(x: &[f32]) -> f32 {
    let fr: Vec<f32> = x.chunks(480).map(rms).collect();
    let mx = fr.iter().fold(0f32, |a, &b| a.max(b));
    let act: Vec<f32> = fr.iter().copied().filter(|&r| r > mx * 0.01).collect();
    (act.iter().map(|r| r * r).sum::<f32>() / act.len().max(1) as f32).sqrt()
}

fn gen_fan(n: usize, rng: &mut Rng) -> Vec<f32> {
    // pink noise (Kellet) + slow wobble + motor hum harmonics, low-passed a bit
    let (mut b0, mut b1, mut b2, mut b3, mut b4, mut b5, mut b6) = (0f32, 0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
    let mut lp = 0f32;
    (0..n)
        .map(|i| {
            let w = rng.bip();
            b0 = 0.99886 * b0 + w * 0.0555179;
            b1 = 0.99332 * b1 + w * 0.0750759;
            b2 = 0.96900 * b2 + w * 0.1538520;
            b3 = 0.86650 * b3 + w * 0.3104856;
            b4 = 0.55000 * b4 + w * 0.5329522;
            b5 = -0.7616 * b5 - w * 0.0168980;
            let pink = (b0 + b1 + b2 + b3 + b4 + b5 + b6 + w * 0.5362) * 0.11;
            b6 = w * 0.115926;
            lp += 0.35 * (pink - lp);
            let t = i as f32 / 48000.0;
            let wob = 1.0 + 0.08 * (2.0 * std::f32::consts::PI * 0.7 * t).sin();
            let hum = 0.05 * (2.0 * std::f32::consts::PI * 100.0 * t).sin() + 0.03 * (2.0 * std::f32::consts::PI * 300.0 * t).sin();
            lp * wob + hum * 0.3
        })
        .collect()
}

fn gen_keyboard(n: usize, rng: &mut Rng) -> Vec<f32> {
    // mechanical keyboard: bursts of keystrokes, each = sharp click + body thump
    let mut out = vec![0f32; n];
    let mut t = (0.3 * 48000.0) as usize;
    while t < n {
        // a "word": 3-8 keys
        let keys = 3 + (rng.uni() * 6.0) as usize;
        for _ in 0..keys {
            if t >= n {
                break;
            }
            let amp = 0.4 + 0.6 * rng.uni();
            let len = (0.045 * 48000.0) as usize;
            let mut hp_prev = 0f32;
            let mut hp = 0f32;
            let f_body = 180.0 + 120.0 * rng.uni();
            for k in 0..len.min(n - t) {
                let tk = k as f32 / 48000.0;
                let w = rng.bip();
                hp = 0.75 * (hp + w - hp_prev); // crude high-pass for the click
                hp_prev = w;
                let click = hp * (-tk / 0.003).exp();
                let body = (2.0 * std::f32::consts::PI * f_body * tk).sin() * (-tk / 0.012).exp() * 0.5;
                out[t + k] += amp * (click + body);
            }
            // key release click ~70 ms later, softer
            let tr = t + (0.07 * 48000.0) as usize;
            for k in 0..((0.01 * 48000.0) as usize).min(n.saturating_sub(tr)) {
                let tk = k as f32 / 48000.0;
                out[tr + k] += amp * 0.4 * rng.bip() * (-tk / 0.002).exp();
            }
            t += (0.08 * 48000.0 + rng.uni() * 0.17 * 48000.0) as usize;
        }
        t += (0.2 * 48000.0 + rng.uni() * 0.6 * 48000.0) as usize; // pause between words
    }
    out
}

fn cmd_gen(a: &Args) -> Result<()> {
    let sp = PathBuf::from(a.get("speech").ok_or_else(|| anyhow!("--speech <clean.wav> requis"))?);
    let out = PathBuf::from(a.get("out").unwrap_or("testdata"));
    std::fs::create_dir_all(&out)?;
    let (x, ch, rate) = read_wav(&sp)?;
    let s = resample_all(&to_mono(&x, ch), rate, 48000);
    // timeline: 2 s silence | speech | 1 s silence | speech | 2 s silence
    let mut clean = vec![0f32; 96000];
    clean.extend_from_slice(&s);
    clean.extend(std::iter::repeat(0.0).take(48000));
    clean.extend_from_slice(&s);
    clean.extend(std::iter::repeat(0.0).take(96000));
    let g = 10f32.powf(-26.0 / 20.0) / active_rms(&clean);
    clean.iter_mut().for_each(|v| *v *= g);
    let n = clean.len();
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut noises: Vec<(String, Vec<f32>)> = vec![
        ("ventilo".into(), gen_fan(n, &mut rng)),
        ("clavier".into(), gen_keyboard(n, &mut rng)),
        ("blanc".into(), (0..n).map(|_| rng.bip() * 0.3).collect()),
    ];
    for extra in a.all("noise") {
        let (nx, nch, nr) = read_wav(Path::new(extra))?;
        let m = resample_all(&to_mono(&nx, nch), nr, 48000);
        let looped: Vec<f32> = m.iter().cycle().take(n).copied().collect();
        let name = Path::new(extra).file_stem().unwrap().to_string_lossy().to_string();
        noises.push((name, looped));
    }
    write_wav(&out.join("clean.wav"), &clean, 1, 48000)?;
    let snrs: Vec<f32> = a.get("snr").unwrap_or("0,5,10").split(',').map(|s| s.trim().parse().unwrap_or(5.0)).collect();
    let sp_rms = active_rms(&clean);
    for (name, nz) in &noises {
        // keyboard noise is impulsive: reference its level on active frames too
        let nz_rms = if name == "clavier" { active_rms(nz) } else { rms(nz) };
        for &snr in &snrs {
            let k = sp_rms / nz_rms / 10f32.powf(snr / 20.0);
            let mix: Vec<f32> = clean.iter().zip(nz).map(|(c, z)| c + k * z).collect();
            let pk = mix.iter().fold(0f32, |a, &b| a.max(b.abs()));
            if pk >= 0.999 {
                println!("ignore {} a {} dB: le melange clipperait ({:.2})", name, snr, pk);
                continue;
            }
            let f = out.join(format!("mix_{}_{}dB.wav", name, snr));
            write_wav(&f, &mix, 1, 48000)?;
            println!("ecrit {} (crete {:.1} dBFS)", f.display(), db(pk));
        }
    }
    println!("ecrit {} ({:.1} s, parole a -26 dBFS actif)", out.join("clean.wav").display(), n as f64 / 48000.0);
    Ok(())
}

// ---------------------------------------------------------------------------
// objective evaluation

fn si_sdr(est: &[f32], refr: &[f32]) -> f32 {
    let n = est.len().min(refr.len());
    let (e, s) = (&est[..n], &refr[..n]);
    let dot: f64 = e.iter().zip(s).map(|(a, b)| *a as f64 * *b as f64).sum();
    let ss: f64 = s.iter().map(|v| (*v as f64).powi(2)).sum();
    let alpha = dot / ss.max(1e-20);
    let mut t = 0f64;
    let mut r = 0f64;
    for (a, b) in e.iter().zip(s) {
        let tv = alpha * *b as f64;
        t += tv * tv;
        r += (*a as f64 - tv).powi(2);
    }
    (10.0 * (t / r.max(1e-20)).log10()) as f32
}

struct Frames {
    speech: Vec<usize>,
    strong: Vec<usize>,
    noise: Vec<usize>,
}

fn frame_db(x: &[f32]) -> Vec<f32> {
    x.chunks(480).map(|c| 20.0 * rms(c).max(1e-9).log10()).collect()
}

fn classify(clean: &[f32]) -> Frames {
    let l = frame_db(clean);
    let mx = l.iter().fold(-200f32, |a, &b| a.max(b));
    let mut f = Frames { speech: vec![], strong: vec![], noise: vec![] };
    for (i, &v) in l.iter().enumerate() {
        if v > mx - 35.0 {
            f.speech.push(i);
        }
        if v > mx - 20.0 {
            f.strong.push(i);
        }
        if v < mx - 70.0 {
            f.noise.push(i);
        }
    }
    f
}

fn mean_energy_db(x: &[f32], idx: &[usize]) -> f32 {
    let mut e = 0f64;
    let mut n = 0usize;
    for &i in idx {
        if let Some(c) = x.chunks(480).nth(i) {
            e += c.iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
            n += c.len();
        }
    }
    (10.0 * (e / n.max(1) as f64).max(1e-20).log10()) as f32
}

/// Speech dropouts: strong-speech frames where the output level falls >10 dB
/// below what the clean reference predicts (after removing the global gain).
/// This is what "choppy/robotic" sounds like in numbers.
fn dropouts(out: &[f32], clean: &[f32], fr: &Frames) -> (f32, f32) {
    let lo = frame_db(out);
    let lc = frame_db(clean);
    let mut d: Vec<f32> = fr.strong.iter().filter(|&&i| i < lo.len()).map(|&i| lo[i] - lc[i]).collect();
    if d.is_empty() {
        return (0.0, 0.0);
    }
    let mut s = d.clone();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let med = s[s.len() / 2];
    let bad = d.iter().filter(|&&v| v < med - 10.0).count();
    d.iter_mut().for_each(|v| *v -= med);
    let spread = (d.iter().map(|v| v * v).sum::<f32>() / d.len() as f32).sqrt();
    (100.0 * bad as f32 / s.len() as f32, spread)
}

fn cmd_eval(a: &Args) -> Result<()> {
    let cp = PathBuf::from(a.get("clean").ok_or_else(|| anyhow!("--clean requis"))?);
    let (c, cch, cr) = read_wav(&cp)?;
    let clean = to_mono(&c, cch);
    anyhow::ensure!(cr == 48000, "clean doit etre a 48 kHz (utilisez gen)");
    let fr = classify(&clean);
    let outdir = a.get("out").map(PathBuf::from);
    let presets: Vec<&str> = a.get("presets").unwrap_or("leger,normal,fort").split(',').collect();
    println!("{:<28} {:>8} {:>9} {:>9} {:>10} {:>9} {:>8} {:>9}", "fichier / reglage", "SI-SDR", "dSI-SDR", "bruit dB", "parole dB", "coupures", "ecart", "CPU %");
    for np in a.all("noisy") {
        let (nx, nch, nr) = read_wav(Path::new(np))?;
        anyhow::ensure!(nr == 48000, "noisy doit etre a 48 kHz");
        let noisy = to_mono(&nx, nch);
        let base = si_sdr(&noisy, &clean);
        let (dpn, spn) = dropouts(&noisy, &clean, &fr);
        let stem = Path::new(np).file_stem().unwrap().to_string_lossy().to_string();
        println!("{:<28} {:>8.2} {:>9} {:>9} {:>10} {:>8.1}% {:>8.2} {:>9}", stem, base, "-", "0.0", "0.0", dpn, spn, "-");
        for ps in &presets {
            // NS-only for SI-SDR/noise metrics, full chain for the listening file
            for full in [false, true] {
                let mut v = RxVoice::new()?;
                v.set_preset(preset_id(ps)?);
                if !full {
                    for p in [P::HPF_ENABLED, P::EXP_ENABLED, P::DEESS_ENABLED, P::COMP_ENABLED, P::AGC_ENABLED, P::LIM_ENABLED] {
                        v.set_param(p, 0.0);
                    }
                }
                configure(&v, a)?;
                let (y, st) = run(&mut v, &noisy, 1, 48000, 480, true);
                let mean_cpu = st.times.iter().sum::<f64>() / st.times.len() as f64 / st.block_secs * 100.0;
                let nred = mean_energy_db(&noisy, &fr.noise) - mean_energy_db(&y, &fr.noise);
                let sp = mean_energy_db(&y, &fr.speech) - mean_energy_db(&noisy, &fr.speech);
                let (dp, spread) = dropouts(&y, &clean, &fr);
                let sdr = si_sdr(&y, &clean);
                let label = format!("  {} {}", ps, if full { "(chaine)" } else { "(NS seul)" });
                if full {
                    let ss = sig_stats(&y, 1, 48000);
                    println!(
                        "{:<28} {:>8} {:>9} {:>9.1} {:>10.1} {:>8.1}% {:>8.2} {:>9.2}   TP {:.2} dBTP, >=0dBFS {}, NaN {}, denorm {}",
                        label, "-", "-", nred, sp, dp, spread, mean_cpu, db(ss.true_peak), ss.over_1, ss.nonfinite, ss.subnormal
                    );
                } else {
                    println!("{:<28} {:>8.2} {:>+9.2} {:>9.1} {:>10.1} {:>8.1}% {:>8.2} {:>9.2}", label, sdr, sdr - base, nred, sp, dp, spread, mean_cpu);
                }
                if let Some(d) = &outdir {
                    let f = d.join(format!("{}_{}_{}.wav", stem, ps, if full { "chaine" } else { "ns" }));
                    write_wav(&f, &y, 1, 48000)?;
                }
            }
        }
    }
    println!("\nbruit dB = attenuation dans les passages sans parole; parole dB = variation de niveau sur la parole;");
    println!("coupures = % de trames de parole forte >10 dB sous la reference (hachures); ecart = dispersion du niveau (dB).");
    Ok(())
}

// ---------------------------------------------------------------------------
// benchmark

fn cmd_bench(a: &Args) -> Result<()> {
    let secs: f32 = a.num("seconds", 20.0)?;
    let n = (secs * 48000.0) as usize;
    let mut rng = Rng(12345);
    // speech-like: modulated harmonic tone + noise
    let x: Vec<f32> = (0..n)
        .map(|i| {
            let t = i as f32 / 48000.0;
            let env = (0.5 + 0.5 * (2.0 * std::f32::consts::PI * 3.0 * t).sin()).powi(2);
            let mut v = 0.0;
            for h in 1..12 {
                v += (2.0 * std::f32::consts::PI * 140.0 * h as f32 * t).sin() / h as f32;
            }
            0.1 * env * v + 0.02 * rng.bip()
        })
        .collect();
    let cases: &[(&str, bool, bool, u32, usize)] = &[
        ("DF seul, 48k/480", true, false, 48000, 480),
        ("chaine complete, 48k/480", true, true, 48000, 480),
        ("chaine sans DF, 48k/480", false, true, 48000, 480),
        ("chaine complete, 48k/256", true, true, 48000, 256),
        ("chaine complete, 44.1k/441 (resampling)", true, true, 44100, 441),
    ];
    let only: Option<usize> = a.get("only").and_then(|s| s.parse().ok());
    for (ci, &(label, ns, chain, rate, block)) in cases.iter().enumerate() {
        if only.is_some_and(|o| o != ci) {
            continue;
        }
        let mut v = RxVoice::new()?;
        v.set_param(P::DF_ENABLED, if ns { 1.0 } else { 0.0 });
        if !chain {
            for p in [P::HPF_ENABLED, P::EXP_ENABLED, P::DEESS_ENABLED, P::COMP_ENABLED, P::AGC_ENABLED, P::LIM_ENABLED] {
                v.set_param(p, 0.0);
            }
        }
        configure(&v, a)?;
        let xin = resample_all(&x, 48000, rate);
        let (_, st) = run(&mut v, &xin, 1, rate, block, true);
        st.print(label);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// live monitor (WASAPI shared via cpal)

fn cmd_devices() -> Result<()> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    println!("hote audio: {:?}", host.id());
    let di = host.default_input_device().and_then(|d| d.name().ok()).unwrap_or_default();
    let dout = host.default_output_device().and_then(|d| d.name().ok()).unwrap_or_default();
    println!("Entrees:");
    for d in host.input_devices()? {
        let name = d.name().unwrap_or_default();
        let cfg = d.default_input_config().map(|c| format!("{} Hz, {} ch, {:?}", c.sample_rate().0, c.channels(), c.sample_format())).unwrap_or_default();
        println!("  {} {}  [{}]", if name == di { "*" } else { " " }, name, cfg);
    }
    println!("Sorties:");
    for d in host.output_devices()? {
        let name = d.name().unwrap_or_default();
        let cfg = d.default_output_config().map(|c| format!("{} Hz, {} ch, {:?}", c.sample_rate().0, c.channels(), c.sample_format())).unwrap_or_default();
        println!("  {} {}  [{}]", if name == dout { "*" } else { " " }, name, cfg);
    }
    Ok(())
}

fn find_device(input: bool, sub: Option<&str>) -> Result<cpal::Device> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    match sub {
        None => if input { host.default_input_device() } else { host.default_output_device() }.ok_or_else(|| anyhow!("pas de peripherique par defaut")),
        Some(s) => {
            let s = s.to_lowercase();
            let mut it = if input { host.input_devices()? } else { host.output_devices()? };
            it.find(|d| d.name().map(|n| n.to_lowercase().contains(&s)).unwrap_or(false)).ok_or_else(|| anyhow!("peripherique introuvable: {}", s))
        }
    }
}

fn cmd_live(a: &Args) -> Result<()> {
    use cpal::traits::{DeviceTrait, StreamTrait};
    use cpal::SampleFormat;
    let secs: f32 = a.num("seconds", 0.0)?;
    let playback = !a.flag("no-playback");
    let indev = find_device(true, a.get("in"))?;
    let icfg = indev.default_input_config()?;
    let in_rate = icfg.sample_rate().0;
    let in_ch = icfg.channels() as usize;
    let in_fmt = icfg.sample_format();
    println!("micro : {} ({} Hz, {} ch, {:?})", indev.name()?, in_rate, in_ch, in_fmt);

    let voice = Arc::new(new_voice(a)?);
    let (lat0, _) = voice.latency();
    let _ = lat0;

    // processed mono at output rate
    let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::with_capacity(48000)));
    let record = a.get("record").map(PathBuf::from);
    let rec_raw: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
    let rec_out: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
    let cb_ns_sum = Arc::new(AtomicU64::new(0));
    let cb_ns_max = Arc::new(AtomicU64::new(0));
    let cb_count = Arc::new(AtomicU64::new(0));
    let cb_frames = Arc::new(AtomicU64::new(0));
    let underflows = Arc::new(AtomicU64::new(0));
    let cyc_sum = Arc::new(AtomicU64::new(0));

    // output device
    let (out_stream, out_rate) = if playback {
        let outdev = find_device(false, a.get("out"))?;
        let ocfg_def = outdev.default_output_config()?;
        // prefer the mic rate if supported to avoid an extra resampler
        let ocfg = outdev
            .supported_output_configs()?
            .find(|c| c.min_sample_rate().0 <= in_rate && c.max_sample_rate().0 >= in_rate && c.sample_format() == ocfg_def.sample_format() && c.channels() == ocfg_def.channels())
            .map(|c| c.with_sample_rate(cpal::SampleRate(in_rate)))
            .unwrap_or(ocfg_def);
        let out_rate = ocfg.sample_rate().0;
        let out_ch = ocfg.channels() as usize;
        println!("casque: {} ({} Hz, {} ch, {:?})", outdev.name()?, out_rate, out_ch, ocfg.sample_format());
        let ring_o = ring.clone();
        let uf = underflows.clone();
        let target = (out_rate as usize) * 30 / 1000; // 30 ms jitter buffer
        let primed = Arc::new(AtomicBool::new(false));
        let fill = move |data: &mut [f32]| {
            let mut q = ring_o.lock().unwrap();
            if !primed.load(Ordering::Relaxed) {
                if q.len() < target {
                    data.fill(0.0);
                    return;
                }
                primed.store(true, Ordering::Relaxed);
            }
            // keep the buffer from drifting upward (clock drift between devices)
            while q.len() > target * 3 {
                q.pop_front();
            }
            for f in data.chunks_mut(out_ch) {
                let v = match q.pop_front() {
                    Some(v) => v,
                    None => {
                        uf.fetch_add(1, Ordering::Relaxed);
                        0.0
                    }
                };
                f.fill(v);
            }
        };
        let err = |e| eprintln!("erreur sortie: {}", e);
        let cfg: cpal::StreamConfig = ocfg.config();
        let s = match ocfg.sample_format() {
            SampleFormat::F32 => outdev.build_output_stream(&cfg, move |d: &mut [f32], _| fill(d), err, None)?,
            SampleFormat::I16 => {
                let mut tmp = Vec::new();
                outdev.build_output_stream(
                    &cfg,
                    move |d: &mut [i16], _| {
                        tmp.resize(d.len(), 0.0);
                        fill(&mut tmp);
                        for (o, &v) in d.iter_mut().zip(tmp.iter()) {
                            *o = (v.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    },
                    err,
                    None,
                )?
            }
            f => bail!("format de sortie non gere: {:?}", f),
        };
        (Some(s), out_rate)
    } else {
        (None, in_rate)
    };

    // input stream: all DSP happens here (single audio thread)
    let v_in = voice.clone();
    let ring_i = ring.clone();
    let (rr, ro) = (rec_raw.clone(), rec_out.clone());
    let recording = record.is_some();
    let (cs, cm, cc, cf) = (cb_ns_sum.clone(), cb_ns_max.clone(), cb_count.clone(), cb_frames.clone());
    let mut out_rs = if out_rate != in_rate { Some(Resampler::new(in_rate, out_rate, 8192)) } else { None };
    let mut outbuf: Vec<f32> = Vec::new();
    let mut mono: Vec<f32> = Vec::new();
    let mut rs_tmp: Vec<f32> = Vec::new();
    let mut mmcss_done = false;
    let hz = tsc_hz();
    let cyc_sum_cb = cyc_sum.clone();
    let mut handle = move |data: &[f32]| {
        if !mmcss_done {
            mmcss_done = true;
            if !cycles::mmcss_pro_audio() {
                eprintln!("(MMCSS Pro Audio indisponible)");
            }
        }
        let frames = data.len() / in_ch;
        outbuf.resize(data.len(), 0.0);
        let c0 = cycles::now();
        let t0 = Instant::now();
        unsafe { v_in.process_raw(data.as_ptr(), outbuf.as_mut_ptr(), frames, in_ch, in_rate) };
        let dt = t0.elapsed().as_nanos() as u64;
        cyc_sum_cb.fetch_add(((cycles::now() - c0) as f64 / hz * 1e9) as u64, Ordering::Relaxed);
        cs.fetch_add(dt, Ordering::Relaxed);
        cm.fetch_max(dt, Ordering::Relaxed);
        cc.fetch_add(1, Ordering::Relaxed);
        cf.fetch_add(frames as u64, Ordering::Relaxed);
        mono.clear();
        mono.extend(outbuf.iter().step_by(in_ch));
        if recording {
            rr.lock().unwrap().extend(data.iter().step_by(in_ch));
            ro.lock().unwrap().extend_from_slice(&mono);
        }
        if playback {
            let mut q = ring_i.lock().unwrap();
            match &mut out_rs {
                Some(r) => {
                    for c in mono.chunks(4096) {
                        rs_tmp.resize(r.max_out(c.len()), 0.0);
                        let m = r.process(c, &mut rs_tmp);
                        q.extend(&rs_tmp[..m]);
                    }
                }
                None => q.extend(&mono),
            }
        }
    };
    let err = |e| eprintln!("erreur entree: {}", e);
    let icfg_s: cpal::StreamConfig = icfg.config();
    let in_stream = match in_fmt {
        SampleFormat::F32 => indev.build_input_stream(&icfg_s, move |d: &[f32], _| handle(d), err, None)?,
        SampleFormat::I16 => {
            let mut tmp = Vec::new();
            indev.build_input_stream(
                &icfg_s,
                move |d: &[i16], _| {
                    tmp.clear();
                    tmp.extend(d.iter().map(|&v| v as f32 / 32768.0));
                    handle(&tmp)
                },
                err,
                None,
            )?
        }
        f => bail!("format d'entree non gere: {:?}", f),
    };
    in_stream.play()?;
    if let Some(s) = &out_stream {
        s.play()?;
    }
    let stop = Arc::new(AtomicBool::new(false));
    if secs <= 0.0 {
        let st = stop.clone();
        std::thread::spawn(move || {
            let mut l = String::new();
            let _ = std::io::stdin().read_line(&mut l);
            st.store(true, Ordering::Relaxed);
        });
        println!("En direct. Entree pour arreter.");
    } else {
        println!("En direct pendant {} s.", secs);
    }
    let t_start = Instant::now();
    while !stop.load(Ordering::Relaxed) && (secs <= 0.0 || t_start.elapsed().as_secs_f32() < secs) {
        std::thread::sleep(Duration::from_millis(500));
        let m = voice.meters();
        let n = cb_count.swap(0, Ordering::Relaxed).max(1);
        let sum = cb_ns_sum.swap(0, Ordering::Relaxed);
        let mx = cb_ns_max.swap(0, Ordering::Relaxed);
        let fr = cb_frames.swap(0, Ordering::Relaxed);
        let cpu_ns = cyc_sum.swap(0, Ordering::Relaxed);
        let audio_ns = fr as f64 * 1e9 / in_rate as f64;
        let (lat, r) = voice.latency();
        println!(
            "in {:6.1} dB | out {:6.1} dB | plancher {:6.1} dB | NS -{:4.1} dB | GR comp {:5.1} lim {:5.1} exp {:5.1} | voix {} | CPU {:4.1}% (thread {:4.1}%, max {:.2} ms/{} trames) | lat {:.1} ms | underflows {}",
            m[params::M_IN_PEAK_DB],
            m[params::M_OUT_PEAK_DB],
            m[params::M_NOISE_FLOOR_DB],
            m[params::M_NS_REDUCTION_DB],
            m[params::M_GR_COMP_DB],
            m[params::M_GR_LIM_DB],
            m[params::M_GR_EXP_DB],
            if m[params::M_VOICE_ACTIVE] > 0.5 { "oui" } else { "non" },
            sum as f64 / audio_ns.max(1.0) * 100.0,
            cpu_ns as f64 / audio_ns.max(1.0) * 100.0,
            mx as f64 / 1e6,
            fr / n,
            lat as f32 * 1000.0 / r as f32,
            underflows.load(Ordering::Relaxed)
        );
    }
    drop(in_stream);
    drop(out_stream);
    if let Some(p) = record {
        let raw = rec_raw.lock().unwrap();
        let out = rec_out.lock().unwrap();
        let stem = p.with_extension("");
        let pr = PathBuf::from(format!("{}_brut.wav", stem.display()));
        let po = PathBuf::from(format!("{}_traite.wav", stem.display()));
        write_wav(&pr, &raw, 1, in_rate)?;
        write_wav(&po, &out, 1, in_rate)?;
        println!("enregistre: {} et {}", pr.display(), po.display());
    }
    Ok(())
}

// ---------------------------------------------------------------------------

fn usage() {
    println!(
        "rxvoice-cli {}\n\
         Commandes:\n\
         \x20 process <in.wav> <out.wav> [--preset leger|normal|fort] [--eq neutre|clair|chaud|radio]\n\
         \x20         [--set nom=valeur]... [--block N] [--ab ab.wav] [--ns-only] [--no-ns] [--no-compensate]\n\
         \x20 bench   [--seconds 20]                     mesure CPU/RTF/latence/allocations\n\
         \x20 gen     --speech parole.wav [--noise bruit.wav]... [--out testdata] [--snr 0,5,10]\n\
         \x20 eval    --clean testdata/clean.wav --noisy mix.wav [--noisy ...] [--presets leger,normal,fort] [--out dossier]\n\
         \x20 devices                                    liste les peripheriques audio\n\
         \x20 live    [--in micro] [--out casque] [--seconds N] [--no-playback] [--record prefixe.wav] + options de reglage\n\
         \x20 params                                     liste les parametres (id, nom, min, max, defaut)",
        rxvoice::VERSION
    );
}

fn main() -> Result<()> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let a = Args::parse(&argv)?;
    match a.pos.first().map(|s| s.as_str()) {
        Some("process") => cmd_process(&a),
        Some("bench") => cmd_bench(&a),
        Some("gen") => cmd_gen(&a),
        Some("eval") => cmd_eval(&a),
        Some("devices") => cmd_devices(),
        Some("live") => cmd_live(&a),
        Some("params") => {
            for (p, name, lo, hi, d) in rxvoice::PARAM_INFO {
                println!("{:>3}  {:<20} [{} .. {}]  defaut {}", *p as u32, name, lo, hi, d);
            }
            Ok(())
        }
        _ => {
            usage();
            Ok(())
        }
    }
}
