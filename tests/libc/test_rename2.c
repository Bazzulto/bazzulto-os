/* renameat2 flags: RENAME_NOREPLACE and RENAME_EXCHANGE (Linux semantics).
 *
 * renameat2 used to reach the same system call as renameat, which has no
 * flags argument, so the flags were dropped: NOREPLACE replaced the target
 * anyway and EXCHANGE was a plain rename. Now it is a call of its own.
 * On Btrfs (/home/user) the exchange is one transaction.
 *
 *   - unknown flags, or both flags at once: EINVAL;
 *   - NOREPLACE: EEXIST when the new name exists (it is left alone),
 *     an ordinary rename otherwise;
 *   - EXCHANGE: both names stay and swap what they lead to, a file with a
 *     file or a file with a directory; ENOENT when the new name does not
 *     exist; EINVAL when a directory would move into itself; the working
 *     directory follows a directory that was exchanged.
 *
 * The test runs in the directory named by its argument, /home/user/rename2_t
 * (Btrfs) by default; run_qemu.py runs it a second time in /tmp/rename2_t,
 * where tmpfs does the exchange in memory. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static const char *directory = "/home/user/rename2_t";

/* `directory` + "/" + `name`, in a static buffer. */
static const char *in_directory(const char *name)
{
    static char path[256];
    snprintf(path, sizeof(path), "%s/%s", directory, name);
    return path;
}

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

static void write_file(const char *path, const char *text)
{
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    CHECK(fd >= 0);
    CHECK(write(fd, text, strlen(text)) == (ssize_t)strlen(text));
    close(fd);
}

/* True when `path` holds exactly `text`. */
static int holds(const char *path, const char *text)
{
    char buffer[64] = { 0 };
    int fd = open(path, O_RDONLY);
    if (fd < 0) return 0;
    ssize_t count = read(fd, buffer, sizeof(buffer) - 1);
    close(fd);
    return count == (ssize_t)strlen(text) && memcmp(buffer, text, count) == 0;
}

static int is_directory(const char *path)
{
    struct stat status;
    return stat(path, &status) == 0 && S_ISDIR(status.st_mode);
}

int main(int argc, char **argv)
{
    if (argc > 1)
        directory = argv[1];
    mkdir(directory, 0755);
    CHECK(chdir(directory) == 0);
    write_file("a", "alpha");
    write_file("b", "beta");

    /* Flag checks. */
    errno = 0;
    CHECK(renameat2(AT_FDCWD, "a", AT_FDCWD, "b", RENAME_NOREPLACE | RENAME_EXCHANGE) == -1 && errno == EINVAL);
    errno = 0;
    CHECK(renameat2(AT_FDCWD, "a", AT_FDCWD, "b", 1u << 7) == -1 && errno == EINVAL);
    errno = 0;
    CHECK(renameat2(AT_FDCWD, "a", AT_FDCWD, "b", RENAME_WHITEOUT) == -1 && errno == EINVAL);

    /* NOREPLACE refuses an existing name and changes nothing. */
    errno = 0;
    CHECK(renameat2(AT_FDCWD, "a", AT_FDCWD, "b", RENAME_NOREPLACE) == -1 && errno == EEXIST);
    CHECK(holds("a", "alpha") && holds("b", "beta"));
    /* ...and is an ordinary rename onto a free name. */
    CHECK(renameat2(AT_FDCWD, "a", AT_FDCWD, "c", RENAME_NOREPLACE) == 0);
    CHECK(access("a", F_OK) == -1 && holds("c", "alpha"));
    CHECK(rename("c", "a") == 0);

    /* EXCHANGE swaps two files. */
    CHECK(renameat2(AT_FDCWD, "a", AT_FDCWD, "b", RENAME_EXCHANGE) == 0);
    CHECK(holds("a", "beta") && holds("b", "alpha"));
    /* Exchanging with a missing name: ENOENT, nothing moves. */
    errno = 0;
    CHECK(renameat2(AT_FDCWD, "a", AT_FDCWD, "missing", RENAME_EXCHANGE) == -1 && errno == ENOENT);
    CHECK(holds("a", "beta"));

    /* A file and a directory swap too. */
    CHECK(mkdir("d", 0755) == 0);
    write_file("d/inside", "in");
    CHECK(renameat2(AT_FDCWD, "a", AT_FDCWD, "d", RENAME_EXCHANGE) == 0);
    CHECK(holds("d", "beta") && is_directory("a") && holds("a/inside", "in"));

    /* Two directories, with the working directory inside one of them: it
     * follows the directory to its new name. */
    CHECK(mkdir("e", 0755) == 0);
    CHECK(chdir("a") == 0);
    char from[256];
    snprintf(from, sizeof(from), "%s", in_directory("a"));
    CHECK(renameat2(AT_FDCWD, from, AT_FDCWD, in_directory("e"), RENAME_EXCHANGE) == 0);
    char where[256];
    CHECK(getcwd(where, sizeof(where)) && strcmp(where, in_directory("e")) == 0);
    CHECK(holds("inside", "in"));
    CHECK(chdir(directory) == 0);
    CHECK(is_directory("a") && access("a/inside", F_OK) == -1 && holds("e/inside", "in"));

    /* A directory cannot be exchanged with something inside itself. */
    CHECK(mkdir("e/sub", 0755) == 0);
    errno = 0;
    CHECK(renameat2(AT_FDCWD, "e", AT_FDCWD, "e/sub", RENAME_EXCHANGE) == -1 && errno == EINVAL);
    errno = 0;
    CHECK(renameat2(AT_FDCWD, "e/sub", AT_FDCWD, "e", RENAME_EXCHANGE) == -1 && errno == EINVAL);

    /* rename and renameat (flags 0) still replace. */
    CHECK(renameat(AT_FDCWD, "b", AT_FDCWD, "d") == 0);
    CHECK(holds("d", "alpha") && access("b", F_OK) == -1);

    /* Clean up. */
    unlink("d");
    unlink("e/inside");
    rmdir("e/sub");
    rmdir("e");
    rmdir("a");
    CHECK(chdir("/") == 0);
    CHECK(rmdir(directory) == 0);

    if (failures == 0) {
        printf("PASS test_rename2\n");
        return 0;
    }
    printf("FAIL test_rename2: %d failures\n", failures);
    return 1;
}
