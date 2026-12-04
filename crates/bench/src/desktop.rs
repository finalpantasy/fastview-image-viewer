//! Everything windowed runs on a desktop that is never shown, so no test window can appear on
//! the user's screen or take focus. fvbench relaunches itself there; children inherit it.
//! If the desktop cannot be made, nothing is started.
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE};
use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::*;

const NAME: &str = "fastview-bench";

fn current() -> String {
    let mut buf = [0u16; 128];
    // SAFETY: the buffer size is passed in bytes.
    unsafe {
        let Ok(d) = GetThreadDesktop(GetCurrentThreadId()) else { return String::new() };
        let _ = GetUserObjectInformationW(HANDLE(d.0), UOI_NAME, Some(buf.as_mut_ptr().cast()), 256, None);
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&buf[..n])
}

fn quote(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.into();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in a.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\', slashes));
    out + "\""
}

/// Return if already hidden; otherwise rerun this command on the hidden desktop and exit.
pub fn ensure_hidden() {
    if current() == NAME {
        return;
    }
    match relaunch() {
        Ok(code) => std::process::exit(code as i32),
        Err(e) => {
            eprintln!("fvbench: no hidden desktop ({e}); nothing was started");
            std::process::exit(97);
        }
    }
}

fn relaunch() -> windows::core::Result<u32> {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let line: Vec<String> = std::iter::once(exe).chain(std::env::args().skip(1)).map(|a| quote(&a)).collect();
    let mut line: Vec<u16> = line.join(" ").encode_utf16().chain([0]).collect();
    let mut desktop: Vec<u16> = format!("winsta0\\{NAME}").encode_utf16().chain([0]).collect();
    // SAFETY: all strings and structs outlive the calls; handles are closed on exit.
    unsafe {
        let desk = CreateDesktopW(&HSTRING::from(NAME), None, None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL.0, None)?;
        // Killing this launcher kills the whole run.
        let job = CreateJobObjectW(None, None)?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const info).cast(), size_of_val(&info) as u32)?;
        let std = |id| GetStdHandle(id).unwrap_or_default();
        let si = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: std(STD_INPUT_HANDLE),
            hStdOutput: std(STD_OUTPUT_HANDLE),
            hStdError: std(STD_ERROR_HANDLE),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        CreateProcessW(None, Some(PWSTR(line.as_mut_ptr())), None, None, true, CREATE_SUSPENDED | CREATE_NO_WINDOW, None, None, &si, &mut pi)?;
        AssignProcessToJobObject(job, pi.hProcess)?;
        ResumeThread(pi.hThread);
        WaitForSingleObject(pi.hProcess, INFINITE);
        let mut code = 1;
        GetExitCodeProcess(pi.hProcess, &mut code)?;
        for h in [pi.hThread, pi.hProcess, job] {
            let _ = CloseHandle(h);
        }
        let _ = CloseDesktop(desk);
        Ok(code)
    }
}
