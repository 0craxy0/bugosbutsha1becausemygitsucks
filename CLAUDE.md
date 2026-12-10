# BarOS — Claude Project Instructions

## Goal

Build BarOS as an operating system project with Claude’s help. Treat the repository and the owner’s instructions as the source of truth. First inspect the existing files to learn the language, target architecture, boot approach, build system, and current implementation. Do not assume these details in advance.

## How to work

- Before changing code, inspect the relevant files and explain the intended change briefly.
- Make focused changes that fit the project’s existing structure and conventions.
- Preserve existing behavior unless the task calls for changing it.
- Do not invent files, commands, dependencies, or completed features.
- Ask before deleting user data, making irreversible changes, or changing the project’s scope.
- Keep plans distinct from implemented and verified features.

## OS engineering

- Keep boot, kernel, drivers, memory management, scheduling, storage, and user-space responsibilities clearly separated as the project grows.
- Define component interfaces explicitly, including data ownership, calling conventions, and error behavior.
- Check sizes, addresses, indices, and state transitions at subsystem boundaries.
- Handle errors deliberately; avoid silent failures and unchecked assumptions.
- Use fixed-width types where appropriate and make architecture-specific assumptions visible.
- Keep interrupt handlers short. Document concurrency, interrupt-safety, and lock-ordering assumptions where they matter.
- Treat hardware and device input as untrusted.
- Keep privileged operations behind deliberate interfaces.

## Code and documentation

- Follow the repository’s existing style and naming conventions.
- Prefer focused functions and clear names over clever or compressed code.
- Comment on invariants and non-obvious hardware behavior.
- Update documentation when setup steps, commands, interfaces, configuration, or behavior changes.
- Keep setup instructions reproducible. State tool and version requirements when known.
- Mark unfinished features clearly.

## Build and verification

- Inspect project files to find the supported build and verification commands; do not guess.
- Run checks requested by the owner, and report their actual results.
- Never claim a build, test, or boot succeeded unless you observed it.
- If a check cannot be run, state what prevented it and what remains unverified.
- Before disk-writing or image-flashing operations, identify the target and whether the operation erases or repartitions data.

## Wrap-up

After each task, summarize:
1. What changed.
2. What checks ran and their results.
3. Any known limitations or unresolved decisions.

<!-- HANDOFF-START -->
## Handoff from the previous session (temporary: read, remember, then replace or delete)

Durable facts: save them to your memory if you have one. If you have no
memory that outlives the session, keep this section and update it at the end
of your session instead of deleting it, so the next session is not blind.
Keep the owner's rules above; they are permanent.

### The owner and how to work with them
- Personal hobby OS. Progress = **what they can boot and see**: finish each
  milestone with a rebuilt `build/baros.iso` and a screenshot.
- They test in **VirtualBox** on Windows 11 (QEMU 11.1 also installed).
- **Push every change to `main` of GitHub `0craxy0/bugosbutsha1becausemygitsucks`**
  (standing request; the original `bugos` repo is SHA-256 and git can't push to it).
  Public repo: no secrets or personal data. `target/`, `build/` are git-ignored.
- Style: "ponytail ultra" (lazy senior dev): smallest complete change, no
  speculative abstractions, short plain answers, end each reply with one or two
  lines on what was skipped/unchecked and the risks. They also want blunt,
  lowercase Gen-Z tone in chat.
- Design: "optical lens glass" (glass clock refracting water caustics, Inter,
  frosted panels). They rejected a macOS clone. Avoid dock/menu-bar/traffic
  lights. "Raye Linux" TikTok reference was never seen; ask for screenshots.
- They said "make it an actual functioning OS", "all of them" (kernel, terminal,
  windows/apps, processes), then "don't stop, find more work, don't ask me".

### State (0.3.0, verified in QEMU 8 + OVMF, TCG, 1920x1200 and 800x600)
- Done and booted: ExitBootServices, kernel core, paging, heap, PS/2 kbd+mouse
  (wheel via IntelliMouse), RTC, serial log, ACPI S5 shutdown (pc + q35), reboot,
  scheduler + ring-3 ELF programs + int 0x80 syscalls 0-13 (2 = old read_key, removed; 11-13 =
  window/present/poll for programs' own windows, App::User in apps.rs; incl. args, read/write
  file, blocking read), pipes `a | b` (SIGPIPE-style 141, Ctrl+D = EOF),
  `> FILE`/`>> FILE` for builtins and programs, cooked terminal input, background jobs (`&`, Terminal::jobs), RAM disk, WM with frosted windows (drag/resize/focus/close, Alt+Tab, Alt+F4),
  launcher clicks + hover, Terminal (history, scrollback, wheel), Notes editor,
  System monitor with CPU %, Ctrl+C, segfault isolation. Programs: hello, ask,
  countdown, primes, crash, yes, wc, grep, calc, life, eel, paint (the last
  three are also launcher entries F4-F6, spawned with owner usize::MAX). Window input
  (keys, 5-byte pointer records) has its own queue (`Gfx::events`, read by poll);
  `read` stays the terminal's. `cargo clippy --release` clean;
  `cd tools/preview && cargo test`: 14 pass.
- **Not verified in VirtualBox** with the new kernel. Risks there: PS/2 mouse
  needs `--mouse ps2`; NEM is slow (old desktop paint took ~1.3 s), the compositor
  copies whole windows on every move; VMSVGA framebuffer format should be BGR.
- Open review items: IOAPIC inputs are masked at boot (MADT), but a stray
  LAPIC vector still gets no EOI; no guard pages or IST stacks (kernel stack
  overflow = silent corruption); CR0.EM/CR4.OSFXSR left as firmware set them;
  `arch::power_off` fallback pokes emulator ports on real hardware.
- Not done: disk drivers / persistent files (writing to a real disk needs the
  owner's go-ahead), USB, SMP, networking.
- Batched `mouse_move` over 255 px is clamped per PS/2 packet; the rest arrives
  late, so pause between big moves before a `mouse_button`.
- QEMU monitor `mouse_move 0 0 N`: N>0 is wheel UP (scroll back). Moves of
  <=200 px map 1:1; huge moves (-3000) queue a leftover that eats later moves.
  Batch monitor commands in one nc session (one nc per key costs ~1 s).

### Hard-won facts (don't rediscover these)
- VirtualBox "Other/Unknown" is 32-bit -> 32-bit UEFI can't run BOOTX64.EFI. Use
  "Other/Unknown (64-bit)" (`--ostype Other_64 --long-mode on`). VM "Bar" is fixed;
  "B" isn't; "BarOS " (trailing space) is BIOS; "BarOS" is a Mac OS X type.
- Owner's PC: Hyper-V holds VT-x, VirtualBox falls back to NEM (slow). Their call.
- **Never power off or modify one of the owner's VMs without checking it isn't in
  use** (a test once killed their open VM).
- After ExitBootServices only ConventionalMemory + BootServicesCode above 1 MiB are
  used for frames; BootServicesData (old boot stack) is never reused. The kernel
  switches to its own 256 KiB stack in `kernel::start`.
- User programs are static-PIE ELF (ET_DYN, vaddr 0) with only R_X86_64_RELATIVE
  relocations; loaded at USER_BASE 0x80_0000_0000 (PML4[1]).
- On the UEFI target `extern "C"` is the Windows ABI: functions called from asm
  are `extern "sysv64"` (interrupt_dispatch, kernel_main).
- Single CPU, no locks: `arch::Global<T>::with` disables interrupts; never nest
  `with` on the same cell. The dispatcher runs inside `SCHED.with`.
- Idle time: task 0 sets `task::IDLE` around `hlt` so it isn't billed as CPU.
- Run Python with `-P`, not `-I`, for tools/mkfont.py (user site-packages).

### Testing that works (Linux container)
- `apt-get install qemu-system-x86 ovmf`; firmware `/usr/share/ovmf/OVMF.fd`.
- `qemu-system-x86_64 -m 512 -cdrom build/baros.iso -drive if=pflash,format=raw,readonly=on,file=/usr/share/ovmf/OVMF.fd -display none -vga std -monitor tcp:127.0.0.1:45454,server,nowait -serial file:serial.log -no-reboot`
  then drive it with `echo "sendkey p" | nc -q 1 127.0.0.1 45454`, `mouse_move dx dy`,
  `mouse_button 1/0`, and `screendump x.ppm` (convert with Pillow). Boot to desktop
  takes ~15 s under TCG. The serial log shows boot steps and process exits.
<!-- HANDOFF-END -->
