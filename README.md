# rxvoice

[![CI](https://github.com/CHATDOO/rxvoice/actions/workflows/ci.yml/badge.svg)](https://github.com/CHATDOO/rxvoice/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)

Real-time microphone DSP core for Windows, built to replace NVIDIA Broadcast and SteelSeries Sonar processing on the Logitech PRO X microphone. It is wrapped in a Windows Audio Processing Object (APO, see [`apo/`](apo/)) and driven from [SonarGG](https://github.com/CHATDOO/SonarGG).

[🇫🇷 Lire en Français](README.fr.md)

**Processing chain** (mono, 48 kHz internally, 10 ms blocks):

1. **DeepFilterNet 3 noise suppression**: official Rust library `libDF`, tract backend, model embedded in the DLL (no ONNX Runtime, no external file). Processing is frame by frame (480 samples) and the **model state and STFT are never reset**. Enabling and disabling use a 20 ms crossfade with the dry signal delayed by the same latency. Thresholds follow the official values (-15/35/35 dB, see below). If the device does not run at 48 kHz, the signal is resampled (Kaiser-windowed sinc).
2. **High-pass** 24 dB/oct Butterworth (90 Hz by default).
3. **Downward expander**, soft: ratio 1:2, limited depth, hysteresis, hold and slow release. This is not a noise gate.
4. **Slow AGC**, voice-only (disabled by default).
5. **Voice EQ**: Neutral, Bright, Warm, Radio, with an amount control.
6. **De-esser** on a split band (~6.5 kHz). Detection is relative, so it is independent of voice level, and transparent when idle.
7. **RMS compressor** with soft knee and automatic gain compensation.
8. **Look-ahead limiter** (1.5 ms), ceiling at -1 dBFS, with inter-sample peak estimation.

Settings pass from the UI to the audio thread without locks (atomics). Bypass and mute are crossfaded, at constant latency.

## Build

```
cargo build --release -p rxvoice-cli                 # CLI tool
cargo build --release -p rxvoice --features mimalloc # DLL + static lib (build last)
cargo test  --release -p rxvoice                     # tests (latency, limiter, NaN input, bypass)
tests\build_capi_test.cmd                            # C API smoke test with MSVC
```

Output files: `target\release\rxvoice.dll` (+ `rxvoice.dll.lib`), `target\release\rxvoice.lib` (static), and the header `include\rxvoice.h`.
The CRT is linked statically (`.cargo/config.toml`): the DLL only depends on kernel32, advapi32, bcrypt and ntdll, which it needs to load inside `audiodg`. The first build takes 10 to 20 minutes because tract is compiled with LTO.
Build options: `--features low-latency` uses the DeepFilterNet3 "LL" model (no lookahead, ~20 ms lower latency, higher CPU); `--features mimalloc` is recommended for the DLL.

## Command-line tool

```
rxvoice-cli process in.wav out.wav --preset normal --eq clair --ab ab.wav
rxvoice-cli process in.wav out.wav --set ns_atten_lim_db=30 --set comp_ratio=2.5
rxvoice-cli bench                              # CPU / RTF / latency / allocations
rxvoice-cli gen --speech parole.wav --out testdata   # mixes: fan / keyboard / white noise
rxvoice-cli eval --clean testdata\clean.wav --noisy testdata\mix_clavier_5dB.wav --out testdata\out
rxvoice-cli devices
rxvoice-cli live --in "PRO X" --out "PRO X" --preset normal --record test.wav
rxvoice-cli params                             # full parameter list
```

`process` reports RTF, CPU per 10 ms call (wall time and thread CPU time), latency, and checks the output: peak, 4x oversampled true-peak, samples at or above 0 dBFS, NaN, denormals. `--ab` writes an A/B file: the original, then the processed signal.

`live` captures the microphone through shared-mode WASAPI, applies the processing and plays the result to the headphones. Levels, CPU and latency refresh every 0.5 s; Enter stops it. `--no-playback` monitors nothing and only records; `--record x.wav` writes `x_brut.wav` and `x_traite.wav`. Manual use only.

## Presets and main parameters

| Preset | NS attenuation | Post-filter | Expander | Compressor |
|---|---|---|---|---|
| Light  | 20 dB | 0 | -55 dB, 1:1.5, max 6 dB | -20 dB, 2:1 |
| Normal | 40 dB | 0.02 | -50 dB, 1:2, max 12 dB | -22 dB, 3:1 |
| Strong | unlimited (100) | 0.02 | -45 dB, 1:2.5, max 20 dB | -24 dB, 4:1 |

Expert parameters (id : name, default):
- Noise suppression: 5 `ns_enabled`; 6 `ns_atten_lim_db` (100 = unlimited); 7 `ns_postfilter` (0..0.05); 8-10 LSNR thresholds (-15/35/35).
- Filters and dynamics: 11-12 high-pass; 13-20 expander; 21-24 de-esser.
- EQ and compression: 25 `eq_preset` (0 Neutral, 1 Bright, 2 Warm, 3 Radio); 26 `eq_amount`; 27-34 compressor.
- AGC and limiter: 35-37 AGC; 38-40 limiter (ceiling -1 dBFS).
- General: 0 bypass, 1 mute, 2-3 input and output gains, 4 input channel (average, left or right).

Why the thresholds are -15/35/35: with the "economy" libDF values (-10/30/20), the model drops frames based on the estimated SNR. On keyboard typing, this produced holes in the voice (14% of speech frames). With the official `deep-filter` thresholds, this drops to 0% and SI-SDR gains +10 dB.

## Measurements (i7-12700KF, November 2026, Cyberpunk 2077 running in the background)

**Latency**
- 31.5 ms at 48 kHz with 480-sample blocks: DF3 30 ms (10 ms STFT and 20 ms lookahead) + 1.5 ms limiter.
- 33.2 ms at 44.1 kHz.
- +10 ms if the block size is not a multiple of 10 ms.
- Tests check the announced latency to ±1 sample with an impulse.

**CPU**, thread CPU time per 10 ms call
- DF3: 5.7% of a P-core under light load, 9 to 16% while the game was loading the machine. Re-run `rxvoice-cli bench` with the game closed.
- Voice chain alone: 0.5 to 0.7%. Resampling: about +1%.
- Allocations: none in the rxvoice code. tract makes ~2400 small allocations per frame, hence mimalloc.

**Quality** (`eval`, LibriVox speech, NS only, Normal preset)

| Noise | SI-SDR before → after | Speech frames dropped |
|---|---|---|
| Keyboard 5 dB | 7.8 → 15.7 dB | 0.5% |
| Fan 5 dB | 2.0 → 12.0 dB | 0.5% |
| White noise 0 dB | -3.0 → 14.2 dB | 0.6% |
| Clean speech | 38 dB SI-SDR transparency | 0% |

- The full chain was pushed to +24 dB: peak at -1.00 dBFS, true-peak at -0.82 dBTP worst case.
- No NaN or denormals in the outputs.

## C API (see `include/rxvoice.h`)

```c
RxVoice* rxv_create(void);  void rxv_destroy(RxVoice*);
int  rxv_prepare(RxVoice*, uint32_t sample_rate);
int  rxv_process(RxVoice*, const float* in, float* out, uint32_t frames, uint32_t channels, uint32_t rate);
int  rxv_set_param(RxVoice*, uint32_t id, float v);   float rxv_get_param(const RxVoice*, uint32_t id);
int  rxv_set_preset(RxVoice*, uint32_t preset);       // 0 Light, 1 Normal, 2 Strong
int  rxv_get_meters(const RxVoice*, RxvMeters*);
uint32_t rxv_get_latency_samples(const RxVoice*);     float rxv_get_latency_ms(const RxVoice*);
uint32_t rxv_param_count(void); const char* rxv_param_name(uint32_t); int rxv_param_range(uint32_t, float*, float*, float*);
const char* rxv_version(void);
```

Expected format: interleaved float32, 1 to 32 channels, 8 to 384 kHz, in-place processing allowed. All channels are mixed to mono and the output is copied to every channel.
- **Threads**: `process` and `prepare` must be called from a single audio thread. All other functions, except create and destroy, may be called from any thread.
- **Errors**: every Rust panic is caught, and the output is zeroed on error.
- **Latency**: a block that is a multiple of 480 samples at 48 kHz adds no buffering latency (31.5 ms total). Otherwise, add +10 ms.

C# P/Invoke example:

```csharp
[DllImport("rxvoice.dll")] static extern IntPtr rxv_create();
[DllImport("rxvoice.dll")] static extern int rxv_set_param(IntPtr h, uint id, float v);
[DllImport("rxvoice.dll")] static extern int rxv_get_meters(IntPtr h, out RxvMeters m); // 16-float struct, LayoutKind.Sequential
```

## APO (Windows Audio Processing Object)

`apo/` wraps rxvoice as a user-mode COM APO loaded by `audiodg.exe` (no kernel driver, no virtual device): every application receives the processed microphone. The principle is the same as Equalizer APO.

- **Build**: `cargo build --release -p rxvoice --features mimalloc`, then run `apo\build.cmd` (MSVC x64, static CRT).
- **Install / uninstall**: from the SonarGG UI, or with `apo\install.ps1` / `apo\uninstall.ps1` as administrator (`-DryRun` prints every change; backups go to `C:\Program Files\rxvoice-apo\backup\`).
- **Control**: `rxapo-ctl` (status, enable/disable, presets, parameters) via shared memory `Global\rxvoice_apo_v1` (file fallback `%ProgramData%\rxvoice-apo\shm_v1.bin`); settings persist in `%ProgramData%\rxvoice-apo\settings.txt`.
- Details (install options, shared-memory layout, real-time notes): [`apo/README.md`](apo/README.md).

## Licenses

- DeepFilterNet (`libDF` code and DeepFilterNet3 model weights): © Hendrik Schröter, dual-licensed **MIT or Apache-2.0**. Texts are in `third_party/DeepFilterNet/LICENSE-*` and the upstream commit in `UPSTREAM_COMMIT.txt`. Only the manifest was trimmed; a minor adaptation was made for tract 0.21.19 (`symbols`).
- tract (Sonos): MIT or Apache-2.0. mimalloc: MIT.
- rxvoice code: MIT or Apache-2.0 (see [`LICENSE-MIT`](LICENSE-MIT) and [`LICENSE-APACHE`](LICENSE-APACHE)).
- Test material (not redistributed, `testdata/` folder): LibriVox "Short Story Collection 114" excerpt (public domain); Freesound samples 33711 (CC BY-NC 3.0), 2530 (CC BY 3.0), 573577 (CC0), provided with the DeepFilterNet repository.
