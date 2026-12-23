//! Desktop UI (egui). Edits `UserSettings.json` as a raw `Value` so
//! unknown fields survive; the headless daemon hot-reloads on save.
//! Dark + purple theme. The daemon itself is not embedded here.

use eframe::egui::{
    self, Color32, ComboBox, Context, RichText, TextEdit, ViewportBuilder, Visuals, Widget,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{autostart, config, display, hdr, watcher};

const PURPLE: Color32 = Color32::from_rgb(0x9d, 0x6b, 0xff);
const PURPLE_DARK: Color32 = Color32::from_rgb(0x6d, 0x4a, 0xc2);
const BG: Color32 = Color32::from_rgb(0x14, 0x10, 0x22);
const PANEL: Color32 = Color32::from_rgb(0x1e, 0x17, 0x30);
const PANEL2: Color32 = Color32::from_rgb(0x26, 0x1f, 0x3d);
const GREEN: Color32 = Color32::from_rgb(0x4c, 0xd6, 0x8a);
const RED: Color32 = Color32::from_rgb(0xe5, 0x55, 0x55);
const GREY: Color32 = Color32::from_rgb(0x8a, 0x83, 0xa0);

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Apps,
    Profiles,
    Displays,
    Settings,
}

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
    displays: Vec<DisplayRow>,
    refresh_displays: bool,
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

impl App {
    fn new(cc: &eframe::CreationContext<'_>, config_path: PathBuf) -> Self {
        let mut visuals = Visuals::dark();
        visuals.window_fill = PANEL;
        visuals.panel_fill = PANEL;
        visuals.extreme_bg_color = BG;
        visuals.selection.bg_fill = PURPLE_DARK;
        visuals.hyperlink_color = PURPLE;
        visuals.weak_text_color = Some(GREY);
        visuals.widgets.inactive.bg_fill = PANEL2;
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x33, 0x2a, 0x52);
        visuals.widgets.active.bg_fill = PURPLE_DARK;
        visuals.widgets.open.bg_fill = PURPLE_DARK;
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
            displays: Vec::new(),
            refresh_displays: true,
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
                if let Some(o) = a.get_mut("Application").and_then(Value::as_object_mut) {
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
            if changed {
                self.dirty = true;
            }
        }
        if let Some(i) = remove {
            arr(&mut self.root, "ApplicationProfileAssignments").remove(i);
            self.dirty = true;
        }
    }

    fn hdr_action_editor(&mut self, ui: &mut egui::Ui, event_key: &str, label: &str) {
        ui.label(RichText::new(label).color(PURPLE).strong());
        let actions = arr(&mut self.root, "ApplicationProfiles")
            .get_mut(self.selected_profile)
            .and_then(|p| p.get_mut(event_key))
            .and_then(Value::as_array_mut);
        let Some(actions) = actions else {
            return;
        };
        let idx = actions
            .iter()
            .position(|a| short_type(a) == "DisplayAction");
        let Some(idx) = idx else {
            if ui.button(format!("Add HDR action ({label})")).clicked() {
                actions.push(json!({
                    "$type": "AutoActions.Profiles.Actions.DisplayAction, AutoActions",
                    "DisplayUID": self.displays.first().map(|d| d.uid).unwrap_or(0),
                    "ChangeHDR": true,
                    "EnableHDR": event_key == "ApplicationStarted",
                    "ChangeResolution": false,
                    "Resolution": "0, 0",
                    "ChangeRefreshRate": false,
                    "RefreshRate": 0,
                    "ChangeColorDepth": false,
                    "ColorDepth": 0
                }));
                self.dirty = true;
            }
            return;
        };
        let action = &mut actions[idx];
        ui.horizontal(|ui| {
            let mut change_hdr = action
                .get("ChangeHDR")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if ui.checkbox(&mut change_hdr, "Change HDR").changed() {
                set_bool(action, "ChangeHDR", change_hdr);
                self.dirty = true;
            }
            let mut enable = action
                .get("EnableHDR")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let enable_label = if enable { "HDR on" } else { "HDR off" };
            if ui.checkbox(&mut enable, enable_label).changed() {
                set_bool(action, "EnableHDR", enable);
                self.dirty = true;
            }
            let uid = action
                .get("DisplayUID")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let mut chosen = uid;
            let selected = self
                .displays
                .iter()
                .find(|d| d.uid == uid)
                .map(|d| d.label())
                .unwrap_or_else(|| format!("UID {uid}"));
            ComboBox::new(("display", event_key), "display")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for d in &self.displays {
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
        }
        ui.separator();
        self.hdr_action_editor(ui, "ApplicationStarted", "On start");
        self.hdr_action_editor(ui, "ApplicationClosed", "On close");
        // Other action types, read-only.
        if let Some(p) = self
            .root
            .get("ApplicationProfiles")
            .and_then(Value::as_array)
            .and_then(|a| a.get(self.selected_profile))
        {
            for key in [
                "ApplicationStarted",
                "ApplicationClosed",
                "ApplicationGotFocus",
                "ApplicationLostFocus",
            ] {
                if let Some(actions) = p.get(key).and_then(Value::as_array) {
                    for a in actions {
                        if short_type(a) != "DisplayAction" {
                            ui.label(format!("  {key}: {}", short_type(a)));
                        }
                    }
                }
            }
        }
    }

    fn ui_displays(&mut self, ui: &mut egui::Ui) {
        if ui.button("↻ Refresh").clicked() {
            self.refresh_displays = true;
        }
        ui.separator();
        for d in &mut self.displays {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(d.label()).strong());
                    ui.label(RichText::new(d.detail()).color(GREY).small());
                });
                if d.hdr_supported == Some(false) {
                    ui.label(RichText::new("HDR not available").color(GREY));
                } else {
                    match d.hdr {
                        Some(true) => {
                            ui.label(RichText::new("HDR on").color(PURPLE));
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
                if d.hdr_supported != Some(false)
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
        ui.label("Daemon poll interval and confirm-polls are set on the `daemon` command line (defaults 500 ms / 2).");
        ui.label("HDR actions apply per display UID; the All-displays sentinel is skipped by auto actions.");
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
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
        }
        if self.refresh_displays {
            self.refresh_displays();
        }
        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading(RichText::new("AutoActions").color(PURPLE).strong());
                ui.label("Rust port");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.dirty {
                        ui.label(RichText::new("● unsaved").color(PURPLE));
                    }
                    let save_btn = ui.button(if self.dirty { "Save (Ctrl+S)" } else { "Save" });
                    if save_btn.clicked()
                        || ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::S))
                    {
                        self.save();
                    }
                });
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
            });
            ui.add_space(2.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Apps => self.ui_apps(ui),
            Tab::Profiles => self.ui_profiles(ui),
            Tab::Displays => self.ui_displays(ui),
            Tab::Settings => self.ui_settings(ui),
        });
        if !self.status.is_empty() {
            egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
                ui.label(&self.status);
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
