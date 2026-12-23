# Decisions

## ADR-1: Headless daemon + CLI first; WPF editor is a keep unit

The value hot path is detection → action (HDR switch). The editor is a large
WPF surface with no effect on switch latency. Port the daemon/CLI, keep the
editor until wave 3. Config format is preserved so an existing install's
`UserSettings.json` works as-is.

## ADR-2: Direct DisplayConfig FFI, no `HDRController.dll`, no .NET runtime

The DLL's only imports are 4 USER32 DisplayConfig functions. Reimplementing
them in Rust removes the .NET P/Invoke hop and the DLL. Get uses
`DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO` (type 0x0f),
`advancedColorEnabled == 2`, exactly as the DLL does — type 0x10 get fails
with error 87 on this machine.

## ADR-3: Remove the 100 ms `Thread.Sleep` after display sections

`DisplayAction.RunAction` slept 100 ms after HDR, resolution, refresh, and
color depth sections — a 100 ms floor on every HDR-only action. Rust sets
HDR then polls read-back (10 ms) until the state lands. Resolution and
refresh are merged into one `ChangeDisplaySettingsEx` per display.

## ADR-4: Poll parity (500 ms), configurable

Original polls `Process.GetProcesses()` every `Globals.GlobalRefreshInterval`
= 500 ms. Rust keeps 500 ms default (`--interval` to change) so behavior
matches; event-to-action latency is dominated by poll cadence, not by the
HDR call itself. Faster intervals are a later tuning knob.

## ADR-5: Tolerant config parsing

`UserSettings.json` uses Newtonsoft `TypeNameHandling.Objects` (`$type`
polymorphism). Parsing is `serde_json::Value`-based: unknown action types
and unknown fields are skipped, legacy field names (`SetHDR`,
`OutputDeviceID`, …) are accepted alongside current ones. Never fatal on
partial data.

## ADR-6: Behavior diffs accepted (documented, not hidden)

- Global HDR set only touches enumerated paths (DLL also set zeroed/id-0
  slots for missing paths).
- `ReferenceProfileAction` runs the referenced profile's Started actions.
- `CloseProgram` non-force (`CloseMainWindow`) is wave 2; force uses
  `TerminateProcess`.
- Color depth and audio device actions parse but do not execute yet.
- `RestartApplication`: actions run first, then kill + relaunch
  (`AutoActionsDaemon.cs:258` order).

## ADR-8: Auto HDR is per-display only
Status: accepted (2026-12-23)

A copied `UserSettings.json` profile used `DisplayUID: 4294967295` (the
`AllDisplays` sentinel), which enabled HDR on both displays. Auto actions
now use explicit per-display UIDs; one display is never touched by auto
actions. As defense in depth, `actions.rs` skips HDR when `DisplayUID` is the
AllDisplays sentinel instead of calling the global setter. Manual
`hdr set on|off` (no UID) still sets all displays — that is an explicit
operator command, not an auto action.

## ADR-9: Confirmation polls suppress one-poll helper blips

Status: accepted (2026-12-23)

User requirement: trigger on `game.exe` only, not `game-launcher.exe`.
`game.exe` is a transient helper the launcher spawns; with faithful
single-poll matching it fired `Started` then `Closed` within one poll
interval, toggling HDR on/off. Fix is in the daemon, not the ported
`tracker::evaluate` (kept verbatim): presence/absence must hold for
`--confirm-polls` consecutive polls (default 2, `1` = original behavior)
before `evaluate` sees the transition. Cost: up to one extra poll of
latency (~500 ms) on start/close. Matching predicate extracted to
`tracker::matches` so the gate and `evaluate` cannot drift.

## ADR-7: rust-anything CLI installed, C# bridge not used

`rust-anything` 6.3.0 installed. The C# bridge/record path needs a .NET SDK;
only runtimes are present. Port was done directly from source + REA
decompilation of the shipped HDR DLL, with unit tests for the pure logic
(tracker, config, HDR struct layout).

## ADR-10: egui UI edits the JSON directly; autostart is the HKCU Run key

`autoactions ui` (eframe/egui 0.33) edits `UserSettings.json` as a raw
`serde_json::Value`, preserving unknown fields and `$type` strings. The
daemon hot-reloads on mtime change, so saves take effect without restart;
the UI never embeds the daemon loop. Dark+purple theme. Run-on-boot writes
HKCU `Software\Microsoft\Windows\CurrentVersion\Run` value
`AutoActionsRust` → `"<exe>" daemon --config "<path>"` (no admin, no tray).
UI RAM ~165 MB vs headless daemon's few MB; GUI only, daemon stays lean.

## ADR-11: No-args opens GUI; close/minimize hides to native tray

Double-clicking the exe runs `ui` (default config next to exe). Close
(X) is CancelClose + Visible(false); minimize hides likewise. Tray is
native `Shell_NotifyIcon` on a message-only window thread (`tray.rs`,
no new dep): click/double-click restores, right-click menu Show/Quit.
Quit sends ViewportCommand::Close; `on_exit` removes the icon.

Fix (2026-12-23): tray actions only worked while the window was open —
the egui loop stops servicing input once hidden, and winit's cached
visibility desyncs after a foreign restore. The tray thread is now the
visibility authority: it restores/quits the GUI directly via a
registered HWND (`register_gui_window`/`hide_gui`), Quit removes the
icon and `ExitProcess`s. Icon is the original Logo.ico flattened to a
black background (`assets/app.ico`, embedded via winres `build.rs`),
loaded with `LoadImageW` resource id 1. Verified by simulated
WM_CLOSE / tray callback / WM_COMMAND cycle.

## ADR-12: Daemon owns the tray; GUI is an ephemeral editor process

ADR-11's GUI-in-tray burned ~6% CPU idle (unconditional 250 ms repaint +
process snapshot while hidden) and ~60–165 MB RAM. Restructured: the
daemon owns the `Shell_NotifyIcon` thread. Click/double-click spawns a
separate `autoactions ui --config <path>` process (AtomicBool duplicate
guard, cleared by a child-wait thread); closing the GUI exits only the
editor and the daemon hot-reloads the saved config. Right-click menu:
Open / Quit (`ExitProcess` after NIM_DELETE). No-args now runs the
daemon (tray), not the GUI. Measured idle: daemon private 2.75 MB,
~0.2 s CPU total; GUI only exists while editing. Verified by synthetic
CALLBACK_MSG / WM_COMMAND posts: click spawns GUI, GUI close keeps
daemon, Quit exits.

## ADR-13: Missing features wave 2 (audio, close, UWP); color depth + updater deferred

Baseline preserved at `baseline/autoactions-baseline.exe` (SHA-256
`2bc64639…df4ae`) before changing anything. Implemented:

- **AudioDeviceAction** (`src/audio.rs`): raw-COM `IMMDeviceEnumerator`
  + undocumented `IPolicyConfig::SetDefaultEndpoint` (vtable slot 13),
  Console + Multimedia only, matching the original. Config GUID is the
  first *valid* GUID in the MMDevice id — real ids are
  `{0.0.0.00000000}.{GUID}`, so the leading non-GUID token is skipped.
  Verified live: `audio list` enumerates real devices; an `#[ignore]`
  round-trip test flips the default playback device and restores it.
- **CloseProgram non-force**: EnumWindows by PID → WM_CLOSE, 3 s poll,
  `TerminateProcess` only when `Force`.
- **UWP launch/restart**: `explorer.exe shell:AppsFolder\{family}!{appid}`;
  restart kills by name, waits 1.5 s, then launches.

Deferred: **color depth** (only `DisplayManagerNvidia`/NvAPI implements
it in the original; the generic manager throws — needs NVIDIA FFI and
hardware verification) and the **GitHub updater** (network, out of
scope for the idle-optimised daemon). Idle after this wave, re-measured:
private 2.21 MB, 0.19 s CPU / 20 s — no regression vs baseline.

## ADR-14: No-args launch opens GUI with the daemon; `daemon` stays headless

Double-clicking the exe (no subcommand) starts the daemon and opens the
GUI editor together via `tray::launch_gui()` (same PID-tracked spawn as a
tray click, so tray → Quit closes both). The explicit `daemon` subcommand
used by autostart stays headless. First run with no `UserSettings.json`
creates an empty config (`config::ensure`) instead of exiting.
