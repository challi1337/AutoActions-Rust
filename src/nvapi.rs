//! NVIDIA color depth via NvAPI (`nvapi64.dll`), the API the original
//! `DisplayManagerNvidia` used.
//!
//! NvAPI exports a single entry point, `NvAPI_QueryInterface`, which
//! hands out function pointers by numeric ID. This module loads the DLL
//! at runtime and resolves only the functions it needs — no crate, no
//! link-time dependency, no bundled driver files. `NvAPI_Initialize` /
//! `NvAPI_Unload` are reference-counted; every session here balances
//! them, and `Drop` frees the DLL if anything panics midway.
//!
//! Color depth is `NvAPI_Disp_ColorControl` with `NV_COLOR_DATA_V5`
//! (V2 has no depth fields; V3/V4 have bpc but no desktop depth). The
//! `displayId` argument is NOT the DisplayConfig target UID (verified
//! live: UIDs draw `NVAPI_NO_PERMISSION`); it is resolved from the
//! path's `(adapterId, targetId)` pair with
//! `NvAPI_Disp_GetDisplayIdsFromTarget`. Everything degrades to a
//! logged error when the DLL is absent, the driver is too old, or the
//! UID is unknown.
//!
//! Structure/enum facts from NVIDIA's nvapi.h (NV_COLOR_DATA_V5,
//! NV_BPC, NV_DESKTOP_COLOR_DEPTH, NV_COLOR_CMD) and the NvAPI
//! sample `DisplayColorControl/NVHelper.cpp`; QueryInterface IDs from
//! the public nvapi-rs bindings (IDs are immutable by design).

use std::ffi::c_void;
#[cfg(test)]
use std::ptr;

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

// NvAPI_Status: 0 = NVAPI_OK. The rest are negative; only the few we
// might surface by name are spelled out.
const NVAPI_OK: i32 = 0;

fn status_name(status: i32) -> String {
    match status {
        NVAPI_OK => "OK".into(),
        -1 => "NVAPI_ERROR".into(),
        -2 => "NVAPI_INVALID_ARGUMENT".into(),
        -3 => "NVAPI_HANDLE_INVALID".into(),
        -5 => "NVAPI_NO_PERMISSION".into(),
        other => format!("status {other}"),
    }
}

// QueryInterface IDs. NvAPI_Initialize / NvAPI_Unload /
// NvAPI_EnumPhysicalGPUs / NvAPI_Disp_ColorControl /
// NvAPI_GPU_Get*DisplayIds from the public nvapi-rs bindings
// (sys/src/nvid.rs); NvAPI_Disp_GetDisplayIdsFromTarget from
// NVIDIA/nvapi nvapi_interface.h (both sources agree on the shared
// IDs). IDs are immutable by design.
const ID_INITIALIZE: u32 = 0x0150_e828;
const ID_UNLOAD: u32 = 0xd22b_dd7e;
const ID_ENUM_PHYSICAL_GPUS: u32 = 0xe5ac_921f;
const ID_DISP_COLOR_CONTROL: u32 = 0x92f9_d80d;
const ID_GPU_GET_CONNECTED_DISPLAY_IDS: u32 = 0x0078_dba2;
const ID_GPU_GET_ALL_DISPLAY_IDS: u32 = 0x7852_10a2;
const ID_DISP_GET_DISPLAY_IDS_FROM_TARGET: u32 = 0xe7e5_f89e;

// NV_COLOR_CMD
const CMD_GET: u8 = 1;
const CMD_SET: u8 = 2;

// NV_BPC
const NV_BPC_6: i32 = 1;
const NV_BPC_8: i32 = 2;
const NV_BPC_10: i32 = 3;
const NV_BPC_12: i32 = 4;
const NV_BPC_16: i32 = 5;
// 14 bpc is not representable via NvAPI (no NV_BPC_14).

// NV_DESKTOP_COLOR_DEPTH
const DEPTH_DEFAULT: i32 = 0x0;
const DEPTH_8BPC: i32 = 0x1;
const DEPTH_10BPC: i32 = 0x2;
const DEPTH_16BPC_FLOAT: i32 = 0x3;

// NV_COLOR_FORMAT / NV_COLOR_COLORIMETRY / NV_DYNAMIC_RANGE /
// NV_COLOR_SELECTION_POLICY values used by the NVIDIA sample's SET.
const COLOR_FORMAT_DEFAULT: u8 = 0xFE;
const COLORIMETRY_DEFAULT: u8 = 0xFE;
const DYNAMIC_RANGE_AUTO: u8 = 0xFF;
const SELECTION_POLICY_USER: i32 = 0;

// MAKE_NVAPI_VERSION(type, ver) = sizeof(type) | (ver << 16).
// NV_COLOR_DATA_V5 is 24 bytes, version 5.
const COLOR_DATA_VER5: u32 = 24 | (5 << 16);
// NV_TARGET_INFO_DATA_V1 is 548 bytes (4 + 8 + 4 + 128*4 + 4 + 16),
// version 1. NVAPI_MAX_DISPLAYS = 32 physical GPUs * 4 heads = 128.
const TARGET_INFO_VER1: u32 = 548 | (1 << 16);
// NV_GPU_DISPLAYIDS is 16 bytes; VER2 carries version number 3.
// (Probe-test only; production color depth does not enumerate ids.)
#[cfg(test)]
const DISPLAYIDS_VER2: u32 = 16 | (3 << 16);
#[cfg(test)]
const DISPLAYIDS_VER1: u32 = 16 | (1 << 16);

type QueryInterfaceFn = unsafe extern "system" fn(u32) -> *mut c_void;
type InitializeFn = unsafe extern "system" fn() -> i32;
type UnloadFn = unsafe extern "system" fn() -> i32;
type EnumPhysicalGpusFn = unsafe extern "system" fn(*mut *mut c_void, *mut u32) -> i32;
type DispColorControlFn = unsafe extern "system" fn(u32, *mut NvColorData) -> i32;
type GetDisplayIdsFn =
    unsafe extern "system" fn(*mut c_void, *mut NvGpuDisplayIds, *mut u32) -> i32;
type GetConnectedDisplayIdsFn =
    unsafe extern "system" fn(*mut c_void, *mut NvGpuDisplayIds, *mut u32, u32) -> i32;
type GetDisplayIdsFromTargetFn = unsafe extern "system" fn(*mut NvTargetInfoData) -> i32;

/// `NV_COLOR_DATA_V5` (`#pragma pack(push, 8)`). The nested `data`
/// struct is flattened here; `#[repr(C)]` inserts the same padding
/// the C compiler does before the first i32 field.
#[repr(C)]
#[derive(Clone, Copy)]
struct NvColorData {
    version: u32,
    size: u16,
    cmd: u8,
    color_format: u8,
    colorimetry: u8,
    dynamic_range: u8,
    bpc: i32,
    color_selection_policy: i32,
    depth: i32,
}

/// One element of the array `NvAPI_GPU_GetAllDisplayIds` /
/// `NvAPI_GPU_GetConnectedDisplayIds` fill. Despite the name, each
/// element holds a single `displayId`.
#[repr(C)]
#[derive(Clone, Copy)]
struct NvGpuDisplayIds {
    version: u32,
    connector_type: i32,
    display_id: u32,
    flags: u32,
}

/// `NV_TARGET_INFO_DATA_V1`: `(adapterId, targetId)` in, matching
/// `displayId`s out. `LUID` is `{ LowPart: DWORD, HighPart: LONG }`,
/// the same order as `hdr::Luid`'s `(HighPart, LowPart)` tuple.
#[repr(C)]
#[derive(Clone, Copy)]
struct NvTargetInfoData {
    version: u32,
    adapter_id_low: u32,
    adapter_id_high: i32,
    target_id: u32,
    display_id: [u32; 128],
    display_id_count: u32,
    reserved: [u32; 4],
}

struct Fns {
    initialize: InitializeFn,
    // Probe-test only (displayId <-> UID verification); production
    // color depth only needs initialize + disp_color_control +
    // get_display_ids_from_target.
    #[cfg_attr(not(test), allow(dead_code))]
    enum_physical_gpus: EnumPhysicalGpusFn,
    disp_color_control: DispColorControlFn,
    #[cfg_attr(not(test), allow(dead_code))]
    get_connected_display_ids: GetConnectedDisplayIdsFn,
    #[cfg_attr(not(test), allow(dead_code))]
    get_all_display_ids: GetDisplayIdsFn,
    get_display_ids_from_target: GetDisplayIdsFromTargetFn,
}

/// Loaded `nvapi64.dll` + `NvAPI_Unload`. Drop unloads then frees.
struct NvApiSession {
    module: HMODULE,
    unload: UnloadFn,
}

impl Drop for NvApiSession {
    fn drop(&mut self) {
        unsafe {
            (self.unload)();
            FreeLibrary(self.module);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn cstr(s: &str) -> Vec<u8> {
    s.bytes().chain(std::iter::once(0)).collect()
}

fn load_nvapi() -> Result<(NvApiSession, Fns), String> {
    unsafe {
        let dll = wide("nvapi64.dll");
        let module = LoadLibraryW(dll.as_ptr());
        if module.is_null() {
            return Err("nvapi64.dll not found (no NVIDIA GPU / driver)".into());
        }
        // Export name is lowercase in the shipped DLL; GetProcAddress
        // is case-sensitive.
        let name = cstr("nvapi_QueryInterface");
        let Some(raw) = GetProcAddress(module, name.as_ptr()) else {
            FreeLibrary(module);
            return Err("nvapi_QueryInterface not exported".into());
        };
        let query: QueryInterfaceFn = std::mem::transmute::<_, QueryInterfaceFn>(raw);
        let resolve = |id: u32, what: &str| -> Result<*mut c_void, String> {
            let ptr = query(id);
            if ptr.is_null() {
                Err(format!(
                    "NvAPI_QueryInterface({what} {id:#010x}) returned null"
                ))
            } else {
                Ok(ptr)
            }
        };
        let (
            initialize,
            unload,
            enum_physical_gpus,
            disp_color_control,
            connected,
            all,
            from_target,
        ) = match (
            resolve(ID_INITIALIZE, "NvAPI_Initialize"),
            resolve(ID_UNLOAD, "NvAPI_Unload"),
            resolve(ID_ENUM_PHYSICAL_GPUS, "NvAPI_EnumPhysicalGPUs"),
            resolve(ID_DISP_COLOR_CONTROL, "NvAPI_Disp_ColorControl"),
            resolve(
                ID_GPU_GET_CONNECTED_DISPLAY_IDS,
                "NvAPI_GPU_GetConnectedDisplayIds",
            ),
            resolve(ID_GPU_GET_ALL_DISPLAY_IDS, "NvAPI_GPU_GetAllDisplayIds"),
            resolve(
                ID_DISP_GET_DISPLAY_IDS_FROM_TARGET,
                "NvAPI_Disp_GetDisplayIdsFromTarget",
            ),
        ) {
            (Ok(a), Ok(b), Ok(c), Ok(d), Ok(e), Ok(f), Ok(g)) => (a, b, c, d, e, f, g),
            (Err(e), _, _, _, _, _, _)
            | (_, Err(e), _, _, _, _, _)
            | (_, _, Err(e), _, _, _, _)
            | (_, _, _, Err(e), _, _, _)
            | (_, _, _, _, Err(e), _, _)
            | (_, _, _, _, _, Err(e), _)
            | (_, _, _, _, _, _, Err(e)) => {
                FreeLibrary(module);
                return Err(e);
            }
        };
        let session = NvApiSession {
            module,
            unload: std::mem::transmute::<*mut c_void, UnloadFn>(unload),
        };
        let fns = Fns {
            initialize: std::mem::transmute::<*mut c_void, InitializeFn>(initialize),
            enum_physical_gpus: std::mem::transmute::<*mut c_void, EnumPhysicalGpusFn>(
                enum_physical_gpus,
            ),
            disp_color_control: std::mem::transmute::<*mut c_void, DispColorControlFn>(
                disp_color_control,
            ),
            get_connected_display_ids: std::mem::transmute::<*mut c_void, GetConnectedDisplayIdsFn>(
                connected,
            ),
            get_all_display_ids: std::mem::transmute::<*mut c_void, GetDisplayIdsFn>(all),
            get_display_ids_from_target: std::mem::transmute::<
                *mut c_void,
                GetDisplayIdsFromTargetFn,
            >(from_target),
        };
        let status = (fns.initialize)();
        if status != NVAPI_OK {
            return Err(format!("NvAPI_Initialize failed ({})", status_name(status)));
        }
        Ok((session, fns))
    }
}

fn bpc_label(bpc: i32) -> &'static str {
    match bpc {
        NV_BPC_6 => "6-bit",
        NV_BPC_8 => "8-bit",
        NV_BPC_10 => "10-bit",
        NV_BPC_12 => "12-bit",
        NV_BPC_16 => "16-bit",
        _ => "?-bit",
    }
}

/// Map a stored `ColorDepth` value to `(NV_BPC, NV_DESKTOP_COLOR_DEPTH)`.
///
/// The GUI stores bits per channel (6, 8, 10, 12, 14, 16). Legacy
/// values written by the old bits-per-pixel dropdown (32, 24, 30, 36,
/// 48, and ambiguous 16) are read the same way `adlx::bpc_for_config_value`
/// reads them. 14 bpc has no NvAPI enum and returns `None`.
pub fn bpc_for_config_value(v: u32) -> Option<(i32, i32)> {
    Some(match v {
        6 | 16 => (NV_BPC_6, DEPTH_DEFAULT),
        8 | 24 | 32 => (NV_BPC_8, DEPTH_8BPC),
        10 | 30 => (NV_BPC_10, DEPTH_10BPC),
        12 | 36 => (NV_BPC_12, DEPTH_DEFAULT),
        48 => (NV_BPC_16, DEPTH_16BPC_FLOAT),
        _ => return None,
    })
}

fn make_color_data(cmd: u8, bpc: i32, depth: i32) -> NvColorData {
    NvColorData {
        version: COLOR_DATA_VER5,
        size: std::mem::size_of::<NvColorData>() as u16,
        cmd,
        color_format: COLOR_FORMAT_DEFAULT,
        colorimetry: COLORIMETRY_DEFAULT,
        dynamic_range: DYNAMIC_RANGE_AUTO,
        bpc,
        color_selection_policy: SELECTION_POLICY_USER,
        depth,
    }
}

fn color_control(fns: &Fns, display_id: u32, data: &mut NvColorData) -> Result<(), String> {
    let status = unsafe { (fns.disp_color_control)(display_id, data) };
    if status != NVAPI_OK {
        return Err(format!(
            "NvAPI_Disp_ColorControl(cmd {}) for displayId {display_id} failed ({})",
            data.cmd,
            status_name(status)
        ));
    }
    Ok(())
}

/// Resolve the NvAPI `displayId` for the display with DisplayConfig
/// target UID `uid`, via its `(adapterId, targetId)` pair from
/// `hdr::enumerate_paths`. Returns the first `displayId` the driver
/// reports (exactly one unless the target is a Mosaic/Surround grid).
fn resolve_display_id(fns: &Fns, uid: u32) -> Result<u32, String> {
    let path = crate::hdr::enumerate_paths()?
        .into_iter()
        .find(|p| p.target_id == uid)
        .ok_or_else(|| format!("UID {uid} not found in DisplayConfig paths"))?;
    let mut info = NvTargetInfoData {
        version: TARGET_INFO_VER1,
        adapter_id_low: path.adapter_id.1,
        adapter_id_high: path.adapter_id.0,
        target_id: path.target_id,
        display_id: [0; 128],
        display_id_count: 0,
        reserved: [0; 4],
    };
    let status = unsafe { (fns.get_display_ids_from_target)(&mut info) };
    if status != NVAPI_OK {
        return Err(format!(
            "NvAPI_Disp_GetDisplayIdsFromTarget(adapter {:#x}/{:#x}, target {uid}) failed ({})",
            path.adapter_id.0,
            path.adapter_id.1,
            status_name(status)
        ));
    }
    if info.display_id_count == 0 {
        return Err(format!(
            "NvAPI_Disp_GetDisplayIdsFromTarget returned no displayId for UID {uid}"
        ));
    }
    Ok(info.display_id[0])
}

/// Set the color depth (bits per channel) of the display with
/// DisplayConfig target UID `uid`, then GET-verify the result.
/// `value` is the stored ColorDepth (bits per channel, or a legacy
/// bits-per-pixel value; see `bpc_for_config_value`).
pub fn set_color_depth(uid: u32, value: u32) -> Result<String, String> {
    let (bpc, depth) = bpc_for_config_value(value)
        .ok_or_else(|| format!("unsupported ColorDepth value {value}"))?;
    let (_session, fns) = load_nvapi()?;
    let display_id = resolve_display_id(&fns, uid)?;
    let mut set = make_color_data(CMD_SET, bpc, depth);
    color_control(&fns, display_id, &mut set)?;
    // SET returned OK; verify by reading back. A failed or mismatched
    // read-back is an error the caller can surface (and fall back on),
    // but a read-back that cannot be performed at all leaves the SET
    // itself as the driver's confirmation.
    let mut get = make_color_data(CMD_GET, 0, DEPTH_DEFAULT);
    match color_control(&fns, display_id, &mut get) {
        Ok(()) => {
            if get.bpc != bpc {
                return Err(format!(
                    "ColorDepth for UID {uid}: set {} but read back {}",
                    bpc_label(bpc),
                    bpc_label(get.bpc)
                ));
            }
            Ok(format!(
                "ColorDepth: UID {uid} -> {} (NvAPI)",
                bpc_label(bpc)
            ))
        }
        Err(_) => Ok(format!(
            "ColorDepth: UID {uid} -> {} (NvAPI, read-back unavailable)",
            bpc_label(bpc)
        )),
    }
}

/// Enumerate `(displayId, connected)` for every physical GPU.
/// `connected` distinguishes `GetConnectedDisplayIds` hits from the
/// `GetAllDisplayIds`-only remainder. Used by the probe test.
#[cfg(test)]
fn enumerate_display_ids(fns: &Fns) -> Vec<(u32, bool)> {
    // Sample pattern: valid array, count = 0 first; the driver fills
    // both. (A NULL array here draws NVAPI_NO_PERMISSION.)
    let mut handles: Vec<*mut c_void> = vec![ptr::null_mut(); 8];
    let mut count: u32 = 0;
    let status = unsafe { (fns.enum_physical_gpus)(handles.as_mut_ptr(), &mut count) };
    println!("EnumPhysicalGPUs -> {} count={count}", status_name(status));
    if status != NVAPI_OK || count == 0 {
        return Vec::new();
    }
    if (count as usize) > handles.len() {
        handles.resize(count as usize, ptr::null_mut());
    }
    let status = unsafe { (fns.enum_physical_gpus)(handles.as_mut_ptr(), &mut count) };
    println!(
        "EnumPhysicalGPUs(fill) -> {} count={count}",
        status_name(status)
    );
    if status != NVAPI_OK {
        return Vec::new();
    }
    let mut found: Vec<(u32, bool)> = Vec::new();
    for handle in handles.iter().take(count as usize) {
        let all = ids_via(*handle, |gpu, ids, n| unsafe {
            (fns.get_all_display_ids)(gpu, ids, n)
        });
        let connected = ids_via(*handle, |gpu, ids, n| unsafe {
            (fns.get_connected_display_ids)(gpu, ids, n, 0)
        });
        for id in all {
            found.push((id, connected.contains(&id)));
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// Two-call enumeration: NULL array first for the count, then fill.
/// Retries with the VER1 version number if the driver rejects VER2.
#[cfg(test)]
fn ids_via(
    gpu: *mut c_void,
    call: impl Fn(*mut c_void, *mut NvGpuDisplayIds, *mut u32) -> i32,
) -> Vec<u32> {
    let mut count: u32 = 0;
    let probe_status = call(gpu, ptr::null_mut(), &mut count);
    println!(
        "  ids probe (NULL) -> {} count={count}",
        status_name(probe_status)
    );
    if probe_status != NVAPI_OK || count == 0 {
        return Vec::new();
    }
    let mut ids = vec![
        NvGpuDisplayIds {
            version: DISPLAYIDS_VER2,
            connector_type: 0,
            display_id: 0,
            flags: 0,
        };
        count as usize
    ];
    let fill_status = call(gpu, ids.as_mut_ptr(), &mut count);
    println!(
        "  ids fill (VER2) -> {} count={count}",
        status_name(fill_status)
    );
    if fill_status != NVAPI_OK {
        for id in &mut ids {
            id.version = DISPLAYIDS_VER1;
        }
        let retry_status = call(gpu, ids.as_mut_ptr(), &mut count);
        println!(
            "  ids fill (VER1 retry) -> {} count={count}",
            status_name(retry_status)
        );
        if retry_status != NVAPI_OK {
            return Vec::new();
        }
    }
    ids[..count as usize].iter().map(|d| d.display_id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_data_layout_is_v5() {
        assert_eq!(std::mem::size_of::<NvColorData>(), 24);
        assert_eq!(COLOR_DATA_VER5, 0x0005_0018);
        assert_eq!(std::mem::size_of::<NvGpuDisplayIds>(), 16);
        assert_eq!(DISPLAYIDS_VER2, 0x0003_0010);
        assert_eq!(std::mem::size_of::<NvTargetInfoData>(), 548);
        assert_eq!(TARGET_INFO_VER1, 0x0001_0224);
    }

    #[test]
    fn bpc_mapping() {
        assert_eq!(bpc_for_config_value(6), Some((NV_BPC_6, DEPTH_DEFAULT)));
        assert_eq!(bpc_for_config_value(8), Some((NV_BPC_8, DEPTH_8BPC)));
        assert_eq!(bpc_for_config_value(10), Some((NV_BPC_10, DEPTH_10BPC)));
        assert_eq!(bpc_for_config_value(12), Some((NV_BPC_12, DEPTH_DEFAULT)));
        assert_eq!(
            bpc_for_config_value(16),
            Some((NV_BPC_6, DEPTH_DEFAULT)),
            "16 is legacy bits-per-pixel, read as 6 bpc"
        );
        assert_eq!(
            bpc_for_config_value(48),
            Some((NV_BPC_16, DEPTH_16BPC_FLOAT))
        );
        assert_eq!(bpc_for_config_value(14), None, "NvAPI has no 14 bpc");
        assert_eq!(bpc_for_config_value(32), Some((NV_BPC_8, DEPTH_8BPC)));
        assert_eq!(bpc_for_config_value(0), None);
        assert_eq!(bpc_for_config_value(256), None);
    }

    /// Read-only probe: verify the UID -> displayId mapping via
    /// `NvAPI_Disp_GetDisplayIdsFromTarget`, then GET the resolved
    /// displayId. Also prints every raw NvAPI displayId with its
    /// connected flag and current NV_COLOR_DATA, next to
    /// `hdr::enumerate_paths` UIDs. Never SETs anything. Run with:
    ///   cargo test --bin autoactions nvapi_probe -- --ignored --nocapture
    #[test]
    #[ignore = "live probe: needs an NVIDIA GPU, only reads"]
    fn nvapi_probe() {
        let (_session, fns) = load_nvapi().expect("load_nvapi");
        let ids = enumerate_display_ids(&fns);
        println!("NvAPI displayIds: {ids:?}");
        for (id, connected) in &ids {
            let mut get = make_color_data(CMD_GET, 0, DEPTH_DEFAULT);
            match color_control(&fns, *id, &mut get) {
                Ok(()) => println!(
                    "  displayId {id} connected={connected}: cmd={} bpc={} policy={} depth={} fmt={} col={} range={}",
                    get.cmd, get.bpc, get.color_selection_policy, get.depth,
                    get.color_format, get.colorimetry, get.dynamic_range
                ),
                Err(e) => println!("  displayId {id} connected={connected}: GET failed: {e}"),
            }
        }
        for p in crate::hdr::enumerate_paths().unwrap_or_default() {
            println!(
                "  DisplayConfig UID {} active={} name={:?} path={:?}",
                p.target_id, p.active, p.friendly_name, p.monitor_device_path
            );
            match resolve_display_id(&fns, p.target_id) {
                Ok(display_id) => {
                    println!(
                        "    resolved displayId {display_id} (in enum: {})",
                        ids.iter().any(|(id, _)| *id == display_id)
                    );
                    let mut get = make_color_data(CMD_GET, 0, DEPTH_DEFAULT);
                    match color_control(&fns, display_id, &mut get) {
                        Ok(()) => println!(
                            "    GET by resolved displayId: bpc={} policy={} depth={}",
                            get.bpc, get.color_selection_policy, get.depth
                        ),
                        Err(e) => println!("    GET by resolved displayId failed: {e}"),
                    }
                }
                Err(e) => println!("    resolve_display_id failed: {e}"),
            }
        }
    }
}
