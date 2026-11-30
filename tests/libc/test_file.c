/* File I/O through musl: create, write, append, seek, stat, rename, links,
 * directories. Runs in /data/temp, which every user may write. */
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

int main(void)
{
    const char *dir = "/data/temp/test_file_dir";
    const char *file = "/data/temp/test_file_dir/a.txt";
    const char *moved = "/data/temp/test_file_dir/b.txt";
    const char *hard = "/data/temp/test_file_dir/hard";
    const char *soft = "/data/temp/test_file_dir/soft";
    char buffer[64];
    struct stat status;

    CHECK(mkdir(dir, 0755) == 0);

    int fd = open(file, O_WRONLY | O_CREAT | O_TRUNC, 0640);
    CHECK(fd >= 0);
    CHECK(write(fd, "hello ", 6) == 6);
    CHECK(close(fd) == 0);

    fd = open(file, O_WRONLY | O_APPEND);
    CHECK(fd >= 0);
    CHECK(write(fd, "world\n", 6) == 6);
    CHECK(close(fd) == 0);

    CHECK(stat(file, &status) == 0);
    CHECK(status.st_size == 12);
    CHECK(S_ISREG(status.st_mode));
    CHECK((status.st_mode & 0777) == 0640);
    CHECK(status.st_uid == getuid());
    CHECK(status.st_nlink == 1);

    fd = open(file, O_RDONLY);
    CHECK(fd >= 0);
    CHECK(fstat(fd, &status) == 0 && status.st_size == 12);
    CHECK(lseek(fd, 6, SEEK_SET) == 6);
    memset(buffer, 0, sizeof buffer);
    CHECK(read(fd, buffer, sizeof buffer) == 6);
    CHECK(strcmp(buffer, "world\n") == 0);
    CHECK(close(fd) == 0);

    FILE *stream = fopen(file, "r");
    CHECK(stream != NULL);
    CHECK(stream && fgets(buffer, sizeof buffer, stream) && strcmp(buffer, "hello world\n") == 0);
    if (stream) fclose(stream);

    CHECK(chmod(file, 0600) == 0);
    CHECK(stat(file, &status) == 0 && (status.st_mode & 0777) == 0600);

    CHECK(rename(file, moved) == 0);
    CHECK(access(file, F_OK) != 0);
    CHECK(link(moved, hard) == 0);
    CHECK(stat(hard, &status) == 0 && status.st_nlink == 2);
    CHECK(symlink("b.txt", soft) == 0);
    CHECK(lstat(soft, &status) == 0 && S_ISLNK(status.st_mode));
    CHECK(stat(soft, &status) == 0 && S_ISREG(status.st_mode) && status.st_size == 12);
    ssize_t length = readlink(soft, buffer, sizeof buffer - 1);
    CHECK(length == 5 && strncmp(buffer, "b.txt", 5) == 0);

    int entries = 0;
    DIR *listing = opendir(dir);
    CHECK(listing != NULL);
    if (listing) {
        struct dirent *entry;
        while ((entry = readdir(listing)) != NULL)
            if (entry->d_name[0] != '.') entries++;
        closedir(listing);
    }
    CHECK(entries == 3);

    /* The creat system call (musl's creat() uses open instead) applies the
     * mode through the umask like open does. */
    const char *created = "/data/temp/test_file_dir/creat";
    mode_t old_umask = umask(022);
    fd = syscall(SYS_creat, created, 0664);
    CHECK(fd >= 0);
    CHECK(close(fd) == 0);
    CHECK(stat(created, &status) == 0 && (status.st_mode & 0777) == 0644);
    umask(old_umask);
    CHECK(unlink(created) == 0);

    CHECK(rmdir(dir) != 0);
    CHECK(unlink(soft) == 0 && unlink(hard) == 0 && unlink(moved) == 0);
    CHECK(rmdir(dir) == 0);
    CHECK(stat(dir, &status) != 0 && errno == ENOENT);

    if (failures) {
        printf("FAIL test_file: %d check(s)\n", failures);
        return 1;
    }
    printf("PASS test_file\n");
    return 0;
}
