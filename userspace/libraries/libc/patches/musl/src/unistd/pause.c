#include <unistd.h>
#include "syscall.h"

int pause(void)
{
	/* Bazzulto: no pause system call, and ppoll's NULL timeout would be read
	   as 0 ms; poll with no descriptors and a negative timeout waits for a
	   signal. */
	return syscall_cp(SYS_poll, 0, 0, -1);
}
