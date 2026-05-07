/* bazzulto/diagnostics.h — Bazzulto System Library (BSL) diagnostic API.
 *
 * Provides Bazzulto-specific functions not available through POSIX / musl libc.
 * Link with -lbsl to use these functions.
 */

#ifndef BAZZULTO_DIAGNOSTICS_H
#define BAZZULTO_DIAGNOSTICS_H

#ifdef __cplusplus
extern "C" {
#endif

/* Print an informational message to stdout, followed by a newline. */
void bzl_print_info(const char *message);

/* Print an error message to stderr, followed by a newline. */
void bzl_print_error(const char *message);

/* Return the Bazzulto OS version string (e.g., "0.6.1"). */
const char *bzl_version(void);

#ifdef __cplusplus
}
#endif

#endif /* BAZZULTO_DIAGNOSTICS_H */
