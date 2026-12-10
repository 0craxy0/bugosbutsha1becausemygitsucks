//! BarOS boot stage: an x86_64 UEFI application that draws a liquid-glass
//! desktop on the UEFI framebuffer.
//!
//! Flow: validate firmware tables -> disable watchdog -> pick a graphics mode
//! -> paint the desktop -> idle loop (cursor + clock). If graphics are not
//! usable, it falls back to a text banner. It never exits boot services yet.
//!
//! Module boundaries:
//! - `uefi`: the only code that touches firmware tables and protocols.
//! - `gfx`, `font`: pure rendering into memory buffers; no firmware access.
//! - `desktop`: layout and presentation; talks to firmware via `uefi` only.

#![no_std]
#![no_main]
// Fixed-point code reads `a * b >> 8` as intended (shift binds looser than `*`).
// Pixel loops index by coordinate on purpose; it reads clearer than iterator chains.
#![allow(clippy::precedence, clippy::needless_range_loop)]

mod desktop;
mod font;
mod gfx;
mod uefi;

use core::ffi::c_void;
use core::panic::PanicInfo;

use desktop::{Clock, Desktop, Facts};
use uefi::{Firmware, Status, SystemTable};

/// Encodes an ASCII string as a NUL-terminated UCS-2 array at compile time.
/// `N` must be `s.len() + 1`; anything else fails the build.
const fn ucs2<const N: usize>(s: &str) -> [u16; N] {
    let bytes = s.as_bytes();
    assert!(bytes.len() + 1 == N, "N must be the string length plus one");
    let mut out = [0u16; N];
    let mut i = 0;
    while i < bytes.len() {
        assert!(bytes[i].is_ascii(), "only ASCII is supported");
        out[i] = bytes[i] as u16;
        i += 1;
    }
    out
}

macro_rules! ucs2 {
    ($s:expr) => {{
        const S: &str = $s;
        static OUT: [u16; S.len() + 1] = ucs2(S);
        &OUT as &[u16]
    }};
}

/// Firmware entry point (the name `efi_main` is fixed by the Rust UEFI target).
///
/// # Safety
/// Firmware must pass a valid `EFI_SYSTEM_TABLE` pointer; `Firmware::new`
/// still checks it, since firmware input is untrusted.
#[unsafe(export_name = "efi_main")]
unsafe extern "efiapi" fn efi_main(_image: *mut c_void, system_table: *mut SystemTable) -> Status {
    // SAFETY: this is the pointer firmware passed to efi_main.
    let fw = match unsafe { Firmware::new(system_table) } {
        Ok(fw) => fw,
        Err(status) => return status,
    };
    let watchdog_disabled = !uefi::is_error(fw.disable_watchdog());

    let reason = match run_desktop(&fw, watchdog_disabled) {
        Err(DesktopError::NoGraphics) => ucs2!("No UEFI graphics output (GOP) found.\r\n"),
        Err(DesktopError::ScreenTooSmall) => ucs2!("Display is smaller than 800x600; the desktop needs at least that.\r\n"),
        Err(DesktopError::OutOfMemory) => ucs2!("Could not allocate the desktop's frame buffers.\r\n"),
    };
    // Text fallback: the desktop could not start.
    let printed = fw.print(ucs2!("BarOS 0.2.0 (x86_64 UEFI)\r\n"));
    if uefi::is_error(printed) {
        return printed;
    }
    fw.print(reason);
    if !watchdog_disabled {
        fw.print(ucs2!("warning: could not disable the UEFI watchdog; firmware may reset in ~5 minutes.\r\n"));
    }
    halt_forever()
}

enum DesktopError {
    NoGraphics,
    ScreenTooSmall,
    OutOfMemory,
}

/// Paints the desktop and runs its idle loop. Returns only on failure.
fn run_desktop(fw: &Firmware, watchdog_disabled: bool) -> Result<core::convert::Infallible, DesktopError> {
    let gop = fw.graphics().ok_or(DesktopError::NoGraphics)?;
    gop.pick_mode(fw, desktop::MAX_W, desktop::MAX_H);
    let (w, h) = gop.resolution().ok_or(DesktopError::NoGraphics)?;
    if w < desktop::MIN_W || h < desktop::MIN_H || w > desktop::MAX_W || h > desktop::MAX_H {
        return Err(DesktopError::ScreenTooSmall);
    }

    let mut absolute = fw.absolute_pointer();
    let mut relative = fw.simple_pointer();
    absolute.as_deref_mut().map(uefi::AbsolutePointer::reset);
    relative.as_deref_mut().map(uefi::SimplePointer::reset);
    let pointers = match (absolute.is_some(), relative.is_some()) {
        (true, true) => "Pointer: tablet and mouse",
        (true, false) => "Pointer: tablet",
        (false, true) => "Pointer: mouse",
        (false, false) => "No pointer device found, so no cursor",
    };

    // Calibrate the TSC against firmware's Stall for timing figures.
    let t0 = desktop::rdtsc();
    fw.stall(10_000);
    let tsc_per_ms = ((desktop::rdtsc() - t0) / 10).max(1);

    let (vendor, vendor_len) = fw.vendor::<36>();
    let facts = Facts {
        watchdog_disabled,
        // `vendor` only ever holds printable ASCII, so this cannot fail.
        vendor: core::str::from_utf8(&vendor[..vendor_len]).unwrap_or("?"),
        firmware_revision: fw.firmware_revision(),
        pointers,
        tsc_per_ms,
    };

    let mut desk =
        Desktop::new(w as usize, h as usize, |n| fw.alloc_pixels(n)).map_err(|_| DesktopError::OutOfMemory)?;
    desk.paint(&facts, clock(fw));
    desk.present(gop);
    if absolute.is_some() || relative.is_some() {
        desk.place_cursor(gop, w as i32 / 2, h as i32 / 2);
    }

    // Idle loop: `hlt` sleeps until the next firmware timer tick (~1-10 ms),
    // so an idle desktop costs almost no CPU.
    let mut next_clock = desktop::rdtsc();
    loop {
        desktop::poll_pointers(&mut desk, gop, &mut absolute, &mut relative);
        let now = desktop::rdtsc();
        if now >= next_clock {
            if let Some(c) = clock(fw) {
                desk.tick_clock(c, gop);
            }
            next_clock = now + 500 * tsc_per_ms;
        }
        halt();
    }
}

fn clock(fw: &Firmware) -> Option<Clock> {
    fw.time().map(|t| Clock { year: t.year, month: t.month, day: t.day, hour: t.hour, minute: t.minute })
}

/// Sleeps until the next interrupt. Interrupts stay enabled so firmware
/// timers (and pointer drivers) keep running.
fn halt() {
    // SAFETY: `hlt` only waits for the next interrupt.
    unsafe { core::arch::asm!("hlt", options(nomem, nostack, preserves_flags)) };
}

fn halt_forever() -> ! {
    loop {
        halt();
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    // shortcut: panics are silent until BarOS has a console abstraction to report through.
    halt_forever()
}
