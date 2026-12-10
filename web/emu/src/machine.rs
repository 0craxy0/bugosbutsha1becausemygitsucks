//! The PC around the CPU: RAM, a linear framebuffer, the devices BarOS
//! touches (8259 PICs, PIT, i8042 keyboard/mouse controller, CMOS clock,
//! COM1, power/reset ports) and a small UEFI firmware stand-in that loads
//! the real `baros.efi` and answers the boot services it calls.

use std::collections::VecDeque;

/// Fault raised while executing: (vector, error code).
#[derive(Clone, Copy, Debug)]
pub struct Ex(pub u8, pub Option<u32>);
pub type R<T> = Result<T, Ex>;

pub const GP: Ex = Ex(13, Some(0));
pub const UD: Ex = Ex(6, None);

pub const PAGE: u64 = 4096;
const TLB_SIZE: usize = 2048;

/// Where firmware services live: calling an address on this page runs the
/// service in Rust (`uefi_call`) instead of guest code.
pub const TRAP_BASE: u64 = 0xfff0_0000;
const TRAP_RETURN: u64 = TRAP_BASE + 0xff0;

const FW_TABLES: u64 = 0x10_0000;
const FW_PAGE_TABLES: u64 = 0x20_0000;
const FW_POOL: u64 = 0x30_0000;
const FW_POOL_END: u64 = 0xe0_0000;
const FW_STACK_TOP: u64 = 0xff_0000;
const IMAGE_BASE: u64 = 0x100_0000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Power {
    On,
    Off,
    Reset,
    /// Triple fault, or efi_main returned: the reason is in the serial log.
    Crashed,
}

#[derive(Default)]
pub struct Pic {
    pub irr: u8,
    pub isr: u8,
    pub imr: u8,
    pub base: u8,
    init_step: u8,
    icw4: bool,
    read_isr: bool,
}

impl Pic {
    fn write_cmd(&mut self, v: u8) {
        if v & 0x10 != 0 {
            // ICW1
            self.init_step = 1;
            self.icw4 = v & 1 != 0;
            self.imr = 0;
            self.isr = 0;
            self.irr = 0;
        } else if v & 0x18 == 0 {
            // OCW2
            if v & 0x20 != 0 {
                if v & 0x40 != 0 {
                    self.isr &= !(1 << (v & 7));
                } else if self.isr != 0 {
                    self.isr &= self.isr - 1; // lowest set bit = highest priority
                }
            }
        } else if v & 0x18 == 0x08 {
            // OCW3
            if v & 2 != 0 {
                self.read_isr = v & 1 != 0;
            }
        }
    }

    fn write_data(&mut self, v: u8) {
        match self.init_step {
            1 => {
                self.base = v & 0xf8;
                self.init_step = 2;
            }
            2 => self.init_step = if self.icw4 { 3 } else { 0 },
            3 => self.init_step = 0,
            _ => self.imr = v,
        }
    }

    /// Highest-priority requested, unmasked IRQ not blocked by one in service.
    fn pending(&self) -> Option<u8> {
        let req = self.irr & !self.imr;
        if req == 0 {
            return None;
        }
        let irq = req.trailing_zeros() as u8;
        let blocker = if self.isr == 0 { 8 } else { self.isr.trailing_zeros() as u8 };
        (irq < blocker).then_some(irq)
    }
}

pub struct Ps2 {
    out: VecDeque<(u8, bool)>,
    /// Byte in the output register (and whether it came from the mouse).
    current: Option<(u8, bool)>,
    config: u8,
    expect: u8,
    mouse_expect_arg: bool,
    mouse_rates: [u8; 3],
    pub mouse_id: u8,
    pub mouse_on: bool,
    buttons: u8,
}

impl Ps2 {
    fn new() -> Self {
        Self {
            out: VecDeque::new(),
            current: None,
            config: 0x41,
            expect: 0,
            mouse_expect_arg: false,
            mouse_rates: [0; 3],
            mouse_id: 0,
            mouse_on: false,
            buttons: 0,
        }
    }

    fn reply(&mut self, b: u8, mouse: bool) {
        self.out.push_back((b, mouse));
    }

    fn mouse_byte(&mut self, b: u8) {
        if self.mouse_expect_arg {
            self.mouse_expect_arg = false;
            self.mouse_rates = [self.mouse_rates[1], self.mouse_rates[2], b];
            self.reply(0xfa, true);
            return;
        }
        self.reply(0xfa, true);
        match b {
            0xf3 => self.mouse_expect_arg = true,
            0xf2 => {
                if self.mouse_rates == [200, 100, 80] {
                    self.mouse_id = 3;
                }
                let id = self.mouse_id;
                self.reply(id, true);
            }
            0xf4 => self.mouse_on = true,
            0xf5 => self.mouse_on = false,
            0xf6 => self.mouse_on = false,
            0xff => {
                self.mouse_on = false;
                self.mouse_id = 0;
                self.reply(0xaa, true);
                self.reply(0x00, true);
            }
            _ => {}
        }
    }
}

pub struct M {
    // ------------------------------------------------ CPU state
    pub r: [u64; 16],
    pub rip: u64,
    /// RFLAGS bits that are stored directly (IF, DF, TF, IOPL, ...), plus the
    /// arithmetic flags whenever `lop == LOP_NONE`.
    pub fl: u64,
    pub lop: u8,
    pub lsz: u8,
    pub lres: u64,
    pub ldst: u64,
    pub lsrc: u64,
    pub lcf: bool,
    pub cr0: u64,
    pub cr2: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub efer: u64,
    pub gdt: (u64, u16),
    pub idt: (u64, u16),
    pub tr_base: u64,
    pub cs: u16,
    pub ss: u16,
    pub sregs: [u16; 6],
    ib: [u8; 16],
    ib_len: u8,
    ib_pos: u8,
    pub unknown_op: bool,
    pub fs_base: u64,
    pub gs_base: u64,
    pub kernel_gs_base: u64,
    pub halted: bool,
    pub shadow: bool,
    pub cpl: u8,
    pub insns: u64,

    // ------------------------------------------------ memory
    pub ram: Vec<u8>,
    pub ram_size: u64,
    pub fb_base: u64,
    pub fb_dirty: bool,
    pub(crate) icache: Vec<crate::cpu::fast::Inst>,
    pub(crate) code_page: Vec<u8>,
    tlb_tag: Vec<u64>,
    tlb_pa: Vec<u64>,
    /// Fetch cache: virtual page of RIP and its physical page (+1, 0 = empty).
    pub(crate) fetch_vpage: u64,
    pub(crate) fetch_ppage: u64,

    // ------------------------------------------------ devices
    pub pic: [Pic; 2],
    pub ps2: Ps2,
    pub pit_hz: f64,
    pit_lo: u8,
    pit_hi_next: bool,
    next_tick: f64,
    cmos_index: u8,
    pub clock: [u8; 6], // year (2 digits), month, day, hour, minute, second
    pub serial: Vec<u8>,
    pub power: Power,

    // ------------------------------------------------ display + firmware
    pub width: u32,
    pub height: u32,
    pub screen: Vec<u8>,
    pool_next: u64,
    alloc_top: u64,
    loader_regions: Vec<(u64, u64)>,
    image_pages: u64,
    map_key: u64,
    pub booted_kernel: bool,
}

impl M {
    pub fn new(ram_mib: u32, width: u32, height: u32) -> Box<M> {
        let ram_size = (ram_mib as u64).max(64) << 20;
        let fb_bytes = (width as u64 * height as u64 * 4).next_multiple_of(PAGE);
        Box::new(M {
            r: [0; 16],
            rip: 0,
            fl: 2,
            lop: 0,
            lsz: 0,
            lres: 0,
            ldst: 0,
            lsrc: 0,
            lcf: false,
            cr0: 0x8001_0033,
            cr2: 0,
            cr3: FW_PAGE_TABLES,
            cr4: 0x20,
            efer: 0x500,
            gdt: (0, 0),
            idt: (0, 0),
            tr_base: 0,
            cs: 0x38,
            ss: 0x30,
            sregs: [0x30; 6],
            ib: [0; 16],
            ib_len: 0,
            ib_pos: 0,
            unknown_op: false,
            fs_base: 0,
            gs_base: 0,
            kernel_gs_base: 0,
            halted: false,
            shadow: false,
            cpl: 0,
            insns: 0,
            ram: vec![0; (ram_size + fb_bytes) as usize],
            ram_size,
            fb_base: ram_size,
            fb_dirty: true,
            icache: vec![crate::cpu::fast::Inst::EMPTY; crate::cpu::fast::CACHE_SIZE],
            code_page: vec![0; ((ram_size + fb_bytes) / PAGE) as usize],
            tlb_tag: vec![u64::MAX; TLB_SIZE],
            tlb_pa: vec![0; TLB_SIZE],
            fetch_vpage: u64::MAX,
            fetch_ppage: 0,
            pic: [Pic::default(), Pic::default()],
            ps2: Ps2::new(),
            pit_hz: 0.0,
            pit_lo: 0,
            pit_hi_next: false,
            next_tick: 0.0,
            cmos_index: 0,
            clock: [26, 1, 1, 12, 0, 0],
            serial: Vec::new(),
            power: Power::On,
            width,
            height,
            screen: vec![0; (width * height * 4) as usize],
            pool_next: FW_POOL,
            alloc_top: ram_size,
            loader_regions: Vec::new(),
            image_pages: 0,
            map_key: 1,
            booted_kernel: false,
        })
    }

    pub fn log(&mut self, s: &str) {
        self.serial.extend_from_slice(s.as_bytes());
    }

    // ================================================================ physical memory

    #[inline(always)]
    pub fn pread<const N: usize>(&self, pa: u64) -> u64 {
        let pa = pa as usize;
        if pa + N <= self.ram.len() {
            // SAFETY: bounds checked just above.
            unsafe {
                let p = self.ram.as_ptr().add(pa);
                match N {
                    1 => *p as u64,
                    2 => (p as *const u16).read_unaligned() as u64,
                    4 => (p as *const u32).read_unaligned() as u64,
                    _ => (p as *const u64).read_unaligned(),
                }
            }
        } else {
            u64::MAX >> (64 - 8 * N)
        }
    }

    #[inline(always)]
    pub fn pwrite<const N: usize>(&mut self, pa: u64, v: u64) {
        if pa >= self.fb_base {
            self.fb_dirty = true;
        }
        let pa = pa as usize;
        if pa + N <= self.ram.len() {
            let page = pa >> 12;
            // SAFETY: code_page covers every page of `ram`.
            if unsafe { *self.code_page.get_unchecked(page) } != 0 {
                self.drop_code_page(page);
            }
            // SAFETY: bounds checked just above.
            unsafe {
                let p = self.ram.as_mut_ptr().add(pa);
                match N {
                    1 => *p = v as u8,
                    2 => (p as *mut u16).write_unaligned(v as u16),
                    4 => (p as *mut u32).write_unaligned(v as u32),
                    _ => (p as *mut u64).write_unaligned(v),
                }
            }
        }
    }

    // ================================================================ paging

    /// Drops cached instructions decoded from `[pa, pa + len)`.
    pub fn invalidate_code(&mut self, pa: u64, len: u64) {
        if len == 0 {
            return;
        }
        let first = (pa >> 12) as usize;
        let last = (((pa + len - 1) >> 12) as usize).min(self.code_page.len() - 1);
        for page in first..=last {
            if self.code_page[page] != 0 {
                self.drop_code_page(page);
            }
        }
    }

    /// A page that held decoded instructions was written: forget them.
    #[cold]
    fn drop_code_page(&mut self, page: usize) {
        self.code_page[page] = 0;
        let base = (page as u64) << 12;
        let size = crate::cpu::fast::CACHE_SIZE;
        let first = base as usize & (size - 1);
        for slot in first..first + 4096 {
            if self.icache[slot].tag >> 12 == page as u64 {
                self.icache[slot].tag = u64::MAX;
            }
        }
    }

    pub fn flush_tlb(&mut self) {
        self.tlb_tag.fill(u64::MAX);
        self.fetch_vpage = u64::MAX;
    }

    pub fn flush_page(&mut self, va: u64) {
        let vpn = va >> 12;
        let i = vpn as usize & (TLB_SIZE - 1);
        self.tlb_tag[i] = u64::MAX;
        self.fetch_vpage = u64::MAX;
    }

    /// Page walk. `acc`: bit 0 write, bit 1 user, bit 2 fetch.
    fn walk(&mut self, va: u64, acc: u8) -> R<u64> {
        let top = (va as i64) >> 47;
        if top != 0 && top != -1 {
            return Err(GP);
        }
        let write = acc & 1 != 0;
        let user = acc & 2 != 0;
        let fault = |present: bool| {
            let code = present as u32 | (write as u32) << 1 | (user as u32) << 2 | ((acc & 4 != 0) as u32) << 4;
            Ex(14, Some(code))
        };
        let mut table = self.cr3 & 0x000f_ffff_ffff_f000;
        let mut allow_w = true;
        let mut allow_u = true;
        let mut level = 4;
        loop {
            let shift = 12 + 9 * (level - 1);
            let idx = (va >> shift) & 511;
            let e = self.pread::<8>(table + idx * 8);
            if e & 1 == 0 {
                self.cr2 = va;
                return Err(fault(false));
            }
            allow_w &= e & 2 != 0;
            allow_u &= e & 4 != 0;
            let addr = e & 0x000f_ffff_ffff_f000;
            if level == 1 || (e & 0x80 != 0 && level <= 3) {
                let size_mask = (1u64 << shift) - 1;
                let pa = (addr & !size_mask) | (va & size_mask);
                let wp = self.cr0 & 0x1_0000 != 0;
                if (user && !allow_u) || (write && !allow_w && (user || wp)) {
                    self.cr2 = va;
                    return Err(fault(true));
                }
                // Cache: tag holds vpn with permission bits folded in.
                let vpn = va >> 12;
                let i = vpn as usize & (TLB_SIZE - 1);
                self.tlb_tag[i] = vpn << 2 | (allow_w as u64) << 1 | allow_u as u64;
                self.tlb_pa[i] = pa & !0xfff;
                return Ok(pa);
            }
            table = addr;
            level -= 1;
        }
    }

    /// Linear -> physical for an access by the current privilege level.
    #[inline(always)]
    pub fn translate(&mut self, va: u64, write: bool) -> R<u64> {
        let user = self.cpl == 3;
        let vpn = va >> 12;
        let i = vpn as usize & (TLB_SIZE - 1);
        let tag = self.tlb_tag[i];
        if tag >> 2 == vpn && tag != u64::MAX {
            let ok_w = !write || tag & 2 != 0 || (!user && self.cr0 & 0x1_0000 == 0);
            let ok_u = !user || tag & 1 != 0;
            if ok_w && ok_u {
                return Ok(self.tlb_pa[i] | (va & 0xfff));
            }
        }
        self.walk(va, write as u8 | (user as u8) << 1)
    }

    /// Supervisor access regardless of CPL (descriptor tables, TSS, interrupt stack).
    pub fn translate_sys(&mut self, va: u64, write: bool) -> R<u64> {
        let cpl = self.cpl;
        self.cpl = 0;
        let r = self.translate(va, write);
        self.cpl = cpl;
        r
    }

    // ================================================================ virtual memory

    #[inline(always)]
    pub fn read<const N: usize>(&mut self, va: u64) -> R<u64> {
        if N > 1 && (va & 0xfff) as usize + N > 4096 {
            let mut v = 0u64;
            for k in 0..N {
                let pa = self.translate(va.wrapping_add(k as u64), false)?;
                v |= self.pread::<1>(pa) << (8 * k);
            }
            return Ok(v);
        }
        let pa = self.translate(va, false)?;
        Ok(self.pread::<N>(pa))
    }

    #[inline(always)]
    pub fn write<const N: usize>(&mut self, va: u64, v: u64) -> R<()> {
        if N > 1 && (va & 0xfff) as usize + N > 4096 {
            // Check both pages before writing any byte.
            let first = self.translate(va, true)?;
            self.translate(va.wrapping_add(N as u64 - 1), true)?;
            let _ = first;
            for k in 0..N {
                let pa = self.translate(va.wrapping_add(k as u64), true)?;
                self.pwrite::<1>(pa, v >> (8 * k));
            }
            return Ok(());
        }
        let pa = self.translate(va, true)?;
        self.pwrite::<N>(pa, v);
        Ok(())
    }

    #[inline(always)]
    pub fn read_sz(&mut self, va: u64, sz: u8) -> R<u64> {
        match sz {
            1 => self.read::<1>(va),
            2 => self.read::<2>(va),
            4 => self.read::<4>(va),
            _ => self.read::<8>(va),
        }
    }

    #[inline(always)]
    pub fn write_sz(&mut self, va: u64, sz: u8, v: u64) -> R<()> {
        match sz {
            1 => self.write::<1>(va, v),
            2 => self.write::<2>(va, v),
            4 => self.write::<4>(va, v),
            _ => self.write::<8>(va, v),
        }
    }

    pub fn read_sys(&mut self, va: u64) -> R<u64> {
        let cpl = self.cpl;
        self.cpl = 0;
        let r = self.read::<8>(va);
        self.cpl = cpl;
        r
    }

    pub fn write_sys(&mut self, va: u64, v: u64) -> R<()> {
        let cpl = self.cpl;
        self.cpl = 0;
        let r = self.write::<8>(va, v);
        self.cpl = cpl;
        r
    }

    /// Loads up to 16 instruction bytes at RIP (not past the page end) so
    /// decoding reads from a small buffer. Faults only if RIP itself is unmapped.
    #[inline(always)]
    pub fn prefetch(&mut self) -> R<()> {
        let va = self.rip;
        let vpage = va >> 12;
        if vpage != self.fetch_vpage {
            let pa = self.translate(va, false)?;
            self.fetch_vpage = vpage;
            self.fetch_ppage = pa & !0xfff;
        }
        let off = (va & 0xfff) as usize;
        let pa = (self.fetch_ppage as usize) | off;
        if off <= 4096 - 16 && pa + 16 <= self.ram.len() {
            self.ib.copy_from_slice(&self.ram[pa..pa + 16]);
            self.ib_len = 16;
        } else {
            self.ib_len = 0;
        }
        self.ib_pos = 0;
        Ok(())
    }

    #[inline(always)]
    pub fn fetch8(&mut self) -> R<u8> {
        let p = self.ib_pos as usize;
        if p < self.ib_len as usize {
            self.ib_pos += 1;
            self.rip = self.rip.wrapping_add(1);
            return Ok(self.ib[p]);
        }
        self.fetch8_slow()
    }

    #[cfg(feature = "stats")]
    pub fn peek_ib(&self) -> u8 {
        if (self.ib_pos as usize) < self.ib_len as usize { self.ib[self.ib_pos as usize] } else { 0 }
    }

    /// Steps back over the last fetched byte (to re-decode it).
    pub fn unfetch1(&mut self) {
        self.rip = self.rip.wrapping_sub(1);
        if self.ib_len != 0 {
            self.ib_pos -= 1;
        }
    }

    #[cold]
    fn fetch8_slow(&mut self) -> R<u8> {
        let va = self.rip;
        let vpage = va >> 12;
        if vpage != self.fetch_vpage {
            let pa = self.translate(va, false)?;
            self.fetch_vpage = vpage;
            self.fetch_ppage = pa & !0xfff;
        }
        self.rip = va.wrapping_add(1);
        Ok(self.pread::<1>(self.fetch_ppage | (va & 0xfff)) as u8)
    }

    #[inline(always)]
    pub fn fetch<const N: usize>(&mut self) -> R<u64> {
        let p = self.ib_pos as usize;
        if p + N <= self.ib_len as usize {
            self.ib_pos += N as u8;
            self.rip = self.rip.wrapping_add(N as u64);
            let mut b = [0u8; 8];
            b[..N].copy_from_slice(&self.ib[p..p + N]);
            return Ok(u64::from_le_bytes(b));
        }
        self.ib_len = 0;
        let mut v = 0;
        for k in 0..N {
            v |= (self.fetch8_slow()? as u64) << (8 * k);
        }
        Ok(v)
    }

    pub fn set_cpl(&mut self, cpl: u8) {
        if cpl != self.cpl {
            self.cpl = cpl;
            self.fetch_vpage = u64::MAX;
        }
    }

    // ================================================================ ports

    pub fn port_in(&mut self, port: u16, sz: u8) -> u64 {
        let v: u64 = match port {
            0x20 => {
                if self.pic[0].read_isr {
                    self.pic[0].isr as u64
                } else {
                    self.pic[0].irr as u64
                }
            }
            0x21 => self.pic[0].imr as u64,
            0xa0 => {
                if self.pic[1].read_isr {
                    self.pic[1].isr as u64
                } else {
                    self.pic[1].irr as u64
                }
            }
            0xa1 => self.pic[1].imr as u64,
            0x60 => {
                let b = self.ps2.current.take().map_or(0, |(b, _)| b);
                self.ps2_refill();
                b as u64
            }
            0x64 => {
                self.ps2_refill();
                match self.ps2.current {
                    Some((_, mouse)) => 0x1c | 1 | if mouse { 0x20 } else { 0 },
                    None => 0x1c,
                }
            }
            0x71 => self.cmos_read() as u64,
            0x3f8 => 0,
            0x3fd => 0x60,
            0x3f9..=0x3ff => 0,
            0x61 => 0x20,
            _ => u64::MAX,
        };
        v & (u64::MAX >> (64 - 8 * sz as u32))
    }

    pub fn port_out(&mut self, port: u16, v: u64) {
        let b = v as u8;
        match port {
            0x20 => self.pic[0].write_cmd(b),
            0x21 => self.pic[0].write_data(b),
            0xa0 => self.pic[1].write_cmd(b),
            0xa1 => self.pic[1].write_data(b),
            0x40 => {
                // lobyte then hibyte of the divisor
                if !self.pit_hi_next {
                    self.pit_lo = b;
                    self.pit_hi_next = true;
                } else {
                    self.pit_hi_next = false;
                    let div = self.pit_lo as u32 | (b as u32) << 8;
                    let div = if div == 0 { 65536 } else { div };
                    self.pit_hz = 1_193_182.0 / div as f64;
                    self.next_tick = 0.0;
                }
            }
            0x43 => self.pit_hi_next = false,
            0x60 => self.ps2_data(b),
            0x64 => self.ps2_command(b),
            0x70 => self.cmos_index = b & 0x7f,
            0x3f8 => {
                if self.serial.len() < (4 << 20) {
                    self.serial.push(b);
                }
            }
            0xcf9 => {
                if b & 4 != 0 {
                    self.power = Power::Reset;
                }
            }
            0x604 if v as u16 & 0x2000 != 0 => self.power = Power::Off,
            0x4004 if v as u16 & 0x2000 != 0 => self.power = Power::Off,
            _ => {}
        }
    }

    fn cmos_read(&self) -> u8 {
        let [y, mo, d, h, mi, s] = self.clock;
        match self.cmos_index {
            0x00 => s,
            0x02 => mi,
            0x04 => h,
            0x07 => d,
            0x08 => mo,
            0x09 => y,
            0x0a => 0x26,
            0x0b => 0x06, // binary, 24 hour
            0x0d => 0x80,
            0x32 => 20,
            _ => 0,
        }
    }

    fn ps2_command(&mut self, c: u8) {
        match c {
            0x20 => {
                let cfg = self.ps2.config;
                self.ps2.reply(cfg, false);
            }
            0x60 => self.ps2.expect = 0x60,
            0xd4 => self.ps2.expect = 0xd4,
            0xaa => self.ps2.reply(0x55, false),
            0xa9 | 0xab => self.ps2.reply(0x00, false),
            0xad => self.ps2.config |= 0x10,
            0xae => self.ps2.config &= !0x10,
            0xa7 => self.ps2.config |= 0x20,
            0xa8 => self.ps2.config &= !0x20,
            0xfe => self.power = Power::Reset,
            _ => {}
        }
        self.ps2_refill();
    }

    fn ps2_data(&mut self, b: u8) {
        match self.ps2.expect {
            0x60 => self.ps2.config = b,
            0xd4 => self.ps2.mouse_byte(b),
            _ => {
                // to the keyboard: ACK everything; reset answers self-test OK
                self.ps2.reply(0xfa, false);
                if b == 0xff {
                    self.ps2.reply(0xaa, false);
                }
            }
        }
        self.ps2.expect = 0;
        self.ps2_refill();
    }

    /// Moves the next queued byte into the output register and raises its IRQ.
    fn ps2_refill(&mut self) {
        if self.ps2.current.is_some() {
            return;
        }
        if let Some((b, mouse)) = self.ps2.out.pop_front() {
            self.ps2.current = Some((b, mouse));
            if mouse && self.ps2.config & 2 != 0 {
                self.raise_irq(12);
            } else if !mouse && self.ps2.config & 1 != 0 {
                self.raise_irq(1);
            }
        }
    }

    pub fn key(&mut self, byte: u8) {
        if self.ps2.out.len() < 4096 {
            self.ps2.out.push_back((byte, false));
        }
        self.ps2_refill();
    }

    /// Relative motion (screen direction: +dy is down) and buttons (bit 0 left, 1 right, 2 middle).
    pub fn mouse(&mut self, mut dx: i32, mut dy: i32, mut wheel: i32, buttons: u8) {
        if !self.ps2.mouse_on || self.ps2.out.len() > 8192 {
            return;
        }
        if self.ps2.mouse_id != 3 {
            wheel = 0;
        }
        let changed = buttons != self.ps2.buttons;
        self.ps2.buttons = buttons;
        if !changed && dx == 0 && dy == 0 && wheel == 0 {
            return;
        }
        let mut first = true;
        while first || dx != 0 || dy != 0 || wheel != 0 {
            first = false;
            let cx = dx.clamp(-255, 255);
            let cy = dy.clamp(-255, 255);
            let cw = wheel.clamp(-8, 7);
            dx -= cx;
            dy -= cy;
            wheel -= cw;
            let ps_dy = -cy;
            let b0 = 0x08 | (buttons & 7) | ((cx < 0) as u8) << 4 | ((ps_dy < 0) as u8) << 5;
            let mut packet = vec![b0, cx as u8, ps_dy as u8];
            if self.ps2.mouse_id == 3 {
                packet.push((cw as u8) & 0x0f);
            }
            for b in packet {
                self.ps2.out.push_back((b, true));
            }
        }
        self.ps2_refill();
    }

    // ================================================================ interrupts

    pub fn raise_irq(&mut self, irq: u8) {
        if irq < 8 {
            self.pic[0].irr |= 1 << irq;
        } else {
            self.pic[1].irr |= 1 << (irq - 8);
            self.pic[0].irr |= 1 << 2;
        }
    }

    /// Vector of the interrupt the PICs would deliver now, if any.
    pub fn irq_ready(&self) -> bool {
        self.pic[0].pending().is_some()
    }

    /// INTA cycle: moves the request into service and returns its vector.
    pub fn irq_ack(&mut self) -> Option<u8> {
        let irq = self.pic[0].pending()?;
        self.pic[0].irr &= !(1 << irq);
        self.pic[0].isr |= 1 << irq;
        if irq == 2 {
            match self.pic[1].pending() {
                Some(s) => {
                    self.pic[1].irr &= !(1 << s);
                    self.pic[1].isr |= 1 << s;
                    // the slave still has requests: keep the cascade line up
                    if self.pic[1].irr & !self.pic[1].imr != 0 {
                        self.pic[0].irr |= 1 << 2;
                    }
                    Some(self.pic[1].base + s)
                }
                None => Some(self.pic[1].base + 7), // spurious
            }
        } else {
            Some(self.pic[0].base + irq)
        }
    }

    /// Raises timer IRQs for real time `now_ms`.
    pub fn timer(&mut self, now_ms: f64) {
        if self.pit_hz <= 0.0 {
            return;
        }
        let period = 1000.0 / self.pit_hz;
        if self.next_tick == 0.0 || now_ms - self.next_tick > 250.0 {
            self.next_tick = now_ms; // start, or resync after a long stall
        }
        if now_ms >= self.next_tick {
            self.raise_irq(0);
            self.next_tick += period;
        }
    }

    /// Milliseconds until the next timer interrupt is due (for idle sleeping).
    pub fn ms_to_tick(&self, now_ms: f64) -> f64 {
        if self.pit_hz <= 0.0 { 10.0 } else { (self.next_tick - now_ms).max(0.0) }
    }

    // ================================================================ screen

    /// Copies the framebuffer to `screen` as opaque RGBA. Returns whether it changed.
    pub fn update_screen(&mut self) -> bool {
        if !self.fb_dirty {
            return false;
        }
        self.fb_dirty = false;
        let n = (self.width * self.height) as usize;
        let fb = &self.ram[self.fb_base as usize..self.fb_base as usize + n * 4];
        for (dst, src) in self.screen.as_chunks_mut::<4>().0.iter_mut().zip(fb.as_chunks::<4>().0) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
        true
    }

    // ================================================================ firmware

    fn put_bytes(&mut self, pa: u64, bytes: &[u8]) {
        self.ram[pa as usize..pa as usize + bytes.len()].copy_from_slice(bytes);
        self.invalidate_code(pa, bytes.len() as u64);
    }

    fn put64(&mut self, pa: u64, v: u64) {
        self.pwrite::<8>(pa, v);
    }

    fn put32(&mut self, pa: u64, v: u64) {
        self.pwrite::<4>(pa, v);
    }

    fn pool_alloc(&mut self, size: u64) -> Option<u64> {
        let at = self.pool_next.next_multiple_of(16);
        if at + size > FW_POOL_END {
            return None;
        }
        self.pool_next = at + size;
        Some(at)
    }

    /// Loads the PE image, builds firmware tables and identity paging, and
    /// points the CPU at efi_main(image, system_table).
    pub fn boot(&mut self, efi: &[u8]) -> Result<(), String> {
        let rd16 = |o: usize| -> Result<u64, String> {
            efi.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as u64).ok_or("truncated image".into())
        };
        let rd32 = |o: usize| -> Result<u64, String> {
            efi.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as u64).ok_or("truncated image".into())
        };
        if efi.get(0..2) != Some(b"MZ") {
            return Err("not a PE image (no MZ header)".into());
        }
        let pe = rd32(0x3c)? as usize;
        if efi.get(pe..pe + 4) != Some(b"PE\0\0") {
            return Err("not a PE image (no PE signature)".into());
        }
        let coff = pe + 4;
        if rd16(coff)? != 0x8664 {
            return Err("not an x86-64 image".into());
        }
        let sections = rd16(coff + 2)? as usize;
        let opt = coff + 20;
        let opt_size = rd16(coff + 16)? as usize;
        if rd16(opt)? != 0x20b {
            return Err("not a PE32+ image".into());
        }
        let entry = rd32(opt + 16)?;
        let pref_base = efi.get(opt + 24..opt + 32).map(|b| u64::from_le_bytes(b.try_into().unwrap())).ok_or("truncated")?;
        let image_size = rd32(opt + 56)?;
        let headers = rd32(opt + 60)? as usize;
        let ndirs = rd32(opt + 108)?;
        let (reloc_rva, reloc_size) = if ndirs > 5 { (rd32(opt + 112 + 40)?, rd32(opt + 112 + 44)?) } else { (0, 0) };
        let base = IMAGE_BASE;
        if base + image_size + (64 << 20) > self.ram_size {
            return Err("not enough emulated RAM for the image".into());
        }
        self.put_bytes(base, &efi[..headers.min(efi.len())]);
        for s in 0..sections {
            let h = opt + opt_size + s * 40;
            let vsize = rd32(h + 8)?;
            let va = rd32(h + 12)?;
            let raw = rd32(h + 16)? as usize;
            let ptr = rd32(h + 20)? as usize;
            let n = raw.min(vsize.max(raw as u64) as usize);
            let src = efi.get(ptr..ptr + n).ok_or("section past end of file")?;
            if va + vsize.max(n as u64) > image_size {
                return Err("section outside the image".into());
            }
            self.put_bytes(base + va, src);
        }
        let delta = base.wrapping_sub(pref_base);
        if delta != 0 && reloc_size > 0 {
            let mut at = reloc_rva;
            while at + 8 <= reloc_rva + reloc_size {
                let page = self.pread::<4>(base + at);
                let block = self.pread::<4>(base + at + 4);
                if block < 8 {
                    break;
                }
                for k in 0..(block - 8) / 2 {
                    let e = self.pread::<2>(base + at + 8 + k * 2);
                    match e >> 12 {
                        0 => {}
                        10 => {
                            let p = base + page + (e & 0xfff);
                            let v = self.pread::<8>(p).wrapping_add(delta);
                            self.pwrite::<8>(p, v);
                        }
                        t => return Err(format!("unsupported relocation type {t}")),
                    }
                }
                at += block;
            }
        }
        self.image_pages = image_size.div_ceil(PAGE);

        // Identity paging for 0..4 GiB with 2 MiB pages.
        let pml4 = FW_PAGE_TABLES;
        let pdpt = pml4 + PAGE;
        self.put64(pml4, pdpt | 3);
        for g in 0..4u64 {
            let pd = pdpt + PAGE * (1 + g);
            self.put64(pdpt + g * 8, pd | 3);
            for i in 0..512u64 {
                self.put64(pd + i * 8, (g << 30 | i << 21) | 0x83);
            }
        }

        // Firmware tables. Every service pointer is a trap address.
        let st = FW_TABLES;
        let bs = st + 0x200;
        let conout = st + 0x600;
        let gop = st + 0x700;
        let gmode = st + 0x780;
        let ginfo = st + 0x800;
        let vendor = st + 0x900;
        self.put64(st, 0x5453_5953_2049_4249);
        self.put32(st + 8, 0x0002_0046);
        self.put32(st + 12, 120);
        self.put64(st + 24, vendor);
        self.put64(st + 64, conout);
        self.put64(st + 80, conout);
        self.put64(st + 56, conout);
        self.put64(st + 72, conout);
        self.put64(st + 96, bs);
        self.put64(st + 104, 0);
        self.put64(st + 112, 0);
        for (i, c) in "BarOS web emulator".encode_utf16().enumerate() {
            self.pwrite::<2>(vendor + i as u64 * 2, c as u64);
        }
        self.put64(bs, 0x5652_4553_544f_4f42);
        self.put32(bs + 12, 24 + 44 * 8);
        for i in 0..44u64 {
            self.put64(bs + 24 + i * 8, TRAP_BASE + i * 16);
        }
        self.put64(conout, TRAP_BASE + 0x400);
        self.put64(conout + 8, TRAP_BASE + 0x410);
        self.put64(gop, TRAP_BASE + 0x500);
        self.put64(gop + 8, TRAP_BASE + 0x510);
        self.put64(gop + 16, 0);
        self.put64(gop + 24, gmode);
        self.put32(gmode, 1);
        self.put32(gmode + 4, 0);
        self.put64(gmode + 8, ginfo);
        self.put64(gmode + 16, 36);
        self.put64(gmode + 24, self.fb_base);
        self.put64(gmode + 32, self.width as u64 * self.height as u64 * 4);
        self.write_mode_info(ginfo);

        // CPU: long mode, ring 0, interrupts off, efi_main(image, st).
        let image_handle = st + 0xa00;
        self.r = [0; 16];
        self.r[1] = image_handle; // rcx
        self.r[2] = st; // rdx
        let sp = FW_STACK_TOP - 0x40;
        self.pwrite::<8>(sp - 8, TRAP_RETURN);
        self.r[4] = sp - 8;
        self.rip = base + entry;
        self.fl = 2;
        self.lop = 0;
        self.flush_tlb();
        self.log(&format!(
            "[emu] loaded baros.efi: {} KiB at {:#x}, entry {:#x}; {} MiB RAM, {}x{} display\r\n",
            efi.len() / 1024,
            base,
            base + entry,
            self.ram_size >> 20,
            self.width,
            self.height
        ));
        Ok(())
    }

    fn write_mode_info(&mut self, at: u64) {
        self.put32(at, 0);
        self.put32(at + 4, self.width as u64);
        self.put32(at + 8, self.height as u64);
        // PixelBlueGreenRedReserved8BitPerColor, like most real firmware: the
        // kernel's own pixel layout, so it can copy frames without swapping.
        self.put32(at + 12, 1);
        for k in 0..4 {
            self.put32(at + 16 + k * 4, 0);
        }
        self.put32(at + 32, self.width as u64);
    }

    /// UEFI memory map: (type, start, pages).
    fn memory_map(&self) -> Vec<(u32, u64, u64)> {
        let mut m = vec![
            (4u32, 0u64, FW_TABLES / PAGE),                                // boot services data (low memory)
            (4, FW_TABLES, (IMAGE_BASE - FW_TABLES) / PAGE),               // firmware tables, stack, pool
            (1, IMAGE_BASE, self.image_pages),                             // loader code: the image
        ];
        let free_start = IMAGE_BASE + self.image_pages * PAGE;
        if self.alloc_top > free_start {
            m.push((7, free_start, (self.alloc_top - free_start) / PAGE));
        }
        let mut regions = self.loader_regions.clone();
        regions.sort();
        for (start, pages) in regions {
            m.push((2, start, pages));
        }
        m
    }

    /// Runs the firmware service whose trap address RIP points at.
    pub fn uefi_call(&mut self) {
        const SUCCESS: u64 = 0;
        const ERR: u64 = 1 << 63;
        const INVALID: u64 = ERR | 2;
        const UNSUPPORTED: u64 = ERR | 3;
        const TOO_SMALL: u64 = ERR | 5;
        const OUT_OF_RESOURCES: u64 = ERR | 9;
        const NOT_FOUND: u64 = ERR | 14;
        let off = self.rip - TRAP_BASE;
        let (a1, a2, a3, a4) = (self.r[1], self.r[2], self.r[8], self.r[9]);
        let a5 = self.pread::<8>(self.r[4] + 0x28);
        let status = match off {
            0xff0 => {
                self.log(&format!("[emu] efi_main returned status {:#x}\r\n", self.r[0]));
                self.power = Power::Crashed;
                return;
            }
            0x20 => {
                // AllocatePages(type, memory_type, pages, *address)
                let pages = a3;
                let free_start = IMAGE_BASE + self.image_pages * PAGE;
                if a1 != 0 || pages == 0 || self.alloc_top < free_start + pages * PAGE {
                    OUT_OF_RESOURCES
                } else {
                    self.alloc_top -= pages * PAGE;
                    self.loader_regions.push((self.alloc_top, pages));
                    self.map_key += 1;
                    let at = self.alloc_top;
                    self.ram[at as usize..(at + pages * PAGE) as usize].fill(0);
                    self.invalidate_code(at, pages * PAGE);
                    self.put64(a4, at);
                    SUCCESS
                }
            }
            0x40 => {
                // GetMemoryMap(*size, map, *key, *desc_size, *version)
                let map = self.memory_map();
                let desc = 48u64;
                let need = map.len() as u64 * desc;
                let have = self.pread::<8>(a1);
                self.put64(a1, need);
                self.put64(a4, desc);
                self.put32(a5, 1);
                self.put64(a3, self.map_key);
                if have < need || a2 == 0 {
                    TOO_SMALL
                } else {
                    for (i, (kind, start, pages)) in map.into_iter().enumerate() {
                        let d = a2 + i as u64 * desc;
                        self.ram[d as usize..(d + desc) as usize].fill(0);
                        self.put32(d, kind as u64);
                        self.put64(d + 8, start);
                        self.put64(d + 16, start);
                        self.put64(d + 24, pages);
                        self.put64(d + 32, 0xf);
                    }
                    SUCCESS
                }
            }
            0x50 => match self.pool_alloc(a2) {
                // AllocatePool(type, size, *buffer)
                Some(p) => {
                    self.put64(a3, p);
                    SUCCESS
                }
                None => OUT_OF_RESOURCES,
            },
            0x60 => SUCCESS, // FreePool
            0x1a0 => {
                // ExitBootServices(image, key)
                if a2 == self.map_key {
                    self.booted_kernel = true;
                    self.log("[emu] ExitBootServices: the kernel owns the machine now\r\n");
                    SUCCESS
                } else {
                    INVALID
                }
            }
            0x1d0 => SUCCESS, // SetWatchdogTimer
            0x250 => {
                // LocateProtocol(guid, registration, *interface)
                let gop_guid = [0xde, 0xa9, 0x42, 0x90, 0xdc, 0x23, 0x38, 0x4a, 0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a];
                let g: Vec<u8> = (0..16).map(|k| self.pread::<1>(a1 + k) as u8).collect();
                if g == gop_guid {
                    self.put64(a3, FW_TABLES + 0x700);
                    SUCCESS
                } else {
                    NOT_FOUND
                }
            }
            0x400 => SUCCESS, // ConOut.Reset
            0x410 => {
                // ConOut.OutputString(this, string)
                let mut s = String::new();
                let mut p = a2;
                while let c @ 1.. = self.pread::<2>(p) {
                    s.push(char::from_u32(c as u32).unwrap_or('?'));
                    p += 2;
                    if s.len() > 4096 {
                        break;
                    }
                }
                self.log(&format!("[uefi console] {s}"));
                SUCCESS
            }
            0x500 => {
                // GOP.QueryMode(this, mode, *size, *info)
                if a2 != 0 {
                    INVALID
                } else if let Some(p) = self.pool_alloc(36) {
                    self.write_mode_info(p);
                    self.put64(a3, 36);
                    self.put64(a4, p);
                    SUCCESS
                } else {
                    OUT_OF_RESOURCES
                }
            }
            0x510 => {
                if a2 == 0 { SUCCESS } else { UNSUPPORTED } // GOP.SetMode
            }
            _ => {
                self.log(&format!("[emu] unsupported firmware service at offset {off:#x}\r\n"));
                UNSUPPORTED
            }
        };
        self.r[0] = status;
        // return to the caller
        let sp = self.r[4];
        self.rip = self.pread::<8>(sp);
        self.r[4] = sp + 8;
    }
}

