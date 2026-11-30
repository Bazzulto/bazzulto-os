// POSIX — time command [argument...]
//
// Run the command and report its elapsed, user and system time on stderr.
// The exit status is that of the command (127 not found, 126 not runnable).

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use bazzulto_system::raw;
use coreutils::{args, die, run_command, write_stderr};

const CLOCK_MONOTONIC: i32 = 1;
// Resource usage of the children that were waited for.
const RUSAGE_CHILDREN: i32 = -1;

fn monotonic_milliseconds() -> u64 {
    let mut timespec = [0u64; 2];
    raw::raw_clock_gettime(CLOCK_MONOTONIC, timespec.as_mut_ptr());
    timespec[0] * 1000 + timespec[1] / 1_000_000
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    if arguments.len() < 2 {
        die("usage: time command [argument...]");
    }
    let start = monotonic_milliseconds();
    let status = run_command(&arguments[1..]);
    let elapsed = monotonic_milliseconds().saturating_sub(start);
    if status == 127 {
        write_stderr(&format!("time: {}: command not found\n", arguments[1]));
    }

    // struct rusage starts with ru_utime and ru_stime, each (seconds, microseconds).
    let mut usage = [0u64; 4];
    raw::raw_getrusage(RUSAGE_CHILDREN, usage.as_mut_ptr() as *mut u8);
    let user = usage[0] * 1000 + usage[1] / 1000;
    let system = usage[2] * 1000 + usage[3] / 1000;
    let seconds = |milliseconds: u64| format!("{}.{:03}s", milliseconds / 1000, milliseconds % 1000);
    write_stderr(&format!("\nreal\t{}\nuser\t{}\nsys\t{}\n", seconds(elapsed), seconds(user), seconds(system)));
    raw::raw_exit(status)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
