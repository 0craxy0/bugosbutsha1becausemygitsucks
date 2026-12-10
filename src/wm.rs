//! Window manager and compositor (runs as task 0, the kernel's UI loop).
//!
//! Buffers: the desktop scene (desktop.rs), `glass` (the frosted view
//! every window sits on, computed once), `frame` (the composed screen) and
//! one pixel buffer per window. Only dirty rectangles are recomposed and
//! copied to the framebuffer; the cursor is drawn on the framebuffer alone.
//! Window glass is a straight copy from `glass` per row: no per-frame blur.

use alloc::vec;
use alloc::vec::Vec;

use crate::apps::{Action, App, UserWindow, POINTER_MOVE, POINTER_UP};
use crate::arch;
use crate::desktop::{Desktop, Facts, APPS, BUILT_IN};
use crate::font::UI;
use crate::gfx::{self, rgb, Canvas, RRect, Rect, BLACK, WHITE};
use crate::keymap::{Key, KeyEvent, Keyboard, Mouse};
use crate::ps2::{KEYBOARD, MOUSE};
use crate::task::{self, Reaped, SCHED};
use crate::uefi::Framebuffer;
use crate::{kernel, rtc};

pub const TITLE_H: i32 = 36;
/// Corner area that resizes a window, and the smallest window size.
const GRIP: i32 = 18;
const MIN_W: i32 = 320;
const MIN_H: i32 = 200;
const MAX_WINDOWS: usize = 12;
const RADIUS: i32 = 14;
const SHADOW: i32 = 18;
const SHADOW_DY: i32 = 8;
const CLOSE_W: i32 = 40;
const GLASS_TINT: u32 = rgb(0x03, 0x16, 0x1c);
const GLASS_ALPHA: u32 = 150;

/// Classic arrow cursor: 'X' outline, '.' fill, ' ' transparent.
const CURSOR: [&[u8; 12]; 19] = [
    b"X           ", b"XX          ", b"X.X         ", b"X..X        ", b"X...X       ",
    b"X....X      ", b"X.....X     ", b"X......X    ", b"X.......X   ", b"X........X  ",
    b"X.........X ", b"X......XXXXX", b"X...X..X    ", b"X..XX..X    ", b"X.X  X..X   ",
    b"XX   X..X   ", b"X     X..X  ", b"      X..X  ", b"       XX   ",
];
const CURSOR_W: i32 = 12;
const CURSOR_H: i32 = 19;

// ---------------------------------------------------------------- rects

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    (x0 < x1 && y0 < y1).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = ((a.x + a.w).max(b.x + b.w), (a.y + a.h).max(b.y + b.h));
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

/// Everything a window paints over: itself plus its shadow.
fn footprint(r: Rect) -> Rect {
    union(r, Rect::new(r.x - SHADOW, r.y - SHADOW + SHADOW_DY, r.w + 2 * SHADOW, r.h + 2 * SHADOW))
}

// ---------------------------------------------------------------- screen

/// The linear framebuffer. Pixels are written in its native byte order.
struct Screen {
    base: *mut u32,
    stride: usize,
    rgb_order: bool,
}

impl Screen {
    /// Copies rect `r` of `src` (row stride `src_w`, positioned at `origin`
    /// in screen space) to the screen. `r` must lie within both.
    fn blit(&mut self, src: &[u32], src_w: usize, origin: (i32, i32), r: Rect) {
        for y in r.y..r.y + r.h {
            let s = (y - origin.1) as usize * src_w + (r.x - origin.0) as usize;
            let row = &src[s..s + r.w as usize];
            // SAFETY: (r.x.., y) is on screen, so the write stays inside the framebuffer.
            let dst = unsafe { self.base.add(y as usize * self.stride + r.x as usize) };
            if self.rgb_order {
                for (i, &p) in row.iter().enumerate() {
                    let swapped = (p & 0xff) << 16 | (p & 0xff00) | (p >> 16 & 0xff);
                    // SAFETY: as above, i < r.w.
                    unsafe { dst.add(i).write_volatile(swapped) };
                }
            } else {
                // SAFETY: as above; source and framebuffer never overlap.
                unsafe { core::ptr::copy_nonoverlapping(row.as_ptr(), dst, row.len()) };
            }
        }
    }
}

// ---------------------------------------------------------------- windows

struct Window {
    id: usize,
    rect: Rect,
    app: App,
    buf: Vec<u32>,
    /// Pixels need re-rendering (content changed, moved, or focus changed).
    stale: bool,
}

impl Window {
    fn close_box(&self) -> Rect {
        Rect::new(self.rect.x + self.rect.w - CLOSE_W, self.rect.y, CLOSE_W, TITLE_H)
    }

    /// Paints glass, title bar, rim and the app's content into `buf`.
    fn render(&mut self, glass: &[u32], sw: usize, sh: usize, focused: bool) {
        let (w, h) = (self.rect.w as usize, self.rect.h as usize);
        self.buf.resize(w * h, 0);
        let on_screen_x = self.rect.x >= 0 && self.rect.x as usize + w <= sw;
        for y in 0..h {
            let gy = (self.rect.y + y as i32).clamp(0, sh as i32 - 1) as usize;
            let row = &mut self.buf[y * w..(y + 1) * w];
            if on_screen_x {
                let g = gy * sw + self.rect.x as usize;
                row.copy_from_slice(&glass[g..g + w]);
            } else {
                for (x, p) in row.iter_mut().enumerate() {
                    let gx = (self.rect.x + x as i32).clamp(0, sw as i32 - 1) as usize;
                    *p = glass[gy * sw + gx];
                }
            }
        }
        let mut c = Canvas::new(&mut self.buf, w, h);
        let (wi, hi) = (w as i32, h as i32);
        // Title bar: a touch lighter, with a hairline under it.
        gfx::fill(&mut c, RRect::new(Rect::new(0, 0, wi, TITLE_H), 0), WHITE, WHITE, if focused { 18 } else { 8 });
        gfx::fill(&mut c, RRect::new(Rect::new(0, TITLE_H - 1, wi, 1), 0), WHITE, WHITE, 40);
        let ty = (TITLE_H - UI.height as i32) / 2;
        let title = self.app.title();
        let tw = gfx::text_width(&UI, title.as_bytes(), 0);
        let alpha = if focused { 240 } else { 140 };
        gfx::text(&mut c, &UI, (wi - tw) / 2 + 1, ty + 1, title.as_bytes(), BLACK, 90, 0);
        gfx::text(&mut c, &UI, (wi - tw) / 2, ty, title.as_bytes(), WHITE, alpha, 0);
        let xw = gfx::text_width(&UI, b"x", 0);
        gfx::text(&mut c, &UI, wi - CLOSE_W + (CLOSE_W - xw) / 2, ty - 1, b"x", WHITE, alpha * 3 / 4, 0);
        // 1 px rim: brighter along the top edge, where the light comes from.
        gfx::fill(&mut c, RRect::new(Rect::new(0, 0, wi, 1), 0), WHITE, WHITE, 90);
        gfx::fill(&mut c, RRect::new(Rect::new(0, 1, 1, hi - 1), 0), WHITE, WHITE, 36);
        gfx::fill(&mut c, RRect::new(Rect::new(wi - 1, 1, 1, hi - 1), 0), WHITE, WHITE, 36);
        gfx::fill(&mut c, RRect::new(Rect::new(0, hi - 1, wi, 1), 0), WHITE, WHITE, 24);
        self.app.draw(&mut c, Rect::new(0, TITLE_H, wi, hi - TITLE_H), focused);
        // Resize grip: three short diagonal strokes in the bottom-right corner.
        for k in 1..=3 {
            let d = 4 * k;
            for i in 0..d - 1 {
                gfx::fill(&mut c, RRect::new(Rect::new(wi - 8 - i, hi - 8 - (d - 2 - i), 1, 1), 0), WHITE, WHITE, 70);
            }
        }
        self.stale = false;
    }
}

// ---------------------------------------------------------------- manager

pub struct Wm {
    screen: Screen,
    w: usize,
    h: usize,
    desktop: Desktop,
    glass: Vec<u32>,
    frame: Vec<u32>,
    /// Bottom to top; the last window has focus.
    windows: Vec<Window>,
    next_id: usize,
    dirty: Vec<Rect>,
    cursor: (i32, i32),
    cursor_drawn: Option<(i32, i32)>,
    cursor_buf: Vec<u32>,
    show_cursor: bool,
    left_down: bool,
    /// Launcher entry under the cursor (highlighted).
    hover: Option<usize>,
    /// Window being dragged and the grab offset inside it (or, when
    /// `resizing`, from the cursor to the window's bottom-right corner).
    drag: Option<(usize, i32, i32)>,
    resizing: bool,
    /// Window whose content was pressed: gets the motion until release.
    grab: Option<usize>,
    keyboard: Keyboard,
    mouse: Mouse,
    last_second: u64,
    reaped: Vec<Reaped>,
}

fn leak_pixels(n: usize) -> Option<&'static mut [u32]> {
    Some(vec![0u32; n].leak())
}

impl Wm {
    pub fn new(fb: Framebuffer, memory_mib: u64, mouse: bool, wheel: bool) -> Self {
        let (w, h) = (fb.width, fb.height);
        let mut desktop = Desktop::new(w, h, leak_pixels).expect("out of memory for the desktop");
        desktop.paint(&Facts { memory_mib }, rtc::now().map(|t| t.clock));
        let mut glass = vec![0u32; w * h];
        desktop.frosted(&mut glass, GLASS_TINT, GLASS_ALPHA);
        let mut wm = Self {
            screen: Screen { base: fb.base as *mut u32, stride: fb.stride, rgb_order: fb.rgb_order },
            w,
            h,
            frame: desktop.scene().to_vec(),
            desktop,
            glass,
            windows: Vec::new(),
            next_id: 1,
            dirty: Vec::new(),
            cursor: (w as i32 / 2, h as i32 / 2),
            cursor_drawn: None,
            cursor_buf: vec![0; (CURSOR_W * CURSOR_H) as usize],
            show_cursor: mouse,
            left_down: false,
            hover: None,
            drag: None,
            resizing: false,
            grab: None,
            keyboard: Keyboard::default(),
            mouse: Mouse::new(wheel),
            last_second: 0,
            reaped: Vec::new(),
        };
        wm.dirty.push(Rect::new(0, 0, w as i32, h as i32));
        wm.open(0); // start with a terminal, so the keyboard does something at once
        wm.flush();
        wm
    }

    fn screen_rect(&self) -> Rect {
        Rect::new(0, 0, self.w as i32, self.h as i32)
    }

    fn mark(&mut self, r: Rect) {
        if let Some(r) = intersect(r, self.screen_rect()) {
            self.dirty.push(r);
        }
    }

    fn focused_id(&self) -> Option<usize> {
        self.windows.last().map(|w| w.id)
    }

    /// Opens launcher entry `index` (see `desktop::APPS`): a built-in app in
    /// a new window, or a program (which opens its own; its text output has
    /// no terminal and is dropped).
    fn open(&mut self, index: usize) {
        if index >= BUILT_IN {
            if self.windows.len() >= MAX_WINDOWS {
                return; // no room for its window
            }
            let name = APPS[index].to_ascii_lowercase();
            if let Some(p) = crate::programs::find(&name)
                && let Err(e) = task::spawn(p.name, p.elf, usize::MAX, "")
            {
                crate::kprintln!("launcher: cannot start {}: {e}", p.name);
            }
            return;
        }
        let id = self.next_id;
        self.open_app(App::new(index, id));
    }

    /// Opens `app` in a new window (its id is `self.next_id`). Beyond
    /// MAX_WINDOWS it does nothing: each window holds a full pixel buffer.
    fn open_app(&mut self, app: App) {
        if self.windows.len() >= MAX_WINDOWS {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let (ww, wh) = app.size();
        let (ww, wh) = (ww.min(self.w as i32 - 40), wh.min(self.h as i32 - 40));
        let k = (self.windows.len() % 6) as i32;
        // Centered, cascading by 32 px per open window, always fully on screen.
        let x = ((self.w as i32 - ww) / 2 + k * 32).min(self.w as i32 - ww);
        let y = (self.h as i32 / 10 + k * 32).min(self.h as i32 - wh);
        let rect = Rect::new(x, y, ww, wh);
        self.unfocus_top();
        self.windows.push(Window { id, rect, app, buf: Vec::new(), stale: true });
        self.mark(footprint(rect));
    }

    fn unfocus_top(&mut self) {
        if let Some(top) = self.windows.last_mut() {
            top.stale = true;
        }
    }

    fn close(&mut self, id: usize) {
        let Some(i) = self.windows.iter().position(|w| w.id == id) else { return };
        let win = self.windows.remove(i);
        for pid in task::pids_owned_by(id) {
            task::kill(pid, "");
        }
        if let App::User(u) = &win.app {
            task::kill(u.pid, "");
        }
        self.mark(footprint(win.rect));
        if let Some(top) = self.windows.last_mut() {
            top.stale = true;
        }
    }

    fn raise(&mut self, i: usize) {
        if i + 1 == self.windows.len() {
            return;
        }
        self.unfocus_top();
        let mut win = self.windows.remove(i);
        win.stale = true;
        self.windows.push(win);
    }

    /// Moves the bottom-right corner of window `id` to (`right`, `bottom`).
    fn resize_window(&mut self, id: usize, right: i32, bottom: i32) {
        let (sw, sh) = (self.w as i32, self.h as i32);
        let Some(win) = self.windows.iter_mut().find(|w| w.id == id) else { return };
        let w = (right - win.rect.x).clamp(MIN_W, sw);
        let h = (bottom - win.rect.y).clamp(MIN_H, sh);
        if (w, h) == (win.rect.w, win.rect.h) {
            return;
        }
        let old = win.rect;
        win.rect.w = w;
        win.rect.h = h;
        win.stale = true;
        let new = win.rect;
        self.mark(footprint(old));
        self.mark(footprint(new));
    }

    fn move_window(&mut self, id: usize, x: i32, y: i32) {
        let (sw, sh) = (self.w as i32, self.h as i32);
        let Some(win) = self.windows.iter_mut().find(|w| w.id == id) else { return };
        // Keep part of the title bar reachable.
        let x = x.clamp(80 - win.rect.w, sw - 80);
        let y = y.clamp(0, sh - TITLE_H);
        if (x, y) == (win.rect.x, win.rect.y) {
            return;
        }
        let old = win.rect;
        win.rect.x = x;
        win.rect.y = y;
        win.stale = true;
        let new = win.rect;
        self.mark(footprint(old));
        self.mark(footprint(new));
    }

    fn apply(&mut self, id: usize, action: Action) {
        match action {
            Action::None => {}
            Action::Redraw => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == id) {
                    w.stale = true;
                }
            }
            Action::Open(index) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == id) {
                    w.stale = true;
                }
                self.open(index);
            }
            Action::Edit(file) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == id) {
                    w.stale = true;
                }
                self.open_app(App::Notes(crate::apps::Notes::open(&file)));
            }
            Action::Close => self.close(id),
        }
    }

    // ------------------------------------------------------------ input

    fn on_key(&mut self, ev: KeyEvent) {
        match ev.key {
            Key::F(n @ 1..=6) if !ev.alt => self.open(n as usize - 1),
            Key::F(4) if ev.alt => {
                if let Some(id) = self.focused_id() {
                    self.close(id);
                }
            }
            Key::Tab if ev.alt => {
                if self.windows.len() > 1 {
                    self.raise(0); // bottom window to the top: cycles through all of them
                }
            }
            _ => {
                let Some(win) = self.windows.last_mut() else { return };
                let id = win.id;
                let action = win.app.key(ev);
                self.apply(id, action);
            }
        }
    }

    fn on_click(&mut self) {
        let (x, y) = self.cursor;
        let hit = self.windows.iter().rposition(|w| contains(w.rect, x, y));
        if let Some(i) = hit {
            let (id, rect) = (self.windows[i].id, self.windows[i].rect);
            if contains(self.windows[i].close_box(), x, y) {
                self.close(id);
                return;
            }
            self.raise(i);
            if y < rect.y + TITLE_H {
                self.drag = Some((id, x - rect.x, y - rect.y));
                self.resizing = false;
            } else if x >= rect.x + rect.w - GRIP && y >= rect.y + rect.h - GRIP {
                self.drag = Some((id, rect.x + rect.w - x, rect.y + rect.h - y));
                self.resizing = true;
            } else {
                let win = self.windows.last_mut().expect("just raised");
                let action = win.app.click(x - rect.x, y - rect.y - TITLE_H);
                self.grab = Some(id);
                self.apply(id, action);
            }
        } else if let Some(index) = self.desktop.launcher_hit(x, y) {
            self.open(index);
        }
    }

    fn poll_input(&mut self) {
        while let Some(b) = KEYBOARD.with(|r| r.pop()) {
            if let Some(ev) = self.keyboard.feed(b) {
                self.on_key(ev);
            }
        }
        let mut moved = false;
        while let Some(b) = MOUSE.with(|r| r.pop()) {
            let Some(ev) = self.mouse.feed(b) else { continue };
            self.show_cursor = true;
            if ev.dx != 0 || ev.dy != 0 {
                let (x, y) = self.cursor;
                self.cursor = ((x + ev.dx).clamp(0, self.w as i32 - 1), (y + ev.dy).clamp(0, self.h as i32 - 1));
                moved = true;
            }
            if ev.left && !self.left_down {
                self.on_click();
            } else if !ev.left {
                self.drag = None;
                if let Some(id) = self.grab.take() {
                    self.pointer(id, POINTER_UP);
                }
            } else if (ev.dx, ev.dy) != (0, 0)
                && let Some(id) = self.grab
            {
                self.pointer(id, POINTER_MOVE);
            }
            self.left_down = ev.left;
            if ev.wheel != 0 {
                self.on_wheel(ev.wheel);
            }
        }
        if moved && let Some((id, gx, gy)) = self.drag {
            if self.resizing {
                self.resize_window(id, self.cursor.0 + gx, self.cursor.1 + gy);
            } else {
                self.move_window(id, self.cursor.0 - gx, self.cursor.1 - gy);
            }
        }
    }

    /// Sends a pointer event at the cursor to window `id`'s app.
    fn pointer(&mut self, id: usize, kind: u8) {
        let Some(win) = self.windows.iter_mut().find(|w| w.id == id) else { return };
        let (x, y) = (self.cursor.0 - win.rect.x, self.cursor.1 - win.rect.y - TITLE_H);
        win.app.pointer(kind, x, y);
    }

    /// The wheel scrolls the window under the cursor, focused or not.
    fn on_wheel(&mut self, clicks: i32) {
        let (x, y) = self.cursor;
        let Some(win) = self.windows.iter_mut().rev().find(|w| contains(w.rect, x, y)) else { return };
        let id = win.id;
        let action = win.app.wheel(clicks);
        self.apply(id, action);
    }

    fn update_hover(&mut self) {
        let (x, y) = self.cursor;
        let covered = self.windows.iter().any(|w| contains(footprint(w.rect), x, y));
        let hover = if covered { None } else { self.desktop.launcher_hit(x, y) };
        if hover != self.hover {
            for i in [self.hover, hover].into_iter().flatten() {
                self.mark(self.desktop.launcher_rect(i));
            }
            self.hover = hover;
        }
    }

    // ------------------------------------------------------------ processes

    fn poll_tasks(&mut self) {
        let windows = &mut self.windows;
        task::collect(
            |owner, pid, bytes, notice| {
                if let Some(w) = windows.iter_mut().find(|w| w.id == owner) {
                    w.app.output(bytes, notice);
                    w.stale = true;
                } else {
                    // No terminal (started from the launcher): keep it in the serial log.
                    let text = alloc::string::String::from_utf8_lossy(&bytes[..bytes.len().min(512)]);
                    crate::kprintln!("pid {pid}: {}", text.trim_end());
                }
            },
            &mut self.reaped,
        );
        for r in core::mem::take(&mut self.reaped) {
            if let Some(w) = self.windows.iter_mut().find(|w| w.id == r.owner) {
                w.app.exited(r.pid, r.code);
                w.stale = true;
            }
            // A program's own window closes with it.
            if let Some(w) = self.windows.iter().find(|w| matches!(&w.app, App::User(u) if u.pid == r.pid)) {
                self.close(w.id);
            }
        }
        self.poll_gfx();
    }

    /// Opens windows user programs asked for and copies their new frames.
    fn poll_gfx(&mut self) {
        let mut opens = Vec::new();
        let windows = &mut self.windows;
        task::gfx_poll(|pid, _owner, g| {
            if !g.opened {
                g.opened = true;
                opens.push((pid, UserWindow::new(pid, g.w, g.h, &g.title)));
            } else if g.fresh
                && let Some(win) = windows.iter_mut().find(|w| matches!(&w.app, App::User(u) if u.pid == pid))
                && let App::User(u) = &mut win.app
            {
                u.pixels.copy_from_slice(&g.pixels);
                g.fresh = false;
                win.stale = true;
            }
        });
        for (pid, u) in opens {
            if self.windows.len() >= MAX_WINDOWS {
                // No room: a program without its window would only burn CPU.
                task::kill(pid, "no room for another window\n");
                continue;
            }
            self.open_app(App::User(u)); // its first frame is copied on the next poll
        }
    }

    fn poll_clock(&mut self) {
        let now = task::uptime_ms();
        if now < self.last_second + 1000 && self.last_second != 0 {
            return;
        }
        self.last_second = now;
        if let Some(t) = rtc::now()
            && let Some((top, bottom)) = self.desktop.set_clock(t.clock)
        {
            self.mark(Rect::new(0, top as i32, self.w as i32, (bottom - top) as i32));
        }
        for w in &mut self.windows {
            if w.app.tick() {
                w.stale = true;
            }
        }
    }

    // ------------------------------------------------------------ drawing

    fn render_windows(&mut self) {
        let n = self.windows.len();
        let mut changed = Vec::new();
        for (i, win) in self.windows.iter_mut().enumerate() {
            if win.stale {
                win.render(&self.glass, self.w, self.h, i + 1 == n);
                changed.push(win.rect);
            }
        }
        for r in changed {
            self.mark(r);
        }
    }

    /// Recomposes one rectangle of `frame`: desktop, then each window's shadow and body.
    fn compose(&mut self, d: Rect) {
        let w = self.w;
        for y in d.y..d.y + d.h {
            let s = y as usize * w + d.x as usize;
            self.frame[s..s + d.w as usize].copy_from_slice(&self.desktop.scene()[s..s + d.w as usize]);
        }
        if let Some(i) = self.hover {
            let hr = self.desktop.launcher_rect(i);
            let rr = RRect::new(hr, 8);
            if let Some(o) = intersect(hr, d) {
                for y in o.y..o.y + o.h {
                    for x in o.x..o.x + o.w {
                        let a = gfx::coverage(rr.dist(x, y)) * 28 >> 8;
                        let p = &mut self.frame[y as usize * w + x as usize];
                        *p = gfx::mix(*p, WHITE, a);
                    }
                }
            }
        }
        for win in &self.windows {
            let r = win.rect;
            let rr = RRect::new(r, RADIUS);
            // Shadow, only outside the window (the body covers the rest).
            let shifted = RRect::new(Rect { y: r.y + SHADOW_DY, ..r }, RADIUS);
            if let Some(s) = intersect(footprint(r), d) {
                for y in s.y..s.y + s.h {
                    // Columns the opaque body will cover anyway: all of the
                    // window's width on middle rows, all but the corners on
                    // the first and last RADIUS rows.
                    let ly = y - r.y;
                    let (skip0, skip1) = if ly >= RADIUS && ly < r.h - RADIUS {
                        (r.x, r.x + r.w)
                    } else if ly >= 0 && ly < r.h {
                        (r.x + RADIUS, r.x + r.w - RADIUS)
                    } else {
                        (0, 0)
                    };
                    for x in s.x..s.x + s.w {
                        if x >= skip0 && x < skip1 {
                            continue;
                        }
                        let dist = shifted.dist(x, y);
                        let f = ((SHADOW * 16 - dist) * 256 / (SHADOW * 32)).clamp(0, 256) as u32;
                        let a = (f * f >> 8) * 150 >> 8;
                        if a > 0 {
                            let p = &mut self.frame[y as usize * w + x as usize];
                            *p = gfx::mix(*p, BLACK, a);
                        }
                    }
                }
            }
            // Body, with anti-aliased corners.
            let Some(b) = intersect(r, d) else { continue };
            let ww = r.w as usize;
            for y in b.y..b.y + b.h {
                let ly = y - r.y;
                let src = &win.buf[ly as usize * ww..(ly as usize + 1) * ww];
                let row = &mut self.frame[y as usize * w..(y as usize + 1) * w];
                let corner_row = ly < RADIUS || ly >= r.h - RADIUS;
                for x in b.x..b.x + b.w {
                    let lx = x - r.x;
                    let p = src[lx as usize];
                    if corner_row && (lx < RADIUS || lx >= r.w - RADIUS) {
                        let a = gfx::coverage(rr.dist(x, y));
                        if a > 0 {
                            row[x as usize] = gfx::mix(row[x as usize], p, a);
                        }
                    } else {
                        row[x as usize] = p;
                    }
                }
            }
        }
    }

    fn flush(&mut self) {
        self.update_hover(); // windows may have opened, closed or moved under the cursor
        self.render_windows();
        let mut dirty = core::mem::take(&mut self.dirty);
        // Many small rects: one bounding box is cheaper than recomposing overlaps.
        if dirty.len() > 8 {
            let all = dirty.iter().copied().reduce(union).expect("non-empty");
            dirty = vec![all];
        }
        let cursor_rect = |p: (i32, i32)| Rect::new(p.0, p.1, CURSOR_W, CURSOR_H);
        let mut cursor_hit = false;
        for &d in &dirty {
            self.compose(d);
            self.screen.blit(&self.frame, self.w, (0, 0), d);
            cursor_hit |= self.cursor_drawn.is_some_and(|c| intersect(cursor_rect(c), d).is_some());
        }
        if self.show_cursor && (cursor_hit || self.cursor_drawn != Some(self.cursor)) {
            if let Some(old) = self.cursor_drawn
                && let Some(r) = intersect(cursor_rect(old), self.screen_rect())
            {
                self.screen.blit(&self.frame, self.w, (0, 0), r);
            }
            self.draw_cursor();
        }
    }

    fn draw_cursor(&mut self) {
        let (x, y) = self.cursor;
        let Some(r) = intersect(Rect::new(x, y, CURSOR_W, CURSOR_H), self.screen_rect()) else { return };
        for row in 0..r.h {
            for col in 0..r.w {
                let under = self.frame[(y + row) as usize * self.w + (x + col) as usize];
                self.cursor_buf[(row * CURSOR_W + col) as usize] = match CURSOR[row as usize][col as usize] {
                    b'X' => gfx::mix(under, BLACK, 220),
                    b'.' => WHITE,
                    _ => under,
                };
            }
        }
        self.screen.blit(&self.cursor_buf, CURSOR_W as usize, (x, y), r);
        self.cursor_drawn = Some(self.cursor);
    }

    /// The UI loop: input, process output, clock, redraw, then idle or yield.
    pub fn run(&mut self) -> ! {
        loop {
            self.poll_input();
            self.poll_tasks();
            self.poll_clock();
            self.flush();
            // Sleep only if nothing is pending: check with interrupts off so a
            // byte arriving in between still wakes the `hlt` (sti; hlt is atomic).
            arch::disable_interrupts();
            let idle = KEYBOARD.with(|r| r.is_empty()) && MOUSE.with(|r| r.is_empty());
            let user = SCHED.with(|s| s.user_ready());
            if user {
                arch::enable_interrupts();
                kernel::yield_now();
            } else if idle {
                task::IDLE.store(true, core::sync::atomic::Ordering::Relaxed);
                arch::enable_and_halt();
                task::IDLE.store(false, core::sync::atomic::Ordering::Relaxed);
            } else {
                arch::enable_interrupts();
            }
        }
    }
}

/// Launcher names, re-exported for `open <app>` in the terminal.
pub fn app_index(name: &str) -> Option<usize> {
    let name = name.trim();
    APPS.iter().position(|a| a.eq_ignore_ascii_case(name)).or(match name {
        "term" | "terminal" => Some(0),
        "notes" => Some(1),
        "monitor" | "sysmon" | "top" => Some(2),
        _ => None,
    })
}
