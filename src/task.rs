//! Processes: the scheduler, the ELF loader and the system calls.
//!
//! Task 0 is the kernel's UI loop on the boot stack. Every other task is a
//! ring-3 program with its own address space and a 16 KiB kernel stack.
//! Context switches happen only in `interrupt_dispatch` (kernel.rs): it
//! hands the interrupted frame to `Scheduler::switch` and resumes whatever
//! frame comes back. A user task is always interrupted from ring 3, so its
//! saved frame sits at the top of its own kernel stack (TSS.rsp0).
//!
//! All scheduler state lives in `SCHED` (a `Global`): interrupt handlers
//! touch it with interrupts already off, and task 0 goes through `with`.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{self, Frame, Global, USER_CODE, USER_DATA};
use crate::mem::{AddressSpace, PAGE, USER_BASE};

const KSTACK: usize = 16 * 1024;
/// User stack: 64 KiB ending 1 GiB into user space.
const USER_STACK_TOP: u64 = USER_BASE + (1 << 30);
const USER_STACK: u64 = 64 * 1024;
/// Programs must fit below this (keeps them clear of the stack).
const USER_IMAGE_MAX: u64 = 256 << 20;
/// Output a task may queue before `write` starts reporting 0 bytes written.
const OUT_CAP: usize = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ready,
    Sleeping { until: u64 },
    Exited(i64),
}

#[repr(C, align(16))]
struct KernelStack([u8; KSTACK]);

/// Written at the bottom of every task's kernel stack and checked on each
/// switch: the stacks have no guard page, so this turns an overflow into a
/// clear panic instead of silent heap corruption.
const STACK_CANARY: [u8; 8] = *b"BarOSstk";

pub struct Task {
    pub pid: u64,
    pub name: &'static str,
    pub state: State,
    /// Saved frame (task 0: wherever it was interrupted).
    frame: *mut Frame,
    kstack: Option<Box<KernelStack>>,
    space: Option<AddressSpace>,
    /// Mapped user ranges [start, end): what system calls may touch.
    extents: Vec<(u64, u64)>,
    pub output: Vec<u8>,
    /// Why the task ended (fault, kill): always shown in its terminal, never
    /// piped or redirected.
    notice: String,
    pub input: VecDeque<u8>,
    pub cpu_ticks: u64,
    /// Window of the terminal that started it.
    pub owner: usize,
    /// Command-line arguments (everything after the program name).
    args: String,
    /// Pipe: this task's output feeds that task's input instead of the terminal.
    pub pipe_to: Option<u64>,
    /// No more input will come (writer exited, or Ctrl+D): `read` returns 0.
    pub eof: bool,
    /// The program's own window, once it asked for one.
    pub gfx: Option<Gfx>,
}

/// A user program's window: what it asked for and its latest frame.
pub struct Gfx {
    pub w: usize,
    pub h: usize,
    pub title: String,
    /// 0x00RRGGBB, `w * h` of them.
    pub pixels: Vec<u32>,
    /// Keys and pointer records from the window, for `poll` (separate from
    /// the terminal's input, which `read` gets).
    pub events: VecDeque<u8>,
    /// The window manager has opened the window.
    pub opened: bool,
    /// `pixels` changed since the window manager last copied them.
    pub fresh: bool,
}

/// Largest window a program may ask for (its frame lives on the kernel heap,
/// three times over: here, in the app and in the window's pixels).
pub const GFX_MAX: (usize, usize) = (1024, 768);
/// Programs with windows at once (each can hold ~9 MiB of kernel heap).
const GFX_MAX_WINDOWS: usize = 6;

impl Task {
    fn kstack_top(&self) -> u64 {
        self.kstack.as_ref().map_or(0, |s| s.0.as_ptr() as u64 + KSTACK as u64)
    }

    pub fn memory(&self) -> u64 {
        self.space.as_ref().map_or(0, |s| s.bytes()) + if self.kstack.is_some() { KSTACK as u64 } else { 0 }
    }

    fn user_range_ok(&self, ptr: u64, len: u64) -> bool {
        let Some(end) = ptr.checked_add(len) else { return false };
        len == 0 || self.extents.iter().any(|&(s, e)| s <= ptr && end <= e)
    }

    /// The task's memory [ptr, ptr+len) as a slice, if it is all mapped user memory.
    /// Only valid while this task's address space is the live CR3 (in its syscalls).
    fn user_bytes(&self, ptr: u64, len: u64) -> Option<&'static [u8]> {
        // SAFETY: checked to lie in this task's mapped user pages.
        self.user_range_ok(ptr, len).then(|| unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) })
    }

    /// Copies `data` (truncated to `len`) into the task's buffer at `ptr`.
    fn copy_out(&self, ptr: u64, len: u64, data: &[u8]) -> Option<()> {
        let n = data.len().min(len as usize);
        if !self.user_range_ok(ptr, n as u64) {
            return None;
        }
        // SAFETY: as `user_bytes`; user pages are always writable.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, n) };
        Some(())
    }
}

pub struct Scheduler {
    pub tasks: Vec<Task>,
    current: usize,
    next_pid: u64,
    pub ticks: u64,
    /// Ticks spent halted in task 0 with nothing to do.
    pub idle_ticks: u64,
}

/// Set by task 0 around its `hlt`, so idle time is not billed as kernel CPU.
pub static IDLE: AtomicBool = AtomicBool::new(false);

pub static SCHED: Global<Scheduler> = Global::new(Scheduler { tasks: Vec::new(), current: 0, next_pid: 1, ticks: 0, idle_ticks: 0 });

/// Registers task 0 (the running kernel loop). Call once before interrupts are enabled.
pub fn init() {
    SCHED.with(|s| {
        s.tasks.push(Task {
            pid: 0,
            name: "kernel",
            state: State::Ready,
            frame: core::ptr::null_mut(),
            kstack: None,
            space: None,
            extents: Vec::new(),
            output: Vec::new(),
            notice: String::new(),
            input: VecDeque::new(),
            cpu_ticks: 0,
            owner: usize::MAX,
            args: String::new(),
            pipe_to: None,
            eof: false,
            gfx: None,
        });
    });
}

pub fn idle_ticks() -> u64 {
    SCHED.with(|s| s.idle_ticks)
}

pub fn uptime_ms() -> u64 {
    SCHED.with(|s| s.ticks) * arch::MS_PER_TICK
}

impl Scheduler {
    fn cur(&mut self) -> &mut Task {
        &mut self.tasks[self.current]
    }

    /// True if some user task could run now (task 0 then yields instead of halting).
    pub fn user_ready(&self) -> bool {
        self.tasks.iter().skip(1).any(|t| t.state == State::Ready)
    }

    /// Saves `frame` as the current task's and returns the frame to resume:
    /// the next ready task in round-robin order, or `to_kernel` forces task 0.
    pub fn switch(&mut self, frame: *mut Frame, to_kernel: bool) -> *mut Frame {
        let cur = &mut self.tasks[self.current];
        cur.frame = frame;
        if cur.kstack.as_ref().is_some_and(|k| k.0[..8] != STACK_CANARY) {
            panic!("kernel stack overflow in pid {} ({})", cur.pid, cur.name);
        }
        let n = self.tasks.len();
        let next = if to_kernel {
            0
        } else {
            (1..=n).map(|i| (self.current + i) % n).find(|&i| self.tasks[i].state == State::Ready).unwrap_or(0)
        };
        self.current = next;
        let t = &self.tasks[next];
        if next != 0 {
            arch::set_kernel_stack(t.kstack_top());
        }
        let cr3 = t.space.as_ref().map_or_else(crate::mem::kernel_pml4, |s| s.pml4);
        if arch::read_cr3() != cr3 {
            // SAFETY: every address space maps the kernel identically (shared PML4[0]).
            unsafe { arch::write_cr3(cr3) };
        }
        t.frame
    }

    /// Timer tick bookkeeping: CPU accounting and waking sleepers.
    pub fn tick(&mut self) {
        self.ticks += 1;
        let now = self.ticks;
        if self.current == 0 && IDLE.load(Ordering::Relaxed) {
            self.idle_ticks += 1;
        } else {
            self.cur().cpu_ticks += 1;
        }
        for t in &mut self.tasks {
            if let State::Sleeping { until } = t.state
                && until <= now
            {
                t.state = State::Ready;
            }
        }
    }

    /// Ends the current user task (fault or exit). The caller then switches away.
    pub fn exit_current(&mut self, code: i64, message: &str) {
        let t = self.cur();
        t.notice.push_str(message);
        t.state = State::Exited(code);
    }

    /// Runs system call `frame.rax` for the current task. Returns true if the
    /// caller must switch tasks (the task yielded, slept or exited).
    pub fn syscall(&mut self, frame: &mut Frame) -> bool {
        let (a, b, c, d) = (frame.rdi, frame.rsi, frame.rdx, frame.r10);
        let ticks = self.ticks;
        let pid = self.cur().pid;
        let t = self.cur();
        let (ret, switch) = match frame.rax {
            0 => {
                t.state = State::Exited(a as i64);
                (0, true)
            }
            1 => {
                if !t.user_range_ok(a, b) {
                    (u64::MAX, false)
                } else if b == 0 {
                    (0, false)
                } else if t.output.len() >= OUT_CAP {
                    // The terminal (or pipe reader) has not caught up.
                    block(t, frame, ticks);
                    return true;
                } else {
                    let n = (b as usize).min(OUT_CAP - t.output.len());
                    // SAFETY: [a, a+n) lies in this task's mapped user memory
                    // (checked above) and its address space is the live CR3.
                    let bytes = unsafe { core::slice::from_raw_parts(a as *const u8, n) };
                    t.output.extend_from_slice(bytes);
                    (n as u64, false)
                }
            }
            3 => (0, true),
            4 => {
                let wait = a.div_ceil(arch::MS_PER_TICK).max(1);
                t.state = State::Sleeping { until: ticks.saturating_add(wait) };
                (0, true)
            }
            5 => (ticks * arch::MS_PER_TICK, false),
            6 => (pid, false),
            7 => match t.copy_out(a, b, t.args.as_bytes()) {
                Some(()) => (t.args.len() as u64, false),
                None => (u64::MAX, false),
            },
            8 => {
                // read_file(name, name_len, buf, buf_len) -> file size
                let file = t.user_bytes(a, b).and_then(|n| core::str::from_utf8(n).ok()).and_then(crate::fs::read);
                match file {
                    Some(data) if t.copy_out(c, d, &data).is_some() => (data.len() as u64, false),
                    _ => (u64::MAX, false),
                }
            }
            9 => {
                // write_file(name, name_len, data, data_len)
                let name = t.user_bytes(a, b).and_then(|n| core::str::from_utf8(n).ok());
                match (name, t.user_bytes(c, d)) {
                    (Some(name), Some(data)) if crate::fs::write(name, data, false).is_ok() => (0, false),
                    _ => (u64::MAX, false),
                }
            }
            10 => {
                // read(buf, len) -> bytes read; 0 = end of input. Blocks while empty.
                if !t.user_range_ok(a, b) {
                    (u64::MAX, false)
                } else if t.input.is_empty() && !t.eof && b > 0 {
                    block(t, frame, ticks);
                    return true;
                } else {
                    let n = (b as usize).min(t.input.len());
                    let bytes: Vec<u8> = t.input.drain(..n).collect();
                    t.copy_out(a, b, &bytes);
                    (n as u64, false)
                }
            }
            11 => {
                // window(w, h, title, title_len): ask for a window of w x h pixels.
                // At most 48 bytes of title, cut at a character boundary.
                let title = t.user_bytes(c, d.min(48)).map(|b| match core::str::from_utf8(b) {
                    Ok(s) => String::from(s),
                    Err(e) => String::from(core::str::from_utf8(&b[..e.valid_up_to()]).unwrap_or("")),
                });
                let (w, h) = (a as usize, b as usize);
                let windows = self.tasks.iter().filter(|t| t.gfx.is_some()).count();
                let t = self.cur();
                let mut pixels = Vec::new();
                match title {
                    Some(title)
                        if t.gfx.is_none()
                            && windows < GFX_MAX_WINDOWS
                            && (16..=GFX_MAX.0).contains(&w)
                            && (16..=GFX_MAX.1).contains(&h)
                            && pixels.try_reserve_exact(w * h).is_ok() =>
                    {
                        pixels.extend(core::iter::repeat_n(0, w * h)); // fits: reserved above
                        t.gfx = Some(Gfx { w, h, title, pixels, events: VecDeque::new(), opened: false, fresh: true });
                        (0, false)
                    }
                    _ => (u64::MAX, false),
                }
            }
            12 => {
                // present(pixels, count): show a new frame (count must be w * h).
                match t.gfx.as_ref().map(|g| g.w * g.h) {
                    Some(n) if b as usize == n && t.user_range_ok(a, b * 4) => {
                        // SAFETY: [a, a + 4n) is this task's mapped user memory (checked
                        // above) and its address space is the live CR3; u32 reads of
                        // unaligned user pointers go through read_unaligned.
                        let src = a as *const u32;
                        let g = t.gfx.as_mut().expect("checked");
                        for (i, p) in g.pixels.iter_mut().enumerate() {
                            *p = unsafe { src.add(i).read_unaligned() } & 0xff_ffff;
                        }
                        g.fresh = true;
                        (0, false)
                    }
                    _ => (u64::MAX, false),
                }
            }
            13 => {
                // poll(buf, len): the window's events; returns 0 at once when none are queued.
                if !t.user_range_ok(a, b) {
                    (u64::MAX, false)
                } else {
                    let queue = t.gfx.as_mut().map(|g| &mut g.events);
                    let bytes: Vec<u8> = queue.map_or_else(Vec::new, |q| {
                        let n = (b as usize).min(q.len());
                        q.drain(..n).collect()
                    });
                    t.copy_out(a, b, &bytes);
                    (bytes.len() as u64, false)
                }
            }
            _ => (u64::MAX, false),
        };
        frame.rax = ret;
        switch
    }
}

/// Retries the current system call later: rewinds to the 2-byte `int 0x80`
/// and sleeps one tick, so a blocked task doesn't spin the CPU.
fn block(t: &mut Task, frame: &mut Frame, ticks: u64) {
    frame.rip -= 2;
    t.state = State::Sleeping { until: ticks + 1 };
}

// ---------------------------------------------------------------- spawning

/// Loads `elf` as a new ring-3 process owned by terminal window `owner`.
pub fn spawn(name: &'static str, elf: &[u8], owner: usize, args: &str) -> Result<u64, &'static str> {
    let mut space = AddressSpace::new().ok_or("out of memory")?;
    let mut extents = Vec::new();
    let entry = load_elf(elf, &mut space, &mut extents)?;
    let stack_bottom = USER_STACK_TOP - USER_STACK;
    for page in (stack_bottom..USER_STACK_TOP).step_by(PAGE as usize) {
        space.map(page).ok_or("out of memory")?;
    }
    extents.push((stack_bottom, USER_STACK_TOP));

    let mut kstack = Box::new(KernelStack([0; KSTACK]));
    kstack.0[..8].copy_from_slice(&STACK_CANARY);
    let top = kstack.0.as_mut_ptr() as u64 + KSTACK as u64;
    let frame = (top - size_of::<Frame>() as u64) as *mut Frame;
    // SAFETY: the frame lies inside the new kernel stack, suitably aligned.
    unsafe {
        frame.write(Frame {
            rip: entry,
            cs: USER_CODE as u64,
            rflags: 0x202, // IF set
            // Like just after a `call`: rsp % 16 == 8 at the entry function.
            rsp: USER_STACK_TOP - 8,
            ss: USER_DATA as u64,
            ..Frame::default()
        })
    };
    Ok(SCHED.with(|s| {
        let pid = s.next_pid;
        s.next_pid += 1;
        s.tasks.push(Task {
            pid,
            name,
            state: State::Ready,
            frame,
            kstack: Some(kstack),
            space: Some(space),
            extents,
            output: Vec::new(),
            notice: String::new(),
            input: VecDeque::new(),
            cpu_ticks: 0,
            owner,
            args: String::from(args),
            pipe_to: None,
            eof: false,
            gfx: None,
        });
        pid
    }))
}

/// Sends `writer`'s output to `reader`'s input (`writer | reader`).
pub fn pipe(writer: u64, reader: u64) {
    SCHED.with(|s| {
        if let Some(t) = s.tasks.iter_mut().find(|t| t.pid == writer) {
            t.pipe_to = Some(reader);
        }
    });
}

/// Ctrl+D: `pid` gets no more input once its queue is read.
pub fn send_eof(pid: u64) {
    SCHED.with(|s| {
        if let Some(t) = s.tasks.iter_mut().find(|t| t.pid == pid) {
            t.eof = true;
        }
    });
}

/// Moves piped output into readers' input queues (bounded, so a fast
/// writer blocks), signals end of input when a writer is done, and stops
/// writers whose reader is gone (like SIGPIPE: code 141).
fn pump(tasks: &mut [Task]) {
    for i in 1..tasks.len() {
        let Some(reader) = tasks[i].pipe_to else { continue };
        let exited = matches!(tasks[i].state, State::Exited(_));
        let Some(j) = tasks.iter().position(|t| t.pid == reader && !matches!(t.state, State::Exited(_))) else {
            tasks[i].output.clear();
            tasks[i].pipe_to = None;
            if !exited {
                tasks[i].state = State::Exited(128 + 13);
            }
            continue;
        };
        let take = OUT_CAP.saturating_sub(tasks[j].input.len()).min(tasks[i].output.len());
        let chunk: Vec<u8> = tasks[i].output.drain(..take).collect();
        tasks[j].input.extend(chunk);
        if exited && tasks[i].output.is_empty() {
            tasks[j].eof = true;
            tasks[i].pipe_to = None;
        }
    }
}

/// Lets task 0 open windows and copy frames: calls `f` for every live task
/// that has asked for a window. Runs with interrupts off: keep `f` short.
pub fn gfx_poll(mut f: impl FnMut(u64, usize, &mut Gfx)) {
    SCHED.with(|s| {
        for t in s.tasks.iter_mut().skip(1) {
            if !matches!(t.state, State::Exited(_))
                && let Some(g) = t.gfx.as_mut()
            {
                f(t.pid, t.owner, g);
            }
        }
    });
}

/// Marks `pid` exited (from task 0: the task is not running right now).
pub fn kill(pid: u64, message: &str) -> bool {
    SCHED.with(|s| match s.tasks.iter_mut().skip(1).find(|t| t.pid == pid) {
        Some(t) if !matches!(t.state, State::Exited(_)) => {
            t.notice.push_str(message);
            t.state = State::Exited(128 + 9);
            true
        }
        _ => false,
    })
}

/// What task 0 collects each loop: output per task, and the tasks that ended.
pub struct Reaped {
    pub pid: u64,
    pub owner: usize,
    pub code: i64,
}

/// Moves queued output into `sink(owner, pid, bytes)` and frees exited tasks.
pub fn collect(mut sink: impl FnMut(usize, u64, &[u8], bool), reaped: &mut Vec<Reaped>) {
    // Pull data out under the lock, then call `sink` (which may allocate and draw) outside it.
    let mut out: Vec<(usize, u64, Vec<u8>, bool)> = Vec::new();
    let mut dead: Vec<Task> = Vec::new();
    SCHED.with(|s| {
        pump(&mut s.tasks);
        for t in s.tasks.iter_mut().skip(1) {
            if !t.output.is_empty() && t.pipe_to.is_none() {
                out.push((t.owner, t.pid, core::mem::take(&mut t.output), false));
            }
            if !t.notice.is_empty() {
                out.push((t.owner, t.pid, core::mem::take(&mut t.notice).into_bytes(), true));
            }
        }
        // Task 0 is current while it runs this, so removing others is safe.
        let mut i = 1;
        while i < s.tasks.len() {
            // An exited writer stays until its pipe has drained.
            if matches!(s.tasks[i].state, State::Exited(_)) && s.tasks[i].pipe_to.is_none() {
                dead.push(s.tasks.remove(i));
            } else {
                i += 1;
            }
        }
    });
    for (owner, pid, bytes, notice) in &out {
        sink(*owner, *pid, bytes, *notice);
    }
    for t in dead {
        let State::Exited(code) = t.state else { continue };
        reaped.push(Reaped { pid: t.pid, owner: t.owner, code });
        crate::kprintln!("pid {} ({}) exited with {}", t.pid, t.name, code);
        drop(t); // frees its address space and kernel stack
    }
}

/// Queues typed input (a finished line) for `pid`'s `read`. Bounded: a
/// program that never reads must not hoard typed lines.
pub fn send_input(pid: u64, bytes: &[u8]) {
    feed(pid, bytes, OUT_CAP);
}

/// Queues input from `pid`'s own window (bounded like typed input).
pub fn send_event(pid: u64, bytes: &[u8]) {
    SCHED.with(|s| {
        if let Some(g) = s.tasks.iter_mut().find(|t| t.pid == pid).and_then(|t| t.gfx.as_mut())
            && g.events.len() + bytes.len() <= OUT_CAP
        {
            g.events.extend(bytes);
        }
    });
}

/// Queues a shell command's whole output (at most a RAM-disk file) as `pid`'s input.
pub fn send_text(pid: u64, bytes: &[u8]) {
    feed(pid, bytes, usize::MAX);
}

fn feed(pid: u64, bytes: &[u8], cap: usize) {
    SCHED.with(|s| {
        if let Some(t) = s.tasks.iter_mut().find(|t| t.pid == pid) {
            let room = cap.saturating_sub(t.input.len());
            t.input.extend(&bytes[..bytes.len().min(room)]);
        }
    });
}

/// One row of `ps` / the system monitor.
pub struct Info {
    pub pid: u64,
    pub name: &'static str,
    pub state: State,
    pub cpu_ticks: u64,
    pub memory: u64,
}

pub fn list() -> Vec<Info> {
    SCHED.with(|s| {
        s.tasks
            .iter()
            .map(|t| Info { pid: t.pid, name: t.name, state: t.state, cpu_ticks: t.cpu_ticks, memory: t.memory() })
            .collect()
    })
}

pub fn pids_owned_by(owner: usize) -> Vec<u64> {
    SCHED.with(|s| s.tasks.iter().skip(1).filter(|t| t.owner == owner).map(|t| t.pid).collect())
}

/// Debug name for an exception vector.
pub fn exception_name(vector: u64) -> &'static str {
    match vector {
        0 => "Divide error",
        3 => "Breakpoint",
        6 => "Invalid instruction",
        13 => "General protection fault",
        14 => "Segmentation fault",
        _ => "CPU exception",
    }
}

// ---------------------------------------------------------------- ELF loader

fn rd<const N: usize>(b: &[u8], at: u64) -> Result<[u8; N], &'static str> {
    let at = usize::try_from(at).map_err(|_| "bad ELF offset")?;
    b.get(at..at.checked_add(N).ok_or("bad ELF offset")?)
        .and_then(|s| s.try_into().ok())
        .ok_or("truncated ELF")
}

fn u16_at(b: &[u8], at: u64) -> Result<u64, &'static str> {
    Ok(u16::from_le_bytes(rd(b, at)?) as u64)
}

fn u32_at(b: &[u8], at: u64) -> Result<u64, &'static str> {
    Ok(u32::from_le_bytes(rd(b, at)?) as u64)
}

fn u64_at(b: &[u8], at: u64) -> Result<u64, &'static str> {
    Ok(u64::from_le_bytes(rd(b, at)?))
}

/// Maps a static-PIE ELF (ET_DYN, x86_64) at `USER_BASE`, applies its
/// R_X86_64_RELATIVE relocations and returns the entry address.
/// The file is untrusted input: every offset and size is checked.
fn load_elf(elf: &[u8], space: &mut AddressSpace, extents: &mut Vec<(u64, u64)>) -> Result<u64, &'static str> {
    if rd::<4>(elf, 0)? != *b"\x7fELF" || rd::<2>(elf, 4)? != [2, 1] {
        return Err("not a 64-bit little-endian ELF");
    }
    if u16_at(elf, 16)? != 3 || u16_at(elf, 18)? != 0x3e {
        return Err("not an x86_64 position-independent executable");
    }
    let entry = u64_at(elf, 24)?;
    let (phoff, phentsize, phnum) = (u64_at(elf, 32)?, u16_at(elf, 54)?, u16_at(elf, 56)?);
    if phentsize < 56 {
        return Err("bad program header size");
    }
    let mut dynamic = None;
    let mut image_end = 0;
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        let (kind, offset, vaddr) = (u32_at(elf, ph)?, u64_at(elf, ph + 8)?, u64_at(elf, ph + 16)?);
        let (filesz, memsz) = (u64_at(elf, ph + 32)?, u64_at(elf, ph + 40)?);
        match kind {
            1 => {
                let end = vaddr.checked_add(memsz).filter(|&e| e <= USER_IMAGE_MAX && filesz <= memsz);
                let end = end.ok_or("segment out of range")?;
                let data = usize::try_from(offset)
                    .ok()
                    .zip(usize::try_from(filesz).ok())
                    .and_then(|(o, n)| elf.get(o..o.checked_add(n)?))
                    .ok_or("segment outside the file")?;
                // Map every page (zeroed: covers .bss), then copy the file part.
                let first = vaddr & !(PAGE - 1);
                for page in (first..end).step_by(PAGE as usize) {
                    space.map(USER_BASE + page).ok_or("out of memory")?;
                }
                space.write(USER_BASE + vaddr, data).ok_or("out of memory")?;
                extents.push((USER_BASE + first, USER_BASE + end.next_multiple_of(PAGE)));
                image_end = image_end.max(end);
            }
            2 => dynamic = Some((offset, filesz)),
            _ => {}
        }
    }
    if entry >= image_end {
        return Err("entry point outside the program");
    }
    let Some((dyn_off, dyn_size)) = dynamic else { return Ok(USER_BASE + entry) };
    let (mut rela, mut relasz, mut relaent) = (0, 0, 24);
    for i in 0..dyn_size / 16 {
        let (tag, val) = (u64_at(elf, dyn_off + i * 16)?, u64_at(elf, dyn_off + i * 16 + 8)?);
        match tag {
            0 => break,
            7 => rela = val,
            8 => relasz = val,
            9 => relaent = val,
            0x24 => return Err("RELR relocations are not supported"),
            _ => {}
        }
    }
    if relaent < 24 {
        return Err("bad relocation entry size");
    }
    // DT_RELA is a virtual address; in these files it equals the file offset
    // (first segment maps offset 0 at vaddr 0). Checked: it must be inside the file.
    for i in 0..relasz / relaent {
        let r = rela + i * relaent;
        let (offset, info, addend) = (u64_at(elf, r)?, u64_at(elf, r + 8)?, u64_at(elf, r + 16)?);
        if info & 0xffff_ffff != 8 {
            return Err("unsupported relocation type");
        }
        if offset.checked_add(8).is_none_or(|e| e > image_end) {
            return Err("relocation outside the program");
        }
        space.write(USER_BASE + offset, &(USER_BASE.wrapping_add(addend)).to_le_bytes()).ok_or("out of memory")?;
    }
    Ok(USER_BASE + entry)
}
