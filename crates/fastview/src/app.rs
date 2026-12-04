//! The window layer: winit events in, softbuffer pixels out. Shared by all three OSes.
use crate::editor::{self, Editor, Item, Toast};
use crate::platform;
use crate::view::{Painter, View, Zoom};
use fastview_core::cache::Loader;
use fastview_core::decode::{Frame, GifPlayer, Image};
use fastview_core::draw::{Canvas, Tool};
use fastview_core::edit::{self, FLIP_H, FLIP_V, ROTATE_CCW, ROTATE_CW};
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
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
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
    /// The pointer is over the window.
    hover: bool,
    /// The previous/next arrow under the pointer.
    over_arrow: Option<isize>,
    note: Option<&'static str>,
    start: Instant,
    timed: bool,
    cloaked: bool,
    /// Closing hides the window and keeps the process warm for the next open.
    options: Options,
    hidden_since: Option<Instant>,
    /// Created by the first edit of the picture on screen.
    editor: Option<Box<Editor>>,
    info: bool,
    toast: Option<Toast>,
    /// A second press before this discards unsaved markup.
    discard_until: Option<Instant>,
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
        hover: false,
        over_arrow: None,
        note: None,
        start,
        timed: false,
        cloaked: false,
        options,
        hidden_since: None,
        editor: None,
        info: false,
        toast: None,
        discard_until: None,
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
        self.hover = false;
        self.over_arrow = None;
        self.editor = None;
        self.toast = None;
        self.info = false;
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
                    self.editor = None;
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
                self.editor = None;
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
        } else if let (Some((p, _)), Some(image)) = (&self.shown, self.picture()) {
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

    fn dpi(&self) -> f32 {
        self.gfx.as_ref().map_or(1.0, |g| g.window.scale_factor() as f32)
    }

    /// Previous/next arrows: only while the pointer is here and there is somewhere to go.
    fn arrows(&self) -> bool {
        self.hover && self.folder.as_ref().is_some_and(|f| f.files.len() > 1) && !self.editor.as_ref().is_some_and(|e| e.markup.is_some())
    }

    /// Repaint only when the arrows appear, go or change highlight, not on every mouse move.
    fn point(&mut self, hover: bool) {
        let was = (self.arrows(), self.over_arrow);
        self.hover = hover;
        self.over_arrow = if self.arrows() { editor::arrow_at(self.size(), self.dpi(), (self.cursor.x, self.cursor.y)) } else { None };
        if was != (self.arrows(), self.over_arrow) {
            self.redraw();
        }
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
        let arrows = self.arrows();
        let Some(gfx) = &mut self.gfx else { return };
        let (Some(w), Some(h)) = (NonZeroU32::new(size.0), NonZeroU32::new(size.1)) else { return };
        if gfx.surface.resize(w, h).is_err() {
            return;
        }
        crate::mark(self.start, "paint_begin");
        let Ok(mut buf) = gfx.surface.buffer_mut() else { return };
        let turned = self.editor.as_ref().and_then(|e| e.turned.as_deref());
        let shown = turned.or(self.anim.as_deref()).or(self.shown.as_ref().map(|(_, i)| &**i));
        self.painter.paint(&mut buf, size, shown, self.frame, self.view);
        let img = shown.map(|i| (i.width, i.height));
        if self.editor.is_some() || self.info || self.toast.is_some() || arrows {
            let dpi = gfx.window.scale_factor() as f32;
            // SAFETY: u32 to u8 view of the same memory; length scaled accordingly.
            let px = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), buf.len() * 4) };
            let mut canvas = Canvas { px, width: size.0 as usize, height: size.1 as usize };
            if let (Some(e), Some(img)) = (&self.editor, img) {
                let (scale, origin) = placement(self.view, size, img);
                e.draw_shapes(&mut canvas, scale, origin);
                if let Some(m) = &e.markup {
                    editor::draw_toolbar(&mut canvas, m, dpi);
                }
            }
            if let (true, Some(img), Some(folder)) = (self.info, img, &self.folder) {
                let path = folder.current();
                let name = path.and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy().into_owned();
                let bytes = path.and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len());
                let zoom = self.view.scale(size, img) * 100.0;
                let size_line = format!("{}x{}  {:.1} MB  {zoom:.0}%", img.0, img.1, bytes as f64 / 1048576.0);
                let place = format!("{} of {}", folder.index + 1, folder.files.len());
                editor::draw_info(&mut canvas, &[name, size_line, place], dpi);
            }
            if arrows {
                editor::draw_arrows(&mut canvas, self.over_arrow, dpi);
            }
            if let Some(t) = &self.toast {
                editor::draw_toast(&mut canvas, &t.text, dpi);
            }
        }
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
        if !self.may_leave() {
            return;
        }
        if let Some(f) = &mut self.folder {
            f.step(offset);
            self.show_current();
        }
    }

    fn jump(&mut self, last: bool) {
        if !self.may_leave() {
            return;
        }
        if let Some(f) = &mut self.folder {
            f.index = if last { f.files.len().saturating_sub(1) } else { 0 };
            self.show_current();
        }
    }

    /// The picture on screen: turned, mid-animation, or as decoded.
    fn picture(&self) -> Option<&Image> {
        let turned = self.editor.as_ref().and_then(|e| e.turned.as_deref());
        turned.or(self.anim.as_deref()).or(self.shown.as_ref().map(|(_, i)| &**i))
    }

    fn dimensions(&self) -> Option<(u32, u32)> {
        self.picture().map(|i| (i.width, i.height))
    }

    /// Multiply the zoom around the cursor (or the center for keyboard zoom).
    fn zoom_by(&mut self, factor: f64, at_cursor: bool) {
        let win = self.size();
        let Some(img) = self.dimensions() else { return };
        let at = if at_cursor { (self.cursor.x, self.cursor.y) } else { (win.0 as f64 / 2.0, win.1 as f64 / 2.0) };
        self.view.zoom_at(self.view.scale(win, img) * factor, at, win, img);
        self.redraw();
    }

    fn actual_size(&mut self, at: (f64, f64)) {
        let win = self.size();
        let Some(img) = self.dimensions() else { return };
        self.view.zoom_at(1.0, at, win, img);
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
        let Some(image) = self.picture() else { return };
        let (w, h) = (image.width, image.height);
        let mut bgra = std::borrow::Cow::Borrowed(&image.frames[self.frame.min(image.frames.len() - 1)].bgra);
        if let Some(e) = self.editor.as_ref().filter(|e| !e.shapes.is_empty()) {
            let mut canvas = Canvas { px: bgra.to_mut(), width: w as usize, height: h as usize };
            e.shapes.iter().for_each(|s| canvas.shape(s, 1.0, (0.0, 0.0)));
        }
        let ok = self.gfx.as_ref().is_some_and(|g| platform::copy_image(&g.window, w, h, &bgra));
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

    fn say(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast { text: text.into(), until: Instant::now() + Duration::from_millis(2500) });
        self.redraw();
    }

    /// False (with a warning) when leaving would silently lose markup.
    fn may_leave(&mut self) -> bool {
        if !self.editor.as_ref().is_some_and(|e| e.dirty && !e.shapes.is_empty()) {
            return true;
        }
        if self.discard_until.is_some_and(|t| Instant::now() < t) {
            self.discard_until = None;
            self.editor = None;
            return true;
        }
        self.discard_until = Some(Instant::now() + Duration::from_secs(3));
        self.say("Unsaved markup. Press again to discard, or Ctrl+S to save.");
        false
    }

    /// The editor for the picture on screen, if it can be edited.
    fn edit(&mut self) -> Option<&mut Editor> {
        let still = self.shown.as_ref().is_some_and(|(p, i)| Some(p) == self.current() && i.complete && i.frames.len() == 1 && i.stream.is_none());
        if !still {
            if self.shown.is_some() {
                self.say("Animations cannot be edited");
            }
            return None;
        }
        Some(self.editor.get_or_insert_with(|| Box::new(Editor::new())))
    }

    fn turn(&mut self, turn: u16) {
        let Some((_, base)) = self.shown.clone() else { return };
        let Some(e) = self.edit() else { return };
        e.finish();
        e.turn(&base, turn);
        self.view = View::fit();
        self.redraw();
    }

    fn toggle_markup(&mut self) {
        if let Some(e) = self.edit() {
            e.toggle_markup();
            self.dragging = false;
            self.redraw();
        }
    }

    fn save(&mut self, copy: bool) {
        let Some(path) = self.current().cloned() else { return };
        let Some(e) = &mut self.editor else { return self.say("Nothing to save: rotate or mark up first") };
        e.finish();
        if e.turn == 1 && e.shapes.is_empty() {
            return self.say("Nothing to save: rotate or mark up first");
        }
        let out = match edit::render(&path, e.turn, &e.shapes) {
            Ok(o) => o,
            Err(err) => return self.say(format!("Save failed: {err}")),
        };
        // A format we cannot write is never replaced; the edit goes into a copy.
        let copy = copy || !out.same_format;
        let saved = if copy {
            edit::save_copy(&path, &out)
        } else {
            edit::save_over(&path, &out, platform::trash).map(|_| path.clone())
        };
        let target = match saved {
            Ok(t) => t,
            Err(err) => return self.say(format!("Save failed: {err}")),
        };
        let name = target.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if copy {
            if let Some(e) = &mut self.editor {
                e.dirty = false;
            }
            // List the new file without leaving this one.
            let (proxy, here) = (self.proxy.clone(), path.clone());
            std::thread::spawn(move || {
                let folder = Folder::scan(&here);
                let _ = proxy.send_event(UserEvent::Scanned(here, folder));
            });
            self.say(format!("Saved copy: {name}"));
        } else {
            self.editor = None;
            self.loader.forget(&path);
            self.shown = None;
            self.show_current();
            let bin = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
            self.say(format!("Saved {name}. The original is in the {bin}."));
        }
    }

    /// The image point under a window position, kept inside the picture.
    fn image_point(&self, at: PhysicalPosition<f64>) -> Option<(f32, f32, f32)> {
        let img = self.dimensions()?;
        let (scale, origin) = placement(self.view, self.size(), img);
        let x = ((at.x as f32 - origin.0) / scale).clamp(0.0, img.0 as f32);
        let y = ((at.y as f32 - origin.1) / scale).clamp(0.0, img.1 as f32);
        Some((x, y, scale))
    }

    /// Left button in markup mode: the toolbar first, then the picture.
    fn markup_press(&mut self) {
        let dpi = self.dpi();
        let (cx, cy) = (self.cursor.x as i32, self.cursor.y as i32);
        let hit = editor::toolbar(dpi).into_iter().rev().find(|&(x, y, w, h, _)| cx >= x && cx < x + w && cy >= y && cy < y + h);
        let point = self.image_point(self.cursor);
        let Some(e) = &mut self.editor else { return };
        match (hit, point) {
            (Some((.., item)), _) => e.pick(item),
            (None, Some((x, y, scale))) => e.begin((x, y), scale, dpi),
            _ => {}
        }
        self.redraw();
    }

    /// Keys that belong to markup mode. True when handled.
    fn markup_key(&mut self, key: &Key, command: bool) -> bool {
        let Some(e) = self.editor.as_mut().filter(|e| e.markup.is_some()) else { return false };
        if !command {
            if let Some(text) = e.typing() {
                match key.as_ref() {
                    Key::Character(c) => text.text.push_str(c),
                    Key::Named(NamedKey::Space) => text.text.push(' '),
                    Key::Named(NamedKey::Backspace) => {
                        text.text.pop();
                    }
                    Key::Named(NamedKey::Enter) => e.finish(),
                    Key::Named(NamedKey::Escape) => {
                        if let Some(m) = &mut e.markup {
                            m.current = None;
                        }
                    }
                    _ => {}
                }
                self.redraw();
                return true;
            }
        }
        let width = e.markup.as_ref().map_or(1, |m| m.width);
        match key.as_ref() {
            Key::Named(NamedKey::Escape) => e.toggle_markup(),
            Key::Character("p") if !command => e.pick(Item::Tool(Tool::Pen)),
            Key::Character("m") if !command => e.pick(Item::Tool(Tool::Marker)),
            Key::Character("a") if !command => e.pick(Item::Tool(Tool::Arrow)),
            Key::Character("b") if !command => e.pick(Item::Tool(Tool::Box)),
            Key::Character("t") if !command => e.pick(Item::Tool(Tool::Text)),
            Key::Character(c @ ("1" | "2" | "3" | "4" | "5" | "6")) if !command => e.pick(Item::Color(c.as_bytes()[0] as usize - b'1' as usize)),
            Key::Character("[") if !command => e.pick(Item::Width(width.saturating_sub(1))),
            Key::Character("]") if !command => e.pick(Item::Width(width + 1)),
            _ => return false,
        }
        self.redraw();
        true
    }

    fn key(&mut self, el: &ActiveEventLoop, key: Key) {
        let command = self.mods.control_key() || self.mods.super_key();
        let shift = self.mods.shift_key();
        if self.markup_key(&key, command) {
            return;
        }
        match key.as_ref() {
            Key::Named(NamedKey::Escape) => {
                if self.may_leave() {
                    self.close(el)
                }
            }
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
            Key::Character("q" | "Q") if command => {
                if self.may_leave() {
                    el.exit()
                }
            }
            Key::Character("w" | "W") if command => {
                if self.may_leave() {
                    self.close(el)
                }
            }
            Key::Character("q") => {
                if self.may_leave() {
                    self.close(el)
                }
            }
            Key::Character("s" | "S") if command => self.save(shift),
            Key::Character("z" | "Z") if command => {
                if let Some(e) = &mut self.editor {
                    if shift { e.redo() } else { e.undo() }
                    self.redraw();
                }
            }
            Key::Character("y" | "Y") if command => {
                if let Some(e) = &mut self.editor {
                    e.redo();
                    self.redraw();
                }
            }
            Key::Character("]") if command => self.turn(ROTATE_CW),
            Key::Character("[") if command => self.turn(ROTATE_CCW),
            Key::Character("r" | "R") if !command => self.turn(if shift { ROTATE_CCW } else { ROTATE_CW }),
            Key::Character("h" | "H") if !command => self.turn(FLIP_H),
            Key::Character("v" | "V") if !command => self.turn(FLIP_V),
            Key::Character("e" | "E") if !command => self.toggle_markup(),
            Key::Character("i" | "I") if !command => {
                self.info = !self.info;
                self.redraw();
            }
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
        if self.toast.as_ref().is_some_and(|t| Instant::now() >= t.until) {
            self.toast = None;
            self.redraw();
        }
        let Some((_, image)) = &self.shown else { return };
        if !self.next_frame.is_some_and(|t| Instant::now() >= t) {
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
        let frame = self.next_frame.filter(|_| !hidden);
        let toast = self.toast.as_ref().map(|t| t.until);
        el.set_control_flow(match [frame, toast].into_iter().flatten().min() {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                if self.may_leave() {
                    self.close(el)
                }
            }
            WindowEvent::RedrawRequested => self.paint(false),
            WindowEvent::Resized(_) => self.redraw(),
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let typing = self.editor.as_mut().is_some_and(|e| e.typing().is_some());
                let key = match latin(&event.physical_key) {
                    // Shortcuts follow the key position on layouts without Latin letters.
                    Some(c) if !typing && !matches!(&event.logical_key, Key::Named(_)) && !event.logical_key.to_text().is_some_and(str::is_ascii) => {
                        Key::Character(c.into())
                    }
                    _ => event.logical_key,
                };
                self.key(el, key)
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64,
                    MouseScrollDelta::PixelDelta(p) => p.y / 60.0,
                };
                // The wheel zooms; with Ctrl (Cmd) held it moves between pictures.
                if !(self.mods.control_key() || self.mods.super_key()) {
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
            WindowEvent::CursorLeft { .. } => self.point(false),
            WindowEvent::CursorMoved { position, .. } => {
                let delta = (position.x - self.cursor.x, position.y - self.cursor.y);
                self.cursor = position;
                self.point(true);
                let win = self.size();
                if self.editor.as_ref().is_some_and(|e| e.markup.is_some()) {
                    if let (true, Some((x, y, _))) = (self.dragging, self.image_point(position)) {
                        if let Some(e) = &mut self.editor {
                            e.drag((x, y));
                            self.redraw();
                        }
                    }
                } else if let (true, Some(img)) = (self.dragging, self.dimensions()) {
                    if self.view.zoom != Zoom::Fit {
                        let s = self.view.scale(win, img);
                        let c = self.view.clamped_center(win, img);
                        self.view.center = (c.0 - delta.0 / s, c.1 - delta.1 / s);
                        self.view.center = self.view.clamped_center(win, img);
                        self.redraw();
                    }
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } if self.over_arrow.is_some() => {
                // Not a drag, and not half of a double click.
                self.last_click = None;
                if let Some(offset) = self.over_arrow {
                    self.step(offset);
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.dragging = state == ElementState::Pressed;
                if self.editor.as_ref().is_some_and(|e| e.markup.is_some()) {
                    if self.dragging {
                        self.markup_press();
                    } else if let Some(e) = &mut self.editor {
                        e.release();
                        self.redraw();
                    }
                } else if self.dragging {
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

/// Screen pixels per image pixel, and where the image's top left corner lands.
fn placement(view: View, win: (u32, u32), img: (u32, u32)) -> (f32, (f32, f32)) {
    let s = view.scale(win, img);
    let c = view.clamped_center(win, img);
    (s as f32, ((win.0 as f64 / 2.0 - c.0 * s) as f32, (win.1 as f64 / 2.0 - c.1 * s) as f32))
}

/// The US-layout character of the keys fastview binds.
fn latin(key: &PhysicalKey) -> Option<&'static str> {
    let PhysicalKey::Code(code) = key else { return None };
    use KeyCode::*;
    Some(match code {
        KeyA => "a",
        KeyB => "b",
        KeyC => "c",
        KeyE => "e",
        KeyF => "f",
        KeyH => "h",
        KeyI => "i",
        KeyM => "m",
        KeyP => "p",
        KeyQ => "q",
        KeyR => "r",
        KeyS => "s",
        KeyT => "t",
        KeyV => "v",
        KeyW => "w",
        KeyY => "y",
        KeyZ => "z",
        BracketLeft => "[",
        BracketRight => "]",
        Digit0 => "0",
        Digit1 => "1",
        Digit2 => "2",
        Digit3 => "3",
        Digit4 => "4",
        Digit5 => "5",
        Digit6 => "6",
        Equal => "=",
        Minus => "-",
        _ => return None,
    })
}
