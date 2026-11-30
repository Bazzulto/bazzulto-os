/* Named pipes and Unix sockets on a Btrfs directory, by relative paths.
 * Both used to work only in tmpfs: Btrfs refused the in-memory inode, and
 * the paths were not resolved against the working directory. Now the disk
 * keeps an S_IFIFO / S_IFSOCK inode owned by the caller, and opening or
 * connecting to it reaches the in-memory pipe or socket. Runs in
 * /home/user, which is Btrfs. */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

static void fifo(void)
{
    struct stat status;
    unlink("fifo_t");
    CHECK(mkfifo("fifo_t", 0640) == 0);
    CHECK(stat("fifo_t", &status) == 0);
    CHECK(S_ISFIFO(status.st_mode));
    CHECK((status.st_mode & 0777) == 0640);
    CHECK(status.st_uid == getuid());
    CHECK(mkfifo("fifo_t", 0640) == -1 && errno == EEXIST);

    int reader = open("fifo_t", O_RDONLY);
    CHECK(reader >= 0);
    pid_t child = fork();
    if (child == 0) {
        int writer = open("fifo_t", O_WRONLY);
        _exit(writer >= 0 && write(writer, "ping", 4) == 4 ? 0 : 1);
    }
    char buffer[8] = {0};
    CHECK(read(reader, buffer, 4) == 4 && memcmp(buffer, "ping", 4) == 0);
    int child_status = 0;
    waitpid(child, &child_status, 0);
    CHECK(WIFEXITED(child_status) && WEXITSTATUS(child_status) == 0);
    close(reader);
    CHECK(unlink("fifo_t") == 0);
}

static void unix_socket(void)
{
    struct sockaddr_un address;
    memset(&address, 0, sizeof(address));
    address.sun_family = AF_UNIX;
    strcpy(address.sun_path, "sock_t");
    unlink("sock_t");

    int listener = socket(AF_UNIX, SOCK_STREAM, 0);
    CHECK(bind(listener, (struct sockaddr *)&address, sizeof(address)) == 0);
    CHECK(listen(listener, 1) == 0);
    struct stat status;
    CHECK(stat("sock_t", &status) == 0 && S_ISSOCK(status.st_mode));
    CHECK(status.st_uid == getuid());
    int second = socket(AF_UNIX, SOCK_STREAM, 0);
    CHECK(bind(second, (struct sockaddr *)&address, sizeof(address)) == -1 && errno == EADDRINUSE);
    close(second);

    pid_t child = fork();
    if (child == 0) {
        int client = socket(AF_UNIX, SOCK_STREAM, 0);
        if (connect(client, (struct sockaddr *)&address, sizeof(address)) != 0)
            _exit(1);
        _exit(write(client, "hello", 5) == 5 ? 0 : 2);
    }
    int server = accept(listener, NULL, NULL);
    CHECK(server >= 0);
    char buffer[8] = {0};
    CHECK(read(server, buffer, 5) == 5 && memcmp(buffer, "hello", 5) == 0);
    int child_status = 0;
    waitpid(child, &child_status, 0);
    CHECK(WIFEXITED(child_status) && WEXITSTATUS(child_status) == 0);
    close(server);
    close(listener);

    /* The listening socket is gone: the name remains, nobody answers. */
    int late = socket(AF_UNIX, SOCK_STREAM, 0);
    CHECK(connect(late, (struct sockaddr *)&address, sizeof(address)) == -1 && errno == ECONNREFUSED);
    close(late);
    CHECK(unlink("sock_t") == 0);

    /* Closing a socket frees its slot: more sockets than the kernel table
     * holds (64) can be made one after another. */
    for (int i = 0; i < 100; i++) {
        int transient = socket(AF_UNIX, SOCK_STREAM, 0);
        CHECK(transient >= 0);
        close(transient);
    }
}

int main(void)
{
    if (chdir("/home/user") != 0) {
        printf("FAIL chdir errno %d\n", errno);
        return 1;
    }
    fifo();
    unix_socket();
    if (failures == 0)
        printf("PASS test_special\n");
    return failures != 0;
}
