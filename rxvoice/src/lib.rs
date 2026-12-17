//! rxvoice: real-time microphone processing core.
//!
//! DeepFilterNet3 (embedded, tract backend) noise suppression followed by a
//! broadcast-style voice chain. Mono 48 kHz internally, 10 ms hops, any device
//! rate / channel count at the boundary. See `ffi` for the C ABI.

pub mod chain;
pub mod dsp;
pub mod engine;
pub mod ffi;
pub mod params;
pub mod resampler;

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

pub use params::{Shared, P, PARAM_COUNT, PARAM_INFO};

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub const SAMPLE_RATE: u32 = 48_000;
pub const HOP: usize = 480;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Sets FTZ/DAZ for the current thread while alive (x86_64), restores on drop.
pub struct DenormalGuard {
    #[cfg(target_arch = "x86_64")]
    old: u32,
}

impl DenormalGuard {
    #[allow(deprecated)]
    #[inline]
    pub fn new() -> Self {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            use std::arch::x86_64::{_mm_getcsr, _mm_setcsr};
            let old = _mm_getcsr();
            _mm_setcsr(old | 0x8040);
            DenormalGuard { old }
        }
        #[cfg(not(target_arch = "x86_64"))]
        DenormalGuard {}
    }
}

impl Default for DenormalGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DenormalGuard {
    #[allow(deprecated)]
    #[inline]
    fn drop(&mut self) {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            std::arch::x86_64::_mm_setcsr(self.old)
        }
    }
}

/// Handle shared by the C API.
///
/// Threading contract: `process`/`prepare` from ONE audio thread at a time;
/// `set_param`, `set_preset`, `get_meters`, `latency` from any thread (atomics only).
pub struct RxVoice {
    shared: Arc<Shared>,
    engine: UnsafeCell<engine::Engine>,
    latency: AtomicU32,
    rate: AtomicU32,
}

unsafe impl Sync for RxVoice {}
unsafe impl Send for RxVoice {}

impl RxVoice {
    /// Loads the embedded DeepFilterNet3 model (takes a few hundred ms; not real-time safe).
    pub fn new() -> anyhow::Result<Self> {
        let shared = Arc::new(Shared::new());
        shared.apply_preset(params::PRESET_NORMAL);
        let eng = engine::Engine::new(shared.clone())?;
        let lat = eng.latency_samples() as u32;
        Ok(RxVoice { shared, engine: UnsafeCell::new(eng), latency: AtomicU32::new(lat), rate: AtomicU32::new(SAMPLE_RATE) })
    }

    pub fn shared(&self) -> &Shared {
        &self.shared
    }

    pub fn set_param(&self, p: P, v: f32) -> bool {
        self.shared.set(p, v)
    }

    pub fn get_param(&self, p: P) -> f32 {
        self.shared.get(p)
    }

    pub fn set_preset(&self, preset: u32) -> bool {
        self.shared.apply_preset(preset)
    }

    pub fn meters(&self) -> [f32; params::METER_COUNT] {
        let mut m = [0f32; params::METER_COUNT];
        self.shared.meters(&mut m);
        m
    }

    /// (latency in device samples, device rate)
    pub fn latency(&self) -> (u32, u32) {
        (self.latency.load(Ordering::Relaxed), self.rate.load(Ordering::Relaxed))
    }

    /// # Safety
    /// Must not be called concurrently with `process`/`prepare` on another thread.
    #[allow(clippy::mut_from_ref)]
    unsafe fn eng(&self) -> &mut engine::Engine {
        &mut *self.engine.get()
    }

    /// Prepare for a device rate (allocates resamplers if needed). Call outside the RT path.
    ///
    /// # Safety
    /// See threading contract.
    pub unsafe fn prepare(&self, rate: u32) {
        let e = self.eng();
        e.prepare(rate);
        self.publish_latency(e);
    }

    fn publish_latency(&self, e: &engine::Engine) {
        self.latency.store(e.latency_samples() as u32, Ordering::Relaxed);
        self.rate.store(e.rate(), Ordering::Relaxed);
    }

    /// # Safety
    /// Pointers valid for `frames*channels` floats (may alias); single audio thread.
    pub unsafe fn process_raw(&self, input: *const f32, output: *mut f32, frames: usize, channels: usize, rate: u32) {
        let _ftz = DenormalGuard::new();
        let e = self.eng();
        e.process_raw(input, output, frames, channels, rate);
        self.publish_latency(e);
    }

    /// Safe single-threaded convenience wrapper.
    pub fn process(&mut self, input: &[f32], output: &mut [f32], channels: usize, rate: u32) {
        let frames = input.len().min(output.len()) / channels.max(1);
        unsafe { self.process_raw(input.as_ptr(), output.as_mut_ptr(), frames, channels, rate) }
    }

    /// Internal latency of the 48 kHz core (NS + limiter), in 48 kHz samples.
    pub fn core_latency_48k(&self) -> usize {
        unsafe { (*self.engine.get()).internal_latency_48k() }
    }

    pub fn df_latency_48k(&self) -> usize {
        unsafe { (*self.engine.get()).df_latency_48k() }
    }
}
