//! System tray icon owned by the daemon (native Win32, no extra deps).
//! A message-only window on a dedicated thread owns the icon. Clicking it
//! launches a separate `ui` process for config edits; closing the GUI
//! leaves the daemon running and it hot-reloads the saved config. Quit
//! closes the GUI editor too, removes the icon and exits the daemon.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::ExitProcess;
use windows_sys::Win32::UI::Shell::{
    ExtractIconExW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetCursorPos, LoadIconW, LoadImageW, PeekMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, TrackPopupMenu, TranslateMessage, HICON, HWND_MESSAGE, IDI_APPLICATION,
    IMAGE_ICON, LR_DEFAULTSIZE, MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_QUIT,
    WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_EX_NOACTIVATE,
};

const CALLBACK_MSG: u32 = WM_USER + 1;
const TRAY_ID: u32 = 1;
const ID_OPEN: usize = 1;
const ID_QUIT: usize = 2;

static CONFIG: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Prevents spawning duplicate GUI editors on rapid clicks.
static GUI_OPEN: AtomicBool = AtomicBool::new(false);
/// PID of the GUI editor launched by the tray, so Quit can close it too.
static GUI_PID: Mutex<Option<u32>> = Mutex::new(None);

/// Start the tray thread. Returns None if the icon could not be added.
pub fn start(config: PathBuf) -> Option<JoinHandle<()>> {
    if let Ok(mut guard) = CONFIG.lock() {
        *guard = Some(config);
    }
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let join = std::thread::spawn(move || unsafe { run_thread(ready_tx) });
    if ready_rx.recv().unwrap_or(false) {
        Some(join)
    } else {
        None
    }
}

pub(crate) fn launch_gui() {
    if GUI_OPEN.swap(true, Ordering::SeqCst) {
        return; // editor already open
    }
    let config = CONFIG.lock().ok().and_then(|g| g.clone());
    let Some(exe) = std::env::current_exe().ok() else {
        GUI_OPEN.store(false, Ordering::SeqCst);
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("ui");
    if let Some(cfg) = &config {
        cmd.arg("--config").arg(cfg);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id();
            if let Ok(mut guard) = GUI_PID.lock() {
                *guard = Some(pid);
            }
            // Clear the guard when the editor exits.
            std::thread::spawn(move || {
                let _ = child.wait();
                if let Ok(mut guard) = GUI_PID.lock() {
                    if *guard == Some(pid) {
                        *guard = None;
                    }
                }
                GUI_OPEN.store(false, Ordering::SeqCst);
            });
        }
        Err(_) => GUI_OPEN.store(false, Ordering::SeqCst),
    }
}

/// Close the GUI editor if one is open (it is a separate process, so
/// ExitProcess alone would leave it orphaned).
unsafe fn close_gui() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    let pid = GUI_PID.lock().ok().and_then(|mut g| g.take());
    let Some(pid) = pid else { return };
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            let _ = TerminateProcess(h, 0);
            CloseHandle(h);
        }
    }
}

/// Remove the icon and exit the daemon. Runs on the tray thread; the
/// daemon loop may be sleeping, so it must not wait for it.
unsafe fn quit_app(tray_hwnd: HWND) -> ! {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = tray_hwnd;
    nid.uID = TRAY_ID;
    Shell_NotifyIconW(NIM_DELETE, &nid);
    close_gui();
    ExitProcess(0);
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        CALLBACK_MSG => {
            let action = wparam as u32 == TRAY_ID
                && matches!(
                    lparam as u32 & 0xffff,
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONUP
                );
            if action {
                match lparam as u32 & 0xffff {
                    WM_RBUTTONUP => {
                        let _ = SetForegroundWindow(hwnd);
                        let menu = CreatePopupMenu();
                        if !menu.is_null() {
                            let open = wide("Open");
                            let quit = wide("Quit");
                            AppendMenuW(menu, MF_STRING, ID_OPEN, open.as_ptr());
                            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                            AppendMenuW(menu, MF_STRING, ID_QUIT, quit.as_ptr());
                            let mut pt = unsafe { std::mem::zeroed() };
                            GetCursorPos(&mut pt);
                            let id = TrackPopupMenu(
                                menu,
                                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
                                pt.x,
                                pt.y,
                                0,
                                hwnd,
                                std::ptr::null(),
                            ) as usize;
                            match id {
                                ID_OPEN => launch_gui(),
                                ID_QUIT => unsafe { quit_app(hwnd) },
                                _ => {}
                            }
                        }
                    }
                    _ => launch_gui(),
                }
            }
            0
        }
        WM_COMMAND => {
            match wparam & 0xffff {
                ID_OPEN => launch_gui(),
                ID_QUIT => unsafe { quit_app(hwnd) },
                _ => {}
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn msg_loop() {
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if msg.message == WM_QUIT {
                return;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Embedded icon (build.rs embeds assets/app.ico as resource id 1), with
/// fallbacks to exe icon extraction and the generic app icon.
#[expect(
    clippy::manual_dangling_ptr,
    reason = "MAKEINTRESOURCEW: resource id 1 packed into the name pointer"
)]
unsafe fn load_app_icon(hinst: windows_sys::Win32::Foundation::HINSTANCE) -> HICON {
    // MAKEINTRESOURCEW(1): resource id packed into the name pointer.
    let icon = LoadImageW(
        hinst,
        1isize as *const u16,
        IMAGE_ICON,
        0,
        0,
        LR_DEFAULTSIZE,
    );
    if !icon.is_null() {
        return icon as HICON;
    }
    if let Ok(exe) = std::env::current_exe() {
        let path = wide(&exe.to_string_lossy());
        let mut extracted: HICON = std::ptr::null_mut();
        if ExtractIconExW(path.as_ptr(), 0, std::ptr::null_mut(), &mut extracted, 1) > 0
            && !extracted.is_null()
        {
            return extracted;
        }
    }
    LoadIconW(hinst, IDI_APPLICATION)
}

unsafe fn run_thread(ready_tx: std::sync::mpsc::Sender<bool>) {
    let class_name = wide("AutoActionsTray");
    let hinst: HMODULE = GetModuleHandleW(std::ptr::null());
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst as _,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
    };
    if RegisterClassW(&wc) == 0 {
        let _ = ready_tx.send(false);
        return;
    }
    let title = wide("AutoActions");
    let hwnd = CreateWindowExW(
        WS_EX_NOACTIVATE,
        class_name.as_ptr(),
        title.as_ptr(),
        0,
        0,
        0,
        0,
        0,
        HWND_MESSAGE,
        std::ptr::null_mut(),
        hinst as _,
        std::ptr::null(),
    );
    if hwnd.is_null() {
        let _ = ready_tx.send(false);
        return;
    }
    let icon = load_app_icon(hinst as _);
    let tip = wide("AutoActions");
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = CALLBACK_MSG;
    nid.hIcon = icon;
    let n = tip.len().min(nid.szTip.len());
    nid.szTip[..n].copy_from_slice(&tip[..n]);
    if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
        DestroyWindow(hwnd);
        let _ = ready_tx.send(false);
        return;
    }
    let _ = ready_tx.send(true);
    msg_loop();
    Shell_NotifyIconW(NIM_DELETE, &nid);
    DestroyWindow(hwnd);
}
