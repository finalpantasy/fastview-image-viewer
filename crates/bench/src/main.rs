//! fvbench: Windows benchmark. Time from process launch until the test image's magenta
//! marker is on screen, measured the same way for every viewer, plus idle memory.
//!
//!   fvbench heic <src.jpg> <dst.heic>
//!   fvbench run [--runs N] --app name=<exe|photos> ... <image> ...

#[cfg(windows)]
mod desktop;

#[cfg(not(windows))]
fn main() {
    eprintln!("fvbench is Windows only");
}

#[cfg(windows)]
fn main() {
    if let Err(e) = win::main() {
        eprintln!("fvbench: {e}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod win {
    use std::collections::HashSet;
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use windows::core::{BOOL, HSTRING};
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    use windows::Win32::System::ProcessStatus::*;
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::System::Threading::*;
    use windows::Win32::UI::HiDpi::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    type R<T> = Result<T, Box<dyn std::error::Error>>;

    pub fn main() -> R<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if !matches!(args.first().map(String::as_str), Some("heic" | "decode")) {
            crate::desktop::ensure_hidden();
        }
        // SAFETY: process-wide setup before any window or COM use.
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        match args.first().map(String::as_str) {
            Some("heic") if args.len() == 3 => heic(Path::new(&args[1]), Path::new(&args[2])),
            Some("decode") if args.len() == 2 => {
                let p = Path::new(&args[1]);
                let data = std::fs::read(p)?;
                for round in 0..6 {
                    let t = Instant::now();
                    let a = if args[1].ends_with(".png") { fastview_core::decode::png(&data)? } else if args[1].ends_with(".webp") { fastview_core::decode::webp_zen(&data)? } else { fastview_core::decode::jpeg(&data)? };
                    let fast = t.elapsed().as_secs_f64() * 1000.0;
                    let t = Instant::now();
                    let b = if args[1].ends_with(".webp") { fastview_core::decode::webp_old(&data)? } else { fastview_core::decode::os_decode(p)? };
                    let os = t.elapsed().as_secs_f64() * 1000.0;
                    println!("round {round}: rust {fast:.1} ms ({}x{})  WIC {os:.1} ms ({}x{})", a.width, a.height, b.width, b.height);
                }
                Ok(())
            }
            Some("windows") if args.len() == 2 => ctl::list(&args[1]),
            Some("key") if args.len() >= 3 => ctl::key(&args[1], &args[2..]),
            Some("drag") if args.len() == 4 => ctl::drag(&args[1], args[2].parse()?, args[3].parse()?),
            Some("shot") if args.len() == 3 => ctl::shot(&args[1], Path::new(&args[2])),
            Some("wheel") if args.len() == 4 => ctl::wheel(&args[1], &args[2], &args[3]),
            // snap <exe> <image> <out.bmp> [keys...]: open, press, capture, close.
            Some("snap") if args.len() >= 4 => snap(&args[1], Path::new(&args[2]), Path::new(&args[3]), &args[4..]),
            Some("run") => run(&args[1..]),
            // Run any program on the hidden desktop and wait for it.
            Some("hidden") if args.len() > 1 => {
                std::process::exit(Command::new(&args[1]).args(&args[2..]).status()?.code().unwrap_or(1))
            }
            _ => Err("usage: heic <src> <dst> | run [--runs N] --app name=exe ... images".into()),
        }
    }

    /// Re-encode an image as HEIC with the installed Windows codec.
    fn heic(src: &Path, dst: &Path) -> R<()> {
        let src = HSTRING::from(std::path::absolute(src)?.as_os_str());
        let dst = HSTRING::from(std::path::absolute(dst)?.as_os_str());
        // SAFETY: standard WIC transcode; all objects outlive their use.
        unsafe {
            let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let frame = f
                .CreateDecoderFromFilename(&src, None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?
                .GetFrame(0)?;
            let stream = f.CreateStream()?;
            stream.InitializeFromFilename(&dst, GENERIC_WRITE.0)?;
            let enc = f.CreateEncoder(&GUID_ContainerFormatHeif, std::ptr::null())?;
            enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut out = None;
            let mut opts = None;
            enc.CreateNewFrame(&mut out, &mut opts)?;
            let out = out.ok_or("no frame")?;
            out.Initialize(opts.as_ref())?;
            out.WriteSource(&frame, std::ptr::null())?;
            out.Commit()?;
            enc.Commit()?;
        }
        Ok(())
    }

    unsafe extern "system" fn collect(h: HWND, list: LPARAM) -> BOOL {
        if IsWindowVisible(h).as_bool() {
            (*(list.0 as *mut Vec<isize>)).push(h.0 as isize);
        }
        true.into()
    }

    fn windows_now() -> Vec<isize> {
        let mut v: Vec<isize> = Vec::new();
        // SAFETY: the callback only runs during the call and gets our vector.
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(&mut v as *mut _ as isize));
        }
        v
    }

    struct Screen {
        dc: HDC,
        mem: HDC,
    }

    impl Screen {
        fn new() -> Self {
            // SAFETY: GDI objects live as long as the benchmark process.
            unsafe {
                let dc = GetDC(None);
                let mem = CreateCompatibleDC(Some(dc));
                Screen { dc, mem }
            }
        }

        /// Is the marker color at the window's center (or beside it, past a spinner)?
        /// Nothing is composited on a hidden desktop, so the window renders itself.
        fn marker(&self, h: HWND, w: i32, hgt: i32) -> bool {
            // SAFETY: bitmap created, used and deleted here.
            unsafe {
                let bmp = CreateCompatibleBitmap(self.dc, w, hgt);
                let old = SelectObject(self.mem, bmp.into());
                let magenta = |x: i32, y: i32| {
                    let c = GetPixel(self.mem, x, y).0;
                    let (r, g, b) = (c & 255, (c >> 8) & 255, (c >> 16) & 255);
                    r > 170 && g < 90 && b > 170
                };
                let found = PrintWindow(h, self.mem, PRINT_WINDOW_FLAGS(2)).as_bool()
                    && [w / 2, w / 2 - w / 12].iter().any(|&x| [(-3, -3), (0, 0), (2, 2)].iter().all(|&(dx, dy)| magenta(x + dx, hgt / 2 + dy)));
                SelectObject(self.mem, old);
                let _ = DeleteObject(bmp.into());
                found
            }
        }
    }

    enum Pid {
        Child(std::process::Child),
    }

    fn launch(app: &str, image: &Path) -> R<Pid> {
        if app == "photos" {
            // Shell activation would open Photos on the user's own desktop.
            return Err("Photos cannot run on the hidden desktop".into());
        }
        let child = Command::new(app)
            .arg(image)
            .env("FASTVIEW_INSTANCE", "fvbench")
            .env("FASTVIEW_RESIDENT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Pid::Child(child))
    }

    fn processes() -> Vec<(u32, u32, String)> {
        let mut out = Vec::new();
        // SAFETY: standard snapshot walk.
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut e).is_ok();
            while ok {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                out.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
                ok = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        out
    }

    fn tree(root: u32) -> Vec<u32> {
        let all = processes();
        let mut ids = vec![root];
        let mut i = 0;
        while i < ids.len() {
            let parent = ids[i];
            ids.extend(all.iter().filter(|p| p.1 == parent && p.0 != parent).map(|p| p.0));
            i += 1;
        }
        ids
    }

    /// (working set, private bytes) summed over the process tree, in MB.
    fn memory(root: u32) -> (f64, f64) {
        let mut total = (0.0, 0.0);
        for pid in tree(root) {
            // SAFETY: handle closed after the query; struct size passed correctly.
            unsafe {
                let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { continue };
                let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
                let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
                if GetProcessMemoryInfo(h, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size).is_ok() {
                    total.0 += c.WorkingSetSize as f64 / 1048576.0;
                    total.1 += c.PrivateUsage as f64 / 1048576.0;
                }
                let _ = CloseHandle(h);
            }
        }
        total
    }

    /// Terminate exactly the processes this benchmark started.
    fn kill(root: u32) {
        for pid in tree(root).into_iter().rev() {
            // SAFETY: handle closed after use.
            unsafe {
                if let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) {
                    let _ = TerminateProcess(h, 0);
                    WaitForSingleObject(h, 3000);
                    let _ = CloseHandle(h);
                }
            }
        }
    }

    struct Sample {
        ms: f64,
        ws: f64,
        private: f64,
    }

    fn sample(screen: &Screen, app: &str, image: &Path) -> R<Option<Sample>> {
        let before: HashSet<isize> = windows_now().into_iter().collect();
                let start = Instant::now();
        let mut handle = launch(app, image)?;
        let pid = match &handle {
            Pid::Child(c) => c.id(),
        };
        let mut shown = None;
        'wait: while start.elapsed() < Duration::from_secs(10) {
            for w in windows_now() {
                if before.contains(&w) {
                    continue;
                }
                let h = HWND(w as *mut _);
                let mut r = RECT::default();
                // SAFETY: querying and raising a window that may vanish; errors ignored.
                unsafe {
                    if GetWindowRect(h, &mut r).is_err() || r.right - r.left < 300 || r.bottom - r.top < 300 {
                        continue;
                    }
                }
                if screen.marker(h, r.right - r.left, r.bottom - r.top) {
                    shown = Some(start.elapsed().as_secs_f64() * 1000.0);
                    break 'wait;
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let result = shown.map(|ms| {
            std::thread::sleep(Duration::from_millis(2500));
            let (ws, private) = memory(pid);
            Sample { ms, ws, private }
        });
        kill(pid);
        let Pid::Child(c) = &mut handle;
        let _ = c.wait();
        // Let the desktop repaint so the next run cannot see leftover pixels.
        std::thread::sleep(Duration::from_millis(700));
        Ok(result)
    }

    fn snap(app: &str, image: &Path, out: &Path, keys: &[String]) -> R<()> {
        let before: HashSet<isize> = windows_now().into_iter().collect();
        let image = std::path::absolute(image)?;
        let Pid::Child(mut child) = launch(app, &image)?;
        let start = Instant::now();
        let mut found = None;
        while found.is_none() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(50));
            found = windows_now().into_iter().filter(|w| !before.contains(w)).find(|&w| {
                let mut pid = 0;
                let mut r = RECT::default();
                // SAFETY: plain queries on a window that may vanish.
                unsafe {
                    GetWindowThreadProcessId(HWND(w as *mut _), Some(&mut pid));
                    GetWindowRect(HWND(w as *mut _), &mut r).is_ok() && pid == child.id() && r.right - r.left > 300
                }
            });
        }
        let result = match found {
            Some(w) => {
                std::thread::sleep(Duration::from_millis(1500));
                let h = w.to_string();
                let pressed = keys.iter().try_for_each(|k| if let Some(ms) = k.strip_prefix("wait:") {
                    std::thread::sleep(Duration::from_millis(ms.parse()?));
                    Ok(())
                } else if let Some((verb, args)) = k.split_once(':').filter(|(v, _)| matches!(*v, "wheel" | "ctrlwheel" | "move" | "click" | "leave")) {
                    ctl::mouse(&h, verb, args)
                } else { match k.strip_prefix("drag:").and_then(|d| d.split_once(',')) {
                    Some((x, y)) => ctl::drag(&h, x.parse()?, y.parse()?),
                    None => ctl::key(&h, std::slice::from_ref(k)),
                } });
                std::thread::sleep(Duration::from_millis(500));
                pressed.and_then(|_| ctl::shot(&h, out))
            }
            None => Err("no window appeared".into()),
        };
        kill(child.id());
        let _ = child.wait();
        result
    }

    fn p90(mut v: Vec<f64>) -> f64 {
        v.sort_by(f64::total_cmp);
        v.get(((v.len() as f64 * 0.9).ceil() as usize).saturating_sub(1)).copied().unwrap_or(f64::NAN)
    }

    fn median(mut v: Vec<f64>) -> f64 {
        v.sort_by(f64::total_cmp);
        if v.is_empty() {
            f64::NAN
        } else {
            (v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2.0
        }
    }

    fn idle_seconds() -> u32 {
        let mut i = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: valid struct pointer.
        unsafe {
            let _ = GetLastInputInfo(&mut i);
            GetTickCount().wrapping_sub(i.dwTime) / 1000
        }
    }

    fn run(args: &[String]) -> R<()> {
        let mut runs = 7;
        let mut apps: Vec<(String, String)> = Vec::new();
        let mut images: Vec<PathBuf> = Vec::new();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--runs" => runs = it.next().ok_or("--runs N")?.parse()?,
                "--app" => {
                    let (n, p) = it.next().and_then(|s| s.split_once('=')).ok_or("--app name=exe")?;
                    apps.push((n.into(), p.into()));
                }
                _ => images.push(std::path::absolute(a)?),
            }
        }
        // Only ever close instances this benchmark opened.
        if apps.iter().any(|a| a.1 == "photos") && processes().iter().any(|p| p.2.eq_ignore_ascii_case("Photos.exe")) {
            eprintln!("Photos is already running; skipping it so your window is not touched.");
            apps.retain(|a| a.1 != "photos");
        }
        eprintln!("user idle for {} s", idle_seconds());
        let screen = Screen::new();
        println!("| image | viewer | first pixel ms (median) | p90 | min | max | working set MB | private MB | ok runs |");
        println!("|---|---|---|---|---|---|---|---|---|");
        for image in &images {
            let name = image.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let mut results: Vec<Vec<Sample>> = apps.iter().map(|_| Vec::new()).collect();
            // Round 0 is a discarded warm-up; apps alternate so drift hits them equally.
            let mut failed = vec![false; apps.len()];
            for round in 0..=runs {
                for (i, app) in apps.iter().enumerate() {
                    if failed[i] {
                        continue;
                    }
                    match sample(&screen, &app.1, image)? {
                        Some(s) if round > 0 => results[i].push(s),
                        Some(_) => {}
                        // Two timeouts in a row are not worth ten more seconds each.
                        None if round > 0 && results[i].is_empty() => failed[i] = true,
                        None => eprintln!("{name}: {} did not show the image (round {round})", app.0),
                    }
                }
            }
            for (i, app) in apps.iter().enumerate() {
                let r = &results[i];
                if r.is_empty() {
                    println!("| {name} | {} | not shown | | | | | 0/{runs} |", app.0);
                    continue;
                }
                let ms: Vec<f64> = r.iter().map(|s| s.ms).collect();
                println!(
                    "| {name} | {} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} | {}/{runs} |",
                    app.0,
                    median(ms.clone()),
                    p90(ms.clone()),
                    ms.iter().copied().fold(f64::MAX, f64::min),
                    ms.iter().copied().fold(0.0, f64::max),
                    median(r.iter().map(|s| s.ws).collect()),
                    median(r.iter().map(|s| s.private).collect()),
                    r.len()
                );
            }
        }
        Ok(())
    }

    mod ctl {
    //! Drive and inspect a running viewer window, for functional tests.
    use super::*;

    struct Win {
        h: HWND,
        pid: u32,
        title: String,
        rect: RECT,
    }

    fn all() -> Vec<Win> {
        let mut out = Vec::new();
        for w in windows_now() {
            let h = HWND(w as *mut _);
            let mut buf = [0u16; 512];
            let mut pid = 0;
            let mut rect = RECT::default();
            // SAFETY: plain queries on a window that may vanish.
            unsafe {
                let n = GetWindowTextW(h, &mut buf) as usize;
                GetWindowThreadProcessId(h, Some(&mut pid));
                let _ = GetWindowRect(h, &mut rect);
                out.push(Win { h, pid, title: String::from_utf16_lossy(&buf[..n]), rect });
            }
        }
        out
    }

    /// Windows whose process image name contains `name`.
    fn find(name: &str) -> Vec<Win> {
        let procs = processes();
        all()
            .into_iter()
            .filter(|w| procs.iter().any(|p| p.0 == w.pid && p.2.to_lowercase().contains(&name.to_lowercase())))
            .filter(|w| w.rect.right - w.rect.left > 100)
            .collect()
    }

    pub fn list(name: &str) -> R<()> {
        for w in find(name) {
            println!("hwnd={} pid={} {}x{} title={}", w.h.0 as isize, w.pid, w.rect.right - w.rect.left, w.rect.bottom - w.rect.top, w.title);
        }
        Ok(())
    }

    fn target(hwnd: &str) -> HWND {
        HWND(hwnd.parse::<isize>().unwrap_or(0) as *mut _)
    }

    pub fn key(hwnd: &str, keys: &[String]) -> R<()> {
        let h = target(hwnd);
        for k in keys {
            // Accept names, or a single character, or ctrl+<char>.
            let (ctrl, k) = k.strip_prefix("ctrl+").map_or((false, k.as_str()), |r| (true, r));
            let (shift, k) = k.strip_prefix("shift+").map_or((false, k), |r| (true, r));
            let vk = match k {
                "right" => VK_RIGHT.0,
                "left" => VK_LEFT.0,
                "up" => VK_UP.0,
                "down" => VK_DOWN.0,
                "home" => VK_HOME.0,
                "end" => VK_END.0,
                "delete" => VK_DELETE.0,
                "esc" => VK_ESCAPE.0,
                "enter" => VK_RETURN.0,
                "f11" => VK_F11.0,
                "+" | "=" => 0xBB,
                "-" => 0xBD,
                "[" => 0xDB,
                "]" => 0xDD,
                s if s.len() == 1 => s.to_ascii_uppercase().as_bytes()[0] as u16,
                _ => return Err(format!("unknown key {k}").into()),
            };
            let typed = (!ctrl && k.chars().count() == 1).then(|| k.chars().next()).flatten();
            with_modifiers(h, ctrl, shift, || post_key(h, vk, typed));
        }
        Ok(())
    }

    /// Post to the window only; nothing here can reach the user's active desktop. Modifier
    /// keys are read from thread state, so share ours with the target while it handles them.
    fn with_modifiers(h: HWND, ctrl: bool, shift: bool, act: impl FnOnce()) {
        // SAFETY: attach and detach around plain keyboard state calls.
        unsafe {
            let (me, them) = (GetCurrentThreadId(), GetWindowThreadProcessId(h, None));
            let attached = AttachThreadInput(me, them, true).as_bool();
            let mut state = [0u8; 256];
            let _ = GetKeyboardState(&mut state);
            for (on, vk) in [(ctrl, VK_CONTROL), (ctrl, VK_LCONTROL), (shift, VK_SHIFT), (shift, VK_LSHIFT)] {
                state[vk.0 as usize] = if on { 0x80 } else { 0 };
            }
            let _ = SetKeyboardState(&state);
            act();
            std::thread::sleep(Duration::from_millis(250));
            let _ = SetKeyboardState(&[0; 256]);
            if attached {
                let _ = AttachThreadInput(me, them, false);
            }
        }
    }

    fn post_key(h: HWND, vk: u16, typed: Option<char>) {
        // SAFETY: posting input messages to a window of another process.
        unsafe {
            let scan = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as isize;
            let extended = matches!(vk, 0x21..=0x28 | 0x2E) as isize;
            let lp = 1 | scan << 16 | extended << 24;
            let _ = PostMessageW(Some(h), WM_KEYDOWN, WPARAM(vk as usize), LPARAM(lp));
            // No character message is generated on a hidden desktop, so send it too.
            if let Some(c) = typed {
                let _ = PostMessageW(Some(h), WM_CHAR, WPARAM(c as usize), LPARAM(lp));
            }
            let _ = PostMessageW(Some(h), WM_KEYUP, WPARAM(vk as usize), LPARAM(lp | 3 << 30));
        }
    }

    fn post_mouse(h: HWND, message: u32, wparam: usize, x: i32, y: i32) {
        let lp = ((y as i16 as u16 as isize) << 16) | (x as i16 as u16 as isize);
        // SAFETY: posting input messages to a window of another process.
        unsafe {
            let _ = PostMessageW(Some(h), message, WPARAM(wparam), LPARAM(lp));
        }
    }

    /// Wheel notches (positive = up) at the window center, optionally with Ctrl held.
    pub fn wheel(hwnd: &str, notches: &str, ctrl: &str) -> R<()> {
        let h = target(hwnd);
        let n: i32 = notches.parse()?;
        let mut r = RECT::default();
        // SAFETY: plain query.
        unsafe { GetWindowRect(h, &mut r)? };
        let held = ctrl == "ctrl";
        let wp = (((n * 120) as i16 as u16 as usize) << 16) | if held { 8 } else { 0 };
        with_modifiers(h, held, false, || post_mouse(h, WM_MOUSEWHEEL, wp, (r.left + r.right) / 2, (r.top + r.bottom) / 2));
        Ok(())
    }

    /// `wheel:N`, `ctrlwheel:N`, `leave:`, and `move:x,y` / `click:x,y` in client pixels
    /// (negative counts from the right or bottom edge).
    pub fn mouse(hwnd: &str, verb: &str, args: &str) -> R<()> {
        let h = target(hwnd);
        match verb {
            "wheel" => return wheel(hwnd, args, ""),
            "ctrlwheel" => return wheel(hwnd, args, "ctrl"),
            "leave" => post_mouse(h, 0x02A3, 0, 0, 0),
            _ => {
                let (x, y) = args.split_once(',').ok_or("x,y")?;
                let mut r = RECT::default();
                // SAFETY: plain query.
                unsafe { GetClientRect(h, &mut r)? };
                let from = |v: i32, size: i32| if v < 0 { size + v } else { v };
                let (x, y) = (from(x.parse()?, r.right), from(y.parse()?, r.bottom));
                post_mouse(h, WM_MOUSEMOVE, 0, x, y);
                if verb == "click" {
                    post_mouse(h, WM_LBUTTONDOWN, 1, x, y);
                    post_mouse(h, WM_LBUTTONUP, 0, x, y);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
        Ok(())
    }

    /// Left-button drag from the window center by (dx, dy) client pixels.
    pub fn drag(hwnd: &str, dx: i32, dy: i32) -> R<()> {
        let h = target(hwnd);
        let mut r = RECT::default();
        // SAFETY: plain query.
        unsafe { GetClientRect(h, &mut r)? };
        let (x, y) = (r.right / 2, r.bottom / 2);
        post_mouse(h, WM_MOUSEMOVE, 0, x, y);
        post_mouse(h, WM_LBUTTONDOWN, 1, x, y);
        for i in 1..=10 {
            post_mouse(h, WM_MOUSEMOVE, 1, x + dx * i / 10, y + dy * i / 10);
            std::thread::sleep(Duration::from_millis(30));
        }
        post_mouse(h, WM_LBUTTONUP, 0, x + dx, y + dy);
        std::thread::sleep(Duration::from_millis(250));
        Ok(())
    }

    /// Save the window's own rendering as a BMP.
    pub fn shot(hwnd: &str, out: &Path) -> R<()> {
        let h = target(hwnd);
        let mut r = RECT::default();
        // SAFETY: GDI capture into a DIB we own, then written out.
        unsafe {
            GetWindowRect(h, &mut r)?;
            let (w, hgt) = (r.right - r.left, r.bottom - r.top);
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, w, hgt);
            SelectObject(mem, bmp.into());
            if !PrintWindow(h, mem, PRINT_WINDOW_FLAGS(2)).as_bool() {
                return Err("PrintWindow failed".into());
            }
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: hgt, biPlanes: 1, biBitCount: 24, ..Default::default() };
            let stride = ((w * 3 + 3) / 4 * 4) as usize;
            let mut px = vec![0u8; stride * hgt as usize];
            GetDIBits(mem, bmp, 0, hgt as u32, Some(px.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
            let mut file = Vec::new();
            file.extend_from_slice(b"BM");
            file.extend_from_slice(&((54 + px.len()) as u32).to_le_bytes());
            file.extend_from_slice(&[0, 0, 0, 0, 54, 0, 0, 0]);
            file.extend_from_slice(&[40, 0, 0, 0]);
            file.extend_from_slice(&w.to_le_bytes());
            file.extend_from_slice(&hgt.to_le_bytes());
            file.extend_from_slice(&[1, 0, 24, 0, 0, 0, 0, 0]);
            file.extend_from_slice(&(px.len() as u32).to_le_bytes());
            file.extend_from_slice(&[0; 16]);
            file.extend_from_slice(&px);
            std::fs::write(out, file)?;
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
        }
        Ok(())
    }
}
}
