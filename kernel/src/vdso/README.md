# vDSO (virtual dynamic shared object)

The vDSO is a 4 KiB page of machine code that the kernel maps read-only into every user process at `0x1000`. It is the only place where a process may execute `svc`: slot N holds `svc #N; ret`, so a program makes system call N by branching to `0x1000 + N * 8`. The page also holds a fast `clock_gettime` that reads the counter without entering the kernel, and a second read-only page at `0x3000` holds data for it. This folder builds both pages and maps them. It does not handle the system call itself; that is [`systemcalls`](../systemcalls/README.md).

See the [glossary](../../../docs/glossary.md) for vDSO, SVC and EL0, and [ARCHITECTURE.md](../../../ARCHITECTURE.md) for where this fits.

## Start reading here

1. `mod.rs` `generate_vdso_page`: a `const fn` that writes the instruction words at compile time. Read it with the encoding notes at the top of the file.
2. `mod.rs` `svc_is_from_vdso`: the check `exception_handler_sync_el0` uses to kill a process that executes `svc` anywhere else.
3. `mod.rs` `vdso_map_into_process` and `vdso_map_data_into_process`: how the two pages enter a process's page table.
4. `abi_verify.rs`: compile-time assertions that keep the system call numbers frozen.

## Layout

```text
user VA 0x1000  code page (VDSO_BASE_VA), read-only + executable at EL0
  +0x000  slot 0    svc #0;  ret        exit
  +0x008  slot 1    svc #1;  ret        write
  ...
  +0x098  slot 19   b fast clock_gettime; nop
  ...
  +0xDF8  slot 447  svc #447; ret       never assigned: musl's ENOSYS slot
  +0xE00  fast clock_gettime (FAST_CLOCK_GETTIME_WORD_OFFSET = word 896)
user VA 0x3000  data page (VDSO_DATA_VA), read-only at EL0
  +0x000  boot_rtc_seconds (VdsoData)
```

The fast `clock_gettime` handles `CLOCK_REALTIME` (0) and `CLOCK_MONOTONIC` (1). It reads `CNTPCT_EL0` and `CNTFRQ_EL0`, which EL0 may read directly, and adds `boot_rtc_seconds` for real time. Any other clock falls back to `svc #19`.

Why a vDSO instead of a raw `svc #0` with the number in `x8`, as Linux does: the kernel can refuse every `svc` outside one known page, so injected code cannot make system calls on its own (in the spirit of OpenBSD `pinsyscalls`), and the number is part of the instruction, so it cannot be forged in a register.

## Who calls it, and what it calls

- `loader::load_elf` maps both pages into each new image. `Scheduler::fork` gets them through the copied page table.
- `platform` calls `vdso_set_boot_rtc_seconds` once at boot, before the first user process.
- `exception_handler_sync_el0` calls `svc_is_from_vdso`.
- `systemcalls/signals.rs` uses `SIGRETURN_TRAMPOLINE_VA` as the return address of a signal handler, so returning from the handler executes `svc #23` from inside the vDSO.
- On the user side, musl's patched `arch/aarch64/syscall_arch.h` and `src/thread/aarch64/clone.s` (under `userspace/libraries/libc/patches/musl/`) branch to the slots.
- It calls `memory` (`PageTable::map`, `kernel_va_to_pa`).

## Contracts

- **The addresses are ABI.** `VDSO_BASE_VA = 0x1000`, `VDSO_DATA_VA = 0x3000`, `VDSO_SLOT_SIZE = 8` and slot N = system call N are compiled into musl. Changing any of them breaks every binary.
- **Never renumber a system call.** `abi_verify.rs` fails the build if a constant in `systemcalls::numbers` changes. See [CLAUDE.md, "Contracts that are easy to break"](../../../CLAUDE.md#contracts-that-are-easy-to-break).
- **Slot count.** `VDSO_SLOT_COUNT` must stay above the highest system call number, and slot 447 must stay unassigned.
- **The physical pages are shared.** Every process maps the same two physical pages; the data page is written once (`vdso_set_boot_rtc_seconds`) before any process exists.

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | Instruction encodings, `generate_vdso_page`, `VDSO_PAGE`, `VdsoData`, mapping functions, `svc_is_from_vdso`. |
| [`abi_verify.rs`](abi_verify.rs) | `abi_frozen!` assertions for every system call number, the SVC encoding and the slot count. |

## Limitations

- Limitation: `boot_rtc_seconds` never changes after boot; the wall clock cannot be set (`sys_clock_settime` returns `EPERM`).
- Limitation: `pthread_cancel` cannot interrupt a thread blocked in a call, because the `svc` is in the vDSO, outside musl's cancellation window ([debt](../../../docs/debt/kernel-scheduler-signals.md)).
