//! COM1 debug log (115200 8N1). QEMU tests read it via `-serial file:`.
//! Writes are best effort: with no UART present (VirtualBox default) the
//! line status reads 0xFF, so `write_byte` never waits.

use crate::arch::{inb, outb};
use core::fmt::{self, Write};

const COM1: u16 = 0x3f8;

pub fn init() {
    // SAFETY: standard 16550 setup on COM1's ports.
    unsafe {
        outb(COM1 + 1, 0x00); // no UART interrupts
        outb(COM1 + 3, 0x80); // DLAB on
        outb(COM1, 0x01); // divisor 1 = 115200 baud
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x03); // 8N1, DLAB off
        outb(COM1 + 2, 0xc7); // FIFO on, cleared
    }
}

fn write_byte(b: u8) {
    // Bounded wait for "transmit holding register empty".
    for _ in 0..100_000 {
        // SAFETY: reading the line status register has no side effects.
        if unsafe { inb(COM1 + 5) } & 0x20 != 0 {
            break;
        }
    }
    // SAFETY: data register write.
    unsafe { outb(COM1, b) };
}

pub struct Serial;

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                write_byte(b'\r');
            }
            write_byte(b);
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! kprintln {
    ($($arg:tt)*) => {{
        let _ = core::fmt::Write::write_fmt(&mut $crate::serial::Serial, format_args!($($arg)*));
        let _ = core::fmt::Write::write_str(&mut $crate::serial::Serial, "\n");
    }};
}
