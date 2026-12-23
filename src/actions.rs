//! Action execution. HDR-only path has NO sleep: the original slept 100 ms
//! after every display section (`DisplayAction.RunAction`); here HDR uses
//! read-back verification instead, and resolution/refresh go straight through.

use crate::audio;
use crate::config::{Action, DisplayAction, Profile, Settings};
use crate::hdr;
use crate::tracker::ApplicationChangedType;
use std::collections::HashMap;

pub struct Runner<'a> {
    settings: &'a Settings,
    depth_guard: u8,
}

impl<'a> Runner<'a> {
    pub fn new(settings: &'a Settings) -> Self {
        Runner {
            settings,
            depth_guard: 0,
        }
    }

    pub fn run_profile_event(
        &mut self,
        profile: &Profile,
        event: ApplicationChangedType,
    ) -> Vec<String> {
        let actions: &[Action] = match event {
            ApplicationChangedType::Started => &profile.started,
            ApplicationChangedType::Closed => &profile.closed,
            ApplicationChangedType::GotFocus => &profile.got_focus,
            ApplicationChangedType::LostFocus => &profile.lost_focus,
        };
        self.run_actions(actions)
    }

    fn run_actions(&mut self, actions: &[Action]) -> Vec<String> {
        let mut log = Vec::new();
        for action in actions {
            log.extend(self.run_action(action));
        }
        log
    }

    fn run_action(&mut self, action: &Action) -> Vec<String> {
        match action {
            Action::Display(d) => self.run_display(d),
            Action::RunProgram {
                file_path,
                arguments,
                wait_for_end,
            } => {
                let mut cmd = std::process::Command::new(file_path);
                if !arguments.is_empty() {
                    cmd.arg(arguments);
                }
                let result = if *wait_for_end {
                    cmd.status().map(|_| ())
                } else {
                    cmd.spawn().map(|_| ())
                };
                match result {
                    Ok(()) => vec![],
                    Err(e) => vec![format!("RunProgram {file_path}: {e}")],
                }
            }
            Action::CloseProgram {
                process_name,
                force,
            } => close_program(process_name, *force),
            Action::AudioDevice {
                playback_device_id,
                change_playback,
                record_device_id,
                change_record,
            } => {
                let mut log = Vec::new();
                if *change_playback {
                    match playback_device_id.as_deref() {
                        Some(g) => match audio::set_default_by_guid(g, audio::E_RENDER) {
                            Ok(_) => log.push(format!("playback device -> {g}")),
                            Err(e) => log.push(format!("playback device {g}: {e}")),
                        },
                        None => {
                            log.push("AudioDevice: change_playback but no PlaybackDeviceID".into())
                        }
                    }
                }
                if *change_record {
                    match record_device_id.as_deref() {
                        Some(g) => match audio::set_default_by_guid(g, audio::E_CAPTURE) {
                            Ok(_) => log.push(format!("record device -> {g}")),
                            Err(e) => log.push(format!("record device {g}: {e}")),
                        },
                        None => log.push("AudioDevice: change_record but no RecordDeviceID".into()),
                    }
                }
                if !*change_playback && !*change_record {
                    log.push("AudioDevice: neither playback nor record change requested".into());
                }
                log
            }
            Action::Reference { reference_guid } => {
                if self.depth_guard >= 8 {
                    return vec!["ReferenceProfileAction: depth limit (cycle?)".into()];
                }
                match self
                    .settings
                    .profiles
                    .iter()
                    .find(|p| &p.guid == reference_guid)
                {
                    Some(p) => {
                        self.depth_guard += 1;
                        // Original runs the referenced profile's Started actions
                        // for references? It runs all? Keep: Started only, matching
                        // common use; documented in DECISIONS.md.
                        let log = self.run_actions(&p.started);
                        self.depth_guard -= 1;
                        log
                    }
                    None => vec![format!(
                        "ReferenceProfileAction: profile {reference_guid} not found"
                    )],
                }
            }
            Action::Unknown { type_name } => {
                vec![format!("unknown action type {type_name} — skipped")]
            }
        }
    }

    fn run_display(&self, d: &DisplayAction) -> Vec<String> {
        let mut log = Vec::new();
        if d.change_hdr {
            // Per-display only (user requirement): the AllDisplays sentinel
            // (4294967295) would touch every display. Skip it in auto actions;
            // only an explicit UID flips HDR. Manual `hdr set on|off` is separate.
            if d.display_uid == hdr::ALL_DISPLAYS_UID {
                log.push("HDR skipped: DisplayUID is AllDisplays (4294967295); auto HDR is per-display only — set an explicit UID".into());
            } else {
                let r = hdr::set_hdr_verified(d.display_uid, d.enable_hdr, 1000);
                match r {
                    Ok(()) => log.push(format!(
                        "HDR {} for UID {}",
                        if d.enable_hdr { "on" } else { "off" },
                        d.display_uid
                    )),
                    Err(e) => log.push(format!("HDR UID {}: {e}", d.display_uid)),
                }
            }
        }
        // Resolution + refresh are independent in the original (separate
        // ChangeDisplaySetting calls, each after a 100 ms sleep). Merge into
        // one ChangeDisplaySettingsEx per display — strictly faster.
        if d.change_resolution || d.change_refresh_rate {
            let device = if d.display_uid == hdr::ALL_DISPLAYS_UID {
                None
            } else {
                match crate::display::device_name_for_uid(d.display_uid) {
                    Some(n) => Some(n),
                    None => {
                        log.push(format!("set_mode: no GDI device for UID {}", d.display_uid));
                        return log;
                    }
                }
            };
            let r = crate::display::set_mode(
                device.as_deref(),
                if d.change_resolution {
                    d.resolution.0
                } else {
                    0
                },
                if d.change_resolution {
                    d.resolution.1
                } else {
                    0
                },
                if d.change_refresh_rate {
                    d.refresh_rate
                } else {
                    0
                },
            );
            match r {
                Ok(()) => log.push(format!(
                    "mode {}x{} @{}Hz",
                    d.resolution.0, d.resolution.1, d.refresh_rate
                )),
                Err(e) => log.push(format!("set_mode: {e}")),
            }
        }
        if d.change_color_depth {
            // Color depth is per-display and vendor-specific: NvAPI
            // for NVIDIA, ADLX for AMD. Try NVIDIA first, then AMD;
            // surface both errors if neither accepts the display.
            if d.display_uid == hdr::ALL_DISPLAYS_UID {
                log.push("ColorDepth: skipped (AllDisplays; color depth is per-display)".into());
            } else {
                match crate::nvapi::set_color_depth(d.display_uid, d.color_depth) {
                    Ok(msg) => log.push(msg),
                    Err(nv_err) => match crate::adlx::set_color_depth(d.display_uid, d.color_depth)
                    {
                        Ok(msg) => log.push(msg),
                        Err(amd_err) => log.push(format!(
                            "ColorDepth {} for UID {}: NVIDIA: {nv_err}; AMD: {amd_err}",
                            d.color_depth, d.display_uid
                        )),
                    },
                }
            }
        }
        log
    }
}

pub fn close_program(name: &str, force: bool) -> Vec<String> {
    // Original semantics: strip ".exe", for each matching process
    // CloseMainWindow() (WM_CLOSE to top-level windows), wait up to 3 s
    // (poll 100 ms), then Kill() only if Force.
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
    };
    let search = name
        .strip_suffix(".exe")
        .filter(|_| name.ends_with(".exe"))
        .unwrap_or(name);
    let mut found = false;
    let mut survived = 0usize;
    for p in crate::watcher::list_processes() {
        if !p.name.eq_ignore_ascii_case(search) {
            continue;
        }
        found = true;
        // Post WM_CLOSE to every top-level window owned by this PID.
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> i32 {
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == lparam as u32 {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            1
        }
        unsafe {
            EnumWindows(Some(cb), p.id as LPARAM);
        }
        // Wait up to 3 s for exit (poll via OpenProcess; no handle held).
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(3000);
        let mut exited = false;
        while std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if !crate::watcher::list_processes()
                .iter()
                .any(|q| q.id == p.id)
            {
                exited = true;
                break;
            }
        }
        if exited {
            continue;
        }
        if force {
            unsafe {
                let h = OpenProcess(PROCESS_TERMINATE, 0, p.id);
                if !h.is_null() {
                    if TerminateProcess(h, 1) == 0 {
                        survived += 1;
                    }
                    CloseHandle(h);
                } else {
                    survived += 1;
                }
            }
        } else {
            survived += 1;
        }
    }
    if !found {
        return vec![format!("CloseProgram {name}: process not found")];
    }
    if survived > 0 {
        vec![format!(
            "CloseProgram {name}: {survived} instance(s) did not close"
        )]
    } else {
        vec![]
    }
}

/// Launch an assignment's application: UWP via
/// `explorer.exe shell:AppsFolder\<family>!<app-id>` (original
/// `UWPAppsManager.StartUWPApp`), else the stored executable path.
/// Returns an error string on failure (callers log it).
pub fn launch_application(app: &crate::config::ApplicationItem) -> Result<(), String> {
    if app.is_uwp {
        match (&app.uwp_family_package_name, &app.uwp_application_id) {
            (Some(family), Some(app_id)) => {
                let arg = format!("shell:AppsFolder\\{family}!{app_id}");
                std::process::Command::new("explorer.exe")
                    .arg(&arg)
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| format!("launch UWP {family}!{app_id}: {e}"))
            }
            _ => Err(format!(
                "UWP launch missing UWPFamilyPackageName/UWPApplicationID for {}",
                app.application_name
            )),
        }
    } else {
        match &app.application_file_path {
            Some(path) => std::process::Command::new(path)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("launch {path}: {e}")),
            None => Err(format!(
                "launch missing ApplicationFilePath for {}",
                app.application_name
            )),
        }
    }
}

pub fn profile_map(settings: &Settings) -> HashMap<String, &Profile> {
    settings
        .profiles
        .iter()
        .map(|p| (p.guid.clone(), p))
        .collect()
}
