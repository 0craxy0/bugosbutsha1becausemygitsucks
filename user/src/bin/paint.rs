//! Paint in its own window. Click a color in the top bar, drag to draw.
//! Keys: 1-3 brush size, C clears, S saves paint.ppm, L loads it, Q quits.

#![no_std]
#![no_main]

use baros::{entry, keys, println, Event, Events};

entry!(main);

const W: usize = 640;
const CANVAS_H: usize = 480;
const BAR: usize = 40;
const H: usize = BAR + CANVAS_H;
const FILE: &str = "paint.ppm";
const HEADER: &[u8] = b"P6\n640 480\n255\n";
const PAPER: u32 = 0xf4f1ea;
const COLORS: [u32; 10] =
    [0x111111, 0xffffff, 0xe5484d, 0xf5a524, 0xf7d046, 0x46a758, 0x8ff5e4, 0x3e7bfa, 0x8e4ec6, 0x8d6e63];
const SWATCH: usize = 32;

static mut SCREEN: [u32; W * H] = [0; W * H];
static mut PPM: [u8; 32 + W * CANVAS_H * 3] = [0; 32 + W * CANVAS_H * 3];

fn fill(px: &mut [u32], x: i32, y: i32, w: i32, h: i32, color: u32) {
    for yy in y.max(0)..(y + h).min(H as i32) {
        let row = yy as usize * W;
        px[row + x.max(0) as usize..row + (x + w).min(W as i32) as usize].fill(color);
    }
}

/// A round brush dab, kept inside the canvas.
fn dab(px: &mut [u32], cx: i32, cy: i32, r: i32, color: u32) {
    for dy in -r..=r {
        let y = cy + dy;
        if y < BAR as i32 || y >= H as i32 {
            continue;
        }
        for dx in -r..=r {
            let x = cx + dx;
            if (0..W as i32).contains(&x) && dx * dx + dy * dy <= r * r + r {
                px[y as usize * W + x as usize] = color;
            }
        }
    }
}

/// Dabs along the segment, one per pixel step, so fast strokes stay solid.
fn stroke(px: &mut [u32], (x0, y0): (i32, i32), (x1, y1): (i32, i32), r: i32, color: u32) {
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
    for i in 0..=steps {
        dab(px, x0 + (x1 - x0) * i / steps, y0 + (y1 - y0) * i / steps, r, color);
    }
}

fn draw_bar(px: &mut [u32], selected: usize, size: i32) {
    fill(px, 0, 0, W as i32, BAR as i32, 0x10262d);
    for (i, &c) in COLORS.iter().enumerate() {
        let x = 8 + i as i32 * (SWATCH as i32 + 8);
        if i == selected {
            fill(px, x - 3, 1, SWATCH as i32 + 6, SWATCH as i32 + 6, 0xffffff);
        }
        fill(px, x, 4, SWATCH as i32, SWATCH as i32, c);
    }
    // Brush size preview at the right end.
    fill(px, W as i32 - 48, 4, 40, 32, 0x0b1b20);
    // By hand: `dab` keeps out of the bar.
    for dy in -size..=size {
        for dx in -size..=size {
            if dx * dx + dy * dy <= size * size + size {
                px[(20 + dy) as usize * W + (W as i32 - 28 + dx) as usize] = COLORS[selected];
            }
        }
    }
}

fn save(px: &[u32], ppm: &mut [u8]) -> bool {
    ppm[..HEADER.len()].copy_from_slice(HEADER);
    let mut o = HEADER.len();
    for &p in &px[BAR * W..] {
        ppm[o..o + 3].copy_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        o += 3;
    }
    baros::write_file(FILE, &ppm[..o])
}

fn load(px: &mut [u32], ppm: &mut [u8]) -> bool {
    let n = HEADER.len() + W * CANVAS_H * 3;
    if baros::read_file(FILE, ppm) != Some(n) || &ppm[..HEADER.len()] != HEADER {
        return false;
    }
    for (i, p) in px[BAR * W..].iter_mut().enumerate() {
        let o = HEADER.len() + i * 3;
        *p = (ppm[o] as u32) << 16 | (ppm[o + 1] as u32) << 8 | ppm[o + 2] as u32;
    }
    true
}

fn main() {
    // SAFETY: single-threaded; these are the only references.
    let (px, ppm) = unsafe { (&mut *core::ptr::addr_of_mut!(SCREEN), &mut *core::ptr::addr_of_mut!(PPM)) };
    if !baros::window(W, H, "Paint: 1-3 brush, C clears, S saves, L loads paint.ppm") {
        println!("paint: no window (too many open?)");
        baros::exit(1);
    }
    px.fill(PAPER);
    let (mut color, mut size) = (0usize, 3i32);
    let mut last: Option<(i32, i32)> = None;
    let mut events = Events::new();
    let mut dirty = true;
    loop {
        while let Some(e) = events.next_event() {
            dirty = true;
            match e {
                Event::Down(x, y) if (y as usize) < BAR => {
                    let i = (x as usize).saturating_sub(4) / (SWATCH + 8);
                    if i < COLORS.len() {
                        color = i;
                    }
                }
                Event::Down(x, y) => {
                    let p = (x as i32, y as i32);
                    dab(px, p.0, p.1, size, COLORS[color]);
                    last = Some(p);
                }
                Event::Move(x, y) => {
                    if let Some(l) = last {
                        stroke(px, l, (x as i32, y as i32), size, COLORS[color]);
                        last = Some((x as i32, y as i32));
                    }
                }
                Event::Up(..) => last = None,
                Event::Key(k @ b'1'..=b'3') => size = [1, 3, 8][(k - b'1') as usize],
                Event::Key(b'c' | b'C') => fill(px, 0, BAR as i32, W as i32, CANVAS_H as i32, PAPER),
                Event::Key(b's' | b'S') => {
                    if save(px, ppm) {
                        println!("paint: saved {FILE}");
                    } else {
                        println!("paint: could not save {FILE}");
                    }
                }
                Event::Key(b'l' | b'L') => {
                    if !load(px, ppm) {
                        println!("paint: no {FILE} to load");
                    }
                }
                Event::Key(b'q' | b'Q' | keys::ESCAPE) => return,
                Event::Key(_) => {}
            }
        }
        if dirty {
            draw_bar(px, color, size);
            baros::present(px);
            dirty = false;
        }
        baros::sleep_ms(15);
    }
}
