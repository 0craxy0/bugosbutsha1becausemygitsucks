//! BarOS: an x86_64 hobby OS that boots as a UEFI application.
//!
//! Boot stage (this file, the only user of `uefi`): validate firmware
//! tables, pick a graphics mode, reserve the kernel heap, then leave boot
//! services and hand a `BootInfo` to `kernel::start`. If anything fails
//! before that point, a text message explains it instead.
//!
//! Module map:
//! - `uefi`: firmware bindings (boot stage only).
//! - `arch`: CPU plumbing (GDT/TSS, IDT, PIC/PIT, port I/O).
//! - `mem` + `heap`: frames, page tables, kernel heap.
//! - `task`: processes, scheduler, ELF loader, system calls.
//! - `ps2` + `keymap`, `rtc`, `serial`: devices; `acpi`: power off.
//! - `fs`: the RAM disk.
//! - `kernel`: entry, interrupt dispatch, panic screen.
//! - `wm`, `apps`: window manager, compositor, built-in apps.
//! - `gfx`, `font`, `desktop`: pure rendering (also built by tools/preview).

#![no_std]
#![no_main]
// Fixed-point code reads `a * b >> 8` as intended (shift binds looser than `*`).
// Pixel loops index by coordinate on purpose; it reads clearer than iterator chains.
#![allow(clippy::precedence, clippy::needless_range_loop)]

extern crate alloc;

mod acpi;
mod apps;
mod arch;
mod desktop;
mod font;
mod fs;
mod gfx;
mod heap;
mod kernel;
mod keymap;
mod mem;
mod programs;
mod ps2;
mod rtc;
mod serial;
mod task;
mod uefi;
mod wm;

use core::ffi::c_void;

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

/// Kernel heap: 64 MiB for general use plus room for six full-screen
/// pixel buffers (desktop layers, window glass, compositor frame).
const HEAP_BASE_BYTES: usize = 64 << 20;
const SCREEN_BUFFERS: usize = 6;

enum BootError {
    NoGraphics,
    PixelFormat,
    ScreenSize,
    OutOfMemory,
}

/// Firmware entry point (the name `efi_main` is fixed by the Rust UEFI target).
///
/// # Safety
/// Firmware must pass a valid `EFI_SYSTEM_TABLE` pointer; `Firmware::new`
/// still checks it, since firmware input is untrusted.
#[unsafe(export_name = "efi_main")]
unsafe extern "efiapi" fn efi_main(image: *mut c_void, system_table: *mut SystemTable) -> Status {
    // SAFETY: this is the pointer firmware passed to efi_main.
    let fw = match unsafe { Firmware::new(system_table) } {
        Ok(fw) => fw,
        Err(status) => return status,
    };
    fw.disable_watchdog();
    let rsdp = fw.acpi_rsdp();
    let (framebuffer, heap_base, heap_bytes) = match prepare(&fw) {
        Ok(plan) => plan,
        Err(e) => {
            let reason = match e {
                BootError::NoGraphics => ucs2!("No UEFI graphics output (GOP) found.\r\n"),
                BootError::PixelFormat => ucs2!("The display has no linear 32-bit framebuffer.\r\n"),
                BootError::ScreenSize => ucs2!("Display is smaller than 800x600; the desktop needs at least that.\r\n"),
                BootError::OutOfMemory => ucs2!("Not enough memory: give the VM at least 256 MB of RAM.\r\n"),
            };
            fw.print(ucs2!("BarOS 0.3.0 (x86_64 UEFI)\r\n"));
            fw.print(reason);
            halt_forever();
        }
    };
    match fw.exit_boot_services(image) {
        Ok(map) => kernel::start(kernel::BootInfo { framebuffer, heap_base, heap_bytes, map, rsdp }),
        // Firmware state is unknown now (the console may be gone): just stop.
        Err(_) => halt_forever(),
    }
}

fn prepare(fw: &Firmware) -> Result<(uefi::Framebuffer, u64, usize), BootError> {
    let gop = fw.graphics().ok_or(BootError::NoGraphics)?;
    gop.pick_mode(fw, desktop::MAX_W, desktop::MAX_H);
    let fb = gop.framebuffer().ok_or(BootError::PixelFormat)?;
    let (w, h) = (fb.width as u32, fb.height as u32);
    if w < desktop::MIN_W || h < desktop::MIN_H || w > desktop::MAX_W || h > desktop::MAX_H {
        return Err(BootError::ScreenSize);
    }
    let bytes = (HEAP_BASE_BYTES + SCREEN_BUFFERS * fb.width * fb.height * 4).next_multiple_of(4096);
    let base = fw.allocate_pages(bytes / 4096).map_err(|_| BootError::OutOfMemory)?;
    Ok((fb, base, bytes))
}

fn halt_forever() -> ! {
    loop {
        arch::halt();
    }
}
