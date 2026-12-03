// drivers/pl031.rs - PL031 Real Time Clock driver.
//
// The PL031 provides a 32-bit count of seconds; firmware and QEMU keep it
// at seconds since the Unix epoch. The Arm platform baseline assumes no
// RTC at all (docs/specs/arm-platform-baseline.md §10): the kernel uses a
// PL031 only when the devicetree has an `arm,pl031` node, and only when
// the bootloader gave no boot time (`platform::init`).
//
// Reference: ARM PL031 TRM DDI 0224B.
//
// Register map (offsets from base address):
//   0x000  RTCDR   — Data Register (read: current time in seconds, 32-bit)
//   0x004  RTCMR   — Match Register (for alarm interrupt, unused here)
//   0x008  RTCLR   — Load Register  (write: set current time)
//   0x00C  RTCCR   — Control Register (bit 0: enable; write 1 to enable)
//   0x010  RTCIMSC — Interrupt Mask Set/Clear
//   0x014  RTCRIS  — Raw Interrupt Status
//   0x018  RTCMIS  — Masked Interrupt Status
//   0x01C  RTCICR  — Interrupt Clear Register

// ---------------------------------------------------------------------------
// PL031 driver struct
// ---------------------------------------------------------------------------

/// Driver for the ARM PL031 Real Time Clock.
///
/// Holds the HHDM-mapped virtual base address of the device's register block.
pub struct Pl031Rtc {
    base_virt: usize,
}

impl Pl031Rtc {
    /// The PL031 whose registers start at physical `physical_base` (from
    /// the devicetree), reached through the HHDM.
    pub fn new(hhdm_offset: u64, physical_base: u64) -> Self {
        Self {
            base_virt: (physical_base + hhdm_offset) as usize,
        }
    }

    /// Enable the RTC by writing 1 to RTCCR bit 0.
    ///
    /// Must be called once after construction before `read_seconds()` is used.
    ///
    /// Reference: PL031 TRM DDI 0224B §3.3.4 "RTCCR register".
    pub fn enable(&self) {
        unsafe {
            core::ptr::write_volatile((self.base_virt + 0x00C) as *mut u32, 1);
        }
    }

    /// Read the current time in seconds since Unix epoch from RTCDR.
    ///
    ///
    /// Reference: PL031 TRM DDI 0224B §3.3.1 "RTCDR register".
    pub fn read_seconds(&self) -> u32 {
        unsafe {
            core::ptr::read_volatile((self.base_virt + 0x000) as *const u32)
        }
    }
}
