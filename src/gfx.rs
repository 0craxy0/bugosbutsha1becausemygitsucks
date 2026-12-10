//! Software renderer for the BarOS desktop.
//!
//! Integer and fixed-point only: the `x86_64-unknown-uefi` target uses
//! soft-float, so floating point would be slow. Pixels are `0x00RRGGBB`
//! (the layout UEFI `Blt` expects). Alpha values are 0..=256, where 256 is opaque.
//! Distances inside shape code are in 1/16 pixel units ("q16").

use alloc::vec::Vec;

use crate::font::Font;

pub const WHITE: u32 = 0x00ff_ffff;
pub const BLACK: u32 = 0;

/// A mutable pixel surface. `px.len() == w * h` is an invariant.
pub struct Canvas<'a> {
    pub px: &'a mut [u32],
    pub w: usize,
    pub h: usize,
}

impl<'a> Canvas<'a> {
    pub fn new(px: &'a mut [u32], w: usize, h: usize) -> Self {
        assert!(px.len() == w * h, "canvas size mismatch");
        Self { px, w, h }
    }

    /// Clips `r` to the canvas, returning (x0, y0, x1, y1) with x1/y1 exclusive.
    fn clip(&self, r: Rect) -> Option<(usize, usize, usize, usize)> {
        let x0 = r.x.max(0) as usize;
        let y0 = r.y.max(0) as usize;
        let x1 = (r.x + r.w).clamp(0, self.w as i32) as usize;
        let y1 = (r.y + r.h).clamp(0, self.h as i32) as usize;
        (x0 < x1 && y0 < y1).then_some((x0, y0, x1, y1))
    }
}

#[derive(Clone, Copy)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn grow(self, by: i32) -> Self {
        Self::new(self.x - by, self.y - by, self.w + 2 * by, self.h + 2 * by)
    }
}

// ---------------------------------------------------------------- color

#[inline]
pub const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    (r << 16) | (g << 8) | b
}

#[inline]
fn channels(c: u32) -> (i32, i32, i32) {
    ((c >> 16 & 0xff) as i32, (c >> 8 & 0xff) as i32, (c & 0xff) as i32)
}

#[inline]
fn pack_clamped(r: i32, g: i32, b: i32) -> u32 {
    rgb(r.clamp(0, 255) as u32, g.clamp(0, 255) as u32, b.clamp(0, 255) as u32)
}

/// `dst` blended toward `src` by `a` (0..=256). Two channels per multiply:
/// 0xff00ff * 256 still fits in u32, so the packed lanes never collide.
#[inline]
pub fn mix(dst: u32, src: u32, a: u32) -> u32 {
    debug_assert!(a <= 256);
    let ia = 256 - a;
    let rb = ((dst & 0xff00ff) * ia + (src & 0xff00ff) * a) >> 8 & 0xff00ff;
    let g = ((dst & 0x00ff00) * ia + (src & 0x00ff00) * a) >> 8 & 0x00ff00;
    rb | g
}

/// Scales saturation by `k`/256 around Rec.601 luma.
#[inline]
fn saturate(c: u32, k: i32) -> u32 {
    let (r, g, b) = channels(c);
    let y = (r * 77 + g * 150 + b * 29) >> 8;
    pack_clamped(y + ((r - y) * k >> 8), y + ((g - y) * k >> 8), y + ((b - y) * k >> 8))
}

/// Integer square root (floor), bitwise method.
fn isqrt(n: u64) -> u64 {
    let (mut x, mut res, mut bit) = (n, 0u64, 1u64 << 62);
    while bit > n {
        bit >>= 2;
    }
    while bit != 0 {
        if x >= res + bit {
            x -= res + bit;
            res = (res >> 1) + bit;
        } else {
            res >>= 1;
        }
        bit >>= 2;
    }
    res
}

// ---------------------------------------------------------------- shapes

/// Rounded rectangle with signed-distance queries.
#[derive(Clone, Copy)]
pub struct RRect {
    pub rect: Rect,
    pub radius: i32,
}

impl RRect {
    pub const fn new(rect: Rect, radius: i32) -> Self {
        Self { rect, radius }
    }

    /// Signed distance from pixel (x, y)'s center to the edge, in q16
    /// (negative inside).
    pub fn dist(&self, x: i32, y: i32) -> i32 {
        let r = self.rect;
        let rad = self.radius.clamp(0, r.w.min(r.h) / 2) * 16;
        let (px, py) = (x * 16 + 8, y * 16 + 8);
        let (cx, cy) = (r.x * 16 + r.w * 8, r.y * 16 + r.h * 8);
        let qx = (px - cx).abs() - (r.w * 8 - rad);
        let qy = (py - cy).abs() - (r.h * 8 - rad);
        if qx > 0 && qy > 0 {
            isqrt((qx as u64).pow(2) + (qy as u64).pow(2)) as i32 - rad
        } else {
            qx.max(qy) - rad
        }
    }
}

/// Anti-aliasing coverage (0..=256) for a q16 signed distance.
#[inline]
pub fn coverage(d: i32) -> u32 {
    ((8 - d).clamp(0, 16) * 16) as u32
}

/// Fills `rr` with a vertical gradient from `top` to `bottom` at `alpha`.
pub fn fill(c: &mut Canvas, rr: RRect, top: u32, bottom: u32, alpha: u32) {
    let Some((x0, y0, x1, y1)) = c.clip(rr.rect) else { return };
    for y in y0..y1 {
        let t = ((y as i32 - rr.rect.y) * 256 / rr.rect.h.max(1)).clamp(0, 256) as u32;
        let color = mix(top, bottom, t);
        let row = &mut c.px[y * c.w..(y + 1) * c.w];
        for x in x0..x1 {
            let a = coverage(rr.dist(x as i32, y as i32)) * alpha >> 8;
            if a != 0 {
                row[x] = mix(row[x], color, a);
            }
        }
    }
}

/// Soft drop shadow under `rr`, offset down by `dy`, fading over `spread` px.
pub fn shadow(c: &mut Canvas, rr: RRect, spread: i32, dy: i32, strength: u32) {
    let shifted = RRect::new(Rect { y: rr.rect.y + dy, ..rr.rect }, rr.radius);
    let Some((x0, y0, x1, y1)) = c.clip(shifted.rect.grow(spread)) else { return };
    let spread16 = spread.max(1) * 16;
    for y in y0..y1 {
        let row = &mut c.px[y * c.w..(y + 1) * c.w];
        for x in x0..x1 {
            let d = shifted.dist(x as i32, y as i32);
            // Fade from full at `spread` inside the edge to zero at `spread`
            // outside, so no hard band shows where the panel doesn't cover it.
            let f = ((spread16 - d) * 256 / (2 * spread16)).clamp(0, 256) as u32;
            let a = (f * f >> 8) * strength >> 8;
            if a != 0 {
                row[x] = mix(row[x], BLACK, a);
            }
        }
    }
}

// ---------------------------------------------------------------- backdrop

/// Samples a `Backdrop` a row at a time (see `Backdrop::row_sampler`).
/// Rows of the output that fall between the same two grid rows share the
/// horizontally filtered values, so each costs one vertical blend per pixel.
pub struct RowSampler {
    taps: Vec<(u32, u32, u32)>, // per output x: grid ix, ix + 1 (clamped), fx
    iy: usize,
    top: Vec<u32>,
    bottom: Vec<u32>,
}

impl RowSampler {
    /// `Backdrop::sample(x * 16 + 8, y16)` for every x, passed to `put`.
    pub fn sample_row(&mut self, grid: &Backdrop, y16: i32, mut put: impl FnMut(usize, u32)) {
        let v = grid.to_grid(y16).clamp(0, (grid.h as i32 - 1) * 256);
        let (iy, fy) = ((v >> 8) as usize, (v & 255) as u32);
        if iy != self.iy {
            self.iy = iy;
            let row0 = &grid.px[iy * grid.w..(iy + 1) * grid.w];
            let iy1 = (iy + 1).min(grid.h - 1);
            let row1 = &grid.px[iy1 * grid.w..(iy1 + 1) * grid.w];
            for ((&(a, b, fx), t), bo) in self.taps.iter().zip(&mut self.top).zip(&mut self.bottom) {
                *t = mix(row0[a as usize], row0[b as usize], fx);
                *bo = mix(row1[a as usize], row1[b as usize], fx);
            }
        }
        for (x, (&t, &b)) in self.top.iter().zip(&self.bottom).enumerate() {
            put(x, mix(t, b, fy));
        }
    }
}

/// An image seen through glass, sampled bilinearly. With `scale` s, pixel
/// (i, j) represents full-resolution point ((i+0.5)*s, (j+0.5)*s); s = 1 is
/// the sharp wallpaper, s = 4 a cheap quarter-size copy for frosted blur.
pub struct Backdrop<'a> {
    pub px: &'a mut [u32],
    pub w: usize,
    pub h: usize,
    pub scale: usize,
}

impl Backdrop<'_> {
    /// Grid size that covers a `w` x `h` screen at `scale`, with a guard column/row.
    pub const fn dims(w: usize, h: usize, scale: usize) -> (usize, usize) {
        (w / scale + 2, h / scale + 2)
    }

    /// Full-resolution q16 position -> grid coordinate with 8 fraction bits.
    #[inline]
    fn to_grid(&self, p16: i32) -> i32 {
        p16 * 16 / self.scale as i32 - 128
    }

    /// Bilinear sample at a full-resolution q16 position (edges clamped).
    #[inline]
    pub fn sample(&self, x16: i32, y16: i32) -> u32 {
        let u = self.to_grid(x16).clamp(0, (self.w as i32 - 1) * 256);
        let v = self.to_grid(y16).clamp(0, (self.h as i32 - 1) * 256);
        let (ix, iy, fx, fy) = ((u >> 8) as usize, (v >> 8) as usize, (u & 255) as u32, (v & 255) as u32);
        let ix1 = (ix + 1).min(self.w - 1);
        let row0 = &self.px[iy * self.w..];
        let row1 = &self.px[(iy + 1).min(self.h - 1) * self.w..];
        mix(mix(row0[ix], row0[ix1], fx), mix(row1[ix], row1[ix1], fx), fy)
    }

    /// A reusable sampler for whole rows at x = 0..w (q16 x * 16 + 8).
    pub fn row_sampler(&self, w: usize) -> RowSampler {
        let umax = (self.w as i32 - 1) * 256;
        let taps = (0..w)
            .map(|x| {
                let u = self.to_grid(x as i32 * 16 + 8).clamp(0, umax);
                let ix = (u >> 8) as usize;
                (ix as u32, (ix + 1).min(self.w - 1) as u32, (u & 255) as u32)
            })
            .collect();
        RowSampler { taps, iy: usize::MAX, top: alloc::vec![0; w], bottom: alloc::vec![0; w] }
    }

    /// Fills this grid with `src` box-averaged over `scale` x `scale` blocks
    /// (coordinates past the source edge clamp to it).
    pub fn downsample(&mut self, src: &Canvas) {
        let s = self.scale;
        let n = (s * s) as i32;
        for j in 0..self.h {
            for i in 0..self.w {
                let (mut r, mut g, mut b) = (0, 0, 0);
                for y in j * s..(j + 1) * s {
                    let row = &src.px[y.min(src.h - 1) * src.w..];
                    for x in i * s..(i + 1) * s {
                        let (cr, cg, cb) = channels(row[x.min(src.w - 1)]);
                        (r, g, b) = (r + cr, g + cg, b + cb);
                    }
                }
                self.px[j * self.w + i] = pack_clamped(r / n, g / n, b / n);
            }
        }
    }

    /// Box blur, `passes` times per axis (3 passes ~ Gaussian). Running sums
    /// make the cost independent of `radius`. `scratch` must hold max(w, h).
    pub fn blur(&mut self, radius: usize, passes: usize, scratch: &mut [u32]) {
        let (w, h) = (self.w, self.h);
        assert!(scratch.len() >= w.max(h), "blur scratch too small");
        for _ in 0..passes {
            for y in 0..h {
                let row = &mut self.px[y * w..(y + 1) * w];
                scratch[..w].copy_from_slice(row);
                blur_line(&scratch[..w], radius, |x, c| row[x] = c);
            }
            for x in 0..w {
                for y in 0..h {
                    scratch[y] = self.px[y * w + x];
                }
                let px = &mut *self.px;
                blur_line(&scratch[..h], radius, |y, c| px[y * w + x] = c);
            }
        }
    }
}

/// One box-blur pass over `line` (edges clamped), writing results via `put`.
fn blur_line(line: &[u32], radius: usize, mut put: impl FnMut(usize, u32)) {
    let n = line.len() as isize;
    let r = radius as isize;
    let at = |i: isize| channels(line[i.clamp(0, n - 1) as usize]);
    let (mut sr, mut sg, mut sb) = (0, 0, 0);
    for i in -r..=r {
        let (cr, cg, cb) = at(i);
        (sr, sg, sb) = (sr + cr, sg + cg, sb + cb);
    }
    let inv = 65536 / (2 * r + 1) as i32; // fixed-point 1/window
    for x in 0..n {
        put(x as usize, pack_clamped((sr * inv + 32768) >> 16, (sg * inv + 32768) >> 16, (sb * inv + 32768) >> 16));
        let (ar, ag, ab) = at(x + r + 1);
        let (dr, dg, db) = at(x - r);
        (sr, sg, sb) = (sr + ar - dr, sg + ag - dg, sb + ab - db);
    }
}

// ---------------------------------------------------------------- lens glass
//
// Every glass surface is a height field: its coverage mask (white on black,
// any shape, including text) blurred into a smooth bevel. The bevel's slope
// bends what is seen through it (refraction), and its orientation against
// the light gives the lit rim and the shaded far side. Flat interiors stay
// undistorted, exactly like a thick slab of glass with rounded edges.

/// Look of one glass surface.
pub struct Lens {
    /// Bevel width in px: how far in from the edge the surface curves.
    pub bevel: usize,
    /// How far the steepest part of the bevel shifts the view, in px.
    pub refraction: i32,
    /// Color pulled into the glass and how strongly (0..=256).
    pub tint: u32,
    pub tint_alpha: u32,
    /// Saturation of what is seen through the glass (256 = unchanged).
    pub saturation: i32,
    /// Strength of the lit rim (0..=256).
    pub shine: i32,
}

/// Light direction (from the top-left), unit vector scaled to 256.
const LIGHT: (i32, i32) = (-110, -231);

/// Box radius whose 3 passes make a ramp about `bevel` px wide.
fn bevel_radius(bevel: usize) -> usize {
    (bevel / 6).max(1)
}

/// Builds the height field for `mask` (`w` x `h`) into `height`.
/// `line` must hold max(w, h). The mask needs `bevel` px of empty padding
/// on every side or the bevel is cut off at the region edge.
///
/// Only the low byte of `height` is meaningful (every reader masks it), so
/// this blurs that one channel: the same result as `Backdrop::blur` on it,
/// at a third of the work.
pub fn height_field(mask: &[u32], height: &mut [u32], w: usize, h: usize, bevel: usize, line: &mut [u32]) {
    assert!(line.len() >= w.max(h) && mask.len() == height.len() && height.len() == w * h);
    for (d, s) in height.iter_mut().zip(mask) {
        *d = s & 0xff;
    }
    let radius = bevel_radius(bevel);
    for _ in 0..3 {
        for y in 0..h {
            let row = &mut height[y * w..(y + 1) * w];
            line[..w].copy_from_slice(row);
            blur_line_gray(&line[..w], radius, |x, v| row[x] = v);
        }
        for x in 0..w {
            for y in 0..h {
                line[y] = height[y * w + x];
            }
            blur_line_gray(&line[..h], radius, |y, v| height[y * w + x] = v);
        }
    }
}

/// `blur_line` for one 8-bit channel held in the low byte.
fn blur_line_gray(line: &[u32], radius: usize, mut put: impl FnMut(usize, u32)) {
    let n = line.len() as isize;
    let r = radius as isize;
    let at = |i: isize| line[i.clamp(0, n - 1) as usize] as i32;
    let mut sum = 0;
    for i in -r..=r {
        sum += at(i);
    }
    let inv = 65536 / (2 * r + 1) as i32; // fixed-point 1/window, as in blur_line
    let out = |sum: i32| ((sum * inv + 32768) >> 16).clamp(0, 255) as u32;
    // Where both window ends are in range no clamping is needed.
    let (lo, hi) = (r.min(n), (n - r - 1).max(r.min(n)));
    for x in 0..lo {
        put(x as usize, out(sum));
        sum += at(x + r + 1) - at(x - r);
    }
    for x in lo..hi {
        put(x as usize, out(sum));
        sum += line[(x + r + 1) as usize] as i32 - line[(x - r) as usize] as i32;
    }
    for x in hi..n {
        put(x as usize, out(sum));
        sum += at(x + r + 1) - at(x - r);
    }
}

/// Soft shadow cast by a height field, offset by (dx, dy), onto `dst`.
pub fn height_shadow(dst: &mut Canvas, region: Rect, height: &[u32], (dx, dy): (i32, i32), strength: u32) {
    let (rw, rh) = (region.w, region.h);
    let Some((x0, y0, x1, y1)) = dst.clip(region) else { return };
    for y in y0..y1 {
        let my = y as i32 - region.y - dy;
        if my < 0 || my >= rh {
            continue;
        }
        for x in x0..x1 {
            let mx = x as i32 - region.x - dx;
            if mx < 0 || mx >= rw {
                continue;
            }
            let a = (height[(my * rw + mx) as usize] & 0xff) * strength >> 8;
            if a != 0 {
                let i = y * dst.w + x;
                dst.px[i] = mix(dst.px[i], BLACK, a);
            }
        }
    }
}

/// Bilinear read of the low byte of a `w` x `h` plane at (x, y) in 1/256 px
/// (pixel centers at +128), clamped to the edges. Returns value * 256.
#[inline]
fn plane_at(plane: &[u32], w: usize, h: usize, x: i32, y: i32) -> i32 {
    let u = (x - 128).clamp(0, (w as i32 - 1) * 256);
    let v = (y - 128).clamp(0, (h as i32 - 1) * 256);
    let (ix, iy, fx, fy) = ((u >> 8) as usize, (v >> 8) as usize, u & 255, v & 255);
    let (ix1, iy1) = ((ix + 1).min(w - 1), (iy + 1).min(h - 1));
    let p = |x: usize, y: usize| (plane[y * w + x] & 0xff) as i32;
    let top = p(ix, iy) * (256 - fx) + p(ix1, iy) * fx;
    let bottom = p(ix, iy1) * (256 - fx) + p(ix1, iy1) * fx;
    (top * (256 - fy) + bottom * fy) >> 8
}

/// Color of the glass surface at screen point (x16, y16) in q16, given the
/// inward slope (nx, ny) (~256 at steepest) and `edge` (0 on the flat top,
/// 256 at the outer bevel edge).
#[inline]
fn shade(x16: i32, y16: i32, nx: i32, ny: i32, edge: i32, backdrop: &Backdrop, style: &Lens) -> u32 {
    // Refraction: look further inward where the surface tilts.
    let sx = x16 + nx * style.refraction * 16 / 256;
    let sy = y16 + ny * style.refraction * 16 / 256;
    let mut color = saturate(backdrop.sample(sx, sy), style.saturation);
    color = mix(color, style.tint, style.tint_alpha);
    if edge == 0 {
        return color;
    }
    // Cubing `edge` keeps reflections in a thin rim, as on real glass,
    // instead of a soft emboss across the whole bevel.
    let rim = (edge * edge >> 8) * edge >> 8;
    // (nx, ny) is not normalized, so clamp to keep blend weights within 0..=256.
    let facing = (-(nx * LIGHT.0 + ny * LIGHT.1) >> 8).clamp(-256, 256); // outward normal . light
    if facing > 0 {
        color = mix(color, WHITE, ((rim * facing >> 8) * style.shine >> 8) as u32);
    } else {
        color = mix(color, BLACK, ((edge * -facing >> 8) * 36 >> 8) as u32);
    }
    // Fresnel: every edge reflects a little, regardless of light.
    mix(color, WHITE, (rim * 40 >> 8) as u32)
}

/// 2x2 rotated-grid subsample offsets, in 1/256 px from the pixel center.
const SUBSAMPLES: [(i32, i32); 4] = [(-96, -32), (32, -96), (96, 32), (-32, 96)];

/// Composites glass of shape `mask` (placed at `region`) over `dst`, seeing
/// `backdrop` through it. `height` must come from `height_field` for this mask.
///
/// Anti-aliased: on the bevel, each pixel averages 4 subsamples taken from
/// bilinearly interpolated mask and height, so the thin rim highlight and the
/// refraction stay smooth instead of stepping with the 8-bit height grid.
/// The flat interior (most of the area) takes a single sample.
pub fn lens(dst: &mut Canvas, region: Rect, mask: &[u32], height: &[u32], backdrop: &Backdrop, style: &Lens) {
    let (rw, rh) = (region.w as usize, region.h as usize);
    debug_assert!(mask.len() >= rw * rh && height.len() >= rw * rh);
    let Some((x0, y0, x1, y1)) = dst.clip(region) else { return };
    let ramp = (6 * bevel_radius(style.bevel) + 3) as i32;
    const SPAN: i32 = 2 * 256; // slope measured over +-2 px
    for y in y0..y1 {
        let my = y - region.y as usize;
        for x in x0..x1 {
            let mx = x - region.x as usize;
            let i = my * rw + mx;
            let (x16, y16) = (x as i32 * 16 + 8, y as i32 * 16 + 8);
            let near = |dx: usize, dy: usize| {
                let (cx, cy) = ((mx + dx).saturating_sub(2).min(rw - 1), (my + dy).saturating_sub(2).min(rh - 1));
                height[cy * rw + cx] & 0xff
            };
            // Fast path: fully covered and flat within the slope span.
            let flat = mask[i] & 0xff == 255
                && if mx >= 2 && my >= 2 && mx + 2 < rw && my + 2 < rh {
                let at = |j: usize| height[j] & 0xff == 255;
                at(i - 2) && at(i + 2) && at(i - 2 * rw) && at(i + 2 * rw) && at(i)
            } else {
                [near(0, 2), near(4, 2), near(2, 0), near(2, 4), near(2, 2)].iter().all(|&v| v == 255)
            };
            if flat {
                let color = shade(x16, y16, 0, 0, 0, backdrop, style);
                dst.px[y * dst.w + x] = color;
                continue;
            }
            // Every subsample's coverage reads the mask within one px of
            // (mx, my) (edge clamping only pulls reads inward), so an empty
            // 3x3 neighborhood means no coverage at all: nothing to draw.
            if mask[i] & 0xff == 0 {
                let (ya, yb) = (my.saturating_sub(1), (my + 1).min(rh - 1));
                let (xa, xb) = (mx.saturating_sub(1), (mx + 1).min(rw - 1));
                if (ya..=yb).all(|yy| mask[yy * rw + xa..=yy * rw + xb].iter().all(|&m| m & 0xff == 0)) {
                    continue;
                }
            }

            let (mut r, mut g, mut b, mut total) = (0i32, 0i32, 0i32, 0i32);
            for (ox, oy) in SUBSAMPLES {
                let (px, py) = (mx as i32 * 256 + 128 + ox, my as i32 * 256 + 128 + oy);
                let (u, v) = (px - 128, py - 128);
                // Every tap is a whole number of px from (u, v), so all share
                // one set of bilinear weights. Away from the region edges no
                // tap clamps, and this is exactly `plane_at`, minus the
                // per-tap clamping and weight math.
                let inside =
                    u >= SPAN && v >= SPAN && u + SPAN < (rw as i32 - 1) * 256 && v + SPAN < (rh as i32 - 1) * 256;
                let (cov, hr, hl, hd, hu, hc);
                if inside {
                    let (fx, fy) = (u & 255, v & 255);
                    let (ix, iy) = ((u >> 8) as usize, (v >> 8) as usize);
                    let bil = |plane: &[u32], x: usize, y: usize| {
                        let p = |x: usize, y: usize| (plane[y * rw + x] & 0xff) as i32;
                        let top = p(x, y) * (256 - fx) + p(x + 1, y) * fx;
                        let bottom = p(x, y + 1) * (256 - fx) + p(x + 1, y + 1) * fx;
                        (top * (256 - fy) + bottom * fy) >> 8
                    };
                    cov = bil(mask, ix, iy) >> 8;
                    if cov == 0 {
                        continue;
                    }
                    (hr, hl, hd, hu, hc) =
                        (bil(height, ix + 2, iy), bil(height, ix - 2, iy), bil(height, ix, iy + 2), bil(height, ix, iy - 2), bil(height, ix, iy));
                } else {
                    cov = plane_at(mask, rw, rh, px, py) >> 8; // 0..255
                    if cov == 0 {
                        continue;
                    }
                    let h = |dx: i32, dy: i32| plane_at(height, rw, rh, px + dx, py + dy);
                    (hr, hl, hd, hu, hc) = (h(SPAN, 0), h(-SPAN, 0), h(0, SPAN), h(0, -SPAN), h(0, 0));
                }
                // Uphill (inward) slope, scaled so the steepest bevel is ~256.
                let nx = ((hr - hl) * ramp / 4 >> 8).clamp(-256, 256);
                let ny = ((hd - hu) * ramp / 4 >> 8).clamp(-256, 256);
                let edge = ((255 * 256 - hc) * 2 >> 8).clamp(0, 256);
                let c = shade(x16 + ox / 16, y16 + oy / 16, nx, ny, edge, backdrop, style);
                r += (c >> 16 & 0xff) as i32 * cov;
                g += (c >> 8 & 0xff) as i32 * cov;
                b += (c & 0xff) as i32 * cov;
                total += cov;
            }
            if total == 0 {
                continue;
            }
            let color = rgb((r / total) as u32, (g / total) as u32, (b / total) as u32);
            let alpha = (total / 4) as u32; // average coverage, 0..255
            let o = y * dst.w + x;
            dst.px[o] = mix(dst.px[o], color, alpha + (alpha >> 7));
        }
    }
}

// ---------------------------------------------------------------- text

/// Draws ASCII `text` with its top-left at (x, y), blended at `alpha`.
/// `tracking` adds px between glyphs (negative tightens). Missing glyphs are skipped.
#[allow(clippy::too_many_arguments)]
pub fn text(c: &mut Canvas, font: &Font, x: i32, y: i32, text: &[u8], color: u32, alpha: u32, tracking: i32) {
    let mut gx = x;
    for &ch in text {
        let Some((glyph, width)) = font.glyph(ch) else { continue };
        for gy in 0..font.height {
            let py = y + gy as i32;
            if py < 0 || py >= c.h as i32 {
                continue;
            }
            for gxo in 0..width {
                let px = gx + gxo as i32;
                let a = glyph[gy * width + gxo] as u32;
                if a == 0 || px < 0 || px >= c.w as i32 {
                    continue;
                }
                let i = py as usize * c.w + px as usize;
                c.px[i] = mix(c.px[i], color, (a + (a >> 7)) * alpha >> 8);
            }
        }
        gx += width as i32 + tracking;
    }
}

/// Width of `text` as drawn by `text()` with the same `tracking`.
pub fn text_width(font: &Font, text: &[u8], tracking: i32) -> i32 {
    let glyphs = text.iter().filter(|&&c| font.glyph(c).is_some()).count() as i32;
    font.text_width(text) as i32 + tracking * (glyphs - 1).max(0)
}

// Host-only checks (run via `cargo test` in tools/preview).
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isqrt_is_floor_sqrt() {
        for n in [0u64, 1, 2, 3, 4, 15, 16, 17, 99, 100, 1 << 40, u32::MAX as u64] {
            let r = isqrt(n);
            assert!(r * r <= n && (r + 1) * (r + 1) > n, "isqrt({n}) = {r}");
        }
    }

    #[test]
    fn mix_endpoints_and_midpoint() {
        let (a, b) = (rgb(10, 200, 30), rgb(250, 0, 130));
        assert_eq!(mix(a, b, 0), a);
        assert_eq!(mix(a, b, 256), b);
        assert_eq!(mix(a, b, 128), rgb(130, 100, 80));
    }

    #[test]
    fn rrect_distance_sign() {
        let rr = RRect::new(Rect::new(10, 10, 100, 50), 12);
        assert!(rr.dist(60, 35) < 0, "center is inside");
        assert!(rr.dist(5, 35) > 0, "left of rect is outside");
        assert!(rr.dist(10, 10) > 0, "rounded corner pixel is outside");
        assert_eq!(rr.dist(10, 35), -8, "edge pixel center is half a pixel inside");
    }

    #[test]
    fn blur_keeps_uniform_image_uniform() {
        let mut px = vec![rgb(40, 90, 200); 30 * 20];
        let mut scratch = vec![0; 30];
        let mut b = Backdrop { px: &mut px, w: 30, h: 20, scale: 1 };
        b.blur(5, 3, &mut scratch);
        assert!(px.iter().all(|&p| p == rgb(40, 90, 200)));
    }
}
