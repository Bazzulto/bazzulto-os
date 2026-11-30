# Bazzulto Standard Library (BSL)

The BSL is the Rust library every native Bazzulto program links against.
It replaces `std`: programs are `#![no_std]` and `#![no_main]`, and the BSL gives them a heap, arguments, environment, files, processes, threads, time and locks.
It is built for the bare-metal target `aarch64-unknown-none` and reaches the kernel only through the vDSO (virtual Dynamic Shared Object), a code page the kernel maps into every process.
It does not serve C programs: those use musl ([`../libc/README.md`](../libc/README.md)) and the small C library [`../libbsl/README.md`](../libbsl/README.md).
It does not own the framebuffer either: that belongs to `bzdisplayd`.

See [`ARCHITECTURE.md`](../../../ARCHITECTURE.md) for where the BSL sits, [`docs/glossary.md`](../../../docs/glossary.md) for terms, and [`docs/explanation/walkthroughs/boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md) for how the first BSL programs start.

## Start reading here

1. `Bazzulto.System/src/lib.rs` `init_with_args_envp`: the first call of every program. It stores `argc`, `argv` and `envp`, which the kernel passed in x0, x1 and x2.
2. `Bazzulto.System/src/raw.rs` `raw_write` and the `vdso_call!` macro: how one Rust call becomes a branch into the vDSO.
3. `Bazzulto.System/src/vdso.rs` `vdso_slot_va` and the `SLOT_*` constants: the frozen table of slot numbers.
4. `Bazzulto.IO/src/file.rs` `File::open_with`: a typed wrapper, to see how the layers above `raw` build on it.

## How a minimal program starts

A complete program (compare `userspace/system/bzctl/src/main.rs`):

```rust
#![no_std]
#![no_main]
#![feature(alloc_error_handler)]

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let _ = bazzulto_io::stream::stdout().write_line("hello");
    bazzulto_system::raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    bazzulto_system::raw::raw_exit(1)
}
```

1. The kernel loader (`kernel/src/loader/mod.rs` `load_elf`) builds the initial stack and sets x0 = `argc`, x1 = `argv`, x2 = `envp` (AArch64 SysV ABI). Its result is described by `LoadedImage`.
2. There is no C runtime (`crt0`). The ELF entry point is the program's own `_start`.
3. `_start` calls `init_with_args_envp`. After that, `args()`, `args_bytes()`, `envp_raw()` and `environment::Environment` work.
4. The heap needs no setup. `Bazzulto.System/src/alloc_impl.rs` registers `BazzultoAllocator` as `#[global_allocator]` and the `#[alloc_error_handler]`, so `alloc::vec::Vec` and `String` work at once.
5. A program never returns from `_start`. It ends with `raw::raw_exit` (vDSO slot 0).
6. Each binary's `build.rs` passes `-T userspace/bsl.ld` to the linker. The script places segments at 4 KiB boundaries, because the kernel ELF loader maps whole 4 KiB pages and the default 64 KiB alignment of `lld` broke it.

## How a BSL call reaches the kernel

```mermaid
sequenceDiagram
    participant App as program
    participant IO as bazzulto_io File::open_with
    participant Raw as bazzulto_system raw::raw_open
    participant VDSO as vDSO slot 4 (0x1000 + 4*8)
    participant K as kernel exception_handler_sync_el0
    App->>IO: open_with(path, flags, mode)
    IO->>Raw: c_string(path), then raw_open(ptr, flags, mode)
    Raw->>VDSO: blr to "svc #4; ret" (x0..x3 = args)
    VDSO->>K: svc #4 traps to EL1
    K->>K: svc_is_from_vdso(ELR), then systemcalls::dispatch(frame, 4)
    K-->>VDSO: eret, x0 = fd or -errno
    VDSO-->>Raw: ret
    Raw-->>IO: i64
    IO-->>App: check() turns it into Result<File, i32>
```

- The vDSO is one read-only page at `VDSO_BASE` (0x1000). Slot N is the 8-byte stub `svc #N; ret` at `0x1000 + N * 8`. The kernel generates it in `kernel/src/vdso/mod.rs` `generate_vdso_page`.
- `vdso_call!` casts the slot address to an `extern "C" fn` and calls it. The AAPCS64 calling convention already puts the arguments in x0 to x3, which is where the kernel reads them.
- The kernel takes the syscall number from the SVC immediate (Exception Syndrome Register `ESR_EL1.ISS[15:0]`). It kills with SIGSYS any process whose `svc` lies outside the vDSO page (`kernel/src/vdso/mod.rs` `svc_is_from_vdso`).
- Slot 19 (`clock_gettime`) is special: it branches to a userspace fast path that reads the counter without a trap.
- Why a vDSO instead of `svc` in every program: the numbers live in one kernel-owned page, and the kernel can later restrict where syscalls come from.

## Crate map

| Crate (directory) | Rust name | What it gives you |
|---|---|---|
| `Bazzulto.System` | `bazzulto_system` | The only crate that calls the vDSO. Allocator, `raw` (one function per syscall), `vdso` (slot table), `process`, `thread`, `futex`, `signal`, `time`, `timezone`, `environment`, `console`, `memory`, `info`, `diagnostics`, `capabilities`, `errno`, `name_bytes`. |
| `Bazzulto.IO` | `bazzulto_io` | `File`, `Directory`, `Path`, `Stream` (stdin/stdout/stderr), `StreamReader`/`StreamWriter`, `BinaryReader`/`BinaryWriter`, `MemoryStream`, `DriveInfo` (mounts). |
| `Bazzulto.Display` | `bazzulto_display` | `Surface` (an RGBA canvas in the app's memory), `Color`, geometry types, `FontManager` (TrueType through `fontdue`). |
| `Bazzulto.Concurrency` | `bazzulto_concurrency` | `Mutex`, `Condvar`, `RwLock` on the kernel futex; re-exports `Thread` and `JoinHandle`. |
| `bsl-tests` | (host tests) | Host unit tests of code that makes no syscalls, included with `#[path]`. |

Integration tests that run inside QEMU live in `tests/bsl/` (see [`tests/README.md`](../../../tests/README.md)).

## Who calls it, and what it calls

- Callers: every Rust program in `userspace/system/` and `userspace/programs/`, and `tests/bsl/`. `Bazzulto.Display` is used by `bzdisplayd` and `fontmanager`.
- It calls: only the vDSO page. It also compiles the kernel file `kernel/src/fs/name_bytes.rs` into itself with `#[path]`, so the kernel and userspace map non-UTF-8 names the same way.

## Contracts

- **Errors are negative errno.** Fallible calls return `Result<T, i32>` with `Err(-errno::ENOENT)` style values, the number the kernel returned. `check` converts a raw return.
- **Slot numbers are frozen.** `SLOT_N == syscall N`, checked by `kernel/src/vdso/abi_verify.rs`. Never renumber; only add.
- **`raw_open` takes `(name, flags, mode)`.** The kernel's `open` has an unused length argument second; `raw_open` passes 0 for it.
- **Paths are NUL-terminated bytes.** Build them with `c_string`, which undoes the `name_bytes` mapping and rejects interior NUL with `-EINVAL`.
- **Non-UTF-8 names survive.** `name_bytes::decode_name_bytes` maps each invalid byte to U+10FF00 + byte, and `encode_name_text` maps it back.
- **`raw` functions are not `unsafe`, but pointers are not checked.** The caller must pass valid buffers.
- **Futex wakes wake everyone.** The kernel keys futexes by virtual address only (bz-avx; [debt](../../../docs/debt/bsl-libc.md)), so a wake may reach another process. BSL locks always wake all waiters, who re-check their condition.
- **Stability.** Items marked `stable` are frozen for BSL 1.x; `raw` and `vdso` are `provisional`. `BSL_VERSION` is `"1.0.0"`.

## Files

| File | Role |
|---|---|
| `Bazzulto.System/src/lib.rs` | `init_with_args_envp`, `args`, `c_string`, `check`, `name_bytes` |
| `Bazzulto.System/src/vdso.rs` | `VDSO_BASE`, `VDSO_SLOT_SIZE`, `SLOT_*` constants |
| `Bazzulto.System/src/raw.rs` | `vdso_call!` and one `raw_*` function per syscall |
| `Bazzulto.System/src/alloc_impl.rs` | Slab allocator on `mmap`: 10 size classes in 64 KiB arenas, direct `mmap` above 4096 bytes |
| `Bazzulto.System/src/process.rs` | fork, exec, spawn, wait, pipes |
| `Bazzulto.System/src/thread.rs` | Threads via `clone(CLONE_VM \| CLONE_THREAD)` |
| `Bazzulto.System/src/futex.rs` | Futex wait/wake and `RawLock` |
| `Bazzulto.System/src/signal.rs` | Send signals and set dispositions |
| `Bazzulto.System/src/time.rs`, `timezone.rs` | Clocks, calendar, IANA TZif and POSIX `TZ` |
| `Bazzulto.System/src/environment.rs` | `KEY=VALUE` environment |
| `Bazzulto.System/src/console.rs` | Text on fd 1 / fd 2, ANSI helpers |
| `Bazzulto.IO/src/file.rs` | `File`, `Metadata` |
| `Bazzulto.IO/src/records.rs` | Parsers for `getdents64` and `getmounts` records |
| `Bazzulto.Display/src/font_manager.rs` | Font loading and rasterization |
| `Bazzulto.Concurrency/src/lib.rs` | `Mutex`, `Condvar`, `RwLock` |
| `bsl-tests/tests/pure.rs` | Host tests (`cargo test --manifest-path userspace/Cargo.toml -p bsl-tests`) |
| `../../bsl.ld` | Linker script every BSL binary uses |

## Limitations

- The BSL API is not frozen yet (bz-xj2).
- Signal handlers get only the signal number: no `SA_SIGINFO` or `sa_mask` (bz-23t; [debt](../../../docs/debt/kernel-scheduler-signals.md)).
- `fork`/`exec` from a thread other than the leader, and `pthread_exit` from the main thread, are not supported (bz-avx).
- `Bazzulto.Display` `Surface` is provisional: there is no protocol yet to hand a surface to `bzdisplayd`.
- Restricting syscalls to the vDSO page is tracked as bz-y3f; the kernel already checks `svc_is_from_vdso` (see Contracts).
