# BarOS

BarOS is a personal hobby operating system for x86_64 PCs. It boots under
UEFI, leaves the firmware behind and runs its own kernel: memory protection,
preemptive processes, a window manager with frosted-glass windows, and a few
built-in apps.

## Current state

**Implemented, and checked by booting in QEMU + OVMF (UEFI):**

- **Boot stage** (`src/main.rs`): picks the largest graphics mode up to
  1920x1200 (minimum 800x600), reserves the kernel heap, and calls
  ExitBootServices. Anything that fails before that prints a reason on the
  UEFI console.
- **Kernel core**: own GDT/TSS/IDT, 8259 PIC and 100 Hz PIT, its own page
  tables (identity-mapped kernel, separate address space per process), frame
  allocator, heap allocator, a COM1 debug log and a panic screen.
- **Drivers**: PS/2 keyboard (US layout) and mouse, CMOS real-time clock,
  ACPI power-off (finds `\_S5` in the firmware's tables; checked on QEMU's
  `pc` and `q35` machines).
- **Processes**: user programs are ELF files built from `user/` and embedded
  in the image. They run in ring 3, are preempted every 10 ms, and call the
  kernel with `int 0x80` (exit, write, yield, sleep, uptime, pid, arguments,
  read file, write file, read input, open a window, show a frame, poll
  input): programs can have their own windows, like `life`. The terminal echoes and edits typed
  lines and hands them over on Enter (Ctrl+D ends the input), like a Unix tty.
  A process that faults (for example by touching kernel memory) is stopped
  with "Segmentation fault"; the rest of the system keeps running.
- **Desktop**: the glass clock over water caustics, now with a launcher in
  the frosted lens, windows you can drag, focus and close, and a cursor.
- **Apps**:
  - **Terminal**: `help`, `clear`, `echo`, `> FILE` / `>> FILE` after any
    command or program (`ps > ps.txt`, `hello | wc >> log.txt`),
    `date`, `uptime`, `mem`, `ps`, `programs`, `run NAME ARGS` (or just `NAME ARGS`),
    pipes (`hello | wc`, `ps | grep wc`: a shell command may feed the
    first program), background jobs (`life &`), `kill PID`, `open APP`, `ls`, `cat`, `rm`, `notes FILE`, `reboot`,
    `shutdown`. Ctrl+C stops the running program, Up/Down recall commands,
    PageUp/PageDown or the mouse wheel scroll back, Tab completes names.
  - **Notes**: a text editor for RAM-disk files (click to place the caret,
    wheel scrolls; arrows, Home/End, Delete;
    Ctrl+S saves). F2 opens `notes.txt`.
  - **System monitor**: uptime, memory, CPU use per process.
- **RAM disk**: a flat directory of files in memory (lost at power-off).
- **Programs** (`user/src/bin`): `hello [NAME]`, `ask`, `countdown`,
  `primes` (runs until Ctrl+C, to show preemption), `crash` (shows memory
  protection), `yes` (floods output; Ctrl+C still works) `wc [FILE...]` and
  `grep TEXT [FILE...]` (both read their input when given no files) and
  `calc EXPR` (integer calculator; reads expressions line by line without one),
  `life` (Game of Life in its own window), `eel` (arcade game: arrow keys
  steer an eel that eats plankton) and `paint` (draw with the mouse; saves
  and loads `paint.ppm` on the RAM disk).

**Not verified yet:** this kernel in VirtualBox or on real hardware (the
previous, firmware-only desktop did boot in VirtualBox).

**Not implemented:** disk drivers, networking, USB input (PS/2 only),
SMP, sound, files that survive a reboot.

Keys: **F1** Terminal, **F2** Notes, **F3** System monitor, **F4** Paint,
**F5** Eel, **F6** Life, **Alt+Tab** cycles
windows, **Alt+F4** closes the focused window. Click the launcher entries, drag windows by their title
bar, resize them from the bottom-right corner, click **x** to close.

## Design

Direction: **optical lens glass**.

- **The clock is the hero.** Each numeral is a thick glass lens that refracts
  procedurally generated water caustics behind it.
- **The date** sits beneath the clock.
- **The launcher lens** is one frosted panel in the bottom-left: the apps,
  their keys, the resolution and memory.
- **Windows** are frosted glass (blurred wallpaper, tinted) with a 1 px lit
  rim, anti-aliased corners and a soft shadow. The compositor redraws only
  changed rectangles; the blur is computed once at boot.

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
soft-float. A 1920x1080 desktop paints in about 70 ms on the development host.

## Prerequisites

- Rust via [rustup](https://rustup.rs). `rust-toolchain.toml` pins Rust
  **1.99.1** with the `x86_64-unknown-uefi` (kernel) and `x86_64-unknown-none`
  (user programs) targets; rustup installs them on first use. Linking uses
  Rust's bundled `rust-lld`. `build.rs` builds `user/` automatically.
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
   Give it at least **256 MB** of RAM: the kernel reserves 64 MB plus six
   screen-sized buffers (about 55 MB at 1920x1200).
2. Under **Settings → System → Motherboard**, tick **Enable EFI**. This is
   required.
3. Under **Settings → Display**, use the **VMSVGA** controller and 16 MB or
   more of video memory.
4. Attach the image:
   - ISO: **Settings → Storage**, add it to the optical drive.
   - VHD: attach it as an existing hard disk.
5. Under **Settings → System → Motherboard**, set **Pointing Device** to
   **PS/2 Mouse**. BarOS has no USB driver, so the default USB tablet does
   not move its cursor.
6. Start the VM.

To turn on EFI from the command line instead (VM powered off; use your VM's
name):

```powershell
& "C:\Program Files\Oracle\VirtualBox\VBoxManage.exe" modifyvm "BarOS" --firmware efi --mouse ps2 --memory 256
```

Troubleshooting:

| You see | Meaning |
| --- | --- |
| "BarOS needs UEFI firmware..." | EFI is off. Tick **Enable EFI** (step 2). |
| "No bootable medium found" | EFI is off and the VM never read the ISO. Check the ISO is attached and Optical is in the boot order. |
| EFI is on, but no BarOS and no hint (boot menu, shell or error) | The VM type is 32-bit (for example plain **Other/Unknown**), so VirtualBox runs 32-bit UEFI, which cannot load BarOS. Set the version to **Other/Unknown (64-bit)**, or run `VBoxManage modifyvm "<vm>" --ostype Other_64 --long-mode on`. |
| A text message from BarOS | BarOS could not start; the message says why. |
| The desktop shows, but the mouse does nothing | The VM uses a USB tablet. Set the pointing device to PS/2 Mouse (step 5). |
| "BarOS stopped: kernel panic" | A kernel bug. The message (and COM1, if attached) says where. |

## Run in QEMU

```sh
qemu-system-x86_64 -m 512 -cdrom build/baros.iso \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/ovmf/OVMF.fd \
  -serial stdio
```

The firmware path differs per system (`edk2-x86_64-code.fd` on Windows
installs of QEMU). The kernel logs boot steps and process exits to COM1, which
`-serial stdio` shows in the terminal.

## Run in a web browser

`web/` holds **baremu**, an x86-64 PC emulator written in Rust that runs the
real `baros.efi` in a browser (WebAssembly) or natively. It is not a
re-creation of BarOS: it interprets the kernel's machine code instruction by
instruction. What it emulates:

- CPU: 64-bit long mode, rings 0 and 3, 4-level paging with a TLB, IDT
  interrupts and exceptions, the integer instruction set (BarOS is soft-float).
- Devices: 8259 PICs, PIT, i8042 keyboard and IntelliMouse, CMOS clock, COM1,
  the QEMU/VirtualBox power and reset ports.
- Firmware: a small UEFI stand-in that loads the PE image and answers the
  boot services BarOS calls (GOP, memory map, ExitBootServices, ...).

```sh
web/build.sh                              # kernel + wasm -> build/web/
python3 -m http.server -d build/web 8000  # then open http://localhost:8000
```

Mouse, keyboard and touch work (tap = click, drag = drag, two fingers = wheel);
the page has an on-screen key row for iPad. The emulator runs in a Web Worker
(falling back to the page's thread if workers are blocked) at about 120-145
MIPS in Chrome (a decoded-instruction cache plus lazy flags), 175 natively.
The desktop is up about 4.2 s after power on: about 500M instructions, most of
them the kernel painting its wallpaper and glass.

Testing tools in `web/emu`:

- `cargo run --release --bin headless -- baros.efi out.ppm 30 script.txt`
  boots without a browser, replays typed keys and mouse actions from the
  script, prints the serial log and saves the last frame.
- `cargo run --release --bin difftest -- dis.txt` runs every instruction
  found in an `objdump -d -M intel` listing on the host CPU and in the
  emulator with random inputs, and reports any difference.

## Preview and tests on the host

```powershell
cd tools/preview
cargo test
cargo run --release -- 1280 800 ../../build/preview.bmp
```

The preview compiles the same `src/gfx.rs`, `src/font.rs` and
`src/desktop.rs` the boot image uses, and the tests also cover the kernel's
heap allocator (`src/heap.rs`) and input decoding (`src/keymap.rs`). Debug
builds (`cargo run` without `--release`) also check internal assertions.

## Layout

| Path | Purpose |
| --- | --- |
| `src/main.rs` | UEFI entry point and boot stage (the only user of `uefi.rs`) |
| `src/uefi.rs` | Firmware tables, GOP, memory map, ExitBootServices |
| `src/kernel.rs` | Kernel entry, interrupt dispatcher, panic screen |
| `src/arch.rs` | GDT/TSS, IDT and interrupt stubs, PIC, PIT, port I/O |
| `src/mem.rs` | Frame allocator, page tables, kernel heap wiring |
| `src/heap.rs` | First-fit heap allocator (pure logic, host-tested) |
| `src/task.rs` | Scheduler, ELF loader, system calls |
| `src/ps2.rs`, `src/keymap.rs` | PS/2 controller; scancode and mouse decoding |
| `src/rtc.rs`, `src/serial.rs` | Real-time clock; COM1 log |
| `src/acpi.rs` | ACPI table walk for power-off |
| `src/fs.rs` | RAM disk |
| `src/wm.rs` | Window manager and compositor (the kernel's UI loop) |
| `src/apps.rs` | Terminal, Notes, System monitor |
| `src/programs.rs` | Table of embedded user programs |
| `src/gfx.rs`, `src/font.rs`, `src/desktop.rs` | Renderer, fonts, desktop scene |
| `user/` | User-space runtime (`baros` crate) and programs |
| `build.rs` | Builds `user/` and hands the binaries to `programs.rs` |
| `assets/fonts/` | Generated glyph atlases and the Inter license |
| `tools/mkimage.py` | Builds and self-checks the ISO/VHD |
| `tools/mkfont.py` | Rasterizes a TrueType font into the atlas format |
| `tools/preview/` | Host-side desktop preview and unit tests |

## Known limitations

- Single CPU; no SMP.
- Text is ASCII only, keyboard layout is US.
- Mouse sensitivity is the raw PS/2 rate (no acceleration).
- The clock shows the RTC's time as-is: no time zones; the year assumes 20xx.
- Shutdown reads `\_S5` by byte pattern, not with an AML interpreter; unusual
  firmware may encode it differently, and then BarOS falls back to the
  QEMU/VirtualBox ports. Reboot uses the keyboard controller, then port 0xCF9, then a triple fault.
- Programs are embedded at build time; files live only in RAM (1 MiB per
  file, 256 files).
- No guard pages: a kernel stack overflow corrupts memory instead of faulting
  cleanly.

## Fonts

Inter, by The Inter Project Authors, is licensed under the SIL Open Font
License 1.1. See `assets/fonts/Inter-OFL.txt`.
