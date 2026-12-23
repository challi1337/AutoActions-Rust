//! HDR control via Win32 DisplayConfig directly — no HDRController.dll, no .NET.
//!
//! Reverse-engineered from the shipped `HDRController.dll` (Ghidra): all four
//! exports reduce to `GetDisplayConfigBufferSizes` + `QueryDisplayConfig`
//! (flags=2, QDC_ONLY_ACTIVE_PATHS) and `DisplayConfig{Get,Set}DeviceInfo` with
//! `DISPLAYCONFIG_DEVICE_INFO_HDR` (type 0x10, size 0x18).
//! A display's UID is the `id` of its target `DISPLAYCONFIG_MODE_INFO`.
//!
//! Behavior diffs vs the DLL, kept deliberately:
//! - DLL `SetGlobalHDRState` loops all 8 mode-info slots and sets even ones not
//!   found (zeroed struct, id 0). Here only enumerated paths are set.
//! - DLL `GetGlobalHDRState` returns the first path's state that is true.
//!   Here: any path true (same observable result).

use std::mem::size_of;
use windows_sys::Win32::Devices::Display::{
    GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_TARGET, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS,
};
use windows_sys::Win32::Foundation::{BOOL, LUID};

// windows-sys 0.59 binds DisplayConfigGetDeviceInfo with one packet argument;
// the documented API takes request + response (same struct for HDR info).
// Declare the documented signatures directly.
extern "system" {
    fn DisplayConfigGetDeviceInfo(
        request: *const DISPLAYCONFIG_DEVICE_INFO_HEADER,
        response: *mut DISPLAYCONFIG_DEVICE_INFO_HEADER,
    ) -> u32;
    fn DisplayConfigSetDeviceInfo(set: *const DISPLAYCONFIG_DEVICE_INFO_HEADER) -> u32;
}

pub const ALL_DISPLAYS_UID: u32 = u32::MAX;
const DEVICE_INFO_HDR_TYPE: i32 = 16; // DISPLAYCONFIG_DEVICE_INFO_HDR (SET_HDR_STATE)
const DEVICE_INFO_SOURCE_NAME_TYPE: i32 = 1; // DISPLAYCONFIG_DEVICE_INFO_SOURCE_NAME
const DEVICE_INFO_TARGET_NAME_TYPE: i32 = 2; // DISPLAYCONFIG_DEVICE_INFO_TARGET_NAME
const DEVICE_INFO_GET_ADVANCED_COLOR_INFO: i32 = 15; // Windows 11 24H2+
                                                     // Old type 9 is `DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO`; its bitfield
                                                     // cannot tell HDR from WCG, so it is only a fallback for pre-24H2 systems.
const DEVICE_INFO_GET_ADVANCED_COLOR_INFO_OLD: i32 = 9;

/// DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO (type 9, size 0x20). The second field is
/// one bitfield `value`: bit 0 advancedColorSupported (HDR *or* WCG), bit 1
/// advancedColorEnabled, bit 2 wideColorEnforced, bit 3 advancedColorForceDisabled.
/// (The previous code read bitsPerColorChannel as a BOOL, hence "HDR supported"
/// on every monitor.)
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DisplayConfigGetAdvancedColorInfo {
    pub header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    pub value: u32,
    pub color_encoding: u32,
    pub bits_per_color_channel: u32,
}

/// DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2 (type 15, size 0x24, Windows 11 24H2+).
/// Same bitfield, extended: bit 4 highDynamicRangeSupported, bit 5
/// highDynamicRangeUserEnabled, bit 6 wideColorSupported, bit 7
/// wideColorUserEnabled; `active_color_mode`: 0 SDR, 1 WCG, 2 HDR.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DisplayConfigGetAdvancedColorInfo2 {
    pub header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    pub value: u32,
    pub color_encoding: u32,
    pub bits_per_color_channel: u32,
    pub active_color_mode: u32,
}

/// (supported, enabled) from the old type-9 bitfield: supported means HDR or WCG.
pub fn advanced_color_1_supported_enabled(value: u32) -> (bool, bool) {
    (value & 1 != 0, value & 2 != 0)
}

/// (hdr_supported, hdr_enabled) from type 15: bit 4 is HDR-specific; enabled
/// means the target is actually running HDR (active_color_mode == 2).
pub fn advanced_color_2_supported_enabled(value: u32, active_color_mode: u32) -> (bool, bool) {
    (value & 0x10 != 0, active_color_mode == 2)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathInfo {
    pub adapter_id: Luid, // (HighPart, LowPart)
    pub source_id: u32,
    pub target_id: u32,              // == UID in AutoActions config
    pub monitor_device_path: String, // e.g. \\?\DISPLAY#...
    pub friendly_name: String,       // monitorFriendlyDeviceName, may be empty
    pub output_technology: i32,      // DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY
    pub connector_instance: u32,
    pub width: u32, // current mode, 0 if unavailable
    pub height: u32,
    pub refresh_rate: f64, // Hz, 0.0 if unavailable
    pub active: bool,      // has a live path (QDC_ONLY_ACTIVE_PATHS); false = known but idle
}

pub type Luid = (i32, u32);

fn luid_from(v: &LUID) -> Luid {
    (v.HighPart, v.LowPart)
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn query_display_config(
    flags: u32,
) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), String> {
    unsafe {
        let mut num_paths = 0u32;
        let mut num_mode_infos = 0u32;
        let rc = GetDisplayConfigBufferSizes(flags, &mut num_paths, &mut num_mode_infos);
        if rc != 0 {
            return Err(format!(
                "GetDisplayConfigBufferSizes({flags}) failed: WIN32_ERROR {rc}"
            ));
        }
        let mut paths = vec![std::mem::zeroed::<DISPLAYCONFIG_PATH_INFO>(); num_paths as usize];
        let mut modes =
            vec![std::mem::zeroed::<DISPLAYCONFIG_MODE_INFO>(); num_mode_infos as usize];
        let rc = QueryDisplayConfig(
            flags,
            &mut num_paths,
            paths.as_mut_ptr(),
            &mut num_mode_infos,
            modes.as_mut_ptr(),
            std::ptr::null_mut(),
        );
        if rc != 0 {
            return Err(format!(
                "QueryDisplayConfig({flags}) failed: WIN32_ERROR {rc}"
            ));
        }
        paths.truncate(num_paths as usize);
        modes.truncate(num_mode_infos as usize);
        Ok((paths, modes))
    }
}

/// Active paths first (full mode info), then known-but-idle targets from
/// QDC_ALL_PATHS (name only, mode 0). Idle targets with no friendly name or
/// device path (unplugged virtual connectors) are dropped. Mirrors DLL
/// `FUN_180001000` for the active set (max 8 paths there; here unbounded).
pub fn enumerate_paths() -> Result<Vec<PathInfo>, String> {
    let (paths, modes) = query_display_config(QDC_ONLY_ACTIVE_PATHS)?;
    let mut out: Vec<PathInfo> = Vec::new();
    for p in &paths {
        // The target mode entry for this path is at targetInfo.modeInfoIdx.
        let idx = unsafe { p.targetInfo.Anonymous.modeInfoIdx } as usize;
        let mode = modes
            .get(idx)
            .filter(|m| {
                m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET
                    && luid_from(&m.adapterId) == luid_from(&p.targetInfo.adapterId)
            })
            .or_else(|| {
                modes.iter().find(|m| {
                    m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET
                        && m.id == p.targetInfo.id
                        && luid_from(&m.adapterId) == luid_from(&p.targetInfo.adapterId)
                })
            });
        let Some(m) = mode else { continue };
        let sig = unsafe { m.Anonymous.targetMode.targetVideoSignalInfo };
        let refresh = if sig.vSyncFreq.Denominator != 0 {
            sig.vSyncFreq.Numerator as f64 / sig.vSyncFreq.Denominator as f64
        } else if p.targetInfo.refreshRate.Denominator != 0 {
            p.targetInfo.refreshRate.Numerator as f64 / p.targetInfo.refreshRate.Denominator as f64
        } else {
            0.0
        };
        let info = target_device_info(&p.targetInfo.adapterId, p.targetInfo.id);
        let entry = PathInfo {
            adapter_id: luid_from(&p.targetInfo.adapterId),
            source_id: p.sourceInfo.id,
            target_id: m.id,
            monitor_device_path: info.monitor_device_path,
            friendly_name: info.friendly_name,
            output_technology: info.output_technology,
            connector_instance: info.connector_instance,
            width: sig.activeSize.cx,
            height: sig.activeSize.cy,
            refresh_rate: refresh,
            active: true,
        };
        if !out
            .iter()
            .any(|e| e.target_id == entry.target_id && e.adapter_id == entry.adapter_id)
        {
            out.push(entry);
        }
    }
    // Idle targets: QDC_ALL_PATHS lists every possible source/target combo
    // (modeInfoIdx = -1); only the distinct targets carry name info.
    if let Ok((all_paths, _)) = query_display_config(QDC_ALL_PATHS) {
        for p in &all_paths {
            let adapter_id = luid_from(&p.targetInfo.adapterId);
            let target_id = p.targetInfo.id;
            if out
                .iter()
                .any(|e| e.target_id == target_id && e.adapter_id == adapter_id)
            {
                continue;
            }
            let info = target_device_info(&p.targetInfo.adapterId, target_id);
            if info.friendly_name.is_empty() && info.monitor_device_path.is_empty() {
                continue;
            }
            out.push(PathInfo {
                adapter_id,
                source_id: p.sourceInfo.id,
                target_id,
                monitor_device_path: info.monitor_device_path,
                friendly_name: info.friendly_name,
                output_technology: info.output_technology,
                connector_instance: info.connector_instance,
                width: 0,
                height: 0,
                refresh_rate: 0.0,
                active: false,
            });
        }
    }
    Ok(out)
}

#[derive(Default)]
struct TargetDeviceInfo {
    monitor_device_path: String,
    friendly_name: String,
    output_technology: i32,
    connector_instance: u32,
}

fn target_device_info(adapter: &LUID, id: u32) -> TargetDeviceInfo {
    unsafe {
        let mut name: DISPLAYCONFIG_TARGET_DEVICE_NAME = std::mem::zeroed();
        name.header.r#type = DEVICE_INFO_TARGET_NAME_TYPE;
        name.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        name.header.adapterId = *adapter;
        name.header.id = id;
        if DisplayConfigGetDeviceInfo(
            &name as *const _ as *const DISPLAYCONFIG_DEVICE_INFO_HEADER,
            &mut name as *mut _ as *mut DISPLAYCONFIG_DEVICE_INFO_HEADER,
        ) == 0
        {
            return TargetDeviceInfo {
                monitor_device_path: wide_to_string(&name.monitorDevicePath),
                friendly_name: wide_to_string(&name.monitorFriendlyDeviceName),
                output_technology: name.outputTechnology,
                connector_instance: name.connectorInstance,
            };
        }
    }
    TargetDeviceInfo::default()
}

/// DISPLAYCONFIG_SOURCE_DEVICE_NAME (type 1, size 0x54): header + GDI
/// device name for a source. `EnumDisplayDevicesW` cannot reliably map a
/// DisplayConfig target to `\\.\DISPLAYn` on this driver, so this is the
/// authoritative source -> GDI name lookup.
#[repr(C)]
struct SourceDeviceName {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    view_gdi_device_name: [u16; 32], // CCHDEVICENAME
}

/// GDI device name (`\\.\DISPLAYn`) for an adapter LUID + source id.
pub fn source_device_name(adapter: &Luid, source_id: u32) -> Option<String> {
    unsafe {
        let mut name: SourceDeviceName = std::mem::zeroed();
        name.header.r#type = DEVICE_INFO_SOURCE_NAME_TYPE;
        name.header.size = size_of::<SourceDeviceName>() as u32;
        name.header.adapterId = LUID {
            HighPart: adapter.0,
            LowPart: adapter.1,
        };
        name.header.id = source_id;
        if DisplayConfigGetDeviceInfo(
            &name as *const _ as *const DISPLAYCONFIG_DEVICE_INFO_HEADER,
            &mut name as *mut _ as *mut DISPLAYCONFIG_DEVICE_INFO_HEADER,
        ) == 0
        {
            let s = wide_to_string(&name.view_gdi_device_name);
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

/// Human-readable port type for a DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY value.
pub fn output_technology_name(tech: i32) -> &'static str {
    match tech {
        0 => "Other",
        1 => "VGA",
        2 => "Composite Video",
        3 => "Composite Sync",
        4 => "S-Video",
        5 => "HDMI",
        6 => "DVI",
        7 => "Network",
        8 => "Wireless",
        9 => "Mini HDMI",
        10 => "DisplayPort",
        11 => "DisplayPort (integrated)",
        12 => "DisplayPort (aux)",
        13 => "HDMI (ARC)",
        14 => "DVI-D",
        15 => "DVI-SL",
        16 => "DVI-TMDS",
        256 => "Internal",
        257 => "External",
        _ => "Unknown",
    }
}

/// Manufacturer + product code from a PnP device path, e.g.
/// `\\?\DISPLAY#ABC1234#...` -> ("ABC", "1234"). The raw `edidManufactureId`
/// field does not decode to these letters reliably (its packing differs from
/// the EDID PNP code), so parse the ID Windows itself derived from the EDID.
pub fn pnp_code_from_path(path: &str) -> Option<(String, String)> {
    let rest = path.split_once("DISPLAY#")?.1;
    let code = rest.split('#').next()?;
    let (manufacturer, product) = code.split_at(3);
    if manufacturer.len() == 3
        && product.len() == 4
        && product.bytes().all(|b| b.is_ascii_hexdigit())
    {
        Some((manufacturer.to_string(), product.to_string()))
    } else {
        None
    }
}

fn find_path(uid: u32) -> Result<PathInfo, String> {
    enumerate_paths()?
        .into_iter()
        .find(|p| p.target_id == uid)
        .ok_or_else(|| format!("no display path with UID {uid}"))
}

/// DISPLAYCONFIG_DEVICE_INFO_HDR (type 0x10, size 0x18) for *setting*.
/// Header (20 bytes) + union{setHdrState, getHdrState} at offset 20.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DisplayConfigDeviceInfoHdr {
    pub header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    pub set_hdr_state: BOOL,
}

fn hdr_info(path: &PathInfo) -> DisplayConfigDeviceInfoHdr {
    let mut info: DisplayConfigDeviceInfoHdr = unsafe { std::mem::zeroed() };
    info.header.r#type = DEVICE_INFO_HDR_TYPE;
    info.header.size = size_of::<DisplayConfigDeviceInfoHdr>() as u32; // 0x18
    info.header.adapterId = LUID {
        HighPart: path.adapter_id.0,
        LowPart: path.adapter_id.1,
    };
    info.header.id = path.target_id;
    info
}

/// (hdr_supported, hdr_enabled) for a UID. Prefers type 15 (HDR-specific bits);
/// falls back to the old type 9 bitfield on pre-24H2 systems, where "supported"
/// means HDR *or* WCG.
pub fn get_hdr_info(uid: u32) -> Result<(bool, bool), String> {
    let path = find_path(uid)?;
    if let Some((value, active_mode)) = query_advanced_color_2(&path) {
        return Ok(advanced_color_2_supported_enabled(value, active_mode));
    }
    let value = query_advanced_color_1(&path)
        .ok_or_else(|| format!("advanced-color query failed for UID {uid}"))?;
    Ok(advanced_color_1_supported_enabled(value))
}

fn query_advanced_color_2(path: &PathInfo) -> Option<(u32, u32)> {
    unsafe {
        let mut info: DisplayConfigGetAdvancedColorInfo2 = std::mem::zeroed();
        info.header.r#type = DEVICE_INFO_GET_ADVANCED_COLOR_INFO;
        info.header.size = size_of::<DisplayConfigGetAdvancedColorInfo2>() as u32;
        info.header.adapterId = LUID {
            HighPart: path.adapter_id.0,
            LowPart: path.adapter_id.1,
        };
        info.header.id = path.target_id;
        if DisplayConfigGetDeviceInfo(
            &info as *const _ as *const DISPLAYCONFIG_DEVICE_INFO_HEADER,
            &mut info as *mut _ as *mut DISPLAYCONFIG_DEVICE_INFO_HEADER,
        ) == 0
        {
            Some((info.value, info.active_color_mode))
        } else {
            None
        }
    }
}

fn query_advanced_color_1(path: &PathInfo) -> Option<u32> {
    unsafe {
        let mut info: DisplayConfigGetAdvancedColorInfo = std::mem::zeroed();
        info.header.r#type = DEVICE_INFO_GET_ADVANCED_COLOR_INFO_OLD;
        info.header.size = size_of::<DisplayConfigGetAdvancedColorInfo>() as u32;
        info.header.adapterId = LUID {
            HighPart: path.adapter_id.0,
            LowPart: path.adapter_id.1,
        };
        info.header.id = path.target_id;
        if DisplayConfigGetDeviceInfo(
            &info as *const _ as *const DISPLAYCONFIG_DEVICE_INFO_HEADER,
            &mut info as *mut _ as *mut DISPLAYCONFIG_DEVICE_INFO_HEADER,
        ) == 0
        {
            Some(info.value)
        } else {
            None
        }
    }
}

/// Raw advanced-color values for diagnostics (`hdr info`): type-15 result
/// (value, active_color_mode) if the OS answered, plus the old type-9 value.
#[derive(Debug)]
pub struct AdvancedColorRaw {
    pub info2: Option<(u32, u32)>,
    pub info1: Option<u32>,
}

pub fn get_hdr_info_raw(uid: u32) -> Result<AdvancedColorRaw, String> {
    let path = find_path(uid)?;
    Ok(AdvancedColorRaw {
        info2: query_advanced_color_2(&path),
        info1: query_advanced_color_1(&path),
    })
}

pub fn get_hdr(uid: u32) -> Result<bool, String> {
    Ok(get_hdr_info(uid)?.1)
}

pub fn set_hdr(uid: u32, enabled: bool) -> Result<(), String> {
    let path = find_path(uid)?;
    unsafe {
        let mut info = hdr_info(&path);
        info.set_hdr_state = if enabled { 1 } else { 0 };
        let rc = DisplayConfigSetDeviceInfo(
            &info as *const _ as *const DISPLAYCONFIG_DEVICE_INFO_HEADER,
        );
        if rc != 0 {
            return Err(format!(
                "DisplayConfigSetDeviceInfo(HDR) failed: WIN32_ERROR {rc}"
            ));
        }
    }
    Ok(())
}

pub fn get_global_hdr() -> Result<bool, String> {
    for p in enumerate_paths()? {
        if p.active && get_hdr(p.target_id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn set_global_hdr(enabled: bool) -> Result<(), String> {
    for p in enumerate_paths()? {
        if p.active {
            set_hdr(p.target_id, enabled)?;
        }
    }
    Ok(())
}

/// Set then read back until state matches (or timeout). Replaces the original's
/// unconditional `Thread.Sleep(100)` after every display section.
pub fn set_hdr_verified(uid: u32, enabled: bool, timeout_ms: u64) -> Result<(), String> {
    if uid == ALL_DISPLAYS_UID {
        set_global_hdr(enabled)?;
    } else {
        set_hdr(uid, enabled)?;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        let current = if uid == ALL_DISPLAYS_UID {
            get_global_hdr()
        } else {
            get_hdr(uid)
        };
        if current.unwrap_or(false) == enabled {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "HDR state for UID {uid} did not reach target within timeout"
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_struct_layout_matches_sdk() {
        // Type 9: header + value + colorEncoding + bitsPerColorChannel = 0x20;
        // type 15 adds activeColorMode = 0x24. Type-16 set struct is 0x18 with
        // setHdrState at offset 20.
        assert_eq!(size_of::<DisplayConfigDeviceInfoHdr>(), 0x18);
        let info: DisplayConfigDeviceInfoHdr = unsafe { std::mem::zeroed() };
        let base = &info as *const _ as usize;
        assert_eq!(&info.set_hdr_state as *const _ as usize - base, 20);
        assert_eq!(size_of::<DisplayConfigGetAdvancedColorInfo>(), 0x20);
        let info2: DisplayConfigGetAdvancedColorInfo = unsafe { std::mem::zeroed() };
        let base2 = &info2 as *const _ as usize;
        assert_eq!(&info2.value as *const _ as usize - base2, 20);
        assert_eq!(
            &info2.bits_per_color_channel as *const _ as usize - base2,
            28
        );
        assert_eq!(size_of::<DisplayConfigGetAdvancedColorInfo2>(), 0x24);
        let info3: DisplayConfigGetAdvancedColorInfo2 = unsafe { std::mem::zeroed() };
        let base3 = &info3 as *const _ as usize;
        assert_eq!(&info3.active_color_mode as *const _ as usize - base3, 32);
    }

    #[test]
    fn advanced_color_bitfields_decode_real_values() {
        // Representative bitfield values: 0x45 = wide color only (HDR
        // unsupported), 0xd7 = advanced color enabled.
        assert_eq!(advanced_color_1_supported_enabled(0x45), (true, false));
        assert_eq!(advanced_color_1_supported_enabled(0xd7), (true, true));
        assert_eq!(advanced_color_1_supported_enabled(0), (false, false));
        // Type 15: bit 4 = HDR supported; enabled iff activeColorMode == 2 (HDR).
        assert_eq!(advanced_color_2_supported_enabled(0x10, 2), (true, true));
        assert_eq!(advanced_color_2_supported_enabled(0x10, 0), (true, false));
        assert_eq!(advanced_color_2_supported_enabled(0x40, 1), (false, false)); // WCG only
        assert_eq!(advanced_color_2_supported_enabled(0x00, 0), (false, false));
    }

    #[test]
    fn pnp_code_parses_device_paths() {
        assert_eq!(
            pnp_code_from_path(r"\\?\DISPLAY#ABC1234#5&2cac16a4&0&UID1001#{guid}"),
            Some(("ABC".to_string(), "1234".to_string()))
        );
        assert_eq!(
            pnp_code_from_path(r"\\?\DISPLAY#XYZ5678#5&2cac16a4&0&UID1002#{guid}"),
            Some(("XYZ".to_string(), "5678".to_string()))
        );
        assert_eq!(pnp_code_from_path(r"\\?\DISPLAY#SHORT#x"), None);
        assert_eq!(pnp_code_from_path(r"\\?\ACPI\PNP0303\0"), None);
        assert_eq!(pnp_code_from_path(""), None);
    }

    #[test]
    fn output_technology_names() {
        assert_eq!(output_technology_name(5), "HDMI");
        assert_eq!(output_technology_name(10), "DisplayPort");
        assert_eq!(output_technology_name(999), "Unknown");
    }
}
