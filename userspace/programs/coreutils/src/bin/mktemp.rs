// mktemp [-d] [-q] [-p dir] [template]
//
// Create a new file (mode 0600, O_EXCL) or with -d a directory (mode 0700)
// whose name is `template` with its trailing X characters (at least three)
// replaced, and print its path. Without a template the name is
// tmp.XXXXXXXXXX in /data/temp; -p places a template without a slash in dir.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use bazzulto_system::raw;
use coreutils::{args, c_path, die, join_path, parse_options, write_error, write_stdout, O_CREAT};

const USAGE: &str = "usage: mktemp [-d] [-q] [-p dir] [template]";
const DEFAULT_DIRECTORY: &str = "/data/temp";
const O_RDWR: i32 = 0x2;
const O_EXCL: i32 = 0x80;
const EEXIST: i64 = -17;
const CLOCK_MONOTONIC: i32 = 1;
const NAME_CHARACTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("mktemp", &arguments, "dqp:", USAGE, 1);
    let make_directory = options.iter().any(|(flag, _)| *flag == 'd');
    let quiet = options.iter().any(|(flag, _)| *flag == 'q');
    let directory = options.iter().rev().find(|(flag, _)| *flag == 'p').map(|(_, value)| *value);
    if operands.len() > 1 {
        die(USAGE);
    }
    let template = match operands.first() {
        None => join_path(directory.unwrap_or(DEFAULT_DIRECTORY), "tmp.XXXXXXXXXX"),
        Some(name) => match directory {
            Some(directory) if !name.contains('/') => join_path(directory, name),
            _ => String::from(*name),
        },
    };
    let placeholder_count = template.bytes().rev().take_while(|&byte| byte == b'X').count();
    if placeholder_count < 3 {
        die(&format!("mktemp: too few X's in template '{}'", template));
    }
    let stem = &template[..template.len() - placeholder_count];

    let mut time = [0u64; 2];
    raw::raw_clock_gettime(CLOCK_MONOTONIC, time.as_mut_ptr());
    let mut state = time[0] ^ time[1].rotate_left(32) ^ (raw::raw_getpid() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut result = EEXIST;
    for _ in 0..100 {
        let mut path = String::from(stem);
        for _ in 0..placeholder_count {
            // xorshift64
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            path.push(NAME_CHARACTERS[(state % NAME_CHARACTERS.len() as u64) as usize] as char);
        }
        result = if make_directory {
            raw::raw_mkdir(c_path(&path).as_ptr(), 0o700)
        } else {
            let fd = raw::raw_open(c_path(&path).as_ptr(), O_RDWR | O_CREAT | O_EXCL, 0o600);
            if fd >= 0 {
                raw::raw_close(fd as i32);
            }
            fd
        };
        if result >= 0 {
            write_stdout(&path);
            write_stdout("\n");
            raw::raw_exit(0);
        }
        if result != EEXIST {
            break;
        }
    }
    if !quiet {
        write_error("mktemp", &template, result);
    }
    raw::raw_exit(1)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
