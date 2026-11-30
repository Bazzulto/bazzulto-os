/* A new program image must not start with FP/SIMD registers left behind by
 * another process or by the image it replaced (bz-3xv).
 *
 * The parent loads a pattern into v8-v31 and, without running any other
 * code in between, enters the kernel through the vDSO:
 *   1. SPAWN (slot 7): the kernel builds a new process whose first entry to
 *      EL0 goes through process_entry_trampoline_el0.
 *   2. EXEC (slot 16), in a forked child: the new image starts on the
 *      caller's kernel stack, above the FP/SIMD block saved at the svc.
 * Each new image runs this program again under the name check_name (a
 * spelling of the same path that only differs by a double slash: spawn
 * passes no arguments, only argv[0]); it saves v0-v31 before anything else
 * and exits 1 if one still holds the pattern.
 * The musl start-up code that runs before main does not use v8-v31. v8-v15
 * matter most: their low halves are callee-saved (AAPCS64 6.1.2), so kernel
 * code preserves them all the way to a context switch, which does not save
 * FP registers either.
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define VDSO_SLOT(number) (0x1000UL + (number) * 8)
#define SLOT_SPAWN 7
#define SLOT_EXEC  16
#define PATTERN    0x5a5aa5a5f00dfaceULL

static const char check_name[] = "/data/test//test_fpleak";

/* Load PATTERN + n into both halves of vn for n = 8..31, then call the
 * vDSO slot with x0..x2 as arguments. */
static long call_with_pattern(unsigned long slot, long a0, long a1, long a2)
{
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    register long x2 __asm__("x2") = a2;
    register unsigned long x16 __asm__("x16") = slot;
    __asm__ __volatile__(
        "ldr x9, =%c[pattern]\n"
#define FILL(n) "add x10, x9, #" #n "\n dup v" #n ".2d, x10\n"
        FILL(8) FILL(9) FILL(10) FILL(11) FILL(12) FILL(13) FILL(14) FILL(15)
        FILL(16) FILL(17) FILL(18) FILL(19) FILL(20) FILL(21) FILL(22) FILL(23)
        FILL(24) FILL(25) FILL(26) FILL(27) FILL(28) FILL(29) FILL(30) FILL(31)
        "blr x16\n"
        : "+r"(x0), "+r"(x1), "+r"(x2), "+r"(x16)
        : [pattern] "i"(PATTERN)
        : "x9", "x10", "x30", "memory",
          "v8", "v9", "v10", "v11", "v12", "v13", "v14", "v15",
          "v16", "v17", "v18", "v19", "v20", "v21", "v22", "v23",
          "v24", "v25", "v26", "v27", "v28", "v29", "v30", "v31");
    return x0;
}

static uint64_t saved[32][2];

/* Must run before any other code in main of a new image. */
static inline __attribute__((always_inline)) void save_vector_registers(void)
{
    __asm__ __volatile__(
        "stp q0, q1, [%0, #0]\n stp q2, q3, [%0, #32]\n"
        "stp q4, q5, [%0, #64]\n stp q6, q7, [%0, #96]\n"
        "stp q8, q9, [%0, #128]\n stp q10, q11, [%0, #160]\n"
        "stp q12, q13, [%0, #192]\n stp q14, q15, [%0, #224]\n"
        "stp q16, q17, [%0, #256]\n stp q18, q19, [%0, #288]\n"
        "stp q20, q21, [%0, #320]\n stp q22, q23, [%0, #352]\n"
        "stp q24, q25, [%0, #384]\n stp q26, q27, [%0, #416]\n"
        "stp q28, q29, [%0, #448]\n stp q30, q31, [%0, #480]\n"
        : : "r"(saved) : "memory");
}

static int registers_hold_pattern(void)
{
    int leaked = 0;
    for (int n = 0; n < 32; n++) {
        for (int half = 0; half < 2; half++) {
            uint64_t value = saved[n][half];
            if (value >= PATTERN + 8 && value <= PATTERN + 31) {
                printf("FAIL test_fpleak v%d holds %#llx\n", n, (unsigned long long)value);
                leaked = 1;
            }
        }
    }
    return leaked;
}

int main(int argc, char **argv)
{
    save_vector_registers();
    if (argc > 0 && strcmp(argv[0], check_name) == 0)
        return registers_hold_pattern();

    /* 1. A spawned process, first entered through the trampoline. */
    long spawned = call_with_pattern(VDSO_SLOT(SLOT_SPAWN), (long)check_name, 0, 0);
    int status = -1;
    if (spawned <= 0 || waitpid((pid_t)spawned, &status, 0) != spawned
        || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        printf("FAIL test_fpleak spawn %ld status %#x\n", spawned, status);
        return 1;
    }

    /* 2. exec: the new image replaces the caller on the same kernel stack. */
    pid_t child = fork();
    if (child == 0) {
        char *check_argv[] = { (char *)check_name, NULL };
        extern char **environ;
        call_with_pattern(VDSO_SLOT(SLOT_EXEC), (long)check_name, (long)check_argv, (long)environ);
        _exit(2);
    }
    status = -1;
    if (child < 0 || waitpid(child, &status, 0) != child
        || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        printf("FAIL test_fpleak exec status %#x\n", status);
        return 1;
    }

    printf("PASS test_fpleak\n");
    return 0;
}
