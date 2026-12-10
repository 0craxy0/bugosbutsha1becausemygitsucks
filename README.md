# BarOS

BarOS is a personal hobby operating system project. Right now it is a UEFI
boot stage that draws a liquid-glass desktop. It is not a kernel yet.

## Current state

**Implemented, and checked on the host and by building:**

- An x86_64 UEFI application (`src/`). It does the following:
  1. Validates the firmware's system, boot-services and runtime-services tables.
  2. Disables the UEFI boot-manager watchdog, which would otherwise reset the
     machine about 5 minutes after boot.
  3. Switches to the largest graphics (GOP) mode up to 1920x1200. It needs at
     least 800x600.
  4. Paints the desktop, described under [Design](#design).
  5. Idles with `hlt`. It moves a cursor if the firmware exposes a tablet
     (absolute) or mouse (relative) pointer, and redraws the clock when the
     minute changes.
- A text fallback. If graphics are unusable (no GOP, a screen smaller than
  800x600, or out of memory), BarOS prints why on the UEFI console and halts.
- `tools/mkimage.py`, which builds a bootable **ISO** or **VHD** and reads it
  back to check it.
- `tools/preview`, which renders the real desktop code on Windows/Linux to a
  BMP and runs the renderer's unit tests.

**Not verified yet:** booting in VirtualBox or on real hardware. No VM is
installed on the development machine. The pointer code and GOP mode switching
are untested against real firmware.

**Not implemented:** everything a kernel does. BarOS never exits boot
services. It has no memory manager, interrupt handling, drivers, scheduler,
storage or apps. There is no launcher, because there is nothing to launch.

## Design

Direction: **optical lens glass**.

- **The clock is the hero.** Each numeral is a thick glass lens that refracts
  procedurally generated water caustics behind it.
- **The date** sits beneath the clock.
- **The status lens** is one frosted panel in the bottom-left. It shows the
  boot stage, resolution, paint time, firmware and pointer.

| Token | Value | Use |
| --- | --- | --- |
| Abyss | `#020B10` | Deep background, bottom |
| Deep water | `#06222B` | Background, top |
| Shallows | `#0B3B47` | Lighter pool near the top center |
| Caustic light | `#8FF5E4` | Caustic lines |
| Lens white | `#FFFFFF` | Text, rims, highlights |
| Type | Inter (SIL OFL) | SemiBold ~200 px clock, Light 26 date, Regular 15 / SemiBold 20 status |

How the glass works (`src/gfx.rs`):

- Every glass shape is a **height field**: its mask (the text or a rounded
  rectangle) blurred into a bevel.
- The bevel's slope drives refraction, a thin specular rim lit from the top
  left, a shaded far side and a cast shadow.
- Bevel pixels are supersampled 4x for anti-aliasing. The flat interior takes
  one sample.

All rendering uses integer/fixed-point math, because the UEFI target uses
soft-float. A 1920x1080 frame paints in about 70 ms on the development host.
Measured inside a VM the number will differ; the status lens shows the real
figure.

## Prerequisites

- Rust via [rustup](https://rustup.rs). `rust-toolchain.toml` pins Rust
  **1.99.1** and the `x86_64-unknown-uefi` target; rustup installs both on
  first use. Linking uses Rust's bundled `rust-lld`.
- Python **3.8+** (standard library only) to build images.
- VirtualBox (or any x86_64 UEFI machine) to run it.
- Optional, for `tools/preview`: a host Rust linker. On Windows that is the
  Visual Studio Build Tools.
- Optional, to regenerate fonts: Pillow (`pip install pillow`) and
  `Inter[opsz,wght].ttf` from <https://github.com/google/fonts/tree/main/ofl/inter>.

## Build

```powershell
cargo build --release
python tools/mkimage.py target/x86_64-unknown-uefi/release/baros.efi build/baros.iso
```

Use `build/baros.vhd` as the output instead to get a hard-disk image.

- **ISO:** 8.4 MB, El Torito. BarOS itself boots only under UEFI. In BIOS
  mode, the ISO's BIOS entry just prints how to enable EFI, then halts.
- **VHD:** 34 MiB, with a GPT partition table and an EFI System Partition.

`mkimage.py` writes only the named file and never touches physical disks. The
output is byte-for-byte reproducible.

## Run in VirtualBox

1. Create a VM with type **Other** and version **Other/Unknown (64-bit)**.
   Give it at least **128 MB** of RAM: the desktop's buffers take about 40 MB
   at 1920x1200.
2. Under **Settings → System → Motherboard**, tick **Enable EFI**. This is
   required.
3. Under **Settings → Display**, use the **VMSVGA** controller and 16 MB or
   more of video memory.
4. Attach the image:
   - ISO: **Settings → Storage**, add it to the optical drive.
   - VHD: attach it as an existing hard disk.
5. Start the VM.

To turn on EFI from the command line instead (VM powered off; use your VM's
name):

```powershell
& "C:\Program Files\Oracle\VirtualBox\VBoxManage.exe" modifyvm "BarOS" --firmware efi
```

Troubleshooting:

| You see | Meaning |
| --- | --- |
| "BarOS needs UEFI firmware..." | EFI is off. Tick **Enable EFI** (step 2). |
| "No bootable medium found" | EFI is off and the VM never read the ISO. Check the ISO is attached and Optical is in the boot order. |
| EFI is on, but no BarOS and no hint (boot menu, shell or error) | The VM type is 32-bit (for example plain **Other/Unknown**), so VirtualBox runs 32-bit UEFI, which cannot load BarOS. Set the version to **Other/Unknown (64-bit)**, or run `VBoxManage modifyvm "<vm>" --ostype Other_64 --long-mode on`. |
| A text message from BarOS | The desktop could not start; the message says why. |

## Preview and tests on the host

```powershell
cd tools/preview
cargo test
cargo run --release -- 1280 800 ../../build/preview.bmp
```

The preview compiles the same `src/gfx.rs`, `src/font.rs` and
`src/desktop.rs` the boot image uses. Debug builds (`cargo run` without
`--release`) also check the renderer's internal assertions.

## Layout

| Path | Purpose |
| --- | --- |
| `src/main.rs` | UEFI entry point, boot flow, idle loop, text fallback |
| `src/uefi.rs` | The only code that touches firmware tables and protocols |
| `src/gfx.rs` | Integer renderer: blending, shapes, blur, lens glass, text |
| `src/font.rs` | Compile-time-validated bitmap fonts |
| `src/desktop.rs` | Desktop layout, caustics wallpaper, clock, status lens, cursor |
| `assets/fonts/` | Generated glyph atlases and the Inter license |
| `tools/mkimage.py` | Builds and self-checks the ISO/VHD |
| `tools/mkfont.py` | Rasterizes a TrueType font into the atlas format |
| `tools/preview/` | Host-side preview renderer and unit tests |

## Known limitations

- Panics halt silently.
- Text is ASCII only.
- The cursor's mouse sensitivity is a fixed guess.
- The clock shows the RTC's time as-is: no time-zone handling.
- Clock digits are proportional, so the clock width shifts slightly as
  minutes change.

## Fonts

Inter, by The Inter Project Authors, is licensed under the SIL Open Font
License 1.1. See `assets/fonts/Inter-OFL.txt`.
