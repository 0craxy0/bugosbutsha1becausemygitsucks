//! Builds the user programs in `user/` (for x86_64-unknown-none) and copies
//! them to OUT_DIR, where `src/programs.rs` embeds them with include_bytes!.

use std::path::PathBuf;
use std::process::Command;

/// Programs embedded in the kernel. Keep in sync with `src/programs.rs`.
const PROGRAMS: [&str; 12] = ["hello", "primes", "ask", "countdown", "crash", "yes", "wc", "grep", "calc", "life", "eel", "paint"];

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let user = root.join("user");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let target_dir = out.join("user-target");

    println!("cargo:rerun-if-changed=user/src");
    println!("cargo:rerun-if-changed=user/Cargo.toml");
    println!("cargo:rerun-if-changed=user/.cargo/config.toml");

    // A nested cargo: drop the variables cargo sets for this build script so
    // the kernel's (UEFI) flags don't leak into the user-mode build.
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(&user)
        .args(["build", "--release", "--target", "x86_64-unknown-none", "--target-dir"])
        .arg(&target_dir)
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("CARGO_TARGET_DIR")
        .status()
        .expect("failed to run cargo for the user programs");
    assert!(status.success(), "building the user programs in user/ failed");

    let built = target_dir.join("x86_64-unknown-none").join("release");
    for name in PROGRAMS {
        std::fs::copy(built.join(name), out.join(name))
            .unwrap_or_else(|e| panic!("user program {name} was not built: {e}"));
    }
}
