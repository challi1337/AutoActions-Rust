//! Run-on-boot via the per-user Run key (HKCU, no admin needed).
//! Starts the headless `daemon` with the given config, not the UI.

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};

const SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "AutoActionsRust";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn command_line(config: &std::path::Path) -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "autoactions.exe".to_string());
    format!("\"{exe}\" daemon --config \"{}\"", config.display())
}

pub fn is_enabled(config: &std::path::Path) -> bool {
    let sub = wide(SUBKEY);
    let name = wide(VALUE_NAME);
    let mut hkey: HKEY = std::ptr::null_mut();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            0,
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
    } != ERROR_SUCCESS
        || hkey.is_null()
    {
        return false;
    }
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let mut typ = 0u32;
    let r = unsafe {
        RegQueryValueExW(
            hkey,
            name.as_ptr(),
            std::ptr::null(),
            &mut typ,
            buf.as_mut_ptr() as *mut u8,
            &mut len,
        )
    };
    unsafe { RegCloseKey(hkey) };
    if r != ERROR_SUCCESS || typ != REG_SZ {
        return false;
    }
    let n = (len as usize / 2).saturating_sub(1);
    let current = String::from_utf16_lossy(&buf[..n]);
    current == command_line(config)
}

pub fn set_enabled(config: &std::path::Path, enabled: bool) -> Result<(), String> {
    let sub = wide(SUBKEY);
    let name = wide(VALUE_NAME);
    let mut hkey: HKEY = std::ptr::null_mut();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_WRITE, &mut hkey) }
        != ERROR_SUCCESS
        || hkey.is_null()
    {
        return Err("RegOpenKeyExW(Run) failed".into());
    }
    let result = if enabled {
        let cmd = wide(&command_line(config));
        let r = unsafe {
            RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                REG_SZ,
                cmd.as_ptr() as *const u8,
                (cmd.len() * 2) as u32,
            )
        };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("RegSetValueExW failed: {r}"))
        }
    } else {
        let r = unsafe { RegDeleteValueW(hkey, name.as_ptr()) };
        // Deleting a non-existent value is fine.
        if r == ERROR_SUCCESS || r == 2 {
            Ok(())
        } else {
            Err(format!("RegDeleteValueW failed: {r}"))
        }
    };
    unsafe { RegCloseKey(hkey) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let cfg = std::env::temp_dir().join("autoactions-autostart-test.json");
        assert!(!is_enabled(&cfg));
        set_enabled(&cfg, true).unwrap();
        println!("enabled-now: {}", is_enabled(&cfg));
        set_enabled(&cfg, false).unwrap();
        assert!(!is_enabled(&cfg));
    }
}
