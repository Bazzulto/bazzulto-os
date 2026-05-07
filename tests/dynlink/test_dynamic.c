/* test_dynamic.c — verify dynamic linking with musl libc.
 *
 * This is the simplest possible dynamically linked program.
 * If it prints "PASS test_dynamic", the entire dynamic linking chain works:
 *   kernel PT_INTERP → ld-bazzulto.so.1 → resolves libc.so → runs main().
 */
#include <stdio.h>

int main(void) {
    puts("PASS test_dynamic");
    return 0;
}
