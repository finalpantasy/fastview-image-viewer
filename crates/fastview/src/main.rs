#![cfg_attr(windows, windows_subsystem = "windows")]
mod app;
mod editor;
mod platform;
mod view;

use fastview_core::{decode, instance};
use fastview_core::instance::Message;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const USAGE: &str = "fastview [<image or folder>]   open it, reusing the running window
fastview --info <image>        print width, height, format and size as JSON
fastview --quit                close the resident (hidden) process
fastview --no-resident         exit on close instead of staying warm (also FASTVIEW_RESIDENT=0)
fastview --idle-minutes N      exit after N idle minutes hidden (default 30, 0 = never)
fastview --version | --help

Keys: arrows or Ctrl+wheel next and previous, Home/End, wheel or +/- zoom, drag pan,
0 fit, 1 actual size, F or F11 fullscreen, Ctrl+C copy, Delete trash, Esc close, I info, R rotate, E markup, Ctrl+S save, Ctrl+Shift+S save copy.";

fn say(text: &str, error: bool) {
    use std::io::Write;
    platform::attach_console();
    let _ = if error {
        writeln!(std::io::stderr(), "{text}")
    } else {
        writeln!(std::io::stdout(), "{text}")
    };
}

fn json_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out + "\""
}

fn info(path: &Path) -> ! {
    match decode::info(path) {
        Ok(i) => {
            say(
                &format!(
                    "{{\"path\":{},\"width\":{},\"height\":{},\"format\":\"{}\",\"bytes\":{}}}",
                    json_string(&path.to_string_lossy()),
                    i.width,
                    i.height,
                    i.format.name(),
                    i.bytes
                ),
                false,
            );
            exit(0)
        }
        Err(e) => {
            say(&format!("{{\"path\":{},\"error\":{}}}", json_string(&path.to_string_lossy()), json_string(&e)), true);
            exit(1)
        }
    }
}

fn main() {
    let start = Instant::now();
    let mut path: Option<PathBuf> = None;
    let mut want_info = false;
    let mut options = true;
    let mut quit = false;
    // Resident by default on Windows only: Wayland cannot hide a window.
    let mut resident = match std::env::var("FASTVIEW_RESIDENT").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => cfg!(windows),
    };
    let mut idle_minutes: u64 = std::env::var("FASTVIEW_IDLE_MINUTES").ok().and_then(|v| v.parse().ok()).unwrap_or(30);
    let mut skip_value: Option<()> = None;
    for arg in std::env::args_os().skip(1) {
        if skip_value.take().is_some() {
            match arg.to_str().and_then(|v| v.parse().ok()) {
                Some(n) => idle_minutes = n,
                None => {
                    say("--idle-minutes needs a number", true);
                    exit(2);
                }
            }
            continue;
        }
        match arg.to_str() {
            Some("--") if options => options = false,
            Some("--info") if options => want_info = true,
            Some("--quit") if options => quit = true,
            Some("--resident") if options => resident = true,
            Some("--no-resident") if options => resident = false,
            Some("--idle-minutes") if options => skip_value = Some(()),
            Some("--help" | "-h") if options => {
                say(USAGE, false);
                return;
            }
            Some("--version" | "-V") if options => {
                say(concat!("fastview ", env!("CARGO_PKG_VERSION")), false);
                return;
            }
            // macOS passes a process serial number when launched by Finder.
            Some(s) if options && s.starts_with("-psn_") => {}
            Some(s) if options && s.starts_with("--") => {
                say(&format!("unknown option {s}\n{USAGE}"), true);
                exit(2);
            }
            // One window shows one image: the first path wins.
            _ => {
                path.get_or_insert_with(|| std::path::absolute(&arg).unwrap_or_else(|_| arg.into()));
            }
        }
    }
    if want_info {
        match path {
            Some(p) => info(&p),
            None => {
                say("--info needs a path", true);
                exit(2)
            }
        }
    }
    if let Some(p) = &path {
        if !p.exists() {
            say(&format!("fastview: no such file: {}", p.display()), true);
            exit(1);
        }
    }
    if quit {
        // Becoming primary means nothing was running; dropping the server is enough.
        let _ = instance::claim(&instance_name(), &Message::Quit);
        return;
    }
    // Launched from a script or terminal: hand off to a detached copy so the caller is not
    // blocked (or its output pipes held open) for as long as the window stays up.
    if platform::detach() {
        return;
    }

    // A launcher must never linger, whatever state the running instance is in.
    static CLAIMED: AtomicBool = AtomicBool::new(false);
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(8));
        if !CLAIMED.load(Ordering::SeqCst) {
            exit(3);
        }
    });
    let server = match instance::claim(&instance_name(), &Message::Open(path.clone())) {
        Ok(instance::Claim::Primary(server)) => server,
        Ok(instance::Claim::Forwarded) => return,
        Err(e) => {
            say(&format!("fastview: {e}"), true);
            exit(2);
        }
    };
    CLAIMED.store(true, Ordering::SeqCst);
    mark(start, "claimed");
    // Do not keep the launch folder locked.
    let _ = std::env::set_current_dir(std::env::temp_dir());
    let idle = (idle_minutes > 0).then(|| Duration::from_secs(idle_minutes * 60));
    if let Err(e) = app::run(server, path, start, app::Options { resident, idle }) {
        say(&format!("fastview: {e}"), true);
        exit(1);
    }
}

/// FASTVIEW_INSTANCE gives tests a private namespace.
fn instance_name() -> String {
    let name = std::env::var("FASTVIEW_INSTANCE").unwrap_or_else(|_| "fastview".into());
    // One instance per desktop: a window cannot be handed to a desktop it is not on.
    name + &platform::desktop_suffix()
}

/// Stage timing, appended to the FASTVIEW_TIMING log.
pub fn mark(start: Instant, what: &str) {
    use std::io::Write;
    let Some(log) = std::env::var_os("FASTVIEW_TIMING") else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(f, "{what}={:.2}", start.elapsed().as_secs_f64() * 1000.0);
    }
}
