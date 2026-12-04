use crate::app::UserEvent;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT, HWND, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_DISK, FILE_TYPE_PIPE};
use windows_sys::Win32::System::Console::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Ole::CF_DIB;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, SetForegroundWindow};
use winit::event_loop::EventLoopProxy;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

const STD: [STD_HANDLE; 3] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];

/// A GUI program has no console; borrow the caller's so text shows in a terminal.
pub fn attach_console() {
    // SAFETY: plain Win32 calls without pointers.
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// When a script captures our output, the window must not hold its pipes open (the caller
/// would hang until the viewer closed). Hand off to a copy that inherits nothing.
pub fn detach() -> bool {
    if std::env::var_os("FASTVIEW_DETACHED").is_some() || std::env::var_os("FASTVIEW_EXIT_AFTER_FIRST").is_some() {
        return false;
    }
    // SAFETY: querying and flagging our own standard handles.
    unsafe {
        let handles = STD.map(|id| GetStdHandle(id));
        let redirected = handles[1..]
            .iter()
            .any(|&h| !h.is_null() && h != INVALID_HANDLE_VALUE && matches!(GetFileType(h), FILE_TYPE_PIPE | FILE_TYPE_DISK));
        if !redirected {
            return false;
        }
        for h in handles {
            if !h.is_null() && h != INVALID_HANDLE_VALUE {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    const DETACHED_PROCESS: u32 = 0x8;
    const NEW_GROUP: u32 = 0x200;
    const BREAKAWAY: u32 = 0x0100_0000;
    let spawn = |flags: u32| {
        Command::new(&exe)
            .args(std::env::args_os().skip(1))
            .env("FASTVIEW_DETACHED", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    // Leaving the caller's job keeps the window alive when a tool cleans up; not always allowed.
    match spawn(DETACHED_PROCESS | NEW_GROUP | BREAKAWAY).or_else(|_| spawn(DETACHED_PROCESS | NEW_GROUP)) {
        Ok(child) => {
            // SAFETY: passing a process id.
            unsafe { AllowSetForegroundWindow(child.id()) };
            true
        }
        Err(_) => false,
    }
}

fn hwnd(window: &Window) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
        _ => None,
    }
}

pub fn dark_title_bar(window: &Window) {
    let Some(h) = hwnd(window) else { return };
    let on: i32 = 1;
    // SAFETY: attribute value is a BOOL of the stated size.
    unsafe {
        DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, (&on as *const i32).cast(), 4);
    }
}

pub fn raise(window: &Window) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, ShowWindow, SW_RESTORE};
    if let Some(h) = hwnd(window) {
        // SAFETY: our own window. The forwarding process granted foreground rights.
        // Raw calls: winit's minimize path re-applies every window style (slow).
        unsafe {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            SetForegroundWindow(h);
        }
    }
}

pub fn install_open_handler(_proxy: EventLoopProxy<UserEvent>) {}

/// Move to the Recycle Bin; Windows warns first if the drive has none.
pub fn trash(path: &Path) -> bool {
    let from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    // SAFETY: `from` is double NUL terminated and outlives the call.
    unsafe {
        let mut op: SHFILEOPSTRUCTW = std::mem::zeroed();
        op.wFunc = FO_DELETE;
        op.pFrom = from.as_ptr();
        op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_WANTNUKEWARNING) as u16;
        SHFileOperationW(&mut op) == 0 && op.fAnyOperationsAborted == 0 && !path.exists()
    }
}

/// CF_DIB: header plus bottom-up BGRA rows, transparency flattened onto white.
pub fn copy_image(window: &Window, width: u32, height: u32, bgra: &[u8]) -> bool {
    const HEADER: usize = 40;
    let row = width as usize * 4;
    let size = HEADER + row * height as usize;
    // SAFETY: the global block is `size` bytes and filled completely before handing it over;
    // on success the clipboard owns it.
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, size);
        if mem.is_null() {
            return false;
        }
        let p = GlobalLock(mem) as *mut u8;
        if p.is_null() {
            return false;
        }
        let out = std::slice::from_raw_parts_mut(p, size);
        out.fill(0);
        out[0..4].copy_from_slice(&(HEADER as u32).to_le_bytes());
        out[4..8].copy_from_slice(&width.to_le_bytes());
        out[8..12].copy_from_slice(&height.to_le_bytes());
        out[12..14].copy_from_slice(&1u16.to_le_bytes());
        out[14..16].copy_from_slice(&32u16.to_le_bytes());
        for (dst, src) in out[HEADER..].chunks_exact_mut(row).zip(bgra.chunks_exact(row).rev()) {
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                let a = s[3] as u32;
                for i in 0..3 {
                    d[i] = ((s[i] as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
                }
                d[3] = 255;
            }
        }
        GlobalUnlock(mem);
        if OpenClipboard(hwnd(window).unwrap_or(std::ptr::null_mut())) == 0 {
            return false;
        }
        EmptyClipboard();
        let ok = !SetClipboardData(CF_DIB as u32, mem).is_null();
        CloseClipboard();
        ok
    }
}

/// Skip input-method startup (no text entry here) before the first window exists.
pub fn before_windows() {
    // SAFETY: -1 means every thread in this process.
    unsafe {
        windows_sys::Win32::UI::Input::Ime::ImmDisableIME(u32::MAX);
    }
}

/// No fade-in: the first frame should be on screen as soon as it is presented.
pub fn no_transitions(window: &Window) {
    use windows_sys::Win32::Graphics::Dwm::DWMWA_TRANSITIONS_FORCEDISABLED;
    let Some(h) = hwnd(window) else { return };
    let on: i32 = 1;
    // SAFETY: attribute value is a BOOL of the stated size.
    unsafe {
        DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED as u32, (&on as *const i32).cast(), 4);
    }
}

/// A cloaked window is shown and composited but not visible. Showing it that way lets the
/// slow part of window startup overlap with decoding, with no blank frame on screen.
/// Returns false where unsupported.
pub fn cloak(window: &Window, on: bool) -> bool {
    use windows_sys::Win32::Graphics::Dwm::DWMWA_CLOAK;
    let Some(h) = hwnd(window) else { return false };
    let value = on as i32;
    // SAFETY: attribute value is a BOOL of the stated size.
    unsafe { DwmSetWindowAttribute(h, DWMWA_CLOAK as u32, (&value as *const i32).cast(), 4) >= 0 }
}

/// Show without winit's full style re-application, which costs ~100 ms on a loaded machine.
pub fn show_fast(window: &Window) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNA};
    let Some(h) = hwnd(window) else { return false };
    // SAFETY: our own window handle.
    unsafe { ShowWindow(h, SW_SHOWNA) };
    true
}

pub fn hide(window: &Window) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    if let Some(h) = hwnd(window) {
        // SAFETY: our own window handle.
        unsafe { ShowWindow(h, SW_HIDE) };
    }
}

/// Hand idle pages back to the system; they fault back in when the window returns.
pub fn trim_memory() {
    use windows_sys::Win32::System::Threading::SetProcessWorkingSetSize;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the pseudo handle of this process; (-1, -1) means "empty the working set".
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
}

/// Empty on the normal desktop, otherwise "-<desktop name>".
pub fn desktop_suffix() -> String {
    use windows_sys::Win32::System::StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_NAME};
    let mut buf = [0u16; 128];
    // SAFETY: the buffer size is passed in bytes.
    unsafe {
        let desktop = GetThreadDesktop(windows_sys::Win32::System::Threading::GetCurrentThreadId());
        GetUserObjectInformationW(desktop as _, UOI_NAME, buf.as_mut_ptr().cast(), 256, std::ptr::null_mut());
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
    match String::from_utf16_lossy(&buf[..n]).as_str() {
        "" | "Default" => String::new(),
        other => format!("-{other}"),
    }
}
