//! Counts lines, words and bytes: `wc FILE...`, or its input (`hello | wc`;
//! typed input ends with Ctrl+D).

#![no_std]
#![no_main]

use baros::{entry, println};

entry!(main);

#[derive(Default)]
struct Count {
    lines: usize,
    words: usize,
    bytes: usize,
    in_word: bool,
}

impl Count {
    fn feed(&mut self, data: &[u8]) {
        for &b in data {
            self.lines += (b == b'\n') as usize;
            let space = b.is_ascii_whitespace();
            self.words += (!space && !self.in_word) as usize;
            self.in_word = !space;
        }
        self.bytes += data.len();
    }
}

fn main() {
    static mut BUF: [u8; 1 << 20] = [0; 1 << 20]; // the largest RAM-disk file
    // SAFETY: single-threaded; the only reference to BUF.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
    let args = baros::args();
    if args.trim().is_empty() {
        let mut c = Count::default();
        loop {
            let n = baros::read(buf);
            if n == 0 {
                break;
            }
            c.feed(&buf[..n]);
        }
        println!("{}\t{}\t{}", c.lines, c.words, c.bytes);
        return;
    }
    for name in args.split_whitespace() {
        let Some(size) = baros::read_file(name, buf) else {
            println!("wc: no file '{name}'");
            continue;
        };
        let mut c = Count::default();
        c.feed(&buf[..size.min(buf.len())]);
        let note = if size > buf.len() { " (counted the first 1 MiB)" } else { "" };
        println!("{}\t{}\t{size}\t{name}{note}", c.lines, c.words);
    }
}
