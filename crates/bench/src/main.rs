//! fvbench: Windows benchmark. Time from process launch until the test image's magenta
//! marker is on screen, measured the same way for every viewer, plus idle memory.
//!
//!   fvbench heic <src.jpg> <dst.heic>
//!   fvbench run [--runs N] --app name=<exe|photos> ... <image> ...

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
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    type R<T> = Result<T, Box<dyn std::error::Error>>;

    pub fn main() -> R<()> {
        // SAFETY: process-wide setup before any window or COM use.
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let args: Vec<String> = std::env::args().skip(1).collect();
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
            Some("run") => run(&args[1..]),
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
        bmp: HBITMAP,
    }

    impl Screen {
        fn new() -> Self {
            // SAFETY: GDI objects live as long as the benchmark process.
            unsafe {
                let dc = GetDC(None);
                let mem = CreateCompatibleDC(Some(dc));
                let bmp = CreateCompatibleBitmap(dc, 8, 8);
                SelectObject(mem, bmp.into());
                Screen { dc, mem, bmp }
            }
        }

        /// Is the screen magenta at this point?
        fn marker(&self, x: i32, y: i32) -> bool {
            let _ = self.bmp;
            // SAFETY: 8x8 blit into our own bitmap.
            unsafe {
                if BitBlt(self.mem, 0, 0, 8, 8, Some(self.dc), x - 4, y - 4, SRCCOPY).is_err() {
                    return false;
                }
                [(1, 1), (4, 4), (6, 6)].iter().all(|&(px, py)| {
                    let c = GetPixel(self.mem, px, py).0;
                    let (r, g, b) = (c & 255, (c >> 8) & 255, (c >> 16) & 255);
                    r > 170 && g < 90 && b > 170
                })
            }
        }
    }

    enum Pid {
        Child(std::process::Child),
        Activated(u32),
    }

    fn launch(app: &str, image: &Path) -> R<Pid> {
        if app == "photos" {
            let known: HashSet<u32> = processes().iter().map(|p| p.0).collect();
            // Photos only opens a given file through its protocol (or as the default app).
            let uri = HSTRING::from(format!("ms-photos:viewer?fileName={}", image.display()));
            // SAFETY: both strings outlive the call.
            unsafe {
                let r = ShellExecuteW(None, &HSTRING::from("open"), &uri, None, None, SW_SHOWNORMAL);
                if r.0 as usize <= 32 {
                    return Err("cannot launch Photos".into());
                }
            }
            // Photos.exe processes that did not exist before the launch are ours.
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Some(p) = processes().iter().find(|p| p.2.eq_ignore_ascii_case("Photos.exe") && !known.contains(&p.0)) {
                    return Ok(Pid::Activated(p.0));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            return Err("Photos did not start".into());
        }
        let child = Command::new(app)
            .arg(image)
            .env("FASTVIEW_INSTANCE", "fvbench")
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
        let before_pids: HashSet<u32> = processes().iter().map(|p| p.0).collect();
        let mut raised = HashSet::new();
        let start = Instant::now();
        let mut handle = launch(app, image)?;
        let pid = match &handle {
            Pid::Child(c) => c.id(),
            Pid::Activated(p) => *p,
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
                    if raised.insert(w) {
                        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
                        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
                    }
                }
                let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                // The center and a point beside it, in case a spinner or overlay covers one.
                if screen.marker(cx, cy) || screen.marker(cx - (r.right - r.left) / 12, cy) {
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
        if app == "photos" {
            // Photos relaunches itself; end any new Photos.exe that did not exist at the start.
            for p in processes().iter().filter(|p| p.2.eq_ignore_ascii_case("Photos.exe") && !before_pids.contains(&p.0)) {
                kill(p.0);
            }
        }
        if let Pid::Child(c) = &mut handle {
            let _ = c.wait();
        }
        // Let the desktop repaint so the next run cannot see leftover pixels.
        std::thread::sleep(Duration::from_millis(700));
        Ok(result)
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
            let vk = match k {
                "right" => VK_RIGHT.0,
                "left" => VK_LEFT.0,
                "up" => VK_UP.0,
                "down" => VK_DOWN.0,
                "home" => VK_HOME.0,
                "end" => VK_END.0,
                "delete" => VK_DELETE.0,
                "esc" => VK_ESCAPE.0,
                "f11" => VK_F11.0,
                "+" | "=" => 0xBB,
                "-" => 0xBD,
                s if s.len() == 1 => s.to_ascii_uppercase().as_bytes()[0] as u16,
                _ => return Err(format!("unknown key {k}").into()),
            };
            if ctrl || k.len() == 1 {
                real_ctrl(h, vk, None, ctrl)?;
                continue;
            }
            // SAFETY: posting input messages to a window of another process.
            unsafe {
                if ctrl {
                    let _ = PostMessageW(Some(h), WM_KEYDOWN, WPARAM(VK_CONTROL.0 as usize), LPARAM(0));
                }
                let _ = PostMessageW(Some(h), WM_KEYDOWN, WPARAM(vk as usize), LPARAM(0));
                let _ = PostMessageW(Some(h), WM_KEYUP, WPARAM(vk as usize), LPARAM(0));
                if ctrl {
                    let _ = PostMessageW(Some(h), WM_KEYUP, WPARAM(VK_CONTROL.0 as usize), LPARAM(0));
                }
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        Ok(())
    }

    /// Real (global) input with Ctrl held, since window messages carry no modifier state.
    fn real_ctrl(h: HWND, vk: u16, wheel: Option<i32>, ctrl: bool) -> R<()> {
        let key = |vk: u16, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
        };
        // SAFETY: foreground and synthesize input for this interactive test.
        unsafe {
            let _ = SetForegroundWindow(h);
            std::thread::sleep(Duration::from_millis(200));
            if wheel.is_some() {
                let mut r = RECT::default();
                let _ = GetWindowRect(h, &mut r);
                let _ = SetCursorPos((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                std::thread::sleep(Duration::from_millis(100));
            }
            let mut seq = if ctrl { vec![key(VK_CONTROL.0, false)] } else { vec![] };
            match wheel {
                Some(d) => seq.push(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { mouseData: d as u32, dwFlags: MOUSEEVENTF_WHEEL, ..Default::default() } } }),
                None => {
                    seq.push(key(vk, false));
                    seq.push(key(vk, true));
                }
            }
            if ctrl {
                seq.push(key(VK_CONTROL.0, true));
            }
            SendInput(&seq, size_of::<INPUT>() as i32);
        }
        std::thread::sleep(Duration::from_millis(250));
        Ok(())
    }

    /// Wheel notches (positive = up) at the window center, optionally with Ctrl held.
    pub fn wheel(hwnd: &str, notches: &str, ctrl: &str) -> R<()> {
        let h = target(hwnd);
        let n: i32 = notches.parse()?;
        let mut r = RECT::default();
        // SAFETY: posting a wheel message with screen coordinates.
        unsafe {
            let _ = GetWindowRect(h, &mut r);
            let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            if ctrl == "ctrl" {
                return real_ctrl(h, VK_CONTROL.0, Some(n * 120), true);
            }
            let keys: usize = if ctrl == "ctrl" { 0x0008 } else { 0 };
            let wp = (((n * 120) as i16 as u16 as usize) << 16) | keys;
            let lp = ((y as i16 as u16 as isize) << 16) | (x as i16 as u16 as isize);
            let _ = PostMessageW(Some(h), WM_MOUSEWHEEL, WPARAM(wp), LPARAM(lp));
        }
        Ok(())
    }

    /// Left-button drag from the window center by (dx, dy) screen pixels, with real input.
    pub fn drag(hwnd: &str, dx: i32, dy: i32) -> R<()> {
        let h = target(hwnd);
        let mut r = RECT::default();
        let mouse = |flags: MOUSE_EVENT_FLAGS| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: flags, ..Default::default() } },
        };
        // SAFETY: foreground and synthesize input for this interactive test.
        unsafe {
            let _ = SetForegroundWindow(h);
            std::thread::sleep(Duration::from_millis(200));
            GetWindowRect(h, &mut r)?;
            let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            let _ = SetCursorPos(x, y);
            std::thread::sleep(Duration::from_millis(100));
            SendInput(&[mouse(MOUSEEVENTF_LEFTDOWN)], size_of::<INPUT>() as i32);
            for i in 1..=10 {
                let _ = SetCursorPos(x + dx * i / 10, y + dy * i / 10);
                std::thread::sleep(Duration::from_millis(30));
            }
            SendInput(&[mouse(MOUSEEVENTF_LEFTUP)], size_of::<INPUT>() as i32);
        }
        std::thread::sleep(Duration::from_millis(250));
        Ok(())
    }

    /// Save the window's on-screen pixels as a BMP.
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
            BitBlt(mem, 0, 0, w, hgt, Some(screen), r.left, r.top, SRCCOPY)?;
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
