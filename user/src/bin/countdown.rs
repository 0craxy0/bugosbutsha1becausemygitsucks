//! Counts down with the sleep system call; uses no CPU while waiting.

#![no_std]
#![no_main]

use baros::{entry, println};

entry!(main);

fn main() {
    for n in (1..=5).rev() {
        println!("{n}...");
        baros::sleep_ms(1000);
    }
    println!("Liftoff.");
}
