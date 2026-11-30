//! Shared support for the BSL test programs: checks, result line, panics.

#![no_std]

extern crate alloc;

use core::sync::atomic::{AtomicU32, Ordering};
use bazzulto_system::console::Console;

static FAILURES: AtomicU32 = AtomicU32::new(0);

/// Record a failed check when `condition` is false.
pub fn check(condition: bool, what: &str) {
    if !condition {
        FAILURES.fetch_add(1, Ordering::Relaxed);
        Console::writeln(&alloc::format!("FAIL {}", what));
    }
}

/// Print the result line for `program` and exit 0 when every check passed.
pub fn finish(program: &str) -> ! {
    if FAILURES.load(Ordering::Relaxed) == 0 {
        Console::writeln(&alloc::format!("PASS {}", program));
        bazzulto_system::process::exit(0)
    }
    bazzulto_system::process::exit(1)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    Console::writeln(&alloc::format!("FAIL panic: {}", info));
    // Ends the whole process even from a thread.
    bazzulto_system::raw::raw_kill(bazzulto_system::process::getpid(), bazzulto_system::signal::SIGKILL);
    bazzulto_system::process::exit(1)
}
