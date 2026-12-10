//! baremu: an x86-64 PC emulator that boots BarOS's real `baros.efi`.
//! The same core runs natively (`src/bin/headless.rs`, for tests) and in
//! the browser as WebAssembly (`wasm` below, driven by web/index.html).

pub mod cpu;
pub mod machine;

#[cfg(target_arch = "wasm32")]
mod wasm;
