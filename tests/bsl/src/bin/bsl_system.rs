// bsl_system — Bazzulto.System: arguments, environment, process, signals,
// memory, time, system information. Run as `bsl_system alpha`.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use core::sync::atomic::{AtomicBool, Ordering};
use bazzulto_io::file::File;
use bazzulto_system::environment::Environment;
use bazzulto_system::errno::{EINVAL, ENOENT};
use bazzulto_system::info::Info;
use bazzulto_system::memory::{MapFlags, Memory, Protection};
use bazzulto_system::process::{self, Pipe, Process};
use bazzulto_system::signal::Signal;
use bazzulto_system::time::{DateTime, Duration, Instant, Time};
use bazzulto_system::timezone::Timezone;
use bsl_test_support::{check, finish};

static SIGNAL_SEEN: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn on_user_signal(_signal: i32) {
    SIGNAL_SEEN.store(true, Ordering::SeqCst);
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);

    check(bazzulto_system::BSL_VERSION == "1.0.0", "BSL_VERSION");

    let arguments = Environment::args();
    check(arguments.len() == 2 && arguments[1] == "alpha", "args");
    check(bazzulto_system::args_bytes().nth(1) == Some(&b"alpha"[..]), "args_bytes");
    check(bazzulto_system::c_string("a\0b") == Err(-EINVAL), "c_string rejects NUL");

    Environment::set("BSL_TEST_VAR", "value-1");
    check(Environment::get("BSL_TEST_VAR").as_deref() == Some("value-1"), "Environment::set/get");
    check(Environment::get_bytes("BSL_TEST_VAR").as_deref() == Some(&b"value-1"[..]), "Environment::get_bytes");
    check(Environment::all().contains_key("BSL_TEST_VAR"), "Environment::all");
    Environment::putenv("BSL_OTHER=x=y");
    check(Environment::get("BSL_OTHER").as_deref() == Some("x=y"), "Environment::putenv");
    Environment::delete("BSL_OTHER");
    check(!Environment::contains_key("BSL_OTHER"), "Environment::delete");

    check(Info::os_name() == "Bazzulto", "Info::os_name");
    check(Info::arch() == "aarch64", "Info::arch");
    check(Info::hostname().is_some_and(|name| !name.is_empty()), "Info::hostname");
    check(Info::memory_total().is_some_and(|bytes| bytes > 0), "Info::memory_total");
    check(Info::process_count().is_some_and(|count| count > 1), "Info::process_count");

    match Memory::map(None, 3 * 4096, Protection::READ | Protection::WRITE, MapFlags::PRIVATE | MapFlags::ANONYMOUS) {
        Ok(mut region) => {
            if let Some(bytes) = region.as_slice_mut() {
                bytes[0] = 7;
                bytes[3 * 4096 - 1] = 9;
            }
            check(region.as_slice().is_some_and(|bytes| bytes[0] == 7 && bytes[3 * 4096 - 1] == 9), "MemoryMap read back");
        }
        Err(_) => check(false, "Memory::map"),
    }
    let block = Memory::alloc(64);
    check(!block.is_null(), "Memory::alloc");
    unsafe { Memory::free(block, 64) };

    match process::fork() {
        Ok(0) => process::exit(7),
        Ok(child) => {
            let status = process::wait(child).map(|(_, status)| status);
            check(status.ok().and_then(process::exit_code) == Some(7), "fork + wait exit code");
        }
        Err(_) => check(false, "fork"),
    }

    // ProcessBuilder: arguments, environment and stdout through a pipe.
    match Pipe::new() {
        Ok(pipe) => {
            let (read_fd, write_fd) = pipe.into_raw();
            let child = Process::spawn("/system/bin/sh", &["-c", "echo $BSL_TEST_VAR $BSL_EXTRA"])
                .env("BSL_EXTRA", "extra")
                .stdout(write_fd)
                .run();
            let output = unsafe { File::from_raw_fd(read_fd) }.read_to_end().unwrap_or_default();
            check(output == b"value-1 extra\n", "ProcessBuilder output");
            check(child.and_then(|child| child.wait()).ok().and_then(process::exit_code) == Some(0), "ProcessBuilder wait");
        }
        Err(_) => check(false, "Pipe::new"),
    }
    let missing = Process::spawn("/nonexistent", &[]).run().and_then(|child| child.wait());
    check(missing.ok().and_then(process::exit_code) == Some(127), "exec failure exits 127");
    check(process::spawn("/nonexistent") == Err(-ENOENT), "spawn ENOENT");

    check(Signal::handle(Signal::Usr1, on_user_signal).is_ok(), "Signal::handle");
    check(Signal::send(process::getpid(), Signal::Usr1).is_ok(), "Signal::send");
    check(SIGNAL_SEEN.load(Ordering::SeqCst), "signal handler ran");

    let start = Instant::now();
    check(Time::sleep(Duration::ms(30)).is_ok(), "Time::sleep");
    check(start.elapsed() >= Duration::ms(20), "Instant::elapsed");
    check(Time::unix_timestamp() > 1_600_000_000, "wall clock");
    let day_two = DateTime::from_unix(86_400 + 3_661, 0);
    check(day_two.format_iso8601() == "1970-01-02 01:01:01", "DateTime::format_iso8601");
    check(day_two.format("\u{e9} %Y-%j") == "\u{e9} 1970-002", "DateTime::format keeps UTF-8");
    check(DateTime::parse("2024-02-29 12:00:00").is_some_and(|date| date.weekday == 4), "DateTime::parse");
    check(DateTime::parse("2023-02-29").is_none(), "DateTime::parse rejects bad dates");
    // Before 1970: one second before the epoch, and a 1969 date round trip.
    check(DateTime::from_unix(-1, 0).format_iso8601() == "1969-12-31 23:59:59", "DateTime before 1970");
    check(DateTime::new(1969, 7, 20, 20, 17, 40).is_some_and(|date| date.to_unix_time_seconds() == -14_182_940 && date.weekday == 0),
          "DateTime::new before 1970");
    check(DateTime::from_unix_str("-86400").is_some_and(|date| date.day == 31 && date.month == 12), "DateTime::from_unix_str negative");
    check(Timezone::utc().utc_offset_at(0) == 0, "Timezone::utc");
    let eastern = Timezone::from_posix_rule("EST5EDT,M3.2.0,M11.1.0");
    // 2024-07-01 12:00 UTC is daylight time, 2024-01-15 12:00 UTC standard time.
    check(eastern.as_ref().is_some_and(|zone| zone.utc_offset_at(1_719_835_200) == -4 * 3600), "POSIX rule, DST");
    check(eastern.as_ref().is_some_and(|zone| zone.utc_offset_at(1_705_320_000) == -5 * 3600), "POSIX rule, standard");

    let home: String = Environment::home_dir();
    check(home.starts_with('/'), "Environment::home_dir");
    finish("bsl_system")
}
