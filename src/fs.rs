//! RAM disk: a flat directory of named files, kept in the kernel heap.
//! Everything is lost at power-off (BarOS has no disk driver yet).

use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::Global;

struct File {
    name: String,
    data: Vec<u8>,
}

static FILES: Global<Vec<File>> = Global::new(Vec::new());

pub const MAX_FILE: usize = 1 << 20;
const MAX_FILES: usize = 256;

/// File names: 1-32 characters from A-Z a-z 0-9 . _ -
pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn read(name: &str) -> Option<Vec<u8>> {
    FILES.with(|f| f.iter().find(|x| x.name == name).map(|x| x.data.clone()))
}

/// Creates or replaces `name`; with `append`, adds to its end instead.
pub fn write(name: &str, data: &[u8], append: bool) -> Result<(), &'static str> {
    if !valid_name(name) {
        return Err("file names use 1-32 letters, digits, '.', '_' or '-'");
    }
    FILES.with(|f| {
        if let Some(file) = f.iter_mut().find(|x| x.name == name) {
            let kept = if append { file.data.len() } else { 0 };
            if kept + data.len() > MAX_FILE {
                return Err("files are limited to 1 MiB");
            }
            file.data.truncate(kept);
            file.data.extend_from_slice(data);
            return Ok(());
        }
        if f.len() >= MAX_FILES {
            return Err("the RAM disk holds at most 256 files");
        }
        if data.len() > MAX_FILE {
            return Err("files are limited to 1 MiB");
        }
        f.push(File { name: String::from(name), data: data.to_vec() });
        f.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(())
    })
}

pub fn remove(name: &str) -> bool {
    FILES.with(|f| {
        let before = f.len();
        f.retain(|x| x.name != name);
        f.len() != before
    })
}

/// (name, size) of every file, sorted by name.
pub fn list() -> Vec<(String, usize)> {
    FILES.with(|f| f.iter().map(|x| (x.name.clone(), x.data.len())).collect())
}

/// Files that exist at boot.
pub fn init() {
    let _ = write(
        "readme.txt",
        b"Welcome to BarOS.\n\nThis is the RAM disk: files live in memory until you power off.\n\
          Try: ls, cat readme.txt, echo hello > hi.txt, notes hi.txt\n\
          In Notes, Ctrl+S saves.\n",
        false,
    );
}
