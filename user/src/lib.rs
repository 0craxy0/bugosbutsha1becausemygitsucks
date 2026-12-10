//! BarOS user runtime: system-call wrappers and an entry-point macro.
//!
//! System-call ABI (must match the kernel's `task.rs`):
//! `int 0x80` with the call number in rax and arguments in rdi, rsi, rdx,
//! r10; the result comes back in rax (u64::MAX means the call failed). Pointers must point into the program's
//! own memory; the kernel rejects anything else.

#![no_std]

use core::arch::asm;
use core::fmt::{self, Write};

pub const SYS_EXIT: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_YIELD: u64 = 3;
pub const SYS_SLEEP: u64 = 4;
pub const SYS_UPTIME: u64 = 5;
pub const SYS_PID: u64 = 6;
pub const SYS_ARGS: u64 = 7;
pub const SYS_READ_FILE: u64 = 8;
pub const SYS_WRITE_FILE: u64 = 9;
pub const SYS_READ: u64 = 10;
pub const SYS_WINDOW: u64 = 11;
pub const SYS_PRESENT: u64 = 12;
pub const SYS_POLL: u64 = 13;

#[inline]
fn syscall(n: u64, a: u64, b: u64) -> u64 {
    syscall4(n, a, b, 0, 0)
}

#[inline]
fn syscall4(n: u64, a: u64, b: u64, c: u64, d: u64) -> u64 {
    let ret;
    // SAFETY: the kernel's int 0x80 handler preserves every register except rax.
    unsafe {
        asm!("int 0x80", inlateout("rax") n => ret, in("rdi") a, in("rsi") b, in("rdx") c, in("r10") d, options(nostack))
    };
    ret
}

/// Command-line arguments: everything typed after the program name
/// (at most 256 bytes; the terminal only passes ASCII).
pub fn args() -> &'static str {
    static mut BUF: [u8; 256] = [0; 256];
    // SAFETY: single-threaded program; BUF is only written here, before any reader.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
    let n = syscall(SYS_ARGS, buf.as_mut_ptr() as u64, buf.len() as u64);
    let n = if n == u64::MAX { 0 } else { (n as usize).min(buf.len()) };
    core::str::from_utf8(&buf[..n]).unwrap_or("")
}

/// Reads RAM-disk file `name` into `buf`. Returns the file's full size
/// (which may exceed `buf.len()`; only `buf.len()` bytes are copied).
pub fn read_file(name: &str, buf: &mut [u8]) -> Option<usize> {
    let r = syscall4(SYS_READ_FILE, name.as_ptr() as u64, name.len() as u64, buf.as_mut_ptr() as u64, buf.len() as u64);
    (r != u64::MAX).then_some(r as usize)
}

/// Creates or replaces RAM-disk file `name`.
pub fn write_file(name: &str, data: &[u8]) -> bool {
    syscall4(SYS_WRITE_FILE, name.as_ptr() as u64, name.len() as u64, data.as_ptr() as u64, data.len() as u64) == 0
}

pub fn exit(code: i32) -> ! {
    syscall(SYS_EXIT, code as u64, 0);
    unreachable!("the kernel never returns from exit")
}

/// Writes bytes to the terminal that started this program (or to the next
/// program in a pipe). Blocks while the reader is behind.
pub fn write(mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let n = syscall(SYS_WRITE, bytes.as_ptr() as u64, bytes.len() as u64);
        if n == u64::MAX || n == 0 {
            return;
        }
        bytes = &bytes[(n as usize).min(bytes.len())..];
    }
}

/// Reads input (piped from the previous program, or typed keys) into `buf`.
/// Blocks until some arrives; returns 0 at the end of input.
pub fn read(buf: &mut [u8]) -> usize {
    match syscall(SYS_READ, buf.as_mut_ptr() as u64, buf.len() as u64) {
        u64::MAX => 0,
        n => n as usize,
    }
}

/// Input from this program's own window (keys, pointer records); returns 0
/// at once when none is waiting. Terminal input comes through `read`.
pub fn poll(buf: &mut [u8]) -> usize {
    match syscall(SYS_POLL, buf.as_mut_ptr() as u64, buf.len() as u64) {
        u64::MAX => 0,
        n => n as usize,
    }
}

/// Keys as a program's own window delivers them through `poll` / `Events`.
pub mod keys {
    pub const ESCAPE: u8 = 27;
    pub const UP: u8 = 0x80;
    pub const DOWN: u8 = 0x81;
    pub const LEFT: u8 = 0x82;
    pub const RIGHT: u8 = 0x83;
}

/// What a program's own window sends it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// ASCII, or one of `keys::*`.
    Key(u8),
    /// Button pressed, dragged, released, at (x, y) in the window.
    Down(u16, u16),
    Move(u16, u16),
    Up(u16, u16),
}

/// Decodes window input (keys and 5-byte pointer records) without blocking.
pub struct Events {
    buf: [u8; 256],
    len: usize,
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}

impl Events {
    pub const fn new() -> Self {
        Self { buf: [0; 256], len: 0 }
    }

    /// The next event, if one has arrived.
    pub fn next_event(&mut self) -> Option<Event> {
        if self.len < self.buf.len() {
            self.len += poll(&mut self.buf[self.len..]);
        }
        let &kind = self.buf[..self.len].first()?;
        let size = if (0x90..=0x92).contains(&kind) { 5 } else { 1 };
        if self.len < size {
            return None; // the rest of a pointer record is still on its way
        }
        let b = self.buf;
        let (x, y) = (u16::from_le_bytes([b[1], b[2]]), u16::from_le_bytes([b[3], b[4]]));
        let event = match kind {
            0x90 => Event::Down(x, y),
            0x91 => Event::Move(x, y),
            0x92 => Event::Up(x, y),
            k => Event::Key(k),
        };
        self.buf.copy_within(size..self.len, 0);
        self.len -= size;
        Some(event)
    }
}

/// Opens a window of `w` x `h` pixels (16..=1024 x 16..=768) for this
/// program. Keys and clicks in it arrive through `poll` / `Events`; closing it ends
/// the program. Only one per program.
pub fn window(w: usize, h: usize, title: &str) -> bool {
    syscall4(SYS_WINDOW, w as u64, h as u64, title.as_ptr() as u64, title.len() as u64) == 0
}

/// Shows a frame in the window: `w * h` pixels, 0x00RRGGBB, row by row.
pub fn present(pixels: &[u32]) -> bool {
    syscall(SYS_PRESENT, pixels.as_ptr() as u64, pixels.len() as u64) == 0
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
