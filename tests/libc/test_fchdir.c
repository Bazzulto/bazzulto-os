/* fchdir and physical path resolution.
 *
 * The working directory is a path in the kernel (Process::cwd_path). fchdir
 * takes it from the path a directory descriptor remembered at open, which
 * rename keeps current, so it must work for a mount root and for an
 * ordinary directory on both Btrfs volumes, after the directory moved, and
 * relative paths must work afterwards. `..` is resolved against the real
 * tree: every component before it must exist, and after a symbolic link it
 * goes to the parent of the link's target. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define ROOT "/data/temp/kernel_fchdir"
#define HOME_DIRECTORY "/home/user/kernel_fchdir"

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

/* The working directory is `expected`. */
static int cwd_is(const char *expected)
{
    char buffer[512];
    if (!getcwd(buffer, sizeof buffer)) return 0;
    if (strcmp(buffer, expected) != 0) {
        printf("  getcwd: %s, expected %s\n", buffer, expected);
        return 0;
    }
    return 1;
}

/* Create `path` holding `text`. */
static int write_file(const char *path, const char *text)
{
    int fd = open(path, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0) return 0;
    int ok = write(fd, text, strlen(text)) == (ssize_t)strlen(text);
    return close(fd) == 0 && ok;
}

/* `path` (relative or absolute) holds `text`. */
static int file_holds(const char *path, const char *text)
{
    char buffer[64] = { 0 };
    int fd = open(path, O_RDONLY);
    if (fd < 0) return 0;
    ssize_t length = read(fd, buffer, sizeof buffer - 1);
    close(fd);
    return length == (ssize_t)strlen(text) && memcmp(buffer, text, length) == 0;
}

/* fchdir to the directory `fd`, then the working directory is `expected`
 * and a relative create lands there. */
static void check_fchdir(int fd, const char *expected, const char *file_name)
{
    char absolute[512];
    CHECK(chdir("/") == 0);
    CHECK(fchdir(fd) == 0);
    CHECK(cwd_is(expected));
    CHECK(write_file(file_name, "rel\n"));
    snprintf(absolute, sizeof absolute, "%s/%s", strcmp(expected, "/") ? expected : "", file_name);
    CHECK(file_holds(absolute, "rel\n"));
    CHECK(unlink(file_name) == 0);
}

int main(void)
{
    CHECK(mkdir(ROOT, 0755) == 0);
    CHECK(mkdir(ROOT "/sub", 0755) == 0);
    CHECK(mkdir(HOME_DIRECTORY, 0755) == 0);

    /* An ordinary directory and a mount root on each volume. */
    int sub = open(ROOT "/sub", O_RDONLY | O_DIRECTORY);
    int home_directory = open(HOME_DIRECTORY, O_RDONLY | O_DIRECTORY);
    int home_root = open("/home/user", O_RDONLY | O_DIRECTORY);
    int root = open("/", O_RDONLY | O_DIRECTORY);
    CHECK(sub >= 0 && home_directory >= 0 && home_root >= 0 && root >= 0);
    check_fchdir(sub, ROOT "/sub", "f1");
    check_fchdir(home_directory, HOME_DIRECTORY, "f2");
    check_fchdir(home_root, "/home/user", "kernel_fchdir_f3");
    check_fchdir(root, "/", "data/temp/kernel_fchdir/f4");

    /* Opened by a relative path with `..`, and through a symbolic link:
     * the descriptor names the directory itself. */
    CHECK(chdir(ROOT) == 0);
    int relative = open("sub/../sub", O_RDONLY | O_DIRECTORY);
    CHECK(symlink(HOME_DIRECTORY, ROOT "/to_home") == 0);
    int through_link = open("to_home", O_RDONLY | O_DIRECTORY);
    CHECK(relative >= 0 && through_link >= 0);
    check_fchdir(relative, ROOT "/sub", "f5");
    check_fchdir(through_link, HOME_DIRECTORY, "f6");

    /* fchdir follows the directory after a rename of it and of its parent;
     * so does the working directory of a process inside it. */
    CHECK(write_file(ROOT "/sub/kept", "kept\n"));
    CHECK(chdir(ROOT "/sub") == 0);
    CHECK(rename(ROOT "/sub", ROOT "/moved") == 0);
    CHECK(cwd_is(ROOT "/moved"));
    CHECK(file_holds("kept", "kept\n"));
    check_fchdir(sub, ROOT "/moved", "f7");
    CHECK(rename(ROOT, ROOT "2") == 0);
    check_fchdir(sub, ROOT "2/moved", "f8");
    CHECK(file_holds("kept", "kept\n"));
    CHECK(rename(ROOT "2", ROOT) == 0);
    check_fchdir(relative, ROOT "/moved", "f9");

    /* fchdir on a file is ENOTDIR; on a closed descriptor EBADF. */
    int file = open(ROOT "/moved/kept", O_RDONLY);
    errno = 0;
    CHECK(fchdir(file) == -1 && errno == ENOTDIR);
    close(file);
    errno = 0;
    CHECK(fchdir(file) == -1 && errno == EBADF);

    /* `..` is checked and physical. */
    CHECK(chdir(ROOT) == 0);
    errno = 0;
    CHECK(chdir("missing/..") == -1 && errno == ENOENT);
    errno = 0;
    CHECK(chdir("moved/kept/..") == -1 && errno == ENOTDIR);
    errno = 0;
    CHECK(open("missing/../moved/kept", O_RDONLY) == -1);
    CHECK(chdir("moved/..") == 0 && cwd_is(ROOT));
    /* After a link to a directory on the other volume, `..` is the parent
     * of the target, not the directory holding the link. */
    CHECK(chdir("to_home/..") == 0 && cwd_is("/home/user"));
    struct stat through, direct;
    CHECK(stat(ROOT "/to_home/..", &through) == 0 && stat("/home/user", &direct) == 0);
    CHECK(through.st_ino == direct.st_ino && through.st_dev == direct.st_dev);
    /* Out of a mounted volume and back in. */
    CHECK(chdir("/home/user/../user/kernel_fchdir") == 0 && cwd_is(HOME_DIRECTORY));
    CHECK(chdir("../../..") == 0 && cwd_is("/"));
    /* A relative symbolic link target with `..` in it. */
    CHECK(symlink("../moved/kept", ROOT "/moved/up_and_back") == 0);
    CHECK(file_holds(ROOT "/moved/up_and_back", "kept\n"));

    close(sub);
    close(home_directory);
    close(home_root);
    close(root);
    close(relative);
    close(through_link);
    if (failures == 0) printf("PASS test_fchdir\n");
    return failures != 0;
}
