//! Eel: steer a glowing eel with the arrow keys and eat plankton; it grows
//! and speeds up. Don't bite yourself. R restarts, Q or Escape quits.

#![no_std]
#![no_main]

use baros::{entry, keys, println, Event, Events};

entry!(main);

const COLS: usize = 40;
const ROWS: usize = 30;
const CELL: usize = 16;
const W: usize = COLS * CELL;
const H: usize = ROWS * CELL;
const DEEP: u32 = 0x020b10;
const WATER: u32 = 0x06222b;
const HEAD: u32 = 0xffffff;
const BODY: u32 = 0x8ff5e4;
const FOOD: u32 = 0xffd27a;
const DEAD: u32 = 0xff6b6b;
const MAX: usize = COLS * ROWS;

static mut PIXELS: [u32; W * H] = [0; W * H];
static mut EEL: [(u8, u8); MAX] = [(0, 0); MAX];

/// 3x5 digits, one row per 3 bits (top row first).
const DIGITS: [[u8; 5]; 10] = [
    [7, 5, 5, 5, 7], [2, 6, 2, 2, 7], [7, 1, 7, 4, 7], [7, 1, 7, 1, 7], [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7], [7, 4, 7, 5, 7], [7, 1, 1, 1, 1], [7, 5, 7, 5, 7], [7, 5, 7, 1, 7],
];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

struct Game {
    len: usize,
    /// Index of the head in the ring `EEL`.
    head: usize,
    dir: (i32, i32),
    next_dir: (i32, i32),
    food: (u8, u8),
    alive: bool,
    score: u32,
}

fn rect(px: &mut [u32], x: usize, y: usize, w: usize, h: usize, color: u32) {
    for row in y..(y + h).min(H) {
        let end = (x + w).min(W);
        px[row * W + x..row * W + end].fill(color);
    }
}

/// Blends `color` over `base` by `a`/256.
fn mix(base: u32, color: u32, a: u32) -> u32 {
    let ch = |s: u32| (((base >> s & 0xff) * (256 - a) + (color >> s & 0xff) * a) >> 8) << s;
    ch(16) | ch(8) | ch(0)
}

impl Game {
    fn new(eel: &mut [(u8, u8); MAX], rng: &mut Rng) -> Self {
        for (i, seg) in eel.iter_mut().take(4).enumerate() {
            *seg = (8 + i as u8, 15);
        }
        let mut g = Game { len: 4, head: 3, dir: (1, 0), next_dir: (1, 0), food: (0, 0), alive: true, score: 0 };
        g.place_food(eel, rng);
        g
    }

    fn segments<'a>(&self, eel: &'a [(u8, u8); MAX]) -> impl Iterator<Item = (u8, u8)> + 'a {
        let (head, len) = (self.head, self.len);
        (0..len).map(move |i| eel[(head + MAX - i) % MAX])
    }

    fn place_food(&mut self, eel: &[(u8, u8); MAX], rng: &mut Rng) {
        loop {
            let f = ((rng.next() % COLS as u64) as u8, (rng.next() % ROWS as u64) as u8);
            if !self.segments(eel).any(|s| s == f) {
                self.food = f;
                return;
            }
        }
    }

    fn step(&mut self, eel: &mut [(u8, u8); MAX], rng: &mut Rng) {
        self.dir = self.next_dir;
        let (x, y) = eel[self.head];
        let nx = (x as i32 + self.dir.0).rem_euclid(COLS as i32) as u8;
        let ny = (y as i32 + self.dir.1).rem_euclid(ROWS as i32) as u8;
        let grows = (nx, ny) == self.food;
        // The tail moves away this step unless the eel grows.
        let body = self.segments(eel).take(self.len - !grows as usize);
        if body.into_iter().any(|s| s == (nx, ny)) {
            self.alive = false;
            return;
        }
        self.head = (self.head + 1) % MAX;
        eel[self.head] = (nx, ny);
        if grows {
            self.len = (self.len + 1).min(MAX - 1);
            self.score += 1;
            self.place_food(eel, rng);
        }
    }

    fn steer(&mut self, d: (i32, i32)) {
        if (d.0 + self.dir.0, d.1 + self.dir.1) != (0, 0) {
            self.next_dir = d;
        }
    }

    fn draw(&self, eel: &[(u8, u8); MAX], px: &mut [u32], tick: u64) {
        for y in 0..H {
            // Deep water, a little lighter towards the surface.
            let shade = mix(WATER, DEEP, (y * 256 / H) as u32);
            px[y * W..(y + 1) * W].fill(shade);
        }
        let glow = 160 + ((tick % 16) as i32 - 8).unsigned_abs() * 12;
        let (fx, fy) = (self.food.0 as usize * CELL, self.food.1 as usize * CELL);
        rect(px, fx + 3, fy + 3, CELL - 6, CELL - 6, mix(WATER, FOOD, glow));
        rect(px, fx + 6, fy + 6, CELL - 12, CELL - 12, FOOD);
        for (i, (x, y)) in self.segments(eel).enumerate() {
            let color = if i == 0 {
                if self.alive { HEAD } else { DEAD }
            } else {
                // Fade towards the tail.
                mix(WATER, BODY, 255 - (i * 150 / self.len.max(1)) as u32)
            };
            rect(px, x as usize * CELL + 2, y as usize * CELL + 2, CELL - 4, CELL - 4, color);
        }
        // Score, top left, in 3x5 digits scaled by 4.
        let mut digits = [0u8; 10];
        let (mut n, mut count) = (self.score, 0);
        loop {
            digits[count] = (n % 10) as u8;
            count += 1;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        for k in 0..count {
            let d = DIGITS[digits[count - 1 - k] as usize];
            for (row, bits) in d.iter().enumerate() {
                for col in 0..3 {
                    if bits >> (2 - col) & 1 != 0 {
                        rect(px, 12 + k * 16 + col * 4, 12 + row * 4, 4, 4, 0xffffff);
                    }
                }
            }
        }
    }
}

fn main() {
    // SAFETY: single-threaded; these are the only references.
    let (px, eel) = unsafe { (&mut *core::ptr::addr_of_mut!(PIXELS), &mut *core::ptr::addr_of_mut!(EEL)) };
    if !baros::window(W, H, "Eel: arrows steer, R restarts, Q quits") {
        println!("eel: no window (too many open?)");
        baros::exit(1);
    }
    let mut rng = Rng(baros::uptime_ms() | 1);
    let mut game = Game::new(eel, &mut rng);
    let mut tick = 0u64;
    let mut last_step = baros::uptime_ms();
    let mut events = Events::new();
    loop {
        while let Some(e) = events.next_event() {
            let Event::Key(k) = e else { continue };
            match k {
                keys::UP => game.steer((0, -1)),
                keys::DOWN => game.steer((0, 1)),
                keys::LEFT => game.steer((-1, 0)),
                keys::RIGHT => game.steer((1, 0)),
                b'r' | b'R' => game = Game::new(eel, &mut rng),
                b'q' | b'Q' | keys::ESCAPE => {
                    println!("eel: score {}", game.score);
                    return;
                }
                _ => {}
            }
        }
        // Faster as it grows: 150 ms per step down to 60.
        let period = 150u64.saturating_sub(game.score as u64 * 4).max(60);
        let now = baros::uptime_ms();
        if game.alive && now >= last_step + period {
            game.step(eel, &mut rng);
            last_step = now;
        }
        tick += 1;
        game.draw(eel, px, tick);
        baros::present(px);
        baros::sleep_ms(30);
    }
}
