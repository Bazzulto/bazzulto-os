/* test_signal.c — sigaction, raise, sigprocmask, sigpending */
#include <errno.h>
#include <stdio.h>
#include <signal.h>
#include <string.h>

static volatile int handler_called = 0;
static volatile int handler_signum = 0;

static void handler(int sig) {
    handler_called = 1;
    handler_signum = sig;
}

int main(void) {
    int pass = 1;

    /* Install handler for SIGUSR1 */
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = handler;
    if (sigaction(SIGUSR1, &sa, NULL) != 0) { puts("FAIL sigaction"); pass = 0; }

    /* Raise SIGUSR1 */
    raise(SIGUSR1);
    if (!handler_called) { puts("FAIL raise — handler not called"); pass = 0; }
    if (handler_signum != SIGUSR1) { puts("FAIL raise — wrong signal"); pass = 0; }

    /* sigprocmask — block SIGUSR1, raise, verify not delivered */
    handler_called = 0;
    sigset_t mask, oldmask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGUSR1);
    sigprocmask(SIG_BLOCK, &mask, &oldmask);

    raise(SIGUSR1);
    if (handler_called) { puts("FAIL sigprocmask — signal delivered while blocked"); pass = 0; }
    sigset_t pending;
    sigemptyset(&pending);
    if (sigpending(&pending) != 0 || !sigismember(&pending, SIGUSR1)) { puts("FAIL sigpending — SIGUSR1 not pending"); pass = 0; }

    /* Unblock — signal should be delivered now */
    sigprocmask(SIG_SETMASK, &oldmask, NULL);
    if (!handler_called) { puts("FAIL sigprocmask — signal not delivered after unblock"); pass = 0; }

    /* SIGKILL and SIGSTOP cannot be caught or ignored (EINVAL); SIG_DFL is fine. */
    errno = 0;
    if (sigaction(SIGKILL, &sa, NULL) != -1 || errno != EINVAL) { puts("FAIL sigaction SIGKILL handler accepted"); pass = 0; }
    struct sigaction ignore;
    memset(&ignore, 0, sizeof(ignore));
    ignore.sa_handler = SIG_IGN;
    errno = 0;
    if (sigaction(SIGSTOP, &ignore, NULL) != -1 || errno != EINVAL) { puts("FAIL sigaction SIGSTOP ignore accepted"); pass = 0; }
    struct sigaction deflt;
    memset(&deflt, 0, sizeof(deflt));
    deflt.sa_handler = SIG_DFL;
    if (sigaction(SIGKILL, &deflt, NULL) != 0) { puts("FAIL sigaction SIGKILL SIG_DFL refused"); pass = 0; }

    if (pass) puts("PASS test_signal");
    return pass ? 0 : 1;
}
