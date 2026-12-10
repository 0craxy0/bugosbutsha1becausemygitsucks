#!/bin/sh
# Builds the browser emulator page into build/web/:
#   index.html  the page
#   baremu.wasm the x86-64 PC emulator (web/emu, Rust -> WebAssembly)
#   baros.efi   the real kernel image, built by `cargo build --release`
#               (also embedded in baremu.wasm; the page uses that copy)
# Serve that folder with any static web server, e.g.
#   python3 -m http.server -d build/web 8000
set -e
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
cargo build --release
# The kernel image goes inside the .wasm too, for hosts that serve only web file types.
(cd web/emu && BAROS_EFI="$root/target/x86_64-unknown-uefi/release/baros.efi" \
    cargo build --release --lib --target wasm32-unknown-unknown)
mkdir -p build/web
cp web/index.html build/web/
cp web/emu/target/wasm32-unknown-unknown/release/baremu.wasm build/web/
cp target/x86_64-unknown-uefi/release/baros.efi build/web/
ls -l build/web
