//! Resolution / refresh rate via EnumDisplayDevices + ChangeDisplaySettingsEx,
//! mirroring `DisplayManagerBase.ChangeDisplaySetting` (CDS_UPDATEREGISTRY).

use std::mem::size_of;
use windows_sys::Win32::Foundation::FALSE;
use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsExW, CDS_UPDATEREGISTRY,
    DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::EDD_GET_DEVICE_INTERFACE_NAME;

pub struct DisplayInfo {
    pub device_name: String, // e.g. \\.\DISPLAY1
    pub width: u32,
    pub height: u32,
    pub refresh_rate: u32,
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

/// Map a config UID (targetMode.id) to a GDI device name (\\.\DISPLAYn) via
/// monitorDevicePath <-> EDD_GET_DEVICE_INTERFACE_NAME. None if unmapped.
pub fn device_name_for_uid(uid: u32) -> Option<String> {
    let paths = crate::hdr::enumerate_paths().ok()?;
    let path = paths.iter().find(|p| p.target_id == uid)?;
    let mut idx = 0u32;
    loop {
        unsafe {
            let mut dev: DISPLAY_DEVICEW = std::mem::zeroed();
            dev.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            if EnumDisplayDevicesW(std::ptr::null(), idx, &mut dev, 0) == FALSE {
                return None;
            }
            idx += 1;
            let mut iface: DISPLAY_DEVICEW = std::mem::zeroed();
            iface.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            if EnumDisplayDevicesW(
                dev.DeviceName.as_ptr(),
                0,
                &mut iface,
                EDD_GET_DEVICE_INTERFACE_NAME,
            ) != FALSE
                && wide_to_string(&iface.DeviceString)
                    .eq_ignore_ascii_case(&path.monitor_device_path)
            {
                return Some(wide_to_string(&dev.DeviceName));
            }
        }
    }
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
