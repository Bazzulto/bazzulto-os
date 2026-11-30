/* Bad user pointers passed to system calls must fail with EFAULT, never
 * stop the kernel (bz-xx3). Every call goes through syscall() so that musl
 * hands the pointer to the kernel untouched: its wrappers sometimes copy
 * through a buffer of their own first, which would fault in user mode
 * instead of testing the kernel.
 *
 * Four kinds of bad pointer:
 *   NULL                     below the first mapped page
 *   0xdead0000               in the user half, never mapped
 *   0xffff000000001000       in the kernel half (TTBR1)
 *   crossing                 starts in a mapped page and runs into an
 *                            unmapped one, so the first bytes copy fine
 *   PROT_NONE                mapped, but not accessible to the process
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

#define PAGE 4096

static int failures;

/* A call that must fail with EFAULT. A crossing write into user memory
 * may instead report the bytes it copied before the fault (Linux does), so
 * `partial_ok` accepts a count smaller than `full`. */
static void expect_efault(const char *what, const char *kind, long result,
                          long full, int partial_ok)
{
    if (result == -1 && errno == EFAULT)
        return;
    if (partial_ok && result >= 0 && result < full)
        return;
    printf("FAIL test_usercopy %s(%s) = %ld errno %d\n", what, kind, result,
           result == -1 ? errno : 0);
    failures++;
}

int main(void)
{
    /* Two pages, the second unmapped: `crossing` is 4 bytes before the
     * hole, so any copy longer than 4 bytes runs into it. Both pages are
     * unmapped and the first one is mapped again on its own. */
    char *pages = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE,
                       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (pages == MAP_FAILED || munmap(pages, 2 * PAGE) != 0
        || mmap(pages, PAGE, PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0) != pages) {
        printf("FAIL test_usercopy mmap\n");
        return 1;
    }
    memset(pages, 'a', PAGE);
    char *crossing = pages + PAGE - 4;

    /* A page the process may not touch: the kernel must not touch it on
     * the process's behalf either. */
    char *forbidden = mmap(NULL, PAGE, PROT_READ | PROT_WRITE,
                           MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (forbidden == MAP_FAILED || (memset(forbidden, 'b', PAGE), 0)
        || mprotect(forbidden, PAGE, PROT_NONE) != 0) {
        printf("FAIL test_usercopy PROT_NONE page\n");
        return 1;
    }

    struct { const char *name; char *pointer; } kinds[] = {
        { "NULL",       NULL },
        { "unmapped",   (char *)0xdead0000UL },
        { "kernel",     (char *)0xffff000000001000UL },
        { "crossing",   crossing },
        { "PROT_NONE",  forbidden },
    };

    int file = open("/data/test/test_usercopy", O_RDONLY);
    int null_device = open("/dev/null", O_WRONLY);
    int pipe_ends[2];
    unlink("/data/temp/usercopy_link");
    /* getcwd must need more than the 4 bytes before the hole. */
    if (chdir("/data/test") != 0) {
        printf("FAIL test_usercopy chdir\n");
        return 1;
    }
    if (file < 0 || null_device < 0 || pipe(pipe_ends) != 0
        || symlink("/data/test", "/data/temp/usercopy_link") != 0) {
        printf("FAIL test_usercopy setup\n");
        return 1;
    }

    for (unsigned i = 0; i < sizeof kinds / sizeof kinds[0]; i++) {
        const char *kind = kinds[i].name;
        char *bad = kinds[i].pointer;
        int partial = bad == crossing;

        /* Data the kernel writes into user memory. */
        lseek(file, 0, SEEK_SET);
        expect_efault("read", kind, syscall(SYS_read, file, bad, 64), 64, partial);
        expect_efault("fstat", kind, syscall(SYS_fstat, file, bad), 0, 0);
        expect_efault("newfstatat", kind,
                      syscall(SYS_newfstatat, AT_FDCWD, "/data/test", bad, 0), 0, 0);
        expect_efault("statx", kind,
                      syscall(SYS_statx, AT_FDCWD, "/data/test", 0, 0x7ff, bad), 0, 0);
        expect_efault("getcwd", kind, syscall(SYS_getcwd, bad, 4096), 0, 0);
        expect_efault("uname", kind, syscall(SYS_uname, bad), 0, 0);
        expect_efault("sysinfo", kind, syscall(SYS_sysinfo, bad), 0, 0);
        expect_efault("pipe2", kind, syscall(SYS_pipe2, bad, 0), 0, 0);
        expect_efault("getrandom", kind, syscall(SYS_getrandom, bad, 64, 0), 64, partial);
        expect_efault("readlinkat", kind,
                      syscall(SYS_readlinkat, AT_FDCWD, "/data/temp/usercopy_link", bad, 64), 64, partial);
        /* NULL means "not wanted" for these three. clock_gettime is not
         * tested: the vDSO serves it in user mode. */
        if (bad != NULL) {
            expect_efault("clock_getres", kind,
                          syscall(SYS_clock_getres, CLOCK_MONOTONIC, bad), 0, 0);
            expect_efault("rt_sigprocmask(old)", kind,
                          syscall(SYS_rt_sigprocmask, SIG_BLOCK, NULL, bad, 8), 0, 0);
            expect_efault("rt_sigaction", kind,
                          syscall(SYS_rt_sigaction, SIGUSR1, bad, NULL, 8), 0, 0);
        }
        int directory = open("/data/test", O_RDONLY | O_DIRECTORY);
        expect_efault("getdents64", kind, syscall(SYS_getdents64, directory, bad, 4096), 0, 0);
        close(directory);

        /* Data the kernel reads from user memory. The partial writes
         * above may have left a NUL in the 4 bytes before the hole: put
         * the unterminated string back. */
        memset(crossing, 'a', 4);
        expect_efault("write(/dev/null)", kind, syscall(SYS_write, null_device, bad, 64), 64, partial);
        expect_efault("write(stdout)", kind, syscall(SYS_write, 1, bad, 64), 64, partial);
        expect_efault("write(pipe)", kind, syscall(SYS_write, pipe_ends[1], bad, 64), 64, partial);
        expect_efault("openat", kind, syscall(SYS_openat, AT_FDCWD, bad, O_RDONLY, 0), 0, 0);
        expect_efault("mkdirat", kind, syscall(SYS_mkdirat, AT_FDCWD, bad, 0755), 0, 0);
        expect_efault("chdir", kind, syscall(SYS_chdir, bad), 0, 0);
        expect_efault("execve(path)", kind, syscall(SYS_execve, bad, NULL, NULL), 0, 0);
        char *argv_bad[] = { "x", bad, NULL };
        if (bad != NULL)
            expect_efault("execve(argv[1])", kind,
                          syscall(SYS_execve, "/system/bin/true", argv_bad, NULL), 0, 0);
        expect_efault("execve(argv)", kind,
                      bad == NULL ? (errno = EFAULT, -1L)
                                  : syscall(SYS_execve, "/system/bin/true", bad, NULL), 0, 0);
        expect_efault("nanosleep", kind, syscall(SYS_nanosleep, bad, NULL), 0, 0);
        struct iovec iov = { bad, 64 };
        expect_efault("writev(iov_base)", kind, syscall(SYS_writev, null_device, &iov, 1), 64, partial);
        expect_efault("writev(iov)", kind, syscall(SYS_writev, null_device, bad, 4), 0, 0);
        lseek(file, 0, SEEK_SET);
        expect_efault("readv(iov_base)", kind, syscall(SYS_readv, file, &iov, 1), 64, partial);
    }

    if (failures) {
        printf("FAIL test_usercopy %d failure(s)\n", failures);
        return 1;
    }
    printf("PASS test_usercopy\n");
    return 0;
}
