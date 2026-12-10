//! Conway's Game of Life in its own window. Space pauses, R reseeds,
//! Q or Escape quits (so does closing the window).

#![no_std]
#![no_main]

use baros::{entry, keys, println, Event, Events};

entry!(main);

const COLS: usize = 160;
const ROWS: usize = 120;
const CELL: usize = 4;
const W: usize = COLS * CELL;
const H: usize = ROWS * CELL;
const WATER: u32 = 0x06222b;
const LIGHT: u32 = 0x8ff5e4;
/// A fading trail where cells died.
const TRAIL: u32 = 0x0e4a52;

static mut GRID: [[u8; COLS]; ROWS] = [[0; COLS]; ROWS];
static mut NEXT: [[u8; COLS]; ROWS] = [[0; COLS]; ROWS];
static mut PIXELS: [u32; W * H] = [0; W * H];

/// 0 = never alive, 1 = alive, 2 = was alive (trail).
fn seed(grid: &mut [[u8; COLS]; ROWS], mut x: u64) {
    for row in grid.iter_mut() {
        for c in row.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *c = x.is_multiple_of(4) as u8;
        }
    }
}

fn step(grid: &[[u8; COLS]; ROWS], next: &mut [[u8; COLS]; ROWS]) {
    for y in 0..ROWS {
        for x in 0..COLS {
            let mut n = 0;
            for (dy, dx) in [(ROWS - 1, COLS - 1), (ROWS - 1, 0), (ROWS - 1, 1), (0, COLS - 1), (0, 1), (1, COLS - 1), (1, 0), (1, 1)] {
                n += (grid[(y + dy) % ROWS][(x + dx) % COLS] == 1) as u8;
            }
            let alive = grid[y][x] == 1;
            next[y][x] = match (alive, n) {
                (true, 2 | 3) | (false, 3) => 1,
                _ if alive || grid[y][x] == 2 => 2,
                _ => 0,
            };
        }
    }
}

fn draw(grid: &[[u8; COLS]; ROWS], px: &mut [u32]) {
    for (y, row) in grid.iter().enumerate() {
        for (x, &c) in row.iter().enumerate() {
            let color = [WATER, LIGHT, TRAIL][c as usize];
            for py in 0..CELL - 1 {
                let o = (y * CELL + py) * W + x * CELL;
                px[o..o + CELL - 1].fill(color);
                px[o + CELL - 1] = WATER;
            }
            let o = (y * CELL + CELL - 1) * W + x * CELL;
            px[o..o + CELL].fill(WATER);
        }
    }
}

fn main() {
    // SAFETY: single-threaded; these are the only references.
    let (grid, next, px) = unsafe {
        (
            &mut *core::ptr::addr_of_mut!(GRID),
            &mut *core::ptr::addr_of_mut!(NEXT),
            &mut *core::ptr::addr_of_mut!(PIXELS),
        )
    };
    if !baros::window(W, H, "Life: Space pauses, R reseeds, Q quits") {
        println!("life: no window (too many open?)");
        baros::exit(1);
    }
    seed(grid, baros::uptime_ms() | 1);
    let mut paused = false;
    let mut events = Events::new();
    loop {
        while let Some(e) = events.next_event() {
            let Event::Key(k) = e else { continue };
            match k {
                b' ' => paused = !paused,
                b'r' | b'R' => seed(grid, baros::uptime_ms() | 1),
                b'q' | b'Q' | keys::ESCAPE => return,
                _ => {}
            }
        }
        if !paused {
            step(grid, next);
            core::mem::swap(grid, next);
        }
        draw(grid, px);
        baros::present(px);
        baros::sleep_ms(60);
    }
}
