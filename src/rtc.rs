//! CMOS real-time clock (wall time for the desktop clock and `date`).

use crate::arch::{inb, outb, without_interrupts};
use crate::desktop::Clock;

fn read(reg: u8) -> u8 {
    // SAFETY: selects a CMOS register (NMI stays enabled: bit 7 clear) and reads it.
    unsafe {
        outb(0x70, reg);
        inb(0x71)
    }
}

#[derive(PartialEq, Clone, Copy)]
struct Raw([u8; 7]);

fn snapshot() -> Raw {
    // Wait out an update in progress (status A bit 7), bounded.
    for _ in 0..10_000 {
        if read(0x0a) & 0x80 == 0 {
            break;
        }
    }
    Raw([read(0x00), read(0x02), read(0x04), read(0x07), read(0x08), read(0x09), read(0x0b)])
}

pub struct Time {
    pub clock: Clock,
    pub second: u8,
}

/// Reads the RTC until two reads agree, so no field is torn by an update.
/// Returns None if the values are out of range (no RTC, or garbage).
pub fn now() -> Option<Time> {
    let raw = without_interrupts(|| {
        let mut a = snapshot();
        for _ in 0..5 {
            let b = snapshot();
            if a == b {
                break;
            }
            a = b;
        }
        a
    });
    let [s, m, h, d, mo, y, status_b] = raw.0;
    let binary = status_b & 0x04 != 0;
    let h24 = status_b & 0x02 != 0;
    let bcd = |v: u8| if binary { v } else { (v & 0x0f) + (v >> 4) * 10 };
    let pm = h & 0x80 != 0;
    let mut hour = bcd(h & 0x7f);
    if !h24 {
        hour %= 12;
        if pm {
            hour += 12;
        }
    }
    let (second, minute, day, month) = (bcd(s), bcd(m), bcd(d), bcd(mo));
    // shortcut: assumes the 21st century instead of reading the ACPI century register.
    let year = 2000 + bcd(y) as u16;
    let ok = second < 60 && minute < 60 && hour < 24 && (1..=31).contains(&day) && (1..=12).contains(&month);
    ok.then_some(Time { clock: Clock { year, month, day, hour, minute }, second })
}
