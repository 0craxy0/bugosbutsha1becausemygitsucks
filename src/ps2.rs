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
/// on mouse reporting. Call with interrupts disabled. Returns whether a mouse answered.
pub fn init() -> bool {
    command(0xad); // disable keyboard port
    command(0xa7); // disable mouse port
    while wait_read().is_some() {} // flush
    command(0x20);
    let config = wait_read().unwrap_or(0x41);
    command(0x60);
    // IRQ1 + IRQ12 on, both clocks on (bits 4/5 clear), translation on.
    write_data((config | 0x03 | 0x40) & !0x30);
    command(0xae);
    command(0xa8);
    let mouse = mouse_command(0xf6) && mouse_command(0xf4);
    while wait_read().is_some() {}
    mouse
}

/// IRQ1 / IRQ12 handlers: move the byte into its queue.
pub fn on_irq(mouse: bool) {
    // SAFETY: status/data reads acknowledge the controller's byte.
    unsafe {
        if inb(STATUS) & 1 == 0 {
            return;
        }
        let b = inb(DATA);
        if mouse { MOUSE.with(|r| r.push(b)) } else { KEYBOARD.with(|r| r.push(b)) }
    }
}
