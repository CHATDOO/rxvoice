//! C ABI. Every entry point catches panics; null handles are rejected.
//! Return codes: 0 = OK, -1 = null/invalid argument, -2 = unknown id, -3 = internal error.

use std::ffi::{c_char, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::OnceLock;

use crate::params::{self, param_from_u32, METER_COUNT, PARAM_INFO};
use crate::RxVoice;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct RxvMeters {
    pub in_peak_db: f32,
    pub in_rms_db: f32,
    pub out_peak_db: f32,
    pub out_rms_db: f32,
    pub gr_expander_db: f32,
    pub gr_deesser_db: f32,
    pub gr_compressor_db: f32,
    pub gr_limiter_db: f32,
    pub gr_total_db: f32,
    pub noise_floor_db: f32,
    pub ns_reduction_db: f32,
    pub ns_lsnr_db: f32,
    pub agc_gain_db: f32,
    pub voice_active: f32,
    pub underruns: f32,
    pub ns_errors: f32,
}

const _: () = assert!(std::mem::size_of::<RxvMeters>() == METER_COUNT * 4);

fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// Creates an instance (loads the embedded model, ~0.1-1 s). NULL on failure.
#[no_mangle]
pub extern "C" fn rxv_create() -> *mut RxVoice {
    guard(std::ptr::null_mut(), || match RxVoice::new() {
        Ok(v) => Box::into_raw(Box::new(v)),
        Err(_) => std::ptr::null_mut(),
    })
}

/// # Safety
/// `h` must come from `rxv_create` and must not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn rxv_destroy(h: *mut RxVoice) {
    if !h.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(h))));
    }
}

/// Optional, non-real-time: pre-allocates resamplers for `sample_rate`.
///
/// # Safety
/// Valid handle; not concurrently with `rxv_process`.
#[no_mangle]
pub unsafe extern "C" fn rxv_prepare(h: *mut RxVoice, sample_rate: u32) -> i32 {
    if h.is_null() || !(8000..=384_000).contains(&sample_rate) {
        return -1;
    }
    guard(-3, || {
        (*h).prepare(sample_rate);
        0
    })
}

/// Processes interleaved float32. `input` may equal `output` (in place).
/// All channels are downmixed (see param input_channel); the mono result is
/// written to every output channel.
///
/// # Safety
/// Pointers valid for `frames*channels` floats; one audio thread at a time.
#[no_mangle]
pub unsafe extern "C" fn rxv_process(h: *mut RxVoice, input: *const f32, output: *mut f32, frames: u32, channels: u32, sample_rate: u32) -> i32 {
    if h.is_null() || input.is_null() || output.is_null() || channels == 0 || channels > 32 || !(8000..=384_000).contains(&sample_rate) {
        return -1;
    }
    let r = guard(-3, || {
        (*h).process_raw(input, output, frames as usize, channels as usize, sample_rate);
        0
    });
    if r != 0 {
        // never leave garbage in the output buffer
        std::ptr::write_bytes(output, 0, frames as usize * channels as usize);
    }
    r
}

/// # Safety
/// Valid handle. Thread-safe (atomic).
#[no_mangle]
pub unsafe extern "C" fn rxv_set_param(h: *mut RxVoice, id: u32, value: f32) -> i32 {
    if h.is_null() {
        return -1;
    }
    match param_from_u32(id) {
        Some(p) => {
            if (*h).set_param(p, value) {
                0
            } else {
                -1
            }
        }
        None => -2,
    }
}

/// # Safety
/// Valid handle. Returns NaN for unknown ids.
#[no_mangle]
pub unsafe extern "C" fn rxv_get_param(h: *const RxVoice, id: u32) -> f32 {
    if h.is_null() {
        return f32::NAN;
    }
    param_from_u32(id).map(|p| (*h).get_param(p)).unwrap_or(f32::NAN)
}

/// 0 = Leger, 1 = Normal, 2 = Fort. Only touches suppression/dynamics params.
///
/// # Safety
/// Valid handle. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn rxv_set_preset(h: *mut RxVoice, preset: u32) -> i32 {
    if h.is_null() {
        return -1;
    }
    if (*h).set_preset(preset) {
        0
    } else {
        -2
    }
}

/// # Safety
/// Valid handle and `out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn rxv_get_meters(h: *const RxVoice, out: *mut RxvMeters) -> i32 {
    if h.is_null() || out.is_null() {
        return -1;
    }
    let m = (*h).meters();
    std::ptr::copy_nonoverlapping(m.as_ptr(), out as *mut f32, METER_COUNT);
    0
}

/// Total input->output latency in samples at the rate of the last
/// `rxv_process`/`rxv_prepare` call (48000 before any call).
///
/// # Safety
/// Valid handle. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn rxv_get_latency_samples(h: *const RxVoice) -> u32 {
    if h.is_null() {
        return 0;
    }
    (*h).latency().0
}

/// # Safety
/// Valid handle. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn rxv_get_latency_ms(h: *const RxVoice) -> f32 {
    if h.is_null() {
        return 0.0;
    }
    let (s, r) = (*h).latency();
    s as f32 * 1000.0 / r.max(1) as f32
}

#[no_mangle]
pub extern "C" fn rxv_param_count() -> u32 {
    PARAM_INFO.len() as u32
}

fn names() -> &'static [CString] {
    static N: OnceLock<Vec<CString>> = OnceLock::new();
    N.get_or_init(|| PARAM_INFO.iter().map(|p| CString::new(p.1).unwrap()).collect())
}

/// Static, NUL-terminated ASCII name; NULL for unknown ids.
#[no_mangle]
pub extern "C" fn rxv_param_name(id: u32) -> *const c_char {
    names().get(id as usize).map(|s| s.as_ptr()).unwrap_or(std::ptr::null())
}

/// # Safety
/// Out pointers may be NULL.
#[no_mangle]
pub unsafe extern "C" fn rxv_param_range(id: u32, min: *mut f32, max: *mut f32, def: *mut f32) -> i32 {
    match PARAM_INFO.get(id as usize) {
        Some(&(_, _, lo, hi, d)) => {
            if !min.is_null() {
                *min = lo;
            }
            if !max.is_null() {
                *max = hi;
            }
            if !def.is_null() {
                *def = d;
            }
            0
        }
        None => -2,
    }
}

#[no_mangle]
pub extern "C" fn rxv_version() -> *const c_char {
    static V: OnceLock<CString> = OnceLock::new();
    V.get_or_init(|| CString::new(format!("rxvoice {} (DeepFilterNet3{})", crate::VERSION, if cfg!(feature = "low-latency") { " LL" } else { "" })).unwrap()).as_ptr()
}

pub const PRESETS: [u32; 3] = [params::PRESET_LEGER, params::PRESET_NORMAL, params::PRESET_FORT];
