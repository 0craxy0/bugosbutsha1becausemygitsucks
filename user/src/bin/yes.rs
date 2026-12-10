//! Prints a line forever, as fast as the terminal takes it. Shows that
//! output blocks (instead of being lost) when the terminal falls behind.
//! Stop it with Ctrl+C.

#![no_std]
#![no_main]

use baros::{entry, println};

entry!(main);

fn main() {
    let mut n = 0u64;
    loop {
        n += 1;
        println!("y {n}");
    }
}
