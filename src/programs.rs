//! User programs bundled into the boot image (built from `user/` by build.rs).
//! BarOS has no disk driver yet, so this table is its read-only program store.

pub struct Program {
    pub name: &'static str,
    pub about: &'static str,
    pub elf: &'static [u8],
}

macro_rules! program {
    ($name:literal, $about:literal) => {
        Program { name: $name, about: $about, elf: include_bytes!(concat!(env!("OUT_DIR"), "/", $name)) }
    };
}

pub static PROGRAMS: [Program; 12] = [
    program!("hello", "says hello from user space"),
    program!("primes", "counts primes until Ctrl+C (CPU-heavy)"),
    program!("ask", "asks your name"),
    program!("countdown", "counts down with sleep"),
    program!("crash", "touches kernel memory and gets stopped"),
    program!("yes", "prints lines as fast as it can until Ctrl+C"),
    program!("wc", "counts lines, words and bytes: wc [FILE...]"),
    program!("grep", "prints lines containing a text: grep TEXT [FILE...]"),
    program!("calc", "integer calculator: calc 2+3*4, or one per line"),
    program!("life", "Game of Life in its own window"),
    program!("eel", "arcade game: steer an eel with the arrow keys"),
    program!("paint", "draw with the mouse; saves paint.ppm"),
];

pub fn find(name: &str) -> Option<&'static Program> {
    PROGRAMS.iter().find(|p| p.name == name)
}
