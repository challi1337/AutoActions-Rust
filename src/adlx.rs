//! AMD color depth via ADLX (`amdadlx64.dll`), the modern AMD driver API.
//!
//! The original only reached color depth through NVIDIA's NvAPI; the generic
//! manager threw. ADLX replaces the legacy ADL2 API (which has no color
//! depth) and exposes `IADLXDisplayColorDepth::SetValue(ADLX_COLOR_DEPTH)`
//! per display. This module loads the DLL at runtime and walks the
//! COM-style vtables directly — no crate, no link-time dependency.
//!
//! Vtable layouts are taken from the ADLX SDK headers
//! (GPUOpen-LibrariesAndSDKs/ADLX, SDK/Include): ADLXDefines.h,
//! ISystem.h, IDisplays.h, IDisplaySettings.h. Interface methods use
//! `ADLX_STD_CALL` (stdcall, identical to the C ABI on x64);
//! `ADLXInitialize` / `ADLXTerminate` / `adlx_get_proc_address` use
//! `ADLX_CDECL_CALL` (`extern "C"`).
//!
//! This machine has no AMD GPU, so the ADLX path cannot be exercised
//! locally. Everything degrades to a logged error when the DLL is absent
//! or initialization fails — never a crash, never a silent no-op.

use std::ffi::{c_char, c_void, CStr};
use std::ptr;

use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

// ADLX_RESULT: only ADLX_SUCCEEDED matters (OK, ALREADY_ENABLED,
// ALREADY_INITIALIZED). ADLX_OK = 0, ALREADY_ENABLED = 1,
// ALREADY_INITIALIZED = 2; everything else is an error.
fn succeeded(r: i32) -> bool {
    matches!(r, 0..=2)
}

// ADLX_FULL_VERSION = ADLX_MAKE_FULL_VER(2, 0, 0, 125).
const ADLX_VERSION: u64 = (2u64 << 48) | 125;

type AdlxBool = u8;
type AdlxLong = i32;

// ADLX_COLOR_DEPTH: BPC_UNKNOWN=0, BPC_6=1, BPC_8=2, BPC_10=3,
// BPC_12=4, BPC_14=5, BPC_16=6.
const BPC_6: i32 = 1;
const BPC_8: i32 = 2;
const BPC_10: i32 = 3;
const BPC_12: i32 = 4;
const BPC_14: i32 = 5;
const BPC_16: i32 = 6;

/// Map a stored `ColorDepth` value to an `ADLX_COLOR_DEPTH`.
///
/// The GUI stores `DEVMODEW` bits-per-pixel (32, 24, ...); ADLX wants
/// bits per channel. Values that are themselves valid bpc numbers
/// (6, 8, 10, 12, 14) pass through. 16 is ambiguous (16 bpp vs 16 bpc);
/// the GUI writes bpp, so 16 is read as 16 bpp -> 6 bpc.
pub fn bpc_for_config_value(v: u32) -> Option<i32> {
    Some(match v {
        6 | 16 => BPC_6,
        8 | 24 | 32 => BPC_8,
        10 | 30 => BPC_10,
        12 | 36 => BPC_12,
        14 => BPC_14,
        48 => BPC_16,
        _ => return None,
    })
}

fn bpc_label(depth: i32) -> &'static str {
    match depth {
        BPC_6 => "6 bpc",
        BPC_8 => "8 bpc",
        BPC_10 => "10 bpc",
        BPC_12 => "12 bpc",
        BPC_14 => "14 bpc",
        BPC_16 => "16 bpc",
        _ => "? bpc",
    }
}

// ---- Interface structs: single vtable pointer, as in the C headers. ----

type AcquireFn = unsafe extern "system" fn(*mut c_void) -> AdlxLong;
type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> AdlxLong;

#[repr(C)]
struct IadlxSystemVtbl {
    hybrid_graphics_type: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
    get_gpus: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
    query_interface: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> i32,
    get_displays_services:
        unsafe extern "system" fn(*mut c_void, *mut *mut IadlxDisplayServices) -> i32,
    // Remaining slots unused.
}
#[repr(C)]
struct IadlxSystem {
    vtbl: *const IadlxSystemVtbl,
}
// IADLXSystem has no Acquire/Release: owned by ADLXTerminate.

#[repr(C)]
struct IadlxDisplayServicesVtbl {
    acquire: AcquireFn,
    release: ReleaseFn,
    query_interface: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> i32,
    get_number_of_displays: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    get_displays: unsafe extern "system" fn(*mut c_void, *mut *mut IadlxDisplayList) -> i32,
    // slots 5..=13 unused (3DLUT, gamut, gamma, changed handling,
    // FreeSync, VSR, GPU scaling, scaling mode, integer scaling)
    _pad5: usize,
    _pad6: usize,
    _pad7: usize,
    _pad8: usize,
    _pad9: usize,
    _pad10: usize,
    _pad11: usize,
    _pad12: usize,
    _pad13: usize,
    get_color_depth: unsafe extern "system" fn(
        *mut c_void,
        *mut IadlxDisplay,
        *mut *mut IadlxDisplayColorDepth,
    ) -> i32,
}
#[repr(C)]
struct IadlxDisplayServices {
    vtbl: *const IadlxDisplayServicesVtbl,
}

#[repr(C)]
struct IadlxDisplayListVtbl {
    acquire: AcquireFn,
    release: ReleaseFn,
    query_interface: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> i32,
    size: unsafe extern "system" fn(*mut c_void) -> u32,
    empty: unsafe extern "system" fn(*mut c_void) -> AdlxBool,
    begin: unsafe extern "system" fn(*mut c_void) -> u32,
    end: unsafe extern "system" fn(*mut c_void) -> u32,
    at: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32,
    clear: unsafe extern "system" fn(*mut c_void) -> i32,
    remove_back: unsafe extern "system" fn(*mut c_void) -> i32,
    add_back: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    at_display_list: unsafe extern "system" fn(*mut c_void, u32, *mut *mut IadlxDisplay) -> i32,
}
#[repr(C)]
struct IadlxDisplayList {
    vtbl: *const IadlxDisplayListVtbl,
}

#[repr(C)]
struct IadlxDisplayVtbl {
    acquire: AcquireFn,
    release: ReleaseFn,
    query_interface: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> i32,
    manufacturer_id: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    display_type: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
    connector_type: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
    name: unsafe extern "system" fn(*mut c_void, *mut *const c_char) -> i32,
    edid: unsafe extern "system" fn(*mut c_void, *mut *const c_char) -> i32,
    native_resolution: unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32) -> i32,
    refresh_rate: unsafe extern "system" fn(*mut c_void, *mut f64) -> i32,
    pixel_clock: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    scan_type: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
    get_gpu: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
    unique_id: unsafe extern "system" fn(*mut c_void, *mut usize) -> i32,
}
#[repr(C)]
struct IadlxDisplay {
    vtbl: *const IadlxDisplayVtbl,
}

#[repr(C)]
struct IadlxDisplayColorDepthVtbl {
    acquire: AcquireFn,
    release: ReleaseFn,
    query_interface: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> i32,
    is_supported: unsafe extern "system" fn(*mut c_void, *mut AdlxBool) -> i32,
    get_value: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
    set_value: unsafe extern "system" fn(*mut c_void, i32) -> i32,
    is_supported_color_depth: unsafe extern "system" fn(*mut c_void, i32, *mut AdlxBool) -> i32,
    // IsSupportedBPC_6/8/10/12/14/16 (slots 7..=12) unused.
}
#[repr(C)]
struct IadlxDisplayColorDepth {
    vtbl: *const IadlxDisplayColorDepthVtbl,
}

// Simpler: release via a raw vtable pointer read.
unsafe fn release_raw(iface: *mut c_void) {
    // Every refcounted interface starts with Acquire/Release. IADLXSystem
    // is the exception and is never passed here.
    let vtbl = *(iface as *const *const usize);
    let release_fn: ReleaseFn = std::mem::transmute(*vtbl.add(1));
    release_fn(iface);
}

type AdlxGetProcAddress = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
type AdlxInitializeFn = unsafe extern "C" fn(u64, *mut *mut IadlxSystem) -> i32;
type AdlxTerminateFn = unsafe extern "C" fn() -> i32;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn cstr(s: &str) -> Vec<u8> {
    s.bytes().chain(std::iter::once(0)).collect()
}

/// Loaded ADLX DLL + `ADLXTerminate`. Drop terminates then frees.
struct AdlxSession {
    module: windows_sys::Win32::Foundation::HMODULE,
    terminate: AdlxTerminateFn,
}

impl Drop for AdlxSession {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.terminate)();
            let _ = FreeLibrary(self.module);
        }
    }
}

fn init_adlx() -> Result<(AdlxSession, *mut IadlxSystem), String> {
    unsafe {
        let dll = wide("amdadlx64.dll");
        let module = LoadLibraryW(dll.as_ptr());
        if module.is_null() {
            return Err("amdadlx64.dll not found (no AMD GPU / driver)".into());
        }
        let get_proc_name = cstr("adlx_get_proc_address");
        let Some(get_proc) = GetProcAddress(module, get_proc_name.as_ptr()) else {
            FreeLibrary(module);
            return Err("adlx_get_proc_address not exported".into());
        };
        let get_proc: AdlxGetProcAddress = std::mem::transmute(get_proc);
        let init_name = cstr("ADLXInitialize");
        let init_ptr = get_proc(module, init_name.as_ptr() as *const c_char);
        let term_name = cstr("ADLXTerminate");
        let term_ptr = get_proc(module, term_name.as_ptr() as *const c_char);
        if init_ptr.is_null() || term_ptr.is_null() {
            FreeLibrary(module);
            return Err("ADLXInitialize/ADLXTerminate not exported".into());
        }
        let initialize: AdlxInitializeFn = std::mem::transmute(init_ptr);
        let terminate: AdlxTerminateFn = std::mem::transmute(term_ptr);
        let mut system: *mut IadlxSystem = ptr::null_mut();
        let r = initialize(ADLX_VERSION, &mut system);
        if !succeeded(r) || system.is_null() {
            FreeLibrary(module);
            return Err(format!("ADLXInitialize failed (result {r})"));
        }
        Ok((AdlxSession { module, terminate }, system))
    }
}

/// Set the color depth (bits per channel) of the display with DisplayConfig
/// target UID `uid`. `value` is the stored ColorDepth (bits-per-pixel or
/// bits-per-channel; see `bpc_for_config_value`).
///
/// Matches ADLX displays to `uid` by `UniqueId` first (ADLX's id is the
/// Windows target UID on current drivers), falling back to a
/// case-insensitive friendly-name match against `hdr::enumerate_paths`.
pub fn set_color_depth(uid: u32, value: u32) -> Result<String, String> {
    let depth = bpc_for_config_value(value)
        .ok_or_else(|| format!("unsupported ColorDepth value {value}"))?;
    let (session, system) = init_adlx()?;
    let result = set_color_depth_inner(system, uid, depth);
    drop(session);
    result
}

fn set_color_depth_inner(system: *mut IadlxSystem, uid: u32, depth: i32) -> Result<String, String> {
    unsafe {
        let mut services: *mut IadlxDisplayServices = ptr::null_mut();
        let r = ((*(*system).vtbl).get_displays_services)(system as *mut c_void, &mut services);
        if !succeeded(r) || services.is_null() {
            return Err(format!("GetDisplaysServices failed (result {r})"));
        }
        let result = set_color_depth_services(services, uid, depth);
        release_raw(services as *mut c_void);
        result
    }
}

fn set_color_depth_services(
    services: *mut IadlxDisplayServices,
    uid: u32,
    depth: i32,
) -> Result<String, String> {
    unsafe {
        let mut list: *mut IadlxDisplayList = ptr::null_mut();
        let r = ((*(*services).vtbl).get_displays)(services as *mut c_void, &mut list);
        if !succeeded(r) || list.is_null() {
            return Err(format!("GetDisplays failed (result {r})"));
        }
        let result = set_color_depth_list(services, list, uid, depth);
        release_raw(list as *mut c_void);
        result
    }
}

fn set_color_depth_list(
    services: *mut IadlxDisplayServices,
    list: *mut IadlxDisplayList,
    uid: u32,
    depth: i32,
) -> Result<String, String> {
    unsafe {
        let count = ((*(*list).vtbl).size)(list as *mut c_void);
        // First pass: UniqueId == target UID. Second pass: friendly name.
        let mut by_name: Option<*mut IadlxDisplay> = None;
        let wanted_name: Option<String> = crate::hdr::enumerate_paths()
            .ok()
            .into_iter()
            .flatten()
            .find(|p| p.target_id == uid)
            .map(|p| p.friendly_name)
            .filter(|n| !n.is_empty());
        for i in 0..count {
            let mut display: *mut IadlxDisplay = ptr::null_mut();
            if !succeeded(((*(*list).vtbl).at_display_list)(
                list as *mut c_void,
                i,
                &mut display,
            )) || display.is_null()
            {
                continue;
            }
            let mut unique: usize = 0;
            let id_ok = succeeded(((*(*display).vtbl).unique_id)(
                display as *mut c_void,
                &mut unique,
            ));
            if id_ok && unique == uid as usize {
                let result = apply_color_depth(services, display, uid, depth);
                release_raw(display as *mut c_void);
                return result;
            }
            if by_name.is_none() {
                if let Some(want) = &wanted_name {
                    let mut name_ptr: *const c_char = ptr::null();
                    if succeeded(((*(*display).vtbl).name)(
                        display as *mut c_void,
                        &mut name_ptr,
                    )) && !name_ptr.is_null()
                        && CStr::from_ptr(name_ptr)
                            .to_string_lossy()
                            .eq_ignore_ascii_case(want)
                    {
                        by_name = Some(display);
                        // Keep the matched interface; release others below.
                        continue;
                    }
                }
                release_raw(display as *mut c_void);
            } else {
                release_raw(display as *mut c_void);
            }
        }
        match by_name {
            Some(display) => {
                let result = apply_color_depth(services, display, uid, depth);
                release_raw(display as *mut c_void);
                result
            }
            None => Err(format!(
                "no AMD display matches UID {uid} (tried UniqueId and friendly name {:?})",
                wanted_name
            )),
        }
    }
}

fn apply_color_depth(
    services: *mut IadlxDisplayServices,
    display: *mut IadlxDisplay,
    uid: u32,
    depth: i32,
) -> Result<String, String> {
    unsafe {
        let mut cd: *mut IadlxDisplayColorDepth = ptr::null_mut();
        let r = ((*(*services).vtbl).get_color_depth)(services as *mut c_void, display, &mut cd);
        if !succeeded(r) || cd.is_null() {
            return Err(format!("GetColorDepth failed (result {r})"));
        }
        let result = (|| -> Result<String, String> {
            let mut supported: AdlxBool = 0;
            if !succeeded(((*(*cd).vtbl).is_supported)(
                cd as *mut c_void,
                &mut supported,
            )) || supported == 0
            {
                return Err("color depth not configurable on this display".into());
            }
            let mut depth_ok: AdlxBool = 0;
            if !succeeded(((*(*cd).vtbl).is_supported_color_depth)(
                cd as *mut c_void,
                depth,
                &mut depth_ok,
            )) || depth_ok == 0
            {
                return Err(format!(
                    "{} not supported on this display",
                    bpc_label(depth)
                ));
            }
            let r = ((*(*cd).vtbl).set_value)(cd as *mut c_void, depth);
            if !succeeded(r) {
                return Err(format!(
                    "SetValue({}) failed (result {r})",
                    bpc_label(depth)
                ));
            }
            Ok(format!(
                "AMD color depth {} for UID {uid} (ADLX)",
                bpc_label(depth)
            ))
        })();
        release_raw(cd as *mut c_void);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bpc_mapping() {
        assert_eq!(bpc_for_config_value(6), Some(BPC_6));
        assert_eq!(bpc_for_config_value(16), Some(BPC_6)); // 16 bpp -> 6 bpc
        assert_eq!(bpc_for_config_value(8), Some(BPC_8));
        assert_eq!(bpc_for_config_value(24), Some(BPC_8));
        assert_eq!(bpc_for_config_value(32), Some(BPC_8));
        assert_eq!(bpc_for_config_value(10), Some(BPC_10));
        assert_eq!(bpc_for_config_value(30), Some(BPC_10));
        assert_eq!(bpc_for_config_value(12), Some(BPC_12));
        assert_eq!(bpc_for_config_value(36), Some(BPC_12));
        assert_eq!(bpc_for_config_value(14), Some(BPC_14));
        assert_eq!(bpc_for_config_value(48), Some(BPC_16));
        assert_eq!(bpc_for_config_value(0), None);
        assert_eq!(bpc_for_config_value(7), None);
        assert_eq!(bpc_for_config_value(256), None);
    }
}
