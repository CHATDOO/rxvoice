# Contributing to rxvoice

Thanks for your interest! Bug reports, tuning feedback (with audio samples or measurements) and pull requests are welcome.

## Reporting bugs

Open an issue using the **Bug report** template. Please include:

- Windows version, CPU model, microphone / audio device and sample rate
- Build command and feature flags used (e.g. `--features mimalloc`, `--features low-latency`)
- Whether the issue happens in the CLI (`process`, `live`), the C API, or the APO inside SonarGG
- Steps to reproduce, expected vs actual result
- Relevant log output, measurements (`rxvoice-cli bench`) or a short audio excerpt if possible

For security issues, please report them privately instead of opening a public issue.

## Development setup

Requirements:

- Windows 10 / 11 x64
- Stable Rust toolchain (`rustup`), MSVC toolchain
- Visual Studio Build Tools (C++ workload) for `rxvoice-cli`, `tests\build_capi_test.cmd` and the APO

```powershell
git clone https://github.com/CHATDOO/rxvoice.git
cd rxvoice

cargo test --release -p rxvoice
cargo build --release -p rxvoice-cli
```

The first release build takes 10–20 minutes because tract is compiled with LTO.

Optional — build the Windows APO (requires `target\release\rxvoice.lib` built with `--features mimalloc`):

```powershell
cargo build --release -p rxvoice --features mimalloc
cd apo
.\build.cmd
powershell -ExecutionPolicy Bypass -File tests\run_tests.ps1 -NoBuild
```

The APO test suite never installs anything and never touches the registry or audio services.

## Pull requests

- Keep changes focused; one topic per PR.
- Follow the existing code style (`cargo fmt`, warnings clean on stable).
- Explain what changed, why, and how it was tested. For DSP changes, include before/after measurements (`rxvoice-cli eval`, `bench`, latency tests) when relevant.
- Do not commit `target/`, `testdata/`, `*.wav`, `apo/bin/`, `apo/obj/` or other generated artifacts.
- Do not add third-party binaries without a compatible license and attribution.

## Licensing

rxvoice is dual-licensed under **MIT OR Apache-2.0**. By contributing, you agree that your contributions are licensed under the same terms, without additional restrictions.
