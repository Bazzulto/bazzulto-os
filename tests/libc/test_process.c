/* Process creation and asynchronous signals through musl: posix_spawn,
 * system, popen, pthread_create, pause, signals to a busy loop, and user
 * faults that must kill only the faulting process. tests/dynlink builds the
 * same source against libc.so. */
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

static int pass = 1;
static volatile sig_atomic_t received;

static void check(int ok, const char *what)
{
    if (!ok) {
        printf("FAIL %s\n", what);
        pass = 0;
    }
}

static void record_signal(int signal_number) { received = signal_number; }

static void *thread_result(void *argument) { return (char *)argument + 1; }

static double now_seconds(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec / 1e9;
}

/* Spin without system calls until a signal arrives or 5 s pass. */
static void busy_wait_for_signal(void)
{
    double deadline = now_seconds() + 5;
    volatile unsigned long spins = 0;
    while (!received) {
        if (++spins % 100000 == 0 && now_seconds() > deadline)
            break;
    }
}

static int spawn_status(const char *path)
{
    pid_t child;
    char *argv[] = {(char *)path, 0};
    int status = -1;
    if (posix_spawn(&child, path, 0, 0, argv, environ) != 0)
        return -1;
    waitpid(child, &status, 0);
    return status;
}

static int fault_status(void (*fault)(void))
{
    pid_t child = fork();
    if (child == 0) {
        fault();
        _exit(0);
    }
    int status = 0;
    waitpid(child, &status, 0);
    return status;
}

static void jump_to_misaligned_pc(void) { ((void (*)(void))1)(); }
static void undefined_instruction(void) { __asm__ volatile("udf #0"); }

int main(void)
{
    int status = spawn_status("/system/bin/true");
    check(WIFEXITED(status) && WEXITSTATUS(status) == 0, "posix_spawn true");
    status = spawn_status("/system/bin/false");
    check(WIFEXITED(status) && WEXITSTATUS(status) == 1, "posix_spawn false");

    status = system("exit 7");
    check(WIFEXITED(status) && WEXITSTATUS(status) == 7, "system");

    char line[32] = "";
    FILE *pipe_stream = popen("echo popen-ok", "r");
    check(pipe_stream && fgets(line, sizeof line, pipe_stream) && !strcmp(line, "popen-ok\n"), "popen");
    if (pipe_stream)
        check(pclose(pipe_stream) == 0, "pclose");

    pthread_t thread;
    void *result = 0;
    static char base[2];
    check(pthread_create(&thread, 0, thread_result, base) == 0
          && pthread_join(thread, &result) == 0 && result == base + 1, "pthread_create");

    signal(SIGALRM, record_signal);
    received = 0;
    alarm(1);
    pause();
    check(received == SIGALRM, "pause until SIGALRM");

    received = 0;
    alarm(1);
    busy_wait_for_signal();
    check(received == SIGALRM, "SIGALRM to a busy loop");

    signal(SIGUSR1, record_signal);
    received = 0;
    pid_t self = getpid();
    pid_t sender = fork();
    if (sender == 0) {
        usleep(200000);
        kill(self, SIGUSR1);
        _exit(0);
    }
    busy_wait_for_signal();
    waitpid(sender, 0, 0);
    check(received == SIGUSR1, "SIGUSR1 to a busy loop");

    status = fault_status(jump_to_misaligned_pc);
    check(WIFSIGNALED(status) && WTERMSIG(status) == SIGBUS, "misaligned PC gets SIGBUS");
    status = fault_status(undefined_instruction);
    check(WIFSIGNALED(status) && WTERMSIG(status) == SIGILL, "undefined instruction gets SIGILL");

    printf(pass ? "PASS test_process\n" : "FAIL test_process\n");
    return !pass;
}
