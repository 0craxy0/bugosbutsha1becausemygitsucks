//! The BarOS desktop: a large glass clock over moving-water caustic light,
//! the date beneath it, and one frosted status lens. Nothing else: BarOS has
//! no apps yet, so it shows no launcher or windows that would do nothing.
//!
//! Buffers (allocated once in `new`, never freed):
//! - `wallpaper`: full-resolution caustics; also the sharp view through the clock.
//! - `frost`: quarter-size blurred wallpaper, seen through the status lens.
//! - `scene`: wallpaper + glass; the cursor is composited only on screen.
//! - `mask` / `height`: scratch for one glass shape at a time.
//!
//! Glass shapes never overlap, so sampling the wallpaper (not the scene)
//! through each one is exact. This module never calls firmware: `main`
//! passes in memory and facts, and only a GOP is used, for blits. That keeps
//! it renderable on a host (see `tools/preview`).

use core::fmt::Write;

use crate::font::{Font, CLOCK, DATE, UI, UI_STRONG};
use crate::gfx::{self, rgb, Backdrop, Canvas, Lens, RRect, Rect, BLACK, WHITE};
use crate::uefi::{AbsolutePointer, GraphicsOutput, SimplePointer, Status};

/// Smallest mode the layout is designed for.
pub const MIN_W: u32 = 800;
pub const MIN_H: u32 = 600;
/// Largest mode BarOS switches to; bounds memory and paint time.
pub const MAX_W: u32 = 1920;
pub const MAX_H: u32 = 1200;

/// Facts shown in the status lens, gathered by `main` from firmware.
pub struct Facts<'a> {
    pub watchdog_disabled: bool,
    /// Firmware vendor, already sanitized to printable ASCII.
    pub vendor: &'a str,
    pub firmware_revision: u32,
    /// Plain-language pointer status, e.g. "Pointer: tablet".
    pub pointers: &'a str,
    /// TSC ticks per millisecond, for the paint-time figure.
    pub tsc_per_ms: u64,
}

/// Wall-clock reading from the RTC.
#[derive(Clone, Copy, PartialEq)]
pub struct Clock {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
}

// ---------------------------------------------------------------- tokens

const ABYSS: u32 = rgb(0x02, 0x0b, 0x10);
const DEEP_WATER: u32 = rgb(0x06, 0x22, 0x2b);
const SHALLOWS: u32 = rgb(0x0b, 0x3b, 0x47);
const CAUSTIC: u32 = rgb(0x8f, 0xf5, 0xe4);

/// Clear glass: the numerals barely tint what they bend.
const CLOCK_GLASS: Lens = Lens { bevel: 24, refraction: 26, tint: WHITE, tint_alpha: 8, saturation: 270, shine: 256 };
const CLOCK_TRACKING: i32 = -6;
const CLOCK_SHADOW: ((i32, i32), u32) = ((8, 14), 120);

/// Frosted glass: dark enough behind text for comfortable contrast.
const STATUS_GLASS: Lens =
    Lens { bevel: 18, refraction: 12, tint: rgb(0x03, 0x16, 0x1c), tint_alpha: 120, saturation: 320, shine: 200 };
const STATUS_RADIUS: i32 = 22;
const STATUS_PAD: i32 = 24;
const STATUS_MARGIN: i32 = 32;
const STATUS_SHADOW: (i32, i32, u32) = (28, 10, 150); // spread, dy, strength
const STATUS_TITLE_GAP: i32 = 8;
const STATUS_LEADING: i32 = 24;
const STATUS_MAX_LINES: i32 = 5;

/// Height of the status lens holding `lines` body lines.
const fn status_height(lines: i32) -> i32 {
    2 * STATUS_PAD + UI_STRONG.height as i32 + STATUS_TITLE_GAP + lines * STATUS_LEADING - (STATUS_LEADING - UI.height as i32)
}

/// Classic arrow cursor: 'X' outline, '.' fill, ' ' transparent.
const CURSOR: [&[u8; 12]; 19] = [
    b"X           ", b"XX          ", b"X.X         ", b"X..X        ", b"X...X       ",
    b"X....X      ", b"X.....X     ", b"X......X    ", b"X.......X   ", b"X........X  ",
    b"X.........X ", b"X......XXXXX", b"X...X..X    ", b"X..XX..X    ", b"X.X  X..X   ",
    b"XX   X..X   ", b"X     X..X  ", b"      X..X  ", b"       XX   ",
];
const CURSOR_W: usize = 12;
const CURSOR_H: usize = 19;

// ---------------------------------------------------------------- layout

struct Layout {
    /// Where the clock's glass mask sits; wide enough for any "HH:MM".
    clock_region: Rect,
    /// Mask row at which clock glyph cells start (trims the empty ascent).
    clock_text_y: i32,
    date_y: i32,
    /// Rows [top, bottom) repainted when the minute changes.
    hero_rows: (usize, usize),
}

impl Layout {
    fn new(w: i32, h: i32) -> Self {
        let (ink_top, ink_bottom) = ink_rows(&CLOCK);
        let pad = CLOCK_GLASS.bevel as i32 + 4;
        let widest_digit = (b'0'..=b'9').map(|d| CLOCK.glyph(d).map_or(0, |(_, w)| w)).max().unwrap_or(0);
        let colon = CLOCK.glyph(b':').map_or(0, |(_, w)| w);
        let text_w = (4 * widest_digit + colon) as i32 + 4 * CLOCK_TRACKING;
        let ink_h = ink_bottom - ink_top;
        let mut region = Rect::new((w - text_w) / 2 - pad, h * 2 / 5 - ink_h / 2 - pad, text_w + 2 * pad, ink_h + 2 * pad);

        // Rows below the region's top that the hero repaints each minute.
        let date_offset = region.h - pad + 26;
        let (offset, _) = CLOCK_SHADOW;
        let extent = (date_offset + DATE.height as i32 + 8).max(region.h + offset.1);
        // The repaint must never touch the status lens (tallest case,
        // including its bevel and shadow), so lift the clock if needed.
        let status_top = h - STATUS_MARGIN - status_height(STATUS_MAX_LINES) - STATUS_GLASS.bevel as i32 - STATUS_SHADOW.0;
        region.y = region.y.min(status_top - extent).max(0);
        let top = region.y as usize;
        let bottom = ((region.y + extent) as usize).min(h as usize);
        Self { clock_region: region, clock_text_y: pad - ink_top, date_y: region.y + date_offset, hero_rows: (top, bottom) }
    }
}

/// First and last+1 rows that contain ink across all of `font`'s glyphs.
fn ink_rows(font: &Font) -> (i32, i32) {
    let (mut top, mut bottom) = (font.height, 0);
    for c in 0..=127u8 {
        let Some((glyph, width)) = font.glyph(c) else { continue };
        for row in 0..font.height {
            if glyph[row * width..(row + 1) * width].iter().any(|&a| a != 0) {
                top = top.min(row);
                bottom = bottom.max(row + 1);
            }
        }
    }
    (top as i32, bottom.max(top) as i32)
}

// ---------------------------------------------------------------- desktop

pub struct Desktop {
    w: usize,
    h: usize,
    layout: Layout,
    wallpaper: &'static mut [u32],
    scene: &'static mut [u32],
    frost: &'static mut [u32],
    frost_w: usize,
    frost_h: usize,
    mask: &'static mut [u32],
    height: &'static mut [u32],
    line: &'static mut [u32],
    cursor_buf: &'static mut [u32],
    cursor: Option<(i32, i32)>,
    clock: Option<Clock>,
}

const FROST_SCALE: usize = 4;

impl Desktop {
    /// Allocates every buffer up front through `alloc(pixel_count)`, which
    /// must return zeroed memory of exactly that length.
    pub fn new(
        w: usize,
        h: usize,
        mut alloc: impl FnMut(usize) -> Result<&'static mut [u32], Status>,
    ) -> Result<Self, Status> {
        assert!(
            (MIN_W as usize..=MAX_W as usize).contains(&w) && (MIN_H as usize..=MAX_H as usize).contains(&h),
            "resolution outside the supported range"
        );
        let layout = Layout::new(w as i32, h as i32);
        let (fw, fh) = Backdrop::dims(w, h, FROST_SCALE);
        // Scratch for one glass shape at a time: the clock region, or the
        // status lens (capped to half the screen width in `paint_status`).
        let clock = layout.clock_region;
        let mask_len = (w * h / 2).max(clock.w as usize * clock.h as usize);
        Ok(Self {
            w,
            h,
            layout,
            wallpaper: alloc(w * h)?,
            scene: alloc(w * h)?,
            frost: alloc(fw * fh)?,
            frost_w: fw,
            frost_h: fh,
            mask: alloc(mask_len)?,
            height: alloc(mask_len)?,
            line: alloc(w.max(h))?,
            cursor_buf: alloc(CURSOR_W * CURSOR_H)?,
            cursor: None,
            clock: None,
        })
    }

    /// The composed desktop (without cursor), row-major `w` x `h`.
    #[allow(dead_code)] // used by tools/preview
    pub fn scene(&self) -> &[u32] {
        self.scene
    }

    /// Paints the whole desktop into `scene` (not yet on screen).
    pub fn paint(&mut self, facts: &Facts, clock: Option<Clock>) {
        let start = rdtsc();
        paint_caustics(&mut Canvas::new(&mut *self.wallpaper, self.w, self.h));
        let mut frost = Backdrop { px: &mut *self.frost, w: self.frost_w, h: self.frost_h, scale: FROST_SCALE };
        frost.downsample(&Canvas::new(&mut *self.wallpaper, self.w, self.h));
        // Radius 4 on the 1/4 grid, 3 passes: roughly a 16 px Gaussian at full size.
        frost.blur(4, 3, self.line);

        self.scene.copy_from_slice(self.wallpaper);
        self.paint_hero(clock);
        let elapsed_ms = (rdtsc() - start) / facts.tsc_per_ms.max(1);
        self.paint_status(facts, elapsed_ms);
    }

    /// Clock + date. Assumes the hero rows of `scene` hold plain wallpaper.
    fn paint_hero(&mut self, clock: Option<Clock>) {
        self.clock = clock;
        let l = &self.layout;
        let mut c = Canvas::new(&mut *self.scene, self.w, self.h);
        let Some(t) = clock else {
            let msg = b"Firmware did not report the time";
            let x = (self.w as i32 - gfx::text_width(&DATE, msg, 0)) / 2;
            label(&mut c, &DATE, x, l.date_y, msg, 200);
            return;
        };

        // Glass numerals, centered in the clock region.
        let mut hhmm = Line::new();
        let _ = write!(hhmm, "{:02}:{:02}", t.hour, t.minute);
        let r = l.clock_region;
        let (rw, rh) = (r.w as usize, r.h as usize);
        let mask = &mut self.mask[..rw * rh];
        mask.fill(0);
        let tx = (r.w - gfx::text_width(&CLOCK, hhmm.as_bytes(), CLOCK_TRACKING)) / 2;
        gfx::text(&mut Canvas::new(mask, rw, rh), &CLOCK, tx, l.clock_text_y, hhmm.as_bytes(), WHITE, 256, CLOCK_TRACKING);
        let height = &mut self.height[..rw * rh];
        gfx::height_field(&self.mask[..rw * rh], height, rw, rh, CLOCK_GLASS.bevel, self.line);
        let (offset, strength) = CLOCK_SHADOW;
        gfx::height_shadow(&mut c, r, height, offset, strength);
        let sharp = Backdrop { px: &mut *self.wallpaper, w: self.w, h: self.h, scale: 1 };
        gfx::lens(&mut c, r, &self.mask[..rw * rh], height, &sharp, &CLOCK_GLASS);

        let mut date = Line::new();
        let _ = write!(date, "{}, {} {}", weekday(t.year, t.month, t.day), t.day, month_name(t.month));
        let x = (self.w as i32 - gfx::text_width(&DATE, date.as_bytes(), 0)) / 2;
        label(&mut c, &DATE, x, l.date_y, date.as_bytes(), 230);
    }

    /// Frosted lens in the bottom-left corner with what BarOS knows about itself.
    fn paint_status(&mut self, facts: &Facts, paint_ms: u64) {
        let mut lines: [Line; STATUS_MAX_LINES as usize] = Default::default();
        let _ = write!(lines[0], "Boot stage 0.2, running inside UEFI");
        let _ = write!(lines[1], "{} x {} display, painted in {} ms", self.w, self.h, paint_ms);
        let rev = facts.firmware_revision;
        let _ = write!(lines[2], "{} firmware {}.{}", facts.vendor, rev >> 16, rev & 0xffff);
        let _ = write!(lines[3], "{}", facts.pointers);
        let count = if facts.watchdog_disabled {
            4
        } else {
            let _ = write!(lines[4], "Watchdog still armed: firmware resets in ~5 min");
            5
        };

        const TITLE: &[u8] = b"BarOS";
        let text_w = lines[..count]
            .iter()
            .map(|l| gfx::text_width(&UI, l.as_bytes(), 0))
            .chain([gfx::text_width(&UI_STRONG, TITLE, 0)])
            .max()
            .unwrap_or(0);
        let pw = (text_w + 2 * STATUS_PAD).min(self.w as i32 / 2 - STATUS_MARGIN);
        let ph = status_height(count as i32);
        let panel = RRect::new(Rect::new(STATUS_MARGIN, self.h as i32 - STATUS_MARGIN - ph, pw, ph), STATUS_RADIUS);

        let bevel = STATUS_GLASS.bevel as i32;
        let region = panel.rect.grow(bevel);
        debug_assert!(
            (region.y - STATUS_SHADOW.0) as usize >= self.layout.hero_rows.1,
            "status lens overlaps the clock's repaint rows"
        );
        let (rw, rh) = (region.w as usize, region.h as usize);
        if rw * rh > self.mask.len() {
            return; // cannot happen for supported modes; skip rather than overrun
        }
        let mask = &mut self.mask[..rw * rh];
        mask.fill(0);
        let local = RRect::new(Rect::new(bevel, bevel, pw, ph), STATUS_RADIUS);
        gfx::fill(&mut Canvas::new(mask, rw, rh), local, WHITE, WHITE, 256);
        let height = &mut self.height[..rw * rh];
        gfx::height_field(&self.mask[..rw * rh], height, rw, rh, STATUS_GLASS.bevel, self.line);

        let mut c = Canvas::new(&mut *self.scene, self.w, self.h);
        let (spread, dy, strength) = STATUS_SHADOW;
        gfx::shadow(&mut c, panel, spread, dy, strength);
        let frost = Backdrop { px: &mut *self.frost, w: self.frost_w, h: self.frost_h, scale: FROST_SCALE };
        gfx::lens(&mut c, region, &self.mask[..rw * rh], height, &frost, &STATUS_GLASS);

        let (x, mut y) = (panel.rect.x + STATUS_PAD, panel.rect.y + STATUS_PAD);
        label(&mut c, &UI_STRONG, x, y, TITLE, 256);
        y += UI_STRONG.height as i32 + STATUS_TITLE_GAP;
        for (i, l) in lines[..count].iter().enumerate() {
            label(&mut c, &UI, x, y + i as i32 * STATUS_LEADING, l.as_bytes(), if i == 0 { 170 } else { 235 });
        }
    }

    pub fn present(&mut self, gop: &mut GraphicsOutput) {
        gop.blit(self.scene, self.w, (0, 0), (0, 0), self.w, self.h);
        self.show_cursor(gop);
    }

    /// Repaints the clock and date if the displayed minute changed.
    pub fn tick_clock(&mut self, clock: Clock, gop: &mut GraphicsOutput) {
        if self.clock == Some(clock) {
            return;
        }
        let (top, bottom) = self.layout.hero_rows;
        self.scene[top * self.w..bottom * self.w].copy_from_slice(&self.wallpaper[top * self.w..bottom * self.w]);
        self.paint_hero(Some(clock));
        gop.blit(self.scene, self.w, (0, top), (0, top), self.w, bottom - top);
        if self.cursor.is_some_and(|(_, y)| (top as i32..bottom as i32).contains(&y)) {
            self.show_cursor(gop);
        }
    }

    pub fn place_cursor(&mut self, gop: &mut GraphicsOutput, x: i32, y: i32) {
        let new = (x.clamp(0, self.w as i32 - 1), y.clamp(0, self.h as i32 - 1));
        if self.cursor == Some(new) {
            return;
        }
        if let Some(old) = self.cursor {
            let (cw, ch) = self.cursor_extent(old);
            gop.blit(self.scene, self.w, (old.0 as usize, old.1 as usize), (old.0 as usize, old.1 as usize), cw, ch);
        }
        self.cursor = Some(new);
        self.show_cursor(gop);
    }

    pub fn move_cursor(&mut self, gop: &mut GraphicsOutput, dx: i32, dy: i32) {
        let (x, y) = self.cursor.unwrap_or((self.w as i32 / 2, self.h as i32 / 2));
        self.place_cursor(gop, x + dx, y + dy);
    }

    /// Cursor size clipped to the screen edge.
    fn cursor_extent(&self, (x, y): (i32, i32)) -> (usize, usize) {
        (CURSOR_W.min(self.w - x as usize), CURSOR_H.min(self.h - y as usize))
    }

    /// Composites the cursor over the scene in a small buffer and blits only that.
    fn show_cursor(&mut self, gop: &mut GraphicsOutput) {
        let Some((x, y)) = self.cursor else { return };
        let (x, y) = (x as usize, y as usize);
        let (cw, ch) = self.cursor_extent((x as i32, y as i32));
        for row in 0..ch {
            for col in 0..cw {
                let under = self.scene[(y + row) * self.w + x + col];
                self.cursor_buf[row * CURSOR_W + col] = match CURSOR[row][col] {
                    b'X' => gfx::mix(under, BLACK, 220),
                    b'.' => WHITE,
                    _ => under,
                };
            }
        }
        gop.blit(self.cursor_buf, CURSOR_W, (0, 0), (x, y), cw, ch);
    }
}

// ---------------------------------------------------------------- caustics

/// sin over one period of 1024 steps, scaled to +-4096 (Bhaskara I
/// approximation, max error ~0.2%), built at compile time.
const SIN: [i32; 1024] = {
    let mut t = [0i32; 1024];
    let mut i = 0;
    while i < 512 {
        let x = i as i64;
        let p = x * (512 - x);
        let v = (4096 * 4 * p / (5 * 512 * 512 / 4 - p)) as i32;
        t[i] = v;
        t[i + 512] = -v;
        i += 1;
    }
    t
};

#[inline]
fn sin(phase: i32) -> i32 {
    SIN[(phase & 1023) as usize]
}

/// Brightness (0..=256) of one caustic layer: bright where a sum of
/// domain-warped waves crosses zero, which traces a net of thin curved lines
/// like sunlight focused by a rippling water surface.
#[inline]
fn caustic_layer(u: i32, v: i32) -> i32 {
    let u2 = u + (sin(v * 3 / 4 + 200) * 170 >> 12);
    let v2 = v + (sin(u * 5 / 6 + 500) * 170 >> 12);
    let s = sin(u2) + sin(v2 * 9 / 10 + u2 / 3) + sin((u2 - v2) * 2 / 3 + 333);
    let t = (3 * 4096 - s.abs()) * 256 / (3 * 4096);
    let t2 = t * t >> 8;
    let t4 = t2 * t2 >> 8;
    let t8 = t4 * t4 >> 8;
    t8 * t8 >> 8 // ^16: thin, sharp lines
}

/// Paints the wallpaper: deep water lit from above, two caustic layers at
/// different scales, ordered dithering to hide 8-bit banding.
fn paint_caustics(c: &mut Canvas) {
    const BAYER: [i32; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
    let (w, h) = (c.w as i32, c.h as i32);
    let long = w.max(h);
    let (cr, cg, cb) = (CAUSTIC >> 16 & 0xff, CAUSTIC >> 8 & 0xff, CAUSTIC & 0xff);
    for y in 0..h {
        // Light fades with depth; the ground darkens toward the bottom.
        let depth = y * 256 / h;
        let ground = gfx::mix(DEEP_WATER, ABYSS, depth as u32);
        let sunlight = 256 - depth * 3 / 4;
        let row = &mut c.px[(y * w) as usize..((y + 1) * w) as usize];
        for x in 0..w {
            // A soft pool of shallower water toward the top center.
            let (dx, dy) = ((x - w / 2) * 256 / long, (y - h / 5) * 256 / long);
            let pool = (256 - (dx * dx + dy * dy) * 3 / 256).max(0) as u32;
            let base = gfx::mix(ground, SHALLOWS, pool * 160 >> 8);

            let (u, v) = (x * 3400 / long, y * 3400 / long); // ~3.3 waves across
            let fine = caustic_layer(u * 2 + v / 3, v * 2 - u / 4 + 400);
            let light = (caustic_layer(u, v) * 300 + fine * 90) >> 8;
            // Slow swell: some patches catch the sun, others stay calm and dark.
            let swell = (sin(u / 3 + v / 5 + 150) + sin(v / 4 - u / 7 + 600) + 8192) >> 6; // 0..256
            let k = ((light * sunlight >> 8) * (64 + swell * 3 / 4) >> 8).clamp(0, 256) as u32;

            let (br, bg, bb) = (base >> 16 & 0xff, base >> 8 & 0xff, base & 0xff);
            let d = (BAYER[((y & 3) * 4 + (x & 3)) as usize] * 16 + 8) as u32; // 1/256 steps
            let ch = |b: u32, l: u32| ((b * (256 - k) + l * k + d) >> 8).min(255);
            row[x as usize] = rgb(ch(br, cr), ch(bg, cg), ch(bb, cb));
        }
    }
}

// ---------------------------------------------------------------- helpers

/// White text with a soft 1 px shadow, for legibility over glass and water.
fn label(c: &mut Canvas, font: &Font, x: i32, y: i32, s: &[u8], alpha: u32) {
    gfx::text(c, font, x + 1, y + 1, s, BLACK, alpha * 110 >> 8, 0);
    gfx::text(c, font, x, y, s, WHITE, alpha, 0);
}

fn month_name(month: u8) -> &'static str {
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
        "November", "December",
    ];
    MONTHS.get((month as usize).wrapping_sub(1)).copied().unwrap_or("?")
}

/// Day of the week (Sakamoto's method); out-of-range RTC values give "?".
fn weekday(year: u16, month: u8, day: u8) -> &'static str {
    const NAMES: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    const T: [u32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || year < 1600 {
        return "?";
    }
    let y = year as u32 - (month < 3) as u32;
    NAMES[((y + y / 4 - y / 100 + y / 400 + T[month as usize - 1] + day as u32) % 7) as usize]
}

/// Fixed-capacity ASCII line for formatting without an allocator.
/// Text past the capacity is dropped (and `write!` reports an error).
struct Line {
    buf: [u8; 96],
    len: usize,
}

impl Default for Line {
    fn default() -> Self {
        Self::new()
    }
}

impl Line {
    fn new() -> Self {
        Self { buf: [0; 96], len: 0 }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let room = self.buf.len() - self.len;
        let n = s.len().min(room);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        if n < s.len() { Err(core::fmt::Error) } else { Ok(()) }
    }
}

/// Time-stamp counter. Assumes an invariant TSC (true for VirtualBox, QEMU
/// and CPUs from roughly 2008 on); used only for timing, never for correctness.
pub fn rdtsc() -> u64 {
    // SAFETY: `rdtsc` has no side effects and is available on every x86_64 CPU.
    #[allow(unused_unsafe)]
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
}

/// Polls whichever pointer devices exist and moves the cursor.
pub fn poll_pointers(
    desktop: &mut Desktop,
    gop: &mut GraphicsOutput,
    absolute: &mut Option<&mut AbsolutePointer>,
    relative: &mut Option<&mut SimplePointer>,
) {
    if let Some(p) = absolute.as_deref_mut()
        && let Some((x, y)) = p.poll(desktop.w as u32, desktop.h as u32)
    {
        desktop.place_cursor(gop, x, y);
    }
    if let Some(p) = relative.as_deref_mut()
        && let Some((dx, dy)) = p.poll()
    {
        desktop.move_cursor(gop, dx, dy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekday_matches_known_dates() {
        assert_eq!(weekday(2026, 12, 9), "Wednesday");
        assert_eq!(weekday(2000, 1, 1), "Saturday");
        assert_eq!(weekday(2024, 2, 29), "Thursday");
        assert_eq!(weekday(2026, 13, 1), "?");
    }

    #[test]
    fn sin_table_hits_key_points() {
        assert_eq!(sin(0), 0);
        assert!((sin(256) - 4096).abs() <= 8, "sin(pi/2) = {}", sin(256));
        assert!((sin(768) + 4096).abs() <= 8);
    }
}
