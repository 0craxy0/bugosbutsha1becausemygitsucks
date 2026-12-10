//! Integer calculator: `calc 2+3*(4-1)`, or one expression per input line
//! until Ctrl+D. Supports + - * / % and parentheses.

#![no_std]
#![no_main]

use baros::{entry, println};

entry!(main);

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

type R = Result<i64, &'static str>;

impl Parser<'_> {
    fn peek(&mut self) -> Option<u8> {
        while self.s.get(self.i).is_some_and(|b| b.is_ascii_whitespace()) {
            self.i += 1;
        }
        self.s.get(self.i).copied()
    }

    fn expr(&mut self) -> R {
        let mut v = self.term()?;
        while let Some(op @ (b'+' | b'-')) = self.peek() {
            self.i += 1;
            let r = self.term()?;
            v = if op == b'+' { v.checked_add(r) } else { v.checked_sub(r) }.ok_or("overflow")?;
        }
        Ok(v)
    }

    fn term(&mut self) -> R {
        let mut v = self.factor()?;
        while let Some(op @ (b'*' | b'/' | b'%')) = self.peek() {
            self.i += 1;
            let r = self.factor()?;
            v = match op {
                b'*' => v.checked_mul(r).ok_or("overflow")?,
                _ if r == 0 => return Err("division by zero"),
                b'/' => v.checked_div(r).ok_or("overflow")?,
                _ => v.checked_rem(r).ok_or("overflow")?,
            };
        }
        Ok(v)
    }

    fn factor(&mut self) -> R {
        match self.peek() {
            Some(b'-') => {
                self.i += 1;
                self.factor()?.checked_neg().ok_or("overflow")
            }
            Some(b'(') => {
                self.i += 1;
                let v = self.expr()?;
                if self.peek() != Some(b')') {
                    return Err("missing )");
                }
                self.i += 1;
                Ok(v)
            }
            Some(b'0'..=b'9') => {
                let mut v: i64 = 0;
                while let Some(d @ b'0'..=b'9') = self.s.get(self.i).copied() {
                    v = v.checked_mul(10).and_then(|v| v.checked_add((d - b'0') as i64)).ok_or("overflow")?;
                    self.i += 1;
                }
                Ok(v)
            }
            _ => Err("expected a number"),
        }
    }
}

fn eval(line: &[u8]) -> R {
    let mut p = Parser { s: line, i: 0 };
    let v = p.expr()?;
    if p.peek().is_some() { Err("unexpected character") } else { Ok(v) }
}

fn show(line: &[u8]) {
    if line.iter().all(|b| b.is_ascii_whitespace()) {
        return;
    }
    match eval(line) {
        Ok(v) => println!("{v}"),
        Err(e) => println!("calc: {e}"),
    }
}

fn main() {
    let args = baros::args();
    if !args.trim().is_empty() {
        show(args.as_bytes());
        return;
    }
    println!("calc: type an expression, Ctrl+D to quit");
    let mut buf = [0u8; 512];
    let mut len = 0;
    loop {
        let n = baros::read(&mut buf[len..]);
        len += n;
        while let Some(i) = buf[..len].iter().position(|&b| b == b'\n') {
            show(&buf[..i]);
            buf.copy_within(i + 1..len, 0);
            len -= i + 1;
        }
        if n == 0 || len == buf.len() {
            show(&buf[..len]);
            if n == 0 {
                return;
            }
            len = 0;
        }
    }
}
