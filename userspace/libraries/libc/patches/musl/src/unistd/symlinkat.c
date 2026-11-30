#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include "syscall.h"

/* The kernel has no dirfd forms: a relative path needs AT_FDCWD. */
int symlinkat(const char *existing, int fd, const char *new)
{
	if (fd != AT_FDCWD && new[0] != '/') return __syscall_ret(-EBADF);
	return syscall(SYS_symlink, existing, new);
}
