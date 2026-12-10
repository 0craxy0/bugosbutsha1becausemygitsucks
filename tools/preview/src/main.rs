//! Host preview of the BarOS desktop.
//!
//! Compiles the kernel's own `gfx`, `font` and `desktop` sources for the
//! host, paints one frame and writes it as a BMP. Windows, the cursor and
//! everything else in the kernel need QEMU (see README).
//! Usage: cargo run --release -- [width height [out.bmp]]
//! `cargo test` here also runs the unit tests of those modules plus the
//! kernel's pure-logic `heap` and `keymap`.

#![allow(dead_code)]
#![allow(clippy::precedence, clippy::needless_range_loop)]

// The kernel modules name `alloc::` paths, as a no_std crate must.
extern crate alloc;

#[path = "../../../src/desktop.rs"]
mod desktop;
#[path = "../../../src/font.rs"]
mod font;
#[path = "../../../src/gfx.rs"]
mod gfx;
#[path = "../../../src/heap.rs"]
mod heap;
#[path = "../../../src/keymap.rs"]
mod keymap;

use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let w: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1280);
    let h: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(800);
    let out = args.get(3).map_or("preview.bmp", String::as_str);

    let mut desk = desktop::Desktop::new(w, h, |n| Some(Box::leak(vec![0u32; n].into_boxed_slice())))
        .expect("allocation cannot fail on the host");
    let clock = desktop::Clock { year: 2026, month: 12, day: 9, hour: 9, minute: 41 };
    let start = Instant::now();
    desk.paint(&desktop::Facts { memory_mib: 256 }, Some(clock));
    println!("painted {w}x{h} in {:.1} ms", start.elapsed().as_secs_f64() * 1000.0);

    std::fs::write(out, bmp(desk.scene(), w, h)).expect("write BMP");
    println!("wrote {out}");
}

/// 24-bit bottom-up BMP.
fn bmp(px: &[u32], w: usize, h: usize) -> Vec<u8> {
    let row = (w * 3 + 3) & !3;
    let size = 54 + row * h;
    let mut b = Vec::with_capacity(size);
    b.extend_from_slice(b"BM");
    b.extend_from_slice(&(size as u32).to_le_bytes());
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&54u32.to_le_bytes());
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&(w as i32).to_le_bytes());
    b.extend_from_slice(&(h as i32).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    b.extend_from_slice(&[0; 24]);
    for y in (0..h).rev() {
        for &p in &px[y * w..(y + 1) * w] {
            b.extend_from_slice(&[p as u8, (p >> 8) as u8, (p >> 16) as u8]);
        }
        b.resize(b.len() + row - w * 3, 0);
    }
    b
}
