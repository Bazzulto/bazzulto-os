// arch/arm64/user_access.rs — the only instructions that touch user memory
// on behalf of a system call.
//
// Why: a user pointer can be checked for range (below USER_ADDR_LIMIT) but
// not for being mapped, because another thread may unmap it at any time.
// So the kernel just tries the access. If the page is demand-paged or
// copy-on-write, `exception_handler_sync_el1` serves the fault and the
// instruction runs again. If it cannot be served, the handler looks the
// faulting instruction up here (`redirect_faulting_user_access`): when it
// is one of the two below, execution goes on at `user_access_fault`, which
// returns how many bytes were left, and the system call returns EFAULT. A
// fault on any other kernel instruction is still a kernel bug and halts.
// This is Linux's exception table (`extable`) reduced to two entries.
//
// The accesses are LDTRB / STTRB, the "unprivileged" forms: executed at EL1
// they are checked against the EL0 permissions of the page (ARM DDI 0487,
// C6.2, the LDTRB and STTRB instruction descriptions), so even a pointer
// that slipped past the range check cannot read or write kernel memory.
// This holds while PSTATE.UAO is 0, which the kernel never changes.
//
// The copy is byte by byte: the kernel does not know whether SCTLR_EL1.A
// (alignment checking) is set by the boot loader, and an unaligned LDTR
// would then fault for a reason that is not the user's.
// ponytail: byte loop, a few cycles per byte; copy aligned doublewords if
// a profile ever shows large read()/write() calls.

core::arch::global_asm!(
    ".section .text.user_access, \"ax\"",
    ".balign 4",
    // usize user_access_copy_from(kernel destination x0, user source x1,
    //                             length x2) -> bytes not copied
    ".global user_access_copy_from",
    "user_access_copy_from:",
    "    cbz   x2, 2f",
    "1:",
    ".global user_access_load_instruction",
    "user_access_load_instruction:",
    "    ldtrb w3, [x1]",
    "    strb  w3, [x0], #1",
    "    add   x1, x1, #1",
    "    sub   x2, x2, #1",
    "    cbnz  x2, 1b",
    "2:",
    "    mov   x0, x2",
    "    ret",
    // usize user_access_copy_to(user destination x0, kernel source x1,
    //                           length x2) -> bytes not copied
    ".global user_access_copy_to",
    "user_access_copy_to:",
    "    cbz   x2, 2f",
    "1:",
    "    ldrb  w3, [x1], #1",
    ".global user_access_store_instruction",
    "user_access_store_instruction:",
    "    sttrb w3, [x0]",
    "    add   x0, x0, #1",
    "    sub   x2, x2, #1",
    "    cbnz  x2, 1b",
    "2:",
    "    mov   x0, x2",
    "    ret",
    // Landing point of a fault that could not be served. Both routines are
    // leaf functions, so x30 still holds the caller's return address, and
    // x2 still counts the byte that faulted: the exception entry saved
    // x0-x30 in the ExceptionFrame and the return restores them.
    ".global user_access_fault",
    "user_access_fault:",
    "    mov   x0, x2",
    "    ret",
    ".text",
);

extern "C" {
    fn user_access_copy_from(kernel_destination: *mut u8, user_source: *const u8, length: usize) -> usize;
    fn user_access_copy_to(user_destination: *mut u8, kernel_source: *const u8, length: usize) -> usize;
    static user_access_load_instruction: u8;
    static user_access_store_instruction: u8;
    static user_access_fault: u8;
}

/// Copy `destination.len()` bytes from user address `source`. Returns false
/// when a page could not be read. The caller checks the range first.
pub unsafe fn copy_bytes_from_user(destination: &mut [u8], source: *const u8) -> bool {
    user_access_copy_from(destination.as_mut_ptr(), source, destination.len()) == 0
}

/// Copy `source` to user address `destination`. Returns false when a page
/// could not be written. The caller checks the range first.
pub unsafe fn copy_bytes_to_user(destination: *mut u8, source: &[u8]) -> bool {
    user_access_copy_to(destination, source.as_ptr(), source.len()) == 0
}

/// Called by `exception_handler_sync_el1` for a data abort it could not
/// serve. ELR_EL1 of a synchronous data abort is the address of the
/// instruction that faulted (ARM DDI 0487, D1.10.1, preferred exception
/// return address), so it identifies the access. Returns true when the
/// frame now resumes at `user_access_fault`.
pub fn redirect_faulting_user_access(frame: &mut super::exceptions::ExceptionFrame) -> bool {
    let (load, store, fault) = unsafe {
        (
            &user_access_load_instruction as *const u8 as u64,
            &user_access_store_instruction as *const u8 as u64,
            &user_access_fault as *const u8 as u64,
        )
    };
    if frame.elr == load || frame.elr == store {
        frame.elr = fault;
        return true;
    }
    false
}
