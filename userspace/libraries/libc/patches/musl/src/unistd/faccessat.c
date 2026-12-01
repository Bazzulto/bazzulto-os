#include <unistd.h>
#include <fcntl.h>
#include "syscall.h"

/* The kernel's faccessat takes the flags (AT_EACCESS, AT_SYMLINK_NOFOLLOW)
 * itself, as Linux's faccessat2 does, so musl's emulation of AT_EACCESS
 * with a child process is not needed. */
int faccessat(int fd, const char *filename, int amode, int flag)
{
	return syscall(SYS_faccessat, fd, filename, amode, flag);
}
