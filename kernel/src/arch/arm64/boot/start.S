// Bazzulto OS — AArch64 kernel entry point (Rust version)
//
// This file is included via core::arch::global_asm! from src/arch/arm64/boot/mod.rs.
// It must be in .text._start so the linker script can force it to the top of .text.
//
// Limine boot contract:
//   - CPU at EL1, all interrupts masked (PSTATE.{D,A,I,F} = 1)
//   - MMU ON, TTBR1_EL1 active, HHDM mapped
//   - SPSel: undefined (rev 0) or 0 (rev 6+) — must set to 1
//   - x0-x29 = 0; x30 = 0 (must not return from entry)

.section .text._start, "ax", @progbits
.global _start

_start:
    // Select SP_EL1 as the active stack pointer.
    // ARM ARM D1.8.2: SPSel=1 → SP_EL1 (EL1h mode).
    // Required because exception entry at EL1 forces PSTATE.SP=1 (ARM ARM D1.10.1).
    msr spsel, #1

    // Set kernel stack. ADRP+ADD covers the full ±4 GB PC-relative range,
    // needed because embedded ELF blobs in .rodata may push .bss beyond ±1 MB.
    adrp x9, stack_top
    add  x9, x9, :lo12:stack_top
    mov  sp, x9

    // Paint the boot stack with KERNEL_STACK_PAINT (process/mod.rs) so
    // /proc/kstack can measure its deepest use.
    adrp x10, stack_bottom
    add  x10, x10, :lo12:stack_bottom
    mov  x11, #0x5afe
    movk x11, #0x5afe, lsl #16
    movk x11, #0x5afe, lsl #32
    movk x11, #0x5afe, lsl #48
1:  str  x11, [x10], #8
    cmp  x10, x9
    b.lo 1b

    // Clear frame pointer so stack traces terminate here.
    mov x29, #0

    // Call Rust kernel_main (extern "C" fn).
    bl kernel_main

    // kernel_main must not return. Halt permanently if it does.
.Lhalt:
    wfe
    b .Lhalt


// 64 KB kernel boot stack in BSS (zero-initialized, not in ELF file).
//
// 16 KiB was insufficient — the Btrfs driver's superblock parsing uses
// ~3 KiB of stack per call (BtrfsSuperblock has a 2 KiB sys_chunk_array),
// and nested function calls during mount pushed total usage past 16 KiB,
// corrupting BSS statics below stack_bottom.  64 KiB matches the per-process
// kernel stack size (KERNEL_STACK_SIZE in process/mod.rs).
//
// boot_stack_guard is a page that memory_init leaves unmapped, so an overflow
// faults (and vectors.S reports it) instead of overwriting the BSS below.
.section .bss
.balign 4096
.global boot_stack_guard
boot_stack_guard:
    .space 4096
.global stack_bottom
stack_bottom:
    .space 65536
.global stack_top
stack_top:
