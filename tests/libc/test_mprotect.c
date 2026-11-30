/* mprotect: permissions are enforced per page, contents survive a change of
 * protection, and a forbidden access ends the process with SIGSEGV. The
 * forbidden accesses run in a child, because the kernel does not offer
 * SIGSEGV to a handler. */
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

enum access { READ, WRITE };

/* 1 when the access is refused with SIGSEGV, 0 when it succeeds. */
static int faults(volatile char *address, enum access kind)
{
    pid_t child = fork();
    if (child == 0) {
        if (kind == WRITE)
            *address = 'x';
        else if (*address == 0x7f)
            _exit(2);
        _exit(0);
    }
    int status = 0;
    waitpid(child, &status, 0);
    return WIFSIGNALED(status) && WTERMSIG(status) == SIGSEGV;
}

int main(void)
{
    char *area = mmap(NULL, 4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(area != MAP_FAILED);
    for (int page = 0; page < 4; page++)
        area[page * PAGE] = 'a' + page;

    /* Read-only in the middle of the mapping. */
    CHECK(mprotect(area + PAGE, 2 * PAGE, PROT_READ) == 0);
    CHECK(area[PAGE] == 'b' && area[2 * PAGE] == 'c');
    CHECK(faults(area + PAGE, WRITE));
    CHECK(faults(area + 2 * PAGE, WRITE));
    CHECK(!faults(area, WRITE));
    CHECK(!faults(area + 3 * PAGE, WRITE));
    CHECK(!faults(area + PAGE, READ));

    /* No access at all, then back: the contents are still there. */
    CHECK(mprotect(area + PAGE, PAGE, PROT_NONE) == 0);
    CHECK(faults(area + PAGE, READ));
    CHECK(mprotect(area + PAGE, 2 * PAGE, PROT_READ | PROT_WRITE) == 0);
    CHECK(area[PAGE] == 'b');
    area[PAGE] = 'B';
    area[2 * PAGE] = 'C';
    CHECK(area[PAGE] == 'B' && area[2 * PAGE] == 'C');

    /* A page shared with a child after fork stays private when written. */
    CHECK(!faults(area + PAGE, WRITE));
    CHECK(area[PAGE] == 'B');

    /* Reserve without access, then open up pages that were never touched. */
    char *reserved = mmap(NULL, 3 * PAGE, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(reserved != MAP_FAILED);
    CHECK(faults(reserved + PAGE, READ));
    CHECK(mprotect(reserved + PAGE, PAGE, PROT_READ | PROT_WRITE) == 0);
    reserved[PAGE] = 'r';
    CHECK(reserved[PAGE] == 'r');
    CHECK(faults(reserved, WRITE));
    CHECK(faults(reserved + 2 * PAGE, WRITE));

    /* A read-only mapping from the start. */
    char *constant = mmap(NULL, PAGE, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(constant != MAP_FAILED && constant[0] == 0);
    CHECK(faults(constant, WRITE));

    /* A range that is not mapped. */
    CHECK(munmap(reserved, 3 * PAGE) == 0);
    CHECK(mprotect(reserved, PAGE, PROT_READ) == -1 && errno == ENOMEM);

    if (failures) {
        printf("FAIL test_mprotect: %d check(s)\n", failures);
        return 1;
    }
    printf("PASS test_mprotect\n");
    return 0;
}
