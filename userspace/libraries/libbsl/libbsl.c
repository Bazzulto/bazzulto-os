/* libbsl.c — Bazzulto System Library (BSL) shared library implementation.
 *
 * This is the C implementation of libbsl.so.1, providing Bazzulto-specific
 * APIs to C/C++ programs.  All syscalls are routed through the vDSO page
 * at 0x1000 (same mechanism used by musl libc on Bazzulto).
 *
 * Build: aarch64-elf-gcc -shared -fPIC -nostdlib -o libbsl.so.1 libbsl.c
 */

/* ---------------------------------------------------------------------------
 * vDSO syscall interface
 *
 * The Bazzulto vDSO page at VA 0x1000 contains one slot per syscall:
 *   slot[N] = svc #N; ret   (8 bytes each, kernel/src/vdso/mod.rs)
 *
 * To invoke syscall N: branch to 0x1000 + N * 8 with args in x0-x5.
 * Return value in x0.
 * --------------------------------------------------------------------------- */

#include <bazzulto/diagnostics.h>

#define VDSO_BASE  0x1000UL
#define VDSO_SLOT  8UL

static inline long vdso_syscall1(long n, long a0) {
    register long x0 __asm__("x0") = a0;
    register long x16 __asm__("x16") = VDSO_BASE + (unsigned long)n * VDSO_SLOT;
    __asm__ __volatile__("blr x16"
        : "=r"(x0) : "r"(x16), "r"(x0) : "memory", "cc", "x30");
    return x0;
}

static inline long vdso_syscall2(long n, long a0, long a1) {
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    register long x16 __asm__("x16") = VDSO_BASE + (unsigned long)n * VDSO_SLOT;
    __asm__ __volatile__("blr x16"
        : "=r"(x0) : "r"(x16), "r"(x0), "r"(x1) : "memory", "cc", "x30");
    return x0;
}

static inline long vdso_syscall3(long n, long a0, long a1, long a2) {
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    register long x2 __asm__("x2") = a2;
    register long x16 __asm__("x16") = VDSO_BASE + (unsigned long)n * VDSO_SLOT;
    __asm__ __volatile__("blr x16"
        : "=r"(x0) : "r"(x16), "r"(x0), "r"(x1), "r"(x2) : "memory", "cc", "x30");
    return x0;
}

/* Syscall numbers (must match kernel/src/systemcalls/mod.rs). */
#define SYS_WRITE           1
#define SYS_DISK_INFO      28
#define SYS_FRAMEBUFFER_MAP 70
#define SYS_MACHINE_REBOOT 100
#define SYS_MACHINE_POWEROFF 101

/* ---------------------------------------------------------------------------
 * String helpers (no libc dependency)
 * --------------------------------------------------------------------------- */

static unsigned long bsl_strlen(const char *s) {
    unsigned long n = 0;
    while (s[n]) n++;
    return n;
}

/* ---------------------------------------------------------------------------
 * diagnostics.h implementation
 * --------------------------------------------------------------------------- */

void bzl_print_info(const char *message) {
    if (!message) return;
    unsigned long len = bsl_strlen(message);
    vdso_syscall3(SYS_WRITE, 1 /* stdout */, (long)message, (long)len);
    vdso_syscall3(SYS_WRITE, 1, (long)"\n", 1);
}

void bzl_print_error(const char *message) {
    if (!message) return;
    unsigned long len = bsl_strlen(message);
    vdso_syscall3(SYS_WRITE, 2 /* stderr */, (long)message, (long)len);
    vdso_syscall3(SYS_WRITE, 2, (long)"\n", 1);
}

const char *bzl_version(void) {
    return BZL_VERSION;
}

/* ---------------------------------------------------------------------------
 * system.h implementation
 * --------------------------------------------------------------------------- */

long bzl_disk_info(unsigned long *buf) {
    return vdso_syscall1(SYS_DISK_INFO, (long)buf);
}

long bzl_machine_reboot(void) {
    return vdso_syscall1(SYS_MACHINE_REBOOT, 0);
}

long bzl_machine_poweroff(void) {
    return vdso_syscall1(SYS_MACHINE_POWEROFF, 0);
}

long bzl_framebuffer_map(unsigned long *info) {
    return vdso_syscall1(SYS_FRAMEBUFFER_MAP, (long)info);
}
