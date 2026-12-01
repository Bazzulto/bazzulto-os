/* poll, ppoll, select, pselect and epoll_wait really wait.
 *
 * Before, the kernel reported every descriptor as ready at once, so a
 * program could not sleep until input came (bzinit had to wake every
 * 100 ms). Each check below measures time with CLOCK_MONOTONIC:
 *
 *   - a timeout on an empty pipe elapses roughly as asked (not at once,
 *     not much later), for every call and for both timeout encodings
 *     (milliseconds, timeval, timespec: pselect once read a timespec as a
 *     timeval and waited a thousand times too long);
 *   - a write, a connect or a close from another process ends the wait
 *     early, with the right event: POLLIN, POLLHUP, POLLERR;
 *   - a caught signal ends the wait with EINTR, an ignored one (SIGCHLD of
 *     an exiting child) does not end it at all;
 *   - ppoll's mask is in force only during the call;
 *   - a poller sleeps until a file it watches changes: writes to another
 *     pipe, and ticks with nothing typed on the terminal, do not wake it
 *     (counted by PollWakeups in /proc/<pid>/status);
 *   - epoll's EPOLLET reports a change once, EPOLLONESHOT reports once
 *     until EPOLL_CTL_MOD, and an epoll descriptor polls as ready only
 *     while it has something to report.
 *
 * Each "other process" is a child that sleeps WAKE_MS and then acts, so a
 * wait that ends much earlier did not block, and one that ends much later
 * was not woken by the producer. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define WAKE_MS 300
#define TIMEOUT_MS 300
/* A tick is 10 ms; QEMU under load adds more. */
#define EARLY_MS 20
#define LATE_MS 1500
#define SOCKET_PATH "/home/user/poll_t.sock"
#define FIFO_PATH "/home/user/poll_t.fifo"

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

static long long now_ms(void)
{
    struct timespec time;
    clock_gettime(CLOCK_MONOTONIC, &time);
    return time.tv_sec * 1000LL + time.tv_nsec / 1000000;
}

static void sleep_ms(long milliseconds)
{
    struct timespec duration = { milliseconds / 1000, (milliseconds % 1000) * 1000000L };
    while (nanosleep(&duration, &duration) != 0 && errno == EINTR) {}
}

/* True when `elapsed` is about `expected` milliseconds. */
static int about(long long elapsed, long long expected)
{
    return elapsed >= expected - EARLY_MS && elapsed <= expected + LATE_MS;
}

#define CHECK_ABOUT(elapsed, expected) \
    do { long long e_ = (elapsed); if (!about(e_, (expected))) { printf("FAIL line %d: waited %lld ms, expected about %d\n", __LINE__, e_, (int)(expected)); failures++; } } while (0)

/* Fork a child that sleeps WAKE_MS, then writes one byte to `fd`. */
static pid_t write_later(int fd)
{
    pid_t child = fork();
    if (child == 0) {
        sleep_ms(WAKE_MS);
        _exit(write(fd, "x", 1) == 1 ? 0 : 1);
    }
    return child;
}

/* Fork a child that sleeps WAKE_MS, then closes `fd` (its copy, the last). */
static pid_t close_later(int fd)
{
    pid_t child = fork();
    if (child == 0) {
        sleep_ms(WAKE_MS);
        close(fd);
        sleep_ms(WAKE_MS * 4);
        _exit(0);
    }
    return child;
}

static void reap(pid_t child)
{
    int status = -1;
    CHECK(waitpid(child, &status, 0) == child);
}

static volatile sig_atomic_t usr1_count;
static void on_usr1(int signal_number) { (void)signal_number; usr1_count++; }

static void test_poll_pipe(void)
{
    int pipe_fds[2];
    CHECK(pipe(pipe_fds) == 0);
    struct pollfd entry = { pipe_fds[0], POLLIN, 0 };

    /* Nothing to read: a zero timeout only looks, a positive one waits. */
    CHECK(poll(&entry, 1, 0) == 0);
    long long start = now_ms();
    CHECK(poll(&entry, 1, TIMEOUT_MS) == 0);
    CHECK_ABOUT(now_ms() - start, TIMEOUT_MS);
    CHECK(entry.revents == 0);

    /* A write by another process wakes a wait with no time limit. */
    pid_t child = write_later(pipe_fds[1]);
    start = now_ms();
    CHECK(poll(&entry, 1, -1) == 1);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    CHECK(entry.revents == POLLIN);
    char byte;
    CHECK(read(pipe_fds[0], &byte, 1) == 1);
    reap(child);

    /* The write end is writable at once; POLLOUT and POLLIN together. */
    struct pollfd both[2] = { { pipe_fds[0], POLLIN, 0 }, { pipe_fds[1], POLLOUT, 0 } };
    CHECK(poll(both, 2, 0) == 1);
    CHECK(both[0].revents == 0 && both[1].revents == POLLOUT);

    /* The last write end closed elsewhere: POLLHUP, unasked for. */
    child = close_later(pipe_fds[1]);
    close(pipe_fds[1]);
    start = now_ms();
    CHECK(poll(&entry, 1, -1) == 1);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    CHECK(entry.revents == POLLHUP);
    reap(child);
    close(pipe_fds[0]);

    /* The read end gone: the write end reports POLLERR. */
    CHECK(pipe(pipe_fds) == 0);
    close(pipe_fds[0]);
    struct pollfd writer = { pipe_fds[1], POLLOUT, 0 };
    CHECK(poll(&writer, 1, 0) == 1 && writer.revents == POLLERR);
    close(pipe_fds[1]);

    /* A closed descriptor: POLLNVAL; a negative one is skipped. */
    struct pollfd invalid[2] = { { pipe_fds[1], POLLIN, 0 }, { -1, POLLIN, 0 } };
    CHECK(poll(invalid, 2, 0) == 1);
    CHECK(invalid[0].revents == POLLNVAL && invalid[1].revents == 0);
}

static void test_poll_regular_file_and_terminal(void)
{
    /* POSIX: regular files always poll true for reading and writing. */
    int fd = open("/system/bin/sh", O_RDONLY);
    CHECK(fd >= 0);
    struct pollfd entry = { fd, POLLIN | POLLOUT, 0 };
    CHECK(poll(&entry, 1, -1) == 1 && entry.revents == (POLLIN | POLLOUT));
    close(fd);

    /* The terminal on fd 1 takes output at once; nothing is typed on fd 0. */
    struct pollfd terminal[2] = { { 0, POLLIN, 0 }, { 1, POLLOUT, 0 } };
    CHECK(poll(terminal, 2, 0) == 1);
    CHECK(terminal[0].revents == 0 && terminal[1].revents == POLLOUT);
}

static void test_poll_socket(void)
{
    unlink(SOCKET_PATH);
    int listener = socket(AF_UNIX, SOCK_STREAM, 0);
    CHECK(listener >= 0);
    struct sockaddr_un address = { .sun_family = AF_UNIX };
    strcpy(address.sun_path, SOCKET_PATH);
    CHECK(bind(listener, (struct sockaddr *)&address, sizeof(address)) == 0);
    CHECK(listen(listener, 4) == 0);

    /* No connection yet: the listener is not readable. */
    struct pollfd entry = { listener, POLLIN, 0 };
    long long start = now_ms();
    CHECK(poll(&entry, 1, TIMEOUT_MS) == 0);
    CHECK_ABOUT(now_ms() - start, TIMEOUT_MS);

    /* A connect from another process makes it readable: accept won't block. */
    pid_t child = fork();
    if (child == 0) {
        sleep_ms(WAKE_MS);
        int client = socket(AF_UNIX, SOCK_STREAM, 0);
        if (connect(client, (struct sockaddr *)&address, sizeof(address)) != 0) _exit(1);
        sleep_ms(WAKE_MS);
        if (write(client, "hello", 5) != 5) _exit(2);
        sleep_ms(WAKE_MS);
        close(client);
        _exit(0);
    }
    start = now_ms();
    CHECK(poll(&entry, 1, -1) == 1 && entry.revents == POLLIN);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    int server = accept(listener, NULL, NULL);
    CHECK(server >= 0);

    /* Connected: writable at once, readable when the peer writes. */
    struct pollfd connected = { server, POLLIN | POLLOUT, 0 };
    CHECK(poll(&connected, 1, 0) == 1 && connected.revents == POLLOUT);
    connected.events = POLLIN;
    start = now_ms();
    CHECK(poll(&connected, 1, -1) == 1 && connected.revents == POLLIN);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    char buffer[8];
    CHECK(read(server, buffer, sizeof(buffer)) == 5);

    /* The peer closes: readable (end of file) and hung up. */
    start = now_ms();
    CHECK(poll(&connected, 1, -1) == 1 && (connected.revents & (POLLIN | POLLHUP)) == (POLLIN | POLLHUP));
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    CHECK(read(server, buffer, sizeof(buffer)) == 0);
    reap(child);
    close(server);
    close(listener);
    unlink(SOCKET_PATH);
}

static void test_poll_fifo(void)
{
    unlink(FIFO_PATH);
    CHECK(mkfifo(FIFO_PATH, 0600) == 0);
    int reader = open(FIFO_PATH, O_RDONLY);
    int writer = open(FIFO_PATH, O_WRONLY);
    CHECK(reader >= 0 && writer >= 0);
    struct pollfd entry = { reader, POLLIN, 0 };
    CHECK(poll(&entry, 1, 0) == 0);
    pid_t child = write_later(writer);
    long long start = now_ms();
    CHECK(poll(&entry, 1, -1) == 1 && entry.revents == POLLIN);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    reap(child);
    close(reader);
    close(writer);
    unlink(FIFO_PATH);
}

static void test_poll_pty(void)
{
    int master = open("/dev/ptmx", O_RDWR);
    CHECK(master >= 0);
    if (master < 0) return;
    char slave_path[32];
    CHECK(ptsname_r(master, slave_path, sizeof(slave_path)) == 0);
    int slave = open(slave_path, O_RDWR);
    CHECK(slave >= 0);
    struct pollfd entry = { master, POLLIN, 0 };
    CHECK(poll(&entry, 1, 0) == 0);
    pid_t child = write_later(slave);
    long long start = now_ms();
    CHECK(poll(&entry, 1, -1) == 1 && entry.revents == POLLIN);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    reap(child);
    close(slave);
    close(master);
}

static void test_signals(void)
{
    struct sigaction action = { 0 };
    action.sa_handler = on_usr1;
    CHECK(sigaction(SIGUSR1, &action, NULL) == 0);
    int pipe_fds[2];
    CHECK(pipe(pipe_fds) == 0);
    struct pollfd entry = { pipe_fds[0], POLLIN, 0 };

    /* A caught signal ends the wait with EINTR. */
    pid_t parent = getpid();
    pid_t child = fork();
    if (child == 0) {
        sleep_ms(WAKE_MS);
        kill(parent, SIGUSR1);
        _exit(0);
    }
    long long start = now_ms();
    errno = 0;
    CHECK(poll(&entry, 1, -1) == -1 && errno == EINTR);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    CHECK(usr1_count == 1);
    reap(child);

    /* An ignored SIGCHLD (a child exits half way) does not end the wait:
     * poll(NULL, 0, ms) sleeps its whole time, as a sleep must. */
    child = fork();
    if (child == 0) {
        sleep_ms(WAKE_MS / 2);
        _exit(0);
    }
    start = now_ms();
    CHECK(poll(NULL, 0, TIMEOUT_MS * 2) == 0);
    CHECK_ABOUT(now_ms() - start, TIMEOUT_MS * 2);
    reap(child);

    /* ppoll: SIGUSR1 blocked outside, unblocked by the call's mask. A
     * signal sent before the call stays pending until ppoll unblocks it,
     * then ends it at once with EINTR; afterwards the mask is back. */
    sigset_t blocked, empty, now;
    sigemptyset(&blocked);
    sigaddset(&blocked, SIGUSR1);
    sigemptyset(&empty);
    CHECK(sigprocmask(SIG_BLOCK, &blocked, NULL) == 0);
    kill(getpid(), SIGUSR1);
    CHECK(usr1_count == 1);
    struct timespec timeout = { 5, 0 };
    start = now_ms();
    errno = 0;
    CHECK(ppoll(&entry, 1, &timeout, &empty) == -1 && errno == EINTR);
    CHECK(now_ms() - start < LATE_MS);
    CHECK(usr1_count == 2);
    CHECK(sigprocmask(SIG_SETMASK, NULL, &now) == 0);
    CHECK(sigismember(&now, SIGUSR1) == 1);
    CHECK(sigprocmask(SIG_UNBLOCK, &blocked, NULL) == 0);

    close(pipe_fds[0]);
    close(pipe_fds[1]);
}

static void test_timespec_and_timeval_calls(void)
{
    int pipe_fds[2];
    CHECK(pipe(pipe_fds) == 0);
    struct pollfd entry = { pipe_fds[0], POLLIN, 0 };

    /* ppoll with a timespec (it once reached poll's millisecond call). */
    struct timespec timeout = { 0, TIMEOUT_MS * 1000000L };
    long long start = now_ms();
    CHECK(ppoll(&entry, 1, &timeout, NULL) == 0);
    CHECK_ABOUT(now_ms() - start, TIMEOUT_MS);
    pid_t child = write_later(pipe_fds[1]);
    start = now_ms();
    CHECK(ppoll(&entry, 1, NULL, NULL) == 1 && entry.revents == POLLIN);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    char byte;
    CHECK(read(pipe_fds[0], &byte, 1) == 1);
    reap(child);

    /* select with a timeval. */
    fd_set read_set;
    FD_ZERO(&read_set);
    FD_SET(pipe_fds[0], &read_set);
    struct timeval timeval_timeout = { 0, TIMEOUT_MS * 1000 };
    start = now_ms();
    CHECK(select(pipe_fds[0] + 1, &read_set, NULL, NULL, &timeval_timeout) == 0);
    CHECK_ABOUT(now_ms() - start, TIMEOUT_MS);
    CHECK(!FD_ISSET(pipe_fds[0], &read_set));
    child = write_later(pipe_fds[1]);
    FD_SET(pipe_fds[0], &read_set);
    start = now_ms();
    CHECK(select(pipe_fds[0] + 1, &read_set, NULL, NULL, NULL) == 1);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    CHECK(FD_ISSET(pipe_fds[0], &read_set));
    CHECK(read(pipe_fds[0], &byte, 1) == 1);
    reap(child);

    /* pselect with a timespec. */
    FD_ZERO(&read_set);
    FD_SET(pipe_fds[0], &read_set);
    start = now_ms();
    CHECK(pselect(pipe_fds[0] + 1, &read_set, NULL, NULL, &timeout, NULL) == 0);
    CHECK_ABOUT(now_ms() - start, TIMEOUT_MS);

    /* select on a closed descriptor: EBADF. */
    int closed = dup(pipe_fds[0]);
    close(closed);
    FD_ZERO(&read_set);
    FD_SET(closed, &read_set);
    errno = 0;
    CHECK(select(closed + 1, &read_set, NULL, NULL, &timeval_timeout) == -1 && errno == EBADF);

    /* epoll_wait: times out, then wakes on a write. */
    int epoll_fd = epoll_create1(0);
    CHECK(epoll_fd >= 0);
    struct epoll_event event = { .events = EPOLLIN, .data.u64 = 42 };
    CHECK(epoll_ctl(epoll_fd, EPOLL_CTL_ADD, pipe_fds[0], &event) == 0);
    start = now_ms();
    CHECK(epoll_wait(epoll_fd, &event, 1, TIMEOUT_MS) == 0);
    CHECK_ABOUT(now_ms() - start, TIMEOUT_MS);
    child = write_later(pipe_fds[1]);
    start = now_ms();
    CHECK(epoll_wait(epoll_fd, &event, 1, -1) == 1);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    CHECK(event.events == EPOLLIN && event.data.u64 == 42);
    reap(child);
    close(epoll_fd);

    close(pipe_fds[0]);
    close(pipe_fds[1]);
}

/* How many times this process came back from a poll sleep so far. */
static long poll_wakeups(void)
{
    char path[64], text[512];
    snprintf(path, sizeof(path), "/proc/%d/status", (int)getpid());
    int fd = open(path, O_RDONLY);
    if (fd < 0) return -1;
    ssize_t count = read(fd, text, sizeof(text) - 1);
    close(fd);
    if (count <= 0) return -1;
    text[count] = 0;
    char *line = strstr(text, "PollWakeups:");
    return line ? strtol(line + strlen("PollWakeups:"), NULL, 10) : -1;
}

static void test_targeted_wakeups(void)
{
    int watched[2], other[2];
    CHECK(pipe(watched) == 0 && pipe(other) == 0);

    /* The child sleeps in poll on `watched` only; the parent writes twenty
     * times to `other`, then once to `watched`. The child wakes exactly
     * once, for the last write, and reports its wake-ups as exit status. */
    pid_t child = fork();
    if (child == 0) {
        long before = poll_wakeups();
        struct pollfd entry = { watched[0], POLLIN, 0 };
        int ready = poll(&entry, 1, -1);
        long woken = poll_wakeups() - before;
        _exit(ready == 1 && entry.revents == POLLIN ? (int)woken : 100);
    }
    sleep_ms(WAKE_MS);
    for (int round = 0; round < 20; round++) {
        CHECK(write(other[1], "o", 1) == 1);
        sleep_ms(10);
    }
    CHECK(write(watched[1], "w", 1) == 1);
    int status = -1;
    CHECK(waitpid(child, &status, 0) == child);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 1) {
        printf("FAIL a poller of one pipe woke %d times for writes to another (expected 1)\n",
               WIFEXITED(status) ? WEXITSTATUS(status) : -1);
        failures++;
    }
    close(watched[0]); close(watched[1]);
    close(other[0]); close(other[1]);

    /* The terminal: nothing is typed for 50 ticks, so a poll of it sleeps
     * through until its deadline, one wake-up (it used to look every tick). */
    long before = poll_wakeups();
    struct pollfd terminal = { 0, POLLIN, 0 };
    CHECK(poll(&terminal, 1, 500) == 0);
    long woken = poll_wakeups() - before;
    if (woken != 1) {
        printf("FAIL a poller of the idle terminal woke %ld times in 500 ms (expected 1)\n", woken);
        failures++;
    }
}

static void test_epoll_edge_and_oneshot(void)
{
    int pipe_fds[2];
    CHECK(pipe(pipe_fds) == 0);
    char buffer[8];
    struct epoll_event event;

    /* Level-triggered: reported on every call while bytes wait. */
    int level = epoll_create1(0);
    event = (struct epoll_event){ .events = EPOLLIN, .data.u64 = 1 };
    CHECK(epoll_ctl(level, EPOLL_CTL_ADD, pipe_fds[0], &event) == 0);

    /* Edge-triggered: reported when bytes arrive, not again until more do. */
    int edge = epoll_create1(0);
    event = (struct epoll_event){ .events = EPOLLIN | EPOLLET, .data.u64 = 2 };
    CHECK(epoll_ctl(edge, EPOLL_CTL_ADD, pipe_fds[0], &event) == 0);
    CHECK(epoll_wait(edge, &event, 1, 0) == 0);
    CHECK(write(pipe_fds[1], "ab", 2) == 2);
    CHECK(epoll_wait(edge, &event, 1, 0) == 1 && event.events == EPOLLIN && event.data.u64 == 2);
    CHECK(epoll_wait(edge, &event, 1, 0) == 0);
    CHECK(epoll_wait(level, &event, 1, 0) == 1 && event.data.u64 == 1);
    CHECK(epoll_wait(level, &event, 1, 0) == 1);
    /* A partial read is no new edge for EPOLLIN; a new write is (Linux). */
    CHECK(read(pipe_fds[0], buffer, 1) == 1);
    CHECK(epoll_wait(edge, &event, 1, 0) == 0);
    CHECK(write(pipe_fds[1], "c", 1) == 1);
    CHECK(epoll_wait(edge, &event, 1, 0) == 1 && event.events == EPOLLIN);
    CHECK(epoll_wait(edge, &event, 1, 0) == 0);
    CHECK(read(pipe_fds[0], buffer, sizeof(buffer)) == 2);
    /* An edge from another process ends a blocking wait. */
    pid_t child = write_later(pipe_fds[1]);
    long long start = now_ms();
    CHECK(epoll_wait(edge, &event, 1, -1) == 1 && event.events == EPOLLIN);
    CHECK_ABOUT(now_ms() - start, WAKE_MS);
    reap(child);
    CHECK(read(pipe_fds[0], buffer, sizeof(buffer)) == 1);
    /* Edge-triggered EPOLLOUT: the empty pipe is writable, reported once. */
    int edge_out = epoll_create1(0);
    event = (struct epoll_event){ .events = EPOLLOUT | EPOLLET, .data.u64 = 3 };
    CHECK(epoll_ctl(edge_out, EPOLL_CTL_ADD, pipe_fds[1], &event) == 0);
    CHECK(epoll_wait(edge_out, &event, 1, 0) == 1 && event.events == EPOLLOUT);
    CHECK(epoll_wait(edge_out, &event, 1, 0) == 0);

    /* One-shot: reported once, then silent, new bytes included, until MOD. */
    int oneshot = epoll_create1(0);
    event = (struct epoll_event){ .events = EPOLLIN | EPOLLONESHOT, .data.u64 = 4 };
    CHECK(epoll_ctl(oneshot, EPOLL_CTL_ADD, pipe_fds[0], &event) == 0);
    CHECK(write(pipe_fds[1], "d", 1) == 1);
    CHECK(epoll_wait(oneshot, &event, 1, 0) == 1 && event.data.u64 == 4);
    CHECK(epoll_wait(oneshot, &event, 1, 0) == 0);
    CHECK(write(pipe_fds[1], "e", 1) == 1);
    CHECK(epoll_wait(oneshot, &event, 1, 0) == 0);
    event = (struct epoll_event){ .events = EPOLLIN | EPOLLONESHOT, .data.u64 = 5 };
    CHECK(epoll_ctl(oneshot, EPOLL_CTL_MOD, pipe_fds[0], &event) == 0);
    CHECK(epoll_wait(oneshot, &event, 1, 0) == 1 && event.data.u64 == 5);
    CHECK(epoll_wait(oneshot, &event, 1, 0) == 0);

    /* An epoll descriptor is readable only while it has an event to report
     * (it used to read as ready always). */
    struct pollfd outer = { oneshot, POLLIN, 0 };
    CHECK(poll(&outer, 1, 0) == 0);
    outer.fd = level;
    CHECK(poll(&outer, 1, 0) == 1 && outer.revents == POLLIN);
    CHECK(read(pipe_fds[0], buffer, sizeof(buffer)) == 2);
    CHECK(poll(&outer, 1, 0) == 0);

    close(level); close(edge); close(edge_out); close(oneshot);
    close(pipe_fds[0]); close(pipe_fds[1]);
}

int main(void)
{
    test_poll_pipe();
    test_poll_regular_file_and_terminal();
    test_poll_socket();
    test_poll_fifo();
    test_poll_pty();
    test_signals();
    test_timespec_and_timeval_calls();
    test_targeted_wakeups();
    test_epoll_edge_and_oneshot();
    if (failures == 0) {
        printf("PASS test_poll\n");
        return 0;
    }
    printf("FAIL test_poll: %d failures\n", failures);
    return 1;
}
