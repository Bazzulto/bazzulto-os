# Display handoff

A one-file module that remembers where the boot framebuffer is, so that a userspace process can map it.
The framebuffer is the region of RAM that the firmware scans out to the screen; Limine sets it up and gives the kernel its address.
The kernel draws on it only for its panic screen, with [`../drivers/console.rs`](../drivers/README.md); its boot log goes to the serial port.
After boot, the graphical terminal is drawn by the userspace server `bzdisplayd`, which asks for the framebuffer with the `framebuffer_map` system call.
This module does not draw anything, change the resolution, or manage several screens.

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) (framebuffer, HHDM, capability), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md) (where `bzdisplayd` starts).

## Start reading here

1. `kernel/src/display/mod.rs` `store`: called once from `kernel_main` with the Limine framebuffer. It converts the HHDM virtual address to a physical one (`virtual_base - hhdm_offset`) and records size, stride and pixel format.
2. `kernel/src/systemcalls/threads.rs` `sys_framebuffer_map`: the only reader. It checks `CAP_DISPLAY`, maps the physical pages into the caller, and writes eight `u64`s back.
3. `kernel/src/display/mod.rs` struct `KernelFramebufferInfo`: the recorded fields.

## Who calls it, and what it calls

```mermaid
sequenceDiagram
    participant M as kernel_main
    participant D as display::store / get
    participant S as sys_framebuffer_map
    participant U as bzdisplayd
    M->>D: store(Limine framebuffer, hhdm_offset)
    U->>S: framebuffer_map(out)
    S->>S: require CAP_DISPLAY
    S->>D: get()
    S->>S: map_physical_pages_for_current
    S-->>U: [address, width, height, stride, bpp, red, green, blue]
```

The three colour words pack `(mask_size << 8) | mask_shift`.
`bzdisplayd` uses all of it: bits per pixel and each channel's size and shift decide how it packs a pixel (`userspace/system/bzdisplayd/src/pixel_format.rs`).
The module calls nothing.

## Contracts

- **`store` runs exactly once, before any process exists.** `get` returns `None` until then; the `FRAMEBUFFER_READY` flag is set with `Release` and read with `Acquire`.
- **Only a process with `CAP_DISPLAY`** (`kernel/src/process/mod.rs`) may map the framebuffer. Capabilities are given at spawn time by the parent.
- **The kernel console keeps its own pointer** to the same pixels (`console::init`), independent of this module.

## Files

| File | Role |
|---|---|
| `mod.rs` | `KernelFramebufferInfo`, `store`, `get`. |

## Limitations

- Limitation: there is no handover. Once `bzdisplayd` maps the framebuffer, both it and the kernel console can write to it.
