//! Reads a line of keyboard input and answers.

#![no_std]
#![no_main]

use baros::{entry, print, println};

entry!(main);

fn main() {
    print!("What's your name? ");
    let mut name = [0u8; 40];
    let mut len = 0;
    loop {
        match baros::wait_key() {
            b'\n' => break,
            8 if len > 0 => {
                len -= 1;
                baros::write(&[8]);
            }
            k @ 0x20..=0x7e if len < name.len() => {
                name[len] = k;
                len += 1;
                baros::write(&[k]);
            }
            _ => {}
        }
    }
    println!();
    let name = core::str::from_utf8(&name[..len]).unwrap_or("stranger");
    let name = if name.trim().is_empty() { "stranger" } else { name.trim() };
    println!("Nice to meet you, {name}.");
}
