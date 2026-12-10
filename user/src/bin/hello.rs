//! Greets the user and reports who and when it is.

#![no_std]
#![no_main]

use baros::{entry, println};

entry!(main);

fn main() {
    let who = baros::args().trim();
    println!("Hello{}{} from user space!", if who.is_empty() { "" } else { ", " }, who);
    println!("I am process {}, running in ring 3 with my own page tables.", baros::pid());
    println!("BarOS has been up for {} ms.", baros::uptime_ms());
}
