//! Default audio device switching via the undocumented PolicyConfig COM
//! interface, matching the original AudioSwitcher path
//! (`CoreAudioController.SetAsDefault`): enumerate `IMMDevice`s, find the
//! one whose id embeds the stored GUID (the original stores
//! `SystemIdToGuid(RealId)` = first GUID in the device id), then call
//! `IPolicyConfig::SetDefaultEndpoint` for Console and Multimedia roles.
//!
//! No COM crates: vtable offsets are fixed by the COM ABI. Enumeration and
//! SetDefaultEndpoint both run on the calling thread after a per-call
//! `CoInitializeEx` (actions execute on the daemon thread).

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

pub const E_RENDER: u32 = 0;
pub const E_CAPTURE: u32 = 1;
const DEVICE_STATE_ACTIVE: u32 = 0x1;

const ROLE_CONSOLE: i32 = 0;
const ROLE_MULTIMEDIA: i32 = 2;

const S_OK: i32 = 0;
const RPC_E_CHANGED_MODE: i32 = 0x80010106_u32 as i32;

type HResult = i32;
type VTable = *const usize;

fn guid_from_bytes(b: [u8; 16]) -> windows_sys::core::GUID {
    windows_sys::core::GUID {
        data1: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        data2: u16::from_le_bytes([b[4], b[5]]),
        data3: u16::from_le_bytes([b[6], b[7]]),
        data4: [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
    }
}

fn mmdevice_enumerator_clsid() -> windows_sys::core::GUID {
    // {BCDE0395-E52F-467C-8E3D-C4579291692E}
    guid_from_bytes([
        0x95, 0x03, 0xDE, 0xBC, 0x2F, 0xE5, 0x7C, 0x46, 0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69,
        0x2E,
    ])
}

fn immdevice_enumerator_iid() -> windows_sys::core::GUID {
    // {A95664D2-9614-4F35-A746-DE8DB63617E6}
    guid_from_bytes([
        0xD2, 0x64, 0x56, 0xA9, 0x14, 0x96, 0x35, 0x4F, 0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17,
        0xE6,
    ])
}

fn policy_config_clsid() -> windows_sys::core::GUID {
    // {870AF99C-171D-4F9E-AF0D-E63DF40C2BC9}
    guid_from_bytes([
        0x9C, 0xF9, 0x0A, 0x87, 0x1D, 0x17, 0x9E, 0x4F, 0xAF, 0x0D, 0xE6, 0x3D, 0xF4, 0x0C, 0x2B,
        0xC9,
    ])
}

/// PKEY_DeviceInterface_FriendlyName: fmtid {A45C254E-DF1C-4EFD-5020-67D146A850E0},
/// pid 14. This is the key the endpoint property store actually carries
/// (verified live: "Chat (Audio Interface)"); PKEY_Device_FriendlyName
/// is absent from the store.
#[repr(C)]
struct PropertyKey {
    fmtid: windows_sys::core::GUID,
    pid: u32,
}

fn pkey_device_interface_friendly_name() -> PropertyKey {
    PropertyKey {
        fmtid: guid_from_bytes([
            0x4E, 0x25, 0x5C, 0xA4, 0x1C, 0xDF, 0xFD, 0x4E, 0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8,
            0x50, 0xE0,
        ]),
        pid: 14,
    }
}

fn ipolicy_config_iid() -> windows_sys::core::GUID {
    // {F8679F50-850A-41CF-9C72-430F290290C8}
    guid_from_bytes([
        0x50, 0x9F, 0x67, 0xF8, 0x0A, 0x85, 0xCF, 0x41, 0x9C, 0x72, 0x43, 0x0F, 0x29, 0x02, 0x90,
        0xC8,
    ])
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn release(p: *mut std::ffi::c_void) {
    if p.is_null() {
        return;
    }
    // SAFETY: p is an interface pointer obtained from COM; Release is
    // vtable slot 2 on every COM interface.
    unsafe {
        let vtbl = *(p as *const VTable);
        let release_fn: extern "system" fn(*mut std::ffi::c_void) -> u32 =
            std::mem::transmute(*vtbl.add(2));
        release_fn(p);
    }
}

fn call_hr_ok(hr: HResult, what: &str) -> Result<(), String> {
    if hr >= 0 {
        Ok(())
    } else {
        Err(format!("{what} failed: HRESULT 0x{:08X}", hr as u32))
    }
}

struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, String> {
        // SAFETY: ole32 COM entry points; thread apartment init is balanced
        // by Drop when this guard owns it.
        let hr = unsafe {
            windows_sys::Win32::System::Com::CoInitializeEx(
                std::ptr::null(),
                windows_sys::Win32::System::Com::COINIT_APARTMENTTHREADED as u32,
            )
        };
        match hr {
            S_OK | windows_sys::Win32::Foundation::S_FALSE => Ok(ComGuard { uninit: true }),
            RPC_E_CHANGED_MODE => Ok(ComGuard { uninit: false }),
            _ => Err(format!(
                "CoInitializeEx failed: HRESULT 0x{:08X}",
                hr as u32
            )),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: paired with the successful CoInitializeEx above.
            unsafe { windows_sys::Win32::System::Com::CoUninitialize() };
        }
    }
}

fn co_create(
    clsid: windows_sys::core::GUID,
    iid: windows_sys::core::GUID,
) -> Result<*mut std::ffi::c_void, String> {
    // SAFETY: standard CoCreateInstance with null aggregate/unknown.
    let mut punk: *mut std::ffi::c_void = std::ptr::null_mut();
    let hr = unsafe {
        windows_sys::Win32::System::Com::CoCreateInstance(
            &clsid,
            std::ptr::null_mut(),
            windows_sys::Win32::System::Com::CLSCTX_INPROC_SERVER,
            &iid,
            &mut punk,
        )
    };
    call_hr_ok(hr, "CoCreateInstance")?;
    if punk.is_null() {
        return Err("CoCreateInstance returned null interface".into());
    }
    Ok(punk)
}

/// IMMDeviceEnumerator::EnumAudioEndpoints -> collection (caller releases).
fn enum_endpoints(
    enumerator: *mut std::ffi::c_void,
    flow: u32,
) -> Result<*mut std::ffi::c_void, String> {
    // SAFETY: slot 3, signature (this, EDataFlow, u32 stateMask, **IMMDeviceCollection).
    unsafe {
        let vtbl = *(enumerator as *const VTable);
        let f: extern "system" fn(
            *mut std::ffi::c_void,
            u32,
            u32,
            *mut *mut std::ffi::c_void,
        ) -> HResult = std::mem::transmute(*vtbl.add(3));
        let mut collection: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = f(enumerator, flow, DEVICE_STATE_ACTIVE, &mut collection);
        call_hr_ok(hr, "EnumAudioEndpoints")?;
        Ok(collection)
    }
}

fn collection_count(collection: *mut std::ffi::c_void) -> Result<u32, String> {
    // SAFETY: slot 3, signature (this, *mut u32).
    unsafe {
        let vtbl = *(collection as *const VTable);
        let f: extern "system" fn(*mut std::ffi::c_void, *mut u32) -> HResult =
            std::mem::transmute(*vtbl.add(3));
        let mut count = 0u32;
        let hr = f(collection, &mut count);
        call_hr_ok(hr, "IMMDeviceCollection::GetCount")?;
        Ok(count)
    }
}

fn collection_item(
    collection: *mut std::ffi::c_void,
    index: u32,
) -> Result<*mut std::ffi::c_void, String> {
    // SAFETY: slot 4, signature (this, u32, **IMMDevice).
    unsafe {
        let vtbl = *(collection as *const VTable);
        let f: extern "system" fn(
            *mut std::ffi::c_void,
            u32,
            *mut *mut std::ffi::c_void,
        ) -> HResult = std::mem::transmute(*vtbl.add(4));
        let mut device: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = f(collection, index, &mut device);
        call_hr_ok(hr, "IMMDeviceCollection::Item")?;
        Ok(device)
    }
}

fn device_get_id(device: *mut std::ffi::c_void) -> Result<String, String> {
    // SAFETY: slot 5, signature (this, **wchar_t); free with CoTaskMemFree.
    // Verified empirically against live hardware: slot 4 returns E_POINTER
    // here; slot 5 returns the "{...}.endpoint-id" string (GetId /
    // GetEndpointId format — identical for first-GUID matching).
    unsafe {
        let vtbl = *(device as *const VTable);
        let f: extern "system" fn(*mut std::ffi::c_void, *mut *mut u16) -> HResult =
            std::mem::transmute(*vtbl.add(5));
        let mut id: *mut u16 = std::ptr::null_mut();
        let hr = f(device, &mut id);
        if hr < 0 {
            return Err(format!(
                "IMMDevice::GetId failed: HRESULT 0x{:08X}",
                hr as u32
            ));
        }
        if id.is_null() {
            return Err("IMMDevice::GetId returned null".into());
        }
        let mut len = 0usize;
        while *id.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(id, len));
        windows_sys::Win32::System::Com::CoTaskMemFree(id as *mut std::ffi::c_void);
        Ok(s)
    }
}

/// First valid `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}` GUID embedded in a
/// device id, normalized (no braces, lowercase) — mirrors
/// `CoreAudioDevice.SystemIdToGuid` (first GUID from `ExtractGuids()`).
/// Real ids look like `{0.0.0.00000000}.{0b669e87-...}`: the leading
/// `{0.0.0.00000000}` token is not a GUID and must be skipped.
pub fn first_guid_normalized(device_id: &str) -> Option<String> {
    let mut rest = device_id;
    while let Some(start) = rest.find('{') {
        let end = rest[start..].find('}')? + start;
        let inner = &rest[start + 1..end];
        if is_guid_shape(inner) {
            return Some(inner.to_ascii_lowercase());
        }
        rest = &rest[end + 1..];
    }
    None
}

fn is_guid_shape(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, &b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

fn normalize_guid(g: &str) -> String {
    g.trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .to_ascii_lowercase()
}

/// Friendly name (e.g. "Chat (Audio Interface)") via
/// IMMDevice::OpenPropertyStore (slot 4) + IPropertyStore::GetValue
/// (slot 5), both verified live. None when unavailable.
fn device_friendly_name(device: *mut std::ffi::c_void) -> Option<String> {
    // SAFETY: slot 4, signature (this, DWORD stgmAccess, **IPropertyStore);
    // STGM_READ = 0. GetValue slot 5, signature (this, *const PROPERTYKEY,
    // *mut PROPVARIANT). PROPVARIANT is 32 bytes; VT_LPWSTR pointer sits at
    // offset 8 and is CoTaskMem-allocated.
    unsafe {
        let vtbl = *(device as *const VTable);
        let open: extern "system" fn(
            *mut std::ffi::c_void,
            u32,
            *mut *mut std::ffi::c_void,
        ) -> HResult = std::mem::transmute(*vtbl.add(4));
        let mut store: *mut std::ffi::c_void = std::ptr::null_mut();
        if open(device, 0, &mut store) < 0 || store.is_null() {
            return None;
        }
        let result = (|| -> Option<String> {
            let vtbl = *(store as *const VTable);
            let get: extern "system" fn(
                *mut std::ffi::c_void,
                *const PropertyKey,
                *mut u8,
            ) -> HResult = std::mem::transmute(*vtbl.add(5));
            let mut pv = [0u8; 32];
            let key = pkey_device_interface_friendly_name();
            if get(store, &key, pv.as_mut_ptr()) < 0 {
                return None;
            }
            if u16::from_le_bytes([pv[0], pv[1]]) != 31 {
                // Not VT_LPWSTR.
                return None;
            }
            let pwstr = std::ptr::read_unaligned(pv.as_ptr().add(8) as *const *mut u16);
            if pwstr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *pwstr.add(len) != 0 {
                len += 1;
            }
            let name = String::from_utf16_lossy(std::slice::from_raw_parts(pwstr, len));
            windows_sys::Win32::System::Com::CoTaskMemFree(pwstr as *mut std::ffi::c_void);
            Some(name)
        })();
        release(store);
        result
    }
}

struct DeviceIds(Vec<String>);

/// (id, friendly name) for every active endpoint of `flow`.
fn enumerate_devices(flow: u32) -> Result<Vec<(String, Option<String>)>, String> {
    let _com = ComGuard::init()?;
    let enumerator = co_create(mmdevice_enumerator_clsid(), immdevice_enumerator_iid())?;
    let result = (|| -> Result<Vec<(String, Option<String>)>, String> {
        let collection = enum_endpoints(enumerator, flow)?;
        let mut devices = Vec::new();
        let r = (|| -> Result<(), String> {
            let count = collection_count(collection)?;
            for i in 0..count {
                let device = collection_item(collection, i)?;
                let id_result = device_get_id(device);
                let name = device_friendly_name(device);
                release(device);
                devices.push((id_result?, name));
            }
            Ok(())
        })();
        release(collection);
        r?;
        Ok(devices)
    })();
    release(enumerator);
    result
}

fn enumerate_ids(flow: u32) -> Result<DeviceIds, String> {
    Ok(DeviceIds(
        enumerate_devices(flow)?
            .into_iter()
            .map(|(id, _)| id)
            .collect(),
    ))
}

/// Set `device_id` as default for Console + Multimedia (original
/// `SetAsDefault` semantics; Communications untouched).
fn set_default_endpoint(device_id: &str, role: i32) -> Result<(), String> {
    let policy = co_create(policy_config_clsid(), ipolicy_config_iid())?;
    let result = (|| -> Result<(), String> {
        // SAFETY: IPolicyConfig::SetDefaultEndpoint is vtable slot 13,
        // signature (this, LPCWSTR deviceId, ERole role).
        unsafe {
            let vtbl = *(policy as *const VTable);
            let f: extern "system" fn(*mut std::ffi::c_void, *const u16, i32) -> HResult =
                std::mem::transmute(*vtbl.add(13));
            let w = wide(device_id);
            let hr = f(policy, w.as_ptr(), role);
            call_hr_ok(hr, "IPolicyConfig::SetDefaultEndpoint")?;
            Ok(())
        }
    })();
    release(policy);
    result
}

/// Set the default device (playback or record) identified by the stored
/// GUID. Returns Ok with the resolved device id on success.
pub fn set_default_by_guid(stored_guid: &str, flow: u32) -> Result<String, String> {
    let target = normalize_guid(stored_guid);
    if target.is_empty() || target.chars().all(|c| c == '0') {
        return Err("empty / zero GUID".into());
    }
    let ids = enumerate_ids(flow)?;
    let Some(device_id) = ids
        .0
        .iter()
        .find(|id| first_guid_normalized(id).as_deref() == Some(target.as_str()))
        .cloned()
    else {
        return Err(format!(
            "no {} device with GUID {stored_guid}",
            if flow == E_RENDER {
                "playback"
            } else {
                "record"
            }
        ));
    };
    let _com = ComGuard::init()?;
    set_default_endpoint(&device_id, ROLE_CONSOLE)?;
    set_default_endpoint(&device_id, ROLE_MULTIMEDIA)?;
    Ok(device_id)
}

/// Id of the current default endpoint for `flow`/`role` (used by the
/// live round-trip test to restore state).
#[cfg(test)]
fn default_endpoint_id(flow: u32, role: i32) -> Result<String, String> {
    let _com = ComGuard::init()?;
    let enumerator = co_create(mmdevice_enumerator_clsid(), immdevice_enumerator_iid())?;
    // SAFETY: IMMDeviceEnumerator::GetDefaultAudioEndpoint is slot 4,
    // signature (this, EDataFlow, ERole, **IMMDevice).
    let result = unsafe {
        let vtbl = *(enumerator as *const VTable);
        let f: extern "system" fn(
            *mut std::ffi::c_void,
            u32,
            i32,
            *mut *mut std::ffi::c_void,
        ) -> HResult = std::mem::transmute(*vtbl.add(4));
        let mut device: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = f(enumerator, flow, role, &mut device);
        if hr < 0 {
            release(enumerator);
            return Err(format!(
                "GetDefaultAudioEndpoint failed: HRESULT 0x{:08X}",
                hr as u32
            ));
        }
        let r = device_get_id(device);
        release(device);
        release(enumerator);
        r
    };
    result
}

/// (GUID, friendly name, full device id) triples for `flow`, GUIDs
/// normalized like `set_default_by_guid` expects. Name is empty when the
/// property store has no friendly name. Devices without an embedded GUID
/// are skipped (they cannot be addressed by a stored GUID).
pub fn list_guids(flow: u32) -> Result<Vec<(String, String, String)>, String> {
    Ok(enumerate_devices(flow)?
        .into_iter()
        .filter_map(|(id, name)| {
            first_guid_normalized(&id).map(|g| (g, name.unwrap_or_default(), id))
        })
        .collect())
}

/// List active endpoints for `audio list` verification.
pub fn list_devices() -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for (label, flow) in [("playback", E_RENDER), ("record", E_CAPTURE)] {
        for (id, name) in enumerate_devices(flow)? {
            let guid = first_guid_normalized(&id).unwrap_or_else(|| "(no guid)".into());
            let shown = name.unwrap_or_default();
            out.push((
                label.to_string(),
                if shown.is_empty() {
                    format!("{guid}  {id}")
                } else {
                    format!("{shown}  ({guid})")
                },
            ));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live-hardware check of IPolicyConfig slot 13: flip the default
    /// playback device to a different endpoint, verify, then restore the
    /// original and verify. Runs only with `cargo test -- --ignored`.
    #[test]
    #[ignore = "flips the real default audio device (restores it after)"]
    fn set_default_roundtrip_restores_original() {
        let original = default_endpoint_id(E_RENDER, ROLE_CONSOLE).unwrap();
        let original_guid = first_guid_normalized(&original).unwrap();
        let other = enumerate_ids(E_RENDER)
            .unwrap()
            .0
            .into_iter()
            .find(|id| first_guid_normalized(id).as_deref() != Some(original_guid.as_str()))
            .expect("need a second playback device");
        let other_guid = first_guid_normalized(&other).unwrap();

        set_default_by_guid(&other_guid, E_RENDER).unwrap();
        assert_eq!(
            default_endpoint_id(E_RENDER, ROLE_CONSOLE).unwrap(),
            other,
            "default did not move to the target device"
        );

        set_default_by_guid(&original_guid, E_RENDER).unwrap();
        assert_eq!(
            default_endpoint_id(E_RENDER, ROLE_CONSOLE).unwrap(),
            original,
            "default was not restored"
        );
    }

    #[test]
    fn clsid_bytes_match_documented_guids() {
        // Guards against byte-order typos.
        // {A95664D2-9614-4F35-A746-DE8DB63617E6}
        let g = immdevice_enumerator_iid();
        assert_eq!(g.data1, 0xA95664D2);
        assert_eq!(g.data2, 0x9614);
        assert_eq!(g.data3, 0x4F35);
        assert_eq!(g.data4, [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6]);
        // {870AF99C-171D-4F9E-AF0D-E63DF40C2BC9}
        let g = policy_config_clsid();
        assert_eq!(g.data1, 0x870AF99C);
        assert_eq!(g.data2, 0x171D);
        assert_eq!(g.data3, 0x4F9E);
        assert_eq!(g.data4, [0xAF, 0x0D, 0xE6, 0x3D, 0xF4, 0x0C, 0x2B, 0xC9]);
        // {BCDE0395-E52F-467C-8E3D-C4579291692E}
        let g = mmdevice_enumerator_clsid();
        assert_eq!(g.data1, 0xBCDE0395);
        assert_eq!(g.data2, 0xE52F);
        assert_eq!(g.data3, 0x467C);
        assert_eq!(g.data4, [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E]);
    }

    #[test]
    fn extracts_first_guid() {
        let id = "{1F4E5A2C-1111-2222-3333-444455556666}|endpoint|{A0000000-0000-0000-0000-000000000001}";
        assert_eq!(
            first_guid_normalized(id).as_deref(),
            Some("1f4e5a2c-1111-2222-3333-444455556666")
        );
    }

    #[test]
    fn skips_non_guid_prefix_token() {
        // Real MMDevice id shape observed on live hardware.
        let id = "{0.0.0.00000000}.{0B669E87-6D30-4E4A-A07B-4C5A48B392BB}";
        assert_eq!(
            first_guid_normalized(id).as_deref(),
            Some("0b669e87-6d30-4e4a-a07b-4c5a48b392bb")
        );
    }

    #[test]
    fn normalize_handles_braces_and_case() {
        assert_eq!(
            normalize_guid("{ABCDEF01-2222-3333-4444-555555555555}"),
            "abcdef01-2222-3333-4444-555555555555"
        );
        assert_eq!(
            normalize_guid("ABCDEF01-2222-3333-4444-555555555555"),
            "abcdef01-2222-3333-4444-555555555555"
        );
    }

    #[test]
    fn rejects_malformed() {
        assert_eq!(first_guid_normalized("no-guid-here"), None);
        assert_eq!(first_guid_normalized("{too-short}"), None);
    }
}
