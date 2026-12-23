//! Parse `UserSettings.json` (Newtonsoft, `TypeNameHandling.Objects`).
//! Tolerant `serde_json::Value` parsing: unknown fields and missing actions
//! are skipped, never fatal. Legacy field names from `SettingsSerialization.Upgrade`
//! are accepted alongside current ones.

use serde_json::Value;

#[derive(Debug, Clone)]
pub struct ApplicationItem {
    pub application_name: String,
    pub is_uwp: bool,
    pub uwp_identity: Option<String>,
    pub uwp_family_package_name: Option<String>,
    pub uwp_application_id: Option<String>,
    pub application_file_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Assignment {
    pub application: ApplicationItem,
    pub profile_guid: String,
    /// Per-app daemon poll interval override in ms. `None` = inherit.
    pub poll_interval_ms: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub guid: String,
    #[allow(dead_code)] // kept for parity with the original profile model
    pub name: String,
    pub started: Vec<Action>,
    pub closed: Vec<Action>,
    pub got_focus: Vec<Action>,
    pub lost_focus: Vec<Action>,
    pub restart_application: bool,
    /// Per-profile daemon poll interval override in ms. `None` = inherit.
    pub poll_interval_ms: Option<u32>,
}

#[derive(Debug, Clone)]
pub enum Action {
    Display(DisplayAction),
    RunProgram {
        file_path: String,
        arguments: String,
        wait_for_end: bool,
    },
    CloseProgram {
        process_name: String,
        force: bool,
    },
    // Stored as GUID strings (Newtonsoft Guid). Execution matches the first
    // GUID embedded in the IMMDevice id (see audio.rs).
    AudioDevice {
        playback_device_id: Option<String>,
        change_playback: bool,
        record_device_id: Option<String>,
        change_record: bool,
    },
    Reference {
        reference_guid: String,
    },
    Unknown {
        type_name: String,
    },
}

#[derive(Debug, Clone)]
pub struct DisplayAction {
    pub display_uid: u32,
    pub change_hdr: bool,
    pub change_resolution: bool,
    pub change_refresh_rate: bool,
    pub change_color_depth: bool,
    pub enable_hdr: bool,
    pub resolution: (u32, u32),
    pub refresh_rate: u32,
    pub color_depth: u32, // bits per channel (6, 8, 10, 12, 14, 16); legacy bpp values mapped by adlx/nvapi
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// Global daemon poll interval in ms from the config root
    /// (`DaemonPollIntervalMs`). `None` = compiled default.
    pub poll_interval_ms: Option<u32>,
    pub profiles: Vec<Profile>,
    pub assignments: Vec<Assignment>,
}

/// Compiled-in daemon poll interval when nothing overrides it.
pub const DEFAULT_POLL_INTERVAL_MS: u32 = 500;
/// Bounds applied to every interval source (CLI, global, profile, app).
pub const MIN_POLL_INTERVAL_MS: u32 = 50;
pub const MAX_POLL_INTERVAL_MS: u32 = 5000;

pub fn clamp_poll_interval(v: u32) -> u32 {
    v.clamp(MIN_POLL_INTERVAL_MS, MAX_POLL_INTERVAL_MS)
}

/// A stored interval: present and > 0 counts as set; 0/absent inherits.
fn optional_interval(v: &Value, keys: &[&str]) -> Option<u32> {
    let n = u(v, keys);
    if n > 0 {
        Some(n)
    } else {
        None
    }
}

impl Settings {
    /// Effective poll interval for one assignment: app override, then
    /// profile override, then `base` (CLI --interval, else the global
    /// config value, else the compiled default). Always clamped.
    pub fn effective_interval_ms(&self, assignment: &Assignment, base: u32) -> u32 {
        if let Some(v) = assignment.poll_interval_ms {
            return clamp_poll_interval(v);
        }
        if let Some(profile) = self
            .profiles
            .iter()
            .find(|p| p.guid == assignment.profile_guid)
        {
            if let Some(v) = profile.poll_interval_ms {
                return clamp_poll_interval(v);
            }
        }
        clamp_poll_interval(base)
    }

    /// Global interval used when no assignment has an override:
    /// config value, else the compiled default.
    pub fn global_interval_ms(&self) -> u32 {
        clamp_poll_interval(self.poll_interval_ms.unwrap_or(DEFAULT_POLL_INTERVAL_MS))
    }
}

fn get<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| v.get(*k))
}
fn s(v: &Value, keys: &[&str]) -> Option<String> {
    get(v, keys).and_then(|x| x.as_str()).map(str::to_string)
}
fn b(v: &Value, keys: &[&str]) -> bool {
    get(v, keys).and_then(|x| x.as_bool()).unwrap_or(false)
}
fn u(v: &Value, keys: &[&str]) -> u32 {
    get(v, keys)
        .and_then(|x| x.as_u64())
        .map(|n| n as u32)
        .unwrap_or(0)
}

fn parse_resolution(r: Option<&Value>) -> (u32, u32) {
    // Newtonsoft writes System.Drawing.Size as "1920, 1080"; accept
    // {"Width": .., "Height": ..} too.
    match r {
        Some(Value::String(s)) => {
            let mut it = s.split(',').filter_map(|p| p.trim().parse::<u32>().ok());
            (it.next().unwrap_or(0), it.next().unwrap_or(0))
        }
        Some(o) => (
            o.get("Width")
                .and_then(|x| x.as_u64())
                .map(|n| n as u32)
                .unwrap_or(0),
            o.get("Height")
                .and_then(|x| x.as_u64())
                .map(|n| n as u32)
                .unwrap_or(0),
        ),
        None => (0, 0),
    }
}

fn parse_action(v: &Value) -> Action {
    let type_name = v.get("$type").and_then(|x| x.as_str()).unwrap_or("");
    let short = type_name
        .split(',')
        .next()
        .unwrap_or("")
        .rsplit('.')
        .next()
        .unwrap_or("");
    match short {
        "DisplayAction" => Action::Display(DisplayAction {
            display_uid: u(v, &["DisplayUID"]),
            change_hdr: b(v, &["ChangeHDR", "SetHDR"]),
            change_resolution: b(v, &["ChangeResolution", "SetResolution"]),
            change_refresh_rate: b(v, &["ChangeRefreshRate", "SetRefreshRate"]),
            change_color_depth: b(v, &["ChangeColorDepth", "SetColorDepth"]),
            enable_hdr: b(v, &["EnableHDR"]),
            resolution: parse_resolution(v.get("Resolution")),
            refresh_rate: u(v, &["RefreshRate"]),
            color_depth: u(v, &["ColorDepth"]),
        }),
        "RunProgramAction" => Action::RunProgram {
            file_path: s(v, &["FilePath"]).unwrap_or_default(),
            arguments: s(v, &["Arguments"]).unwrap_or_default(),
            wait_for_end: b(v, &["WaitForEnd"]),
        },
        "CloseProgramAction" => Action::CloseProgram {
            process_name: s(v, &["ProcessName"]).unwrap_or_default(),
            force: b(v, &["Force"]),
        },
        "AudioDeviceAction" => Action::AudioDevice {
            playback_device_id: s(v, &["PlaybackDeviceID", "OutputDeviceID"]),
            change_playback: b(v, &["ChangePlaybackDevice", "SetOutput"]),
            record_device_id: s(v, &["RecordDeviceID", "InputDeviceID"]),
            change_record: b(v, &["ChangeRecordDevice", "SetInput"]),
        },
        "ReferenceProfileAction" => Action::Reference {
            reference_guid: s(v, &["ReferenceGuid"]).unwrap_or_default(),
        },
        _ => Action::Unknown {
            type_name: type_name.to_string(),
        },
    }
}

fn parse_actions(v: &Value, key: &str) -> Vec<Action> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|arr| arr.iter().map(parse_action).collect())
        .unwrap_or_default()
}

pub fn load(path: &std::path::Path) -> Result<Settings, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    parse(&text)
}

/// Load settings, creating an empty config file on first run (missing file).
/// An existing file is never overwritten; a corrupt one still errors.
pub fn ensure(path: &std::path::Path) -> Result<Settings, String> {
    if path.exists() {
        return load(path);
    }
    save_raw(path, &empty_doc())?;
    Ok(Settings::default())
}

fn empty_doc() -> Value {
    serde_json::json!({"ApplicationProfiles": [], "ApplicationProfileAssignments": []})
}

/// Raw document access for the UI: edits operate on the `Value` so unknown
/// fields (Displays, shortcuts, window geometry) survive a save round-trip.
pub fn load_raw(path: &std::path::Path) -> Result<Value, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("JSON parse: {e}"))
}

/// Like `load_raw`, but creates an empty config file on first run (missing
/// file) instead of erroring. Existing files are read as-is.
pub fn load_raw_or_create(path: &std::path::Path) -> Result<Value, String> {
    match load_raw(path) {
        Ok(v) => Ok(v),
        Err(e) if path.exists() => Err(e),
        Err(_) => {
            let v = empty_doc();
            save_raw(path, &v)?;
            Ok(v)
        }
    }
}

pub fn save_raw(path: &std::path::Path, v: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn parse(text: &str) -> Result<Settings, String> {
    let root: Value = serde_json::from_str(text).map_err(|e| format!("JSON parse: {e}"))?;
    let profiles = root
        .get("ApplicationProfiles")
        .and_then(|x| x.as_array())
        .unwrap_or(&Vec::new())
        .iter()
        .filter_map(|p| p.as_object().map(|_| p))
        .map(|p| Profile {
            guid: s(p, &["GUID"]).unwrap_or_default(),
            name: s(p, &["Name"]).unwrap_or_default(),
            started: parse_actions(p, "ApplicationStarted"),
            closed: parse_actions(p, "ApplicationClosed"),
            got_focus: parse_actions(p, "ApplicationGotFocus"),
            lost_focus: parse_actions(p, "ApplicationLostFocus"),
            restart_application: b(p, &["RestartApplication"]),
            poll_interval_ms: optional_interval(p, &["PollIntervalMs"]),
        })
        .collect();
    let assignments = root
        .get("ApplicationProfileAssignments")
        .and_then(|x| x.as_array())
        .unwrap_or(&Vec::new())
        .iter()
        .filter_map(|a| a.as_object().map(|_| a))
        .filter_map(|a| {
            let app = a.get("Application")?;
            Some(Assignment {
                application: ApplicationItem {
                    application_name: s(app, &["ApplicationName"])?,
                    is_uwp: b(app, &["IsUWP"]),
                    uwp_identity: s(app, &["UWPIdentity"]),
                    uwp_family_package_name: s(app, &["UWPFamilyPackageName"]),
                    uwp_application_id: s(app, &["UWPApplicationID"]),
                    application_file_path: s(app, &["ApplicationFilePath"]),
                },
                profile_guid: s(a, &["ProfileGUID"]).unwrap_or_default(),
                poll_interval_ms: optional_interval(a, &["PollIntervalMs"]),
            })
        })
        .collect();
    Ok(Settings {
        poll_interval_ms: optional_interval(&root, &["DaemonPollIntervalMs"]),
        profiles,
        assignments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_display_and_run_actions() {
        let json = r#"{
          "ApplicationProfiles": [{
            "GUID": "1111", "Name": "Game", "RestartApplication": false,
            "ApplicationStarted": [
              {"$type": "AutoActions.Profiles.Actions.DisplayAction, AutoActions",
               "DisplayUID": 4294967295, "ChangeHDR": true, "EnableHDR": true,
               "ChangeResolution": true, "Resolution": {"Width": 2560, "Height": 1440},
               "ChangeRefreshRate": true, "RefreshRate": 165},
              {"$type": "AutoActions.Profiles.Actions.RunProgramAction, AutoActions",
               "FilePath": "C:\\app.exe", "Arguments": "-x", "WaitForEnd": false}
            ],
            "ApplicationClosed": [],
            "ApplicationGotFocus": [],
            "ApplicationLostFocus": []
          }],
          "ApplicationProfileAssignments": [{
            "Application": {"ApplicationName": "game", "IsUWP": false, "ApplicationFilePath": "C:\\game.exe"},
            "ProfileGUID": "1111"
          }]
        }"#;
        let st = parse(json).unwrap();
        assert_eq!(st.profiles.len(), 1);
        assert_eq!(st.profiles[0].started.len(), 2);
        match &st.profiles[0].started[0] {
            Action::Display(d) => {
                assert_eq!(d.display_uid, u32::MAX);
                assert!(d.change_hdr && d.enable_hdr);
                assert_eq!(d.resolution, (2560, 1440));
                assert_eq!(d.refresh_rate, 165);
            }
            other => panic!("expected Display, got {other:?}"),
        }
        assert_eq!(st.assignments.len(), 1);
        assert_eq!(st.assignments[0].application.application_name, "game");
    }

    #[test]
    fn parses_uwp_and_audio_device_actions() {
        let json = r#"{"ApplicationProfiles": [{"GUID":"1","Name":"U",
          "ApplicationStarted": [{"$type":"AutoActions.Profiles.Actions.AudioDeviceAction, AutoActions",
            "PlaybackDeviceID": "{1F4E5A2C-1111-2222-3333-444455556666}",
            "ChangePlaybackDevice": true,
            "RecordDeviceID": "{9ABCDEF0-1111-2222-3333-444455556666}",
            "ChangeRecordDevice": false}],
          "ApplicationClosed": [], "ApplicationGotFocus": [], "ApplicationLostFocus": []}],
          "ApplicationProfileAssignments": [{
            "Application": {"ApplicationName": "xbox", "IsUWP": true,
              "UWPIdentity": "Microsoft.GamingApp",
              "UWPFamilyPackageName": "Microsoft.GamingApp_8wekyb3d8bbwe",
              "UWPApplicationID": "App"},
            "ProfileGUID": "1"
          }]}"#;
        let st = parse(json).unwrap();
        match &st.profiles[0].started[0] {
            Action::AudioDevice {
                playback_device_id,
                change_playback,
                record_device_id,
                change_record,
            } => {
                assert_eq!(
                    playback_device_id.as_deref(),
                    Some("{1F4E5A2C-1111-2222-3333-444455556666}")
                );
                assert!(*change_playback);
                assert_eq!(
                    record_device_id.as_deref(),
                    Some("{9ABCDEF0-1111-2222-3333-444455556666}")
                );
                assert!(!*change_record);
            }
            other => panic!("expected AudioDevice, got {other:?}"),
        }
        let app = &st.assignments[0].application;
        assert!(app.is_uwp);
        assert_eq!(
            app.uwp_family_package_name.as_deref(),
            Some("Microsoft.GamingApp_8wekyb3d8bbwe")
        );
        assert_eq!(app.uwp_application_id.as_deref(), Some("App"));
    }

    fn tmp_path(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "autoactions-test-{}-{tag}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn ensure_creates_empty_file_when_missing() {
        let p = tmp_path("ensure-missing");
        let st = ensure(&p).unwrap();
        assert!(st.profiles.is_empty() && st.assignments.is_empty());
        assert!(p.exists());
        // Written file parses back as an empty settings doc.
        let st2 = load(&p).unwrap();
        assert!(st2.profiles.is_empty() && st2.assignments.is_empty());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn ensure_never_clobbers_existing_file() {
        let p = tmp_path("ensure-existing");
        let before = r#"{"ApplicationProfiles": [{"GUID":"1","Name":"X",
            "ApplicationStarted": [], "ApplicationClosed": [],
            "ApplicationGotFocus": [], "ApplicationLostFocus": []}],
            "ApplicationProfileAssignments": []}"#;
        std::fs::write(&p, before).unwrap();
        let st = ensure(&p).unwrap();
        assert_eq!(st.profiles.len(), 1);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), before);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn load_raw_or_create_creates_when_missing() {
        let p = tmp_path("raw-create");
        let v = load_raw_or_create(&p).unwrap();
        assert_eq!(v["ApplicationProfiles"], Value::Array(vec![]));
        assert_eq!(v["ApplicationProfileAssignments"], Value::Array(vec![]));
        assert!(p.exists());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn string_resolution_parsed() {
        // Real config writes Size as "1920, 1080".
        let json = r#"{"ApplicationProfiles": [{"GUID":"1","Name":"S",
          "ApplicationStarted": [{"$type":"AutoActions.Profiles.Actions.DisplayAction, AutoActions",
            "DisplayUID": 1001, "ChangeHDR": true, "EnableHDR": true,
            "Resolution": "1920, 1080", "RefreshRate": 60}],
          "ApplicationClosed": [], "ApplicationGotFocus": [], "ApplicationLostFocus": []}],
          "ApplicationProfileAssignments": []}"#;
        let st = parse(json).unwrap();
        match &st.profiles[0].started[0] {
            Action::Display(d) => {
                assert_eq!(d.display_uid, 1001);
                assert_eq!(d.resolution, (1920, 1080));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn poll_interval_precedence_app_over_profile_over_global() {
        let json = r#"{
          "DaemonPollIntervalMs": 750,
          "ApplicationProfiles": [
            {"GUID":"1","Name":"Fast","PollIntervalMs":250,
             "ApplicationStarted": [], "ApplicationClosed": [],
             "ApplicationGotFocus": [], "ApplicationLostFocus": []},
            {"GUID":"2","Name":"Inherit",
             "ApplicationStarted": [], "ApplicationClosed": [],
             "ApplicationGotFocus": [], "ApplicationLostFocus": []}
          ],
          "ApplicationProfileAssignments": [
            {"Application": {"ApplicationName": "a", "IsUWP": false}, "ProfileGUID": "1", "PollIntervalMs": 100},
            {"Application": {"ApplicationName": "b", "IsUWP": false}, "ProfileGUID": "1"},
            {"Application": {"ApplicationName": "c", "IsUWP": false}, "ProfileGUID": "2"},
            {"Application": {"ApplicationName": "d", "IsUWP": false}, "ProfileGUID": "missing"}
          ]}"#;
        let st = parse(json).unwrap();
        assert_eq!(st.global_interval_ms(), 750);
        // App override beats profile.
        assert_eq!(st.effective_interval_ms(&st.assignments[0], 999), 100);
        // Profile override beats global/base.
        assert_eq!(st.effective_interval_ms(&st.assignments[1], 999), 250);
        // No override: falls back to base (CLI), else global via base.
        assert_eq!(st.effective_interval_ms(&st.assignments[2], 999), 999);
        assert_eq!(st.effective_interval_ms(&st.assignments[2], 750), 750);
        // Unknown profile guid: base.
        assert_eq!(st.effective_interval_ms(&st.assignments[3], 500), 500);
        // Absent global → compiled default; 0 stored → inherit.
        let st2 =
            parse(r#"{"ApplicationProfiles": [], "ApplicationProfileAssignments": []}"#).unwrap();
        assert_eq!(st2.global_interval_ms(), 500);
        let dummy = Assignment {
            application: ApplicationItem {
                application_name: String::new(),
                is_uwp: false,
                uwp_identity: None,
                uwp_family_package_name: None,
                uwp_application_id: None,
                application_file_path: None,
            },
            profile_guid: String::new(),
            poll_interval_ms: None,
        };
        assert_eq!(st2.effective_interval_ms(&dummy, 500), 500);
        // Clamps: below min, above max, and 0 in JSON counts as unset.
        let st3 = parse(
            r#"{"DaemonPollIntervalMs": 99999,
                "ApplicationProfiles": [],
                "ApplicationProfileAssignments": [{"Application": {"ApplicationName": "z", "IsUWP": false}, "PollIntervalMs": 10, "ProfileGUID": ""}]}"#,
        )
        .unwrap();
        assert_eq!(st3.global_interval_ms(), 5000);
        assert_eq!(st3.effective_interval_ms(&st3.assignments[0], 500), 50);
        let st4 = parse(
            r#"{"DaemonPollIntervalMs": 0, "ApplicationProfiles": [], "ApplicationProfileAssignments": []}"#,
        )
        .unwrap();
        assert_eq!(st4.poll_interval_ms, None);
        assert_eq!(st4.global_interval_ms(), 500);
    }
}
