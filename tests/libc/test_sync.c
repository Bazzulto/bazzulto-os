/* The Btrfs write cache (bz-5d3). A change reaches the in-memory tree at
 * once, so every read sees it, and reaches the disk at the next commit:
 * fsync, fdatasync, syncfs, sync(2), or the commit= timer (5 s). Many small
 * writes share one commit instead of one superblock write each.
 *
 * /proc/btrfs tells, per volume, how many commits happened since mount and
 * whether changes wait for one; /home/user is the volume labelled BZZUTHOME. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define FILE_PATH "/home/user/sync_t"
#define SMALL_WRITES 1000

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

/* Commits since mount and the dirty flag of /home/user's volume. */
static void volume_state(long *commits, int *dirty)
{
    *commits = -1;
    *dirty = -1;
    FILE *status = fopen("/proc/btrfs", "r");
    if (!status) return;
    char label[32];
    int interval;
    long count;
    int waiting;
    while (fscanf(status, "%31s commit=%d commits=%ld dirty=%d", label, &interval, &count, &waiting) == 4) {
        if (strcmp(label, "BZZUTHOME") == 0) {
            *commits = count;
            *dirty = waiting;
        }
    }
    fclose(status);
}

/* The file holds SMALL_WRITES records "%07d\n". */
static int file_is_intact(void)
{
    int fd = open(FILE_PATH, O_RDONLY);
    if (fd < 0) return 0;
    char record[9];
    char expected[9];
    int intact = 1;
    for (int index = 0; index < SMALL_WRITES && intact; index++) {
        snprintf(expected, sizeof(expected), "%07d\n", index);
        intact = read(fd, record, 8) == 8 && memcmp(record, expected, 8) == 0;
    }
    intact = intact && read(fd, record, 1) == 0;
    close(fd);
    return intact;
}

int main(void)
{
    long commits, before;
    int dirty;

    /* Start from a committed volume. */
    sync();
    volume_state(&before, &dirty);
    CHECK(before >= 0 && dirty == 0);

    /* Many small writes share commits: only the timer may commit meanwhile. */
    int fd = open(FILE_PATH, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    CHECK(fd >= 0);
    char record[9];
    for (int index = 0; index < SMALL_WRITES; index++) {
        snprintf(record, sizeof(record), "%07d\n", index);
        if (write(fd, record, 8) != 8) { CHECK(!"write"); break; }
    }
    volume_state(&commits, &dirty);
    CHECK(commits - before <= 2);
    /* A read sees what is not committed yet. */
    CHECK(file_is_intact());

    /* fsync commits the volume. */
    CHECK(fsync(fd) == 0);
    volume_state(&commits, &dirty);
    CHECK(dirty == 0 && commits > before);
    CHECK(file_is_intact());

    /* fdatasync and syncfs too. */
    before = commits;
    CHECK(ftruncate(fd, SMALL_WRITES * 8) == 0);
    volume_state(&commits, &dirty);
    CHECK(dirty == 1);
    CHECK(fdatasync(fd) == 0);
    volume_state(&commits, &dirty);
    CHECK(dirty == 0 && commits > before);

    CHECK(ftruncate(fd, SMALL_WRITES * 8) == 0);
    CHECK(syncfs(fd) == 0);
    volume_state(&commits, &dirty);
    CHECK(dirty == 0);
    close(fd);

    /* sync(2), on a change to the directory. */
    CHECK(rename(FILE_PATH, FILE_PATH "2") == 0);
    volume_state(&commits, &dirty);
    CHECK(dirty == 1);
    sync();
    volume_state(&commits, &dirty);
    CHECK(dirty == 0);
    CHECK(rename(FILE_PATH "2", FILE_PATH) == 0);
    CHECK(file_is_intact());

    /* With nobody asking, the commit= timer commits within 5 s. */
    volume_state(&commits, &dirty);
    CHECK(dirty == 1);
    sleep(7);
    volume_state(&commits, &dirty);
    CHECK(dirty == 0);
    CHECK(file_is_intact());

    CHECK(unlink(FILE_PATH) == 0);
    sync();

    if (failures == 0) printf("PASS test_sync\n");
    return failures != 0;
}
