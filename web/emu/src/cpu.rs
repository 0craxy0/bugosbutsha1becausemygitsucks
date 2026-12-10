//! x86-64 interpreter: 64-bit long mode, rings 0 and 3, paging, the
//! integer instruction set compilers emit (no x87/SSE: BarOS is built
//! soft-float), interrupts and exceptions through the IDT.

use crate::machine::{Ex, GP, M, Power, R, TRAP_BASE, UD};

pub(crate) mod fast;

const LOP_NONE: u8 = 0;
const LOP_ADD: u8 = 1;
const LOP_ADC: u8 = 2;
const LOP_SUB: u8 = 3;
const LOP_SBB: u8 = 4;
const LOP_LOGIC: u8 = 5;
const LOP_INC: u8 = 6;
const LOP_DEC: u8 = 7;
/// Shifts: CF in `lcf`, OF in bit 0 of `lsrc`, AF clear.
const LOP_SHIFT: u8 = 8;

const CF: u64 = 1;
const PF: u64 = 4;
const AF: u64 = 0x10;
const ZF: u64 = 0x40;
const SF: u64 = 0x80;
const TF: u64 = 0x100;
const IF: u64 = 0x200;
const DF: u64 = 0x400;
const OF: u64 = 0x800;
const ARITH: u64 = CF | PF | AF | ZF | SF | OF;

pub(crate) const RSP: usize = 4;

#[inline(always)]
pub(crate) fn mask(sz: u8) -> u64 {
    u64::MAX >> (64 - sz as u32 * 8)
}

#[inline(always)]
pub(crate) fn sbit(sz: u8) -> u64 {
    1u64 << (sz * 8 - 1)
}

#[inline(always)]
pub(crate) fn sext(v: u64, sz: u8) -> i64 {
    let s = 64 - sz as u32 * 8;
    ((v << s) as i64) >> s
}

#[derive(Clone, Copy)]
pub(crate) enum Loc {
    Reg(usize),
    Mem(u64),
}

#[derive(Clone, Copy)]
pub(crate) struct D {
    rex: u8,
    osz: u8,
    rep: u8,
    seg: u64,
    a32: bool,
}

impl M {
    // ================================================================ flags

    #[inline(always)]
    fn set_lazy(&mut self, op: u8, sz: u8, dst: u64, src: u64, res: u64) {
        self.lop = op;
        self.lsz = sz;
        self.ldst = dst;
        self.lsrc = src;
        self.lres = res;
    }

    fn get_cf(&self) -> bool {
        let m = mask(self.lsz);
        match self.lop {
            LOP_NONE => self.fl & CF != 0,
            LOP_ADD => self.lres < self.ldst,
            LOP_ADC => {
                if self.lcf {
                    self.lres <= self.ldst
                } else {
                    self.lres < self.ldst
                }
            }
            LOP_SUB => self.ldst < self.lsrc,
            LOP_SBB => (self.ldst as u128) < self.lsrc as u128 + self.lcf as u128,
            LOP_LOGIC => false,
            _ => {
                let _ = m;
                self.lcf
            }
        }
    }

    fn get_of(&self) -> bool {
        let sb = sbit(self.lsz);
        match self.lop {
            LOP_NONE => self.fl & OF != 0,
            LOP_ADD | LOP_ADC => (self.ldst ^ self.lres) & (self.lsrc ^ self.lres) & sb != 0,
            LOP_SUB | LOP_SBB => (self.ldst ^ self.lsrc) & (self.ldst ^ self.lres) & sb != 0,
            LOP_INC => self.lres == sb,
            LOP_DEC => self.ldst == sb,
            LOP_SHIFT => self.lsrc & 1 != 0,
            _ => false,
        }
    }

    #[inline(always)]
    fn get_zf(&self) -> bool {
        if self.lop == LOP_NONE { self.fl & ZF != 0 } else { self.lres == 0 }
    }

    #[inline(always)]
    fn get_sf(&self) -> bool {
        if self.lop == LOP_NONE { self.fl & SF != 0 } else { self.lres & sbit(self.lsz) != 0 }
    }

    fn get_pf(&self) -> bool {
        if self.lop == LOP_NONE { self.fl & PF != 0 } else { (self.lres as u8).count_ones().is_multiple_of(2) }
    }

    fn get_af(&self) -> bool {
        match self.lop {
            LOP_NONE => self.fl & AF != 0,
            LOP_LOGIC | LOP_SHIFT => false,
            _ => (self.ldst ^ self.lsrc ^ self.lres) & 0x10 != 0,
        }
    }

    fn materialize(&mut self) {
        if self.lop != LOP_NONE {
            let f = (self.get_cf() as u64)
                | (self.get_pf() as u64) << 2
                | (self.get_af() as u64) << 4
                | (self.get_zf() as u64) << 6
                | (self.get_sf() as u64) << 7
                | (self.get_of() as u64) << 11;
            self.fl = (self.fl & !ARITH) | f;
            self.lop = LOP_NONE;
        }
    }

    pub fn rflags(&mut self) -> u64 {
        self.materialize();
        self.fl | 2
    }

    pub fn set_rflags(&mut self, v: u64) {
        self.fl = (v & 0x003f_7fd5) | 2;
        self.lop = LOP_NONE;
    }

    /// Sets every arithmetic flag explicitly (shifts, multiplies, bit scans).
    fn set_flags_szp(&mut self, res: u64, sz: u8, cf: bool, of: bool) {
        let res = res & mask(sz);
        let f = cf as u64
            | ((res as u8).count_ones().is_multiple_of(2) as u64) << 2
            | ((res == 0) as u64) << 6
            | ((res & sbit(sz) != 0) as u64) << 7
            | (of as u64) << 11;
        self.fl = (self.fl & !ARITH) | f;
        self.lop = LOP_NONE;
    }

    fn set_flag(&mut self, flag: u64, on: bool) {
        self.materialize();
        if on {
            self.fl |= flag;
        } else {
            self.fl &= !flag;
        }
    }

    #[inline(always)]
    fn cond(&self, cc: u8) -> bool {
        let r = match self.lop {
            LOP_SUB => {
                let (d, s, sz) = (self.ldst, self.lsrc, self.lsz);
                match cc >> 1 {
                    1 => d < s,
                    2 => d == s,
                    3 => d <= s,
                    6 => sext(d, sz) < sext(s, sz),
                    7 => sext(d, sz) <= sext(s, sz),
                    _ => self.cond_slow(cc >> 1),
                }
            }
            LOP_LOGIC => {
                let res = self.lres;
                let neg = res & sbit(self.lsz) != 0;
                match cc >> 1 {
                    0 | 1 => false,
                    2 | 3 => res == 0,
                    4 | 6 => neg,
                    7 => res == 0 || neg,
                    _ => self.cond_slow(cc >> 1),
                }
            }
            _ => self.cond_slow(cc >> 1),
        };
        r ^ (cc & 1 != 0)
    }

    fn cond_slow(&self, c: u8) -> bool {
        match c {
            0 => self.get_of(),
            1 => self.get_cf(),
            2 => self.get_zf(),
            3 => self.get_cf() || self.get_zf(),
            4 => self.get_sf(),
            5 => self.get_pf(),
            6 => self.get_sf() != self.get_of(),
            _ => self.get_zf() || self.get_sf() != self.get_of(),
        }
    }

    // ================================================================ operands

    #[inline(always)]
    fn getr(&self, reg: usize, sz: u8, rex: u8) -> u64 {
        match sz {
            8 => self.r[reg],
            4 => self.r[reg] as u32 as u64,
            2 => self.r[reg] as u16 as u64,
            _ => {
                if rex != 0 || reg < 4 {
                    self.r[reg] as u8 as u64
                } else {
                    (self.r[reg - 4] >> 8) as u8 as u64
                }
            }
        }
    }

    #[inline(always)]
    fn setr(&mut self, reg: usize, sz: u8, rex: u8, v: u64) {
        match sz {
            8 => self.r[reg] = v,
            4 => self.r[reg] = v as u32 as u64,
            2 => self.r[reg] = (self.r[reg] & !0xffff) | (v & 0xffff),
            _ => {
                if rex != 0 || reg < 4 {
                    self.r[reg] = (self.r[reg] & !0xff) | (v & 0xff);
                } else {
                    self.r[reg - 4] = (self.r[reg - 4] & !0xff00) | (v & 0xff) << 8;
                }
            }
        }
    }

    #[inline(always)]
    fn rd(&mut self, d: &D, loc: Loc, sz: u8) -> R<u64> {
        match loc {
            Loc::Reg(r) => Ok(self.getr(r, sz, d.rex)),
            Loc::Mem(a) => self.read_sz(a, sz),
        }
    }

    #[inline(always)]
    fn wr(&mut self, d: &D, loc: Loc, sz: u8, v: u64) -> R<()> {
        match loc {
            Loc::Reg(r) => {
                self.setr(r, sz, d.rex, v);
                Ok(())
            }
            Loc::Mem(a) => self.write_sz(a, sz, v),
        }
    }

    /// Decodes ModRM (+SIB, displacement). `imm` = immediate bytes that
    /// follow, needed for RIP-relative addresses. Returns (reg field, r/m).
    #[inline(always)]
    fn modrm(&mut self, d: &D, imm: u64) -> R<(usize, Loc)> {
        let m = self.fetch8()?;
        let md = m >> 6;
        let reg = ((m >> 3) & 7) as usize | ((d.rex as usize & 4) << 1);
        let rm = (m & 7) as usize;
        if md == 3 {
            return Ok((reg, Loc::Reg(rm | (d.rex as usize & 1) << 3)));
        }
        let mut addr: u64;
        if rm == 4 {
            let sib = self.fetch8()?;
            let scale = sib >> 6;
            let idx = ((sib >> 3) & 7) as usize | ((d.rex as usize & 2) << 2);
            let base = (sib & 7) as usize | ((d.rex as usize & 1) << 3);
            addr = if base & 7 == 5 && md == 0 { self.fetch::<4>()? as i32 as i64 as u64 } else { self.r[base] };
            if idx != 4 {
                addr = addr.wrapping_add(self.r[idx] << scale);
            }
        } else if rm == 5 && md == 0 {
            let disp = self.fetch::<4>()? as i32 as i64 as u64;
            let a = self.rip.wrapping_add(imm).wrapping_add(disp);
            return Ok((reg, Loc::Mem(if d.a32 { a & 0xffff_ffff } else { a }.wrapping_add(d.seg))));
        } else {
            addr = self.r[rm | (d.rex as usize & 1) << 3];
        }
        if md == 1 {
            addr = addr.wrapping_add(self.fetch8()? as i8 as i64 as u64);
        } else if md == 2 {
            addr = addr.wrapping_add(self.fetch::<4>()? as i32 as i64 as u64);
        }
        if d.a32 {
            addr &= 0xffff_ffff;
        }
        Ok((reg, Loc::Mem(addr.wrapping_add(d.seg))))
    }

    /// Immediate of operand size `sz` (at most 4 bytes), sign-extended and masked to `sz`.
    #[inline(always)]
    fn imm(&mut self, sz: u8) -> R<u64> {
        let v = match sz {
            1 => self.fetch8()? as i8 as i64 as u64,
            2 => self.fetch::<2>()? as i16 as i64 as u64,
            _ => self.fetch::<4>()? as i32 as i64 as u64,
        };
        Ok(v & mask(sz))
    }

    #[inline(always)]
    fn push(&mut self, v: u64) -> R<()> {
        let sp = self.r[RSP].wrapping_sub(8);
        self.write::<8>(sp, v)?;
        self.r[RSP] = sp;
        Ok(())
    }

    #[inline(always)]
    fn pop(&mut self) -> R<u64> {
        let sp = self.r[RSP];
        let v = self.read::<8>(sp)?;
        self.r[RSP] = sp.wrapping_add(8);
        Ok(v)
    }

    // ================================================================ ALU

    #[inline(always)]
    fn alu(&mut self, op: u8, dst: u64, src: u64, sz: u8) -> u64 {
        let m = mask(sz);
        match op {
            0 => {
                let r = dst.wrapping_add(src) & m;
                self.set_lazy(LOP_ADD, sz, dst, src, r);
                r
            }
            1 => {
                let r = dst | src;
                self.set_lazy(LOP_LOGIC, sz, dst, src, r);
                r
            }
            2 => {
                let c = self.get_cf();
                let r = dst.wrapping_add(src).wrapping_add(c as u64) & m;
                self.lcf = c;
                self.set_lazy(LOP_ADC, sz, dst, src, r);
                r
            }
            3 => {
                let c = self.get_cf();
                let r = dst.wrapping_sub(src).wrapping_sub(c as u64) & m;
                self.lcf = c;
                self.set_lazy(LOP_SBB, sz, dst, src, r);
                r
            }
            4 => {
                let r = dst & src;
                self.set_lazy(LOP_LOGIC, sz, dst, src, r);
                r
            }
            6 => {
                let r = dst ^ src;
                self.set_lazy(LOP_LOGIC, sz, dst, src, r);
                r
            }
            _ => {
                // 5 sub, 7 cmp
                let r = dst.wrapping_sub(src) & m;
                self.set_lazy(LOP_SUB, sz, dst, src, r);
                r
            }
        }
    }

    #[inline(always)]
    fn shift(&mut self, op: u8, dst: u64, count: u64, sz: u8) -> u64 {
        let bits = sz as u32 * 8;
        let m = mask(sz);
        let cnt = (count & if sz == 8 { 63 } else { 31 }) as u32;
        if cnt == 0 {
            return dst;
        }
        match op {
            0 | 1 => {
                // rol / ror: only CF and OF change
                let c = cnt % bits;
                let r = if c == 0 {
                    dst
                } else if op == 0 {
                    ((dst << c) | (dst >> (bits - c))) & m
                } else {
                    ((dst >> c) | (dst << (bits - c))) & m
                };
                let msb = r & sbit(sz) != 0;
                let (cf, of) = if op == 0 {
                    (r & 1 != 0, msb ^ (r & 1 != 0))
                } else {
                    (msb, msb ^ (r & (sbit(sz) >> 1) != 0))
                };
                self.materialize();
                self.fl = (self.fl & !(CF | OF)) | cf as u64 | (of as u64) << 11;
                r
            }
            2 | 3 => {
                // rcl / rcr through the carry
                let mut cf = self.get_cf();
                let mut r = dst;
                for _ in 0..cnt % (bits + 1) {
                    if op == 2 {
                        let out = r & sbit(sz) != 0;
                        r = ((r << 1) | cf as u64) & m;
                        cf = out;
                    } else {
                        let out = r & 1 != 0;
                        r = (r >> 1) | if cf { sbit(sz) } else { 0 };
                        cf = out;
                    }
                }
                let msb = r & sbit(sz) != 0;
                let of = if op == 2 { msb ^ cf } else { msb ^ (r & (sbit(sz) >> 1) != 0) };
                self.materialize();
                self.fl = (self.fl & !(CF | OF)) | cf as u64 | (of as u64) << 11;
                r
            }
            4 | 6 => {
                // cnt < 64 here (masked above)
                let r = (dst << cnt) & m;
                let cf = if cnt <= bits { (dst >> (bits - cnt)) & 1 != 0 } else { false };
                let of = (r & sbit(sz) != 0) ^ cf;
                self.lcf = cf;
                self.set_lazy(LOP_SHIFT, sz, dst, of as u64, r);
                r
            }
            5 => {
                let r = dst >> cnt;
                let cf = (dst >> (cnt - 1)) & 1 != 0;
                self.lcf = cf;
                self.set_lazy(LOP_SHIFT, sz, dst, (dst & sbit(sz) != 0) as u64, r);
                r
            }
            _ => {
                let s = sext(dst, sz);
                let r = (s >> cnt) as u64 & m;
                let cf = (s >> (cnt - 1)) & 1 != 0;
                self.lcf = cf;
                self.set_lazy(LOP_SHIFT, sz, dst, 0, r);
                r
            }
        }
    }

    // ================================================================ interrupts

    /// Delivers vector `vec` through the IDT. `ret` is the RIP pushed.
    fn deliver(&mut self, vec: u8, err: Option<u32>, soft: bool, ret: u64) -> R<()> {
        let sel_err = Some(vec as u32 * 8 + 2);
        if vec as u64 * 16 + 15 > self.idt.1 as u64 {
            return Err(Ex(13, sel_err));
        }
        let lo = self.read_sys(self.idt.0 + vec as u64 * 16)?;
        let hi = self.read_sys(self.idt.0 + vec as u64 * 16 + 8)?;
        let attr = (lo >> 40) & 0xff;
        if attr & 0x80 == 0 {
            return Err(Ex(11, sel_err));
        }
        if soft && ((attr >> 5) & 3) < self.cpl as u64 {
            return Err(Ex(13, sel_err));
        }
        let sel = (lo >> 16) & 0xffff;
        let target = (lo & 0xffff) | ((lo >> 48) & 0xffff) << 16 | (hi & 0xffff_ffff) << 32;
        let ist = (lo >> 32) & 7;
        let new_cpl = (sel & 3) as u8;
        let flags = self.rflags();
        let old = [self.ss as u64, self.r[RSP], flags, self.cs as u64, ret];
        let mut sp = if ist != 0 {
            self.read_sys(self.tr_base + 0x24 + (ist - 1) * 8)?
        } else if new_cpl < self.cpl {
            self.read_sys(self.tr_base + 4)?
        } else {
            self.r[RSP]
        };
        sp &= !0xf;
        let saved_cpl = self.cpl;
        for v in old.into_iter().chain(err.map(|e| e as u64)) {
            sp = sp.wrapping_sub(8);
            self.write_sys(sp, v)?;
        }
        self.r[RSP] = sp;
        if new_cpl != saved_cpl {
            self.ss = 0;
        }
        self.cs = sel as u16;
        self.set_cpl(new_cpl);
        self.rip = target;
        self.fl &= !(TF | 0x4000 | 0x10000);
        if attr & 1 == 0 {
            self.fl &= !IF;
        }
        self.halted = false;
        Ok(())
    }

    fn exception(&mut self, ex: Ex, ret: u64) {
        if self.deliver(ex.0, ex.1, false, ret).is_ok() {
            return;
        }
        if ex.0 != 8 && self.deliver(8, Some(0), false, ret).is_ok() {
            return;
        }
        let msg = format!(
            "[emu] triple fault: exception {} (error {:?}) at rip {:#x}, cr2 {:#x}; resetting\r\n",
            ex.0, ex.1, ret, self.cr2
        );
        self.log(&msg);
        self.power = Power::Reset;
    }

    /// Runs up to `budget` instructions. Returns how many ran.
    pub fn run(&mut self, budget: u32, now_ms: f64) -> u32 {
        self.timer(now_ms);
        let mut n = 0;
        while n < budget && self.power == Power::On {
            if self.pic[0].irr != 0 && self.fl & IF != 0 && !self.shadow && self.irq_ready()
                && let Some(v) = self.irq_ack() {
                    self.halted = false;
                    let rip = self.rip;
                    if let Err(e) = self.deliver(v, None, false, rip) {
                        self.exception(e, rip);
                    }
                }
            if self.halted {
                break;
            }
            self.shadow = false;
            // Inner loop: only leaves for things the outer loop handles.
            while n < budget {
                let start = self.rip;
                n += 1;
                match self.step_cached() {
                    Ok(false) => continue, // fast kinds never touch IF, HLT, ports or power
                    Ok(true) => {}
                    Err(ex) => {
                        self.fault(ex, start);
                        break;
                    }
                }
                if self.halted || self.shadow || self.power != Power::On
                    || (self.pic[0].irr != 0 && self.fl & IF != 0) {
                    break;
                }
            }
        }
        self.insns += n as u64;
        n
    }

    #[cold]
    fn fault(&mut self, ex: Ex, start: u64) {
        if self.unknown_op {
            self.unknown_op = false;
            let bytes: Vec<String> = (0..8).map(|k| format!("{:02x}", self.peek(start + k).unwrap_or(0))).collect();
            let msg = format!("[emu] #UD at {:#x}: {}\r\n", start, bytes.join(" "));
            self.log(&msg);
        }
        self.rip = start;
        self.exception(ex, start);
    }

    fn peek(&mut self, va: u64) -> Option<u8> {
        self.read::<1>(va).ok().map(|v| v as u8)
    }

    fn need_cpl0(&self) -> R<()> {
        if self.cpl == 0 { Ok(()) } else { Err(GP) }
    }

    fn need_io(&self) -> R<()> {
        if self.cpl as u64 <= (self.fl >> 12) & 3 { Ok(()) } else { Err(GP) }
    }

    // ================================================================ string ops

    fn string_op(&mut self, d: &D, op: u8) -> R<()> {
        let sz = if op & 1 == 0 { 1 } else { d.osz };
        let kind = op & !1;
        let step = if self.fl & DF != 0 { (sz as u64).wrapping_neg() } else { sz as u64 };
        let rep = d.rep != 0;
        if rep && (kind == 0xa4 || kind == 0xaa) && self.fl & DF == 0 {
            return self.rep_fast(d, kind, sz);
        }
        loop {
            if rep && self.r[1] == 0 {
                return Ok(());
            }
            match kind {
                0xa4 => {
                    let v = self.read_sz(self.r[6].wrapping_add(d.seg), sz)?;
                    self.write_sz(self.r[7], sz, v)?;
                    self.r[6] = self.r[6].wrapping_add(step);
                    self.r[7] = self.r[7].wrapping_add(step);
                }
                0xaa => {
                    let v = self.getr(0, sz, 1);
                    self.write_sz(self.r[7], sz, v)?;
                    self.r[7] = self.r[7].wrapping_add(step);
                }
                0xac => {
                    let v = self.read_sz(self.r[6].wrapping_add(d.seg), sz)?;
                    self.setr(0, sz, 1, v);
                    self.r[6] = self.r[6].wrapping_add(step);
                }
                0xa6 => {
                    let a = self.read_sz(self.r[6].wrapping_add(d.seg), sz)?;
                    let b = self.read_sz(self.r[7], sz)?;
                    self.alu(7, a, b, sz);
                    self.r[6] = self.r[6].wrapping_add(step);
                    self.r[7] = self.r[7].wrapping_add(step);
                }
                _ => {
                    // 0xae scas
                    let b = self.read_sz(self.r[7], sz)?;
                    let a = self.getr(0, sz, 1);
                    self.alu(7, a, b, sz);
                    self.r[7] = self.r[7].wrapping_add(step);
                }
            }
            if !rep {
                return Ok(());
            }
            self.r[1] = self.r[1].wrapping_sub(1);
            if kind == 0xa6 || kind == 0xae {
                let z = self.get_zf();
                if (d.rep == 0xf3 && !z) || (d.rep == 0xf2 && z) {
                    return Ok(());
                }
            }
        }
    }

    /// `rep movs` / `rep stos` going forward, a page at a time.
    fn rep_fast(&mut self, d: &D, kind: u8, sz: u8) -> R<()> {
        let szu = sz as u64;
        while self.r[1] != 0 {
            let dst = self.r[7];
            let dst_pa = self.translate(dst, true)?;
            let mut room = 4096 - (dst & 0xfff);
            let src_pa = if kind == 0xa4 {
                let src = self.r[6].wrapping_add(d.seg);
                let pa = self.translate(src, false)?;
                room = room.min(4096 - (src & 0xfff));
                Some(pa)
            } else {
                None
            };
            let n = (room / szu).min(self.r[1]);
            let bytes = n * szu;
            let ram_len = self.ram.len() as u64;
            let in_ram = dst_pa + bytes <= ram_len && src_pa.is_none_or(|s| s + bytes <= ram_len);
            let overlap = src_pa.is_some_and(|s| dst_pa > s && dst_pa < s + bytes);
            if n == 0 || !in_ram || overlap {
                // one element the slow way (page-crossing element, MMIO, overlap)
                let one = D { rep: 0, ..*d };
                self.string_op(&one, kind | (sz != 1) as u8)?;
                self.r[1] -= 1;
                continue;
            }
            if dst_pa >= self.fb_base {
                self.fb_dirty = true;
            }
            self.invalidate_code(dst_pa, bytes);
            let (dp, b) = (dst_pa as usize, bytes as usize);
            match src_pa {
                Some(sp) => self.ram.copy_within(sp as usize..sp as usize + b, dp),
                None => {
                    let v = self.getr(0, sz, 1);
                    if sz == 1 {
                        self.ram[dp..dp + b].fill(v as u8);
                    } else {
                        let pat = v.to_le_bytes();
                        for chunk in self.ram[dp..dp + b].chunks_exact_mut(sz as usize) {
                            chunk.copy_from_slice(&pat[..sz as usize]);
                        }
                    }
                }
            }
            self.r[7] = self.r[7].wrapping_add(bytes);
            if kind == 0xa4 {
                self.r[6] = self.r[6].wrapping_add(bytes);
            }
            self.r[1] -= n;
        }
        Ok(())
    }

    // ================================================================ decode + execute

    pub fn step(&mut self) -> R<()> {
        self.prefetch()?;
        let mut d = D { rex: 0, osz: 4, rep: 0, seg: 0, a32: false };
        let mut op;
        loop {
            op = self.fetch8()?;
            match op {
                0x66 => d.osz = 2,
                0xf2 | 0xf3 => d.rep = op,
                0xf0 | 0x2e | 0x3e | 0x26 | 0x36 => {}
                0x64 => d.seg = self.fs_base,
                0x65 => d.seg = self.gs_base,
                0x67 => d.a32 = true,
                0x40..=0x4f => {
                    d.rex = op;
                    op = self.fetch8()?;
                    break;
                }
                _ => break,
            }
        }
        if d.rex & 8 != 0 {
            d.osz = 8;
        }
        #[cfg(feature = "stats")]
        {
            let key = if op == 0x0f { 0x100 | self.peek_ib() as usize } else { op as usize };
            // SAFETY: single-threaded test builds only.
            unsafe { STATS[key] += 1 };
        }
        let osz = d.osz;
        let rex = d.rex;
        match op {
            // ---------------------------------------------------- ALU r/m, reg / imm
            0x00..=0x3f if op & 7 < 6 && op & 0xc0 == 0 => {
                let aop = op >> 3;
                let sz = if op & 1 == 0 { 1 } else { osz };
                match op & 7 {
                    0 | 1 => {
                        let (reg, loc) = self.modrm(&d, 0)?;
                        let a = self.rd(&d, loc, sz)?;
                        let b = self.getr(reg, sz, rex);
                        let r = self.alu(aop, a, b, sz);
                        if aop != 7 {
                            self.wr(&d, loc, sz, r)?;
                        }
                    }
                    2 | 3 => {
                        let (reg, loc) = self.modrm(&d, 0)?;
                        let b = self.rd(&d, loc, sz)?;
                        let a = self.getr(reg, sz, rex);
                        let r = self.alu(aop, a, b, sz);
                        if aop != 7 {
                            self.setr(reg, sz, rex, r);
                        }
                    }
                    _ => {
                        let b = self.imm(sz)?;
                        let a = self.getr(0, sz, rex);
                        let r = self.alu(aop, a, b, sz);
                        if aop != 7 {
                            self.setr(0, sz, rex, r);
                        }
                    }
                }
            }
            0x50..=0x57 => {
                let v = self.r[(op & 7) as usize | (rex as usize & 1) << 3];
                self.push(v)?;
            }
            0x58..=0x5f => {
                let v = self.pop()?;
                self.r[(op & 7) as usize | (rex as usize & 1) << 3] = v;
            }
            0x63 => {
                let (reg, loc) = self.modrm(&d, 0)?;
                let v = self.rd(&d, loc, 4)?;
                let v = if osz == 8 { v as i32 as i64 as u64 } else { v };
                self.setr(reg, osz, rex, v);
            }
            0x68 => {
                let v = self.fetch::<4>()? as i32 as i64 as u64;
                self.push(v)?;
            }
            0x6a => {
                let v = self.fetch8()? as i8 as i64 as u64;
                self.push(v)?;
            }
            0x69 | 0x6b => {
                let isz = if op == 0x6b { 1 } else { osz.min(4) };
                let (reg, loc) = self.modrm(&d, isz as u64)?;
                let a = self.rd(&d, loc, osz)?;
                let b = match isz {
                    1 => self.fetch8()? as i8 as i64,
                    2 => self.fetch::<2>()? as i16 as i64,
                    _ => self.fetch::<4>()? as i32 as i64,
                };
                let r = self.imul2(a, b as u64, osz);
                self.setr(reg, osz, rex, r);
            }
            0x70..=0x7f => {
                let rel = self.fetch8()? as i8 as i64 as u64;
                if self.cond(op & 15) {
                    self.rip = self.rip.wrapping_add(rel);
                }
            }
            0x80 | 0x81 | 0x83 => {
                let sz = if op == 0x80 { 1 } else { osz };
                let isz = if op == 0x81 { sz.min(4) } else { 1 };
                let (reg, loc) = self.modrm(&d, isz as u64)?;
                let a = self.rd(&d, loc, sz)?;
                let b = if op == 0x83 { (self.fetch8()? as i8 as i64 as u64) & mask(sz) } else { self.imm(sz)? };
                let aop = (reg & 7) as u8;
                let r = self.alu(aop, a, b, sz);
                if aop != 7 {
                    self.wr(&d, loc, sz, r)?;
                }
            }
            0x84 | 0x85 => {
                let sz = if op == 0x84 { 1 } else { osz };
                let (reg, loc) = self.modrm(&d, 0)?;
                let a = self.rd(&d, loc, sz)?;
                let b = self.getr(reg, sz, rex);
                self.alu(4, a, b, sz);
            }
            0x86 | 0x87 => {
                let sz = if op == 0x86 { 1 } else { osz };
                let (reg, loc) = self.modrm(&d, 0)?;
                let a = self.rd(&d, loc, sz)?;
                let b = self.getr(reg, sz, rex);
                self.wr(&d, loc, sz, b)?;
                self.setr(reg, sz, rex, a);
            }
            0x88 | 0x89 => {
                let sz = if op == 0x88 { 1 } else { osz };
                let (reg, loc) = self.modrm(&d, 0)?;
                let v = self.getr(reg, sz, rex);
                self.wr(&d, loc, sz, v)?;
            }
            0x8a | 0x8b => {
                let sz = if op == 0x8a { 1 } else { osz };
                let (reg, loc) = self.modrm(&d, 0)?;
                let v = self.rd(&d, loc, sz)?;
                self.setr(reg, sz, rex, v);
            }
            0x8c => {
                let (reg, loc) = self.modrm(&d, 0)?;
                let v = match reg & 7 {
                    1 => self.cs as u64,
                    2 => self.ss as u64,
                    _ => self.sregs[reg & 7] as u64,
                };
                let sz = if matches!(loc, Loc::Reg(_)) { osz } else { 2 };
                self.wr(&d, loc, sz, v)?;
            }
            0x8d => {
                let (reg, loc) = self.modrm(&d, 0)?;
                let Loc::Mem(a) = loc else { return Err(UD) };
                self.setr(reg, osz, rex, a.wrapping_sub(d.seg));
            }
            0x8e => {
                let (reg, loc) = self.modrm(&d, 0)?;
                let v = self.rd(&d, loc, 2)? as u16;
                match reg & 7 {
                    1 => return Err(UD),
                    2 => {
                        self.ss = v;
                        self.shadow = true;
                    }
                    4 => {
                        self.sregs[4] = v;
                        self.fs_base = 0;
                    }
                    5 => {
                        self.sregs[5] = v;
                        self.gs_base = 0;
                    }
                    r => self.sregs[r] = v,
                }
            }
            0x8f => {
                let (_, loc) = self.modrm(&d, 0)?;
                let v = self.pop()?;
                if let Err(e) = self.wr(&d, loc, 8, v) {
                    self.r[RSP] = self.r[RSP].wrapping_sub(8);
                    return Err(e);
                }
            }
            0x90 => {
                if rex & 1 != 0 {
                    self.r.swap(0, 8);
                    if osz == 4 {
                        self.r[0] &= 0xffff_ffff;
                        self.r[8] &= 0xffff_ffff;
                    }
                }
            }
            0x91..=0x97 => {
                let reg = (op & 7) as usize | (rex as usize & 1) << 3;
                let a = self.getr(0, osz, rex);
                let b = self.getr(reg, osz, rex);
                self.setr(0, osz, rex, b);
                self.setr(reg, osz, rex, a);
            }
            0x98 => {
                let v = match osz {
                    2 => self.r[0] as i8 as i64 as u64,
                    4 => self.r[0] as i16 as i64 as u64,
                    _ => self.r[0] as i32 as i64 as u64,
                };
                self.setr(0, osz, rex, v);
            }
            0x99 => {
                let neg = self.getr(0, osz, rex) & sbit(osz) != 0;
                self.setr(2, osz, rex, if neg { u64::MAX } else { 0 });
            }
            0x9c => {
                let f = self.rflags() & !0x30000;
                self.push(f)?;
            }
            0x9d => {
                let v = self.pop()?;
                let keep = if self.cpl == 0 { 0 } else { IF | 0x3000 };
                let cur = self.rflags();
                self.set_rflags((v & !keep) | (cur & keep));
            }
            0xa4..=0xa7 | 0xaa..=0xaf => self.string_op(&d, op)?,
            0xa8 | 0xa9 => {
                let sz = if op == 0xa8 { 1 } else { osz };
                let b = self.imm(sz)?;
                let a = self.getr(0, sz, rex);
                self.alu(4, a, b, sz);
            }
            0xb0..=0xb7 => {
                let v = self.fetch8()? as u64;
                self.setr((op & 7) as usize | (rex as usize & 1) << 3, 1, rex, v);
            }
            0xb8..=0xbf => {
                let reg = (op & 7) as usize | (rex as usize & 1) << 3;
                let v = match osz {
                    8 => self.fetch::<8>()?,
                    4 => self.fetch::<4>()?,
                    _ => self.fetch::<2>()?,
                };
                self.setr(reg, osz, rex, v);
            }
            0xc0 | 0xc1 | 0xd0..=0xd3 => {
                let sz = if op & 1 == 0 { 1 } else { osz };
                let (reg, loc) = self.modrm(&d, if op <= 0xc1 { 1 } else { 0 })?;
                let v = self.rd(&d, loc, sz)?;
                let cnt = match op {
                    0xc0 | 0xc1 => self.fetch8()? as u64,
                    0xd0 | 0xd1 => 1,
                    _ => self.r[1] & 0xff,
                };
                let r = self.shift((reg & 7) as u8, v, cnt, sz);
                self.wr(&d, loc, sz, r)?;
            }
            0xc2 => {
                let n = self.fetch::<2>()?;
                let ret = self.pop()?;
                self.r[RSP] = self.r[RSP].wrapping_add(n);
                self.rip = ret;
            }
            0xc3 => self.rip = self.pop()?,
            0xc6 | 0xc7 => {
                let sz = if op == 0xc6 { 1 } else { osz };
                let (_, loc) = self.modrm(&d, sz.min(4) as u64)?;
                let v = self.imm(sz)?;
                self.wr(&d, loc, sz, v)?;
            }
            0xc9 => {
                let bp = self.r[5];
                let v = self.read::<8>(bp)?;
                self.r[RSP] = bp.wrapping_add(8);
                self.r[5] = v;
            }
            0xcb => {
                // far return (retfq): used to reload CS
                let rip = self.pop()?;
                let cs = self.pop()? as u16;
                if (cs & 3) as u8 > self.cpl {
                    let sp = self.pop()?;
                    let ss = self.pop()? as u16;
                    self.r[RSP] = sp;
                    self.ss = ss;
                }
                self.rip = rip;
                self.cs = cs;
                self.set_cpl((cs & 3) as u8);
            }
            0xcc => {
                let ret = self.rip;
                self.deliver(3, None, true, ret)?;
            }
            0xcd => {
                let v = self.fetch8()?;
                let ret = self.rip;
                self.deliver(v, None, true, ret)?;
            }
            0xcf => {
                // iretq
                let sp = self.r[RSP];
                let rip = self.read::<8>(sp)?;
                let cs = self.read::<8>(sp + 8)? as u16;
                let fl = self.read::<8>(sp + 16)?;
                let nsp = self.read::<8>(sp + 24)?;
                let ss = self.read::<8>(sp + 32)? as u16;
                let new_cpl = (cs & 3) as u8;
                if new_cpl < self.cpl {
                    return Err(GP);
                }
                let keep = if self.cpl == 0 { 0 } else { IF | 0x3000 };
                let cur = self.rflags();
                self.set_rflags((fl & !keep) | (cur & keep));
                self.rip = rip;
                self.cs = cs;
                self.ss = ss;
                self.r[RSP] = nsp;
                self.set_cpl(new_cpl);
            }
            0xe3 => {
                let rel = self.fetch8()? as i8 as i64 as u64;
                if self.r[1] == 0 {
                    self.rip = self.rip.wrapping_add(rel);
                }
            }
            0xe2 => {
                let rel = self.fetch8()? as i8 as i64 as u64;
                self.r[1] = self.r[1].wrapping_sub(1);
                if self.r[1] != 0 {
                    self.rip = self.rip.wrapping_add(rel);
                }
            }
            0xe4 | 0xe5 | 0xec | 0xed => {
                self.need_io()?;
                let port = if op < 0xe8 { self.fetch8()? as u16 } else { self.r[2] as u16 };
                let sz = if op & 1 == 0 { 1 } else { osz.min(4) };
                let v = self.port_in(port, sz);
                self.setr(0, sz, rex, v);
            }
            0xe6 | 0xe7 | 0xee | 0xef => {
                self.need_io()?;
                let port = if op < 0xe8 { self.fetch8()? as u16 } else { self.r[2] as u16 };
                let sz = if op & 1 == 0 { 1 } else { osz.min(4) };
                let v = self.getr(0, sz, rex);
                self.port_out(port, v);
            }
            0xe8 => {
                let rel = self.fetch::<4>()? as i32 as i64 as u64;
                let ret = self.rip;
                self.push(ret)?;
                self.rip = ret.wrapping_add(rel);
            }
            0xe9 => {
                let rel = self.fetch::<4>()? as i32 as i64 as u64;
                self.rip = self.rip.wrapping_add(rel);
            }
            0xeb => {
                let rel = self.fetch8()? as i8 as i64 as u64;
                self.rip = self.rip.wrapping_add(rel);
            }
            0xf4 => {
                self.need_cpl0()?;
                self.halted = true;
            }
            0xf5 => {
                let c = self.get_cf();
                self.set_flag(CF, !c);
            }
            0xf6 | 0xf7 => {
                let sz = if op == 0xf6 { 1 } else { osz };
                let m = self.fetch8()?;
                // re-decode the ModRM now that we know whether an immediate follows
                self.unfetch1();
                let is_test = (m >> 3) & 7 <= 1;
                let (reg, loc) = self.modrm(&d, if is_test { sz.min(4) as u64 } else { 0 })?;
                let v = self.rd(&d, loc, sz)?;
                self.group3((reg & 7) as u8, &d, loc, v, sz)?;
            }
            0xf8 => self.set_flag(CF, false),
            0xf9 => self.set_flag(CF, true),
            0xfa => {
                self.need_io()?;
                self.fl &= !IF;
            }
            0xfb => {
                self.need_io()?;
                if self.fl & IF == 0 {
                    self.shadow = true;
                }
                self.fl |= IF;
            }
            0xfc => self.fl &= !DF,
            0xfd => self.fl |= DF,
            0xfe | 0xff => {
                let sz = if op == 0xfe { 1 } else { osz };
                let (reg, loc) = self.modrm(&d, 0)?;
                match reg & 7 {
                    0 | 1 => {
                        let v = self.rd(&d, loc, sz)?;
                        let c = self.get_cf();
                        let r = if reg & 7 == 0 { v.wrapping_add(1) } else { v.wrapping_sub(1) } & mask(sz);
                        self.lcf = c;
                        self.set_lazy(if reg & 7 == 0 { LOP_INC } else { LOP_DEC }, sz, v, 1, r);
                        self.wr(&d, loc, sz, r)?;
                    }
                    2 if op == 0xff => {
                        let target = self.rd(&d, loc, 8)?;
                        let ret = self.rip;
                        self.push(ret)?;
                        self.rip = target;
                    }
                    4 if op == 0xff => self.rip = self.rd(&d, loc, 8)?,
                    6 if op == 0xff => {
                        let v = self.rd(&d, loc, 8)?;
                        self.push(v)?;
                    }
                    _ => return self.undefined(),
                }
            }
            0x0f => self.step_0f(&d)?,
            _ => return self.undefined(),
        }
        Ok(())
    }

    fn undefined(&mut self) -> R<()> {
        self.unknown_op = true;
        Err(UD)
    }

    fn imul2(&mut self, a: u64, b: u64, sz: u8) -> u64 {
        let full = sext(a, sz) as i128 * sext(b & mask(sz), sz) as i128;
        let r = full as u64 & mask(sz);
        let over = sext(r, sz) as i128 != full;
        self.set_flags_szp(r, sz, over, over);
        r
    }

    fn group3(&mut self, op: u8, d: &D, loc: Loc, v: u64, sz: u8) -> R<()> {
        let rex = d.rex;
        let m = mask(sz);
        let bits = sz as u32 * 8;
        match op {
            0 | 1 => {
                let b = self.imm(sz)?;
                self.alu(4, v, b, sz);
            }
            2 => self.wr(d, loc, sz, !v & m)?,
            3 => {
                let r = 0u64.wrapping_sub(v) & m;
                self.set_lazy(LOP_SUB, sz, 0, v, r);
                self.wr(d, loc, sz, r)?;
            }
            4 => {
                let a = self.getr(0, sz, rex);
                let full = a as u128 * v as u128;
                let lo = full as u64 & m;
                let hi = (full >> bits) as u64 & m;
                self.mul_store(sz, lo, hi);
                self.set_flags_szp(lo, sz, hi != 0, hi != 0);
            }
            5 => {
                let a = sext(self.getr(0, sz, rex), sz) as i128;
                let full = a * sext(v, sz) as i128;
                let lo = full as u64 & m;
                let hi = (full >> bits) as u64 & m;
                self.mul_store(sz, lo, hi);
                let over = sext(lo, sz) as i128 != full;
                self.set_flags_szp(lo, sz, over, over);
            }
            6 => {
                if v == 0 {
                    return Err(Ex(0, None));
                }
                let (lo, hi) = self.div_operands(sz);
                let n = (hi as u128) << bits | lo as u128;
                let q = n / v as u128;
                let r = n % v as u128;
                if q > m as u128 {
                    return Err(Ex(0, None));
                }
                self.div_store(sz, q as u64, r as u64);
            }
            _ => {
                if v == 0 {
                    return Err(Ex(0, None));
                }
                let (lo, hi) = self.div_operands(sz);
                let n = (((hi as u128) << bits | lo as u128) << (128 - 2 * bits)) as i128 >> (128 - 2 * bits);
                let dv = sext(v, sz) as i128;
                if n == i128::MIN && dv == -1 {
                    return Err(Ex(0, None));
                }
                let q = n / dv;
                let r = n % dv;
                let lim = 1i128 << (bits - 1);
                if q >= lim || q < -lim {
                    return Err(Ex(0, None));
                }
                self.div_store(sz, q as u64 & m, r as u64 & m);
            }
        }
        Ok(())
    }

    fn mul_store(&mut self, sz: u8, lo: u64, hi: u64) {
        if sz == 1 {
            self.setr(0, 2, 1, hi << 8 | lo);
        } else {
            self.setr(0, sz, 1, lo);
            self.setr(2, sz, 1, hi);
        }
    }

    fn div_operands(&self, sz: u8) -> (u64, u64) {
        if sz == 1 {
            let ax = self.r[0] & 0xffff;
            (ax & 0xff, ax >> 8)
        } else {
            (self.getr(0, sz, 1), self.getr(2, sz, 1))
        }
    }

    fn div_store(&mut self, sz: u8, q: u64, r: u64) {
        if sz == 1 {
            self.setr(0, 2, 1, r << 8 | q);
        } else {
            self.setr(0, sz, 1, q);
            self.setr(2, sz, 1, r);
        }
    }

    fn step_0f(&mut self, d: &D) -> R<()> {
        let op = self.fetch8()?;
        let osz = d.osz;
        let rex = d.rex;
        match op {
            0x00 => {
                let (reg, loc) = self.modrm(d, 0)?;
                match reg & 7 {
                    3 => {
                        // ltr
                        self.need_cpl0()?;
                        let sel = self.rd(d, loc, 2)?;
                        let at = self.gdt.0 + (sel & !7);
                        let lo = self.read_sys(at)?;
                        let hi = self.read_sys(at + 8)?;
                        self.tr_base = ((lo >> 16) & 0xff_ffff) | ((lo >> 56) & 0xff) << 24 | (hi & 0xffff_ffff) << 32;
                    }
                    2 => self.need_cpl0()?, // lldt
                    _ => return self.undefined(),
                }
            }
            0x01 => {
                let (reg, loc) = self.modrm(d, 0)?;
                match (reg & 7, loc) {
                    (2 | 3, Loc::Mem(a)) => {
                        self.need_cpl0()?;
                        let limit = self.read::<2>(a)? as u16;
                        let base = self.read::<8>(a + 2)?;
                        if reg & 7 == 2 {
                            self.gdt = (base, limit);
                        } else {
                            self.idt = (base, limit);
                        }
                    }
                    (7, Loc::Mem(a)) => {
                        self.need_cpl0()?;
                        self.flush_page(a);
                    }
                    (0 | 1, Loc::Mem(a)) => {
                        // sgdt / sidt
                        let (base, limit) = if reg & 7 == 0 { self.gdt } else { self.idt };
                        self.write::<2>(a, limit as u64)?;
                        self.write::<8>(a + 2, base)?;
                    }
                    _ => return self.undefined(),
                }
            }
            0x05 => return Err(UD), // syscall: EFER.SCE is off in BarOS
            0x0b => return Err(UD),
            0x09 | 0x08 => self.need_cpl0()?, // wbinvd / invd
            0x0d | 0x18..=0x1f => {
                self.modrm(d, 0)?;
            }
            0x20 | 0x22 => {
                self.need_cpl0()?;
                let m = self.fetch8()?;
                let cr = ((m >> 3) & 7) as usize | ((rex as usize & 4) << 1);
                let reg = (m & 7) as usize | (rex as usize & 1) << 3;
                if op == 0x20 {
                    self.r[reg] = match cr {
                        0 => self.cr0,
                        2 => self.cr2,
                        3 => self.cr3,
                        4 => self.cr4,
                        8 => 0,
                        _ => return Err(UD),
                    };
                } else {
                    let v = self.r[reg];
                    match cr {
                        0 => {
                            self.cr0 = v;
                            self.flush_tlb();
                        }
                        2 => self.cr2 = v,
                        3 => {
                            self.cr3 = v;
                            self.flush_tlb();
                        }
                        4 => {
                            self.cr4 = v;
                            self.flush_tlb();
                        }
                        8 => {}
                        _ => return Err(UD),
                    }
                }
            }
            0x30 => {
                self.need_cpl0()?;
                let v = (self.r[2] << 32) | (self.r[0] & 0xffff_ffff);
                match self.r[1] as u32 {
                    0xc000_0080 => self.efer = v,
                    0xc000_0100 => self.fs_base = v,
                    0xc000_0101 => self.gs_base = v,
                    0xc000_0102 => self.kernel_gs_base = v,
                    _ => {}
                }
            }
            0x31 => {
                let t = self.insns;
                self.r[0] = t & 0xffff_ffff;
                self.r[2] = t >> 32;
            }
            0x32 => {
                self.need_cpl0()?;
                let v = match self.r[1] as u32 {
                    0x1b => 0xfee0_0000, // APIC base with the enable bit clear: no local APIC
                    0xc000_0080 => self.efer,
                    0xc000_0100 => self.fs_base,
                    0xc000_0101 => self.gs_base,
                    0xc000_0102 => self.kernel_gs_base,
                    _ => 0,
                };
                self.r[0] = v & 0xffff_ffff;
                self.r[2] = v >> 32;
            }
            0xa2 => {
                // cpuid
                let (a, b, c, dd) = match self.r[0] as u32 {
                    0 => (1, 0x4f72_6142, 0x756d_4553, 0x6e45_6f45), // "BarOSEmuEoEn"
                    1 => (0x0006_0f00, 0, 0, 1 << 4 | 1 << 5 | 1 << 8),
                    0x8000_0000 => (0x8000_0001, 0, 0, 0),
                    0x8000_0001 => (0, 0, 0, 1 << 29),
                    _ => (0, 0, 0, 0),
                };
                self.r[0] = a;
                self.r[3] = b;
                self.r[1] = c;
                self.r[2] = dd;
            }
            0x40..=0x4f => {
                let (reg, loc) = self.modrm(d, 0)?;
                let v = self.rd(d, loc, osz)?;
                if self.cond(op & 15) {
                    self.setr(reg, osz, rex, v);
                } else if osz == 4 {
                    self.r[reg] &= 0xffff_ffff;
                }
            }
            0x80..=0x8f => {
                let rel = self.fetch::<4>()? as i32 as i64 as u64;
                if self.cond(op & 15) {
                    self.rip = self.rip.wrapping_add(rel);
                }
            }
            0x90..=0x9f => {
                let (_, loc) = self.modrm(d, 0)?;
                let v = self.cond(op & 15) as u64;
                self.wr(d, loc, 1, v)?;
            }
            0xa3 | 0xab | 0xb3 | 0xbb | 0xba => {
                let (reg, loc) = self.modrm(d, if op == 0xba { 1 } else { 0 })?;
                let bits = osz as u64 * 8;
                let (kind, loc, bit) = if op == 0xba {
                    let b = self.fetch8()? as u64 & (bits - 1);
                    ((reg & 7) as u8, loc, b)
                } else {
                    let kind = match op {
                        0xa3 => 4,
                        0xab => 5,
                        0xb3 => 6,
                        _ => 7,
                    };
                    let off = self.getr(reg, osz, rex);
                    match loc {
                        Loc::Reg(_) => (kind, loc, off & (bits - 1)),
                        Loc::Mem(a) => {
                            let s = sext(off, osz);
                            let words = s.div_euclid(bits as i64);
                            let a = a.wrapping_add((words * osz as i64) as u64);
                            (kind, Loc::Mem(a), s.rem_euclid(bits as i64) as u64)
                        }
                    }
                };
                if kind < 4 {
                    return self.undefined();
                }
                let v = self.rd(d, loc, osz)?;
                let cf = (v >> bit) & 1 != 0;
                let nv = match kind {
                    5 => v | 1 << bit,
                    6 => v & !(1 << bit),
                    7 => v ^ 1 << bit,
                    _ => v,
                };
                if kind != 4 {
                    self.wr(d, loc, osz, nv)?;
                }
                self.set_flag(CF, cf);
            }
            0xa4 | 0xa5 | 0xac | 0xad => {
                // shld / shrd
                let (reg, loc) = self.modrm(d, if op & 1 == 0 { 1 } else { 0 })?;
                let dst = self.rd(d, loc, osz)?;
                let src = self.getr(reg, osz, rex);
                let cnt = if op & 1 == 0 { self.fetch8()? as u64 } else { self.r[1] & 0xff };
                let bits = osz as u32 * 8;
                let cnt = (cnt & if osz == 8 { 63 } else { 31 }) as u32;
                if cnt != 0 && cnt < bits {
                    let m = mask(osz);
                    let (r, cf) = if op <= 0xa5 {
                        (((dst << cnt) | (src >> (bits - cnt))) & m, (dst >> (bits - cnt)) & 1 != 0)
                    } else {
                        (((dst >> cnt) | (src << (bits - cnt))) & m, (dst >> (cnt - 1)) & 1 != 0)
                    };
                    let of = (r ^ dst) & sbit(osz) != 0;
                    self.set_flags_szp(r, osz, cf, of);
                    self.wr(d, loc, osz, r)?;
                }
            }
            0xae => {
                // fences (and nothing else: no FPU/SSE state here)
                let m = self.fetch8()?;
                if m < 0xc0 {
                    return self.undefined();
                }
            }
            0xaf => {
                let (reg, loc) = self.modrm(d, 0)?;
                let b = self.rd(d, loc, osz)?;
                let a = self.getr(reg, osz, rex);
                let r = self.imul2(a, b, osz);
                self.setr(reg, osz, rex, r);
            }
            0xb0 | 0xb1 => {
                let sz = if op == 0xb0 { 1 } else { osz };
                let (reg, loc) = self.modrm(d, 0)?;
                let v = self.rd(d, loc, sz)?;
                let a = self.getr(0, sz, rex);
                self.alu(7, a, v, sz);
                if a == v {
                    let s = self.getr(reg, sz, rex);
                    self.wr(d, loc, sz, s)?;
                } else {
                    self.wr(d, loc, sz, v)?;
                    self.setr(0, sz, rex, v);
                }
            }
            0xb6 | 0xb7 | 0xbe | 0xbf => {
                let ssz = if op & 1 == 0 { 1 } else { 2 };
                let (reg, loc) = self.modrm(d, 0)?;
                let v = self.rd(d, loc, ssz)?;
                let v = if op >= 0xbe { sext(v, ssz) as u64 & mask(osz) } else { v };
                self.setr(reg, osz, rex, v);
            }
            0xbc | 0xbd => {
                let (reg, loc) = self.modrm(d, 0)?;
                let v = self.rd(d, loc, osz)?;
                let bits = osz as u32 * 8;
                if d.rep == 0xf3 {
                    let r = if op == 0xbc {
                        if v == 0 { bits } else { v.trailing_zeros() }
                    } else {
                        v.leading_zeros() - (64 - bits)
                    };
                    self.setr(reg, osz, rex, r as u64);
                    self.set_flags_szp(r as u64, osz, v == 0, false);
                    self.fl = (self.fl & !ZF) | if r == 0 { ZF } else { 0 };
                } else if v == 0 {
                    self.set_flag(ZF, true);
                } else {
                    let r = if op == 0xbc { v.trailing_zeros() } else { 63 - v.leading_zeros() };
                    self.setr(reg, osz, rex, r as u64);
                    self.set_flags_szp(1, osz, false, false);
                }
            }
            0xc0 | 0xc1 => {
                let sz = if op == 0xc0 { 1 } else { osz };
                let (reg, loc) = self.modrm(d, 0)?;
                let a = self.rd(d, loc, sz)?;
                let b = self.getr(reg, sz, rex);
                let r = self.alu(0, a, b, sz);
                self.wr(d, loc, sz, r)?;
                self.setr(reg, sz, rex, a);
            }
            0xc8..=0xcf => {
                let reg = (op & 7) as usize | (rex as usize & 1) << 3;
                if osz == 8 {
                    self.r[reg] = self.r[reg].swap_bytes();
                } else {
                    self.r[reg] = (self.r[reg] as u32).swap_bytes() as u64;
                }
            }
            _ => return self.undefined(),
        }
        Ok(())
    }
}

#[cfg(feature = "stats")]
pub static mut STATS: [u64; 512] = [0; 512];

impl M {
    /// Test hook: condition codes from the lazy fast path vs. the
    /// materialized RFLAGS. Returns the first cc that disagrees.
    pub fn cond_check(&mut self) -> Option<u8> {
        let fast: Vec<bool> = (0..16).map(|cc| self.cond(cc)).collect();
        let f = self.rflags();
        let (cf, pf, zf, sf, of) = (f & CF != 0, f & PF != 0, f & ZF != 0, f & SF != 0, f & OF != 0);
        (0..16u8).find(|&cc| {
            let r = match cc >> 1 {
                0 => of,
                1 => cf,
                2 => zf,
                3 => cf || zf,
                4 => sf,
                5 => pf,
                6 => sf != of,
                _ => zf || sf != of,
            } ^ (cc & 1 != 0);
            r != fast[cc as usize]
        })
    }
}
