/* FP/SIMD registers must survive preemption by another process and a signal
 * handler that uses them. Two processes keep different values in FP registers
 * through a long loop while SIGALRM handlers do floating-point work. */
#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

#define ITERATIONS 20000000L

static volatile double step = 1.0;
static volatile double handler_result;
static volatile int handler_runs;

static void on_alarm(int signal_number)
{
    (void)signal_number;
    double scratch = 12345.678;
    for (int i = 0; i < 64; i++)
        scratch = scratch * 1.0001 + (double)i;
    handler_result = scratch;
    handler_runs++;
    alarm(1);
}

/* The four accumulators live in FP registers for the whole loop. */
static int accumulate(double seed)
{
    double a = seed, b = seed * 2, c = seed * 3, d = seed * 4;
    for (long i = 0; i < ITERATIONS; i++) {
        double s = step;
        a += s;
        b += s * 2;
        c += s * 3;
        d += s * 4;
    }
    double n = (double)ITERATIONS;
    return a == seed + n && b == seed * 2 + n * 2 && c == seed * 3 + n * 3 && d == seed * 4 + n * 4;
}

int main(void)
{
    signal(SIGALRM, on_alarm);
    alarm(1);

    pid_t child = fork();
    if (child < 0) {
        printf("FAIL test_fpstate: fork\n");
        return 1;
    }
    if (child == 0)
        _exit(accumulate(7.0) ? 0 : 1);

    int parent_ok = accumulate(1000.0);
    int status = 0;
    waitpid(child, &status, 0);
    alarm(0);

    int child_ok = WIFEXITED(status) && WEXITSTATUS(status) == 0;
    if (!parent_ok || !child_ok) {
        printf("FAIL test_fpstate: parent=%d child=%d handlers=%d\n", parent_ok, child_ok, handler_runs);
        return 1;
    }
    printf("PASS test_fpstate (%d signal handlers ran)\n", handler_runs);
    return 0;
}
