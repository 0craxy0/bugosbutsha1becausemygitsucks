//! i8042 PS/2 controller: keyboard (port 1) and mouse (port 2).
//! The IRQ handlers only queue raw bytes; task 0 decodes them (keymap.rs).
//! In VirtualBox the VM needs a PS/2 mouse (`--mouse ps2`): the default USB
//! tablet is invisible to this driver.

use crate::arch::{inb, outb, Global};

const DATA: u16 = 0x60;
const STATUS: u16 = 0x64;
const CMD: u16 = 0x64;

/// Fixed-size byte queue filled by IRQ handlers (no allocation in interrupts).
pub struct Ring {
    buf: [u8; 256],
    head: usize,
    len: usize,
}

impl Ring {
    const fn new() -> Self {
        Self { buf: [0; 256], head: 0, len: 0 }
    }

    fn push(&mut self, b: u8) {
        if self.len < self.buf.len() {
            self.buf[(self.head + self.len) % self.buf.len()] = b;
            self.len += 1;
        } // else: drop the byte; the decoders resynchronise
    }

    pub fn pop(&mut self) -> Option<u8> {
        (self.len > 0).then(|| {
            let b = self.buf[self.head];
            self.head = (self.head + 1) % self.buf.len();
            self.len -= 1;
            b
        })
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

pub static KEYBOARD: Global<Ring> = Global::new(Ring::new());
pub static MOUSE: Global<Ring> = Global::new(Ring::new());

fn wait_write() {
    for _ in 0..100_000 {
        // SAFETY: status read has no side effects.
        if unsafe { inb(STATUS) } & 2 == 0 {
            return;
        }
    }
}

fn wait_read() -> Option<u8> {
    for _ in 0..100_000 {
        // SAFETY: status read; data read pops the byte we waited for.
        unsafe {
            if inb(STATUS) & 1 != 0 {
                return Some(inb(DATA));
            }
        }
    }
    None
}

fn command(c: u8) {
    wait_write();
    // SAFETY: controller command port.
    unsafe { outb(CMD, c) };
}

fn write_data(b: u8) {
    wait_write();
    // SAFETY: controller data port.
    unsafe { outb(DATA, b) };
}

/// Sends `b` to the mouse and waits for its ACK (0xFA).
fn mouse_command(b: u8) -> bool {
    command(0xd4);
    write_data(b);
    wait_read() == Some(0xfa)
}

/// Enables both ports with interrupts and scancode translation, and turns
/// on mouse reporting. Call with interrupts disabled. Returns whether a
/// mouse answered, and whether it has a wheel (4-byte IntelliMouse packets).
pub fn init() -> (bool, bool) {
    // SAFETY: status read. 0xFF means nothing answers at 0x64: no i8042.
    if unsafe { inb(STATUS) } == 0xff {
        return (false, false);
    }
    command(0xad); // disable keyboard port
    command(0xa7); // disable mouse port
    flush();
    command(0x20);
    let config = wait_read().unwrap_or(0x41);
    command(0x60);
    // IRQ1 + IRQ12 on, both clocks on (bits 4/5 clear), translation on.
    write_data((config | 0x03 | 0x40) & !0x30);
    command(0xae);
    command(0xa8);
    let defaults = mouse_command(0xf6);
    // IntelliMouse handshake: sample rates 200, 100, 80, then the ID reads 3.
    let wheel = defaults
        && [200, 100, 80].iter().all(|&rate| mouse_command(0xf3) && mouse_command(rate))
        && mouse_command(0xf2)
        && wait_read() == Some(3);
    let mouse = defaults && mouse_command(0xf4);
    flush();
    (mouse, mouse && wheel)
}

/// Drops pending bytes (bounded, in case the controller misbehaves).
fn flush() {
    for _ in 0..64 {
        if wait_read().is_none() {
            break;
        }
    }
}

/// Moves any byte already waiting into its queue. Call after reprogramming
/// the PIC: a byte that arrived earlier holds IRQ1/12 high, and the PIC
/// would never see a new edge, leaving that device dead.
pub fn drain() {
    for _ in 0..64 {
        if !read_one() {
            break;
        }
    }
}

/// IRQ1 / IRQ12 handler: move the waiting byte into its queue.
pub fn on_irq() {
    read_one();
}

/// Reads one byte if available, routed by the status register's AUX bit
/// (not by which IRQ fired). Returns whether there was one.
fn read_one() -> bool {
    // SAFETY: status/data reads acknowledge the controller's byte.
    unsafe {
        let status = inb(STATUS);
        if status & 1 == 0 || status == 0xff {
            return false;
        }
        let b = inb(DATA);
        if status & 0x20 != 0 { MOUSE.with(|r| r.push(b)) } else { KEYBOARD.with(|r| r.push(b)) }
    }
    true
}
