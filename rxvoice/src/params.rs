//! Parameter table, presets and lock-free shared state (UI thread -> audio thread).

use std::sync::atomic::{AtomicU32, Ordering};

macro_rules! params {
    ($( $id:ident = $n:expr, $name:expr, $min:expr, $max:expr, $def:expr; )*) => {
        /// Stable parameter identifiers (also exported in rxvoice.h as RXV_P_*).
        #[repr(u32)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[allow(non_camel_case_types)]
        pub enum P { $( $id = $n, )* }
        pub const PARAM_INFO: &[(P, &str, f32, f32, f32)] = &[ $( (P::$id, $name, $min, $max, $def), )* ];
    };
}

params! {
    BYPASS            = 0,  "bypass",            0.0,    1.0,    0.0;
    MUTE              = 1,  "mute",              0.0,    1.0,    0.0;
    INPUT_GAIN_DB     = 2,  "input_gain_db",   -24.0,   24.0,    0.0;
    OUTPUT_GAIN_DB    = 3,  "output_gain_db",  -24.0,   24.0,    0.0;
    INPUT_CHANNEL     = 4,  "input_channel",     0.0,    2.0,    0.0; // 0=moyenne, 1=gauche, 2=droite
    DF_ENABLED        = 5,  "ns_enabled",        0.0,    1.0,    1.0;
    DF_ATTEN_LIM_DB   = 6,  "ns_atten_lim_db",   0.0,  100.0,   40.0; // 100 = illimite
    DF_POSTFILTER     = 7,  "ns_postfilter",     0.0,    0.05,   0.02;
    DF_MIN_THRESH_DB  = 8,  "ns_min_thresh_db", -15.0,  35.0,  -15.0;
    DF_MAX_ERB_DB     = 9,  "ns_max_erb_db",    -15.0,  35.0,   35.0;
    DF_MAX_DF_DB      = 10, "ns_max_df_db",     -15.0,  35.0,   35.0;
    HPF_ENABLED       = 11, "hpf_enabled",       0.0,    1.0,    1.0;
    HPF_FREQ_HZ       = 12, "hpf_freq_hz",      40.0,  200.0,   90.0;
    EXP_ENABLED       = 13, "exp_enabled",       0.0,    1.0,    1.0;
    EXP_THRESH_DB     = 14, "exp_thresh_db",   -80.0,  -20.0,  -50.0;
    EXP_RATIO         = 15, "exp_ratio",         1.0,    4.0,    2.0;
    EXP_RANGE_DB      = 16, "exp_range_db",      0.0,   40.0,   12.0;
    EXP_HYST_DB       = 17, "exp_hyst_db",       0.0,   12.0,    4.0;
    EXP_ATTACK_MS     = 18, "exp_attack_ms",     0.5,   50.0,    3.0;
    EXP_HOLD_MS       = 19, "exp_hold_ms",       0.0,  500.0,  150.0;
    EXP_RELEASE_MS    = 20, "exp_release_ms",   20.0, 2000.0,  250.0;
    DEESS_ENABLED     = 21, "deess_enabled",     0.0,    1.0,    1.0;
    DEESS_FREQ_HZ     = 22, "deess_freq_hz",  4000.0, 10000.0, 6500.0;
    DEESS_THRESH_DB   = 23, "deess_thresh_db", -30.0,    0.0,  -14.0; // HF relatif au plein-bande
    DEESS_RANGE_DB    = 24, "deess_range_db",    0.0,   20.0,    6.0;
    EQ_PRESET         = 25, "eq_preset",         0.0,    3.0,    0.0; // 0 Neutre 1 Clair 2 Chaud 3 Radio
    EQ_AMOUNT         = 26, "eq_amount",         0.0,    1.5,    1.0;
    COMP_ENABLED      = 27, "comp_enabled",      0.0,    1.0,    1.0;
    COMP_THRESH_DB    = 28, "comp_thresh_db",  -50.0,    0.0,  -22.0;
    COMP_RATIO        = 29, "comp_ratio",        1.0,   20.0,    3.0;
    COMP_KNEE_DB      = 30, "comp_knee_db",      0.0,   24.0,    6.0;
    COMP_ATTACK_MS    = 31, "comp_attack_ms",    0.5,  100.0,    8.0;
    COMP_RELEASE_MS   = 32, "comp_release_ms",  20.0, 1000.0,  150.0;
    COMP_AUTO_MAKEUP  = 33, "comp_auto_makeup",  0.0,    1.0,    1.0;
    COMP_MAKEUP_DB    = 34, "comp_makeup_db",    0.0,   24.0,    0.0;
    AGC_ENABLED       = 35, "agc_enabled",       0.0,    1.0,    0.0;
    AGC_TARGET_DB     = 36, "agc_target_db",   -40.0,  -10.0,  -20.0;
    AGC_MAX_GAIN_DB   = 37, "agc_max_gain_db",   0.0,   30.0,   12.0;
    LIM_ENABLED       = 38, "lim_enabled",       0.0,    1.0,    1.0;
    LIM_CEILING_DB    = 39, "lim_ceiling_db",  -12.0,    0.0,   -1.0;
    LIM_RELEASE_MS    = 40, "lim_release_ms",    5.0,  500.0,   60.0;
}

pub const PARAM_COUNT: usize = PARAM_INFO.len();

/// Processing-strength presets.
pub const PRESET_LEGER: u32 = 0;
pub const PRESET_NORMAL: u32 = 1;
pub const PRESET_FORT: u32 = 2;

pub fn preset_values(preset: u32) -> Option<&'static [(P, f32)]> {
    use P::*;
    const LEGER: &[(P, f32)] = &[
        (DF_ENABLED, 1.0), (DF_ATTEN_LIM_DB, 20.0), (DF_POSTFILTER, 0.0),
        (EXP_ENABLED, 1.0), (EXP_THRESH_DB, -55.0), (EXP_RATIO, 1.5), (EXP_RANGE_DB, 6.0),
        (DEESS_ENABLED, 1.0), (DEESS_THRESH_DB, -12.0), (DEESS_RANGE_DB, 4.0),
        (COMP_ENABLED, 1.0), (COMP_THRESH_DB, -20.0), (COMP_RATIO, 2.0), (COMP_KNEE_DB, 8.0),
        (COMP_ATTACK_MS, 10.0), (COMP_RELEASE_MS, 180.0),
    ];
    const NORMAL: &[(P, f32)] = &[
        (DF_ENABLED, 1.0), (DF_ATTEN_LIM_DB, 40.0), (DF_POSTFILTER, 0.02),
        (EXP_ENABLED, 1.0), (EXP_THRESH_DB, -50.0), (EXP_RATIO, 2.0), (EXP_RANGE_DB, 12.0),
        (DEESS_ENABLED, 1.0), (DEESS_THRESH_DB, -14.0), (DEESS_RANGE_DB, 6.0),
        (COMP_ENABLED, 1.0), (COMP_THRESH_DB, -22.0), (COMP_RATIO, 3.0), (COMP_KNEE_DB, 6.0),
        (COMP_ATTACK_MS, 8.0), (COMP_RELEASE_MS, 150.0),
    ];
    const FORT: &[(P, f32)] = &[
        (DF_ENABLED, 1.0), (DF_ATTEN_LIM_DB, 100.0), (DF_POSTFILTER, 0.02),
        (EXP_ENABLED, 1.0), (EXP_THRESH_DB, -45.0), (EXP_RATIO, 2.5), (EXP_RANGE_DB, 20.0),
        (DEESS_ENABLED, 1.0), (DEESS_THRESH_DB, -16.0), (DEESS_RANGE_DB, 8.0),
        (COMP_ENABLED, 1.0), (COMP_THRESH_DB, -24.0), (COMP_RATIO, 4.0), (COMP_KNEE_DB, 6.0),
        (COMP_ATTACK_MS, 6.0), (COMP_RELEASE_MS, 120.0),
    ];
    match preset {
        PRESET_LEGER => Some(LEGER),
        PRESET_NORMAL => Some(NORMAL),
        PRESET_FORT => Some(FORT),
        _ => None,
    }
}

pub fn param_by_name(name: &str) -> Option<P> {
    PARAM_INFO.iter().find(|p| p.1.eq_ignore_ascii_case(name)).map(|p| p.0)
}

pub fn param_from_u32(id: u32) -> Option<P> {
    PARAM_INFO.get(id as usize).map(|p| p.0)
}

/// Meter indices (layout of `RxvMeters` in the C API).
pub const M_IN_PEAK_DB: usize = 0;
pub const M_IN_RMS_DB: usize = 1;
pub const M_OUT_PEAK_DB: usize = 2;
pub const M_OUT_RMS_DB: usize = 3;
pub const M_GR_EXP_DB: usize = 4;
pub const M_GR_DEESS_DB: usize = 5;
pub const M_GR_COMP_DB: usize = 6;
pub const M_GR_LIM_DB: usize = 7;
pub const M_GR_TOTAL_DB: usize = 8;
pub const M_NOISE_FLOOR_DB: usize = 9;
pub const M_NS_REDUCTION_DB: usize = 10;
pub const M_NS_LSNR_DB: usize = 11;
pub const M_AGC_GAIN_DB: usize = 12;
pub const M_VOICE_ACTIVE: usize = 13;
pub const M_UNDERRUNS: usize = 14;
pub const M_DF_ERRORS: usize = 15;
pub const METER_COUNT: usize = 16;

/// State shared between control threads and the audio thread. Only atomics.
pub struct Shared {
    values: [AtomicU32; PARAM_COUNT],
    generation: AtomicU32,
    meters: [AtomicU32; METER_COUNT],
}

impl Shared {
    pub fn new() -> Self {
        let s = Shared {
            values: std::array::from_fn(|i| AtomicU32::new(PARAM_INFO[i].4.to_bits())),
            generation: AtomicU32::new(1),
            meters: std::array::from_fn(|_| AtomicU32::new((-120.0f32).to_bits())),
        };
        s.set_meter(M_GR_EXP_DB, 0.0);
        s.set_meter(M_GR_DEESS_DB, 0.0);
        s.set_meter(M_GR_COMP_DB, 0.0);
        s.set_meter(M_GR_LIM_DB, 0.0);
        s.set_meter(M_GR_TOTAL_DB, 0.0);
        s.set_meter(M_NS_REDUCTION_DB, 0.0);
        s.set_meter(M_AGC_GAIN_DB, 0.0);
        s.set_meter(M_VOICE_ACTIVE, 0.0);
        s.set_meter(M_UNDERRUNS, 0.0);
        s.set_meter(M_DF_ERRORS, 0.0);
        s
    }

    /// Returns false if id unknown or value not finite. Value is clamped to range.
    pub fn set(&self, p: P, v: f32) -> bool {
        if !v.is_finite() {
            return false;
        }
        let (_, _, lo, hi, _) = PARAM_INFO[p as usize];
        self.values[p as usize].store(v.clamp(lo, hi).to_bits(), Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Release);
        true
    }

    #[inline]
    pub fn get(&self, p: P) -> f32 {
        f32::from_bits(self.values[p as usize].load(Ordering::Relaxed))
    }

    pub fn apply_preset(&self, preset: u32) -> bool {
        match preset_values(preset) {
            Some(vals) => {
                for &(p, v) in vals {
                    let (_, _, lo, hi, _) = PARAM_INFO[p as usize];
                    self.values[p as usize].store(v.clamp(lo, hi).to_bits(), Ordering::Relaxed);
                }
                self.generation.fetch_add(1, Ordering::Release);
                true
            }
            None => false,
        }
    }

    #[inline]
    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    /// Copies all parameters into a plain array (audio thread, no allocation).
    pub fn snapshot(&self, out: &mut [f32; PARAM_COUNT]) {
        for (o, a) in out.iter_mut().zip(self.values.iter()) {
            *o = f32::from_bits(a.load(Ordering::Relaxed));
        }
    }

    #[inline]
    pub fn set_meter(&self, idx: usize, v: f32) {
        self.meters[idx].store(v.to_bits(), Ordering::Relaxed);
    }

    pub fn meters(&self, out: &mut [f32; METER_COUNT]) {
        for (o, a) in out.iter_mut().zip(self.meters.iter()) {
            *o = f32::from_bits(a.load(Ordering::Relaxed));
        }
    }
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ids_are_dense() {
        for (i, p) in PARAM_INFO.iter().enumerate() {
            assert_eq!(p.0 as usize, i, "param {} out of order", p.1);
            assert!(p.2 <= p.4 && p.4 <= p.3, "default out of range for {}", p.1);
        }
    }
}
