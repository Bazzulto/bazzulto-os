/* Physical frames: fork shares them copy-on-write, and munmap, exit and exec
 * give them back only when no address space maps them any more.
 *
 *   test_memory cow    sharing rules (fork, munmap, MAP_SHARED, mprotect,
 *                      exec with copy-on-write pages pending, threads)
 *   test_memory leak   free memory (/proc/meminfo MemFree) before and after
 *                      some hundred short processes must match
 *
 * The kernel does not offer SIGSEGV to a handler, so every access that must
 * fault runs in a child and the parent checks how it died. */
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096

static int failures;

#define CHECK(condition) \
    do { if (!(condition)) { printf("FAIL %s (line %d, errno %d)\n", #condition, __LINE__, errno); failures++; } } while (0)

static char *self_path;

static int wait_status(pid_t child)
{
    int status = 0;
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    return status;
}

static int exited_zero(pid_t child)
{
    int status = wait_status(child);
    return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

static int killed_by_segv(pid_t child)
{
    int status = wait_status(child);
    return WIFSIGNALED(status) && WTERMSIG(status) == SIGSEGV;
}

static char *map_private(int pages, char fill)
{
    char *area = mmap(NULL, pages * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (area == MAP_FAILED) return NULL;
    for (int page = 0; page < pages; page++)
        memset(area + page * PAGE, fill + page, PAGE);
    return area;
}

static int holds(const char *area, int pages, char fill)
{
    for (int page = 0; page < pages; page++)
        for (int byte = 0; byte < PAGE; byte += 512)
            if (area[page * PAGE + byte] != (char)(fill + page)) return 0;
    return 1;
}

/* Touch fresh memory so the frames a buggy munmap released are handed out
 * again (the free list is LIFO) and overwritten. */
static void reuse_freed_frames(int pages)
{
    char *scratch = mmap(NULL, pages * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (scratch != MAP_FAILED) memset(scratch, 'X', pages * PAGE);
}

/* fork, then munmap in the child: the parent's data must survive. */
static void munmap_in_child(void)
{
    char *area = map_private(16, 'P');
    CHECK(area != NULL);
    pid_t child = fork();
    if (child == 0) {
        if (munmap(area, 16 * PAGE) != 0) _exit(1);
        reuse_freed_frames(64);
        _exit(0);
    }
    CHECK(exited_zero(child));
    CHECK(holds(area, 16, 'P'));
    munmap(area, 16 * PAGE);
}

/* fork, write in both: each sees its own data. */
static void write_in_both(void)
{
    char *area = map_private(4, 'a');
    CHECK(area != NULL);
    pid_t child = fork();
    if (child == 0) {
        memset(area, 'c', 4 * PAGE);
        usleep(20000);
        for (int byte = 0; byte < 4 * PAGE; byte++)
            if (area[byte] != 'c') _exit(1);
        _exit(0);
    }
    memset(area, 'p', 2 * PAGE);
    CHECK(exited_zero(child));
    CHECK(area[0] == 'p' && area[PAGE] == 'p' && area[2 * PAGE] == 'a' + 2 && area[3 * PAGE] == 'a' + 3);
    munmap(area, 4 * PAGE);
}

/* A parent and two children share one frame; the children unmap, write and
 * exit in turn, and every process keeps seeing its own data. */
static void fork_chain(void)
{
    char *area = map_private(2, 'F');
    CHECK(area != NULL);
    pid_t first = fork();
    if (first == 0) {
        pid_t grandchild = fork();
        if (grandchild == 0) {
            usleep(30000);
            if (!holds(area, 2, 'F')) _exit(1);
            memset(area, 'g', 2 * PAGE);
            _exit(area[PAGE] == 'g' ? 0 : 1);
        }
        if (munmap(area, 2 * PAGE) != 0) _exit(1);
        reuse_freed_frames(32);
        _exit(exited_zero(grandchild) ? 0 : 1);
    }
    pid_t second = fork();
    if (second == 0) {
        memset(area, 's', PAGE);
        _exit(area[0] == 's' && area[PAGE] == 'F' + 1 ? 0 : 1);
    }
    CHECK(exited_zero(first));
    CHECK(exited_zero(second));
    CHECK(holds(area, 2, 'F'));
    /* Every child is gone: the parent is the only holder and writes in place. */
    area[0] = 'w';
    CHECK(area[0] == 'w' && area[PAGE] == 'F' + 1);
    munmap(area, 2 * PAGE);
}

/* MAP_SHARED | MAP_ANONYMOUS stays shared across fork, touched or not. */
static void shared_mapping(void)
{
    char *shared = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    CHECK(shared != MAP_FAILED);
    shared[0] = 'a';
    pid_t child = fork();
    if (child == 0) {
        pid_t grandchild = fork();
        if (grandchild == 0) {
            shared[PAGE + 1] = 'g';
            _exit(0);
        }
        shared[0] = 'c';
        shared[PAGE] = 'd';
        _exit(exited_zero(grandchild) ? 0 : 1);
    }
    CHECK(exited_zero(child));
    CHECK(shared[0] == 'c' && shared[PAGE] == 'd' && shared[PAGE + 1] == 'g');
    CHECK(munmap(shared, 2 * PAGE) == 0);
}

/* mprotect in a child must not make a shared frame writable in place, also
 * when the frame had no access at fork time. */
static void mprotect_in_child(void)
{
    char *area = map_private(2, 'm');
    CHECK(area != NULL);
    CHECK(mprotect(area + PAGE, PAGE, PROT_NONE) == 0);
    pid_t child = fork();
    if (child == 0) {
        if (mprotect(area, PAGE, PROT_READ) != 0) _exit(1);
        if (mprotect(area, 2 * PAGE, PROT_READ | PROT_WRITE) != 0) _exit(1);
        area[0] = 'Z';
        area[PAGE] = 'Z';
        _exit(area[0] == 'Z' && area[PAGE] == 'Z' ? 0 : 1);
    }
    CHECK(exited_zero(child));
    CHECK(mprotect(area + PAGE, PAGE, PROT_READ) == 0);
    CHECK(area[0] == 'm' && area[PAGE] == 'm' + 1);
    munmap(area, 2 * PAGE);
}

/* A page of its own in this program's code segment, which the loader maps
 * read-only (the data segments are writable whatever their ELF flags say). */
__attribute__((section(".text.read_only_page"), aligned(PAGE)))
static const char read_only_page[PAGE] = "read-only";

/* Second stage of exec_with_copy_on_write_pending: the new image writes to
 * its own read-only page and must die with SIGSEGV. */
static int exec_stage_two(void)
{
    *(volatile char *)read_only_page = 'W';
    printf("FAIL exec: a read-only page of the new image was writable\n");
    return 1;
}

/* exec after fork with copy-on-write pages pending: nothing of the old
 * image's sharing state may reach the new image. */
static void exec_with_copy_on_write_pending(void)
{
    pid_t child = fork();
    if (child == 0) {
        /* Make the page writable, so fork shares it copy-on-write. */
        if (mprotect((void *)read_only_page, PAGE, PROT_READ | PROT_WRITE) != 0) _exit(2);
        *(volatile char *)read_only_page = 'r';
        pid_t grandchild = fork();
        if (grandchild == 0) _exit(0);
        wait_status(grandchild);
        char *arguments[] = { self_path, "exec-stage-two", NULL };
        execv(self_path, arguments);
        _exit(3);
    }
    CHECK(killed_by_segv(child));
}

static char *thread_area;
static int thread_munmap_result = -2;

static void *unmap_from_thread(void *unused)
{
    (void)unused;
    thread_area = map_private(4, 't');
    thread_munmap_result = thread_area ? munmap(thread_area, 4 * PAGE) : -3;
    return NULL;
}

/* munmap from a thread that is not the thread-group leader. */
static void munmap_from_thread(void)
{
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, unmap_from_thread, NULL) == 0);
    pthread_join(thread, NULL);
    CHECK(thread_munmap_result == 0);
    pid_t child = fork();
    if (child == 0) {
        volatile char value = thread_area[0];
        (void)value;
        _exit(0);
    }
    CHECK(killed_by_segv(child));
}

static long free_kib(void)
{
    char text[256];
    FILE *meminfo = fopen("/proc/meminfo", "r");
    if (!meminfo) return -1;
    long value = -1;
    while (fgets(text, sizeof text, meminfo))
        if (sscanf(text, "MemFree: %ld", &value) == 1) break;
    fclose(meminfo);
    return value;
}

static void run_program(char *const arguments[])
{
    pid_t child = fork();
    if (child == 0) {
        execv(arguments[0], arguments);
        _exit(127);
    }
    CHECK(exited_zero(child));
}

static void *idle_thread(void *unused) { return unused; }

/* One round of short-lived work that allocates frames in every way a
 * process can: exec, exec chains, copy-on-write writes, threads, munmap,
 * MAP_SHARED. */
static void churn(int rounds)
{
    char *true_program[] = { "/system/bin/true", NULL };
    char *exec_chain[] = { "/system/bin/sh", "-c", "exec /system/bin/sh -c 'exec /system/bin/true'", NULL };
    char *area = map_private(8, 'L');
    for (int round = 0; round < rounds && !failures; round++) {
        run_program(true_program);
        run_program(exec_chain);

        pid_t child = fork();
        if (child == 0) {
            memset(area, 'w', 8 * PAGE);
            reuse_freed_frames(8);
            _exit(0);
        }
        CHECK(exited_zero(child));

        pthread_t thread;
        CHECK(pthread_create(&thread, NULL, idle_thread, NULL) == 0);
        pthread_join(thread, NULL);

        char *scratch = map_private(16, 's');
        CHECK(scratch != NULL && munmap(scratch, 16 * PAGE) == 0);

        char *shared = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
        child = fork();
        if (child == 0) {
            shared[0] = 1;
            _exit(0);
        }
        CHECK(exited_zero(child));
        CHECK(munmap(shared, 2 * PAGE) == 0);
    }
    munmap(area, 8 * PAGE);
}

static int leak(void)
{
    const int rounds = 100;
    /* Warm-up: kernel heap, slab classes and caches reach their working size. */
    churn(10);
    long before = free_kib();
    churn(rounds);
    long after = free_kib();
    /* 4 processes, 1 thread and 4 execs per round. */
    printf("leak: %d processes and threads, MemFree before %ld KiB, after %ld KiB, lost %ld KiB\n",
           rounds * 5, before, after, before - after);
    CHECK(before > 0 && after > 0);
    /* Room for kernel heap growth; a leak of one 4 KiB frame per process
     * alone would lose 1600 KiB here. */
    CHECK(before - after < 512);
    if (failures) {
        printf("FAIL test_memory leak: %d check(s)\n", failures);
        return 1;
    }
    printf("PASS test_memory leak\n");
    return 0;
}

int main(int argc, char **argv)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    self_path = argv[0];
    if (argc > 1 && strcmp(argv[1], "exec-stage-two") == 0) return exec_stage_two();
    if (argc > 1 && strcmp(argv[1], "leak") == 0) return leak();

    munmap_in_child();
    write_in_both();
    fork_chain();
    shared_mapping();
    mprotect_in_child();
    exec_with_copy_on_write_pending();
    munmap_from_thread();
    if (failures) {
        printf("FAIL test_memory cow: %d check(s)\n", failures);
        return 1;
    }
    printf("PASS test_memory cow\n");
    return 0;
}
