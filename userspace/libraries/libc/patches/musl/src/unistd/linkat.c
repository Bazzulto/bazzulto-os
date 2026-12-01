#include <unistd.h>
#include "syscall.h"

/* Upstream musl's linkat; overlaid since the kernel gained the entry, to
 * replace an older overlay that had no dirfd support. */
int linkat(int fd1, const char *existing, int fd2, const char *new, int flag)
{
	return syscall(SYS_linkat, fd1, existing, fd2, new, flag);
}
