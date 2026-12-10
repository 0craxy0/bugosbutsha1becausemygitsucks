//! Differential test: runs every instruction found in the given binaries
//! (objdump text) both on the host CPU and in the emulator, with random
//! register values, and reports the ones whose results differ.
//!   objdump -d -M intel baros.efi > dis.txt; difftest dis.txt [trials]
//! Host must be x86-64 Linux.

#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn main() {
    eprintln!("difftest needs an x86-64 Linux host");
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn main() {
    imp::main();
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
#[allow(clippy::needless_range_loop)]
mod imp {
    use baremu::machine::M;
    use std::arch::{asm, global_asm};
    use std::collections::{BTreeMap, HashSet};
    use std::io::Write;

    global_asm!(
        r#"
        .global difftest_run
        difftest_run:
            push rbx
            push rbp
            push r12
            push r13
            push r14
            push r15
            push rdi
            mov [rip + difftest_code], rsi
            push qword ptr [rdi + 128]
            popfq
            mov rax, [rdi + 0]
            mov rcx, [rdi + 8]
            mov rdx, [rdi + 16]
            mov rbx, [rdi + 24]
            mov rbp, [rdi + 40]
            mov rsi, [rdi + 48]
            mov r8, [rdi + 64]
            mov r9, [rdi + 72]
            mov r10, [rdi + 80]
            mov r11, [rdi + 88]
            mov r12, [rdi + 96]
            mov r13, [rdi + 104]
            mov r14, [rdi + 112]
            mov r15, [rdi + 120]
            mov rdi, [rdi + 56]
            call [rip + difftest_code]
            pushfq
            push rdi
            mov rdi, [rsp + 16]
            mov [rdi + 0], rax
            mov [rdi + 8], rcx
            mov [rdi + 16], rdx
            mov [rdi + 24], rbx
            mov [rdi + 40], rbp
            mov [rdi + 48], rsi
            mov [rdi + 64], r8
            mov [rdi + 72], r9
            mov [rdi + 80], r10
            mov [rdi + 88], r11
            mov [rdi + 96], r12
            mov [rdi + 104], r13
            mov [rdi + 112], r14
            mov [rdi + 120], r15
            pop rax
            mov [rdi + 56], rax
            pop rax
            mov [rdi + 128], rax
            add rsp, 8
            pop r15
            pop r14
            pop r13
            pop r12
            pop rbp
            pop rbx
            ret
        .data
        difftest_code: .quad 0
        .text
        "#
    );

    unsafe extern "C" {
        fn difftest_run(state: *mut [u64; 17], code: *const u8);
    }

    fn mmap(len: usize, exec: bool) -> *mut u8 {
        let prot: u64 = 3 | if exec { 4 } else { 0 };
        let ret: i64;
        // SAFETY: anonymous private mapping via the raw mmap syscall.
        unsafe {
            asm!("syscall", inlateout("rax") 9i64 => ret, in("rdi") 0u64, in("rsi") len as u64, in("rdx") prot,
                 in("r10") 0x22u64, in("r8") -1i64 as u64, in("r9") 0u64, lateout("rcx") _, lateout("r11") _);
        }
        assert!(ret > 0, "mmap failed");
        ret as *mut u8
    }

    const BUF_PAGES: u64 = 4;
    const BUF_PA: u64 = 0x40_0000;
    const CODE_PA: u64 = 0x30_0000;
    const PT_PA: u64 = 0x10_0000;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    fn map(m: &mut M, next_pt: &mut u64, va: u64, pa: u64) {
        let mut table = PT_PA;
        for level in (1..4).rev() {
            let idx = (va >> (12 + 9 * level)) & 511;
            let e = m.pread::<8>(table + idx * 8);
            table = if e & 1 != 0 {
                e & !0xfff
            } else {
                *next_pt += 4096;
                m.pwrite::<8>(table + idx * 8, *next_pt | 7);
                *next_pt
            };
        }
        m.pwrite::<8>(table + ((va >> 12) & 511) * 8, pa | 7);
    }

    fn undefined_flags(mn: &str, ins: &str) -> u64 {
        const CF: u64 = 1;
        const PF: u64 = 4;
        const ZF: u64 = 0x40;
        const SF: u64 = 0x80;
        const OF: u64 = 0x800;
        match mn {
            "mul" | "imul" => SF | ZF | PF,
            "div" | "idiv" => CF | PF | ZF | SF | OF,
            "shl" | "shr" | "sar" | "sal" | "shld" | "shrd" => {
                if ins.ends_with(",0x1") || ins.ends_with(",1") { 0 } else { OF }
            }
            "rol" | "ror" | "rcl" | "rcr" => {
                if ins.ends_with(",0x1") || ins.ends_with(",1") { 0 } else { OF }
            }
            "bsf" | "bsr" => CF | OF | SF | PF,
            "tzcnt" | "lzcnt" => OF | SF | PF,
            "bt" | "bts" | "btr" | "btc" => OF | SF | PF | ZF,
            _ => 0,
        }
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().collect();
        let trials: usize = args.get(2).map_or(40, |s| s.parse().unwrap());
        let text = std::fs::read_to_string(&args[1]).unwrap();
        let skip = [
            "j", "call", "ret", "loop", "int", "iret", "hlt", "ud2", "syscall", "in", "out", "cli", "sti", "lgdt",
            "lidt", "ltr", "rdmsr", "wrmsr", "invlpg", "cpuid", "rdtsc", "push", "pop", "leave", "enter", "pushf",
            "popf", "std", "cld", "pause", "lock", "data16", "rex.W", "rex.WB", "cs", "nop", "(bad)", "rep",
            "repz", "repnz", "fs",
        ];
        let mut seen = HashSet::new();
        let mut cases: Vec<(Vec<u8>, String)> = Vec::new();
        for line in text.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 3 {
                continue;
            }
            let bytes: Vec<u8> =
                parts[1].split_whitespace().filter_map(|b| u8::from_str_radix(b, 16).ok()).collect();
            let ins = parts[2].trim().to_string();
            let mn = ins.split_whitespace().next().unwrap_or("").to_string();
            if bytes.is_empty()
                || skip.iter().any(|s| mn == *s || (*s == "j" && mn.starts_with('j')))
                || ins.contains("rip")
                || ins.contains("sp")
                || ins.contains("cr")
                || ins.contains("fs:")
                || ins.contains("gs:")
                || ["ds,", "es,", "ss,", "fs,", "gs,", ",ds", ",es", ",ss", ",fs", ",gs", ",cs"].iter().any(|p| ins.contains(p))
                || mn.starts_with("rep")
            {
                continue;
            }
            if seen.insert(bytes.clone()) {
                cases.push((bytes, ins));
            }
        }
        eprintln!("{} distinct instructions", cases.len());

        let code = mmap(4096, true);
        let buf = mmap((BUF_PAGES * 4096) as usize, false);
        let (code_va, buf_va) = (code as u64, buf as u64);
        let mut m = M::new(64, 800, 600);
        let mut next_pt = PT_PA;
        for k in 0..BUF_PAGES {
            map(&mut m, &mut next_pt, buf_va + k * 4096, BUF_PA + k * 4096);
        }
        map(&mut m, &mut next_pt, code_va, CODE_PA);
        m.cr3 = PT_PA;
        m.flush_tlb();

        let trace = std::env::var("DT_TRACE").is_ok();
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut fails: BTreeMap<String, (usize, String)> = BTreeMap::new();
        let (mut ran, mut skipped) = (0, 0);
        for (bytes, ins) in &cases {
            let mn = ins.split_whitespace().next().unwrap();
            let mask = 0x8d5 & !undefined_flags(mn, ins);
            for t in 0..trials {
                let mut st = [0u64; 17];
                for (i, r) in st.iter_mut().enumerate().take(16) {
                    let pick = rng.next() % 4;
                    *r = match pick {
                        0 => buf_va + 4096 + rng.next() % 4096,
                        1 => rng.next() % 64,
                        2 => rng.next(),
                        _ => (rng.next() as i8) as i64 as u64,
                    };
                    if i == 4 {
                        *r = 0;
                    }
                }
                st[16] = 0x202 | (rng.next() & 0x8d5);
                let mut mem = vec![0u8; (BUF_PAGES * 4096) as usize];
                for b in mem.iter_mut() {
                    *b = rng.next() as u8;
                }
                // emulator
                for (k, b) in bytes.iter().enumerate() {
                    m.pwrite::<1>(CODE_PA + k as u64, *b as u64);
                }
                m.pwrite::<1>(CODE_PA + bytes.len() as u64, 0xc3);
                for (k, b) in mem.iter().enumerate() {
                    m.pwrite::<1>(BUF_PA + k as u64, *b as u64);
                }
                m.r.copy_from_slice(&st[..16]);
                m.r[4] = 0x7000_0000; // unmapped: stack use faults
                m.set_rflags(st[16]);
                m.rip = code_va;
                m.flush_tlb();
                if m.step_cached().is_err() {
                    skipped += 1;
                    continue;
                }
                if let Some(cc) = m.cond_check() {
                    let e = fails.entry(format!("CONDITION {cc:x} after {ins}")).or_insert((0, String::new()));
                    e.0 += 1;
                }
                if m.rip != code_va + bytes.len() as u64 {
                    skipped += 1;
                    continue;
                }
                // native
                // SAFETY: code page is RWX and ours; the instruction touches only
                // the buffer (the emulator just ran it without faulting).
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), code, bytes.len());
                    *code.add(bytes.len()) = 0xc3;
                    std::ptr::copy_nonoverlapping(mem.as_ptr(), buf, mem.len());
                }
                let mut nat = st;
                if trace {
                    eprintln!("{ins} {:x?}", &st[..16]);
                    std::io::stderr().flush().ok();
                }
                // SAFETY: see above.
                unsafe { difftest_run(&mut nat, code) };
                ran += 1;
                let mut diffs = Vec::new();
                for i in 0..16 {
                    if i != 4 && nat[i] != m.r[i] {
                        diffs.push(format!("r{i}: native {:#x} emu {:#x}", nat[i], m.r[i]));
                    }
                }
                let ef = m.rflags();
                if (nat[16] ^ ef) & mask != 0 {
                    diffs.push(format!("flags: native {:#x} emu {:#x} (mask {:#x})", nat[16] & mask, ef & mask, mask));
                }
                for k in 0..mem.len() {
                    let nb = unsafe { *buf.add(k) };
                    let eb = m.pread::<1>(BUF_PA + k as u64) as u8;
                    if nb != eb {
                        diffs.push(format!("mem +{k:#x}: native {nb:#x} emu {eb:#x}"));
                        break;
                    }
                }
                if !diffs.is_empty() {
                    let key = format!("{ins}  [{}]", bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" "));
                    let e = fails.entry(key).or_insert((0, String::new()));
                    if e.0 == 0 {
                        e.1 = format!(
                            "in: {:x?} fl {:#x}\n    {}",
                            &st[..16],
                            st[16],
                            diffs.join("; ")
                        );
                    }
                    e.0 += 1;
                }
                let _ = t;
            }
        }
        for (k, (n, detail)) in &fails {
            println!("FAIL x{n}: {k}\n    {detail}");
        }
        println!("{} instructions, {ran} runs, {skipped} skipped, {} failing", cases.len(), fails.len());
    }
}
