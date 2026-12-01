/* bz-7fk: a thread sleeping in I/O must not hold the descriptor table.
 *
 * read and write used to keep the table's spinlock while the descriptor
 * did its I/O. A thread sleeping in a pipe read or a disk write held it,
 * and a sibling that opened, closed or duplicated a descriptor spun on it
 * with IRQs masked: the single CPU stopped and the machine hung.
 *
 * Here one thread blocks in a read of an empty pipe, a second makes one
 * large write to /home/user (megabytes of disk I/O in one call), and the
 * main thread meanwhile opens, duplicates and closes descriptors many
 * times, the blocked read's descriptor among them (closing a descriptor
 * another thread reads from must not pull the file out from under it).
 * Then it releases the reader with a write. Finishing at all is the test;
 * the counts check that the work really overlapped. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define FILE_PATH "/home/user/fdthreads_t"
#define WRITE_BYTES (4 * 1024 * 1024)
#define ROUNDS 200

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

static int pipe_fds[2];
static volatile int reader_started, reader_done, writer_done;
static char reader_byte;
static ssize_t writer_result;

static void *reader(void *argument)
{
    (void)argument;
    reader_started = 1;
    ssize_t count = read(pipe_fds[0], &reader_byte, 1);
    reader_done = count == 1 ? 1 : -1;
    return NULL;
}

static void *disk_writer(void *argument)
{
    (void)argument;
    char *data = malloc(WRITE_BYTES);
    if (!data) { writer_done = -1; return NULL; }
    memset(data, 'w', WRITE_BYTES);
    int fd = open(FILE_PATH, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    writer_result = fd < 0 ? -1 : write(fd, data, WRITE_BYTES);
    if (fd >= 0) close(fd);
    free(data);
    writer_done = 1;
    return NULL;
}

int main(void)
{
    CHECK(pipe(pipe_fds) == 0);
    pthread_t reader_thread, writer_thread;
    CHECK(pthread_create(&reader_thread, NULL, reader, NULL) == 0);
    CHECK(pthread_create(&writer_thread, NULL, disk_writer, NULL) == 0);
    while (!reader_started) sched_yield();

    /* The reader is (or is about to be) asleep in read. Touch the table. */
    int rounds_while_reader_blocked = 0, rounds_while_writing = 0;
    for (int round = 0; round < ROUNDS; round++) {
        int fd = open("/system/bin/sh", O_RDONLY);
        CHECK(fd >= 0);
        int copy = dup(fd);
        CHECK(copy >= 0);
        int high = fcntl(fd, F_DUPFD_CLOEXEC, 100);
        CHECK(high >= 100);
        close(high);
        close(copy);
        close(fd);
        /* Duplicate the descriptor the reader sleeps on and close the copy. */
        int read_copy = dup(pipe_fds[0]);
        CHECK(read_copy >= 0);
        close(read_copy);
        if (!reader_done) rounds_while_reader_blocked++;
        if (!writer_done) rounds_while_writing++;
        if (round % 20 == 0) sched_yield();
    }

    /* Wake the reader. */
    CHECK(write(pipe_fds[1], "r", 1) == 1);
    CHECK(pthread_join(reader_thread, NULL) == 0);
    CHECK(pthread_join(writer_thread, NULL) == 0);
    CHECK(reader_done == 1 && reader_byte == 'r');
    CHECK(writer_done == 1 && writer_result == WRITE_BYTES);
    CHECK(rounds_while_reader_blocked == ROUNDS);
    printf("rounds while the disk write ran: %d\n", rounds_while_writing);
    unlink(FILE_PATH);
    close(pipe_fds[0]);
    close(pipe_fds[1]);

    if (failures == 0) {
        printf("PASS test_fdthreads\n");
        return 0;
    }
    printf("FAIL test_fdthreads: %d failures\n", failures);
    return 1;
}
