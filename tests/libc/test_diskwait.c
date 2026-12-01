/* Blocking disk I/O (bz-3x0). A process that waits for the disk sleeps
 * until the virtio-blk completion interrupt, and the scheduler runs other
 * processes meanwhile.
 *
 * A child makes one large write(2) to /home/user: a single system call that
 * does megabytes of disk I/O. The parent meanwhile notes the time (at most
 * once per millisecond) and reads a file on the other volume, /, which is
 * another disk. The child reports when its write started and ended. While
 * the kernel busy-waited for the disk, no other process ran inside a system
 * call, so the parent could not run inside that window; now it must, many
 * times. The parent never touches /home/user during the write: the child
 * holds that volume's lock for the whole system call. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define FILE_PATH "/home/user/diskwait_t"
#define WRITE_BYTES (4 * 1024 * 1024)
#define MAX_SAMPLES 100000
/* Samples inside the child's write needed to pass: more than a stray tick
 * between the child's clock read and its system call could explain. */
#define MIN_SAMPLES_INSIDE 5

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

static long long now_microseconds(void)
{
    struct timespec time;
    clock_gettime(CLOCK_MONOTONIC, &time);
    return time.tv_sec * 1000000LL + time.tv_nsec / 1000;
}

/* An ELF file on the root volume starts with 0x7f 'E' 'L' 'F'. */
static int root_volume_read_works(void)
{
    int fd = open("/system/bin/sh", O_RDONLY);
    if (fd < 0) return 0;
    char magic[4];
    int good = read(fd, magic, 4) == 4 && memcmp(magic, "\177ELF", 4) == 0;
    close(fd);
    return good;
}

int main(void)
{
    int report[2];
    CHECK(pipe(report) == 0);

    pid_t child = fork();
    if (child == 0) {
        static char data[WRITE_BYTES];
        memset(data, 'w', WRITE_BYTES);
        int fd = open(FILE_PATH, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (fd < 0) _exit(3);
        long long window[2];
        window[0] = now_microseconds();
        ssize_t written = write(fd, data, WRITE_BYTES);
        window[1] = now_microseconds();
        close(fd);
        if (written != WRITE_BYTES) _exit(4);
        write(report[1], window, sizeof(window));
        _exit(0);
    }
    CHECK(child > 0);
    close(report[1]);

    static long long samples[MAX_SAMPLES];
    int sample_count = 0;
    int root_reads = 0;
    int root_reads_failed = 0;
    int status = 0;
    while (waitpid(child, &status, WNOHANG) == 0) {
        long long now = now_microseconds();
        if (sample_count < MAX_SAMPLES && (sample_count == 0 || now - samples[sample_count - 1] >= 1000)) {
            samples[sample_count++] = now;
            if (root_volume_read_works()) root_reads++; else root_reads_failed++;
        }
    }
    if (!(WIFEXITED(status) && WEXITSTATUS(status) == 0)) {
        printf("FAIL child status %#x\n", status);
        failures++;
    }

    long long window[2] = {0, 0};
    CHECK(read(report[0], window, sizeof(window)) == sizeof(window));
    int inside = 0;
    for (int index = 0; index < sample_count; index++) {
        if (samples[index] > window[0] && samples[index] < window[1]) inside++;
    }
    if (inside < MIN_SAMPLES_INSIDE) {
        printf("FAIL parent ran %d times during the child's write (%lld us)\n", inside, window[1] - window[0]);
        failures++;
    }
    CHECK(root_reads > 0 && root_reads_failed == 0);

    /* The data is all there. */
    int fd = open(FILE_PATH, O_RDONLY);
    CHECK(fd >= 0);
    char buffer[4096];
    long total = 0;
    int intact = 1;
    ssize_t got;
    while ((got = read(fd, buffer, sizeof(buffer))) > 0) {
        for (ssize_t index = 0; index < got; index++) intact &= buffer[index] == 'w';
        total += got;
    }
    close(fd);
    CHECK(intact && total == WRITE_BYTES);
    CHECK(unlink(FILE_PATH) == 0);

    if (failures == 0) printf("PASS test_diskwait\n");
    return failures != 0;
}
