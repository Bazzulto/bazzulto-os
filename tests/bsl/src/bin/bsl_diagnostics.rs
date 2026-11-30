// bsl_diagnostics — the Diagnostics module (Stopwatch, CPU times, assert)
// and the console helpers.

#![no_std]
#![no_main]

use bazzulto_system::console::Console;
use bazzulto_system::diagnostics::{Diagnostics, Stopwatch};
use bazzulto_system::process;
use bazzulto_system::time::Duration;
use bsl_test_support::{check, finish};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);

    let mut stopwatch = Stopwatch::start();
    // Burn CPU so the tick-based CPU time moves.
    let mut spin = 0u64;
    while stopwatch.elapsed() < Duration::ms(60) {
        spin = core::hint::black_box(spin.wrapping_add(1));
    }
    check(stopwatch.elapsed_ms() >= 60, "Stopwatch::elapsed_ms");
    stopwatch.reset();
    check(stopwatch.elapsed() < Duration::ms(50), "Stopwatch::reset");

    let times = Diagnostics::process_times();
    check(times.is_ok_and(|times| times.user + times.system >= Duration::ms(10)), "Diagnostics::process_times");

    match process::fork() {
        Ok(0) => {
            Diagnostics::assert(1 + 1 == 2, "arithmetic");
            Diagnostics::assert(false, "expected assertion");
            process::exit(0)
        }
        Ok(child) => {
            let status = process::wait(child).map(|(_, status)| status);
            // The panic handler kills the process, so it never exits with 0.
            check(status.is_ok_and(|status| process::exit_code(status) != Some(0)), "Diagnostics::assert fails");
        }
        Err(_) => check(false, "fork"),
    }
    check(Diagnostics::children_times().is_ok(), "Diagnostics::children_times");

    Console::writeln("console: plain line");
    check(!Console::is_tty(-1), "Console::is_tty on a bad fd");

    finish("bsl_diagnostics")
}
