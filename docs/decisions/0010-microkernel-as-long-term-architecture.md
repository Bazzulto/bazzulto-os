# 0010: A microkernel is the long-term architecture; 1.0 ships monolithic

- Status: accepted
- Date: 2026-11-28
- Deciders: project owner

## Context and problem statement

Today Bazzulto is a monolithic kernel. The kernel itself contains:

- the scheduler and memory management
- the VFS and the filesystems (Btrfs, FAT32, tmpfs, devfs, procfs)
- the device drivers (virtio block and keyboard, TTY and PTY, PL011 UART)
- IPC (pipes, semaphores, message queues, sockets)
- the Binary Permission Model check at `exec`

A few services already run as user processes: `bzinit`, `bzdisplayd` (drawing the terminal) and `permissiond` (the permission prompt).

No earlier document stated which kernel architecture Bazzulto aims for.
Should Bazzulto stay monolithic, or move drivers and services out of the kernel?

## Decision drivers

- **Fault isolation.** Today a bug in any driver halts the whole system. An unhandled exception reached `halt()` until recently.
- **Security.** Code that runs at EL1 can do anything. Less code at EL1 means less code that can break everything.
- **Learning.** Bazzulto is an academic project. A microkernel teaches IPC design, capabilities and user-mode drivers, which a monolithic kernel hides.
- **Shipping.** Release 1.0 is close and its regression suite passes. A rewrite now would delay it for a long time.
- **Performance.** In a microkernel, each I/O operation crosses several processes. That cost is acceptable only with a fast IPC.

## Considered options

- **A.** Stay monolithic, and move individual services to user space only when convenient.
- **B.** Adopt a microkernel as the long-term architecture. Release 1.0 stays monolithic, and later releases migrate step by step, guided by an RFC.
- **C.** Rewrite as a microkernel before 1.0.

## Decision outcome

Chosen option: **B**.
Bazzulto's goal is a microkernel, where the kernel keeps only:

- address spaces and scheduling
- IPC
- interrupt and memory capabilities
- the minimum needed to boot

Drivers, filesystems and system services become user processes.

Release 1.0 ships monolithic, as it is today, because it works and is tested.
The migration happens release by release, so the system keeps working at each step and the test suite stays green.

### Consequences

- **Good:** the architecture has a stated direction. Until the migration RFC exists, new subsystems should be designed so they could later run in user space.
- **Good:** user-space services that already exist (`bzdisplayd`, `permissiond`, `bzinit`) are the first examples of the target shape.
- **Bad:** the kernel will carry two models during the migration, with some drivers in the kernel and some in user space.
- **Bad:** IPC becomes the critical path. The current IPC (pipes, POSIX message queues, a polled array for permission requests) was not designed for this and will need a new design. Prior art: L4, seL4, Zircon channels, QNX messages.
- **Neutral:** [ADR 0009](0009-hardware-abstraction-layer.md) (hardware abstraction layer) still applies to 1.x. In a microkernel the HAL shrinks to what the kernel itself needs, which is the timer and the interrupt controller. Device access moves to drivers that hold MMIO and IRQ capabilities.

### Confirmation

- A migration RFC in `docs/rfcs/` defines the order of the steps. A likely order is: a new IPC design, then user-space drivers for new hardware such as network and USB, then input, then block devices and filesystems.
- Each step keeps `make test` passing.
- Tracking issue: bz-mkr.

## More information

- [ARCHITECTURE.md](../../ARCHITECTURE.md) describes the current monolithic layout.
- [Hardware abstraction explanation](../explanation/hardware-abstraction.md).
