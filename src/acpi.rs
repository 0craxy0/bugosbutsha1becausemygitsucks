//! Just enough ACPI to power off: RSDP -> XSDT/RSDT -> FADT -> DSDT's \_S5
//! package. Firmware tables are untrusted: every pointer is checked against
//! the identity map and every table's length and checksum are verified.
//! No AML interpreter: \_S5 is found by its byte pattern, which covers the
//! way firmware (and QEMU/VirtualBox) normally encode it.

use crate::arch::{self, outb, outw, Global};
use crate::mem;

struct PowerOff {
    pm1a: u16,
    pm1b: u16,
    slp_a: u16,
    slp_b: u16,
    smi_cmd: u16,
    acpi_enable: u8,
}

static POWER: Global<Option<PowerOff>> = Global::new(None);

/// `len` bytes of physical memory at `addr`, if the kernel maps all of them.
fn phys(addr: u64, len: usize) -> Option<&'static [u8]> {
    let end = addr.checked_add(len as u64)?;
    if addr == 0 || end > mem::mapped_top() {
        return None;
    }
    // SAFETY: identity mapped (checked above); firmware tables are never freed.
    Some(unsafe { core::slice::from_raw_parts(addr as *const u8, len) })
}

fn sum_ok(b: &[u8]) -> bool {
    b.iter().fold(0u8, |a, &x| a.wrapping_add(x)) == 0
}

fn u32_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as u64)
}

fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

/// A whole system description table (header + body), checksum verified.
fn table(addr: u64) -> Option<&'static [u8]> {
    let header = phys(addr, 36)?;
    let len = u32_at(header, 4)? as usize;
    if !(36..=16 << 20).contains(&len) {
        return None;
    }
    let t = phys(addr, len)?;
    sum_ok(t).then_some(t)
}

fn find_table(rsdp: u64, signature: &[u8; 4]) -> Result<&'static [u8], &'static str> {
    let r = phys(rsdp, 20).ok_or("RSDP outside memory")?;
    if &r[..8] != b"RSD PTR " || !sum_ok(r) {
        return Err("bad RSDP");
    }
    // ACPI 2.0+: prefer the XSDT (64-bit entries).
    let (root, entry) = match phys(rsdp, 36) {
        Some(r2) if r2[15] >= 2 && u64_at(r2, 24).is_some_and(|x| x != 0) => (u64_at(r2, 24).unwrap_or(0), 8),
        _ => (u32_at(r, 16).unwrap_or(0), 4),
    };
    let root = table(root).ok_or("bad RSDT/XSDT")?;
    for i in (36..root.len()).step_by(entry) {
        let addr = if entry == 8 { u64_at(root, i) } else { u32_at(root, i) };
        if let Some(t) = addr.and_then(table)
            && &t[..4] == signature
        {
            return Ok(t);
        }
    }
    Err("table not found")
}

/// SLP_TYPa/b from the DSDT's `Name(_S5, Package(){a, b, ...})`.
fn s5(dsdt: &[u8]) -> Option<(u16, u16)> {
    let body = dsdt.get(36..)?;
    let at = (1..body.len().saturating_sub(5)).find(|&i| {
        &body[i..i + 4] == b"_S5_"
            && body[i + 4] == 0x12 // PackageOp
            && (body[i - 1] == 0x08 || (i >= 2 && body[i - 2] == 0x08 && body[i - 1] == b'\\'))
    })?;
    let mut p = at + 5;
    p += ((*body.get(p)? >> 6) & 3) as usize + 1; // PkgLength
    p += 1; // NumElements
    let mut element = || -> Option<u16> {
        if *body.get(p)? == 0x0a {
            p += 1; // BytePrefix
        }
        let v = *body.get(p)?;
        p += 1;
        Some(v as u16 & 7)
    };
    let a = element()?;
    Some((a, element().unwrap_or(0)))
}

pub fn init(rsdp: u64) -> Result<(), &'static str> {
    let fadt = find_table(rsdp, b"FACP")?;
    let dsdt_addr = match u64_at(fadt, 140) {
        Some(x) if x != 0 && fadt.len() >= 148 => x,
        _ => u32_at(fadt, 40).ok_or("short FADT")?,
    };
    let dsdt = table(dsdt_addr).ok_or("bad DSDT")?;
    let (slp_a, slp_b) = s5(dsdt).ok_or("no \\_S5 in DSDT")?;
    let port = |v: Option<u64>| v.filter(|&p| p > 0 && p <= 0xffff).map_or(0, |p| p as u16);
    let pm1a = port(u32_at(fadt, 64));
    if pm1a == 0 {
        return Err("no PM1a control port");
    }
    let power = PowerOff {
        pm1a,
        pm1b: port(u32_at(fadt, 68)),
        slp_a,
        slp_b,
        smi_cmd: port(u32_at(fadt, 48)),
        acpi_enable: fadt.get(52).copied().unwrap_or(0),
    };
    POWER.with(|p| *p = Some(power));
    Ok(())
}

/// Masks every input of every IOAPIC listed in the MADT. BarOS takes its
/// interrupts from the 8259 through the local APIC (virtual wire), so a
/// redirection entry the firmware left enabled could only deliver stray
/// vectors. Returns how many IOAPICs were masked.
pub fn mask_ioapics(rsdp: u64) -> usize {
    let Ok(madt) = find_table(rsdp, b"APIC") else { return 0 };
    let mut count = 0;
    let mut i = 44; // header (36) + local APIC address + flags
    while let (Some(&kind), Some(&len)) = (madt.get(i), madt.get(i + 1)) {
        if len < 2 || i + len as usize > madt.len() {
            break;
        }
        // IOAPIC entry: 12 bytes; its registers sit in the chipset's MMIO
        // window below 4 GiB (never in RAM), 1 KiB aligned.
        if kind == 1
            && len >= 12
            && let Some(addr) = u32_at(madt, i + 4)
            && (0xfe00_0000..0xff00_0000).contains(&addr)
            && addr.is_multiple_of(0x400)
            && phys(addr, 0x20).is_some()
        {
            // SAFETY: IOAPIC registers per the MADT, identity mapped (checked);
            // IOREGSEL at +0, IOWIN at +0x10. Setting bit 16 only masks an input.
            unsafe {
                let sel = addr as *mut u32;
                let win = (addr + 0x10) as *mut u32;
                sel.write_volatile(1);
                let max = (win.read_volatile() >> 16) & 0xff;
                for n in 0..=max.min(239) {
                    sel.write_volatile(0x10 + 2 * n);
                    let low = win.read_volatile();
                    win.write_volatile(low | 1 << 16);
                }
            }
            count += 1;
        }
        i += len as usize;
    }
    count
}

/// Enters ACPI S5 (soft off). Falls back to the emulator ports if ACPI
/// was not found or the machine is still running afterwards.
pub fn power_off() -> ! {
    arch::disable_interrupts();
    if let Some(p) = POWER.with(|p| p.take()) {
        crate::kprintln!("acpi: entering S5 (PM1a {:#x}, SLP_TYP {})", p.pm1a, p.slp_a);
        // SAFETY: ports come from the validated FADT; this is the ACPI S5 sequence.
        unsafe {
            if inw(p.pm1a) & 1 == 0 && p.smi_cmd != 0 && p.acpi_enable != 0 {
                outb(p.smi_cmd, p.acpi_enable); // hand control from SMM to the OS
                for _ in 0..1_000_000 {
                    if inw(p.pm1a) & 1 != 0 {
                        break;
                    }
                }
            }
            // Read-modify-write: keep SCI_EN and the other control bits.
            let set = |port: u16, typ: u16| outw(port, inw(port) & !(7 << 10) | typ << 10 | 1 << 13);
            set(p.pm1a, p.slp_a);
            if p.pm1b != 0 {
                set(p.pm1b, p.slp_b);
            }
        }
        for _ in 0..10_000_000 {
            core::hint::spin_loop();
        }
    }
    arch::power_off()
}

/// # Safety
/// See `arch::inb`.
unsafe fn inw(port: u16) -> u16 {
    let v: u16;
    unsafe { core::arch::asm!("in ax, dx", out("ax") v, in("dx") port, options(nomem, nostack, preserves_flags)) };
    v
}
