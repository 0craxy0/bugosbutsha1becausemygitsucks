//! Optionally embeds a kernel image in the library (for hosts that serve
//! only the page and the .wasm): set BAROS_EFI=/path/to/baros.efi.
fn main() {
    println!("cargo:rerun-if-env-changed=BAROS_EFI");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("embedded.efi");
    match std::env::var("BAROS_EFI") {
        Ok(path) => {
            println!("cargo:rerun-if-changed={path}");
            std::fs::copy(&path, &out).expect("BAROS_EFI: cannot read the image");
        }
        Err(_) => std::fs::write(&out, []).unwrap(),
    }
}
