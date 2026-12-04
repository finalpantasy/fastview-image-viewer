use super::{decode, encode, Claim};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Pipes::*;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

/// The pipe handle, kept as an integer so it can move to the server thread.
pub struct Server(isize);

/// Per user and per logon session, so two desktops never share a window.
fn pipe_name(name: &str) -> Vec<u16> {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let mut session = 0;
    // SAFETY: valid out pointer.
    unsafe {
        let _ = ProcessIdToSessionId(std::process::id(), &mut session);
    }
    format!(r"\\.\pipe\{name}-{user}-{session}").encode_utf16().chain([0]).collect()
}

pub fn claim(name: &str, path: Option<&PathBuf>) -> std::io::Result<Claim> {
    let wide = pipe_name(name);
    let pipe = PCWSTR(wide.as_ptr());
    let message = encode(path);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: `wide` is NUL terminated and outlives every call; the client handle is closed.
        unsafe {
            let server = CreateNamedPipeW(
                pipe,
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                16,
                1 << 16,
                0,
                None,
            );
            if server != INVALID_HANDLE_VALUE {
                return Ok(Claim::Primary(Server(server.0 as isize)));
            }
            let open = CreateFileW(
                pipe,
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            );
            match open {
                Ok(h) => {
                    // Let the running instance come to the front.
                    let mut pid = 0;
                    if GetNamedPipeServerProcessId(h, &mut pid).is_ok() {
                        let _ = AllowSetForegroundWindow(pid);
                    }
                    let mut n = 0;
                    let mut ack = [0u8; 1];
                    let ok = WriteFile(h, Some(&message), Some(&mut n), None).is_ok()
                        && ReadFile(h, Some(&mut ack), Some(&mut n), None).is_ok()
                        && n == 1;
                    let _ = CloseHandle(h);
                    if ok {
                        return Ok(Claim::Forwarded);
                    }
                }
                // Busy with another client (or the owner just exited): wait and retry.
                Err(_) => {
                    let _ = WaitNamedPipeW(pipe, 50);
                }
            }
        }
        if Instant::now() > deadline {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "running instance did not answer"));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

impl Server {
    pub fn serve(self, mut on_open: impl FnMut(Option<PathBuf>) + Send + 'static) {
        std::thread::spawn(move || {
            let h = HANDLE(self.0 as *mut _);
            let mut buf = vec![0u8; 1 << 16];
            loop {
                // SAFETY: `h` is our pipe instance, used only by this thread.
                unsafe {
                    let connected = ConnectNamedPipe(h, None).is_ok()
                        || matches!(GetLastError(), ERROR_PIPE_CONNECTED | ERROR_NO_DATA);
                    if connected {
                        let mut n = 0;
                        if ReadFile(h, Some(&mut buf), Some(&mut n), None).is_ok() && n >= 1 {
                            let mut w = 0;
                            let _ = WriteFile(h, Some(&[1]), Some(&mut w), None);
                            let _ = FlushFileBuffers(h);
                            on_open(decode(&buf[..n as usize]));
                        }
                    } else {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    let _ = DisconnectNamedPipe(h);
                }
            }
        });
    }
}
