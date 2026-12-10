//! Counts lines, words and bytes of RAM-disk files: `wc FILE...`

#![no_std]
#![no_main]

use baros::{entry, println};

entry!(main);

fn main() {
    let args = baros::args();
    if args.trim().is_empty() {
        println!("usage: wc FILE...");
        baros::exit(1);
    }
    static mut BUF: [u8; 64 * 1024] = [0; 64 * 1024];
    // SAFETY: single-threaded; the only reference to BUF.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
    for name in args.split_whitespace() {
        let Some(size) = baros::read_file(name, buf) else {
            println!("wc: no file '{name}'");
            continue;
        };
        let data = &buf[..size.min(buf.len())];
        let lines = data.iter().filter(|&&b| b == b'\n').count();
        let words = data.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty()).count();
        let note = if size > buf.len() { " (counted the first 64 KiB)" } else { "" };
        println!("{lines}\t{words}\t{size}\t{name}{note}");
    }
}
