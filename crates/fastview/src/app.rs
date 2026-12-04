//! The window layer: winit events in, softbuffer pixels out. Shared by all three OSes.
use crate::platform;
use crate::view::{Painter, View, Zoom};
use fastview_core::cache::Loader;
use fastview_core::decode::{Frame, GifPlayer, Image};
use fastview_core::instance::{Message, Server};
use fastview_core::nav::Folder;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

pub enum UserEvent {
    Loaded,
    Open(Option<PathBuf>),
    Quit,
    Scanned(PathBuf, Folder),
}

struct Gfx {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
}

struct App {
    proxy: EventLoopProxy<UserEvent>,
    loader: Loader,
    gfx: Option<Gfx>,
    painter: Painter,
    folder: Option<Folder>,
    /// What is on screen; stays up while the next image decodes.
    shown: Option<(PathBuf, Arc<Image>)>,
    error: Option<String>,
    view: View,
    frame: usize,
    next_frame: Option<Instant>,
    /// Streams later GIF frames; `anim` holds the one on screen (frame 0 lives in the image).
    player: Option<GifPlayer>,
    anim: Option<Arc<Image>>,
    mods: ModifiersState,
    cursor: PhysicalPosition<f64>,
    dragging: bool,
    last_click: Option<Instant>,
    wheel: f64,
    note: Option<&'static str>,
    start: Instant,
    timed: bool,
    cloaked: bool,
    /// Closing hides the window and keeps the process warm for the next open.
    options: Options,
    hidden_since: Option<Instant>,
}

#[derive(Clone, Copy)]
pub struct Options {
    pub resident: bool,
    /// Exit a hidden resident after this long; None = never.
    pub idle: Option<Duration>,
}

pub fn run(server: Server, path: Option<PathBuf>, start: Instant, options: Options) -> Result<(), String> {
    static PROXY: OnceLock<EventLoopProxy<UserEvent>> = OnceLock::new();
    let loader = Loader::new(|| {
        if let Some(p) = PROXY.get() {
            let _ = p.send_event(UserEvent::Loaded);
        }
    });
    // Decode in parallel with window system startup.
    if let Some(p) = path.as_ref().filter(|p| !p.is_dir()) {
        loader.want(vec![p.clone()]);
    }
    platform::before_windows();
    let event_loop = EventLoop::<UserEvent>::with_user_event().build().map_err(|e| e.to_string())?;
    crate::mark(start, "event_loop");
    let proxy = event_loop.create_proxy();
    let _ = PROXY.set(proxy.clone());
    let p = proxy.clone();
    server.serve(move |message| {
        let _ = p.send_event(match message {
            Message::Open(path) => UserEvent::Open(path),
            Message::Quit => UserEvent::Quit,
        });
    });
    platform::install_open_handler(proxy.clone());
    let mut app = App {
        proxy,
        loader,
        gfx: None,
        painter: Painter::default(),
        folder: None,
        shown: None,
        error: None,
        view: View::fit(),
        frame: 0,
        next_frame: None,
        player: None,
        anim: None,
        mods: ModifiersState::empty(),
        cursor: PhysicalPosition::new(0.0, 0.0),
        dragging: false,
        last_click: None,
        wheel: 0.0,
        note: None,
        start,
        timed: false,
        cloaked: false,
        options,
        hidden_since: None,
    };
    if let Some(p) = path {
        app.open(p);
    }
    event_loop.run_app(&mut app).map_err(|e| e.to_string())
}

impl App {
    /// Show `path` now; list its folder in the background.
    fn open(&mut self, path: PathBuf) {
        if !path.is_dir() {
            self.folder = Some(Folder::single(path.clone()));
            self.show_current();
        }
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let folder = Folder::scan(&path);
            let _ = proxy.send_event(UserEvent::Scanned(path, folder));
        });
    }

    /// Esc, q and the close button: hide and stay warm, or exit when not resident.
    fn close(&mut self, el: &ActiveEventLoop) {
        let Some(gfx) = &mut self.gfx else { return el.exit() };
        if !self.options.resident {
            return el.exit();
        }
        gfx.window.set_fullscreen(None);
        platform::hide(&gfx.window);
        // Give back the window buffer, the decoded images and the working set.
        if let Some(one) = NonZeroU32::new(1) {
            let _ = gfx.surface.resize(one, one);
        }
        self.folder = None;
        self.shown = None;
        self.error = None;
        self.note = None;
        self.next_frame = None;
        self.player = None;
        self.anim = None;
        self.frame = 0;
        self.view = View::fit();
        self.dragging = false;
        self.loader.want(Vec::new());
        self.hidden_since = Some(Instant::now());
        platform::trim_memory();
    }

    /// Bring a hidden window back with the new picture already painted.
    fn reopen(&mut self, path: Option<PathBuf>) {
        let t = Instant::now();
        self.hidden_since = None;
        let Some(gfx) = &self.gfx else { return };
        let window = gfx.window.clone();
        // Start decoding first so it runs while the window comes back.
        if let Some(p) = path {
            self.open(p);
        }
        let cloaked = platform::cloak(&window, true);
        if !(cloaked && platform::show_fast(&window)) {
            window.set_visible(true);
        }
        platform::raise(&window);
        crate::mark(t, "warm_shown");
        if let Some(p) = self.current().cloned() {
            let deadline = Instant::now() + Duration::from_millis(250);
            while self.loader.get(&p).is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        self.refresh();
        self.paint(false);
        if cloaked {
            platform::cloak(&window, false);
        }
        crate::mark(t, "warm_painted");
        self.redraw();
    }

    fn current(&self) -> Option<&PathBuf> {
        self.folder.as_ref().and_then(|f| f.current())
    }

    /// Ask for the current image and its neighbors, then show whatever is ready.
    fn show_current(&mut self) {
        let Some(folder) = &self.folder else { return };
        let mut wanted: Vec<PathBuf> = Vec::new();
        for offset in [0, 1, -1] {
            if let Some(p) = folder.at(offset) {
                if !wanted.contains(p) {
                    wanted.push(p.clone());
                }
            }
        }
        self.loader.want(wanted);
        self.note = None;
        self.refresh();
        self.redraw();
    }

    /// Pick up the current image from the cache if it has arrived.
    fn refresh(&mut self) {
        let Some(path) = self.current().cloned() else { return };
        match self.loader.get(&path) {
            Some(Ok(image)) => {
                let same_path = self.shown.as_ref().is_some_and(|(p, _)| *p == path);
                if same_path && self.shown.as_ref().is_some_and(|(_, i)| Arc::ptr_eq(i, &image)) {
                    return;
                }
                if !same_path {
                    self.view = View::fit();
                    self.frame = 0;
                }
                self.error = None;
                self.anim = None;
                self.player = image.stream.clone().and_then(|s| Self::fresh_player(s));
                self.next_frame = ((image.complete && image.frames.len() > 1) || self.player.is_some())
                    .then(|| Instant::now() + Duration::from_millis(image.frames[0].delay_ms as u64));
                self.shown = Some((path, image));
            }
            Some(Err(e)) => {
                self.error = Some(e);
                self.shown = None;
                self.next_frame = None;
            }
            None => {}
        }
        self.redraw();
    }

    fn redraw(&self) {
        let Some(gfx) = &self.gfx else { return };
        gfx.window.set_title(&self.title());
        gfx.window.request_redraw();
    }

    fn title(&self) -> String {
        let Some(folder) = &self.folder else { return "fastview".into() };
        let Some(path) = folder.current() else { return "fastview".into() };
        let mut t = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if folder.files.len() > 1 {
            t += &format!("  [{}/{}]", folder.index + 1, folder.files.len());
        }
        if let Some(e) = &self.error {
            t += &format!("  cannot open: {e}");
        } else if let Some((p, image)) = &self.shown {
            if p == path {
                let scale = self.view.scale(self.size(), (image.width, image.height));
                t += &format!("  {}x{}  {:.0}%", image.width, image.height, scale * 100.0);
            }
        }
        if let Some(n) = self.note {
            t += &format!("  ({n})");
        }
        t + "  - fastview"
    }

    fn size(&self) -> (u32, u32) {
        self.gfx.as_ref().map_or((1, 1), |g| {
            let s = g.window.inner_size();
            (s.width.max(1), s.height.max(1))
        })
    }

    /// `reveal` shows a still-hidden window between scaling and presenting, so the frame
    /// goes up with the window instead of after a blank one.
    fn paint(&mut self, reveal: bool) {
        let size = self.size();
        let Some(gfx) = &mut self.gfx else { return };
        let (Some(w), Some(h)) = (NonZeroU32::new(size.0), NonZeroU32::new(size.1)) else { return };
        if gfx.surface.resize(w, h).is_err() {
            return;
        }
        crate::mark(self.start, "paint_begin");
        let Ok(mut buf) = gfx.surface.buffer_mut() else { return };
        let shown = self.anim.as_deref().or(self.shown.as_ref().map(|(_, i)| &**i));
        self.painter.paint(&mut buf, size, shown, self.frame, self.view);
        crate::mark(self.start, "scaled");
        if reveal {
            gfx.window.set_visible(true);
            crate::mark(self.start, "visible");
        }
        gfx.window.pre_present_notify();
        let _ = buf.present();
        if !self.cloaked {
            self.report_first_pixel();
        }
    }

    /// Benchmark hooks: log the time to first pixel, optionally quit right after it.
    fn report_first_pixel(&mut self) {
        if self.timed || self.shown.is_none() {
            return;
        }
        self.timed = true;
        if let Some(log) = std::env::var_os("FASTVIEW_TIMING") {
            let _ = log;
            crate::mark(self.start, "first_pixel_ms");
        }
        if std::env::var_os("FASTVIEW_EXIT_AFTER_FIRST").is_some() {
            std::process::exit(0);
        }
    }

    fn step(&mut self, offset: isize) {
        if let Some(f) = &mut self.folder {
            f.step(offset);
            self.show_current();
        }
    }

    fn jump(&mut self, last: bool) {
        if let Some(f) = &mut self.folder {
            f.index = if last { f.files.len().saturating_sub(1) } else { 0 };
            self.show_current();
        }
    }

    /// Multiply the zoom around the cursor (or the center for keyboard zoom).
    fn zoom_by(&mut self, factor: f64, at_cursor: bool) {
        let win = self.size();
        let Some((_, image)) = &self.shown else { return };
        let img = (image.width, image.height);
        let at = if at_cursor { (self.cursor.x, self.cursor.y) } else { (win.0 as f64 / 2.0, win.1 as f64 / 2.0) };
        self.view.zoom_at(self.view.scale(win, img) * factor, at, win, img);
        self.redraw();
    }

    fn actual_size(&mut self, at: (f64, f64)) {
        let win = self.size();
        let Some((_, image)) = &self.shown else { return };
        self.view.zoom_at(1.0, at, win, (image.width, image.height));
        self.redraw();
    }

    fn set_fit(&mut self) {
        self.view = View::fit();
        self.redraw();
    }

    fn toggle_fullscreen(&self) {
        if let Some(g) = &self.gfx {
            let next = match g.window.fullscreen() {
                Some(_) => None,
                None => Some(Fullscreen::Borderless(None)),
            };
            g.window.set_fullscreen(next);
        }
    }

    /// A decoder positioned after frame 0 (which the image itself holds).
    fn fresh_player(stream: Arc<Vec<u8>>) -> Option<GifPlayer> {
        let mut p = GifPlayer::new(stream).ok()?;
        p.next_frame()?;
        Some(p)
    }

    fn copy(&mut self) {
        let Some((_, image)) = self.anim.as_ref().map(|a| (0, a)).or(self.shown.as_ref().map(|(_, i)| (0, i))) else { return };
        let frame = &image.frames[self.frame.min(image.frames.len() - 1)];
        let ok = self.gfx.as_ref().is_some_and(|g| platform::copy_image(&g.window, image.width, image.height, &frame.bgra));
        self.note = Some(if ok { "copied" } else { "copy failed" });
        self.redraw();
    }

    fn delete(&mut self) {
        let Some(path) = self.current().cloned() else { return };
        // Only delete what the user can actually see.
        let visible = self.shown.as_ref().is_some_and(|(p, _)| *p == path) || self.error.is_some();
        if !visible {
            return;
        }
        if !platform::trash(&path) {
            self.note = Some("delete failed");
            return self.redraw();
        }
        self.loader.forget(&path);
        self.shown = None;
        self.error = None;
        self.next_frame = None;
        if let Some(f) = &mut self.folder {
            f.remove_current();
            if f.files.is_empty() {
                std::process::exit(0);
            }
            self.show_current();
        }
    }

    fn key(&mut self, el: &ActiveEventLoop, key: Key) {
        let command = self.mods.control_key() || self.mods.super_key();
        match key.as_ref() {
            Key::Named(NamedKey::Escape) => self.close(el),
            Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown | NamedKey::PageDown | NamedKey::Space) => self.step(1),
            Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp | NamedKey::PageUp | NamedKey::Backspace) => {
                // Cmd+Backspace is "move to Trash" on macOS.
                if self.mods.super_key() && key == Key::Named(NamedKey::Backspace) {
                    self.delete()
                } else {
                    self.step(-1)
                }
            }
            Key::Named(NamedKey::Home) => self.jump(false),
            Key::Named(NamedKey::End) => self.jump(true),
            Key::Named(NamedKey::Delete) => self.delete(),
            Key::Named(NamedKey::F11) => self.toggle_fullscreen(),
            Key::Character("c" | "C") if command => self.copy(),
            Key::Character("q" | "Q") if command => el.exit(),
            Key::Character("w" | "W") if command => self.close(el),
            Key::Character("q") => self.close(el),
            Key::Character("f" | "F") => self.toggle_fullscreen(),
            Key::Character("+" | "=") => self.zoom_by(1.25, false),
            Key::Character("-") => self.zoom_by(0.8, false),
            Key::Character("0") => self.set_fit(),
            Key::Character("1") => {
                let (w, h) = self.size();
                self.actual_size((w as f64 / 2.0, h as f64 / 2.0));
            }
            _ => {}
        }
    }

    fn create_window(&mut self, el: &ActiveEventLoop) -> Result<Gfx, String> {
        let monitor = el.primary_monitor().or_else(|| el.available_monitors().next());
        let mut attrs = Window::default_attributes()
            .with_title(self.title())
            .with_visible(false)
            .with_inner_size(LogicalSize::new(1280.0, 800.0));
        if let Some(m) = &monitor {
            let screen = m.size();
            let size = winit::dpi::PhysicalSize::new(screen.width * 4 / 5, screen.height * 4 / 5);
            let pos = PhysicalPosition::new(
                m.position().x + (screen.width - size.width) as i32 / 2,
                m.position().y + (screen.height - size.height) as i32 / 2,
            );
            attrs = attrs.with_inner_size(size).with_position(pos);
        }
        #[cfg(windows)]
        {
            // OLE drag and drop setup costs startup time; dropping files onto the exe still works.
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs = attrs.with_drag_and_drop(false);
            // Icon 1 in the exe resources (see fastview.rc).
            use winit::platform::windows::IconExtWindows;
            if let Ok(icon) = winit::window::Icon::from_resource(1, None) {
                attrs = attrs.with_window_icon(Some(icon.clone())).with_taskbar_icon(Some(icon));
            }
        }
        let window = Rc::new(el.create_window(attrs).map_err(|e| e.to_string())?);
        platform::dark_title_bar(&window);
        platform::no_transitions(&window);
        let context = softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
        let surface = softbuffer::Surface::new(&context, window.clone()).map_err(|e| e.to_string())?;
        Ok(Gfx { window, surface })
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        crate::mark(self.start, "resumed");
        match self.create_window(el) {
            Ok(g) => self.gfx = Some(g),
            Err(e) => {
                eprintln!("fastview: {e}");
                return self.close(el);
            }
        }
        crate::mark(self.start, "window");
        let cloaked = self.gfx.as_ref().is_some_and(|g| {
            let ok = platform::cloak(&g.window, true);
            crate::mark(self.start, "cloak_done");
            if ok && !platform::show_fast(&g.window) {
                g.window.set_visible(true);
            }
            if ok {
                // Activate while the image decodes, so activation cost is off the critical path.
                platform::raise(&g.window);
            }
            ok
        });
        self.cloaked = cloaked;
        crate::mark(self.start, "shown_cloaked");
        // Wait briefly for the first image so the window appears with it, not blank.
        if let Some(path) = self.current().cloned() {
            let deadline = Instant::now() + Duration::from_millis(250);
            while self.loader.get(&path).is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        self.refresh();
        self.paint(!cloaked);
        crate::mark(self.start, "presented");
        if let (true, Some(g)) = (cloaked, &self.gfx) {
            platform::cloak(&g.window, false);
            crate::mark(self.start, "uncloaked");
            self.cloaked = false;
            self.report_first_pixel();
        }
        self.redraw();
    }

    fn user_event(&mut self, el: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Loaded => self.refresh(),
            UserEvent::Quit => el.exit(),
            UserEvent::Open(path) if self.hidden_since.is_some() => self.reopen(path),
            UserEvent::Open(path) => {
                if let Some(p) = path {
                    self.open(p);
                }
                if let Some(g) = &self.gfx {
                    platform::raise(&g.window);
                }
            }
            UserEvent::Scanned(requested, folder) => {
                // Ignore a scan that a later open or navigation has overtaken.
                let relevant = requested.is_dir() || self.current() == Some(&requested);
                if relevant {
                    self.folder = Some(folder);
                    self.show_current();
                }
            }
        }
    }

    fn new_events(&mut self, el: &ActiveEventLoop, cause: StartCause) {
        if !matches!(cause, StartCause::ResumeTimeReached { .. }) {
            return;
        }
        if let (Some(since), Some(idle)) = (self.hidden_since, self.options.idle) {
            if since.elapsed() >= idle {
                el.exit();
            }
            return;
        }
        let Some((_, image)) = &self.shown else { return };
        if self.next_frame.is_none() {
            return;
        }
        if let Some(player) = &mut self.player {
            let delay = match player.next_frame() {
                Some((bgra, delay_ms)) => {
                    let (width, height) = player.size();
                    self.anim = Some(Arc::new(Image {
                        width,
                        height,
                        frames: vec![Frame { bgra, delay_ms }],
                        has_alpha: true,
                        complete: true,
                        stream: None,
                    }));
                    delay_ms
                }
                None => {
                    // End of the loop: back to frame 0 and a fresh decoder.
                    self.anim = None;
                    self.player = image.stream.clone().and_then(|s| Self::fresh_player(s));
                    image.frames[0].delay_ms
                }
            };
            self.next_frame = Some(Instant::now() + Duration::from_millis(delay as u64));
            if let Some(g) = &self.gfx {
                g.window.request_redraw();
            }
            return;
        }
        if image.frames.len() < 2 {
            return;
        }
        self.frame = (self.frame + 1) % image.frames.len();
        let delay = Duration::from_millis(image.frames[self.frame].delay_ms as u64);
        self.next_frame = Some(Instant::now() + delay);
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        // A minimized window animates nothing.
        let hidden = self.gfx.as_ref().is_some_and(|g| g.window.is_minimized() == Some(true));
        if let Some(since) = self.hidden_since {
            el.set_control_flow(match self.options.idle {
                Some(idle) => ControlFlow::WaitUntil(since + idle),
                None => ControlFlow::Wait,
            });
            return;
        }
        el.set_control_flow(match self.next_frame.filter(|_| !hidden) {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => self.close(el),
            WindowEvent::RedrawRequested => self.paint(false),
            WindowEvent::Resized(_) => self.redraw(),
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.key(el, event.logical_key)
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64,
                    MouseScrollDelta::PixelDelta(p) => p.y / 60.0,
                };
                if self.mods.control_key() || self.mods.super_key() {
                    self.zoom_by(1.2f64.powf(lines), true);
                } else {
                    // Touchpads send fractions of a notch.
                    self.wheel += lines;
                    let notches = self.wheel.trunc();
                    if notches != 0.0 {
                        self.wheel -= notches;
                        self.step(-notches as isize);
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let delta = (position.x - self.cursor.x, position.y - self.cursor.y);
                self.cursor = position;
                let win = self.size();
                if let (true, Some((_, image))) = (self.dragging, &self.shown) {
                    let img = (image.width, image.height);
                    if self.view.zoom != Zoom::Fit {
                        let s = self.view.scale(win, img);
                        let c = self.view.clamped_center(win, img);
                        self.view.center = (c.0 - delta.0 / s, c.1 - delta.1 / s);
                        self.view.center = self.view.clamped_center(win, img);
                        self.redraw();
                    }
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.dragging = state == ElementState::Pressed;
                if self.dragging {
                    let now = Instant::now();
                    if self.last_click.is_some_and(|t| now - t < Duration::from_millis(400)) {
                        self.last_click = None;
                        match self.view.zoom {
                            Zoom::Fit => self.actual_size((self.cursor.x, self.cursor.y)),
                            Zoom::Scale(_) => self.set_fit(),
                        }
                    } else {
                        self.last_click = Some(now);
                    }
                }
            }
            WindowEvent::DroppedFile(p) => self.open(p),
            _ => {}
        }
    }
}
