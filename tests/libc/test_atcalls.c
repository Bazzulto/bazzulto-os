/* The *at system calls with a real directory descriptor, access() modes,
 * and `..` in a relative symbolic link target.
 *
 * A relative path given to an *at call starts at the directory open on
 * `dirfd`. The kernel names that directory by the canonical path `open`
 * recorded in the descriptor and resolves the joined path from `/`, so a
 * descriptor on the separately mounted /home/user volume works too, `..`
 * climbs out of that volume, and a path going down from /home enters it.
 * An absolute path ignores `dirfd`; a relative one fails with EBADF for a
 * descriptor that is not open and ENOTDIR for one that is not a directory.
 *
 * access() checks the requested mode against the file's permission bits
 * with the real user and group ids. The suite runs as `user` (uid 1000),
 * so a file without read permission must be refused. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define ROOT "/data/temp/kernel_at"
#define HOME_DIRECTORY "/home/user/kernel_at"

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

/* `call` fails with `expected_errno`. */
#define CHECK_ERRNO(call, expected_errno) \
    do { errno = 0; CHECK((call) == -1 && errno == (expected_errno)); } while (0)

/* Create `name` under the directory `dirfd`, holding `text`. */
static int write_file_at(int dirfd, const char *name, const char *text)
{
    int fd = openat(dirfd, name, O_CREAT | O_WRONLY | O_TRUNC, 0644);
    if (fd < 0) return 0;
    int ok = write(fd, text, strlen(text)) == (ssize_t)strlen(text);
    return close(fd) == 0 && ok;
}

/* `name` under the directory `dirfd` holds `text`. */
static int file_holds_at(int dirfd, const char *name, const char *text)
{
    char buffer[64] = { 0 };
    int fd = openat(dirfd, name, O_RDONLY);
    if (fd < 0) return 0;
    ssize_t length = read(fd, buffer, sizeof buffer - 1);
    close(fd);
    return length == (ssize_t)strlen(text) && memcmp(buffer, text, length) == 0;
}

/* The two stat results are the same file. */
static int same_file(const struct stat *first, const struct stat *second)
{
    return first->st_ino == second->st_ino && first->st_dev == second->st_dev;
}

static void check_dirfd_calls(void)
{
    struct stat through_dirfd, direct;
    char target[64];
    int dirfd = open(ROOT, O_RDONLY | O_DIRECTORY);
    CHECK(dirfd >= 0);

    /* openat and mkdirat create below the directory, not the cwd. */
    CHECK(chdir("/") == 0);
    CHECK(write_file_at(dirfd, "f", "abc"));
    CHECK(file_holds_at(AT_FDCWD, ROOT "/f", "abc"));
    CHECK(mkdirat(dirfd, "sub", 0755) == 0);
    CHECK(stat(ROOT "/sub", &direct) == 0 && S_ISDIR(direct.st_mode));
    CHECK(write_file_at(dirfd, "sub/../sub/inner", "in"));
    CHECK(file_holds_at(AT_FDCWD, ROOT "/sub/inner", "in"));

    /* fstatat: a name, the directory itself with AT_EMPTY_PATH, and a
     * symbolic link itself with AT_SYMLINK_NOFOLLOW. */
    CHECK(fstatat(dirfd, "f", &through_dirfd, 0) == 0 && through_dirfd.st_size == 3);
    CHECK(fstatat(dirfd, "", &through_dirfd, AT_EMPTY_PATH) == 0);
    CHECK(stat(ROOT, &direct) == 0 && same_file(&through_dirfd, &direct));
    CHECK(fstat(dirfd, &through_dirfd) == 0 && same_file(&through_dirfd, &direct));
    CHECK_ERRNO(fstatat(dirfd, "", &through_dirfd, 0), ENOENT);

    /* symlinkat and readlinkat; lstat-like fstatat sees the link. */
    CHECK(symlinkat("f", dirfd, "link") == 0);
    CHECK(readlinkat(dirfd, "link", target, sizeof target) == 1 && target[0] == 'f');
    CHECK(fstatat(dirfd, "link", &through_dirfd, AT_SYMLINK_NOFOLLOW) == 0 && S_ISLNK(through_dirfd.st_mode));
    CHECK(fstatat(dirfd, "link", &through_dirfd, 0) == 0 && S_ISREG(through_dirfd.st_mode));

    /* renameat and linkat between two directory descriptors. */
    int sub = openat(dirfd, "sub", O_RDONLY | O_DIRECTORY);
    CHECK(sub >= 0);
    CHECK(renameat(dirfd, "f", sub, "g") == 0);
    CHECK(file_holds_at(AT_FDCWD, ROOT "/sub/g", "abc"));
    CHECK(access(ROOT "/f", F_OK) == -1);
    CHECK(linkat(sub, "g", dirfd, "hard", 0) == 0);
    CHECK(fstatat(dirfd, "hard", &through_dirfd, 0) == 0 && through_dirfd.st_nlink == 2);

    /* fchmodat, fchownat, utimensat, faccessat through the descriptor. */
    CHECK(fchmodat(sub, "g", 0600, 0) == 0);
    CHECK(fstatat(sub, "g", &through_dirfd, 0) == 0 && (through_dirfd.st_mode & 0777) == 0600);
    CHECK(fchownat(sub, "g", (uid_t)-1, (gid_t)-1, 0) == 0);
    CHECK(utimensat(sub, "g", NULL, 0) == 0);
    CHECK(faccessat(sub, "g", R_OK | W_OK, 0) == 0);
    CHECK_ERRNO(faccessat(sub, "g", X_OK, 0), EACCES);

    /* The descriptor follows its directory through a rename. */
    CHECK(rename(ROOT "/sub", ROOT "/moved") == 0);
    CHECK(file_holds_at(sub, "g", "abc"));

    /* unlinkat, with and without AT_REMOVEDIR. */
    CHECK(unlinkat(sub, "g", 0) == 0);
    CHECK(unlinkat(sub, "inner", 0) == 0);
    CHECK_ERRNO(unlinkat(dirfd, "moved", 0), EISDIR);
    CHECK(unlinkat(dirfd, "moved", AT_REMOVEDIR) == 0);
    CHECK(unlinkat(dirfd, "link", 0) == 0 && unlinkat(dirfd, "hard", 0) == 0);

    /* Errors: a descriptor that is not open, or not a directory. An
     * absolute path ignores the descriptor, even a bad one. */
    CHECK(write_file_at(dirfd, "plain", "p"));
    int file = openat(dirfd, "plain", O_RDONLY);
    int pipe_ends[2];
    CHECK(file >= 0 && pipe(pipe_ends) == 0);
    CHECK_ERRNO(openat(file, "x", O_RDONLY), ENOTDIR);
    CHECK_ERRNO(mkdirat(pipe_ends[0], "x", 0755), ENOTDIR);
    CHECK_ERRNO(fstatat(file, "x", &through_dirfd, 0), ENOTDIR);
    CHECK_ERRNO(openat(999, "x", O_RDONLY), EBADF);
    CHECK_ERRNO(unlinkat(-5, "x", 0), EBADF);
    CHECK(fstatat(999, ROOT "/plain", &through_dirfd, 0) == 0);
    int absolute = openat(file, ROOT "/plain", O_RDONLY);
    CHECK(absolute >= 0);
    close(absolute);
    close(file);
    close(pipe_ends[0]);
    close(pipe_ends[1]);
    CHECK_ERRNO(openat(file, "plain", O_RDONLY), EBADF);
    CHECK(unlinkat(dirfd, "plain", 0) == 0);

    close(sub);
    close(dirfd);
}

static void check_mounted_volume(void)
{
    struct stat through_dirfd, direct;
    int home_directory = open(HOME_DIRECTORY, O_RDONLY | O_DIRECTORY);
    int home_root = open("/home/user", O_RDONLY | O_DIRECTORY);
    int home = open("/home", O_RDONLY | O_DIRECTORY);
    CHECK(home_directory >= 0 && home_root >= 0 && home >= 0);

    /* A descriptor inside the second volume. */
    CHECK(write_file_at(home_directory, "x", "home"));
    CHECK(file_holds_at(AT_FDCWD, HOME_DIRECTORY "/x", "home"));
    CHECK(mkdirat(home_root, "kernel_at/d", 0755) == 0);
    CHECK(stat(HOME_DIRECTORY "/d", &direct) == 0 && S_ISDIR(direct.st_mode));

    /* `..` from it: inside the volume, then out of it to the root volume. */
    CHECK(file_holds_at(home_directory, "../kernel_at/x", "home"));
    CHECK(write_file_at(AT_FDCWD, ROOT "/marker", "root"));
    CHECK(file_holds_at(home_directory, "../../../data/temp/kernel_at/marker", "root"));
    CHECK(fstatat(home_root, "..", &through_dirfd, 0) == 0);
    CHECK(stat("/home", &direct) == 0 && same_file(&through_dirfd, &direct));

    /* Down from /home into the volume mounted on /home/user. */
    CHECK(fstatat(home, "user/kernel_at/x", &through_dirfd, 0) == 0);
    CHECK(stat(HOME_DIRECTORY "/x", &direct) == 0 && same_file(&through_dirfd, &direct));

    /* renameat across the two directories of the same volume. */
    CHECK(renameat(home_directory, "x", home_root, "kernel_at/d/y") == 0);
    CHECK(file_holds_at(AT_FDCWD, HOME_DIRECTORY "/d/y", "home"));
    CHECK(unlinkat(home_directory, "d/y", 0) == 0);
    CHECK(unlinkat(home_root, "kernel_at/d", AT_REMOVEDIR) == 0);

    close(home_directory);
    close(home_root);
    close(home);
}

static void check_access_modes(void)
{
    /* The suite runs as an ordinary user; root may read anything. */
    CHECK(getuid() != 0);

    CHECK(write_file_at(AT_FDCWD, ROOT "/write_only", "w"));
    CHECK(chmod(ROOT "/write_only", 0200) == 0);
    CHECK(access(ROOT "/write_only", F_OK) == 0);
    CHECK(access(ROOT "/write_only", W_OK) == 0);
    CHECK_ERRNO(access(ROOT "/write_only", R_OK), EACCES);
    CHECK_ERRNO(access(ROOT "/write_only", R_OK | W_OK), EACCES);
    CHECK_ERRNO(access(ROOT "/write_only", X_OK), EACCES);
    CHECK_ERRNO(faccessat(AT_FDCWD, ROOT "/write_only", R_OK, AT_EACCESS), EACCES);

    CHECK(write_file_at(AT_FDCWD, ROOT "/program", "#!/bin/sh\n"));
    CHECK(chmod(ROOT "/program", 0755) == 0);
    CHECK(access(ROOT "/program", R_OK | W_OK | X_OK) == 0);

    /* Owned by root: 0600 shuts everyone else out, 0755 lets them run it. */
    CHECK(access("/system/config/shadow", F_OK) == 0);
    CHECK_ERRNO(access("/system/config/shadow", R_OK), EACCES);
    CHECK(access("/system/bin/sh", R_OK | X_OK) == 0);
    CHECK_ERRNO(access("/system/bin/sh", W_OK), EACCES);
    CHECK(access("/system/bin", X_OK) == 0);

    CHECK_ERRNO(access(ROOT "/missing", F_OK), ENOENT);
    CHECK_ERRNO(access(ROOT "/program", 8), EINVAL);

    CHECK(unlink(ROOT "/write_only") == 0 && unlink(ROOT "/program") == 0);
}

static void check_symlink_with_dot_dot(void)
{
    int dirfd = open(ROOT, O_RDONLY | O_DIRECTORY);
    int home_directory = open(HOME_DIRECTORY, O_RDONLY | O_DIRECTORY);
    CHECK(dirfd >= 0 && home_directory >= 0);
    CHECK(mkdirat(dirfd, "a", 0755) == 0 && mkdirat(dirfd, "b", 0755) == 0);
    CHECK(write_file_at(dirfd, "b/t", "target"));

    /* Resolved from the directory holding the link: a/../b/t. */
    CHECK(symlinkat("../b/t", dirfd, "a/up") == 0);
    CHECK(file_holds_at(dirfd, "a/up", "target"));
    /* From the second volume, `..` climbs out of it. */
    CHECK(symlinkat("../../../data/temp/kernel_at/b/t", home_directory, "cross") == 0);
    CHECK(file_holds_at(home_directory, "cross", "target"));

    CHECK(unlinkat(home_directory, "cross", 0) == 0);
    close(dirfd);
    close(home_directory);
}

int main(void)
{
    CHECK(mkdir(ROOT, 0755) == 0);
    CHECK(mkdir(HOME_DIRECTORY, 0755) == 0);
    check_dirfd_calls();
    check_mounted_volume();
    check_access_modes();
    check_symlink_with_dot_dot();
    if (failures == 0) printf("PASS test_atcalls\n");
    return failures != 0;
}
