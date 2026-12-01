/* sys_spawn honours FD_CLOEXEC, as exec does.
 *
 * spawn (Bazzulto syscall 7) is fork + exec in one call: the new program
 * gets the caller's descriptors. It used to copy them all, so a service
 * that bzinit started inherited bzinit's control socket. Now a descriptor
 * marked close-on-exec stays behind, like with exec (POSIX.1-2017 exec,
 * posix_spawn).
 *
 * The program spawns itself. The parent puts at fixed numbers one
 * descriptor without the flag, one opened with O_CLOEXEC and one marked
 * later with fcntl(FD_CLOEXEC). spawn passes no arguments, so the child
 * knows it is the child by its working directory, which it inherits. It
 * reports with its exit status. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define BAZZULTO_SPAWN 7
#define SELF "/data/test/test_spawnfd"
#define CHILD_DIRECTORY "/home/user/spawnfd_t"
#define KEPT 20
#define CLOSED_AT_OPEN 21
#define CLOSED_LATER 22

static int is_open(int fd)
{
    return fcntl(fd, F_GETFD) != -1;
}

static int child(void)
{
    if (!is_open(KEPT)) return 11;
    if (is_open(CLOSED_AT_OPEN)) return 12;
    if (is_open(CLOSED_LATER)) return 13;
    /* The kept descriptor still works and shares the parent's offset. */
    char byte;
    if (read(KEPT, &byte, 1) != 1 || byte != 'E') return 14;
    return 0;
}

int main(void)
{
    char directory[128];
    if (getcwd(directory, sizeof(directory)) && strcmp(directory, CHILD_DIRECTORY) == 0) return child();

    int kept = open("/system/bin/sh", O_RDONLY);
    int closed_at_open = open("/system/bin/sh", O_RDONLY | O_CLOEXEC);
    int closed_later = open("/system/bin/sh", O_RDONLY);
    if (kept < 0 || closed_at_open < 0 || closed_later < 0
        || dup3(kept, KEPT, 0) != KEPT
        || dup3(closed_at_open, CLOSED_AT_OPEN, O_CLOEXEC) != CLOSED_AT_OPEN
        || dup2(closed_later, CLOSED_LATER) != CLOSED_LATER
        || fcntl(CLOSED_LATER, F_SETFD, FD_CLOEXEC) != 0) {
        printf("FAIL setup errno %d\n", errno);
        return 1;
    }
    char byte;
    read(KEPT, &byte, 1); /* 0x7f: the child reads 'E' next */

    mkdir(CHILD_DIRECTORY, 0755);
    if (chdir(CHILD_DIRECTORY) != 0) {
        printf("FAIL chdir errno %d\n", errno);
        return 1;
    }
    long pid = syscall(BAZZULTO_SPAWN, SELF, 0L);
    chdir("/");
    if (pid <= 0) {
        printf("FAIL spawn returned %ld errno %d\n", pid, errno);
        return 1;
    }
    int status = -1;
    pid_t reaped = waitpid(pid, &status, 0);
    rmdir(CHILD_DIRECTORY);
    if (reaped != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        printf("FAIL child status %d (exit %d)\n", status, WIFEXITED(status) ? WEXITSTATUS(status) : -1);
        return 1;
    }
    /* The parent keeps all three. */
    if (!is_open(KEPT) || !is_open(CLOSED_AT_OPEN) || !is_open(CLOSED_LATER)) {
        printf("FAIL parent lost a descriptor\n");
        return 1;
    }
    printf("PASS test_spawnfd\n");
    return 0;
}
