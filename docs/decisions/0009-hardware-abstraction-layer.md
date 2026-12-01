# 0009: Route the kernel through the HAL; keep `platform::qemu_virt` for board facts and virtio

- Status: accepted in part: steps 1, 2 and 5 implemented in release 1.1 phase P1 (bz-cu2); steps 3 and 4 superseded by [0011](0011-generic-arm-platform-baseline.md)
- Date: 2026-11-28
- Deciders: project owner

## Context and problem statement

Bazzulto runs on one machine, QEMU `virt`, and most of the kernel knows it.
Kernel code outside `kernel/src/platform/` and `kernel/src/hal/` names `crate::platform::qemu_virt` directly.
Most of what it reaches there is not QEMU-specific: the ARM Generic Timer, the GICv2/GICv3 interrupt controller and the PL031 real-time clock exist on many ARM boards.
`kernel/src/hal/` and the `Platform` trait (`kernel/src/platform/platform_trait.rs`) were meant to hide the board, but only the disk path uses them.
How should kernel code reach hardware so that a second board (for example a Raspberry Pi) can be added without editing the scheduler and the syscalls?

### The coupling, counted

Counted on 2026-11-28 with a scan of every `.rs` and `.S` file under `kernel/src` for the text `qemu_virt`.
A "reference" is one source line that contains it.

| Where | Files | References |
|---|---|---|
| Outside `platform/` and `hal/` | 12 | 38 |
| `hal/` | 7 | 28 (of which 8 are comments) |
| `platform/` itself | 10 | not counted |
| Total | 29 | |

The 38 references outside `platform/` and `hal/`, by module:

| Module named | References | Symbols | Files |
|---|---|---|---|
| `qemu_virt::timer` | 31 | `current_tick`, `TICK_INTERVAL_MS` | `systemcalls/posix_abi.rs` (7), `systemcalls/time.rs` (4), `systemcalls/system.rs` (5), `systemcalls/multiplexing.rs` (5), `systemcalls/threads.rs` (3), `arch/arm64/exceptions/mod.rs` (4), `fs/procfs.rs` (2), `scheduler/mod.rs` (1) |
| `qemu_virt::rtc` | 4 | `wall_clock_now` | `systemcalls/time.rs` (2), `systemcalls/identity.rs`, `fs/btrfs/ops.rs` |
| `qemu_virt` (top level) | 3 | `platform_init`, `ap_gic_cpu_interface_init`, `ap_timer_arm_this_core` | `main.rs`, `smp/mod.rs` (2) |

Inside `hal/`, the forwarders name `qemu_virt::virtio_blk` 9 times in code (`hal/disk.rs`), `qemu_virt::keyboard_virtio` 3 times (`hal/keyboard.rs`), the GIC 4 times (`hal/irq.rs`: `use gicv2` and three `gic_*` calls), the timer twice (`hal/timer.rs`: `timer_handle_irq`, `timer_delay_ms`) and `platform_init` / `platform_mmio_regions` once each (`hal/platform.rs`).

Bz-cu2 said "29 kernel files outside `platform/`".
The 29 is the total including `platform/` and `hal/`; outside both there are 12.
Its per-module numbers for `virtio_blk` (12), `keyboard_virtio` (5) and the GIC (5) match the `hal/` forwarders and `platform/qemu_virt/mod.rs` `irq_dispatch`, not callers elsewhere: no file outside `platform/` and `hal/` names the virtio drivers or the GIC.
The timer (31) and RTC (4) numbers match.

### What else the code shows

- The `Platform` trait describes board data, not behaviour: eight getters (`uart_phys_base`, `gicd_phys_base`, `gic_version`, `cpu_count`, ...).
  It has one implementor, `DetectedPlatform`, filled from `dtb::DtbInfo` in `platform_init` and stored with `platform_set`.
  `platform_get` has no caller, and nothing uses `dyn Platform`.
  The trait is object-safe (only `&self` methods, no generics), so a trait object would compile, but nothing needs one.
- `kernel/src/hal/mod.rs` already states the intended design: "Static dispatch ... No traits, no vtables, zero cost."
- The GIC version is chosen at run time from the Device Tree Blob (DTB) by the `ActiveGic` enum in `platform/qemu_virt/mod.rs`.
  That choice is inside one driver and is not a board choice.
- `hal::platform::init` calls `platform_init(hhdm_offset, 0)`, which drops the DTB; `kernel_main` calls `platform::qemu_virt::platform_init` directly instead.
- `hal/timer.rs` `TICK_MS` (10, `u32`) duplicates `platform/qemu_virt/timer.rs` `TICK_INTERVAL_MS` (10, `u64`).
- Board addresses are still hardcoded in drivers, although `dtb::parse_dtb` finds some of them:
  `drivers/uart.rs` `early_init` uses `0x09000000` and ignores `DtbInfo::uart_phys_base`;
  `platform/qemu_virt/rtc.rs` `PL031_PHYS_BASE` is a constant;
  `virtio_mmio.rs` `VIRTIO_MMIO_BASE` is a constant;
  the virtio interrupt base 48 is defined three times (`gicv2::INTID_VIRTIO_BASE`, and `IRQ_VIRTIO_MMIO_BASE` in both `virtio_blk.rs` and `keyboard_virtio.rs`).

## Decision drivers

- A second board must not require edits in `scheduler`, `systemcalls`, `fs` or `arch/arm64/exceptions`.
- Code for ARM-architected hardware (Generic Timer: ARM ARM DDI 0487 chapter D11; GIC: IHI 0048 and IHI 0069; PL011: DDI 0183; PL031: DDI 0224) should be written once and reused on every board that has it.
- No run-time cost on the tick path: `current_tick` runs on every timer interrupt and in every timed wait.
- The rule must be checkable by `make test`, or it will erode again.
- Small change: reuse `hal/` and `dtb.rs` instead of inventing a new layer.

## Considered options

- (a) Keep the direct calls to `platform::qemu_virt`.
- (b) A run-time HAL: drivers behind trait objects (`&'static dyn Platform`, `dyn InterruptController`, ...), chosen at boot from the DTB.
- (c) A compile-time HAL: `hal/` functions forward to one board module chosen with `cfg(feature = "board-...")` or a `type Board = ...` alias.

## Decision outcome

Chosen option: "(c) compile-time HAL", because there is one board today and a board port is a separate kernel build anyway, so run-time selection buys nothing yet.
Static forwarding costs nothing at run time and is what `hal/mod.rs` already promises.
The DTB keeps its current role: it supplies addresses at run time inside the chosen board, and the GIC driver keeps choosing v2 or v3 at run time.

The change, in order:

1. **Move ARM-standard drivers out of `platform/qemu_virt/`.**
   The Generic Timer (`timer.rs`) and the GIC (`gicv2.rs`, `gicv3.rs`, the `ActiveGic` enum) go to `kernel/src/arch/arm64/`, because both are defined by the ARM architecture (GICv3's CPU interface is system registers).
   The PL031 driver (`rtc.rs`) goes to `kernel/src/drivers/`, next to the PL011 in `drivers/uart.rs`, because both are ARM PrimeCell peripherals that any board can place anywhere.
   Each driver takes its base address as a parameter instead of a constant.
2. **Route every kernel caller through `hal/`.**
   Hardware-neutral services get one name each: the tick count and tick length (`hal::timer`), wall-clock time (a new `hal::rtc` or `hal::clock`), interrupt enable / acknowledge / end (`hal::irq`), platform bring-up and per-core bring-up (`hal::platform`), disks and keyboard (as today).
   `hal::timer::TICK_MS` and `TICK_INTERVAL_MS` merge into one constant.
   `hal::platform::init` takes the DTB address.
3. **Keep `platform/qemu_virt/` for board facts and virtio.**
   It keeps `platform_init` (the bring-up order for this board), `irq_dispatch` (which INTID belongs to which device), the default addresses (`DtbInfo::qemu_virt_defaults`, `GICD_PHYS_BASE`, ...), and the virtio-mmio bus, block and keyboard drivers, which exist only on virtual machines.
   `dtb.rs` and `platform_trait.rs` stay in `platform/`, shared by every board.
4. **Select the board at compile time.**
   With a second board, `kernel/Cargo.toml` gains `[features]` such as `board-qemu-virt` (default) and `board-<name>`, and `platform/mod.rs` exposes the chosen module under one name (for example `pub use qemu_virt as board;`).
   `hal/` forwards to `crate::platform::board`, never to a named board.
   Until a second board exists, the feature is not added; `hal/` forwarding to `qemu_virt` is enough.
5. **Forbid the shortcut in `make test`.**
   A check fails the build when `qemu_virt::` appears in `kernel/src` outside `kernel/src/platform/` and `kernel/src/hal/`.

### Consequences

- Good: the scheduler, the syscalls, the file systems and the exception handlers depend on `hal/` only; a new board does not touch them.
- Good: the Generic Timer, GIC, PL011 and PL031 drivers are reused unchanged on any board that has them; only addresses and interrupt numbers differ.
- Good: zero run-time cost; every `hal/` function is a direct call that the compiler can inline.
- Good: the `make test` check keeps the boundary from eroding.
- Bad: one kernel image per board.
  A single image that runs on several boards (as Linux does) needs option (b); this ADR does not rule it out later, and a later ADR can supersede this one.
- Bad: the move touches the 12 caller files and every `use` inside `platform/`; it must land while no other branch edits those files.
- Bad: `hal/` grows from forwarders into the place where kernel-wide hardware names are defined, and its README must say which names belong there.

#### What a Raspberry Pi port would then need

The board module, `platform/<board>/`, would provide: a `platform_init` with that board's bring-up order, an `irq_dispatch` with its interrupt numbers, default addresses for when no DTB is passed, and its own block and keyboard drivers behind `hal::disk::BlockDevice` and `hal::keyboard`.
The items below about the Pi itself are **not verified** in this repository or against Broadcom documents; they are the usual published facts and must be checked against the board's device tree before any code depends on them.

| Need | QEMU `virt` today | Raspberry Pi 4 / 5 (unverified) | Work |
|---|---|---|---|
| Interrupt controller | GICv2 at `0x08000000` (CLAUDE.md "Verified machine facts") | GIC-400, a GICv2 implementation | Reuse the moved GICv2 driver. `dtb.rs` already matches `arm,gic-400`. |
| Timer | ARM Generic Timer, INTID 30 | ARM Generic Timer | Reuse. Frequency comes from `CNTFRQ_EL0`, already read at run time. |
| Serial | PL011 at `0x09000000` | PL011 at a different address | Reuse `drivers/uart.rs`; `early_init` must take the address from the DTB. |
| Device addresses in the DTB | Absolute, 2-cell `reg` | Bus addresses under `/soc`, translated by `ranges` | `dtb::parse_dtb` assumes 2-cell addresses and does not apply `ranges` (`read_reg_u64`); it must learn both. |
| Wall clock | PL031 | No PL031 (Pi 4 has no RTC; Pi 5 has one on its power-management chip) | A board `hal` clock without an RTC, or a new driver; time would start at 0 or come from the network. |
| Disks | virtio-blk | SD card through the EMMC2 / SDHCI controller | A new SDHCI driver behind `BlockDevice`. Not small. |
| Keyboard | virtio-input | USB keyboard | A USB host stack (xHCI) plus HID: the largest single piece of work. Until then the PL011 serial console is the only input. |
| Boot | edk2 + Limine | Pi firmware; UEFI only through a community edk2 port | Limine needs UEFI; without it the boot path in [ADR 0002](0002-limine-and-uefi-boot.md) does not hold. |
| Secondary cores | Limine SMP response | Depends on the firmware | Unchanged if Limine boots; otherwise PSCI or spin tables. |

### Confirmation

- The check from step 5, run by `make test`, finds no `qemu_virt::` outside `kernel/src/platform/` and `kernel/src/hal/`.
- `kernel/src/arch/arm64/` holds the Generic Timer and GIC drivers; `kernel/src/drivers/` holds the PL031 driver.
- `kernel_main` calls `hal::platform::init`, not `platform::qemu_virt::platform_init`.
- Not implemented yet: on 2026-11-28 all three are false.

## Pros and cons of the options

### (a) Keep direct calls

- Good: no work; the code works today.
- Bad: every new board edits 12 files in the scheduler, the syscalls, the file systems and the exception handlers.
- Bad: ARM-standard drivers stay filed as QEMU code, so a reader cannot tell what is reusable.
- Bad: `hal/` stays half a layer that misleads readers (see [`kernel/src/hal/README.md`](../../kernel/src/hal/README.md) "Limitations").

### (b) Run-time HAL with trait objects

- Good: one kernel image could boot several boards, choosing drivers from the DTB `compatible` strings.
- Good: the `Platform` trait is already object-safe.
- Bad: an indirect call on every tick, interrupt acknowledge and end of interrupt, and the trait objects need `'static` storage set up before the first interrupt.
- Bad: the existing trait describes addresses, not operations; a run-time HAL needs new driver traits (interrupt controller, clock, timer) and a registry that matches `compatible` strings to drivers.
  That is a device model, and nothing in the kernel needs one with one board.
- Bad: the boot and disk paths are still board-specific (Limine needs UEFI; the Pi has no virtio), so one image would not boot a Pi anyway without more work.

### (c) Compile-time HAL

- Good: zero cost; matches the comment in `hal/mod.rs`.
- Good: smallest change: `hal/` and the DTB parser already exist.
- Good: Rust checks that every board module provides every function `hal/` forwards to, at build time.
- Bad: one image per board, and a `cfg` per board in `platform/mod.rs`.

## More information

- Issue: bz-cu2 "Portability: route kernel through HAL instead of platform::qemu_virt".
- Explanation for newcomers: [`docs/explanation/hardware-abstraction.md`](../explanation/hardware-abstraction.md).
- Code: [`kernel/src/hal/README.md`](../../kernel/src/hal/README.md), [`kernel/src/platform/README.md`](../../kernel/src/platform/README.md), `kernel/src/platform/platform_trait.rs`, `kernel/src/platform/dtb.rs`.
- Sources: ARM ARM DDI 0487 chapter D11 (Generic Timer); GIC architecture IHI 0048 (v2) and IHI 0069 (v3); PL011 TRM DDI 0183; PL031 TRM DDI 0224; QEMU `hw/arm/virt.c` `virt_memmap[]` and `virt_irqmap[]`; Devicetree Specification v0.3 §2.3.6 (`reg`) and §2.3.8 (`ranges`).
