# AutoActions-Rust

Rust port of [AutoActions](https://github.com/Squarelan/AutoActions) (C# / WPF).
Per-game display, HDR, resolution, refresh-rate, audio-device and program
actions, driven by a headless daemon with a tray icon.

This is a single Rust binary. The daemon polls running processes and applies
profile actions when a matched app starts, closes, gains or loses focus.
The GUI is a separate, short-lived editor process: closing it leaves only the
daemon running, so idle usage stays in the low megabytes.

## Why a Rust port?

The original is a C# / WPF application on the .NET runtime: a 209 MB,
513-file install, an always-on UI process, and HDR switches routed through a
helper DLL over P/Invoke. The port keeps the behavior and the
`UserSettings.json` format, but drops the runtime and the always-on UI:

- One self-contained native binary — no .NET runtime, no installer.
- A headless daemon owns the detection loop; the GUI is only launched when
  you click the tray icon.
- HDR goes straight through DisplayConfig FFI instead of the DLL hop, and
  the fixed 100 ms sleep after display actions is replaced by read-back
  polling until the state actually lands.

## Performance

Measured during the port on Windows 11 (original: AutoActions 1.11.2 x64,
left running; full details and reproduction in [BENCH.md](BENCH.md)):

| | Original | Rust port |
|---|---|---|
| Install | 209 MB, 513 files | 336 KB single exe |
| Idle working set | 255–260 MB | 6.8 MB |
| Idle private memory | 164–180 MB | 1.28 MB |

That's roughly 37× less working set and 128× less private memory. HDR reads
land in the same tens of microseconds as the original's DLL path; HDR flips
are dominated by the driver applying the change asynchronously either way,
but the port verifies the new state instead of sleeping a fixed 100 ms and
hoping. As of 0.3.1 the daemon idles at ~2.3 MB private memory and
~0.19 s of CPU per 15 s — the binary has grown with features, the footprint
has not.

## Features

- HDR on/off per display (direct DisplayConfig FFI, no DLL, no .NET runtime),
  read-back verified
- Resolution and refresh-rate changes
- Run / Close programs (graceful WM_CLOSE first, force kill on request)
- Default audio device switching (playback / recording)
- UWP app launch and restart
- Reference profiles
- GUI editors for all action types on all four events (start, close, focus,
  focus lost), with friendly audio-device names and detailed monitor info
- Drag `.exe` files into the GUI to add them to the Apps list
- Resolution, refresh-rate and color-depth dropdowns in display actions,
  populated from the selected monitor's supported modes
- Displays tab lists inactive and virtual displays by friendly name, with
  connected / not-connected status dots
- Hot-reload of `UserSettings.json` — GUI edits apply without restarting the daemon
- Configurable daemon reaction speed: global default in Settings, overridable
  per profile and per app (50–5000 ms, presets or custom value)
- Optional run-on-boot (per-user Run key, no admin)
- Reads the original `UserSettings.json` format unchanged

Color depth is handled per vendor: AMD via ADLX, NVIDIA via NvAPI.
Not ported: the GitHub updater.

## Personal philosophy

This project is built with heavy AI assistance, and proudly so. The code is
reviewed, tested and driven by a human, but the heavy lifting — research,
implementation, iteration — is done with AI. That is not a footnote; it is
how this project exists at all.

The rest of the philosophy is about restraint:

- **No telemetry. Ever.** Nothing is collected, nothing is phoned home,
  nothing is tracked. Your settings file stays on your machine.
- **Fully offline.** The app makes no network requests on its own. It does
  not check for updates in the background, does not fetch anything, does not
  reach out. The only network action possible is one you initiate yourself:
  the "Check for updates" button opens the releases page in your browser.
- **Highest performance, smallest footprint.** A single self-contained
  binary with no runtime dependencies and no installer. The daemon sits
  idle in the low megabytes of RAM and uses a negligible slice of CPU, so it
  can run all day, every day, and never be noticed — until it quietly does
  exactly what you asked, the moment you asked.

Software should be a tool you own outright: local, private, lean, and
boring in the best possible way.

## Build from source

Requirements: Windows 10/11, a Rust toolchain (stable, MSVC target).
Install Rust from <https://rustup.rs> if needed.

```powershell
cd rust
cargo build --release
```

The binary is `target/release/autoactions.exe`. Copy it anywhere; on first
run it creates an empty `UserSettings.json` next to the exe.

Checks:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Run

| Command | Behavior |
|---|---|
| `autoactions.exe` (no args) | Daemon with tray icon + GUI editor |
| `autoactions.exe daemon` | Headless daemon only (autostart uses this) |
| `autoactions.exe ui` | GUI editor only |
| `autoactions.exe autostart on\|off\|status` | Run-on-boot |
| `autoactions.exe hdr get [uid]` / `hdr set on\|off` / `hdr info` | HDR state |
| `autoactions.exe list-displays` | Enumerate displays |
| `autoactions.exe check-config <path>` | Validate a config file |
| `autoactions.exe audio list` | List audio devices |

Daemon options: `--config <path>`, `--interval <ms>` (default 500; overrides
the Settings value), `--confirm-polls <n>` (default 2).

## Releases

Prebuilt `autoactions.exe` binaries are attached to the GitHub Releases
page of this repository — download, run, done. No installer, no runtime
dependencies.

## Credits

Original application: [AutoActions by Squarelan](https://github.com/Squarelan/AutoActions).
This port reimplements its behavior in Rust; the config format is compatible
with the original.
