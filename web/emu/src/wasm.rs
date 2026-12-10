//! C-ABI exports for the browser page. One machine per page.

use crate::machine::{M, Power};

static mut MACHINE: Option<Box<M>> = None;
static mut IMAGE: Vec<u8> = Vec::new();

#[allow(static_mut_refs)]
fn m() -> &'static mut M {
    // SAFETY: wasm is single threaded and the page calls emu_new first.
    unsafe { MACHINE.as_deref_mut().expect("emu_new not called") }
}

/// Creates the machine. Call again to power-cycle.
#[unsafe(no_mangle)]
pub extern "C" fn emu_new(ram_mib: u32, width: u32, height: u32) {
    // SAFETY: single threaded.
    unsafe { MACHINE = Some(M::new(ram_mib, width, height)) };
}

/// Buffer of `len` bytes for the page to copy baros.efi into.
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub extern "C" fn emu_image_buffer(len: u32) -> *mut u8 {
    // SAFETY: single threaded.
    unsafe {
        IMAGE = vec![0; len as usize];
        IMAGE.as_mut_ptr()
    }
}

/// Loads the image into the machine. 0 = ok; otherwise the reason is in the serial log.
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub extern "C" fn emu_boot() -> u32 {
    // SAFETY: single threaded.
    let image = unsafe { IMAGE.clone() };
    match m().boot(&image) {
        Ok(()) => 0,
        Err(e) => {
            m().log(&format!("[emu] boot failed: {e}\r\n"));
            1
        }
    }
}

/// Runs up to `budget` instructions at real time `now_ms`.
/// Returns 0 running, 1 idle (halted), 2 powered off, 3 reset requested, 4 crashed.
#[unsafe(no_mangle)]
pub extern "C" fn emu_run(budget: u32, now_ms: f64) -> u32 {
    let m = m();
    m.run(budget, now_ms);
    match m.power {
        Power::On if m.halted => 1,
        Power::On => 0,
        Power::Off => 2,
        Power::Reset => 3,
        Power::Crashed => 4,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn emu_ms_to_tick(now_ms: f64) -> f64 {
    m().ms_to_tick(now_ms)
}

/// Refreshes the RGBA screen copy; returns 1 if it changed.
#[unsafe(no_mangle)]
pub extern "C" fn emu_screen_update() -> u32 {
    m().update_screen() as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn emu_screen() -> *const u8 {
    m().screen.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn emu_serial() -> *const u8 {
    m().serial.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn emu_serial_len() -> u32 {
    m().serial.len() as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn emu_serial_clear() {
    m().serial.clear();
}

/// One scancode byte (set 1, as the i8042 delivers with translation on).
#[unsafe(no_mangle)]
pub extern "C" fn emu_key(byte: u32) {
    m().key(byte as u8);
}

/// Relative mouse motion (+dy = down), wheel clicks (+ = down), buttons (bit 0 left, bit 1 right).
#[unsafe(no_mangle)]
pub extern "C" fn emu_mouse(dx: i32, dy: i32, wheel: i32, buttons: u32) {
    m().mouse(dx, dy, wheel, buttons as u8);
}

#[unsafe(no_mangle)]
pub extern "C" fn emu_mouse_ready() -> u32 {
    m().ps2.mouse_on as u32
}

/// Wall clock for the CMOS RTC.
#[unsafe(no_mangle)]
pub extern "C" fn emu_set_clock(year: u32, month: u32, day: u32, hour: u32, minute: u32, second: u32) {
    m().clock = [(year % 100) as u8, month as u8, day as u8, hour as u8, minute as u8, second as u8];
}

#[unsafe(no_mangle)]
pub extern "C" fn emu_instructions() -> f64 {
    m().insns as f64
}

/// Kernel image built into this module (empty unless built with BAROS_EFI).
static EMBEDDED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/embedded.efi"));

#[unsafe(no_mangle)]
pub extern "C" fn emu_embedded_len() -> u32 {
    EMBEDDED.len() as u32
}

/// Uses the built-in image as the one to boot.
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub extern "C" fn emu_use_embedded() {
    // SAFETY: single threaded.
    unsafe { IMAGE = EMBEDDED.to_vec() };
}
