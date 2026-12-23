//! Port of `ApplicationStateTracker.Evaluate` — pure matching + transitions.
//! `process.Name.Contains(UWPIdentity)` in .NET is ordinal, case-sensitive;
//! preserved here. `string.Equals(..., OrdinalIgnoreCase)` likewise.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplicationState {
    None,
    Running,
    Focused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplicationChangedType {
    Started,
    GotFocus,
    LostFocus,
    Closed,
}

#[derive(Debug, Clone)]
pub struct ProcessInfo {
    pub id: u32,
    pub name: String, // image name without extension, as .NET Process.ProcessName
}

pub struct ApplicationMatcher<'a> {
    pub application_name: &'a str,
    pub is_uwp: bool,
    pub uwp_identity: Option<&'a str>,
}

pub fn matches(app: &ApplicationMatcher, p: &ProcessInfo) -> bool {
    app.application_name.eq_ignore_ascii_case(&p.name)
        || (app.is_uwp
            && app
                .uwp_identity
                .map(|id| !id.is_empty() && p.name.contains(id))
                .unwrap_or(false))
}

pub fn evaluate(
    app: &ApplicationMatcher,
    previous: ApplicationState,
    processes: &[ProcessInfo],
    foreground_pid: u32,
) -> (ApplicationState, Vec<ApplicationChangedType>) {
    let mut running = false;
    let mut focused = false;
    for p in processes {
        if matches(app, p) {
            running = true;
            focused |= p.id == foreground_pid;
        }
    }
    let state = if focused {
        ApplicationState::Focused
    } else if running {
        ApplicationState::Running
    } else {
        ApplicationState::None
    };
    let mut events = Vec::new();
    if previous == ApplicationState::None && state != ApplicationState::None {
        events.push(ApplicationChangedType::Started);
    }
    if previous != ApplicationState::Focused && state == ApplicationState::Focused {
        events.push(ApplicationChangedType::GotFocus);
    }
    if previous == ApplicationState::Focused && state == ApplicationState::Running {
        events.push(ApplicationChangedType::LostFocus);
    }
    if previous != ApplicationState::None && state == ApplicationState::None {
        events.push(ApplicationChangedType::Closed);
    }
    (state, events)
}

/// Debounce gate (not in the original): presence/absence must hold for
/// `needed` consecutive polls before the state is accepted. Returns true
/// when the caller should run `evaluate` this poll (raw == stable after
/// any flip); false while a transition is still unconfirmed, so one-poll
/// blips (e.g. a helper process that spawns and exits within one poll)
/// never fire Started/Closed. `needed == 1` disables the gate.
pub fn confirm_presence(stable: &mut bool, streak: &mut u32, raw: bool, needed: u32) -> bool {
    if raw == *stable {
        *streak = 0;
        return true;
    }
    *streak += 1;
    if *streak >= needed.max(1) {
        *stable = raw;
        *streak = 0;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn procs(list: &[(&str, u32)]) -> Vec<ProcessInfo> {
        list.iter()
            .map(|(n, id)| ProcessInfo {
                name: n.to_string(),
                id: *id,
            })
            .collect()
    }
    fn app<'a>(name: &'a str) -> ApplicationMatcher<'a> {
        ApplicationMatcher {
            application_name: name,
            is_uwp: false,
            uwp_identity: None,
        }
    }

    #[test]
    fn start_then_focus_then_close() {
        let (s, e) = evaluate(
            &app("game"),
            ApplicationState::None,
            &procs(&[("game", 1)]),
            0,
        );
        assert_eq!(
            (s, &e[..]),
            (
                ApplicationState::Running,
                &[ApplicationChangedType::Started][..]
            )
        );
        let (s, e) = evaluate(&app("game"), s, &procs(&[("game", 1)]), 1);
        assert_eq!(
            (s, &e[..]),
            (
                ApplicationState::Focused,
                &[ApplicationChangedType::GotFocus][..]
            )
        );
        let (s, e) = evaluate(&app("game"), s, &procs(&[("game", 1)]), 0);
        assert_eq!(
            (s, &e[..]),
            (
                ApplicationState::Running,
                &[ApplicationChangedType::LostFocus][..]
            )
        );
        let (s, e) = evaluate(&app("game"), s, &[], 0);
        assert_eq!(
            (s, &e[..]),
            (
                ApplicationState::None,
                &[ApplicationChangedType::Closed][..]
            )
        );
    }

    #[test]
    fn confirm_presence_suppresses_one_poll_blip() {
        let mut stable = false;
        let mut streak = 0u32;
        // Single-poll appearance: never confirmed, no evaluate.
        assert!(!confirm_presence(&mut stable, &mut streak, true, 2));
        assert!(!stable);
        assert!(confirm_presence(&mut stable, &mut streak, false, 2));
        // Two consecutive appearances: confirmed on the second.
        assert!(!confirm_presence(&mut stable, &mut streak, true, 2));
        assert!(confirm_presence(&mut stable, &mut streak, true, 2));
        assert!(stable);
        // One-poll absence suppressed; second confirms.
        assert!(!confirm_presence(&mut stable, &mut streak, false, 2));
        assert!(confirm_presence(&mut stable, &mut streak, false, 2));
        assert!(!stable);
        // needed == 1: gate disabled.
        let mut s = false;
        let mut k = 0u32;
        assert!(confirm_presence(&mut s, &mut k, true, 1));
        assert!(s);
    }

    #[test]
    fn name_case_insensitive_and_uwp_substring() {
        let (s, e) = evaluate(
            &app("GAME"),
            ApplicationState::None,
            &procs(&[("game", 1)]),
            0,
        );
        assert!(matches!(s, ApplicationState::Running) && !e.is_empty());
        let uwp = ApplicationMatcher {
            application_name: "app.exe",
            is_uwp: true,
            uwp_identity: Some("Microsoft.GamingApp"),
        };
        let (s, _) = evaluate(
            &uwp,
            ApplicationState::None,
            &procs(&[("Microsoft.GamingApp_1.2.3.0_x64__abc", 7)]),
            0,
        );
        assert!(matches!(s, ApplicationState::Running));
        // UWP identity match is case-sensitive in .NET Contains.
        let (s, _) = evaluate(
            &uwp,
            ApplicationState::None,
            &procs(&[("microsoft.gamingapp", 7)]),
            0,
        );
        assert!(matches!(s, ApplicationState::None));
    }
}
