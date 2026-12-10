//! Decoded-instruction cache. The common instructions are decoded once
//! into an `Inst` and executed from it; everything else is marked `SLOW`
//! and goes through `step()`, the full decoder. Entries are keyed by
//! physical address and dropped when their page is written to.

use super::*;

pub const CACHE_SIZE: usize = 1 << 17;

const SLOW: u8 = 0;
const ALU_RM_R: u8 = 1; // rm = rm op reg
const ALU_R_RM: u8 = 2; // reg = reg op rm
const ALU_RM_IMM: u8 = 3; // rm = rm op imm (incl. accumulator forms)
const PUSH_R: u8 = 4;
const POP_R: u8 = 5;
const MOVSXD: u8 = 6;
const IMUL3: u8 = 7;
const JCC: u8 = 8;
const TEST_RM_R: u8 = 9;
const MOV_RM_R: u8 = 10;
const MOV_R_RM: u8 = 11;
const LEA: u8 = 12;
const NOP: u8 = 13;
const CDQ: u8 = 14;
const CDQE: u8 = 15;
const MOV_R_IMM: u8 = 16;
const SHIFT: u8 = 17;
const RET: u8 = 18;
const MOV_RM_IMM: u8 = 19;
const CALL: u8 = 20;
const JMP: u8 = 21;
const GRP3: u8 = 22;
const TEST_RM_IMM: u8 = 23;
const INCDEC: u8 = 24;
const CALL_RM: u8 = 25;
const JMP_RM: u8 = 26;
const PUSH_RM: u8 = 27;
const CMOV: u8 = 28;
const SETCC: u8 = 29;
const IMUL2: u8 = 30;
const MOVZX: u8 = 31;
const MOVSX: u8 = 32;
const PUSH_IMM: u8 = 33;

const NO_REG: u8 = 16;
const RIP: u8 = 17;

#[derive(Clone, Copy)]
pub struct Inst {
    pub tag: u64,
    len: u8,
    kind: u8,
    sz: u8,
    rex: u8,
    reg: u8,
    sub: u8,
    mem: bool,
    rm: u8,
    base: u8,
    index: u8,
    scale: u8,
    disp: i32,
    imm: u64,
    msk: u64,
}

impl Inst {
    pub const EMPTY: Inst = Inst {
        tag: u64::MAX,
        len: 0,
        kind: SLOW,
        sz: 0,
        rex: 0,
        reg: 0,
        sub: 0,
        mem: false,
        rm: 0,
        base: NO_REG,
        index: NO_REG,
        scale: 0,
        disp: 0,
        imm: 0,
        msk: 0,
    };
}

/// Little decoder over a byte window.
struct Bytes<'a> {
    b: &'a [u8],
    p: usize,
}

impl Bytes<'_> {
    fn u8(&mut self) -> u8 {
        let v = self.b[self.p];
        self.p += 1;
        v
    }
    fn i8(&mut self) -> i64 {
        self.u8() as i8 as i64
    }
    fn i16(&mut self) -> i64 {
        let v = i16::from_le_bytes([self.b[self.p], self.b[self.p + 1]]);
        self.p += 2;
        v as i64
    }
    fn i32(&mut self) -> i64 {
        let v = i32::from_le_bytes(self.b[self.p..self.p + 4].try_into().unwrap());
        self.p += 4;
        v as i64
    }
    fn u64(&mut self) -> u64 {
        let v = u64::from_le_bytes(self.b[self.p..self.p + 8].try_into().unwrap());
        self.p += 8;
        v
    }
    /// Immediate of operand size (at most 32 bits, sign-extended).
    fn imm(&mut self, sz: u8) -> i64 {
        match sz {
            1 => self.i8(),
            2 => self.i16(),
            _ => self.i32(),
        }
    }
}

fn modrm(i: &mut Inst, b: &mut Bytes) {
    let m = b.u8();
    let md = m >> 6;
    i.reg = ((m >> 3) & 7) | ((i.rex & 4) << 1);
    let rm = m & 7;
    if md == 3 {
        i.mem = false;
        i.rm = rm | ((i.rex & 1) << 3);
        return;
    }
    i.mem = true;
    if rm == 4 {
        let sib = b.u8();
        i.scale = sib >> 6;
        let idx = ((sib >> 3) & 7) | ((i.rex & 2) << 2);
        let base = (sib & 7) | ((i.rex & 1) << 3);
        i.index = if idx == 4 { NO_REG } else { idx };
        if base & 7 == 5 && md == 0 {
            i.base = NO_REG;
            i.disp = b.i32() as i32;
        } else {
            i.base = base;
        }
    } else if rm == 5 && md == 0 {
        i.base = RIP;
        i.disp = b.i32() as i32;
    } else {
        i.base = rm | ((i.rex & 1) << 3);
    }
    if md == 1 {
        i.disp = b.i8() as i32;
    } else if md == 2 {
        i.disp = b.i32() as i32;
    }
}

/// Decodes the instruction at physical address `pa` (which must have at
/// least 15 bytes left in its page and in RAM).
fn decode(bytes: &[u8]) -> Inst {
    let mut i = Inst::EMPTY;
    let mut b = Bytes { b: bytes, p: 0 };
    let mut osz = 4u8;
    let mut op;
    loop {
        op = b.u8();
        match op {
            0x66 => osz = 2,
            0x2e | 0x3e | 0x26 | 0x36 => {}
            0xf0 | 0xf2 | 0xf3 | 0x64 | 0x65 | 0x67 => return i, // rare: full decoder
            0x40..=0x4f => {
                i.rex = op;
                op = b.u8();
                break;
            }
            _ => break,
        }
        if b.p > 4 {
            return i;
        }
    }
    if i.rex & 8 != 0 {
        osz = 8;
    }
    i.sz = osz;
    let kind = match op {
        0x00..=0x3f if op & 7 < 6 => {
            i.sub = op >> 3;
            if op & 1 == 0 {
                i.sz = 1;
            }
            match op & 7 {
                0 | 1 => {
                    modrm(&mut i, &mut b);
                    ALU_RM_R
                }
                2 | 3 => {
                    modrm(&mut i, &mut b);
                    ALU_R_RM
                }
                _ => {
                    i.mem = false;
                    i.rm = 0;
                    i.imm = (b.imm(i.sz) as u64) & mask(i.sz);
                    ALU_RM_IMM
                }
            }
        }
        0x50..=0x57 => {
            i.reg = (op & 7) | ((i.rex & 1) << 3);
            PUSH_R
        }
        0x58..=0x5f => {
            i.reg = (op & 7) | ((i.rex & 1) << 3);
            POP_R
        }
        0x63 => {
            modrm(&mut i, &mut b);
            MOVSXD
        }
        0x68 => {
            i.imm = b.i32() as u64;
            PUSH_IMM
        }
        0x6a => {
            i.imm = b.i8() as u64;
            PUSH_IMM
        }
        0x69 | 0x6b => {
            modrm(&mut i, &mut b);
            i.imm = if op == 0x6b { b.i8() } else { b.imm(osz) } as u64;
            IMUL3
        }
        0x70..=0x7f => {
            i.sub = op & 15;
            i.imm = b.i8() as u64;
            JCC
        }
        0x80 | 0x81 | 0x83 => {
            if op == 0x80 {
                i.sz = 1;
            }
            modrm(&mut i, &mut b);
            i.sub = i.reg & 7;
            let v = if op == 0x81 { b.imm(i.sz) } else { b.i8() };
            i.imm = v as u64 & mask(i.sz);
            ALU_RM_IMM
        }
        0x84 | 0x85 => {
            if op == 0x84 {
                i.sz = 1;
            }
            modrm(&mut i, &mut b);
            TEST_RM_R
        }
        0x88 | 0x89 => {
            if op == 0x88 {
                i.sz = 1;
            }
            modrm(&mut i, &mut b);
            MOV_RM_R
        }
        0x8a | 0x8b => {
            if op == 0x8a {
                i.sz = 1;
            }
            modrm(&mut i, &mut b);
            MOV_R_RM
        }
        0x8d => {
            modrm(&mut i, &mut b);
            if !i.mem {
                return Inst::EMPTY;
            }
            LEA
        }
        0x90 if i.rex & 1 == 0 => NOP,
        0x98 => CDQE,
        0x99 => CDQ,
        0xa8 | 0xa9 => {
            if op == 0xa8 {
                i.sz = 1;
            }
            i.mem = false;
            i.rm = 0;
            i.imm = b.imm(i.sz) as u64 & mask(i.sz);
            TEST_RM_IMM
        }
        0xb0..=0xb7 => {
            i.sz = 1;
            i.reg = (op & 7) | ((i.rex & 1) << 3);
            i.imm = b.u8() as u64;
            MOV_R_IMM
        }
        0xb8..=0xbf => {
            i.reg = (op & 7) | ((i.rex & 1) << 3);
            i.imm = match osz {
                8 => b.u64(),
                4 => b.i32() as u64 & 0xffff_ffff,
                _ => b.i16() as u64 & 0xffff,
            };
            MOV_R_IMM
        }
        0xc0 | 0xc1 | 0xd0..=0xd3 => {
            if op & 1 == 0 {
                i.sz = 1;
            }
            modrm(&mut i, &mut b);
            i.sub = i.reg & 7;
            i.imm = match op {
                0xc0 | 0xc1 => b.u8() as u64,
                0xd0 | 0xd1 => 1,
                _ => 0x100, // count in CL
            };
            SHIFT
        }
        0xc3 => RET,
        0xc6 | 0xc7 => {
            if op == 0xc6 {
                i.sz = 1;
            }
            modrm(&mut i, &mut b);
            if i.reg & 7 != 0 {
                return Inst::EMPTY;
            }
            i.imm = b.imm(i.sz) as u64 & mask(i.sz);
            MOV_RM_IMM
        }
        0xe8 => {
            i.imm = b.i32() as u64;
            CALL
        }
        0xe9 => {
            i.imm = b.i32() as u64;
            JMP
        }
        0xeb => {
            i.imm = b.i8() as u64;
            JMP
        }
        0xf6 | 0xf7 => {
            if op == 0xf6 {
                i.sz = 1;
            }
            modrm(&mut i, &mut b);
            i.sub = i.reg & 7;
            if i.sub <= 1 {
                i.imm = b.imm(i.sz) as u64 & mask(i.sz);
                TEST_RM_IMM
            } else {
                GRP3
            }
        }
        0xfe | 0xff => {
            if op == 0xfe {
                i.sz = 1;
            }
            modrm(&mut i, &mut b);
            i.sub = i.reg & 7;
            match (i.sub, op) {
                (0 | 1, _) => INCDEC,
                (2, 0xff) => CALL_RM,
                (4, 0xff) => JMP_RM,
                (6, 0xff) => PUSH_RM,
                _ => return Inst::EMPTY,
            }
        }
        0x0f => {
            let op2 = b.u8();
            match op2 {
                0x40..=0x4f => {
                    i.sub = op2 & 15;
                    modrm(&mut i, &mut b);
                    CMOV
                }
                0x80..=0x8f => {
                    i.sub = op2 & 15;
                    i.imm = b.i32() as u64;
                    JCC
                }
                0x90..=0x9f => {
                    i.sub = op2 & 15;
                    modrm(&mut i, &mut b);
                    SETCC
                }
                0x1f => {
                    modrm(&mut i, &mut b);
                    NOP
                }
                0xaf => {
                    modrm(&mut i, &mut b);
                    IMUL2
                }
                0xb6 | 0xb7 | 0xbe | 0xbf => {
                    modrm(&mut i, &mut b);
                    i.sub = if op2 & 1 == 0 { 1 } else { 2 };
                    if op2 >= 0xbe { MOVSX } else { MOVZX }
                }
                _ => return Inst::EMPTY,
            }
        }
        _ => return Inst::EMPTY,
    };
    // AH..BH (byte registers 4..7 without REX) go through the full decoder,
    // so the fast path's register access needs no high-byte case.
    if i.rex == 0 {
        let byte_rm = i.sz == 1 || kind == SETCC || ((kind == MOVZX || kind == MOVSX) && i.sub == 1);
        let reg_is_reg = matches!(kind, ALU_RM_R | ALU_R_RM | TEST_RM_R | MOV_RM_R | MOV_R_RM | MOV_R_IMM);
        if (byte_rm && !i.mem && i.rm & 4 != 0 && i.rm < 8) || (i.sz == 1 && reg_is_reg && i.reg & 4 != 0 && i.reg < 8) {
            return Inst::EMPTY;
        }
    }
    i.kind = kind;
    i.len = b.p as u8;
    i.msk = mask(i.sz);
    i
}

impl M {
    #[inline(always)]
    fn ea(&self, i: &Inst) -> u64 {
        let mut a = i.disp as i64 as u64;
        if i.base < 16 {
            a = a.wrapping_add(self.r[i.base as usize]);
        } else if i.base == RIP {
            a = a.wrapping_add(self.rip);
        }
        if i.index < 16 {
            a = a.wrapping_add(self.r[i.index as usize] << i.scale);
        }
        a
    }

    #[inline(always)]
    fn loc(&self, i: &Inst) -> Loc {
        if i.mem { Loc::Mem(self.ea(i)) } else { Loc::Reg(i.rm as usize) }
    }

    /// Register read without the AH..BH case (decode routes those away).
    #[inline(always)]
    fn fgetr(&self, reg: usize, m: u64) -> u64 {
        // SAFETY: reg is a 4-bit field from decode.
        unsafe { *self.r.get_unchecked(reg & 15) & m }
    }

    #[inline(always)]
    /// `m` is the operand mask; a 32-bit write zero-extends, narrower ones merge.
    fn fsetr(&mut self, reg: usize, m: u64, v: u64) {
        // SAFETY: as in fgetr.
        let r = unsafe { self.r.get_unchecked_mut(reg & 15) };
        *r = if m == 0xffff_ffff { v & m } else { (*r & !m) | (v & m) };
    }

    #[inline(always)]
    fn rdi(&mut self, loc: Loc, sz: u8, m: u64) -> R<u64> {
        match loc {
            Loc::Reg(r) => Ok(self.fgetr(r, m)),
            Loc::Mem(a) => self.read_sz(a, sz),
        }
    }

    #[inline(always)]
    fn wri(&mut self, loc: Loc, sz: u8, m: u64, v: u64) -> R<()> {
        match loc {
            Loc::Reg(r) => {
                self.fsetr(r, m, v);
                Ok(())
            }
            Loc::Mem(a) => self.write_sz(a, sz, v),
        }
    }

    /// Cached decode of the instruction at RIP (translating RIP may fault).
    /// Returns a pointer into the cache, valid until the next fetch.
    #[inline(always)]
    pub(crate) fn fetch_inst(&mut self) -> R<*const Inst> {
        let va = self.rip;
        if va >> 12 != self.fetch_vpage {
            let pa = self.translate(va, false)?;
            self.fetch_vpage = va >> 12;
            self.fetch_ppage = pa & !0xfff;
        }
        let pa = self.fetch_ppage | (va & 0xfff);
        let slot = (pa as usize) & (CACHE_SIZE - 1);
        // SAFETY: slot is masked to the cache size.
        let e = unsafe { self.icache.get_unchecked(slot) };
        if e.tag == pa {
            return Ok(e as *const Inst);
        }
        let off = (pa & 0xfff) as usize;
        let mut inst = if off <= 4096 - 16 && (pa as usize) + 16 <= self.ram.len() {
            decode(&self.ram[pa as usize..pa as usize + 16])
        } else {
            Inst::EMPTY
        };
        let page = (pa >> 12) as usize;
        if page < self.code_page.len() {
            inst.tag = pa;
            self.code_page[page] = 1;
        }
        self.icache[slot] = inst;
        Ok(&self.icache[slot] as *const Inst)
    }

    /// Executes a decoded instruction; RIP already points past it.
    #[inline(always)]
    pub(crate) fn exec(&mut self, i: &Inst) -> R<()> {
        let sz = i.sz;
        let m = i.msk;
        match i.kind {
            ALU_RM_R => {
                let loc = self.loc(i);
                let a = self.rdi(loc, sz, m)?;
                let b = self.fgetr(i.reg as usize, m);
                let r = self.alu(i.sub, a, b, sz);
                if i.sub != 7 {
                    self.wri(loc, sz, m, r)?;
                }
            }
            ALU_R_RM => {
                let loc = self.loc(i);
                let b = self.rdi(loc, sz, m)?;
                let a = self.fgetr(i.reg as usize, m);
                let r = self.alu(i.sub, a, b, sz);
                if i.sub != 7 {
                    self.fsetr(i.reg as usize, m, r);
                }
            }
            ALU_RM_IMM => {
                let loc = self.loc(i);
                let a = self.rdi(loc, sz, m)?;
                let r = self.alu(i.sub, a, i.imm, sz);
                if i.sub != 7 {
                    self.wri(loc, sz, m, r)?;
                }
            }
            PUSH_R => {
                let v = self.r[i.reg as usize];
                self.push(v)?;
            }
            POP_R => {
                let v = self.pop()?;
                self.r[i.reg as usize] = v;
            }
            PUSH_IMM => self.push(i.imm)?,
            MOVSXD => {
                let loc = self.loc(i);
                let v = self.rdi(loc, 4, mask(4))?;
                let v = if sz == 8 { v as i32 as i64 as u64 } else { v };
                self.fsetr(i.reg as usize, m, v);
            }
            IMUL3 => {
                let loc = self.loc(i);
                let a = self.rdi(loc, sz, m)?;
                let r = self.imul2(a, i.imm, sz);
                self.fsetr(i.reg as usize, m, r);
            }
            JCC => {
                if self.cond(i.sub) {
                    self.rip = self.rip.wrapping_add(i.imm);
                }
            }
            TEST_RM_R => {
                let loc = self.loc(i);
                let a = self.rdi(loc, sz, m)?;
                let b = self.fgetr(i.reg as usize, m);
                self.alu(4, a, b, sz);
            }
            TEST_RM_IMM => {
                let loc = self.loc(i);
                let a = self.rdi(loc, sz, m)?;
                self.alu(4, a, i.imm, sz);
            }
            MOV_RM_R => {
                let loc = self.loc(i);
                let v = self.fgetr(i.reg as usize, m);
                self.wri(loc, sz, m, v)?;
            }
            MOV_R_RM => {
                let loc = self.loc(i);
                let v = self.rdi(loc, sz, m)?;
                self.fsetr(i.reg as usize, m, v);
            }
            LEA => {
                let a = self.ea(i);
                self.fsetr(i.reg as usize, m, a);
            }
            NOP => {}
            CDQE => {
                let v = match sz {
                    2 => self.r[0] as i8 as i64 as u64,
                    4 => self.r[0] as i16 as i64 as u64,
                    _ => self.r[0] as i32 as i64 as u64,
                };
                self.fsetr(0, m, v);
            }
            CDQ => {
                let neg = self.fgetr(0, m) & sbit(sz) != 0;
                self.fsetr(2, m, if neg { u64::MAX } else { 0 });
            }
            MOV_R_IMM => self.fsetr(i.reg as usize, m, i.imm),
            SHIFT => {
                let loc = self.loc(i);
                let v = self.rdi(loc, sz, m)?;
                let cnt = if i.imm == 0x100 { self.r[1] & 0xff } else { i.imm };
                let r = self.shift(i.sub, v, cnt, sz);
                self.wri(loc, sz, m, r)?;
            }
            RET => self.rip = self.pop()?,
            MOV_RM_IMM => {
                let loc = self.loc(i);
                self.wri(loc, sz, m, i.imm)?;
            }
            CALL => {
                let ret = self.rip;
                self.push(ret)?;
                self.rip = ret.wrapping_add(i.imm);
            }
            JMP => self.rip = self.rip.wrapping_add(i.imm),
            GRP3 => {
                let loc = self.loc(i);
                let v = self.rdi(loc, sz, m)?;
                let d = D { rex: i.rex, osz: sz, rep: 0, seg: 0, a32: false };
                self.group3(i.sub, &d, loc, v, sz)?;
            }
            INCDEC => {
                let loc = self.loc(i);
                let v = self.rdi(loc, sz, m)?;
                let c = self.get_cf();
                let r = if i.sub == 0 { v.wrapping_add(1) } else { v.wrapping_sub(1) } & m;
                self.lcf = c;
                self.set_lazy(if i.sub == 0 { LOP_INC } else { LOP_DEC }, sz, v, 1, r);
                self.wri(loc, sz, m, r)?;
            }
            CALL_RM => {
                let loc = self.loc(i);
                let target = self.rdi(loc, 8, mask(8))?;
                let ret = self.rip;
                self.push(ret)?;
                self.rip = target;
            }
            JMP_RM => {
                let loc = self.loc(i);
                self.rip = self.rdi(loc, 8, mask(8))?;
            }
            PUSH_RM => {
                let loc = self.loc(i);
                let v = self.rdi(loc, 8, mask(8))?;
                self.push(v)?;
            }
            CMOV => {
                let loc = self.loc(i);
                let v = self.rdi(loc, sz, m)?;
                if self.cond(i.sub) {
                    self.fsetr(i.reg as usize, m, v);
                } else if sz == 4 {
                    self.r[i.reg as usize] &= 0xffff_ffff;
                }
            }
            SETCC => {
                let loc = self.loc(i);
                let v = self.cond(i.sub) as u64;
                self.wri(loc, 1, 0xff, v)?;
            }
            IMUL2 => {
                let loc = self.loc(i);
                let b = self.rdi(loc, sz, m)?;
                let a = self.fgetr(i.reg as usize, m);
                let r = self.imul2(a, b, sz);
                self.fsetr(i.reg as usize, m, r);
            }
            MOVZX | MOVSX => {
                let loc = self.loc(i);
                let v = self.rdi(loc, i.sub, mask(i.sub))?;
                let v = if i.kind == MOVSX { sext(v, i.sub) as u64 & m } else { v };
                self.fsetr(i.reg as usize, m, v);
            }
            _ => unreachable!("slow instructions go through step()"),
        }
        Ok(())
    }

    /// Runs one instruction, through the cache when possible.
    #[inline(always)]
    /// Returns true when the instruction took the full decoder (and so may
    /// have changed IF, halted, done port I/O or powered off).
    pub fn step_cached(&mut self) -> R<bool> {
        let start = self.rip;
        // SAFETY: the entry stays valid while it runs: exec never touches
        // the cache (invalidation only clears tags of other fetches).
        let i = unsafe { &*self.fetch_inst()? };
        if i.kind == SLOW {
            if start >> 12 == TRAP_BASE >> 12 {
                self.uefi_call(); // firmware service (never cached: outside RAM)
                return Ok(true);
            }
            return self.step().map(|_| true);
        }
        self.rip = start.wrapping_add(i.len as u64);
        self.exec(i).map(|_| false)
    }
}
