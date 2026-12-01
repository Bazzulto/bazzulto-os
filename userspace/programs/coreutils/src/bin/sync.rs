// POSIX — sync
//
// Flush every mounted filesystem by calling fsync on the root directory of
// each mount, as the kernel's sync(2) does (`vfs_sync_all`). On Btrfs that
// commits the volume's cached changes.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_io::getmounts;
use bazzulto_system::raw;
use coreutils::{args, die, open_file, write_error};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    if args().len() > 1 {
        die("usage: sync");
    }
    let mut exit_code = 0;
    for mount in getmounts().unwrap_or_else(|_| die("sync: cannot read the mount table")) {
        // Virtual filesystems may refuse to be opened; they hold nothing to flush.
        if let Ok(fd) = open_file(&mount.mountpoint) {
            let result = raw::raw_fsync(fd);
            raw::raw_close(fd);
            if result < 0 {
                write_error("sync", &mount.mountpoint, result);
                exit_code = 1;
            }
        }
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
