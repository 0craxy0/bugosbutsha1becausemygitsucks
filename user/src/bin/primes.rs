//! Finds primes forever. CPU-bound on purpose: the desktop stays responsive
//! because the kernel preempts it. Stop it with Ctrl+C.

#![no_std]
#![no_main]

use baros::{entry, println};

entry!(main);

fn is_prime(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    let mut d = 2;
    while d * d <= n {
        if n.is_multiple_of(d) {
            return false;
        }
        d += 1;
    }
    true
}

fn main() {
    println!("Counting primes. Press Ctrl+C to stop.");
    let start = baros::uptime_ms();
    let mut count = 0u64;
    let mut n = 1u64;
    loop {
        n += 1;
        if is_prime(n) {
            count += 1;
            if count.is_multiple_of(2500) {
                println!("prime #{count} is {n}\t({} s)", (baros::uptime_ms() - start) / 1000);
            }
        }
    }
}
