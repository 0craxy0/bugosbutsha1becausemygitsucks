//! x86_64 CPU plumbing: port I/O, interrupt control, GDT/TSS, IDT, the
//! 8259 PIC and the PIT timer. Everything here assumes one CPU.
//!
//! Concurrency model (single CPU, no locks): kernel state shared with
//! interrupt handlers lives in `Global<T>`, whose `with` runs with interrupts
//! disabled. Handlers themselves run with interrupts disabled (every IDT
//! entry is an interrupt gate), so they never race with each other or with
//! a `with` section. Never nest `with` on the same `Global`.

use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;

// ---------------------------------------------------------------- port I/O

/// # Safety
/// Writing an I/O port can reprogram hardware; callers own that port's protocol.
pub unsafe fn outb(port: u16, value: u8) {
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags)) };
}

/// # Safety
/// Reading some ports has side effects (e.g. pops a controller FIFO).
pub unsafe fn inb(port: u16) -> u8 {
    let value;
    unsafe { asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack, preserves_flags)) };
    value
}

/// # Safety
/// See `outb`.
pub unsafe fn outw(port: u16, value: u16) {
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags)) };
}

// ---------------------------------------------------------------- interrupts

fn flags() -> u64 {
    let f: u64;
    // SAFETY: reads RFLAGS only.
    unsafe { asm!("pushfq", "pop {}", out(reg) f, options(nomem, preserves_flags)) };
    f
}

pub fn interrupts_enabled() -> bool {
    flags() & (1 << 9) != 0
}

pub fn disable_interrupts() {
    // SAFETY: only masks maskable interrupts.
    unsafe { asm!("cli", options(nomem, nostack)) };
}

pub fn enable_interrupts() {
    // SAFETY: the IDT is loaded before the first call (see kernel::start).
    unsafe { asm!("sti", options(nomem, nostack)) };
}

/// Enables interrupts and halts in one step: `sti` takes effect after the
/// next instruction, so no interrupt can slip in between and be missed.
pub fn enable_and_halt() {
    // SAFETY: as `enable_interrupts`.
    unsafe { asm!("sti", "hlt", options(nomem, nostack)) };
}

pub fn halt() {
    // SAFETY: waits for the next interrupt.
    unsafe { asm!("hlt", options(nomem, nostack, preserves_flags)) };
}

/// Runs `f` with interrupts disabled, restoring the previous state after.
pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    let was_enabled = interrupts_enabled();
    disable_interrupts();
    let r = f();
    if was_enabled {
        enable_interrupts();
    }
    r
}

/// Kernel state shared with interrupt handlers. See the module comment.
pub struct Global<T>(UnsafeCell<T>);

// SAFETY: access only happens inside `with`, which excludes interrupt
// handlers (the only other execution context on this single CPU).
unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    pub const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    /// Exclusive access with interrupts disabled. Must not be nested on the same cell.
    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        // SAFETY: interrupts are off, so no handler can alias this borrow,
        // and callers never nest `with` on one cell.
        without_interrupts(|| f(unsafe { &mut *self.0.get() }))
    }
}

pub fn read_cr2() -> u64 {
    let v;
    // SAFETY: reads the page-fault address register.
    unsafe { asm!("mov {}, cr2", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

pub fn read_cr3() -> u64 {
    let v;
    // SAFETY: reads the page-table root.
    unsafe { asm!("mov {}, cr3", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

/// # Safety
/// `pml4` must be a valid top-level page table that maps the running kernel.
pub unsafe fn write_cr3(pml4: u64) {
    unsafe { asm!("mov cr3, {}", in(reg) pml4, options(nostack, preserves_flags)) };
}

/// Clears CR4.SMAP so the kernel can read user buffers during system calls
/// (BarOS validates those pointers itself). A no-op if firmware left it off.
pub fn disable_smap() {
    // SAFETY: only clears the SMAP bit; every other CR4 bit is preserved.
    unsafe {
        let mut cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        if cr4 & 1 << 21 != 0 {
            cr4 &= !(1 << 21);
            asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
        }
    }
}

// ---------------------------------------------------------------- GDT + TSS

pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
const TSS_SELECTOR: u16 = 0x28;

#[repr(C, packed)]
struct Tss {
    reserved0: u32,
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

static TSS: Global<Tss> = Global::new(Tss {
    reserved0: 0,
    rsp: [0; 3],
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    // Past the TSS limit: no I/O permission bitmap, so ring 3 gets no ports.
    iomap_base: size_of::<Tss>() as u16,
});

/// null, kernel code/data, user data/code (DPL 3), TSS (two slots).
static GDT: Global<[u64; 7]> = Global::new([
    0,
    0x00af_9a00_0000_ffff, // kernel code: present, DPL0, executable, long mode
    0x00cf_9200_0000_ffff, // kernel data: present, DPL0, writable
    0x00cf_f200_0000_ffff, // user data:   present, DPL3, writable
    0x00af_fa00_0000_ffff, // user code:   present, DPL3, executable, long mode
    0,
    0,
]);

#[repr(C, packed)]
struct DescriptorPointer {
    limit: u16,
    base: u64,
}

/// Stack the CPU switches to when an interrupt arrives from ring 3.
pub fn set_kernel_stack(top: u64) {
    TSS.with(|tss| tss.rsp[0] = top);
}

fn load_gdt() {
    let tss_base = TSS.0.get() as u64;
    let limit = size_of::<Tss>() as u64 - 1;
    GDT.with(|gdt| {
        gdt[5] = (limit & 0xffff)
            | (tss_base & 0xff_ffff) << 16
            | 0x89 << 40 // present, 64-bit available TSS
            | (limit >> 16 & 0xf) << 48
            | (tss_base >> 24 & 0xff) << 56;
        gdt[6] = tss_base >> 32;
        let ptr = DescriptorPointer { limit: (size_of::<[u64; 7]>() - 1) as u16, base: gdt.as_ptr() as u64 };
        // SAFETY: the GDT is static and well-formed; reloading CS via a far
        // return and the data segments keeps the running code valid.
        unsafe {
            asm!(
                "lgdt [{ptr}]",
                "push {code}",
                "lea {tmp}, [rip + 2f]",
                "push {tmp}",
                "retfq",
                "2:",
                "mov ds, {data:x}",
                "mov es, {data:x}",
                "mov ss, {data:x}",
                "mov fs, {data:x}",
                "mov gs, {data:x}",
                "ltr {tss:x}",
                ptr = in(reg) &ptr,
                code = const KERNEL_CODE as u64,
                data = in(reg) KERNEL_DATA as u64,
                tss = in(reg) TSS_SELECTOR as u64,
                tmp = out(reg) _,
            );
        }
    });
}

// ---------------------------------------------------------------- IDT

/// Registers saved by `isr_common`, lowest address first. The CPU pushes
/// the last five fields; the stubs push `error` (or 0) and `vector`.
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Frame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

impl Frame {
    pub fn is_user(&self) -> bool {
        self.cs & 3 == 3
    }
}

pub const SYSCALL_VECTOR: usize = 0x80;
pub const IRQ_BASE: u64 = 32;

// Entry stubs for vectors 0-47 and 0x80. Vectors that push an error code
// (8, 10-14, 17, 21, 29, 30) skip the dummy push. `isr_common` saves all
// general registers and calls `interrupt_dispatch`, which returns the frame
// to resume: the same one, or another task's (that is the context switch).
// Stack alignment: the CPU aligns RSP to 16 before pushing its 5 words;
// 2 + 15 more pushes keep RSP 16-byte aligned at the `call`.
global_asm!(
    r#"
    .macro ISR_NOERR n
    isr_\n:
        push 0
        push \n
        jmp isr_common
    .endm
    .macro ISR_ERR n
    isr_\n:
        push \n
        jmp isr_common
    .endm

    .irp n, 0,1,2,3,4,5,6,7,9,15,16,18,19,20,22,23,24,25,26,27,28,31
    ISR_NOERR \n
    .endr
    .irp n, 8,10,11,12,13,14,17,21,29,30
    ISR_ERR \n
    .endr
    .irp n, 32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,128
    ISR_NOERR \n
    .endr

    isr_common:
        push rax
        push rbx
        push rcx
        push rdx
        push rsi
        push rdi
        push rbp
        push r8
        push r9
        push r10
        push r11
        push r12
        push r13
        push r14
        push r15
        mov rdi, rsp
        cld
        call {dispatch}
        mov rsp, rax
    .global isr_resume
    isr_resume:
        pop r15
        pop r14
        pop r13
        pop r12
        pop r11
        pop r10
        pop r9
        pop r8
        pop rbp
        pop rdi
        pop rsi
        pop rdx
        pop rcx
        pop rbx
        pop rax
        add rsp, 16
        iretq

    .data
    .balign 8
    isr_table:
    .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47
    .quad isr_\n
    .endr
    isr_syscall_entry:
    .quad isr_128
    isr_ignore_entry:
    .quad isr_ignore
    .text

    // Vectors nothing should raise (stray LAPIC or spurious interrupts):
    // return at once, without EOI, instead of faulting on a missing entry.
    isr_ignore:
        iretq
    "#,
    dispatch = sym crate::kernel::interrupt_dispatch,
);

unsafe extern "C" {
    static isr_table: [u64; 48];
    static isr_syscall_entry: u64;
    static isr_ignore_entry: u64;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

impl IdtEntry {
    const MISSING: Self =
        Self { offset_low: 0, selector: 0, ist: 0, type_attr: 0, offset_mid: 0, offset_high: 0, reserved: 0 };

    /// Interrupt gate (IF cleared on entry); `dpl` 3 lets ring 3 use `int`.
    fn gate(handler: u64, dpl: u8) -> Self {
        Self {
            offset_low: handler as u16,
            selector: KERNEL_CODE,
            ist: 0,
            type_attr: 0x8e | dpl << 5,
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }
}

static IDT: Global<[IdtEntry; 256]> = Global::new([IdtEntry::MISSING; 256]);

fn load_idt() {
    IDT.with(|idt| {
        // SAFETY: the table is defined in the asm above with 48 entries.
        let (table, syscall, ignore) =
            unsafe { (&*core::ptr::addr_of!(isr_table), isr_syscall_entry, isr_ignore_entry) };
        for entry in idt.iter_mut() {
            *entry = IdtEntry::gate(ignore, 0);
        }
        for (entry, &handler) in idt.iter_mut().zip(table.iter()) {
            *entry = IdtEntry::gate(handler, 0);
        }
        idt[SYSCALL_VECTOR] = IdtEntry::gate(syscall, 3);
        let ptr = DescriptorPointer { limit: (size_of::<[IdtEntry; 256]>() - 1) as u16, base: idt.as_ptr() as u64 };
        // SAFETY: the IDT is static and every present entry points at a stub.
        unsafe { asm!("lidt [{}]", in(reg) &ptr, options(nostack, preserves_flags)) };
    });
}

/// Loads BarOS's GDT, TSS and IDT. Call with interrupts disabled.
pub fn init_cpu() {
    load_gdt();
    load_idt();
    disable_syscall_instruction();
}

// ---------------------------------------------------------------- local APIC

fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: reads an architectural MSR that exists on every x86_64 CPU (IA32_APIC_BASE).
    unsafe { asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags)) };
    (hi as u64) << 32 | lo as u64
}

/// # Safety
/// Writing an MSR changes CPU behaviour; callers own the register's meaning.
unsafe fn wrmsr(msr: u32, value: u64) {
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32, options(nostack, preserves_flags))
    };
}

/// Turns off the `syscall` instruction (EFER.SCE): BarOS uses `int 0x80`,
/// and firmware may have left SCE on with its own LSTAR target.
pub fn disable_syscall_instruction() {
    let efer = rdmsr(0xc000_0080);
    if efer & 1 != 0 {
        // SAFETY: clears only SCE; ring 3's `syscall` then raises #UD and kills the task.
        unsafe { wrmsr(0xc000_0080, efer & !1) };
    }
}

/// Puts the local APIC (if firmware enabled it) in "virtual wire" mode, so
/// 8259 interrupts reach the CPU through LINT0, and masks its timer: BarOS
/// uses the PIT, and a firmware-armed LAPIC timer would raise stray vectors.
pub fn init_local_apic() {
    let base = rdmsr(0x1b);
    if base & (1 << 11) == 0 {
        return; // APIC disabled: the 8259 is wired to the CPU directly
    }
    if base & (1 << 10) != 0 {
        // x2APIC mode: the same registers, as MSRs (the MMIO page is dead).
        // SAFETY: x2APIC MSRs exist when the mode bit is set; same values as below.
        unsafe {
            wrmsr(0x80f, rdmsr(0x80f) | 0x1ff);
            wrmsr(0x832, 1 << 16);
            wrmsr(0x835, 0x700);
            wrmsr(0x836, 0x400);
        }
        return;
    }
    let mmio = base & 0x000f_ffff_ffff_f000;
    // SAFETY: the LAPIC registers are 32-bit MMIO at `mmio` (identity mapped,
    // uncached by the firmware's MTRRs); these writes only change delivery modes.
    unsafe {
        let reg = |offset: u64| (mmio + offset) as *mut u32;
        reg(0xf0).write_volatile(reg(0xf0).read_volatile() | 0x1ff); // enable, spurious vector 0xFF
        reg(0x320).write_volatile(1 << 16); // timer: masked
        reg(0x350).write_volatile(0x700); // LINT0: ExtINT (the 8259)
        reg(0x360).write_volatile(0x400); // LINT1: NMI
    }
}

// ---------------------------------------------------------------- PIC + PIT

const PIC1_CMD: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_CMD: u16 = 0xa0;
const PIC2_DATA: u16 = 0xa1;

pub const IRQ_TIMER: u64 = 0;
pub const IRQ_KEYBOARD: u64 = 1;
pub const IRQ_MOUSE: u64 = 12;

/// Remaps the 8259 PICs to vectors 32-47 and unmasks timer, keyboard,
/// cascade and mouse. Programs the PIT for `TICK_HZ` interrupts per second.
pub fn init_pic_and_timer() {
    // SAFETY: standard 8259 initialization sequence (ICW1-ICW4).
    unsafe {
        outb(PIC1_CMD, 0x11);
        outb(PIC2_CMD, 0x11);
        outb(PIC1_DATA, IRQ_BASE as u8);
        outb(PIC2_DATA, IRQ_BASE as u8 + 8);
        outb(PIC1_DATA, 4); // slave on IRQ2
        outb(PIC2_DATA, 2);
        outb(PIC1_DATA, 1); // 8086 mode
        outb(PIC2_DATA, 1);
        outb(PIC1_DATA, !(1 << IRQ_TIMER | 1 << IRQ_KEYBOARD | 1 << 2) as u8);
        outb(PIC2_DATA, !(1 << (IRQ_MOUSE - 8)) as u8);

        // PIT channel 0, lobyte/hibyte, mode 3 (square wave).
        let divisor = (PIT_HZ / TICK_HZ) as u16;
        outb(0x43, 0x36);
        outb(0x40, divisor as u8);
        outb(0x40, (divisor >> 8) as u8);
    }
}

const PIT_HZ: u64 = 1_193_182;
pub const TICK_HZ: u64 = 100;
pub const MS_PER_TICK: u64 = 1000 / TICK_HZ;

/// Acknowledges an IRQ. IRQs 8-15 need both PICs acknowledged.
pub fn end_of_interrupt(irq: u64) {
    // SAFETY: EOI command to the PIC(s) that delivered `irq`.
    unsafe {
        if irq >= 8 {
            outb(PIC2_CMD, 0x20);
        }
        outb(PIC1_CMD, 0x20);
    }
}

/// Reboots: keyboard-controller reset line, then the PCI reset register
/// (0xCF9), then a deliberate triple fault, whichever works first.
pub fn reboot() -> ! {
    disable_interrupts();
    // SAFETY: each write asks the chipset to reset the machine.
    unsafe {
        outb(0x64, 0xfe);
        for _ in 0..1_000_000 {
            core::hint::spin_loop();
        }
        outb(0xcf9, 0x06);
        for _ in 0..1_000_000 {
            core::hint::spin_loop();
        }
        // An empty IDT turns the next exception into a triple fault (= reset).
        let empty = DescriptorPointer { limit: 0, base: 0 };
        asm!("lidt [{}]", "int3", in(reg) &empty, options(nostack));
    }
    loop {
        halt();
    }
}

/// Powers off. shortcut: uses the fixed ACPI ports VirtualBox (0x4004) and
/// QEMU (0x604) expose instead of parsing ACPI tables; real hardware needs an
/// ACPI table parser to find PM1a_CNT.
pub fn power_off() -> ! {
    disable_interrupts();
    // SAFETY: SLP_TYPa=5 | SLP_EN on the emulators' PM1a control ports.
    unsafe {
        outw(0x4004, 0x3400);
        outw(0x604, 0x2000);
    }
    loop {
        halt();
    }
}
