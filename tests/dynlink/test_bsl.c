/* test_bsl.c — verify dynamic linking with libbsl.so.1 + libc.so.
 *
 * Tests that both libc and libbsl are resolved by the dynamic linker.
 * Exercises: printf (libc), bzl_print_info (libbsl), bzl_version (libbsl).
 */
#include <stdio.h>
#include <string.h>
#include <bazzulto/diagnostics.h>

int main(void) {
    printf("libc printf: ok\n");
    bzl_print_info("libbsl bzl_print_info: ok");

    const char *ver = bzl_version();
    printf("BSL version: %s\n", ver);
    if (strcmp(ver, BZL_VERSION) != 0) {
        puts("FAIL test_bsl: version mismatch");
        return 1;
    }

    puts("PASS test_bsl");
    return 0;
}
