//! Reads a line of input and answers.

#![no_std]
#![no_main]

use baros::{entry, print, println};

entry!(main);

fn main() {
    print!("What's your name? ");
    let mut buf = [0u8; 64];
    let mut len = 0;
    while len < buf.len() && !buf[..len].contains(&b'\n') {
        let n = baros::read(&mut buf[len..]);
        if n == 0 {
            break;
        }
        len += n;
    }
    let line = buf[..len].split(|&b| b == b'\n').next().unwrap_or(&[]);
    let name = core::str::from_utf8(line).unwrap_or("").trim();
    let name = if name.is_empty() { "stranger" } else { name };
    println!("Nice to meet you, {name}.");
}
