//! Prints the lines that contain a text: `grep TEXT [FILE...]`, or reads its
//! input (`help | grep file`). Exits with 1 if nothing matched.

#![no_std]
#![no_main]

use baros::{entry, println};

entry!(main);

static mut BUF: [u8; 1 << 20] = [0; 1 << 20]; // the largest RAM-disk file

fn contains(line: &[u8], pat: &[u8]) -> bool {
    pat.is_empty() || line.windows(pat.len()).any(|w| w == pat)
}

fn main() {
    // SAFETY: single-threaded; the only reference to BUF.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
    let args = baros::args().trim();
    let (pat, files) = args.split_once(' ').map_or((args, ""), |(p, f)| (p, f.trim()));
    if pat.is_empty() {
        println!("usage: grep TEXT [FILE...]");
        baros::exit(2);
    }
    let pat = pat.as_bytes();
    let mut found = false;
    let mut show = |line: &[u8], prefix: &str| {
        if contains(line, pat) {
            found = true;
            baros::write(prefix.as_bytes());
            baros::write(line);
            baros::write(b"\n");
        }
    };
    if files.is_empty() {
        // Stream the input line by line; a line longer than the buffer is split.
        let mut len = 0;
        loop {
            let n = baros::read(&mut buf[len..]);
            len += n;
            let mut start = 0;
            while let Some(i) = buf[start..len].iter().position(|&b| b == b'\n') {
                show(&buf[start..start + i], "");
                start += i + 1;
            }
            if n == 0 {
                if start < len {
                    show(&buf[start..len], "");
                }
                break;
            }
            if start == 0 && len == buf.len() {
                show(&buf[..len], ""); // a full buffer with no newline: treat it as a line
                len = 0;
                continue;
            }
            buf.copy_within(start..len, 0);
            len -= start;
        }
    } else {
        let many = files.split_whitespace().nth(1).is_some();
        for name in files.split_whitespace() {
            let Some(size) = baros::read_file(name, buf) else {
                println!("grep: no file '{name}'");
                continue;
            };
            let data = &buf[..size.min(buf.len())];
            let mut prefix = [0u8; 40];
            let p = if many { name.len().min(38) } else { 0 };
            prefix[..p].copy_from_slice(&name.as_bytes()[..p]);
            if many {
                prefix[p] = b':';
            }
            let prefix = core::str::from_utf8(&prefix[..p + many as usize]).unwrap_or("");
            for line in data.split(|&b| b == b'\n') {
                show(line, prefix);
            }
        }
    }
    if !found {
        baros::exit(1);
    }
}
