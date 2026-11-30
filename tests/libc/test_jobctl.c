/* Job control: waitpid reports stops and continues (WUNTRACED, WCONTINUED),
 * SIGCONT and SIGKILL end a stop, kill() reaches process groups, and a signal
 * with a handler interrupts a blocked waitpid. */
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

static pid_t spawn_sleeper(pid_t group)
{
    pid_t child = fork();
    if (child == 0) {
        if (group >= 0)
            setpgid(0, group);
        for (;;)
            sleep(1);
    }
    if (group >= 0)
        setpgid(child, group);
    return child;
}

static void on_usr1(int signal_number) { (void)signal_number; }

int main(void)
{
    int status = 0;

    /* Stop, continue, terminate. */
    pid_t child = spawn_sleeper(-1);
    CHECK(waitpid(child, &status, WNOHANG | WUNTRACED) == 0);
    CHECK(kill(child, SIGSTOP) == 0);
    CHECK(waitpid(child, &status, WUNTRACED) == child);
    CHECK(WIFSTOPPED(status) && WSTOPSIG(status) == SIGSTOP);
    CHECK(kill(child, SIGCONT) == 0);
    CHECK(waitpid(child, &status, WCONTINUED) == child);
    CHECK(WIFCONTINUED(status));
    CHECK(kill(child, SIGTERM) == 0);
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);

    /* SIGKILL ends a stopped process. */
    child = spawn_sleeper(-1);
    CHECK(kill(child, SIGSTOP) == 0);
    CHECK(waitpid(child, &status, WUNTRACED) == child && WIFSTOPPED(status));
    CHECK(kill(child, SIGKILL) == 0);
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFSIGNALED(status) && WTERMSIG(status) == SIGKILL);

    /* SIGTSTP stops by default; the process resumes where it stopped. */
    child = fork();
    if (child == 0) {
        raise(SIGTSTP);
        _exit(7);
    }
    CHECK(waitpid(child, &status, WUNTRACED) == child);
    CHECK(WIFSTOPPED(status) && WSTOPSIG(status) == SIGTSTP);
    CHECK(kill(child, SIGCONT) == 0);
    CHECK(waitpid(child, &status, 0) == child);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 7);

    /* kill(-pgid) and waitpid(-pgid) work on a whole process group. */
    pid_t leader = spawn_sleeper(0);
    pid_t member = spawn_sleeper(leader);
    CHECK(getpgid(member) == leader);
    CHECK(kill(-leader, SIGSTOP) == 0);
    CHECK(waitpid(-leader, &status, WUNTRACED) > 0 && WIFSTOPPED(status));
    CHECK(waitpid(-leader, &status, WUNTRACED) > 0 && WIFSTOPPED(status));
    CHECK(kill(-leader, SIGKILL) == 0);
    CHECK(waitpid(-leader, &status, 0) > 0 && WTERMSIG(status) == SIGKILL);
    CHECK(waitpid(-leader, &status, 0) > 0 && WTERMSIG(status) == SIGKILL);
    CHECK(waitpid(-leader, &status, 0) == -1 && errno == ECHILD);
    CHECK(kill(-leader, 0) == -1 && errno == ESRCH);
    CHECK(kill(0, 0) == 0);

    /* A caught signal interrupts a blocked waitpid with EINTR. */
    struct sigaction action;
    memset(&action, 0, sizeof(action));
    action.sa_handler = on_usr1;
    CHECK(sigaction(SIGUSR1, &action, NULL) == 0);
    pid_t parent = getpid();
    child = fork();
    if (child == 0) {
        usleep(200000);
        kill(parent, SIGUSR1);
        for (;;)
            sleep(1);
    }
    errno = 0;
    CHECK(waitpid(child, &status, 0) == -1 && errno == EINTR);
    CHECK(kill(child, SIGKILL) == 0);
    CHECK(waitpid(child, &status, 0) == child);

    if (failures) {
        printf("FAIL test_jobctl: %d check(s)\n", failures);
        return 1;
    }
    printf("PASS test_jobctl\n");
    return 0;
}
