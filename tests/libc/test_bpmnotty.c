/* A binary started without a terminal is denied without a prompt. The
 * child leaves the shell's session with setsid(), so the terminal no longer
 * controls it, and then runs a program that has no permission record. With
 * nobody able to answer, permissiond must refuse at once (exec fails with
 * EPERM) instead of leaving the child blocked in exec for ever. */
#include <errno.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    const char *program = argc > 1 ? argv[1] : "/data/test/test_hello";
    pid_t child = fork();
    if (child == 0) {
        if (setsid() < 0)
            _exit(2);
        execl(program, program, (char *)NULL);
        _exit(errno == EPERM ? 3 : 4);
    }
    int status = 0;
    waitpid(child, &status, 0);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 3) {
        printf("FAIL child status %#x, expected exit 3 (EPERM)\n", status);
        return 1;
    }
    printf("PASS test_bpmnotty\n");
    return 0;
}
