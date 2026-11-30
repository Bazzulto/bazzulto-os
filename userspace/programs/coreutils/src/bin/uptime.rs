// uptime
//
// Print "HH:MM:SS up HH:MM, N users, load average: 0.00, 0.00, 0.00".
// The clock is UTC. There is no login database, so the user count is the
// one console session, and the kernel keeps no load average.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use bazzulto_system::raw;
use coreutils::{args, die, write_stdout};

const CLOCK_REALTIME: i32 = 0;
const CLOCK_MONOTONIC: i32 = 1;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    if args().len() > 1 {
        die("usage: uptime");
    }
    let mut wall_clock = [0u64; 2];
    let mut since_boot = [0u64; 2];
    if raw::raw_clock_gettime(CLOCK_REALTIME, wall_clock.as_mut_ptr()) < 0
        || raw::raw_clock_gettime(CLOCK_MONOTONIC, since_boot.as_mut_ptr()) < 0
    {
        die("uptime: cannot read the clock");
    }
    let seconds_today = wall_clock[0] % 86400;
    let minutes_up = since_boot[0] / 60;
    write_stdout(&format!(
        "{:02}:{:02}:{:02} up {:02}:{:02}, 1 user, load average: 0.00, 0.00, 0.00\n",
        seconds_today / 3600,
        seconds_today / 60 % 60,
        seconds_today % 60,
        minutes_up / 60,
        minutes_up % 60,
    ));
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
