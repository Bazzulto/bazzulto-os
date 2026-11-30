#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include "syscall.h"

/* The kernel has no dirfd forms: a relative path needs AT_FDCWD. */
int faccessat(int fd, const char *filename, int amode, int flag)
{
	if (flag & ~(AT_EACCESS | AT_SYMLINK_NOFOLLOW)) return __syscall_ret(-EINVAL);
	if (fd != AT_FDCWD && filename[0] != '/') return __syscall_ret(-EBADF);
	return syscall(SYS_access, filename, amode);
}
