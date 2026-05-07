/* Minimal test: links libbsl but only calls libc puts.
 * If this prints "ok", the issue is in BSL function calls.
 * If this doesn't print, the issue is in loading libbsl.so.1 itself.
 */
#include <stdio.h>

int main(void) {
    puts("PASS test_bsl_minimal");
    return 0;
}
