// arch/arm64/cpu.rs - Facts about the processing element the kernel runs on.
//
// Limine base revision 6 enters the kernel at EL1, or at EL2 with the
// Virtualization Host Extensions on (FEAT_VHE, HCR_EL2.{E2H,TGE} = 1) when
// the bootloader itself ran at EL2 (Limine PROTOCOL.md "Machine State at
// Entry", aarch64). Arm BBR DEN0044 §6.3.1.1 makes EL2 the normal case on
// physical machines. Almost all kernel code is the same at both levels,
// because under VHE the *_EL1 register names reach the EL2 registers; the
// few places that differ (the timer, the GICv3 system register enable, the
// PSCI conduit) ask `kernel_runs_at_el2`.

/// The exception level the kernel runs at: 1 or 2.
///
/// `CurrentEL` bits [3:2] hold the level (ARM ARM DDI 0487 §C5.2.1).
pub fn current_exception_level() -> u8 {
    let current_el: u64;
    // SAFETY: reading CurrentEL has no side effect and is allowed at EL1+.
    unsafe { core::arch::asm!("mrs {}, CurrentEL", out(reg) current_el, options(nomem, nostack)) };
    ((current_el >> 2) & 0b11) as u8
}

/// True when Limine entered the kernel at EL2 (with VHE, the only EL2
/// entry base revision 6 allows).
pub fn kernel_runs_at_el2() -> bool {
    current_exception_level() == 2
}

/// This PE's affinity, `MPIDR_EL1` Aff3:Aff2:Aff1:Aff0 packed as the GICv3
/// `GICR_TYPER.Affinity_Value` and the devicetree `/cpus/cpu@` `reg` pack
/// them: Aff3 in bits [31:24], then Aff2, Aff1, Aff0 (ARM ARM DDI 0487
/// §D19.2.101 MPIDR_EL1; GIC IHI 0069 §12.11.36 GICR_TYPER).
pub fn affinity() -> u32 {
    let mpidr: u64;
    // SAFETY: reading MPIDR_EL1 has no side effect.
    unsafe { core::arch::asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack)) };
    let aff3 = ((mpidr >> 32) & 0xFF) as u32;
    (aff3 << 24) | (mpidr & 0x00FF_FFFF) as u32
}
