//! The BarOS desktop: a large glass clock over moving-water caustic light,
//! the date beneath it, and one frosted lens that is also the app launcher.
//! Windows, the cursor and input live in the kernel's window manager (wm.rs);
//! this module only paints the scene underneath them.
//!
//! Buffers (allocated once in `new`, never freed):
//! - `wallpaper`: full-resolution caustics; also the sharp view through the clock.
//! - `frost`: quarter-size blurred wallpaper, seen through the status lens.
//! - `scene`: wallpaper + glass; the window manager composites over it.
//! - `mask` / `height`: scratch for one glass shape at a time.
//!
//! Glass shapes never overlap, so sampling the wallpaper (not the scene)
//! through each one is exact. This module has no kernel or firmware
//! dependencies, which keeps it renderable on a host (see `tools/preview`).

use alloc::vec::Vec;
use core::fmt::Write;

use crate::font::{Font, CLOCK, DATE, UI, UI_STRONG};
use crate::gfx::{self, rgb, Backdrop, Canvas, Lens, RRect, Rect, BLACK, WHITE};

/// Smallest mode the layout is designed for.
pub const MIN_W: u32 = 800;
pub const MIN_H: u32 = 600;
/// Largest mode BarOS switches to; bounds memory and paint time.
pub const MAX_W: u32 = 1920;
pub const MAX_H: u32 = 1200;

/// Facts shown in the launcher's footer.
pub struct Facts {
    pub memory_mib: u64,
}

/// Launcher entries, in order; F1.. open them too. The first three are
/// built-in apps; the rest start the user program of that name (lowercase).
pub const APPS: [&str; 6] = ["Terminal", "Notes", "System monitor", "Paint", "Eel", "Life"];
/// How many `APPS` are built in (the rest are programs).
pub const BUILT_IN: usize = 3;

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
/// Launcher entries plus the facts line.
const STATUS_MAX_LINES: i32 = APPS.len() as i32 + 1;

/// Height of the status lens holding `lines` body lines.
const fn status_height(lines: i32) -> i32 {
    2 * STATUS_PAD + UI_STRONG.height as i32 + STATUS_TITLE_GAP + lines * STATUS_LEADING - (STATUS_LEADING - UI.height as i32)
}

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
    clock: Option<Clock>,
    /// Hit boxes of the launcher entries, in screen coordinates.
    launcher: [Rect; APPS.len()],
}

const FROST_SCALE: usize = 4;

impl Desktop {
    /// Allocates every buffer up front through `alloc(pixel_count)`, which
    /// must return zeroed memory of exactly that length.
    pub fn new(
        w: usize,
        h: usize,
        mut alloc: impl FnMut(usize) -> Option<&'static mut [u32]>,
    ) -> Option<Self> {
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
        Some(Self {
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
            clock: None,
            launcher: [Rect::new(0, 0, 0, 0); APPS.len()],
        })
    }

    /// The composed desktop (no windows, no cursor), row-major `w` x `h`.
    pub fn scene(&self) -> &[u32] {
        self.scene
    }

    /// Fills `out` (`w` x `h`) with the frosted view used behind windows:
    /// the blurred wallpaper, upscaled smoothly and pulled toward `tint`.
    pub fn frosted(&mut self, out: &mut [u32], tint: u32, alpha: u32) {
        let grid = Backdrop { px: &mut *self.frost, w: self.frost_w, h: self.frost_h, scale: FROST_SCALE };
        let w = self.w;
        let mut rows = grid.row_sampler(w);
        for (y, row) in out[..w * self.h].chunks_exact_mut(w).enumerate() {
            rows.sample_row(&grid, y as i32 * 16 + 8, |x, c| row[x] = gfx::mix(c, tint, alpha));
        }
    }

    /// Screen rectangle of launcher entry `i` (for hover highlights).
    pub fn launcher_rect(&self, i: usize) -> Rect {
        self.launcher[i]
    }

    /// Index into `APPS` of the launcher entry at (x, y), if any.
    pub fn launcher_hit(&self, x: i32, y: i32) -> Option<usize> {
        self.launcher.iter().position(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
    }

    /// Paints the whole desktop into `scene` (not yet on screen).
    pub fn paint(&mut self, facts: &Facts, clock: Option<Clock>) {
        paint_caustics(&mut Canvas::new(&mut *self.wallpaper, self.w, self.h));
        let mut frost = Backdrop { px: &mut *self.frost, w: self.frost_w, h: self.frost_h, scale: FROST_SCALE };
        frost.downsample(&Canvas::new(&mut *self.wallpaper, self.w, self.h));
        // Radius 4 on the 1/4 grid, 3 passes: roughly a 16 px Gaussian at full size.
        frost.blur(4, 3, self.line);

        self.scene.copy_from_slice(self.wallpaper);
        self.paint_hero(clock);
        self.paint_launcher(facts);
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

    /// Frosted lens in the bottom-left corner: the app launcher.
    fn paint_launcher(&mut self, facts: &Facts) {
        let mut lines: [Line; STATUS_MAX_LINES as usize] = Default::default();
        for (line, app) in lines.iter_mut().zip(APPS) {
            let _ = write!(line, "{app}");
        }
        let _ = write!(lines[APPS.len()], "{} x {}, {} MiB RAM", self.w, self.h, facts.memory_mib);
        let count = APPS.len() + 1;
        const HINT_GAP: i32 = 40;
        let hint_w = gfx::text_width(&UI, b"F0", 0) + HINT_GAP;

        const TITLE: &[u8] = b"BarOS";
        let text_w = lines[..count]
            .iter()
            .map(|l| gfx::text_width(&UI, l.as_bytes(), 0) + hint_w)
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
        let right = panel.rect.x + pw - STATUS_PAD;
        for (i, l) in lines[..count].iter().enumerate() {
            let ly = y + i as i32 * STATUS_LEADING;
            if i < APPS.len() {
                label(&mut c, &UI, x, ly, l.as_bytes(), 240);
                let hint = [b'F', b'1' + i as u8];
                label(&mut c, &UI, right - gfx::text_width(&UI, &hint, 0), ly, &hint, 130);
                let pad = STATUS_PAD / 2;
                let top = ly - (STATUS_LEADING - UI.height as i32) / 2;
                self.launcher[i] = Rect::new(panel.rect.x + pad, top, pw - 2 * pad, STATUS_LEADING);
            } else {
                label(&mut c, &UI, x, ly + 6, l.as_bytes(), 150);
            }
        }
    }

    /// Repaints the clock and date if the displayed minute changed.
    /// Returns the screen rows [top, bottom) that changed.
    pub fn set_clock(&mut self, clock: Clock) -> Option<(usize, usize)> {
        if self.clock == Some(clock) {
            return None;
        }
        let (top, bottom) = self.layout.hero_rows;
        self.scene[top * self.w..bottom * self.w].copy_from_slice(&self.wallpaper[top * self.w..bottom * self.w]);
        self.paint_hero(Some(clock));
        Some((top, bottom))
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

/// One caustic layer at (u, v) is `caustic_warped(u + warp_u(v), v + warp_v(u))`:
/// domain-warped waves, bright where their sum crosses zero, which traces a
/// net of thin curved lines like sunlight focused by a rippling water surface.
/// The warps are separate so a caller can hoist whichever depends only on
/// the row or only on the column.
#[inline]
fn warp_u(v: i32) -> i32 {
    sin(v * 3 / 4 + 200) * 170 >> 12
}

#[inline]
fn warp_v(u: i32) -> i32 {
    sin(u * 5 / 6 + 500) * 170 >> 12
}

#[inline]
fn caustic_warped(u2: i32, v2: i32) -> i32 {
    caustic_sum(sin(u2) + sin(v2 * 9 / 10 + u2 / 3) + sin((u2 - v2) * 2 / 3 + 333))
}

#[inline]
fn caustic_sum(s: i32) -> i32 {
    // |s| <= 3 * 4096 (each sin is within +-4096)
    LINES[s.unsigned_abs() as usize] as i32
}

/// Brightness of the caustic lines by |sum of waves|: closeness to zero,
/// raised to the 16th power for thin, sharp lines. Built at compile time.
static LINES: [u16; 3 * 4096 + 1] = {
    let mut t = [0u16; 3 * 4096 + 1];
    let mut a = 0;
    while a <= 3 * 4096 {
        let t1 = (3 * 4096 - a as i32) * 256 / (3 * 4096);
        let t2 = t1 * t1 >> 8;
        let t4 = t2 * t2 >> 8;
        let t8 = t4 * t4 >> 8;
        t[a] = (t8 * t8 >> 8) as u16;
        a += 1;
    }
    t
};

/// What `paint_caustics` needs per column, computed once instead of per pixel.
struct CausticColumn {
    u: i32,
    warp_v: i32,  // warp_v(u), for the coarse layer
    fine_u: i32,  // u * 2: the fine layer's u, less its v / 3 term
    fine_v: i32,  // -u / 4 + 400: the fine layer's v, less its v * 2 term
    swell_a: i32, // u / 3
    swell_b: i32, // u / 7
    dx2: i32,     // dx * dx for the shallow pool
}

/// Paints the wallpaper: deep water lit from above, two caustic layers at
/// different scales, ordered dithering to hide 8-bit banding.
fn paint_caustics(c: &mut Canvas) {
    const BAYER: [i32; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
    let (w, h) = (c.w as i32, c.h as i32);
    let long = w.max(h);
    let (cr, cg, cb) = (CAUSTIC >> 16 & 0xff, CAUSTIC >> 8 & 0xff, CAUSTIC & 0xff);
    let cols: Vec<CausticColumn> = (0..w)
        .map(|x| {
            let u = x * 3400 / long; // ~3.3 waves across
            let dx = (x - w / 2) * 256 / long;
            CausticColumn { u, warp_v: warp_v(u), fine_u: u * 2, fine_v: -(u / 4) + 400, swell_a: u / 3, swell_b: u / 7, dx2: dx * dx }
        })
        .collect();
    for y in 0..h {
        // Light fades with depth; the ground darkens toward the bottom.
        let depth = y * 256 / h;
        let ground = gfx::mix(DEEP_WATER, ABYSS, depth as u32);
        let sunlight = 256 - depth * 3 / 4;
        let dy = (y - h / 5) * 256 / long;
        let dy2 = dy * dy;
        let v = y * 3400 / long;
        let (warp_u_v, fine_v3, fine_v2, swell_v5, swell_v4) = (warp_u(v), v / 3, v * 2, v / 5, v / 4);
        let bayer = &BAYER[((y & 3) * 4) as usize..((y & 3) * 4 + 4) as usize];
        let row = &mut c.px[(y * w) as usize..((y + 1) * w) as usize];
        for (x, (px, col)) in row.iter_mut().zip(&cols).enumerate() {
            // A soft pool of shallower water toward the top center.
            let pool = (256 - (col.dx2 + dy2) * 3 / 256).max(0) as u32;
            let base = gfx::mix(ground, SHALLOWS, pool * 160 >> 8);

            let u = col.u;
            let (fu, fv) = (col.fine_u + fine_v3, fine_v2 + col.fine_v);
            let fine = caustic_warped(fu + warp_u(fv), fv + warp_v(fu));
            let light = (caustic_warped(u + warp_u_v, v + col.warp_v) * 300 + fine * 90) >> 8;
            // Slow swell: some patches catch the sun, others stay calm and dark.
            let swell = (sin(col.swell_a + swell_v5 + 150) + sin(swell_v4 - col.swell_b + 600) + 8192) >> 6; // 0..256
            let k = ((light * sunlight >> 8) * (64 + swell * 3 / 4) >> 8).clamp(0, 256) as u32;

            let (br, bg, bb) = (base >> 16 & 0xff, base >> 8 & 0xff, base & 0xff);
            let d = (bayer[x & 3] * 16 + 8) as u32; // 1/256 steps
            let ch = |b: u32, l: u32| ((b * (256 - k) + l * k + d) >> 8).min(255);
            *px = rgb(ch(br, cr), ch(bg, cg), ch(bb, cb));
        }
    }
}

// ---------------------------------------------------------------- helpers

/// White text with a soft 1 px shadow, for legibility over glass and water.
fn label(c: &mut Canvas, font: &Font, x: i32, y: i32, s: &[u8], alpha: u32) {
    gfx::text(c, font, x + 1, y + 1, s, BLACK, alpha * 110 >> 8, 0);
    gfx::text(c, font, x, y, s, WHITE, alpha, 0);
}

pub fn month_name(month: u8) -> &'static str {
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
        "November", "December",
    ];
    MONTHS.get((month as usize).wrapping_sub(1)).copied().unwrap_or("?")
}

/// Day of the week (Sakamoto's method); out-of-range RTC values give "?".
pub fn weekday(year: u16, month: u8, day: u8) -> &'static str {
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
