//! End-to-end checks of the engine (run with `cargo test --release`).

use rxvoice::{RxVoice, P};

fn dry_chain(v: &RxVoice) {
    for p in [P::DF_ENABLED, P::HPF_ENABLED, P::EXP_ENABLED, P::DEESS_ENABLED, P::COMP_ENABLED, P::AGC_ENABLED, P::LIM_ENABLED] {
        v.set_param(p, 0.0);
    }
    v.set_param(P::EQ_PRESET, 0.0);
}

fn run(v: &mut RxVoice, x: &[f32], ch: usize, rate: u32, block: usize) -> Vec<f32> {
    let mut out = vec![0f32; x.len()];
    for (i, o) in x.chunks(block * ch).zip(out.chunks_mut(block * ch)) {
        v.process(i, o, ch, rate);
    }
    out
}

#[test]
fn reported_latency_matches_impulse() {
    for &(rate, block, ch) in &[(48000u32, 480usize, 1usize), (48000, 256, 2), (44100, 441, 2), (44100, 512, 1), (16000, 160, 1), (96000, 960, 2)] {
        let mut v = RxVoice::new().unwrap();
        dry_chain(&v);
        let n = rate as usize; // 1 s
        let mut x = vec![0f32; n * ch];
        let at = rate as usize / 4;
        for c in 0..ch {
            x[at * ch + c] = 0.5;
        }
        let y = run(&mut v, &x, ch, rate, block);
        let (lat, r) = v.latency();
        assert_eq!(r, rate);
        let peak = (0..n).max_by(|&a, &b| y[a * ch].abs().partial_cmp(&y[b * ch].abs()).unwrap()).unwrap();
        let diff = peak as i64 - (at as i64 + lat as i64);
        assert!(diff.abs() <= 1, "{} Hz / {}: impulse at +{} but reported latency {}", rate, block, peak - at, lat);
        // band-limiting by the resamplers lowers the peak of a single-sample impulse
        let min = if rate == 48000 { 0.49 } else { 0.1 };
        assert!(y[peak * ch].abs() > min, "{} Hz: impulse lost: {}", rate, y[peak * ch]);
    }
}

#[test]
fn limiter_holds_ceiling_on_hot_input() {
    let mut v = RxVoice::new().unwrap();
    v.set_param(P::INPUT_GAIN_DB, 18.0);
    v.set_param(P::OUTPUT_GAIN_DB, 12.0);
    let rate = 48000;
    // loud harmonic-rich signal with fast transients, near full scale
    let x: Vec<f32> = (0..rate * 2)
        .map(|i| {
            let t = i as f32 / rate as f32;
            let env = if (i / 2400) % 2 == 0 { 1.0 } else { 0.2 };
            env * 0.9 * ((2.0 * std::f32::consts::PI * 997.0 * t).sin().signum() * 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 3001.0 * t).sin())
        })
        .collect();
    let y = run(&mut v, &x, 1, rate as u32, 480);
    let ceiling = 10f32.powf(-1.0 / 20.0);
    let pk = y.iter().fold(0f32, |a, &b| a.max(b.abs()));
    assert!(pk <= ceiling + 1e-6, "sample peak {} above ceiling {}", pk, ceiling);
    assert!(y.iter().all(|v| v.is_finite()));
}

#[test]
fn survives_garbage_input() {
    let mut v = RxVoice::new().unwrap();
    let rate = 48000u32;
    let mut x: Vec<f32> = (0..rate as usize).map(|i| ((i * 7919) % 1000) as f32 / 1000.0 - 0.5).collect();
    x[1000] = f32::NAN;
    x[2000] = f32::INFINITY;
    x[3000] = -1e30;
    x[4000] = 1e-40; // subnormal
    let y = run(&mut v, &x, 1, rate, 480);
    assert!(y.iter().all(|v| v.is_finite()), "non-finite output");
    // model must still be alive afterwards (no poisoned state)
    let z: Vec<f32> = (0..rate as usize).map(|i| 0.1 * (i as f32 * 0.05).sin()).collect();
    let y2 = run(&mut v, &z, 1, rate, 480);
    assert!(y2.iter().all(|v| v.is_finite()));
    assert_eq!(v.meters()[rxvoice::params::M_DF_ERRORS], 0.0);
}

#[test]
fn bypass_is_bit_exact_delay() {
    let mut v = RxVoice::new().unwrap();
    v.set_param(P::BYPASS, 1.0);
    let rate = 48000u32;
    let x: Vec<f32> = (0..rate as usize).map(|i| 0.3 * (i as f32 * 0.01).sin()).collect();
    let y = run(&mut v, &x, 1, rate, 480);
    let lat = v.latency().0 as usize;
    // after the 10 ms ramp, output == input delayed by the reported latency
    for i in (lat + 960)..x.len() {
        assert!((y[i] - x[i - lat]).abs() < 1e-6, "mismatch at {}", i);
    }
}
