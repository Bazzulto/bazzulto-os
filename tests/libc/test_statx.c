/* statx(fd, "", AT_EMPTY_PATH) works on any open descriptor, as on Linux.
 *
 * It used to resolve only descriptors backed by an inode, so a pipe failed
 * with EBADF while fstat of the same descriptor worked. Now both report
 * the same file: a FIFO for a pipe, a socket for a socket, a character
 * device for the terminal, a regular file for a file. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

/* statx and fstat of `fd` agree, and the type is `type` (S_IFMT bits). */
static void check_descriptor(const char *what, int fd, unsigned type)
{
    struct statx extended;
    struct stat plain;
    errno = 0;
    if (statx(fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS, &extended) != 0) {
        printf("FAIL statx of %s: errno %d\n", what, errno);
        failures++;
        return;
    }
    CHECK(fstat(fd, &plain) == 0);
    if ((extended.stx_mode & S_IFMT) != type || (plain.st_mode & S_IFMT) != type) {
        printf("FAIL %s: statx mode %o, fstat mode %o, expected type %o\n",
               what, extended.stx_mode, plain.st_mode, type);
        failures++;
    }
}

int main(void)
{
    int pipe_fds[2];
    CHECK(pipe(pipe_fds) == 0);
    check_descriptor("pipe read end", pipe_fds[0], S_IFIFO);
    check_descriptor("pipe write end", pipe_fds[1], S_IFIFO);

    int sockets[2];
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sockets) == 0);
    check_descriptor("socket", sockets[0], S_IFSOCK);

    check_descriptor("terminal", 0, S_IFCHR);

    int file = open("/system/bin/sh", O_RDONLY);
    CHECK(file >= 0);
    check_descriptor("regular file", file, S_IFREG);

    /* A closed descriptor: EBADF. */
    struct statx extended;
    close(file);
    errno = 0;
    CHECK(statx(file, "", AT_EMPTY_PATH, STATX_BASIC_STATS, &extended) == -1 && errno == EBADF);

    if (failures == 0) {
        printf("PASS test_statx\n");
        return 0;
    }
    printf("FAIL test_statx: %d failures\n", failures);
    return 1;
}
