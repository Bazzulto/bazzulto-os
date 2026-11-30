/* A system call outside the vDSO page kills the caller with SIGSYS, and the
 * vDSO pages cannot be made writable, replaced or unmapped. */
#include <signal.h>
#include <sys/mman.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static long raw_getpid(void)
{
    register long x0 __asm__("x0");
    register long x8 __asm__("x8") = 17; /* Bazzulto GETPID */
    __asm__ __volatile__("svc #0" : "=r"(x0) : "r"(x8) : "memory");
    return x0;
}

int main(void)
{
    void *vdso_code = (void *)0x1000, *vdso_data = (void *)0x3000;
    if (mprotect(vdso_code, 4096, PROT_READ | PROT_WRITE | PROT_EXEC) == 0
        || mprotect(vdso_data, 4096, PROT_READ | PROT_WRITE) == 0
        || mmap(vdso_code, 4096, PROT_READ | PROT_WRITE | PROT_EXEC,
                MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0) != MAP_FAILED
        || munmap(vdso_code, 4096) == 0) {
        printf("FAIL test_rawsvc vdso remapped\n");
        return 1;
    }

    pid_t child = fork();
    if (child == 0) {
        raw_getpid();
        _exit(0);
    }
    int status = 0;
    waitpid(child, &status, 0);
    if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGSYS) {
        printf("FAIL test_rawsvc status %#x\n", status);
        return 1;
    }
    printf("PASS test_rawsvc child\n");
    fflush(stdout);
    printf("FAIL test_rawsvc survived pid %ld\n", raw_getpid());
    return 1;
}
