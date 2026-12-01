/* A signal interrupts every blocking IPC wait. Each call below would block
 * forever: an alarm fires one second in, its handler runs, and the call
 * returns -1 with EINTR. The handler is installed without SA_RESTART, so
 * nothing restarts the call. Before the fix the process slept on, and
 * neither Ctrl-C nor Ctrl-Z could reach it.
 *
 * Pipes and FIFOs too: a read of an empty one and a write to a full one end
 * with EINTR, and a write that moved some bytes before the signal returns
 * that count (POSIX.1-2017 write()). With SA_RESTART the same reads and
 * writes run again after the handler and finish once the other process
 * acts; poll is never restarted (Linux signal(7)). */
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PIPE_CAPACITY 65536
#define FIFO_CAPACITY 4096
#define FIFO_PATH "/home/user/ipcintr.fifo"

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

static void expect_result(const char *what, long result, long expected)
{
    if (result != expected) {
        printf("FAIL %s: result %ld errno %d, expected %ld\n", what, result, errno, expected);
        failures++;
    }
}

static void install_alarm_handler(int flags)
{
    struct sigaction action;
    memset(&action, 0, sizeof(action));
    action.sa_handler = on_alarm;
    action.sa_flags = flags;
    sigaction(SIGALRM, &action, NULL);
}

static void sleep_ms(long milliseconds)
{
    struct timespec duration = { milliseconds / 1000, (milliseconds % 1000) * 1000000L };
    while (nanosleep(&duration, &duration) != 0 && errno == EINTR) {}
}

/* Write `count` bytes to `fd` without blocking: fill a pipe or a FIFO. */
static void fill(int fd, size_t count)
{
    static char block[PIPE_CAPACITY];
    size_t written = 0;
    while (written < count) {
        ssize_t result = write(fd, block, count - written);
        if (result <= 0) break;
        written += (size_t)result;
    }
}

/* Fork a child that sleeps two seconds (past the one-second alarm), then
 * runs `action` on `fd` and exits. */
static pid_t later(int fd, void (*action)(int))
{
    pid_t child = fork();
    if (child == 0) {
        alarm(0);
        sleep_ms(2000);
        action(fd);
        _exit(0);
    }
    return child;
}

static void write_one(int fd) { (void)!write(fd, "r", 1); }

static void drain_pipe(int fd)
{
    static char buffer[PIPE_CAPACITY];
    size_t total = 0;
    while (total < PIPE_CAPACITY) {
        ssize_t result = read(fd, buffer, PIPE_CAPACITY - total);
        if (result <= 0) break;
        total += (size_t)result;
    }
}

static void drain_fifo(int fd)
{
    char buffer[FIFO_CAPACITY];
    (void)!read(fd, buffer, sizeof(buffer));
}

/* Without SA_RESTART: pipe and FIFO waits end with EINTR (or the partial
 * count of a write). Returns the number of alarms it used. */
static int pipes_and_fifos_are_interrupted(void)
{
    int pipe_fds[2];
    char byte;
    if (pipe(pipe_fds) != 0) { printf("FAIL pipe\n"); failures++; return 0; }
    alarm(1);
    expect_interrupted("read of an empty pipe", read(pipe_fds[0], &byte, 1));
    fcntl(pipe_fds[1], F_SETFL, O_NONBLOCK);
    fill(pipe_fds[1], PIPE_CAPACITY);
    fcntl(pipe_fds[1], F_SETFL, 0);
    alarm(1);
    expect_interrupted("write to a full pipe", write(pipe_fds[1], "x", 1));
    close(pipe_fds[0]);
    close(pipe_fds[1]);

    /* 70000 bytes into an empty pipe: 65536 fit, then the wait for room is
     * cut short and the write returns what it moved. */
    static char big[70000];
    if (pipe(pipe_fds) != 0) { printf("FAIL pipe\n"); failures++; return 2; }
    alarm(1);
    expect_result("interrupted write returns the partial count", write(pipe_fds[1], big, sizeof(big)), PIPE_CAPACITY);
    close(pipe_fds[0]);
    close(pipe_fds[1]);

    unlink(FIFO_PATH);
    if (mkfifo(FIFO_PATH, 0600) != 0) { printf("FAIL mkfifo errno %d\n", errno); failures++; return 3; }
    int reader = open(FIFO_PATH, O_RDONLY);
    int writer = open(FIFO_PATH, O_WRONLY);
    alarm(1);
    expect_interrupted("read of an empty FIFO", read(reader, &byte, 1));
    fill(writer, FIFO_CAPACITY);
    alarm(1);
    expect_interrupted("write to a full FIFO", write(writer, "x", 1));
    close(reader);
    close(writer);
    unlink(FIFO_PATH);
    return 5;
}

/* With SA_RESTART: the same waits run again after the handler and finish
 * when the other process acts, two seconds in; poll still ends with EINTR.
 * Returns the number of alarms it used. */
static int sa_restart_restarts(void)
{
    install_alarm_handler(SA_RESTART);
    int before = alarms;
    int pipe_fds[2];
    char byte = 0;
    if (pipe(pipe_fds) != 0) { printf("FAIL pipe\n"); failures++; return 0; }

    pid_t child = later(pipe_fds[1], write_one);
    alarm(1);
    expect_result("SA_RESTART: pipe read restarted", read(pipe_fds[0], &byte, 1), 1);
    expect_result("SA_RESTART: the byte read", byte, 'r');
    waitpid(child, NULL, 0);

    fcntl(pipe_fds[1], F_SETFL, O_NONBLOCK);
    fill(pipe_fds[1], PIPE_CAPACITY);
    fcntl(pipe_fds[1], F_SETFL, 0);
    child = later(pipe_fds[0], drain_pipe);
    alarm(1);
    expect_result("SA_RESTART: pipe write restarted", write(pipe_fds[1], "x", 1), 1);
    waitpid(child, NULL, 0);
    close(pipe_fds[0]);
    close(pipe_fds[1]);

    unlink(FIFO_PATH);
    if (mkfifo(FIFO_PATH, 0600) != 0) { printf("FAIL mkfifo errno %d\n", errno); failures++; return 2; }
    int reader = open(FIFO_PATH, O_RDONLY);
    int writer = open(FIFO_PATH, O_WRONLY);
    child = later(writer, write_one);
    alarm(1);
    byte = 0;
    expect_result("SA_RESTART: FIFO read restarted", read(reader, &byte, 1), 1);
    waitpid(child, NULL, 0);
    fill(writer, FIFO_CAPACITY);
    child = later(reader, drain_fifo);
    alarm(1);
    expect_result("SA_RESTART: FIFO write restarted", write(writer, "x", 1), 1);
    waitpid(child, NULL, 0);
    close(reader);
    close(writer);
    unlink(FIFO_PATH);

    alarm(1);
    expect_interrupted("SA_RESTART: poll is not restarted", poll(NULL, 0, 3000));
    if (alarms - before != 5) {
        printf("FAIL SA_RESTART: %d alarms handled, expected 5\n", alarms - before);
        failures++;
    }
    install_alarm_handler(0);
    return 5;
}

int main(void)
{
    install_alarm_handler(0);
    int expected_alarms = 4;
    expected_alarms += pipes_and_fifos_are_interrupted();
    expected_alarms += sa_restart_restarts();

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

    if (alarms != expected_alarms) {
        printf("FAIL %d alarms handled, expected %d\n", (int)alarms, expected_alarms);
        failures++;
    }
    if (failures == 0)
        printf("PASS test_ipcintr\n");
    return failures != 0;
}
