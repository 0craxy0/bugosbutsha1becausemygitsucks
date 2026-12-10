//! Kernel entry after ExitBootServices, the interrupt dispatcher and the
//! panic screen. From here on nothing calls firmware.

use alloc::boxed::Box;
use alloc::vec;
use core::arch::asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::{self, Frame, IRQ_BASE, SYSCALL_VECTOR};
use crate::font::{UI, UI_STRONG};
use crate::task::{self, SCHED};
use crate::uefi::{Framebuffer, MemoryMap};
use crate::{gfx, kprintln, mem, ps2, wm};

/// Everything the boot stage hands over.
pub struct BootInfo {
    pub framebuffer: Framebuffer,
    pub heap_base: u64,
    pub heap_bytes: usize,
    pub map: MemoryMap,
    /// ACPI root pointer from the UEFI configuration table, if any.
    pub rsdp: Option<u64>,
}

const KERNEL_STACK: usize = 256 * 1024;

/// Entered with interrupts disabled, right after ExitBootServices.
pub fn start(info: BootInfo) -> ! {
    // The UEFI spec doesn't promise IF = 0 after ExitBootServices.
    arch::disable_interrupts();
    crate::serial::init();
    kprintln!("BarOS kernel: boot services exited");
    // SAFETY: the boot stage reserved this block (LoaderData) for the heap.
    unsafe { mem::init_heap(info.heap_base, info.heap_bytes) };
    arch::init_cpu();
    let fb = info.framebuffer;
    set_panic_screen(&fb);
    if let Err(e) = mem::init(&info.map, fb.base + fb.size as u64) {
        panic!("{e}");
    }
    match info.rsdp.map(crate::acpi::init) {
        Some(Ok(())) => kprintln!("acpi: S5 power-off ready"),
        Some(Err(e)) => kprintln!("acpi: {e}; shutdown will use emulator ports"),
        None => kprintln!("acpi: no RSDP from firmware"),
    }
    if let Some(rsdp) = info.rsdp {
        kprintln!("acpi: masked {} IOAPIC(s)", crate::acpi::mask_ioapics(rsdp));
    }
    let (used, total) = mem::frame_usage();
    kprintln!("memory: {} MiB in frames ({} used), heap {} MiB", total / 256, used, info.heap_bytes >> 20);

    // Leave the firmware's stack (BootServicesData) for one of our own.
    let stack = Box::leak(vec![0u128; KERNEL_STACK / 16].into_boxed_slice());
    let top = stack.as_ptr() as u64 + KERNEL_STACK as u64;
    let info = Box::leak(Box::new(info));
    // SAFETY: `top` is the 16-aligned end of a fresh stack; kernel_main never returns.
    unsafe {
        asm!(
            "mov rsp, {top}",
            "xor ebp, ebp",
            "call {main}",
            "ud2",
            top = in(reg) top,
            main = sym kernel_main,
            in("rdi") info as *const BootInfo,
            options(noreturn),
        )
    }
}

extern "sysv64" fn kernel_main(info: &'static BootInfo) -> ! {
    let (mouse, wheel) = ps2::init();
    kprintln!("ps/2: mouse {}", if wheel { "found (wheel)" } else if mouse { "found" } else { "not found" });
    task::init();
    crate::fs::init();
    let memory_mib = mem::frame_usage().1 / 256 + (info.heap_bytes >> 20) as u64;
    let mut wm = wm::Wm::new(info.framebuffer, memory_mib, mouse, wheel);
    arch::init_local_apic();
    arch::init_pic_and_timer();
    ps2::drain();
    kprintln!("desktop up; interrupts on");
    arch::enable_interrupts();
    wm.run()
}

/// Called from `isr_common` with the saved registers; returns the frame to
/// resume (a different task's on a context switch). Runs with IF = 0.
pub extern "sysv64" fn interrupt_dispatch(frame: *mut Frame) -> *mut Frame {
    // SAFETY: isr_common passes a pointer to the frame it just pushed.
    let f = unsafe { &mut *frame };
    let vector = f.vector;
    if vector == 2 {
        // NMIs ignore IF and may land inside a `with` section: touch no state.
        kprintln!("NMI at {:#x} (ignored)", f.rip);
        return frame;
    }
    SCHED.with(|s| match vector {
        0..=31 if f.is_user() => {
            let mut msg = alloc::string::String::from(task::exception_name(vector));
            if vector == 14 {
                let _ = write!(msg, " (address {:#x})", arch::read_cr2());
            }
            msg.push('\n');
            s.exit_current(128 + vector as i64, &msg);
            s.switch(frame, false)
        }
        0..=31 => panic!(
            "{} (vector {}, error {:#x}) at {:#x}, cr2 {:#x}",
            task::exception_name(vector),
            vector,
            f.error,
            f.rip,
            arch::read_cr2()
        ),
        v if v == IRQ_BASE + arch::IRQ_TIMER => {
            s.tick();
            arch::end_of_interrupt(arch::IRQ_TIMER);
            s.switch(frame, false)
        }
        v if v == IRQ_BASE + arch::IRQ_KEYBOARD || v == IRQ_BASE + arch::IRQ_MOUSE => {
            let irq = v - IRQ_BASE;
            ps2::on_irq();
            arch::end_of_interrupt(irq);
            s.switch(frame, true) // input goes straight to the UI
        }
        v if (IRQ_BASE..IRQ_BASE + 16).contains(&v) => {
            arch::end_of_interrupt(v - IRQ_BASE);
            frame
        }
        v if v == SYSCALL_VECTOR as u64 => {
            if s.syscall(f) {
                s.switch(frame, false)
            } else {
                frame
            }
        }
        _ => frame,
    })
}

/// Task 0 gives the CPU to ready user tasks (they get it back to it by the timer or input).
pub fn yield_now() {
    // SAFETY: int 0x80 with rax = 3 (yield); the handler preserves all other registers.
    unsafe { asm!("int 0x80", inlateout("rax") 3u64 => _, in("rdi") 0u64, in("rsi") 0u64) };
}

// ---------------------------------------------------------------- panic

static FB_BASE: AtomicU64 = AtomicU64::new(0);
static FB_STRIDE: AtomicU64 = AtomicU64::new(0);
static FB_W: AtomicU64 = AtomicU64::new(0);
static FB_H: AtomicU64 = AtomicU64::new(0);
static PANICKING: AtomicBool = AtomicBool::new(false);

fn set_panic_screen(fb: &Framebuffer) {
    FB_BASE.store(fb.base, Ordering::Relaxed);
    FB_STRIDE.store(fb.stride as u64, Ordering::Relaxed);
    FB_W.store(fb.width as u64, Ordering::Relaxed);
    FB_H.store(fb.height as u64, Ordering::Relaxed);
}

/// Fixed buffer for formatting without the heap (it may be what failed).
struct Text {
    buf: [u8; 512],
    len: usize,
}

impl Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = if b.is_ascii_graphic() || b == b' ' { b } else { b'?' };
                self.len += 1;
            }
        }
        Ok(())
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    arch::disable_interrupts();
    if PANICKING.swap(true, Ordering::Relaxed) {
        loop {
            arch::halt();
        }
    }
    kprintln!("KERNEL PANIC: {}", info);
    let mut text = Text { buf: [0; 512], len: 0 };
    let _ = write!(text, "{}", info.message());
    if let Some(l) = info.location() {
        let _ = write!(text, " ({}:{})", l.file(), l.line());
    }
    let base = FB_BASE.load(Ordering::Relaxed);
    if base != 0 {
        let (stride, w, h) = (FB_STRIDE.load(Ordering::Relaxed), FB_W.load(Ordering::Relaxed), FB_H.load(Ordering::Relaxed));
        // SAFETY: the framebuffer is identity mapped and holds stride * h pixels.
        let px = unsafe { core::slice::from_raw_parts_mut(base as *mut u32, (stride * h) as usize) };
        // Gray reads the same in RGB and BGR framebuffers.
        px.fill(gfx::rgb(0x22, 0x22, 0x22));
        let mut c = gfx::Canvas::new(px, stride as usize, h as usize);
        let x = 64;
        gfx::text(&mut c, &UI_STRONG, x, 64, b"BarOS stopped: kernel panic", gfx::WHITE, 256, 0);
        // Wrap the message to the screen width.
        let max = w as i32 - 2 * x;
        let mut y = 64 + UI_STRONG.height as i32 + 16;
        let mut line_start = 0;
        let msg = &text.buf[..text.len];
        for i in 0..=msg.len() {
            if i == msg.len() || gfx::text_width(&UI, &msg[line_start..=i.min(msg.len() - 1)], 0) > max {
                gfx::text(&mut c, &UI, x, y, &msg[line_start..i], gfx::WHITE, 220, 0);
                y += UI.height as i32 + 6;
                line_start = i;
            }
        }
        gfx::text(&mut c, &UI, x, y + 16, b"Restart the computer to continue.", gfx::WHITE, 150, 0);
    }
    loop {
        arch::halt();
    }
}
