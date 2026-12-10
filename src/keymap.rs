//! PS/2 input decoding: keyboard scancodes (set 1, as the i8042 translates
//! them, US layout) and 3-byte mouse packets. Pure logic, no port I/O, so
//! tools/preview can test it on the host.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Char(u8),
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Delete,
    PageUp,
    PageDown,
    Home,
    End,
    F(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct KeyEvent {
    pub key: Key,
    pub ctrl: bool,
    pub alt: bool,
}

/// Set-1 make codes 0x00..0x3a -> (plain, shifted). 0 = not a character.
const MAP: [(u8, u8); 0x3a] = [
    (0, 0), (0, 0), (b'1', b'!'), (b'2', b'@'), (b'3', b'#'), (b'4', b'$'), (b'5', b'%'), (b'6', b'^'),
    (b'7', b'&'), (b'8', b'*'), (b'9', b'('), (b'0', b')'), (b'-', b'_'), (b'=', b'+'), (0, 0), (0, 0),
    (b'q', b'Q'), (b'w', b'W'), (b'e', b'E'), (b'r', b'R'), (b't', b'T'), (b'y', b'Y'), (b'u', b'U'), (b'i', b'I'),
    (b'o', b'O'), (b'p', b'P'), (b'[', b'{'), (b']', b'}'), (0, 0), (0, 0), (b'a', b'A'), (b's', b'S'),
    (b'd', b'D'), (b'f', b'F'), (b'g', b'G'), (b'h', b'H'), (b'j', b'J'), (b'k', b'K'), (b'l', b'L'), (b';', b':'),
    (b'\'', b'"'), (b'`', b'~'), (0, 0), (b'\\', b'|'), (b'z', b'Z'), (b'x', b'X'), (b'c', b'C'), (b'v', b'V'),
    (b'b', b'B'), (b'n', b'N'), (b'm', b'M'), (b',', b'<'), (b'.', b'>'), (b'/', b'?'), (0, 0), (b'*', b'*'),
    (0, 0), (b' ', b' '),
];

#[derive(Default)]
pub struct Keyboard {
    shift_l: bool,
    shift_r: bool,
    ctrl: bool,
    alt: bool,
    caps: bool,
    extended: bool,
}

impl Keyboard {
    /// Feeds one scancode byte; returns a key press when one completes.
    pub fn feed(&mut self, byte: u8) -> Option<KeyEvent> {
        if byte == 0xe0 {
            self.extended = true;
            return None;
        }
        let extended = core::mem::take(&mut self.extended);
        let release = byte & 0x80 != 0;
        let code = byte & 0x7f;
        match (extended, code) {
            (false, 0x2a) => self.shift_l = !release,
            (false, 0x36) => self.shift_r = !release,
            (_, 0x1d) => self.ctrl = !release,
            (_, 0x38) => self.alt = !release,
            (false, 0x3a) if !release => self.caps = !self.caps,
            _ if release => {}
            _ => return self.press(extended, code).map(|key| KeyEvent { key, ctrl: self.ctrl, alt: self.alt }),
        }
        None
    }

    fn press(&self, extended: bool, code: u8) -> Option<Key> {
        let key = match (extended, code) {
            (true, 0x48) => Key::Up,
            (true, 0x50) => Key::Down,
            (true, 0x4b) => Key::Left,
            (true, 0x4d) => Key::Right,
            (true, 0x53) => Key::Delete,
            (true, 0x49) => Key::PageUp,
            (true, 0x51) => Key::PageDown,
            (true, 0x47) => Key::Home,
            (true, 0x4f) => Key::End,
            (true, 0x1c) | (false, 0x1c) => Key::Enter,
            (true, 0x35) => Key::Char(b'/'),
            (true, _) => return None,
            (false, 0x01) => Key::Escape,
            (false, 0x0e) => Key::Backspace,
            (false, 0x0f) => Key::Tab,
            (false, 0x3b..=0x44) => Key::F(code - 0x3a),
            (false, 0x57) => Key::F(11),
            (false, 0x58) => Key::F(12),
            (false, c) => {
                let &(plain, shifted) = MAP.get(c as usize)?;
                if plain == 0 {
                    return None;
                }
                let shift = self.shift_l || self.shift_r;
                let upper = if plain.is_ascii_alphabetic() { shift ^ self.caps } else { shift };
                Key::Char(if upper { shifted } else { plain })
            }
        };
        Some(key)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MouseEvent {
    pub dx: i32,
    /// Screen direction: positive is down.
    pub dy: i32,
    pub left: bool,
    pub right: bool,
    /// Wheel clicks; positive is towards the user (scroll down).
    pub wheel: i32,
}

#[derive(Default)]
pub struct Mouse {
    packet: [u8; 4],
    len: usize,
    /// IntelliMouse mode: packets have a fourth byte for the wheel.
    wheel: bool,
}

impl Mouse {
    pub fn new(wheel: bool) -> Self {
        Self { wheel, ..Default::default() }
    }

    /// Feeds one byte from the aux port; returns a decoded packet when complete.
    pub fn feed(&mut self, byte: u8) -> Option<MouseEvent> {
        // Byte 0 always has bit 3 set; resynchronise if a byte was lost.
        if self.len == 0 && byte & 0x08 == 0 {
            return None;
        }
        self.packet[self.len] = byte;
        self.len += 1;
        if self.len < 3 + self.wheel as usize {
            return None;
        }
        self.len = 0;
        let [b0, b1, b2, b3] = self.packet;
        if b0 & 0xc0 != 0 {
            return None; // overflow: the deltas are meaningless
        }
        let dx = b1 as i32 - ((b0 as i32) << 4 & 0x100);
        let dy = b2 as i32 - ((b0 as i32) << 3 & 0x100);
        let wheel = if self.wheel { ((b3 << 4) as i8 >> 4) as i32 } else { 0 };
        Some(MouseEvent { dx, dy: -dy, left: b0 & 1 != 0, right: b0 & 2 != 0, wheel })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(bytes: &[u8]) -> Vec<KeyEvent> {
        let mut kb = Keyboard::default();
        bytes.iter().filter_map(|&b| kb.feed(b)).collect()
    }

    #[test]
    fn letters_shift_caps_and_ctrl() {
        let k = keys(&[0x23, 0xa3, 0x2a, 0x23, 0xa3, 0xaa, 0x3a, 0xba, 0x23, 0x02]);
        let chars: Vec<Key> = k.iter().map(|e| e.key).collect();
        assert_eq!(chars, [Key::Char(b'h'), Key::Char(b'H'), Key::Char(b'H'), Key::Char(b'1')]);
        let c = keys(&[0x1d, 0x2e, 0xae, 0x9d]);
        assert_eq!(c, [KeyEvent { key: Key::Char(b'c'), ctrl: true, alt: false }]);
    }

    #[test]
    fn extended_keys_and_function_keys() {
        let k: Vec<Key> = keys(&[0xe0, 0x48, 0xe0, 0xc8, 0x3b, 0x3d, 0x1c, 0x0e]).iter().map(|e| e.key).collect();
        assert_eq!(k, [Key::Up, Key::F(1), Key::F(3), Key::Enter, Key::Backspace]);
        let alt_f4 = keys(&[0x38, 0x3e]);
        assert_eq!(alt_f4, [KeyEvent { key: Key::F(4), ctrl: false, alt: true }]);
    }

    #[test]
    fn mouse_packets_sign_extend_and_resync() {
        let mut m = Mouse::default();
        // A stray byte without bit 3 is skipped, then dx=-1, dy=+2 (up), left button.
        let out: Vec<_> = [0x00, 0x19, 0xff, 0x02].iter().filter_map(|&b| m.feed(b)).collect();
        assert_eq!(out, [MouseEvent { dx: -1, dy: -2, left: true, right: false, wheel: 0 }]);
    }

    #[test]
    fn wheel_packets_have_four_bytes() {
        let mut m = Mouse::new(true);
        let out: Vec<_> = [0x08, 0, 0, 0x0f, 0x08, 0, 0, 0x01].iter().filter_map(|&b| m.feed(b)).collect();
        assert_eq!(out.iter().map(|e| e.wheel).collect::<Vec<_>>(), [-1, 1]);
    }
}
