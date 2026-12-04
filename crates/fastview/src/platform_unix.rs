use crate::app::UserEvent;
use std::io::IsTerminal;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use winit::event_loop::EventLoopProxy;
use winit::window::Window;

pub fn attach_console() {}

pub fn dark_title_bar(_window: &Window) {}

pub fn raise(window: &Window) {
    window.set_minimized(false);
    window.focus_window();
}

/// Run the window in a background copy when started from a shell. Not when launched by
/// launchd (Finder), where macOS delivers the file to this very process.
pub fn detach() -> bool {
    if std::env::var_os("FASTVIEW_DETACHED").is_some()
        || std::env::var_os("FASTVIEW_EXIT_AFTER_FIRST").is_some()
        || std::os::unix::process::parent_id() == 1
    {
        return false;
    }
    let from_shell = std::io::stdout().is_terminal() || std::io::stderr().is_terminal() || std::env::var_os("SHELL").is_some();
    if !from_shell {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env("FASTVIEW_DETACHED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .is_ok()
}

pub fn trash(path: &Path) -> bool {
    trash::delete(path).is_ok()
}

pub fn copy_image(_window: &Window, width: u32, height: u32, bgra: &[u8]) -> bool {
    // The clipboard owner must stay alive on X11/Wayland for pasting to work.
    static CLIPBOARD: OnceLock<Option<Mutex<arboard::Clipboard>>> = OnceLock::new();
    let Some(clipboard) = CLIPBOARD.get_or_init(|| arboard::Clipboard::new().ok().map(Mutex::new)) else {
        return false;
    };
    let rgba: Vec<u8> = bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
    let data = arboard::ImageData { width: width as usize, height: height as usize, bytes: rgba.into() };
    clipboard.lock().is_ok_and(|mut c| c.set_image(data).is_ok())
}

#[cfg(not(target_os = "macos"))]
pub fn install_open_handler(_proxy: EventLoopProxy<UserEvent>) {}

#[cfg(target_os = "macos")]
pub fn install_open_handler(proxy: EventLoopProxy<UserEvent>) {
    mac::install(proxy)
}

/// Finder and `open` deliver files as Apple events, not command line arguments.
#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::{declare_class, msg_send_id, mutability, ClassType, DeclaredClass};
    use objc2_app_kit::{NSApplication, NSApplicationDelegate};
    use objc2_foundation::{MainThreadMarker, NSArray, NSObject, NSObjectProtocol, NSURL};

    static PROXY: OnceLock<Mutex<EventLoopProxy<UserEvent>>> = OnceLock::new();

    declare_class!(
        struct AppDelegate;

        unsafe impl ClassType for AppDelegate {
            type Super = NSObject;
            type Mutability = mutability::MainThreadOnly;
            const NAME: &'static str = "FastviewAppDelegate";
        }

        impl DeclaredClass for AppDelegate {}

        unsafe impl NSObjectProtocol for AppDelegate {}

        unsafe impl NSApplicationDelegate for AppDelegate {
            #[method(application:openURLs:)]
            fn application_open_urls(&self, _application: &NSApplication, urls: &NSArray<NSURL>) {
                // SAFETY: AppKit passes a valid array on the main thread.
                let path = urls.iter().find_map(|u| unsafe { u.path() }).map(|s| s.to_string());
                if let (Some(path), Some(proxy)) = (path, PROXY.get()) {
                    if let Ok(proxy) = proxy.lock() {
                        let _ = proxy.send_event(UserEvent::Open(Some(path.into())));
                    }
                }
            }
        }
    );

    pub fn install(proxy: EventLoopProxy<UserEvent>) {
        let _ = PROXY.set(Mutex::new(proxy));
        let Some(mtm) = MainThreadMarker::new() else { return };
        // SAFETY: plain NSObject init.
        let delegate: Retained<AppDelegate> = unsafe { msg_send_id![super(mtm.alloc().set_ivars(())), init] };
        NSApplication::sharedApplication(mtm).setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // NSApplication holds the delegate weakly.
        std::mem::forget(delegate);
    }
}

pub fn before_windows() {}

pub fn no_transitions(_window: &Window) {}

pub fn cloak(_window: &Window, _on: bool) -> bool {
    false
}

pub fn show_fast(_window: &Window) -> bool {
    false
}

pub fn hide(window: &Window) {
    window.set_visible(false);
}

pub fn trim_memory() {}

pub fn desktop_suffix() -> String {
    String::new()
}
