#include <unistd.h>
#include "syscall.h"

/* Upstream musl's symlinkat; overlaid since the kernel gained the entry, to
 * replace an older overlay that had no dirfd support. */
int symlinkat(const char *existing, int fd, const char *new)
{
	return syscall(SYS_symlinkat, existing, fd, new);
}
