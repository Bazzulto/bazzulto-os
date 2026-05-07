/* bazzulto/system.h — Bazzulto System Library (BSL) system-level API.
 *
 * Provides access to Bazzulto-specific syscalls not available through POSIX.
 * Link with -lbsl to use these functions.
 */

#ifndef BAZZULTO_SYSTEM_H
#define BAZZULTO_SYSTEM_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Query disk information.  Writes disk stats into `buf` (array of uint64_t).
 * Returns 0 on success, negative errno on failure. */
int64_t bzl_disk_info(uint64_t *buf);

/* Request a machine reboot.  Returns 0 on success, -EPERM if not root. */
int64_t bzl_machine_reboot(void);

/* Request a machine power-off.  Returns 0 on success, -EPERM if not root. */
int64_t bzl_machine_poweroff(void);

/* Map the framebuffer into the calling process.
 * Writes framebuffer metadata into `info` (array of uint64_t).
 * Returns 0 on success, negative errno on failure. */
int64_t bzl_framebuffer_map(uint64_t *info);

#ifdef __cplusplus
}
#endif

#endif /* BAZZULTO_SYSTEM_H */
