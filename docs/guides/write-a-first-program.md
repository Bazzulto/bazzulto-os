# Write a first program

Bazzulto runs two kinds of userspace program:

- **Native Rust programs** link the BSL, the Bazzulto Standard Library ([`userspace/libraries/bsl/`](../../userspace/libraries/bsl/README.md)). They are `#![no_std]`.
- **C programs** link musl, patched for Bazzulto ([`userspace/libraries/libc/`](../../userspace/libraries/libc/README.md)).

Both reach the kernel only through the vDSO page ([ADR 0004](../decisions/0004-syscalls-only-through-the-vdso.md)).
There is no SDK yet; a proposal is [RFC 0001](../rfcs/0001-developer-experience.md).

## A C program

The quickest path reuses the C test build. Create `tests/libc/test_hello_world.c`:

```c
#include <stdio.h>

int main(void) {
    printf("hello, Bazzulto\n");
    return 0;
}
```

Add it to the disk image and run it, as in [Add a test case](add-a-test-case.md), section "Add a C test program".
The `Makefile` compiles it with `aarch64-elf-gcc` against the musl sysroot and links it statically at the address in `userspace/bsl.ld`.
Inside Bazzulto, run `/data/test/test_hello_world`. The Binary Permission Model asks whether to run it, because it is outside `/system/bin`. Answer yes.

## A Rust program

The smallest native program is [`userspace/programs/coreutils/src/bin/hello.rs`](../../userspace/programs/coreutils/src/bin/hello.rs):

```rust
#![no_std]
#![no_main]
extern crate coreutils;

use bazzulto_system::raw;

#[no_mangle]
pub extern "C" fn _start(_argc: usize, _argv: *const *const u8, _envp: *const *const u8) -> ! {
    raw::raw_write(1, b"Hello from an unknown binary!\n".as_ptr(), 30);
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! { raw::raw_exit(1) }
```

What to notice:

- There is no `main`: the kernel jumps to `_start` with `argc`, `argv` and `envp`.
- `raw` is the thin syscall layer of `Bazzulto.System`. Higher-level APIs (`Bazzulto.IO` files and streams, `Bazzulto.System` processes) are listed in the BSL README.
- A `no_std` program must provide its own panic handler.

To add your own, put a new file in `userspace/programs/coreutils/src/bin/`.
`make` builds it, and the `Makefile` installs every binary from that build into `/system/bin` (see `_BSL_ALL_BINS`).
Limitation: `_BSL_ALL_BINS` lists the build folder when `make` starts, so a brand-new binary reaches the disk image only on the second `make`.

The BSL 1.0 API is frozen: items marked `stable` keep working for all of 1.x. What may still change is listed in [`docs/specs/bsl-stability.md`](../specs/bsl-stability.md).
