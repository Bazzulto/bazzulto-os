# Debt: BSL and musl

The Bazzulto Standard Library (BSL) is `userspace/libraries/bsl/` (start with its [README](../../userspace/libraries/bsl/README.md)); musl is the `userspace/libraries/libc/musl` submodule, changed only through the overlay in `userspace/libraries/libc/patches/musl/`.
What counts as debt, and how to add an item: [README](README.md).

## BSL

### `bazzulto_system::raw` functions are safe but take raw pointers

- Where: `userspace/libraries/bsl/Bazzulto.System/src/raw.rs` (for example `raw_open(name: *const u8, ...)`).
- Limitation: the functions are not `unsafe fn`, yet the caller answers for pointer validity as if they were.
- Impact: safe Rust code can pass a dangling pointer to the kernel without an `unsafe` block.
- Fix: mark them `unsafe fn` (about 700 call sites in `userspace/`), or keep `raw` provisional and out of the frozen API.
- Issue: bz-xj2.

### Futex wakes reach everyone, and `join` can hang

- Where: `userspace/libraries/bsl/Bazzulto.System/src/futex.rs`; `Bazzulto.Concurrency/src/lib.rs`; `Bazzulto.System/src/thread.rs` `JoinHandle::join`.
- Limitation: because the kernel keys futexes by virtual address alone (see [kernel-scheduler-signals.md](kernel-scheduler-signals.md)), every BSL wake wakes all waiters of a word. The kernel's `CLONE_CHILD_CLEARTID` wake wakes only one: if it reaches a process waiting at the same address, `join` waits forever.
- Impact: extra wake-ups; a rare hang in `join`.
- Fix: fix the futex key in the kernel (bz-avx); until then, have `join` wait with a recheck loop instead of trusting one wake.
- Issue: bz-avx (kernel side); none yet for `join`.

### Thread stacks have no guard page and can leak

- Where: `userspace/libraries/bsl/Bazzulto.System/src/thread.rs` `Thread::spawn`, `spawn_with_stack_size`.
- Limitation: stacks have no guard page; a thread that is never joined leaves its stack mapped; a panic in a thread runs the program's panic handler.
- Impact: a thread stack overflow corrupts the neighbouring mapping silently; detached threads leak memory; one thread's panic ends the program.
- Fix: map a `PROT_NONE` page below each stack; free the stack when a detached thread exits; catch the panic per thread and report it through `join`.
- Issue: none yet.

### `Surface` has no way to reach the screen

- Where: `userspace/libraries/bsl/Bazzulto.Display/src/surface.rs`.
- Limitation: the type is provisional: there is no protocol to hand a surface to `bzdisplayd`.
- Impact: the API exists but draws nothing on screen.
- Fix: define the protocol with the UI milestone, or keep `Surface` out of the frozen API.
- Issue: bz-xj2.

### `Console::read_char` drops bytes after a malformed sequence

- Where: `userspace/libraries/bsl/Bazzulto.System/src/console.rs` `Console::read_char` (`ponytail:` comment).
- Limitation: a malformed UTF-8 sequence yields only its first character; the bytes read after it are lost.
- Impact: binary or Latin-1 input loses keys.
- Fix: keep the unread bytes in a small buffer for the next call.
- Issue: none yet.

### `DateTime` cannot represent instants before 1970

- Where: `userspace/libraries/bsl/Bazzulto.System/src/time.rs` `DateTime`.
- Limitation: the cached `unix_seconds` field and `DateTime::from_unix` use `u64`.
- Impact: file times or dates before 1970 cannot be shown or computed.
- Fix: a signed seconds field, before the BSL 1.0 freeze.
- Issue: bz-xj2.

## musl

### `ppoll` passes a `timespec` to a millisecond system call

- Where: `userspace/libraries/libc/patches/musl/arch/aarch64/bits/syscall.h.in` (`__NR_ppoll` 49, which is Bazzulto `poll`).
- Limitation: syscall 49 takes `poll`'s millisecond timeout. musl's `ppoll()` passes a `timespec` pointer; only `poll()` and `pause()` (patched) call it correctly.
- Impact: `ppoll()` with a timeout waits for a wrong, pointer-derived time.
- Fix: patch `ppoll` to convert the `timespec` (and apply the signal mask), or add a real `ppoll` system call.
- Issue: none yet.

### `wordexp` runs `/bin/sh`

- Where: `userspace/libraries/libc/musl/src/misc/wordexp.c` (`execl("/bin/sh", ...)`).
- Limitation: there is no `/bin/sh`; the shell is `/system/bin/sh`, and `bzinit`'s compatibility setup (`userspace/system/bzinit/src/compat.rs`) does not create `/bin`.
- Impact: `wordexp()` always fails.
- Fix: patch the path in the overlay, or create a `/bin/sh` compatibility link at boot.
- Issue: none yet.
