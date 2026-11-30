#include <sys/stat.h>
#include "syscall.h"

/* musl makes a FIFO with mknod(S_IFIFO), which on AArch64 is mknodat. The
 * kernel has no mknodat (its slot returns ENOSYS) but a mkfifo system call
 * of its own, so the FIFO is made with that. */
int mkfifo(const char *path, mode_t mode)
{
	return syscall(SYS_mkfifo, path, mode);
}
