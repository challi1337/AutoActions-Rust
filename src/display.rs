//! Resolution / refresh rate via EnumDisplayDevices + ChangeDisplaySettingsEx,
//! mirroring `DisplayManagerBase.ChangeDisplaySetting` (CDS_UPDATEREGISTRY).

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::{LazyLock, Mutex};
use windows_sys::Win32::Foundation::FALSE;
use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsExW, CDS_UPDATEREGISTRY,
    DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS,
};

pub struct DisplayInfo {
    pub device_name: String, // e.g. \\.\DISPLAY1
    pub width: u32,
    pub height: u32,
    pub refresh_rate: u32,
}

/// One driver-supported mode for a device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_rate: u32,
    pub bits_per_pel: u32,
}

static MODES_CACHE: LazyLock<Mutex<HashMap<String, Vec<DisplayMode>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// All driver-supported modes for `device_name`, cached per device.
/// Sorted largest resolution first, then highest refresh, then bpp.
pub fn enumerate_modes(device_name: &str) -> Vec<DisplayMode> {
    if let Ok(cache) = MODES_CACHE.lock() {
        if let Some(modes) = cache.get(device_name) {
            return modes.clone();
        }
    }
    let modes = enumerate_modes_uncached(device_name);
    if let Ok(mut cache) = MODES_CACHE.lock() {
        cache.insert(device_name.to_string(), modes.clone());
    }
    modes
}

fn enumerate_modes_uncached(device_name: &str) -> Vec<DisplayMode> {
    let wide: Vec<u16> = device_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut out = Vec::new();
    let mut idx = 0u32;
    while idx < 10_000 {
        unsafe {
            let mut mode: DEVMODEW = std::mem::zeroed();
            mode.dmSize = size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsExW(wide.as_ptr(), idx, &mut mode, 0) == FALSE {
                break;
            }
            if mode.dmPelsWidth > 0 && mode.dmPelsHeight > 0 {
                out.push(DisplayMode {
                    width: mode.dmPelsWidth,
                    height: mode.dmPelsHeight,
                    refresh_rate: mode.dmDisplayFrequency,
                    bits_per_pel: mode.dmBitsPerPel,
                });
            }
        }
        idx += 1;
    }
    out.sort_by(|a, b| {
        b.width
            .cmp(&a.width)
            .then(b.height.cmp(&a.height))
            .then(b.refresh_rate.cmp(&a.refresh_rate))
            .then(b.bits_per_pel.cmp(&a.bits_per_pel))
    });
    out.dedup();
    out
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn current_mode(device_name: &[u16]) -> Option<DEVMODEW> {
    unsafe {
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsExW(device_name.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode, 0)
            != FALSE
        {
            Some(mode)
        } else {
            None
        }
    }
}

pub fn list_displays() -> Vec<DisplayInfo> {
    let mut out = Vec::new();
    let mut idx = 0u32;
    loop {
        unsafe {
            let mut dev: DISPLAY_DEVICEW = std::mem::zeroed();
            dev.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            if EnumDisplayDevicesW(std::ptr::null(), idx, &mut dev, 0) == FALSE {
                break;
            }
            idx += 1;
            let name = dev.DeviceName;
            if let Some(m) = current_mode(&name) {
                out.push(DisplayInfo {
                    device_name: wide_to_string(&name),
                    width: m.dmPelsWidth,
                    height: m.dmPelsHeight,
                    refresh_rate: m.dmDisplayFrequency,
                });
            }
        }
    }
    out
}

/// Map a config UID (targetMode.id) to a GDI device name (\\.\DISPLAYn)
/// via DISPLAYCONFIG_DEVICE_INFO_SOURCE_NAME. None if unmapped.
pub fn device_name_for_uid(uid: u32) -> Option<String> {
    let paths = crate::hdr::enumerate_paths().ok()?;
    let path = paths.iter().find(|p| p.target_id == uid)?;
    if !path.active {
        return None; // idle target has no GDI device name / current mode
    }
    crate::hdr::source_device_name(&path.adapter_id, path.source_id)
}
/// Returns DISP_CHANGE_* code (0 = DISP_CHANGE_SUCCESSFUL).
pub fn set_mode(
    device_name: Option<&str>,
    width: u32,
    height: u32,
    refresh_rate: u32,
) -> Result<(), String> {
    let targets: Vec<String> = match device_name {
        Some(n) => vec![n.to_string()],
        None => list_displays().into_iter().map(|d| d.device_name).collect(),
    };
    if targets.is_empty() {
        return Err("no active displays".into());
    }
    for name in targets {
        unsafe {
            let mut mode: DEVMODEW = std::mem::zeroed();
            mode.dmSize = size_of::<DEVMODEW>() as u16;
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // Preserve existing mode fields, change only what was requested.
            if EnumDisplaySettingsExW(wide.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode, 0) != FALSE {
                if width > 0 {
                    mode.dmPelsWidth = width;
                }
                if height > 0 {
                    mode.dmPelsHeight = height;
                }
                if refresh_rate > 0 {
                    mode.dmDisplayFrequency = refresh_rate;
                }
            } else {
                mode.dmPelsWidth = width;
                mode.dmPelsHeight = height;
                mode.dmDisplayFrequency = refresh_rate;
            }
            let rc = ChangeDisplaySettingsExW(
                wide.as_ptr(),
                &mode,
                std::ptr::null_mut(),
                CDS_UPDATEREGISTRY,
                std::ptr::null_mut(),
            );
            if rc != 0 {
                return Err(format!("ChangeDisplaySettingsEx({name}) returned {rc}"));
            }
        }
    }
    Ok(())
}
