# Architecture decision records

Each file records one decision that is already taken, in the MADR format: the problem, the options, the choice and its consequences.
Records are frozen. To change a decision, write a new record that supersedes the old one, and set the old one's status to "superseded by NNNN".
Start a new record from [`0000-template.md`](0000-template.md).

| ADR | Decision | Status |
|---|---|---|
| [0001](0001-btrfs-root-filesystem.md) | Btrfs is the root filesystem | accepted |
| [0002](0002-limine-and-uefi-boot.md) | Boot through UEFI and Limine | accepted |
| [0003](0003-frozen-syscall-abi.md) | The syscall numbering is frozen | accepted |
| [0004](0004-syscalls-only-through-the-vdso.md) | System calls only from the vDSO page (SIGSYS otherwise) | accepted, in progress (bz-y3f) |
| [0005](0005-bsl-no-std-and-musl-overlay.md) | BSL in Rust `no_std`; musl through a patch overlay | accepted |
| [0006](0006-single-gpt-qcow2-release-image.md) | One GPT qcow2 release image instead of an ISO | accepted, implemented (bz-mi0) |
| [0007](0007-kernel-heap-for-user-path-copies.md) | Kernel heap for user path copies, PATH_MAX 4096 | accepted, implemented (bz-1yo) |
| [0008](0008-didactic-code-comments.md) | Didactic comments in the source | accepted |
| [0009](0009-hardware-abstraction-layer.md) | Route the kernel through the HAL; `platform::qemu_virt` keeps board facts and virtio | accepted in part (steps 1, 2, 5 done in 1.1 P1, bz-cu2); per-board steps superseded by 0011 |
| [0010](0010-microkernel-as-long-term-architecture.md) | Microkernel as the long-term architecture; 1.0 ships monolithic | accepted (bz-mkr) |
| [0011](0011-generic-arm-platform-baseline.md) | Target the Arm generic platform standards (BSA, BBR, SystemReady); discover everything at run time | accepted (bz-i35) |
