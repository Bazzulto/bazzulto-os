/* A signal interrupts every blocking IPC wait. Each call below would block
 * forever: an alarm fires one second in, its handler runs, and the call
 * returns -1 with EINTR. The handler is installed without SA_RESTART, so
 * nothing restarts the call. Before the fix the process slept on, and
 * neither Ctrl-C nor Ctrl-Z could reach it. */
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <unistd.h>

/* The kernel's named semaphores (syscalls 72-78) are Bazzulto's own; musl's
 * sem_open uses shared memory and futexes instead, so they are called
 * directly. */
#define BAZZULTO_SEM_OPEN   72
#define BAZZULTO_SEM_CLOSE  73
#define BAZZULTO_SEM_WAIT   74
#define BAZZULTO_SEM_UNLINK 77

static int failures;
static volatile sig_atomic_t alarms;

static void on_alarm(int signal_number)
{
    (void)signal_number;
    alarms++;
}

static void expect_interrupted(const char *what, long result)
{
    if (result != -1 || errno != EINTR) {
        printf("FAIL %s: result %ld errno %d\n", what, result, errno);
        failures++;
    }
}

int main(void)
{
    struct sigaction action;
    memset(&action, 0, sizeof(action));
    action.sa_handler = on_alarm;
    sigaction(SIGALRM, &action, NULL);

    const char *semaphore_name = "/test_ipcintr";
    long semaphore = syscall(BAZZULTO_SEM_OPEN, semaphore_name, strlen(semaphore_name), O_CREAT, 0);
    if (semaphore < 0) {
        printf("FAIL sem_open errno %d\n", errno);
        return 1;
    }
    alarm(1);
    expect_interrupted("sem_wait", syscall(BAZZULTO_SEM_WAIT, semaphore));
    syscall(BAZZULTO_SEM_CLOSE, semaphore);
    syscall(BAZZULTO_SEM_UNLINK, semaphore_name, strlen(semaphore_name));

    struct mq_attr attributes = { .mq_maxmsg = 4, .mq_msgsize = 64 };
    mqd_t queue = mq_open("/test_ipcintr", O_CREAT | O_RDWR, 0600, &attributes);
    if (queue == (mqd_t)-1) {
        printf("FAIL mq_open errno %d\n", errno);
        return 1;
    }
    char message[64];
    alarm(1);
    expect_interrupted("mq_receive", mq_receive(queue, message, sizeof(message), NULL));
    mq_close(queue);
    mq_unlink("/test_ipcintr");

    const char *path = "/data/temp/test_ipcintr.sock";
    unlink(path);
    int listener = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un address;
    memset(&address, 0, sizeof(address));
    address.sun_family = AF_UNIX;
    strcpy(address.sun_path, path);
    if (bind(listener, (struct sockaddr *)&address, sizeof(address)) != 0 || listen(listener, 1) != 0) {
        printf("FAIL bind/listen errno %d\n", errno);
        return 1;
    }
    alarm(1);
    expect_interrupted("accept", accept(listener, NULL, NULL));

    int client = socket(AF_UNIX, SOCK_STREAM, 0);
    if (connect(client, (struct sockaddr *)&address, sizeof(address)) != 0) {
        printf("FAIL connect errno %d\n", errno);
        return 1;
    }
    int server = accept(listener, NULL, NULL);
    alarm(1);
    expect_interrupted("recv", recv(server, message, sizeof(message), 0));
    close(server);
    close(client);
    close(listener);
    unlink(path);

    if (alarms != 4) {
        printf("FAIL %d alarms handled, expected 4\n", (int)alarms);
        failures++;
    }
    if (failures == 0)
        printf("PASS test_ipcintr\n");
    return failures != 0;
}
