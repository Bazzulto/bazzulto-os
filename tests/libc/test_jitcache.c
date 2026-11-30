/* Code written at run time: what a JIT does. The program writes two
 * instructions into a fresh page, synchronises the instruction cache with
 * __builtin___clear_cache (which reads CTR_EL0 and runs DC CVAU / IC IVAU
 * from EL0), makes the page executable and calls it. Without
 * SCTLR_EL1.UCT and UCI the first of those instructions traps and the
 * process dies of SIGILL. */
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>

int main(void)
{
    uint32_t *code = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (code == MAP_FAILED) {
        printf("FAIL mmap\n");
        return 1;
    }
    code[0] = 0x52800540; /* mov w0, #42 */
    code[1] = 0xd65f03c0; /* ret */
    __builtin___clear_cache((char *)code, (char *)(code + 2));
    if (mprotect(code, 4096, PROT_READ | PROT_EXEC) != 0) {
        printf("FAIL mprotect\n");
        return 1;
    }
    int result = ((int (*)(void))code)();
    if (result != 42) {
        printf("FAIL result %d\n", result);
        return 1;
    }
    printf("PASS test_jitcache\n");
    return 0;
}
