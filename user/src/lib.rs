//! BarOS user runtime: system-call wrappers and an entry-point macro.
//!
//! System-call ABI (must match the kernel's `task.rs`):
//! `int 0x80` with the call number in rax and arguments in rdi, rsi;
//! the result comes back in rax. Pointers must point into the program's
//! own memory; the kernel rejects anything else.

#![no_std]

use core::arch::asm;
use core::fmt::{self, Write};

pub const SYS_EXIT: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_READ_KEY: u64 = 2;
pub const SYS_YIELD: u64 = 3;
pub const SYS_SLEEP: u64 = 4;
pub const SYS_UPTIME: u64 = 5;
pub const SYS_PID: u64 = 6;

#[inline]
fn syscall(n: u64, a: u64, b: u64) -> u64 {
    let ret;
    // SAFETY: the kernel's int 0x80 handler preserves every register except rax.
    unsafe { asm!("int 0x80", inlateout("rax") n => ret, in("rdi") a, in("rsi") b, options(nostack)) };
    ret
}

pub fn exit(code: i32) -> ! {
    syscall(SYS_EXIT, code as u64, 0);
    unreachable!("the kernel never returns from exit")
}

/// Writes bytes to the terminal that started this program.
pub fn write(bytes: &[u8]) {
    syscall(SYS_WRITE, bytes.as_ptr() as u64, bytes.len() as u64);
}

/// Next key typed into the terminal, if any (ASCII; '\n' for Enter, 8 for Backspace).
pub fn read_key() -> Option<u8> {
    match syscall(SYS_READ_KEY, 0, 0) {
        0 => None,
        k => Some(k as u8),
    }
}

/// Blocks until a key arrives, letting other programs run meanwhile.
pub fn wait_key() -> u8 {
    loop {
        if let Some(k) = read_key() {
            return k;
        }
        yield_now();
    }
}

pub fn yield_now() {
    syscall(SYS_YIELD, 0, 0);
}

pub fn sleep_ms(ms: u64) {
    syscall(SYS_SLEEP, ms, 0);
}

pub fn uptime_ms() -> u64 {
    syscall(SYS_UPTIME, 0, 0)
}

pub fn pid() -> u64 {
    syscall(SYS_PID, 0, 0)
}

pub struct Terminal;

impl Write for Terminal {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write(s.as_bytes());
        Ok(())
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{ let _ = core::fmt::Write::write_fmt(&mut $crate::Terminal, format_args!($($arg)*)); }};
}

#[macro_export]
macro_rules! println {
    () => { $crate::write(b"\n") };
    ($($arg:tt)*) => {{ $crate::print!($($arg)*); $crate::write(b"\n"); }};
}

/// Defines the program entry point: `entry!(main);` with `fn main()`.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        extern "C" fn _start() -> ! {
            $main();
            $crate::exit(0)
        }
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("panic: {}", info.message());
    exit(101)
}
