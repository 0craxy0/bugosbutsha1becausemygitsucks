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
