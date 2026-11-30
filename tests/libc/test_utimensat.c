/* File times: create, write and directory changes stamp them, stat reports
 * them, utimensat/futimens set them (UTIME_NOW, UTIME_OMIT, NULL,
 * AT_SYMLINK_NOFOLLOW). Also the *at calls that musl maps onto the plain
 * kernel calls, and sethostname refused to a non-root user. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define DIRECTORY "/data/temp/kernel_utimensat"
#define FILE_PATH DIRECTORY "/file"
#define LINK_PATH DIRECTORY "/link"

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

/* Within a few seconds of the wall clock. */
static int is_recent(time_t seconds)
{
    time_t now = time(NULL);
    return seconds <= now + 1 && seconds >= now - 5;
}

int main(void)
{
    struct stat status;
    time_t start = time(NULL);
    CHECK(start > 1600000000);

    CHECK(mkdir(DIRECTORY, 0755) == 0);
    int fd = open(FILE_PATH, O_CREAT | O_WRONLY, 0644);
    CHECK(fd >= 0);
    CHECK(fstat(fd, &status) == 0);
    CHECK(is_recent(status.st_atime) && is_recent(status.st_mtime) && is_recent(status.st_ctime));

    /* Explicit times, nanoseconds kept. */
    struct timespec explicit_times[2] = { { 1000, 5 }, { 2000, 7 } };
    CHECK(utimensat(AT_FDCWD, FILE_PATH, explicit_times, 0) == 0);
    CHECK(stat(FILE_PATH, &status) == 0);
    CHECK(status.st_atim.tv_sec == 1000 && status.st_atim.tv_nsec == 5);
    CHECK(status.st_mtim.tv_sec == 2000 && status.st_mtim.tv_nsec == 7);
    CHECK(is_recent(status.st_ctime));

    /* UTIME_OMIT keeps a time, UTIME_NOW sets it to now. */
    struct timespec omit_now[2] = { { 0, UTIME_OMIT }, { 0, UTIME_NOW } };
    CHECK(utimensat(AT_FDCWD, FILE_PATH, omit_now, 0) == 0);
    CHECK(stat(FILE_PATH, &status) == 0);
    CHECK(status.st_atime == 1000 && is_recent(status.st_mtime));

    /* A write moves mtime. */
    CHECK(utimensat(AT_FDCWD, FILE_PATH, explicit_times, 0) == 0);
    CHECK(write(fd, "data", 4) == 4);
    CHECK(fstat(fd, &status) == 0);
    CHECK(status.st_atime == 1000 && is_recent(status.st_mtime));

    /* futimens with NULL sets both to now. */
    CHECK(utimensat(AT_FDCWD, FILE_PATH, explicit_times, 0) == 0);
    CHECK(futimens(fd, NULL) == 0);
    CHECK(fstat(fd, &status) == 0);
    CHECK(is_recent(status.st_atime) && is_recent(status.st_mtime));
    close(fd);

    struct timespec bad[2] = { { 0, 1000000000 }, { 0, 0 } };
    CHECK(utimensat(AT_FDCWD, FILE_PATH, bad, 0) == -1 && errno == EINVAL);
    CHECK(utimensat(AT_FDCWD, DIRECTORY "/missing", NULL, 0) == -1 && errno == ENOENT);

    /* AT_SYMLINK_NOFOLLOW changes the link, not its target. */
    CHECK(symlinkat("file", AT_FDCWD, LINK_PATH) == 0);
    struct timespec link_times[2] = { { 3000, 0 }, { 3000, 0 } };
    CHECK(utimensat(AT_FDCWD, LINK_PATH, link_times, AT_SYMLINK_NOFOLLOW) == 0);
    CHECK(lstat(LINK_PATH, &status) == 0 && status.st_mtime == 3000);
    CHECK(stat(LINK_PATH, &status) == 0 && is_recent(status.st_mtime));

    /* A new entry moves the directory's mtime. */
    CHECK(utimensat(AT_FDCWD, DIRECTORY, explicit_times, 0) == 0);
    CHECK(linkat(AT_FDCWD, FILE_PATH, AT_FDCWD, DIRECTORY "/hard", 0) == 0);
    CHECK(stat(DIRECTORY, &status) == 0 && is_recent(status.st_mtime));
    CHECK(stat(FILE_PATH, &status) == 0 && status.st_nlink == 2);
    CHECK(faccessat(AT_FDCWD, DIRECTORY "/hard", F_OK, 0) == 0);
    CHECK(faccessat(AT_FDCWD, DIRECTORY "/missing", F_OK, 0) == -1 && errno == ENOENT);

    if (geteuid() != 0)
        CHECK(sethostname("other", 5) == -1 && errno == EPERM);

    if (failures) {
        printf("FAIL test_utimensat: %d check(s)\n", failures);
        return 1;
    }
    printf("PASS test_utimensat\n");
    return 0;
}
