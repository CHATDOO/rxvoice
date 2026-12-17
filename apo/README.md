# rxvoice APO

Windows APO (user-mode COM DLL loaded by `audiodg.exe`, no kernel driver) that applies rxvoice to the physical microphone. Every application receives the processed voice, without a virtual device. The principle is the same as Equalizer APO.

[🇫🇷 Lire en Français](README.fr.md)

## Files

| File | Role |
|---|---|
| `src/rxvoice_apo.cpp/.h/.def` | APO: `CBaseAudioProcessingObject` + `IAudioSystemEffects2`, COM aggregation, factory, exports |
| `src/rxapo_shared.h` | versioned shared memory (seqlocks), SDDL, `settings.txt` file |
| `src/rxapo_ctl.cpp` | `rxapo-ctl.exe` |
| `tests/rxapo_test.cpp` | in-process test host |
| `tests/run_tests.ps1` | full test suite, without installing anything |
| `tests/expected_registration.reg` | expected registry layout |
| `install.ps1`, `uninstall.ps1`, `rxapo_common.ps1` | install and uninstall, administrator required, `-DryRun` |
| `build.cmd` | MSVC build, output in `bin\` |

`rxvoice.lib` is linked **statically**, with the static CRT. The model is embedded. The DLL depends only on kernel32, ntdll, advapi32, bcrypt, ole32 and api-ms-win-core-synch.

## Build and test (without installing anything)

```
build.cmd
powershell -ExecutionPolicy Bypass -File tests\run_tests.ps1 -NoBuild
```

## Install and uninstall (PowerShell as administrator)

```
powershell -ExecutionPolicy Bypass -File install.ps1 -DryRun     # prints everything
powershell -ExecutionPolicy Bypass -File install.ps1             # MFX on the PRO X
powershell -ExecutionPolicy Bypass -File install.ps1 -Slot SFX   # fallback if the APO does not load in MFX
powershell -ExecutionPolicy Bypass -File "C:\Program Files\rxvoice-apo\uninstall.ps1"
```

Install options:
- `-RemoveVendorFx` also removes the Logitech Blue VO!CE APO (EFX/LFX). It is backed up first.
- `-NoRestart` does not restart the audio services.
- `-ExportReg <folder>` writes the .reg files without changing anything.

The backup lives in `C:\Program Files\rxvoice-apo\backup\` (administrators only):
- `FxProperties_original.reg`: full export;
- `install_state.json`: touched values and original value of `DisableProtectedAudioDG`.

The script only writes there on the first install. A read-only copy is kept in `apo\backup\`.

**Writing to MMDevices.** On this machine, the `FxProperties` key grants `SetValue` to administrators (inherited ACE `CCDCSWRPRC;;;BA`), so a `reg import` as administrator is enough. If the ACL refuses it, the script repeats the same import once **as SYSTEM** through a temporary scheduled task, deleted immediately after. It does no `takeown` and changes no ACLs: there is nothing to undo.

## Control

```
rxapo-ctl status [--json] [--watch]
rxapo-ctl enable | disable
rxapo-ctl set-preset leger|normal|fort
rxapo-ctl set ns_atten_lim_db=30 output_gain_db=-3
rxapo-ctl unset output_gain_db
rxapo-ctl reset
rxapo-ctl params
```

`status` exits with code 0 if the APO is processing a stream, 2 otherwise. `disable` goes through rxvoice's bypass: crossfade, unchanged latency.

Settings are applied live through shared memory. They are also stored in `%ProgramData%\rxvoice-apo\settings.txt` and reloaded when `audiodg` starts.

## Shared memory

- Name: `Global\rxvoice_apo_v1`, created by the APO (LOCAL SERVICE, session 0). Controllers only open it.
- Fallback: mapping of the file `%ProgramData%\rxvoice-apo\shm_v1.bin`.
- SDDL: `D:P(A;;GA;;;SY)(A;;GA;;;LS)(A;;GA;;;BA)(A;;GRGW;;;AU)S:(ML;;NW;;;LW)`
  - SYSTEM, LOCAL SERVICE and Administrators: full access.
  - Authenticated Users: read and write, without delete or WRITE_DAC.
  - Low integrity label with No-Write-Up: a medium- or low-integrity controller can write.
- Layout (`RxApoShared`, version 1): `magic`, `version` and `size`, then:
  - settings seqlock: enabled, preset, 64 id/value overrides;
  - status seqlock: state, format, latency, CPU, errors, `RxvMeters`;
  - heartbeat (`GetTickCount64` of the last `APOProcess`) and instance counters.
- The real-time thread makes **one** read or write attempt per 10 ms call. It never loops and never waits.

## Real-time notes

`APOProcess` takes no lock, makes no allocation and never waits, in the APO code as well as in rxvoice setters (atomics).

Only exception: the tract backend of DeepFilterNet makes about 2400 small allocations per 10 ms frame. mimalloc serves them from its thread-local lists, inside rxvoice.

On rxvoice error, the dry signal is returned. After 50 consecutive errors, the APO switches to passthrough until the next `LockForProcess`.
