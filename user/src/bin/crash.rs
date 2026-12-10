//! Tries to read kernel memory. The kernel stops this program with a page
//! fault and keeps running: user programs cannot touch kernel pages.

#![no_std]
#![no_main]

use baros::{entry, println};

entry!(main);

fn main() {
    println!("Reading kernel memory at 0x100000...");
    // SAFETY: deliberately invalid; this demonstrates memory protection.
    let value = unsafe { core::ptr::read_volatile(0x10_0000 as *const u64) };
    println!("This line never prints ({value}).");
}
