//! Boots baros.efi without a browser, for testing the emulator:
//!   headless <baros.efi> <out.ppm> [seconds] [script]
//! Runs `seconds` of guest time as fast as possible (timer ticks follow
//! emulated time, 50M instructions a second), prints the serial log and
//! writes the last frame. `script` is a list of `time:action` items:
//! `2.5:type:hello\n`, `3:key:1c`, `4:move:100,50`, `4.5:click`.

use baremu::machine::{M, Power};
use std::time::Instant;

const IPS: f64 = 50_000_000.0;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let efi = std::fs::read(&args[1]).expect("read efi");
    let out = &args[2];
    let secs: f64 = args.get(3).map_or(5.0, |s| s.parse().unwrap());
    let script = args.get(4).map(|p| std::fs::read_to_string(p).expect("script")).unwrap_or_default();
    let (w, h) = (1024, 768);
    let mut m = M::new(256, w, h);
    m.boot(&efi).expect("boot");
    let mut events: Vec<(f64, String)> = script
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (t, a) = l.split_once(':').unwrap();
            (t.parse().unwrap(), a.to_string())
        })
        .collect();
    events.reverse();
    let wall = Instant::now();
    let mut now_ms = 0.0f64;
    let mut printed = 0;
    while now_ms < secs * 1000.0 && m.power == Power::On {
        while events.last().is_some_and(|e| e.0 * 1000.0 <= now_ms) {
            let (_, a) = events.pop().unwrap();
            act(&mut m, &a);
        }
        let ran = m.run(100_000, now_ms);
        if m.halted {
            now_ms += m.ms_to_tick(now_ms).max(0.01);
        } else {
            now_ms += ran as f64 / IPS * 1000.0;
        }
        if m.serial.len() > printed {
            print!("{}", String::from_utf8_lossy(&m.serial[printed..]));
            printed = m.serial.len();
        }
    }
    println!(
        "\n[headless] power {:?}, {} M instructions, {:.1}s guest, {:.2}s wall, {:.0} MIPS",
        m.power,
        m.insns / 1_000_000,
        now_ms / 1000.0,
        wall.elapsed().as_secs_f64(),
        m.insns as f64 / wall.elapsed().as_secs_f64() / 1e6
    );
    #[cfg(feature = "stats")]
    {
        // SAFETY: single threaded.
        let st = unsafe { baremu::cpu::STATS };
        let total: u64 = st.iter().sum();
        let mut v: Vec<(usize, u64)> = st.iter().copied().enumerate().filter(|e| e.1 > 0).collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1));
        for (op, n) in v.iter().take(45) {
            println!("op {:>5} {:5.2}%", if *op >= 0x100 { format!("0f{:02x}", op & 0xff) } else { format!("{op:02x}") }, *n as f64 * 100.0 / total as f64);
        }
    }
    if std::env::var("EMU_DEBUG").is_ok() {
        let mut hist = std::collections::HashMap::new();
        for _ in 0..2000 {
            m.run(997, now_ms);
            *hist.entry(m.rip).or_insert(0) += 1;
        }
        let mut v: Vec<_> = hist.into_iter().collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1));
        for (rip, n) in v.iter().take(12) {
            println!("rip {rip:#x} x{n}");
        }
        println!("regs {:x?} halted {} if {}", m.r, m.halted, m.fl & 0x200 != 0);
    }
    m.fb_dirty = true;
    m.update_screen();
    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    for px in m.screen.as_chunks::<4>().0 {
        ppm.extend_from_slice(&px[..3]);
    }
    std::fs::write(out, ppm).unwrap();
}

fn act(m: &mut M, a: &str) {
    let (kind, arg) = a.split_once(':').unwrap_or((a, ""));
    match kind {
        "type" => {
            for c in arg.replace("\\n", "\n").chars() {
                let (code, shift) = scancode(c);
                if shift {
                    m.key(0x2a);
                }
                m.key(code);
                m.key(code | 0x80);
                if shift {
                    m.key(0xaa);
                }
            }
        }
        "key" => {
            for b in arg.split(',') {
                m.key(u8::from_str_radix(b, 16).unwrap());
            }
        }
        "move" => {
            let (x, y) = arg.split_once(',').unwrap();
            m.mouse(x.parse().unwrap(), y.parse().unwrap(), 0, 0);
        }
        "click" => {
            m.mouse(0, 0, 0, 1);
            m.mouse(0, 0, 0, 0);
        }
        "wheel" => m.mouse(0, 0, arg.parse().unwrap(), 0),
        _ => panic!("unknown action {a}"),
    }
}

fn scancode(c: char) -> (u8, bool) {
    const ROWS: [(&str, &str, u8); 4] = [
        ("1234567890-=", "!@#$%^&*()_+", 0x02),
        ("qwertyuiop[]", "QWERTYUIOP{}", 0x10),
        ("asdfghjkl;'`", "ASDFGHJKL:\"~", 0x1e),
        ("zxcvbnm,./", "ZXCVBNM<>?", 0x2c),
    ];
    match c {
        '\n' => return (0x1c, false),
        ' ' => return (0x39, false),
        '\\' => return (0x2b, false),
        '|' => return (0x2b, true),
        _ => {}
    }
    for (plain, shifted, base) in ROWS {
        if let Some(i) = plain.find(c) {
            return (base + i as u8, false);
        }
        if let Some(i) = shifted.find(c) {
            return (base + i as u8, true);
        }
    }
    panic!("no scancode for {c:?}")
}
