// arch/arm64/exceptions/vectors.S — AArch64 exception vector table.
//
// ARM64 requires the vector table to be aligned to 2048 bytes (2^11).
// Each of the 16 entries occupies a fixed 128-byte (2^7) slot.
// Because the full save+restore frame is ~300 bytes, we cannot inline it;
// each slot is a single branch to a handler defined below the table.
//
// Table layout (offsets from VBAR_EL1):
//   0x000–0x17F  Group A: EL1 / SP_EL0  — unreachable (we always use SPSel=1)
//   0x200–0x37F  Group B: EL1 / SP_EL1  — kernel exceptions (active)
//   0x400–0x57F  Group C: EL0 / AArch64 — user-space exceptions (active)
//   0x600–0x77F  Group D: EL0 / AArch32 — 32-bit compat (unsupported)
//
// Reference: ARM ARM DDI 0487 D1.10.2 "Exception vectors".

// ---------------------------------------------------------------------------
// Exception frame layout (36 × 8 = 288 bytes)
//
// The layout below must match ExceptionFrame in exceptions/mod.rs exactly.
// A compile-time assertion in Rust verifies the size.
//
//   Offset  Contents
//   0x000   x0 – x1
//   0x010   x2 – x3
//   0x020   x4 – x5
//   0x030   x6 – x7
//   0x040   x8 – x9
//   0x050   x10– x11
//   0x060   x12– x13
//   0x070   x14– x15
//   0x080   x16– x17
//   0x090   x18– x19
//   0x0A0   x20– x21
//   0x0B0   x22– x23
//   0x0C0   x24– x25
//   0x0D0   x26– x27
//   0x0E0   x28– x29
//   0x0F0   x30 (link register / LR)
//   0x0F8   SP  (SP_EL1 for EL1 exceptions; SP_EL0 for EL0 exceptions)
//   0x100   ELR_EL1  (program counter at exception entry)
//   0x108   SPSR_EL1 (processor state at exception entry)
//   0x110   ESR_EL1  (exception syndrome)
//   0x118   FAR_EL1  (fault address)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// save_exception_frame — for exceptions taken from EL1 (Groups A and B)
//
// SP at offset 0x0F8 stores SP_EL1 *before* the frame was pushed, i.e. the
// kernel stack pointer that was active at the moment the exception fired.
// Reference: ARM ARM DDI 0487 D1.10.1 (exception stack pointer selection).
// ---------------------------------------------------------------------------
.macro save_exception_frame
    sub  sp,  sp,  #288
    stp  x0,  x1,  [sp, #0x000]
    stp  x2,  x3,  [sp, #0x010]
    stp  x4,  x5,  [sp, #0x020]
    stp  x6,  x7,  [sp, #0x030]
    stp  x8,  x9,  [sp, #0x040]
    stp  x10, x11, [sp, #0x050]
    stp  x12, x13, [sp, #0x060]
    stp  x14, x15, [sp, #0x070]
    stp  x16, x17, [sp, #0x080]
    stp  x18, x19, [sp, #0x090]
    stp  x20, x21, [sp, #0x0A0]
    stp  x22, x23, [sp, #0x0B0]
    stp  x24, x25, [sp, #0x0C0]
    stp  x26, x27, [sp, #0x0D0]
    stp  x28, x29, [sp, #0x0E0]
    str  x30,      [sp, #0x0F0]
    // SP_EL1 before frame push = current SP + 288.
    add  x9,  sp,  #288
    str  x9,       [sp, #0x0F8]
    mrs  x9,  elr_el1
    mrs  x10, spsr_el1
    mrs  x11, esr_el1
    mrs  x12, far_el1
    stp  x9,  x10, [sp, #0x100]
    stp  x11, x12, [sp, #0x110]
    // Pass frame pointer as first argument (x0) to the C/Rust handler.
    mov  x0,  sp
.endm

// ---------------------------------------------------------------------------
// save_exception_frame_el0 — for exceptions taken from EL0 (Group C)
//
// Identical to save_exception_frame except SP at offset 0x0F8 stores SP_EL0
// (the user-space stack pointer).  When the CPU takes an exception from EL0,
// it switches to SP_EL1 automatically; SP_EL0 is preserved and must be read
// via `mrs x9, sp_el0`.
// Reference: ARM ARM DDI 0487 D1.10.1.
// ---------------------------------------------------------------------------
.macro save_exception_frame_el0
    sub  sp,  sp,  #288
    stp  x0,  x1,  [sp, #0x000]
    stp  x2,  x3,  [sp, #0x010]
    stp  x4,  x5,  [sp, #0x020]
    stp  x6,  x7,  [sp, #0x030]
    stp  x8,  x9,  [sp, #0x040]
    stp  x10, x11, [sp, #0x050]
    stp  x12, x13, [sp, #0x060]
    stp  x14, x15, [sp, #0x070]
    stp  x16, x17, [sp, #0x080]
    stp  x18, x19, [sp, #0x090]
    stp  x20, x21, [sp, #0x0A0]
    stp  x22, x23, [sp, #0x0B0]
    stp  x24, x25, [sp, #0x0C0]
    stp  x26, x27, [sp, #0x0D0]
    stp  x28, x29, [sp, #0x0E0]
    str  x30,      [sp, #0x0F0]
    // SP_EL0 = user stack pointer at the moment of exception.
    mrs  x9,  sp_el0
    str  x9,       [sp, #0x0F8]
    mrs  x9,  elr_el1
    mrs  x10, spsr_el1
    mrs  x11, esr_el1
    mrs  x12, far_el1
    stp  x9,  x10, [sp, #0x100]
    stp  x11, x12, [sp, #0x110]
    mov  x0,  sp
.endm

// ---------------------------------------------------------------------------
// restore_exception_frame — for return from EL1→EL1 exception
// ---------------------------------------------------------------------------
.macro restore_exception_frame
    // A handler may return with IRQs unmasked; an IRQ taken after the
    // ELR_EL1/SPSR_EL1 writes would overwrite them. ERET restores PSTATE.I
    // from SPSR_EL1 (ARM DDI 0487, D1.10.1).
    msr  daifset, #2
    ldp  x9,  x10, [sp, #0x100]
    msr  elr_el1,  x9
    msr  spsr_el1, x10
    ldp  x0,  x1,  [sp, #0x000]
    ldp  x2,  x3,  [sp, #0x010]
    ldp  x4,  x5,  [sp, #0x020]
    ldp  x6,  x7,  [sp, #0x030]
    ldp  x8,  x9,  [sp, #0x040]
    ldp  x10, x11, [sp, #0x050]
    ldp  x12, x13, [sp, #0x060]
    ldp  x14, x15, [sp, #0x070]
    ldp  x16, x17, [sp, #0x080]
    ldp  x18, x19, [sp, #0x090]
    ldp  x20, x21, [sp, #0x0A0]
    ldp  x22, x23, [sp, #0x0B0]
    ldp  x24, x25, [sp, #0x0C0]
    ldp  x26, x27, [sp, #0x0D0]
    ldp  x28, x29, [sp, #0x0E0]
    ldr  x30,      [sp, #0x0F0]
    add  sp,  sp,  #288
    eret
.endm

// ---------------------------------------------------------------------------
// restore_exception_frame_el0 — for return from EL1→EL0 exception
//
// Must also restore SP_EL0 before touching any GPRs that might have changed
// during a context switch.  SP_EL0 is written first (while x9 is still safe
// to use as a scratch register) so that subsequent GPR loads cannot clobber it.
// Reference: ARM ARM DDI 0487 D1.10.1.
// ---------------------------------------------------------------------------
.macro restore_exception_frame_el0
    // A handler may return with IRQs unmasked; an IRQ taken after the
    // ELR_EL1/SPSR_EL1 writes would overwrite them. ERET restores PSTATE.I
    // from SPSR_EL1 (ARM DDI 0487, D1.10.1).
    msr  daifset, #2
    ldp  x9,  x10, [sp, #0x100]
    msr  elr_el1,  x9
    msr  spsr_el1, x10
    // Restore SP_EL0 BEFORE any GPR loads overwrite x9.
    ldr  x9,       [sp, #0x0F8]
    msr  sp_el0,   x9
    ldp  x0,  x1,  [sp, #0x000]
    ldp  x2,  x3,  [sp, #0x010]
    ldp  x4,  x5,  [sp, #0x020]
    ldp  x6,  x7,  [sp, #0x030]
    ldp  x8,  x9,  [sp, #0x040]     // x9 overwritten — sp_el0 already written above
    ldp  x10, x11, [sp, #0x050]
    ldp  x12, x13, [sp, #0x060]
    ldp  x14, x15, [sp, #0x070]
    ldp  x16, x17, [sp, #0x080]
    ldp  x18, x19, [sp, #0x090]
    ldp  x20, x21, [sp, #0x0A0]
    ldp  x22, x23, [sp, #0x0B0]
    ldp  x24, x25, [sp, #0x0C0]
    ldp  x26, x27, [sp, #0x0D0]
    ldp  x28, x29, [sp, #0x0E0]
    ldr  x30,      [sp, #0x0F0]
    add  sp,  sp,  #288
    eret
.endm

// ---------------------------------------------------------------------------
// Exception Vector Table
// ---------------------------------------------------------------------------

.section .text.exception_vectors, "ax", @progbits
.global exception_vectors
.align 11                             // 2^11 = 2048-byte table alignment

exception_vectors:

// --- Group A: EL1 / SP_EL0 (unreachable — Bazzulto always uses SPSel=1) ---
.align 7
    b __exception_unexpected
.align 7
    b __exception_unexpected
.align 7
    b __exception_unexpected
.align 7
    b __exception_unexpected

// --- Group B: EL1 / SP_EL1 (kernel exceptions — active) ---
.align 7
    b __exception_sync_el1
.align 7
    b __exception_irq_el1
.align 7
    b __exception_unexpected           // FIQ — not used
.align 7
    b __exception_unexpected           // SError — not expected

// --- Group C: EL0 / AArch64 (user-space exceptions — active) ---
.align 7
    b __exception_sync_el0
.align 7
    b __exception_irq_el0
.align 7
    b __exception_unexpected           // FIQ — not used
.align 7
    b __exception_unexpected           // SError — not expected

// --- Group D: EL0 / AArch32 (32-bit compat — not supported) ---
.align 7
    b __exception_unexpected
.align 7
    b __exception_unexpected
.align 7
    b __exception_unexpected
.align 7
    b __exception_unexpected

// ---------------------------------------------------------------------------
// save_fp_state / restore_fp_state — FP/SIMD context around a Rust handler.
//
// The kernel is compiled with FP/SIMD enabled, so any handler may clobber
// v0–v31, and a handler may switch to another process whose code uses them.
// The interrupted context's registers are therefore parked on the kernel
// stack, directly below its ExceptionFrame, for the whole handler:
//
//   [sp, #0..512)   v0–v31 (16 bytes each)
//   [sp, #512]      FPCR      [sp, #520]  FPSR
//
// FP_STATE_BYTES in exceptions/mod.rs must match. x9 and x10 are scratch:
// both macros run while the general registers are saved in the frame. x0 (the
// frame pointer for the handler) is preserved.
//
// Reference: ARM ARM DDI 0487 §C1.2.5 (SIMD and FP registers), AAPCS64 §6.1.2.
// ---------------------------------------------------------------------------
.macro save_fp_state
    sub  sp,  sp,  #528
    stp  q0,  q1,  [sp, #0]
    stp  q2,  q3,  [sp, #32]
    stp  q4,  q5,  [sp, #64]
    stp  q6,  q7,  [sp, #96]
    stp  q8,  q9,  [sp, #128]
    stp  q10,  q11,  [sp, #160]
    stp  q12,  q13,  [sp, #192]
    stp  q14,  q15,  [sp, #224]
    stp  q16,  q17,  [sp, #256]
    stp  q18,  q19,  [sp, #288]
    stp  q20,  q21,  [sp, #320]
    stp  q22,  q23,  [sp, #352]
    stp  q24,  q25,  [sp, #384]
    stp  q26,  q27,  [sp, #416]
    stp  q28,  q29,  [sp, #448]
    stp  q30,  q31,  [sp, #480]
    mrs  x9,  fpcr
    mrs  x10, fpsr
    str  x9,  [sp, #512]
    str  x10, [sp, #520]
.endm

.macro restore_fp_state
    ldr  x9,  [sp, #512]
    ldr  x10, [sp, #520]
    msr  fpcr, x9
    msr  fpsr, x10
    ldp  q0,  q1,  [sp, #0]
    ldp  q2,  q3,  [sp, #32]
    ldp  q4,  q5,  [sp, #64]
    ldp  q6,  q7,  [sp, #96]
    ldp  q8,  q9,  [sp, #128]
    ldp  q10,  q11,  [sp, #160]
    ldp  q12,  q13,  [sp, #192]
    ldp  q14,  q15,  [sp, #224]
    ldp  q16,  q17,  [sp, #256]
    ldp  q18,  q19,  [sp, #288]
    ldp  q20,  q21,  [sp, #320]
    ldp  q22,  q23,  [sp, #352]
    ldp  q24,  q25,  [sp, #384]
    ldp  q26,  q27,  [sp, #416]
    ldp  q28,  q29,  [sp, #448]
    ldp  q30,  q31,  [sp, #480]
    add  sp,  sp,  #528
.endm

// ---------------------------------------------------------------------------
// check_kernel_stack — before an exception taken at EL1 pushes \bytes onto
// the kernel stack, check with AT S1E1W that the bytes just below SP and the
// lowest byte of the push are both mapped writable.
//
// A kernel stack that ran into its guard page would fault again on every
// push and walk down into whatever lies below the guard; branch to
// kernel_stack_overflow instead, which reports it from an emergency stack.
//
// x0 is parked in TPIDRRO_EL0 meanwhile: Bazzulto userspace never reads it
// and it is zeroed again before the handler runs. PAR_EL1 is not used
// anywhere else in the kernel. Interrupts are masked on exception entry, and
// AT reports a failed translation in PAR_EL1.F (bit 0) instead of faulting.
//
// Reference: ARM ARM DDI 0487 C5.5.6 (AT S1E1W), D17.2.113 (PAR_EL1).
// ---------------------------------------------------------------------------
.macro check_kernel_stack bytes
    msr  tpidrro_el0, x0
    mov  x0,  sp
    sub  x0,  x0,  #16
    at   s1e1w, x0
    isb
    mrs  x0,  par_el1
    tbnz x0,  #0,  kernel_stack_overflow
    mov  x0,  sp
    sub  x0,  x0,  #\bytes
    at   s1e1w, x0
    isb
    mrs  x0,  par_el1
    tbnz x0,  #0,  kernel_stack_overflow
    mrs  x0,  tpidrro_el0
    msr  tpidrro_el0, xzr
.endm

// ---------------------------------------------------------------------------
// Handler stubs — save frame, call Rust handler, restore frame.
//
// The Rust functions are declared `extern "C" fn` and take `*mut ExceptionFrame`.
// The frame pointer is passed in x0 by the `save_exception_frame` macro.
// ---------------------------------------------------------------------------

__exception_unexpected:
    save_exception_frame
    bl exception_handler_unexpected
    restore_exception_frame

__exception_sync_el1:
    check_kernel_stack 288
    save_exception_frame
    bl exception_handler_sync_el1
    restore_exception_frame

__exception_irq_el1:
    check_kernel_stack 816
    save_exception_frame
    save_fp_state
    bl exception_handler_irq_el1
    restore_fp_state
    restore_exception_frame

__exception_sync_el0:
    save_exception_frame_el0
    save_fp_state
    bl exception_handler_sync_el0
    restore_fp_state
    restore_exception_frame_el0

__exception_irq_el0:
    save_exception_frame_el0
    save_fp_state
    bl exception_handler_irq_el0
    restore_fp_state
    restore_exception_frame_el0

// ---------------------------------------------------------------------------
// kernel_stack_overflow — entered from check_kernel_stack with x0 lost and SP
// unusable. Moves to this CPU's emergency stack (KERNEL_STACK_OVERFLOW_STACKS,
// KERNEL_STACK_OVERFLOW_STACK_BYTES each, CPU index from MPIDR_EL1.Aff0),
// builds an ExceptionFrame whose SP field is the overflowed SP and reports it.
// Does not return.
// ---------------------------------------------------------------------------
kernel_stack_overflow:
    mov  x0,  sp
    msr  tpidrro_el0, x0
    mrs  x0,  mpidr_el1
    and  x0,  x0,  #3                 // MAX_CPUS - 1
    add  x0,  x0,  #1
    lsl  x0,  x0,  #14                // (CPU + 1) × 16 KiB: top of its stack
    mov  sp,  x0
    adrp x0,  KERNEL_STACK_OVERFLOW_STACKS
    add  x0,  x0,  :lo12:KERNEL_STACK_OVERFLOW_STACKS
    add  sp,  sp,  x0
    save_exception_frame
    mrs  x9,  tpidrro_el0
    msr  tpidrro_el0, xzr
    str  x9,  [sp, #0x0F8]
    bl   exception_handler_kernel_stack_overflow

// ---------------------------------------------------------------------------
// fork_child_resume — entry point for newly forked child processes.
//
// The scheduler context-switches to a forked child with SP at the copy of the
// parent's saved FP state, which sits directly below the copy of the parent's
// ExceptionFrame (x0 already 0, the child's fork() return value). This is the
// tail of __exception_sync_el0, so the child resumes exactly like the parent.
// ---------------------------------------------------------------------------
.global fork_child_resume
fork_child_resume:
    restore_fp_state
    restore_exception_frame_el0
