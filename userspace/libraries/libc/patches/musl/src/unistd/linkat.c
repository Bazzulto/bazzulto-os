#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include "syscall.h"

/* The kernel has no dirfd forms: a relative path needs AT_FDCWD.
 * link already follows a final symlink, as AT_SYMLINK_FOLLOW asks. */
int linkat(int fd1, const char *existing, int fd2, const char *new, int flag)
{
	if (flag & ~AT_SYMLINK_FOLLOW) return __syscall_ret(-EINVAL);
	if ((fd1 != AT_FDCWD && existing[0] != '/') || (fd2 != AT_FDCWD && new[0] != '/'))
		return __syscall_ret(-EBADF);
	return syscall(SYS_link, existing, new);
}
