#![windows_subsystem = "windows"]

mod actions;
mod adlx;
mod audio;
mod autostart;
mod config;
mod display;
mod hdr;
mod nvapi;
mod tracker;
mod tray;
mod ui;
mod watcher;

use std::time::Instant;

fn print_usage() {
    eprintln!("autoactions (Rust port) — usage:");
    eprintln!("  autoactions (no args) run daemon with tray icon and open the GUI");
    eprintln!("  autoactions daemon [--config PATH] [--interval MS] [--confirm-polls N]");
    eprintln!("  autoactions ui [--config PATH]");
    eprintln!("  autoactions autostart on|off|status [--config PATH]");
    eprintln!("  autoactions hdr get | get <uid> | info | set on | set off | set <uid> on|off");
    eprintln!("  autoactions bench-hdr [--calls N] [--flip]");
    eprintln!("  autoactions list-displays");
    eprintln!("  autoactions check-config PATH");
    eprintln!("  autoactions audio list");
}

fn default_config_path() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("UserSettings.json")))
        .unwrap_or_else(|| std::path::PathBuf::from("UserSettings.json"))
}

fn cmd_daemon(args: &[String], open_gui: bool) -> i32 {
    let mut cfg = default_config_path();
    // --interval overrides the config global (DaemonPollIntervalMs), which
    // itself falls back to the compiled default 500 ms. Per-profile and
    // per-app overrides (PollIntervalMs) win over both.
    let mut cli_interval: Option<u32> = None;
    let mut confirm_polls = 2u32;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" if i + 1 < args.len() => {
                cfg = std::path::PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--interval" if i + 1 < args.len() => {
                cli_interval = args[i + 1].parse().ok();
                i += 2;
            }
            "--confirm-polls" if i + 1 < args.len() => {
                confirm_polls = args[i + 1].parse().unwrap_or(2).max(1);
                i += 2;
            }
            _ => {
                eprintln!("unknown daemon arg: {}", args[i]);
                return 2;
            }
        }
    }
    let existed = cfg.exists();
    let settings = match config::ensure(&cfg) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("config: {e}");
            return 1;
        }
    };
    if !existed {
        println!("created empty config at {}", cfg.display());
    }
    println!(
        "loaded {} profiles, {} assignments from {}",
        settings.profiles.len(),
        settings.assignments.len(),
        cfg.display()
    );
    // Tray icon lives with the daemon; clicking it opens the GUI editor.
    let _tray = tray::start(cfg.clone());
    if open_gui {
        // Manual launch (no subcommand): GUI opens together with the daemon.
        // Autostart uses `daemon`, so it stays headless.
        tray::launch_gui();
    }
    let mut settings = settings;
    let mut map = actions::profile_map(&settings);
    let mut states: Vec<tracker::ApplicationState> =
        vec![tracker::ApplicationState::None; settings.assignments.len()];
    // Confirmation gate: presence/absence must hold `confirm_polls`
    // consecutive polls before evaluate sees it (suppresses one-poll
    // helper-process blips; --confirm-polls 1 restores original behavior).
    let mut confirmed: Vec<bool> = vec![false; settings.assignments.len()];
    let mut streaks: Vec<u32> = vec![0; settings.assignments.len()];
    // Next time each assignment may be polled. Assignments poll at their
    // own effective interval; the loop ticks at the fastest one.
    let mut next_check: Vec<Instant> = vec![Instant::now(); settings.assignments.len()];
    let mut last_mtime = std::fs::metadata(&cfg).and_then(|m| m.modified()).ok();
    loop {
        // Hot-reload: UI edits take effect without restarting the daemon.
        if let Ok(m) = std::fs::metadata(&cfg).and_then(|m| m.modified()) {
            if Some(m) != last_mtime {
                last_mtime = Some(m);
                if let Ok(new) = config::load(&cfg) {
                    settings = new;
                    map = actions::profile_map(&settings);
                    states = vec![tracker::ApplicationState::None; settings.assignments.len()];
                    confirmed = vec![false; settings.assignments.len()];
                    streaks = vec![0; settings.assignments.len()];
                    next_check = vec![Instant::now(); settings.assignments.len()];
                    println!(
                        "reloaded {} profiles, {} assignments from {}",
                        settings.profiles.len(),
                        settings.assignments.len(),
                        cfg.display()
                    );
                }
            }
        }
        // Base interval: CLI --interval, else config global, else 500 ms.
        let base_interval = cli_interval.unwrap_or_else(|| settings.global_interval_ms());
        // Loop tick: the fastest effective interval among assignments.
        let tick_ms = settings
            .assignments
            .iter()
            .map(|a| settings.effective_interval_ms(a, base_interval))
            .min()
            .unwrap_or(base_interval);
        let mut runner = actions::Runner::new(&settings);
        let processes = watcher::list_processes();
        let fg = watcher::foreground_pid();
        let now = Instant::now();
        for (idx, assignment) in settings.assignments.iter().enumerate() {
            if now < next_check[idx] {
                continue;
            }
            next_check[idx] = now
                + std::time::Duration::from_millis(
                    settings.effective_interval_ms(assignment, base_interval) as u64,
                );
            let app = tracker::ApplicationMatcher {
                application_name: &assignment.application.application_name,
                is_uwp: assignment.application.is_uwp,
                uwp_identity: assignment.application.uwp_identity.as_deref(),
            };
            let raw_running = processes.iter().any(|p| tracker::matches(&app, p));
            if !tracker::confirm_presence(
                &mut confirmed[idx],
                &mut streaks[idx],
                raw_running,
                confirm_polls,
            ) {
                continue;
            }
            let (state, events) = tracker::evaluate(&app, states[idx], &processes, fg);
            if events.is_empty() {
                states[idx] = state;
                continue;
            }
            states[idx] = state;
            let Some(profile) = map.get(&assignment.profile_guid) else {
                continue;
            };
            for event in events {
                println!(
                    "[{}] {} -> {:?}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0),
                    assignment.application.application_name,
                    event
                );
                for line in runner.run_profile_event(profile, event) {
                    println!("  {line}");
                }
                // RestartApplication compatibility mode: actions ran, then
                // kill + relaunch (Daemon.cs:258), observation paused.
                if profile.restart_application && event == tracker::ApplicationChangedType::Started
                {
                    for line in
                        actions::close_program(&assignment.application.application_name, true)
                    {
                        println!("  {line}");
                    }
                    if let Err(e) = actions::launch_application(&assignment.application) {
                        println!("  relaunch: {e}");
                    }
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(tick_ms as u64));
    }
}

fn cmd_hdr(args: &[String]) -> i32 {
    match args.first().map(|s| s.as_str()) {
        Some("get") => {
            // `hdr get` = any display; `hdr get <uid>` = that display only.
            match args.get(1).map(|s| s.as_str()) {
                Some(n) => match n.parse::<u32>() {
                    Ok(uid) => match hdr::get_hdr(uid) {
                        Ok(v) => {
                            println!("HDR UID {uid}: {v}");
                            0
                        }
                        Err(e) => {
                            eprintln!("{e}");
                            1
                        }
                    },
                    Err(_) => {
                        print_usage();
                        2
                    }
                },
                None => match hdr::get_global_hdr() {
                    Ok(v) => {
                        println!("global HDR: {v}");
                        0
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        1
                    }
                },
            }
        }
        Some("set") => {
            let (uid, on) = match args.get(1).map(|s| s.as_str()) {
                Some("on") => (None, true),
                Some("off") => (None, false),
                Some(n) => match (n.parse::<u32>(), args.get(2).map(|s| s.as_str())) {
                    (Ok(u), Some("on")) => (Some(u), true),
                    (Ok(u), Some("off")) => (Some(u), false),
                    _ => {
                        print_usage();
                        return 2;
                    }
                },
                _ => {
                    print_usage();
                    return 2;
                }
            };
            let r = match uid {
                Some(u) => hdr::set_hdr_verified(u, on, 1000),
                None => hdr::set_hdr_verified(hdr::ALL_DISPLAYS_UID, on, 1000),
            };
            match r {
                Ok(()) => {
                    println!("HDR {} (verified)", if on { "on" } else { "off" });
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
        Some("info") => match hdr::enumerate_paths() {
            Ok(paths) => {
                for p in &paths {
                    println!(
                        "UID {} source={} adapter=({},{}) {}x{} @ {:.1} Hz friendly={:?} tech={} ({}) pnp={:?} connector={} path={:?}",
                        p.target_id,
                        p.source_id,
                        p.adapter_id.0,
                        p.adapter_id.1,
                        p.width,
                        p.height,
                        p.refresh_rate,
                        p.friendly_name,
                        p.output_technology,
                        hdr::output_technology_name(p.output_technology),
                        hdr::pnp_code_from_path(&p.monitor_device_path),
                        p.connector_instance,
                        p.monitor_device_path
                    );
                    match hdr::get_hdr_info_raw(p.target_id) {
                        Ok(raw) => {
                            match raw.info2 {
                                Some((value, active_mode)) => println!(
                                    "  advanced-color2: value={value:#010x} (hdr_supported={} hdr_enabled={}) activeColorMode={active_mode}",
                                    value & 0x10 != 0,
                                    active_mode == 2
                                ),
                                None => eprintln!("  advanced-color2 (type 15): unsupported"),
                            }
                            if let Some(value) = raw.info1 {
                                println!(
                                    "  advanced-color (type 9, old): value={value:#010x} (supported={} enabled={})",
                                    value & 1 != 0,
                                    value & 2 != 0
                                );
                            }
                        }
                        Err(e) => eprintln!("  advanced-color error: {e}"),
                    }
                }
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        _ => {
            print_usage();
            2
        }
    }
}

fn cmd_bench_hdr(args: &[String]) -> i32 {
    let mut calls = 2000u32;
    let mut flip = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--calls" if i + 1 < args.len() => {
                calls = args[i + 1].parse().unwrap_or(2000);
                i += 2;
            }
            "--flip" => {
                flip = true;
                i += 1;
            }
            _ => {
                eprintln!("unknown bench-hdr arg: {}", args[i]);
                return 2;
            }
        }
    }
    // Get throughput: global (first-true short-circuit) — measure per-path get too.
    let paths = match hdr::enumerate_paths() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    println!(
        "paths: {:?}",
        paths.iter().map(|p| p.target_id).collect::<Vec<_>>()
    );
    if !paths.is_empty() {
        let uid = paths[0].target_id;
        let t = Instant::now();
        let mut ok = 0;
        for _ in 0..calls {
            if hdr::get_hdr(uid).is_ok() {
                ok += 1;
            }
        }
        let elapsed = t.elapsed();
        println!(
            "get_hdr({uid}) x{calls}: {:.1} us/call ({ok} ok)",
            elapsed.as_secs_f64() * 1e6 / calls as f64
        );
    }
    if flip && !paths.is_empty() {
        let uid = paths[0].target_id;
        let orig = hdr::get_hdr(uid).unwrap_or(false);
        let target = !orig;
        let t = Instant::now();
        let r = hdr::set_hdr_verified(uid, target, 2000);
        let set_ms = t.elapsed().as_secs_f64() * 1e3;
        println!("set_hdr_verified({uid} -> {target}): {set_ms:.1} ms, result={r:?}");
        // Restore, always.
        let t = Instant::now();
        let r = hdr::set_hdr_verified(uid, orig, 2000);
        println!(
            "restore set_hdr_verified({uid} -> {orig}): {:.1} ms, result={r:?}",
            t.elapsed().as_secs_f64() * 1e3
        );
    }
    0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(|s| s.as_str()) {
        Some("autostart") => {
            let mut path = default_config_path();
            let mut i = 0;
            while i < args[1..].len() {
                if args[1 + i] == "--config" && i + 1 < args[1..].len() {
                    path = std::path::PathBuf::from(&args[1 + i + 1]);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            match args.get(1).map(|s| s.as_str()) {
                Some("on") => match autostart::set_enabled(&path, true) {
                    Ok(()) => {
                        println!("autostart enabled");
                        0
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        1
                    }
                },
                Some("off") => match autostart::set_enabled(&path, false) {
                    Ok(()) => {
                        println!("autostart disabled");
                        0
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        1
                    }
                },
                Some("status") => {
                    println!("autostart: {}", autostart::is_enabled(&path));
                    0
                }
                _ => {
                    print_usage();
                    2
                }
            }
        }
        Some("daemon") => cmd_daemon(&args[1..], false),
        Some("ui") => {
            let mut path = None;
            let mut i = 0;
            while i < args[1..].len() {
                if args[1 + i] == "--config" && i + 1 < args[1..].len() {
                    path = Some(std::path::PathBuf::from(&args[1 + i + 1]));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            ui::run(path)
        }
        Some("hdr") => cmd_hdr(&args[1..]),
        Some("bench-hdr") => cmd_bench_hdr(&args[1..]),
        Some("list-displays") => {
            for d in display::list_displays() {
                println!(
                    "{} {}x{} @{}Hz",
                    d.device_name, d.width, d.height, d.refresh_rate
                );
            }
            0
        }
        Some("check-config") => match args.get(1) {
            Some(p) => match config::load(std::path::Path::new(p)) {
                Ok(s) => {
                    println!(
                        "OK: {} profiles, {} assignments",
                        s.profiles.len(),
                        s.assignments.len()
                    );
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            },
            None => {
                print_usage();
                2
            }
        },
        Some("audio") => match args.get(1).map(|s| s.as_str()) {
            Some("list") => match audio::list_devices() {
                Ok(devs) => {
                    for (kind, line) in devs {
                        println!("{kind}: {line}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("audio list: {e}");
                    1
                }
            },
            _ => {
                print_usage();
                2
            }
        },
        None => cmd_daemon(&[], true),
        _ => {
            print_usage();
            2
        }
    };
    std::process::exit(code);
}
