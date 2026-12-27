//! Desktop UI (egui). Edits `UserSettings.json` as a raw `Value` so
//! unknown fields survive; the headless daemon hot-reloads on save.
//! Dark grey theme. The daemon itself is not embedded here.

use eframe::egui::{
    self, Color32, ComboBox, Context, DragValue, RichText, TextEdit, Ui, ViewportBuilder,
    ViewportCommand, Visuals, Widget,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{audio, autostart, config, display, hdr, watcher};

const ACCENT: Color32 = Color32::from_gray(230);
const ACCENT_DARK: Color32 = Color32::from_gray(88);
const BG: Color32 = Color32::from_gray(26);
const PANEL: Color32 = Color32::from_gray(36);
const PANEL2: Color32 = Color32::from_gray(46);
const ROW_EVEN: Color32 = Color32::from_gray(34);
const ROW_ODD: Color32 = Color32::from_gray(48);
const GREEN: Color32 = Color32::from_rgb(0x4c, 0xd6, 0x8a);
const RED: Color32 = Color32::from_rgb(0xe5, 0x55, 0x55);
const GREY: Color32 = Color32::from_gray(166);

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Apps,
    Profiles,
    Displays,
    Settings,
}

#[derive(Clone)]
struct DisplayRow {
    uid: u32,
    device_name: String, // \\.\DISPLAYn
    friendly_name: String,
    technology: String,
    edid: String, // e.g. "DEL-1234", empty when unknown
    width: u32,
    height: u32,
    refresh_rate: f64,
    hdr: Option<bool>,
    hdr_supported: Option<bool>,
    active: bool,
}

impl DisplayRow {
    /// Best human label: friendly name, falling back to the GDI device name.
    fn label(&self) -> String {
        if !self.friendly_name.is_empty() {
            self.friendly_name.clone()
        } else if !self.device_name.is_empty() {
            self.device_name.clone()
        } else {
            format!("UID {}", self.uid)
        }
    }

    /// One grey detail line distinguishing identical monitors.
    fn detail(&self) -> String {
        let mut parts = Vec::new();
        if !self.device_name.is_empty() {
            parts.push(self.device_name.clone());
        }
        parts.push(format!("UID {}", self.uid));
        if self.width > 0 && self.height > 0 {
            parts.push(format!(
                "{}×{} @ {:.0} Hz",
                self.width, self.height, self.refresh_rate
            ));
        }
        if !self.technology.is_empty() && self.technology != "Unknown" {
            parts.push(self.technology.clone());
        }
        if !self.edid.is_empty() {
            parts.push(format!("EDID {}", self.edid));
        }
        if !self.active {
            parts.push("not connected".into());
        }
        match self.hdr_supported {
            Some(true) => parts.push("HDR supported".into()),
            Some(false) => parts.push("no HDR".into()),
            None => {}
        }
        parts.join(" · ")
    }
}

struct App {
    config_path: PathBuf,
    root: Value,
    dirty: bool,
    status: String,
    tab: Tab,
    selected_profile: usize,
    running: Vec<String>,      // lowercased process stems, refreshed live
    last_running_refresh: f64, // ctx input time of the last process snapshot
    last_display_refresh: f64, // ctx input time of the last display enumeration
    displays: Vec<DisplayRow>,
    refresh_displays: bool,
    audio_playback: Vec<(String, String, String)>, // (guid, friendly name, device id)
    audio_record: Vec<(String, String, String)>,
    audio_loaded: bool,
    /// Reaction-speed dropdown selection per widget key ("global",
    /// "profile", "app:<row>"): (dropdown index, custom ms). Persists
    /// across frames so Custom stays visible until a preset is picked.
    /// Unsaved-changes confirmation dialog is open (close was cancelled).
    confirm_close: bool,
    interval_modes: std::collections::HashMap<String, (usize, u32)>,
}

static GUID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn new_guid() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let c = GUID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let x = nanos ^ c.wrapping_mul(0x9E3779B97F4A7C15);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (x >> 56) as u32,
        ((x >> 40) & 0xffff) as u16,
        ((x >> 24) & 0xffff) as u16,
        ((x >> 8) & 0xffff) as u16,
        x & 0xffffffffffff
    )
}

fn arr<'a>(v: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    if !v.get(key).map(|x| x.is_array()).unwrap_or(false) {
        v.as_object_mut()
            .map(|o| o.insert(key.to_string(), Value::Array(Vec::new())));
    }
    v.get_mut(key)
        .and_then(Value::as_array_mut)
        .expect("array just ensured")
}

fn get_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn set_str(v: &mut Value, key: &str, s: &str) {
    if let Some(o) = v.as_object_mut() {
        o.insert(key.to_string(), Value::String(s.to_string()));
    }
}

fn set_bool(v: &mut Value, key: &str, b: bool) {
    if let Some(o) = v.as_object_mut() {
        o.insert(key.to_string(), Value::Bool(b));
    }
}

fn set_u32(v: &mut Value, key: &str, n: u32) {
    if let Some(o) = v.as_object_mut() {
        o.insert(key.to_string(), Value::Number(n.into()));
    }
}

fn get_u32(v: &Value, key: &str) -> u32 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0) as u32
}

/// Display label for a stored ColorDepth: bits per channel for the
/// values the drivers take, bits per pixel for legacy values left
/// over from the old mode-derived dropdown.
fn color_depth_label(d: u32) -> String {
    match d {
        0 => "not set".into(),
        6 | 8 | 10 | 12 | 14 | 16 => format!("{d}-bit"),
        _ => format!("{d} bpp"),
    }
}

/// Reaction-speed (daemon poll interval) presets in ms, by dropdown index:
/// 0 Default, 1 Faster, 2 Slower. Index 3 is Custom.
const INTERVAL_PRESETS: [u32; 3] = [500, 250, 750];

fn interval_preset_index(v: u32) -> usize {
    match v {
        500 => 0,
        250 => 1,
        750 => 2,
        _ => 3,
    }
}

const INTERVAL_LABELS: [&str; 4] = [
    "Default (500 ms)",
    "Faster (250 ms)",
    "Slower (750 ms)",
    "Custom",
];

/// Reaction-speed dropdown. Returns the selected ms value and sets
/// `changed` when it differs from `current`. Disabled renders greyed out
/// and returns `current` unchanged. Picking Custom reveals a numeric
/// field (50–5000 ms); any non-preset stored value starts in Custom.
///
/// Selection state lives in `modes` (key → (dropdown index, custom ms)):
/// without it, Custom would snap back to a preset next frame because the
/// stored value alone can't tell "Default 500" from "Custom 500".
fn interval_selector(
    ui: &mut Ui,
    key: &str,
    modes: &mut std::collections::HashMap<String, (usize, u32)>,
    current: u32,
    enabled: bool,
    changed: &mut bool,
) -> u32 {
    let (mut idx, mut custom) = modes
        .get(key)
        .copied()
        .unwrap_or_else(|| (interval_preset_index(current), current));
    let mut result = current;
    ui.add_enabled_ui(enabled, |ui| {
        ComboBox::new(key, "reaction speed")
            .selected_text(if idx == 3 {
                format!("Custom ({custom} ms)")
            } else {
                INTERVAL_LABELS[idx].to_string()
            })
            .show_ui(ui, |ui| {
                for (i, label) in INTERVAL_LABELS.iter().enumerate() {
                    ui.selectable_value(&mut idx, i, *label);
                }
            });
        if idx != interval_preset_index(current) {
            result = if idx == 3 {
                custom
            } else {
                INTERVAL_PRESETS[idx]
            };
        }
        if idx == 3
            && ui
                .add(DragValue::new(&mut custom).range(50..=5000).suffix(" ms"))
                .changed()
        {
            result = custom;
        }
    });
    modes.insert(key.to_string(), (idx, custom));
    if result != current {
        *changed = true;
    }
    result
}

/// Resolution as (w, h) from "w, h" string or {Width, Height} object.
fn get_resolution(v: &Value) -> (u32, u32) {
    match v.get("Resolution") {
        Some(Value::String(s)) => {
            let mut it = s.split(',').filter_map(|p| p.trim().parse::<u32>().ok());
            (it.next().unwrap_or(0), it.next().unwrap_or(0))
        }
        Some(o) => (
            o.get("Width").and_then(Value::as_u64).unwrap_or(0) as u32,
            o.get("Height").and_then(Value::as_u64).unwrap_or(0) as u32,
        ),
        None => (0, 0),
    }
}

fn set_resolution(v: &mut Value, w: u32, h: u32) {
    set_str(v, "Resolution", &format!("{w}, {h}"));
}

fn short_type(v: &Value) -> String {
    get_str(v, "$type")
        .split(',')
        .next()
        .unwrap_or("")
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_string()
}

/// Single DisplayAction editor for one event (at most one per event in
/// practice; extras are left untouched). Returns true if removed.
fn display_editor(
    ui: &mut egui::Ui,
    actions: &mut Vec<Value>,
    event_key: &str,
    displays: &[DisplayRow],
    dirty: &mut bool,
) -> bool {
    let idx = actions
        .iter()
        .position(|a| short_type(a) == "DisplayAction");
    let Some(idx) = idx else {
        if ui
            .button("Add display action")
            .on_hover_text("HDR, resolution, refresh rate, color depth")
            .clicked()
        {
            actions.push(json!({
                "$type": "AutoActions.Profiles.Actions.DisplayAction, AutoActions",
                "DisplayUID": displays.first().map(|d| d.uid).unwrap_or(0),
                "ChangeHDR": true,
                "EnableHDR": event_key == "ApplicationStarted",
                "ChangeResolution": false,
                "Resolution": "1920, 1080",
                "ChangeRefreshRate": false,
                "RefreshRate": 60,
                "ChangeColorDepth": false,
                "ColorDepth": 0
            }));
            *dirty = true;
        }
        return false;
    };
    let action = &mut actions[idx];
    let mut removed = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Display action").color(ACCENT));
        let mut change_hdr = action
            .get("ChangeHDR")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if ui.checkbox(&mut change_hdr, "Change HDR").changed() {
            set_bool(action, "ChangeHDR", change_hdr);
            *dirty = true;
        }
        let mut enable = action
            .get("EnableHDR")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let enable_label = if enable { "HDR on" } else { "HDR off" };
        if ui.checkbox(&mut enable, enable_label).changed() {
            set_bool(action, "EnableHDR", enable);
            *dirty = true;
        }
        let uid = get_u32(action, "DisplayUID");
        let mut chosen = uid;
        let selected = displays
            .iter()
            .find(|d| d.uid == uid)
            .map(|d| d.label())
            .unwrap_or_else(|| format!("UID {uid}"));
        ComboBox::new(("display", event_key), "display")
            .selected_text(selected)
            .show_ui(ui, |ui| {
                for d in displays {
                    ui.selectable_value(
                        &mut chosen,
                        d.uid,
                        format!("{} — {}", d.label(), d.detail()),
                    );
                }
                ui.selectable_value(&mut chosen, hdr::ALL_DISPLAYS_UID, "All displays");
            });
        if chosen != uid {
            set_u32(action, "DisplayUID", chosen);
            *dirty = true;
        }
        if ui
            .button(RichText::new("×").color(RED))
            .on_hover_text("Remove display action")
            .clicked()
        {
            *dirty = true;
            removed = true;
        }
    });
    if removed {
        actions.remove(idx);
        return true;
    }
    // Modes for the display currently selected (after any change above).
    let modes: Vec<display::DisplayMode> = displays
        .iter()
        .find(|d| d.uid == get_u32(action, "DisplayUID") && !d.device_name.is_empty())
        .map(|d| display::enumerate_modes(&d.device_name))
        .unwrap_or_default();
    let has_modes = !modes.is_empty();
    ui.horizontal(|ui| {
        let mut change_res = action
            .get("ChangeResolution")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if ui.checkbox(&mut change_res, "Resolution").changed() {
            set_bool(action, "ChangeResolution", change_res);
            *dirty = true;
        }
        let (mut w, mut h) = get_resolution(action);
        let mut res_changed = false;
        ui.add_enabled_ui(change_res, |ui| {
            if has_modes {
                let mut resolutions: Vec<(u32, u32)> =
                    modes.iter().map(|m| (m.width, m.height)).collect();
                resolutions.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
                resolutions.dedup();
                if w > 0 && h > 0 && !resolutions.contains(&(w, h)) {
                    resolutions.insert(0, (w, h));
                }
                let mut chosen_res = (w, h);
                ComboBox::new(("resolution", event_key), "resolution")
                    .selected_text(format!("{w} × {h}"))
                    .show_ui(ui, |ui| {
                        for r in resolutions {
                            ui.selectable_value(&mut chosen_res, r, format!("{} × {}", r.0, r.1));
                        }
                    });
                if chosen_res != (w, h) {
                    set_resolution(action, chosen_res.0, chosen_res.1);
                    w = chosen_res.0;
                    h = chosen_res.1;
                    res_changed = true;
                }
            } else if ui.add(egui::DragValue::new(&mut w).suffix(" ×")).changed()
                || ui.add(egui::DragValue::new(&mut h)).changed()
            {
                set_resolution(action, w, h);
                res_changed = true;
            }
        });
        if res_changed {
            *dirty = true;
        }
        let mut change_rr = action
            .get("ChangeRefreshRate")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if ui.checkbox(&mut change_rr, "Refresh").changed() {
            set_bool(action, "ChangeRefreshRate", change_rr);
            *dirty = true;
        }
        let mut rr = get_u32(action, "RefreshRate");
        ui.add_enabled_ui(change_rr, |ui| {
            if has_modes {
                let mut rates: Vec<u32> = modes
                    .iter()
                    .filter(|m| m.width == w && m.height == h && m.refresh_rate > 0)
                    .map(|m| m.refresh_rate)
                    .collect();
                if rates.is_empty() {
                    rates = modes
                        .iter()
                        .filter(|m| m.refresh_rate > 0)
                        .map(|m| m.refresh_rate)
                        .collect();
                }
                rates.sort_unstable_by(|a, b| b.cmp(a));
                rates.dedup();
                if rr > 0 && !rates.contains(&rr) {
                    rates.insert(0, rr);
                }
                let mut chosen_rr = rr;
                ComboBox::new(("refresh", event_key), "refresh")
                    .selected_text(format!("{rr} Hz"))
                    .show_ui(ui, |ui| {
                        for r in rates {
                            ui.selectable_value(&mut chosen_rr, r, format!("{r} Hz"));
                        }
                    });
                if chosen_rr != rr {
                    set_u32(action, "RefreshRate", chosen_rr);
                    *dirty = true;
                }
            } else if ui
                .add(egui::DragValue::new(&mut rr).suffix(" Hz").range(0..=1000))
                .changed()
            {
                set_u32(action, "RefreshRate", rr);
                *dirty = true;
            }
        });
        let mut change_cd = action
            .get("ChangeColorDepth")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if ui.checkbox(&mut change_cd, "Color depth").changed() {
            set_bool(action, "ChangeColorDepth", change_cd);
            *dirty = true;
        }
        let cd = get_u32(action, "ColorDepth");
        ui.add_enabled_ui(change_cd, |ui| {
            // Fixed bits-per-channel list, independent of the
            // display's mode table: the drivers (ADLX / NvAPI)
            // take bpc, not bits per pixel. A stored legacy bpp
            // value (e.g. 32) stays selectable so an old profile
            // is not silently rewritten.
            const BPC_OPTIONS: [u32; 6] = [6, 8, 10, 12, 14, 16];
            let mut options: Vec<u32> = BPC_OPTIONS.to_vec();
            if cd > 0 && !options.contains(&cd) {
                options.insert(0, cd);
            }
            let mut chosen_cd = cd;
            ComboBox::new(("color_depth", event_key), "color depth")
                .selected_text(color_depth_label(cd))
                .show_ui(ui, |ui| {
                    for d in options {
                        ui.selectable_value(&mut chosen_cd, d, color_depth_label(d));
                    }
                });
            if chosen_cd != cd {
                set_u32(action, "ColorDepth", chosen_cd);
                *dirty = true;
            }
        });
    });
    false
}

/// Single AudioDeviceAction editor for one event. Returns true if removed.
fn audio_editor(
    ui: &mut egui::Ui,
    actions: &mut Vec<Value>,
    playback: &[(String, String, String)],
    record: &[(String, String, String)],
    dirty: &mut bool,
) -> bool {
    let idx = actions
        .iter()
        .position(|a| short_type(a) == "AudioDeviceAction");
    let Some(idx) = idx else {
        if ui.button("Add audio device action").clicked() {
            actions.push(json!({
                "$type": "AutoActions.Profiles.Actions.AudioDeviceAction, AutoActions",
                "PlaybackDeviceID": playback.first().map(|(g, _, _)| g.clone()).unwrap_or_default(),
                "ChangePlaybackDevice": true,
                "RecordDeviceID": record.first().map(|(g, _, _)| g.clone()).unwrap_or_default(),
                "ChangeRecordDevice": false
            }));
            *dirty = true;
        }
        return false;
    };
    let action = &mut actions[idx];
    let mut removed = false;
    ui.horizontal(|ui| {
        let mut change_pb = action
            .get("ChangePlaybackDevice")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if ui.checkbox(&mut change_pb, "Playback").changed() {
            set_bool(action, "ChangePlaybackDevice", change_pb);
            *dirty = true;
        }
        let cur = get_str(action, "PlaybackDeviceID").to_string();
        let mut chosen = cur.clone();
        let selected = playback
            .iter()
            .find(|(g, _, _)| *g == cur)
            .map(|(_, name, _)| {
                if name.is_empty() {
                    cur.clone()
                } else {
                    name.clone()
                }
            })
            .unwrap_or_else(|| {
                if cur.is_empty() {
                    "— none —".into()
                } else {
                    cur.clone()
                }
            });
        ComboBox::new(("audio_pb", idx), "playback device")
            .selected_text(selected)
            .show_ui(ui, |ui| {
                for (g, name, _) in playback {
                    ui.selectable_value(
                        &mut chosen,
                        g.clone(),
                        if name.is_empty() {
                            g.clone()
                        } else {
                            name.clone()
                        },
                    );
                }
            });
        if chosen != cur {
            set_str(action, "PlaybackDeviceID", &chosen);
            *dirty = true;
        }
    });
    ui.horizontal(|ui| {
        let mut change_rec = action
            .get("ChangeRecordDevice")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if ui.checkbox(&mut change_rec, "Record").changed() {
            set_bool(action, "ChangeRecordDevice", change_rec);
            *dirty = true;
        }
        let cur = get_str(action, "RecordDeviceID").to_string();
        let mut chosen = cur.clone();
        let selected = record
            .iter()
            .find(|(g, _, _)| *g == cur)
            .map(|(_, name, _)| {
                if name.is_empty() {
                    cur.clone()
                } else {
                    name.clone()
                }
            })
            .unwrap_or_else(|| {
                if cur.is_empty() {
                    "— none —".into()
                } else {
                    cur.clone()
                }
            });
        ComboBox::new(("audio_rec", idx), "record device")
            .selected_text(selected)
            .show_ui(ui, |ui| {
                for (g, name, _) in record {
                    ui.selectable_value(
                        &mut chosen,
                        g.clone(),
                        if name.is_empty() {
                            g.clone()
                        } else {
                            name.clone()
                        },
                    );
                }
            });
        if chosen != cur {
            set_str(action, "RecordDeviceID", &chosen);
            *dirty = true;
        }
        if ui
            .button(RichText::new("×").color(RED))
            .on_hover_text("Remove audio action")
            .clicked()
        {
            *dirty = true;
            removed = true;
        }
    });
    if removed {
        actions.remove(idx);
        return true;
    }
    false
}

/// RunProgram / CloseProgram / Reference editors for one event.
/// Returns the index to remove, if any.
fn other_actions_editor(
    ui: &mut egui::Ui,
    actions: &mut Vec<Value>,
    event_key: &str,
    profiles: &[(String, String)],
    dirty: &mut bool,
) -> Option<usize> {
    let mut remove: Option<usize> = None;
    // The first DisplayAction / AudioDeviceAction are edited by
    // display_editor / audio_editor above; only later ones are extras.
    let mut seen_display = false;
    let mut seen_audio = false;
    for (idx, action) in actions.iter_mut().enumerate() {
        let kind = short_type(action);
        match kind.as_str() {
            "DisplayAction" if !seen_display => {
                seen_display = true;
                continue;
            }
            "AudioDeviceAction" if !seen_audio => {
                seen_audio = true;
                continue;
            }
            "RunProgramAction" => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Run program").color(ACCENT));
                    let mut fp = get_str(action, "FilePath").to_string();
                    if TextEdit::singleline(&mut fp)
                        .hint_text("C:\\path\\app.exe")
                        .desired_width(240.0)
                        .ui(ui)
                        .changed()
                    {
                        set_str(action, "FilePath", &fp);
                        *dirty = true;
                    }
                    let mut args = get_str(action, "Arguments").to_string();
                    if TextEdit::singleline(&mut args)
                        .hint_text("arguments")
                        .desired_width(140.0)
                        .ui(ui)
                        .changed()
                    {
                        set_str(action, "Arguments", &args);
                        *dirty = true;
                    }
                    let mut wait = action
                        .get("WaitForEnd")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if ui.checkbox(&mut wait, "Wait").changed() {
                        set_bool(action, "WaitForEnd", wait);
                        *dirty = true;
                    }
                    if ui.button(RichText::new("×").color(RED)).clicked() {
                        remove = Some(idx);
                    }
                });
            }
            "CloseProgramAction" => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Close program").color(ACCENT));
                    let mut name = get_str(action, "ProcessName").to_string();
                    if TextEdit::singleline(&mut name)
                        .hint_text("process name")
                        .desired_width(140.0)
                        .ui(ui)
                        .changed()
                    {
                        set_str(action, "ProcessName", &name);
                        *dirty = true;
                    }
                    let mut force = action
                        .get("Force")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if ui.checkbox(&mut force, "Force").changed() {
                        set_bool(action, "Force", force);
                        *dirty = true;
                    }
                    if ui.button(RichText::new("×").color(RED)).clicked() {
                        remove = Some(idx);
                    }
                });
            }
            "ReferenceProfileAction" => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Reference profile").color(ACCENT));
                    let cur = get_str(action, "ReferenceGuid").to_string();
                    let mut chosen = cur.clone();
                    let selected = profiles
                        .iter()
                        .find(|(g, _)| *g == cur)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| "— none —".into());
                    ComboBox::new(("reference", event_key, idx), "reference")
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            for (g, n) in profiles {
                                ui.selectable_value(&mut chosen, g.clone(), n);
                            }
                        });
                    if chosen != cur {
                        set_str(action, "ReferenceGuid", &chosen);
                        *dirty = true;
                    }
                    if ui.button(RichText::new("×").color(RED)).clicked() {
                        remove = Some(idx);
                    }
                });
            }
            // Extras beyond the first DisplayAction / AudioDeviceAction
            // (handled by the guards above). They run normally when the
            // profile fires; shown read-only here.
            "DisplayAction" | "AudioDeviceAction" => {
                let label = if kind == "DisplayAction" {
                    "Extra display action"
                } else {
                    "Extra audio device action"
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(label).color(ACCENT));
                    if ui.button(RichText::new("×").color(RED)).clicked() {
                        remove = Some(idx);
                    }
                });
            }
            _ => {
                // Action type this build does not know (e.g. from a newer
                // or older version). Kept byte-for-byte in the config on
                // save; only removable here, not editable.
                ui.horizontal(|ui| {
                    ui.label(format!("{kind} (unknown action — kept as-is)"));
                    if ui.button(RichText::new("×").color(RED)).clicked() {
                        remove = Some(idx);
                    }
                });
            }
        }
    }
    ui.horizontal(|ui| {
        if ui.button("+ Run program").clicked() {
            actions.push(json!({
                "$type": "AutoActions.Profiles.Actions.RunProgramAction, AutoActions",
                "FilePath": "",
                "Arguments": "",
                "WaitForEnd": false
            }));
            *dirty = true;
        }
        if ui.button("+ Close program").clicked() {
            actions.push(json!({
                "$type": "AutoActions.Profiles.Actions.CloseProgramAction, AutoActions",
                "ProcessName": "",
                "Force": false
            }));
            *dirty = true;
        }
        if ui.button("+ Reference profile").clicked() {
            actions.push(json!({
                "$type": "AutoActions.Profiles.Actions.ReferenceProfileAction, AutoActions",
                "ReferenceGuid": profiles.first().map(|(g, _)| g.clone()).unwrap_or_default()
            }));
            *dirty = true;
        }
    });
    remove
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, config_path: PathBuf) -> Self {
        let mut visuals = Visuals::dark();
        visuals.window_fill = PANEL;
        visuals.panel_fill = PANEL;
        visuals.extreme_bg_color = BG;
        visuals.override_text_color = Some(Color32::from_gray(242));
        visuals.selection.bg_fill = ACCENT_DARK;
        visuals.hyperlink_color = ACCENT;
        visuals.weak_text_color = Some(GREY);
        visuals.widgets.inactive.bg_fill = PANEL2;
        visuals.widgets.hovered.bg_fill = Color32::from_gray(61);
        visuals.widgets.active.bg_fill = ACCENT_DARK;
        visuals.widgets.open.bg_fill = ACCENT_DARK;
        cc.egui_ctx.set_visuals(visuals);
        cc.egui_ctx
            .style_mut(|s| s.spacing.item_spacing = egui::vec2(8.0, 6.0));

        let root = config::load_raw_or_create(&config_path).unwrap_or_else(|e| {
            eprintln!("ui: {e}");
            json!({"ApplicationProfiles": [], "ApplicationProfileAssignments": []})
        });
        let mut app = App {
            config_path,
            root,
            dirty: false,
            status: String::new(),
            tab: Tab::Apps,
            selected_profile: 0,
            running: Vec::new(),
            last_running_refresh: f64::NEG_INFINITY,
            last_display_refresh: f64::NEG_INFINITY,
            displays: Vec::new(),
            refresh_displays: true,
            audio_playback: Vec::new(),
            audio_record: Vec::new(),
            audio_loaded: false,
            confirm_close: false,
            interval_modes: std::collections::HashMap::new(),
        };
        app.refresh_running();
        app.refresh_displays();
        app
    }

    fn refresh_running(&mut self) {
        self.running = watcher::list_processes()
            .iter()
            .map(|p| p.name.to_ascii_lowercase())
            .collect();
    }

    fn refresh_displays(&mut self) {
        self.displays = hdr::enumerate_paths()
            .map(|paths| {
                paths
                    .into_iter()
                    .map(|p| {
                        let device_name =
                            display::device_name_for_uid(p.target_id).unwrap_or_default();
                        let (hdr, hdr_supported) = hdr::get_hdr_info(p.target_id)
                            .map_or((None, None), |(s, e)| (Some(e), Some(s)));
                        let edid = hdr::pnp_code_from_path(&p.monitor_device_path)
                            .map(|(code, product)| format!("{code}-{product}"))
                            .unwrap_or_default();
                        DisplayRow {
                            uid: p.target_id,
                            device_name,
                            friendly_name: p.friendly_name,
                            technology: hdr::output_technology_name(p.output_technology).into(),
                            edid,
                            width: p.width,
                            height: p.height,
                            refresh_rate: p.refresh_rate,
                            hdr,
                            hdr_supported,
                            active: p.active,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.refresh_displays = false;
    }

    fn save(&mut self) {
        match config::save_raw(&self.config_path, &self.root) {
            Ok(()) => {
                self.dirty = false;
                self.status = "Saved — daemon reloads automatically.".to_string();
            }
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    fn profiles(&self) -> Vec<(String, String)> {
        // (guid, name)
        self.root
            .get("ApplicationProfiles")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|p| {
                        (
                            get_str(p, "GUID").to_string(),
                            get_str(p, "Name").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Add dropped `.exe` files as app assignments; name defaults to the
    /// file stem, duplicates by path are skipped.
    fn add_dropped_files(&mut self, files: &[PathBuf]) {
        let mut added = 0usize;
        for path in files {
            if !path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            {
                continue;
            }
            let Some(name) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let path_str = path.to_string_lossy().into_owned();
            let exists = self
                .root
                .get("ApplicationProfileAssignments")
                .and_then(Value::as_array)
                .is_some_and(|apps| {
                    apps.iter().any(|a| {
                        a.get("Application")
                            .and_then(|x| x.get("ApplicationFilePath"))
                            .and_then(Value::as_str)
                            .is_some_and(|p| p.eq_ignore_ascii_case(&path_str))
                    })
                });
            if exists {
                continue;
            }
            let guid = self
                .profiles()
                .first()
                .map(|(g, _)| g.clone())
                .unwrap_or_default();
            arr(&mut self.root, "ApplicationProfileAssignments").push(json!({
                "$type": "AutoActions.ApplicationProfileAssignment, AutoActions",
                "Application": {
                    "$type": "AutoActions.ApplicationItem, AutoActions",
                    "DisplayName": name,
                    "ApplicationName": name,
                    "IsUWP": false,
                    "ApplicationFilePath": path_str,
                    "UWPIdentity": "",
                    "UWPFullPackageName": "",
                    "UWPApplicationID": ""
                },
                "ProfileGUID": guid,
            }));
            added += 1;
        }
        if added > 0 {
            self.dirty = true;
            self.tab = Tab::Apps;
            self.status = format!("Added {added} app(s) — Save to apply.");
        }
    }

    fn ui_apps(&mut self, ui: &mut egui::Ui) {
        if ui.button(RichText::new("+ Add app").color(GREEN)).clicked() {
            let guid = self
                .profiles()
                .first()
                .map(|(g, _)| g.clone())
                .unwrap_or_default();
            arr(&mut self.root, "ApplicationProfileAssignments").push(json!({
                "$type": "AutoActions.ApplicationProfileAssignment, AutoActions",
                "Application": {
                    "$type": "AutoActions.ApplicationItem, AutoActions",
                    "DisplayName": "New App",
                    "ApplicationName": "",
                    "IsUWP": false,
                    "ApplicationFilePath": "",
                    "UWPIdentity": "",
                    "UWPFullPackageName": "",
                    "UWPApplicationID": ""
                },
                "ProfileGUID": guid,
            }));
            self.dirty = true;
        }
        ui.label(RichText::new("Tip: drag .exe files into this window to add them.").color(GREY));
        ui.separator();
        let profiles = self.profiles();
        let mut remove: Option<usize> = None;
        let len = self
            .root
            .get("ApplicationProfileAssignments")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        for i in 0..len {
            let a = &mut arr(&mut self.root, "ApplicationProfileAssignments")[i];
            let mut changed = false;
            let mut is_uwp = false;
            egui::Frame::new()
                .fill(if i % 2 == 0 { ROW_EVEN } else { ROW_ODD })
                .inner_margin(egui::Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let name = a
                            .get("Application")
                            .and_then(|x| x.get("ApplicationName"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let running = !name.is_empty()
                            && self.running.iter().any(|r| r == &name.to_ascii_lowercase());
                        ui.label(
                            RichText::new(if running { "●" } else { "○" }).color(if running {
                                GREEN
                            } else {
                                GREY
                            }),
                        );
                        is_uwp = a
                            .get("Application")
                            .and_then(|x| x.get("IsUWP"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if let Some(o) = a.get_mut("Application").and_then(Value::as_object_mut) {
                            let mut uwp = o.get("IsUWP").and_then(Value::as_bool).unwrap_or(false);
                            if ui.checkbox(&mut uwp, "UWP").changed() {
                                o.insert("IsUWP".into(), Value::Bool(uwp));
                                is_uwp = uwp;
                                changed = true;
                            }
                            let mut s = o
                                .get("ApplicationName")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let s_changed = TextEdit::singleline(&mut s)
                                .hint_text("process name")
                                .desired_width(130.0)
                                .ui(ui)
                                .changed();
                            if s_changed {
                                o.insert("ApplicationName".into(), Value::String(s));
                                changed = true;
                            }
                            if !uwp {
                                let mut p = o
                                    .get("ApplicationFilePath")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let p_changed = TextEdit::singleline(&mut p)
                                    .hint_text("F:\\path\\app.exe")
                                    .desired_width(260.0)
                                    .ui(ui)
                                    .changed();
                                if p_changed {
                                    o.insert("ApplicationFilePath".into(), Value::String(p));
                                    changed = true;
                                }
                            }
                        }
                        let cur_guid = get_str(a, "ProfileGUID").to_string();
                        let mut sel = cur_guid.clone();
                        // Unique id salt per row: ComboBox::from_label("profile") gives
                        // every row the same egui id, so the popup state is shared and
                        // only the last row responds.
                        ComboBox::new(("profile", i), "profile")
                            .selected_text(
                                profiles
                                    .iter()
                                    .find(|(g, _)| *g == cur_guid)
                                    .map(|(_, n)| n.clone())
                                    .unwrap_or_else(|| "— none —".into()),
                            )
                            .show_ui(ui, |ui| {
                                for (g, n) in &profiles {
                                    ui.selectable_value(&mut sel, g.clone(), n);
                                }
                            });
                        if sel != cur_guid {
                            set_str(a, "ProfileGUID", &sel);
                            changed = true;
                        }
                        if ui
                            .button(RichText::new("×").color(RED))
                            .on_hover_text("Remove")
                            .clicked()
                        {
                            remove = Some(i);
                        }
                    });
                    // Per-app reaction speed. Tick box = override; unticked
                    // removes the key and the app inherits profile, then Settings.
                    let mut app_override = a.get("PollIntervalMs").is_some();
                    let mode_key = format!("app:{i}");
                    let modes = &mut self.interval_modes;
                    ui.horizontal(|ui| {
                        ui.add_space(24.0);
                        if ui
                            .checkbox(&mut app_override, "Custom reaction speed")
                            .changed()
                        {
                            modes.remove(&mode_key);
                            if app_override {
                                set_u32(a, "PollIntervalMs", 500);
                            } else if let Some(o) = a.as_object_mut() {
                                o.remove("PollIntervalMs");
                            }
                            changed = true;
                        }
                        let mut interval_changed = false;
                        let current = get_u32(a, "PollIntervalMs");
                        let current = if current == 0 { 500 } else { current };
                        let v = interval_selector(
                            ui,
                            &mode_key,
                            modes,
                            current,
                            app_override,
                            &mut interval_changed,
                        );
                        if interval_changed {
                            set_u32(a, "PollIntervalMs", v);
                            changed = true;
                        }
                    });
                    if is_uwp {
                        ui.horizontal(|ui| {
                            ui.add_space(24.0);
                            if let Some(o) = a.get_mut("Application").and_then(Value::as_object_mut)
                            {
                                for (key, hint, w) in [
                                    ("UWPIdentity", "UWPIdentity", 200.0),
                                    ("UWPFamilyPackageName", "UWPFamilyPackageName", 280.0),
                                    ("UWPApplicationID", "UWPApplicationID", 140.0),
                                ] {
                                    let mut s = o
                                        .get(key)
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string();
                                    if TextEdit::singleline(&mut s)
                                        .hint_text(hint)
                                        .desired_width(w)
                                        .ui(ui)
                                        .changed()
                                    {
                                        o.insert(key.into(), Value::String(s));
                                        changed = true;
                                    }
                                }
                            }
                        });
                    }
                });
            if changed {
                self.dirty = true;
            }
        }
        if let Some(i) = remove {
            arr(&mut self.root, "ApplicationProfileAssignments").remove(i);
            self.dirty = true;
        }
    }

    fn event_editor(&mut self, ui: &mut egui::Ui, event_key: &str, label: &str) {
        if !self.audio_loaded {
            self.audio_loaded = true;
            self.audio_playback = audio::list_guids(audio::E_RENDER).unwrap_or_default();
            self.audio_record = audio::list_guids(audio::E_CAPTURE).unwrap_or_default();
        }
        let displays = self.displays.clone();
        let audio_pb = self.audio_playback.clone();
        let audio_rec = self.audio_record.clone();
        let profiles = self.profiles();
        let actions = arr(&mut self.root, "ApplicationProfiles")
            .get_mut(self.selected_profile)
            .and_then(|p| p.get_mut(event_key))
            .and_then(Value::as_array_mut);
        let Some(actions) = actions else {
            return;
        };
        egui::CollapsingHeader::new(RichText::new(label).color(ACCENT).strong())
            .default_open(event_key == "ApplicationStarted")
            .show(ui, |ui| {
                display_editor(ui, actions, event_key, &displays, &mut self.dirty);
                audio_editor(ui, actions, &audio_pb, &audio_rec, &mut self.dirty);
                if let Some(remove) =
                    other_actions_editor(ui, actions, event_key, &profiles, &mut self.dirty)
                {
                    actions.remove(remove);
                    self.dirty = true;
                }
            });
    }

    fn ui_profiles(&mut self, ui: &mut egui::Ui) {
        let names: Vec<String> = self.profiles().into_iter().map(|(_, n)| n).collect();
        if names.is_empty() {
            ui.label("No profiles yet.");
        } else {
            self.selected_profile = self.selected_profile.min(names.len() - 1);
            ComboBox::from_label("profile")
                .selected_text(names[self.selected_profile].clone())
                .show_ui(ui, |ui| {
                    for (i, n) in names.iter().enumerate() {
                        ui.selectable_value(&mut self.selected_profile, i, n);
                    }
                });
        }
        ui.horizontal(|ui| {
            if ui
                .button(RichText::new("+ Add profile").color(GREEN))
                .clicked()
            {
                arr(&mut self.root, "ApplicationProfiles").push(json!({
                    "$type": "AutoActions.Profiles.Profile, AutoActions",
                    "GUID": new_guid(),
                    "Name": "New Profile",
                    "ApplicationStarted": [],
                    "ApplicationClosed": [],
                    "ApplicationGotFocus": [],
                    "ApplicationLostFocus": [],
                    "RestartApplication": false
                }));
                self.dirty = true;
            }
            if !names.is_empty() && ui.button("× Delete profile").clicked() {
                let profiles = arr(&mut self.root, "ApplicationProfiles");
                profiles.remove(self.selected_profile);
                // Keep selected_profile in range for the rest of this frame;
                // the editor below indexes with it.
                self.selected_profile = self.selected_profile.min(profiles.len().saturating_sub(1));
                self.dirty = true;
            }
        });
        {
            // Guarded: deleting the last profile leaves nothing to edit.
            let Some(p) = arr(&mut self.root, "ApplicationProfiles").get_mut(self.selected_profile)
            else {
                return;
            };
            let mut name = get_str(p, "Name").to_string();
            if TextEdit::singleline(&mut name)
                .hint_text("profile name")
                .ui(ui)
                .changed()
            {
                set_str(p, "Name", &name);
                self.dirty = true;
            }
            let mut restart = p
                .get("RestartApplication")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if ui
                .checkbox(&mut restart, "Restart application on start")
                .changed()
            {
                set_bool(p, "RestartApplication", restart);
                self.dirty = true;
            }
            // Per-profile reaction speed. Tick box = override; unticked
            // removes the key and the profile inherits Settings.
            let mut override_on = p.get("PollIntervalMs").is_some();
            let modes = &mut self.interval_modes;
            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut override_on, "Custom reaction speed")
                    .changed()
                {
                    modes.remove("profile");
                    if override_on {
                        set_u32(p, "PollIntervalMs", 500);
                    } else if let Some(o) = p.as_object_mut() {
                        o.remove("PollIntervalMs");
                    }
                    self.dirty = true;
                }
                let mut changed = false;
                let current = get_u32(p, "PollIntervalMs");
                let current = if current == 0 { 500 } else { current };
                let v = interval_selector(ui, "profile", modes, current, override_on, &mut changed);
                if changed {
                    set_u32(p, "PollIntervalMs", v);
                    self.dirty = true;
                }
            });
        }
        ui.separator();
        self.event_editor(ui, "ApplicationStarted", "On start");
        self.event_editor(ui, "ApplicationClosed", "On close");
        self.event_editor(ui, "ApplicationGotFocus", "On focus");
        self.event_editor(ui, "ApplicationLostFocus", "On focus lost");
    }

    fn ui_displays(&mut self, ui: &mut egui::Ui) {
        if ui.button("↻ Refresh").clicked() {
            self.refresh_displays = true;
        }
        ui.separator();
        for d in &mut self.displays {
            ui.horizontal(|ui| {
                let (_, rect) = ui.allocate_space(egui::vec2(10.0, 10.0));
                ui.painter()
                    .circle_filled(rect.center(), 4.0, if d.active { GREEN } else { RED });
                ui.vertical(|ui| {
                    ui.label(RichText::new(d.label()).strong());
                    ui.label(RichText::new(d.detail()).color(GREY).small());
                });
                if d.active && d.hdr_supported == Some(false) {
                    ui.label(RichText::new("HDR not available").color(GREY));
                } else if d.active {
                    match d.hdr {
                        Some(true) => {
                            ui.label(RichText::new("HDR on").color(ACCENT));
                        }
                        Some(false) => {
                            ui.label(RichText::new("HDR off").color(GREY));
                        }
                        None => {
                            ui.label(RichText::new("HDR ?").color(GREY));
                        }
                    }
                }
                let target = d.hdr != Some(true);
                // No toggle for monitors that cannot do HDR at all.
                if d.active
                    && d.hdr_supported != Some(false)
                    && ui
                        .button(if target { "Turn on" } else { "Turn off" })
                        .clicked()
                    && hdr::set_hdr_verified(d.uid, target, 1000).is_ok()
                {
                    d.hdr = Some(target);
                }
            });
            ui.separator();
        }
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        let mut on = autostart::is_enabled(&self.config_path);
        if ui
            .checkbox(&mut on, "Start on boot (headless daemon)")
            .changed()
        {
            if let Err(e) = autostart::set_enabled(&self.config_path, on) {
                self.status = format!("Autostart failed: {e}");
            } else {
                self.status = format!("Autostart {}.", if on { "enabled" } else { "disabled" });
            }
        }
        ui.label(format!("Config: {}", self.config_path.display()));
        if ui.button("Reload config from disk").clicked() {
            match config::load_raw(&self.config_path) {
                Ok(v) => {
                    self.root = v;
                    self.dirty = false;
                    self.status = "Reloaded.".into();
                }
                Err(e) => self.status = format!("Reload failed: {e}"),
            }
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Reaction speed");
            let mut changed = false;
            let current = get_u32(&self.root, "DaemonPollIntervalMs");
            // 0/absent means "not set" → Default (500 ms) shows selected.
            let current = if current == 0 { 500 } else { current };
            let v = interval_selector(
                ui,
                "global",
                &mut self.interval_modes,
                current,
                true,
                &mut changed,
            );
            if changed {
                set_u32(&mut self.root, "DaemonPollIntervalMs", v);
                self.dirty = true;
            }
        });
        ui.label("How fast the daemon reacts to an app starting. Profile and app overrides win over this.");
        ui.label("Confirm-polls are still set on the `daemon` command line (default 2).");
        ui.label("HDR actions apply per display UID; the All-displays sentinel is skipped by auto actions.");
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        // Closing with unsaved changes asks first instead of discarding.
        if !self.dirty {
            self.confirm_close = false;
        } else if ctx.input(|i| i.viewport().close_requested()) && !self.confirm_close {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.confirm_close = true;
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            self.add_dropped_files(&dropped);
        }
        let now = ctx.input(|i| i.time);
        if now > 0.0 {
            // Repaint ~2 Hz for live running indicators. The process snapshot
            // is the expensive part, so gate it to the same cadence instead of
            // running it on every frame (dragging forces continuous frames).
            ctx.request_repaint_after(Duration::from_millis(500));
            if now - self.last_running_refresh >= 0.5 {
                self.last_running_refresh = now;
                self.refresh_running();
            }
            if now - self.last_display_refresh >= 10.0 {
                self.last_display_refresh = now;
                self.refresh_displays();
            }
        }
        if self.refresh_displays {
            self.refresh_displays();
        }
        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading(RichText::new("AutoActions").color(ACCENT).strong());
                ui.label("Rust port");
                ui.label(format!("v{}", env!("CARGO_PKG_VERSION")));
                if ui.button("Check for updates").clicked() {
                    // Browser link only: no pings, no version checks.
                    let _ = std::process::Command::new("explorer.exe")
                        .arg("https://github.com/challi1337/AutoActions-Rust/releases")
                        .spawn();
                }
            });
            ui.horizontal(|ui| {
                for (tab, label) in [
                    (Tab::Apps, "Apps"),
                    (Tab::Profiles, "Profiles"),
                    (Tab::Displays, "Displays"),
                    (Tab::Settings, "Settings"),
                ] {
                    if ui.selectable_label(self.tab == tab, label).clicked() {
                        self.tab = tab;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.dirty {
                        ui.label(RichText::new("Unsaved changes").color(ACCENT));
                    }
                    let save_btn = ui.add(
                        egui::Button::new(
                            RichText::new(if self.dirty { "Save (Ctrl+S)" } else { "Save" })
                                .color(if self.dirty {
                                    Color32::from_gray(26)
                                } else {
                                    Color32::WHITE
                                })
                                .strong(),
                        )
                        .fill(if self.dirty { ACCENT } else { ACCENT_DARK })
                        .min_size(egui::vec2(110.0, 30.0)),
                    );
                    if save_btn.clicked()
                        || ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::S))
                    {
                        self.save();
                    }
                });
            });
            ui.add_space(2.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| match self.tab {
                    Tab::Apps => self.ui_apps(ui),
                    Tab::Profiles => self.ui_profiles(ui),
                    Tab::Displays => self.ui_displays(ui),
                    Tab::Settings => self.ui_settings(ui),
                });
        });
        if !self.status.is_empty() {
            egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
                ui.label(&self.status);
            });
        }
        if self.confirm_close {
            egui::Window::new("Unsaved changes")
                .id(egui::Id::new("confirm_close"))
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label("You have unsaved changes. Save before closing?");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            self.save();
                            self.confirm_close = false;
                            if !self.dirty {
                                ctx.send_viewport_cmd(ViewportCommand::Close);
                            }
                        }
                        if ui.button("Don't save").clicked() {
                            self.confirm_close = false;
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                        if ui.button("Cancel").clicked() {
                            self.confirm_close = false;
                        }
                    });
                });
        }
    }
}

pub fn run(config_path: Option<PathBuf>) -> i32 {
    let path = config_path.unwrap_or_else(crate::default_config_path);
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("AutoActions")
            .with_inner_size([920.0, 620.0]),
        ..Default::default()
    };
    match eframe::run_native(
        "AutoActions",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc, path)))),
    ) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("ui: {e}");
            1
        }
    }
}
