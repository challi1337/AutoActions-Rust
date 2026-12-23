# Glossary

- **Profile** — a named set of actions fired on Started / Closed / GotFocus /
  LostFocus of a matched application.
- **Assignment** — binds an application (by process name or UWP identity) to
  a profile.
- **UID** — AutoActions' display identifier: the `id` of the display's target
  `DISPLAYCONFIG_MODE_INFO` entry. `4294967295` (`u32::MAX`) = all displays.
- **HDR** — here, Windows advanced color (HDR) state per display, toggled via
  DisplayConfig device info.
- **QDC_ALL_PATHS (flags=2)** — `QueryDisplayConfig` flag enumerating all
  display paths, including inactive ones.
- **RestartApplication / compatibility mode** — on Started, run the profile's
  actions, then kill and relaunch the app so it picks up the new display state.
- **WWAHost** — the UWP host process (`WWAHost.exe`); UWP apps are matched by
  substring of `UWPIdentity` in the process name.
