/* A Ctrl-C typed while the terminal's foreground process group has no
 * process left is not lost: the kernel holds it and sends it to the next
 * group made the foreground (kernel/src/drivers/tty.rs, "Signal
 * delivery"). That is the gap between a job's exit and its shell taking the
 * terminal back, made long on purpose here.
 *
 * Run by tests/run_qemu.py, which presses Ctrl-C 2 s after the command:
 *   test_emptyfg prime   only exits (the case before it grants the binary
 *                        permission, so that no prompt takes the Ctrl-C);
 *   test_emptyfg         makes an empty group the foreground for 4 s, then
 *                        takes the terminal back and expects the SIGINT. */
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t interrupted;

static void on_interrupt(int signal_number) { (void)signal_number; interrupted = 1; }

int main(int argc, char **argv)
{
    if (argc > 1 && strcmp(argv[1], "prime") == 0) {
        printf("PASS test_emptyfg prime\n");
        return 0;
    }
    signal(SIGINT, on_interrupt);
    /* tcsetpgrp from a background group sends SIGTTOU unless it is
     * ignored (POSIX.1-2017 tcsetpgrp), as every shell does. */
    signal(SIGTTOU, SIG_IGN);

    /* A child in a group of its own, made the foreground while it lives:
     * tcsetpgrp needs the group to exist. It exits once the pipe closes. */
    int gate[2];
    if (pipe(gate) != 0) { perror("pipe"); return 1; }
    pid_t child = fork();
    if (child == 0) {
        char byte;
        setpgid(0, 0);
        close(gate[1]);
        read(gate[0], &byte, 1);
        _exit(0);
    }
    close(gate[0]);
    setpgid(child, child);
    if (tcsetpgrp(0, child) != 0) { perror("tcsetpgrp"); return 1; }
    close(gate[1]);
    waitpid(child, NULL, 0);

    /* The foreground group is empty now; the Ctrl-C comes meanwhile. */
    sleep(4);
    if (interrupted) {
        printf("FAIL test_emptyfg: SIGINT reached a background group\n");
        return 1;
    }
    tcsetpgrp(0, getpgrp());
    if (!interrupted) {
        printf("FAIL test_emptyfg: the Ctrl-C was lost\n");
        return 1;
    }
    printf("PASS test_emptyfg\n");
    return 0;
}
