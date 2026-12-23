# AutoActions → Rust port map

Original: https://github.com/Squarelan/AutoActions (C# / WPF, .NET 10, 234 .cs files, 22,301 LOC).
This port: headless daemon + CLI, single Rust binary, reads the original
`UserSettings.json` unchanged. Wave 1 (done): HDR, resolution, refresh rate,
RunProgram, CloseProgram (force), profile matching, focus tracking.

## Unit map

| Original unit | Rust | Status |
|---|---|---|
| `AutoActions.Displays/HDRController.cs` (+ `HDRController.dll`) | `src/hdr.rs` — direct DisplayConfig FFI, no DLL | done, verified on hardware |
| `DisplayManagerBase` (resolution/refresh) | `src/display.rs` — `EnumDisplayDevices` + `ChangeDisplaySettingsEx` | done |
| `DisplayManagerBase` (color depth) | — | wave 2: opaque NVIDIA-specific bits in the DLL |
| `ApplicationStateTracker` | `src/tracker.rs` (pure `evaluate`, unit-tested) | done |
| `ProcessWatcher` / `AutoActionsDaemon` poll loop | `src/watcher.rs` + `main.rs` daemon loop (ToolHelp snapshot, 500 ms default) | done |
| `UserSettings` / `SettingsSerialization` | `src/config.rs` — tolerant `serde_json` parse, `$type` dispatch, legacy field names | done, validated against a sample config |
| `Profiles/Actions/DisplayAction` | `src/actions.rs` — HDR via read-back verify, **no 100 ms sleeps**, **per-display only** (ADR-8): AllDisplays sentinel skipped in auto actions | done, verified on hardware: one display flips, the other is untouched |
| `RunProgramAction` / `CloseProgramAction` | `src/actions.rs` | done (CloseProgram: force only) |
| `ReferenceProfileAction` | `src/actions.rs` (depth guard 8) | done (runs referenced profile's Started actions) |
| `AudioDeviceAction` | `src/audio.rs` — raw-COM `IMMDeviceEnumerator` + `IPolicyConfig::SetDefaultEndpoint` | done, verified live |
| WPF editor, tray, updater, NvAPI, UWP launch | `src/ui.rs` (egui editor), `src/tray.rs` (daemon-owned tray), UWP launch in `src/actions.rs` | editor + tray + UWP done; updater and NvAPI color depth deferred |

## CLI

```
autoactions daemon [--config PATH] [--interval MS]
autoactions hdr get | get <uid> | set on|off | set <uid> on|off
autoactions bench-hdr [--calls N] [--flip]
autoactions list-displays
autoactions check-config PATH
```

## HDR mechanism (from REA/Ghidra decompilation of shipped `HDRController.dll`)

All exports reduce to `GetDisplayConfigBufferSizes` + `QueryDisplayConfig`
(flags=2, `QDC_ALL_PATHS`) and `DisplayConfig{Get,Set}DeviceInfo`.
A display's UID is the `id` of its target `DISPLAYCONFIG_MODE_INFO`.

- **Set**: `DISPLAYCONFIG_DEVICE_INFO_HDR` (type 0x10, size 0x18),
  `setHdrState` at offset 20.
- **Get**: type 0x10 fails with `ERROR_INVALID_PARAMETER` (87) on this
  system. The DLL's `GetHDRState` uses `DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO`
  (type 0x0f, size 0x24) and returns `advancedColorEnabled == 2`.
  Rust replicates that exactly; verified by flip test both directions.
- windows-sys 0.59 binds `DisplayConfigGetDeviceInfo` with one packet
  argument; the documented request+response signature is declared directly
  in `src/hdr.rs`.
