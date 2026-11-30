// POSIX — dd
//
// dd [if=file] [of=file] [bs=n] [count=n] [skip=n] [seek=n] [conv=notrunc,sync,noerror]
//   bs accepts the suffixes k, M and G. Transfer statistics go to stderr.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, c_path, die, open_file, read_retrying, write_all, write_error, write_stderr, O_CREAT, O_TRUNC, O_WRONLY};

const SEEK_SET: i32 = 0;
const SEEK_CUR: i32 = 1;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut input_path: Option<&str> = None;
    let mut output_path: Option<&str> = None;
    let mut block_size = 512usize;
    let mut count: Option<u64> = None;
    let mut skip_blocks = 0u64;
    let mut seek_blocks = 0u64;
    let mut keep_output = false;
    let mut pad_blocks = false;
    let mut continue_on_error = false;

    for argument in &arguments[1..] {
        let (key, value) = match argument.split_once('=') {
            Some(pair) => pair,
            None => invalid_operand(argument),
        };
        match key {
            "if" => input_path = Some(value),
            "of" => output_path = Some(value),
            "bs" => block_size = parse_size(value).filter(|size| *size > 0).unwrap_or_else(|| invalid_operand(argument)) as usize,
            "count" => count = Some(parse_size(value).unwrap_or_else(|| invalid_operand(argument))),
            "skip" => skip_blocks = parse_size(value).unwrap_or_else(|| invalid_operand(argument)),
            "seek" => seek_blocks = parse_size(value).unwrap_or_else(|| invalid_operand(argument)),
            "conv" => {
                for conversion in value.split(',') {
                    match conversion {
                        "notrunc" => keep_output = true,
                        "sync" => pad_blocks = true,
                        "noerror" => continue_on_error = true,
                        _ => invalid_operand(argument),
                    }
                }
            }
            _ => invalid_operand(argument),
        }
    }

    let input = match input_path {
        Some(path) => open_file(path).unwrap_or_else(|errno| {
            write_error("dd", path, errno);
            raw::raw_exit(1)
        }),
        None => 0,
    };
    let output = match output_path {
        Some(path) => {
            // Like POSIX dd, a seek keeps the blocks before the seek point.
            let truncate = if keep_output || seek_blocks > 0 { 0 } else { O_TRUNC };
            let fd = raw::raw_open(c_path(path).as_ptr(), O_WRONLY | O_CREAT | truncate, 0o666);
            if fd < 0 {
                write_error("dd", path, fd);
                raw::raw_exit(1);
            }
            fd as i32
        }
        None => 1,
    };

    let mut block: Vec<u8> = alloc::vec![0u8; block_size];
    if skip_blocks > 0 && raw::raw_seek(input, (skip_blocks * block_size as u64) as i64, SEEK_SET) < 0 {
        // Not seekable (a pipe): read and discard instead.
        for _ in 0..skip_blocks {
            if read_retrying(input, &mut block) <= 0 {
                break;
            }
        }
    }
    if seek_blocks > 0 {
        let result = raw::raw_seek(output, (seek_blocks * block_size as u64) as i64, SEEK_SET);
        if result < 0 {
            write_error("dd", "cannot seek output", result);
            raw::raw_exit(1);
        }
    }

    let (mut full_in, mut partial_in, mut full_out, mut partial_out, mut bytes_out) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut exit_code = 0;
    while count.map_or(true, |limit| full_in + partial_in < limit) {
        let read = read_retrying(input, &mut block);
        if read == 0 {
            break;
        }
        let mut length = if read < 0 {
            write_error("dd", input_path.unwrap_or("standard input"), read);
            exit_code = 1;
            // noerror: step over the unreadable block; stop if that is impossible.
            if !continue_on_error || raw::raw_seek(input, block_size as i64, SEEK_CUR) < 0 {
                break;
            }
            0
        } else {
            read as usize
        };
        if length == block_size {
            full_in += 1;
        } else {
            partial_in += 1;
            if pad_blocks {
                block[length..].fill(0);
                length = block_size;
            }
        }
        if length == 0 {
            continue;
        }
        if let Err(errno) = write_all(output, &block[..length]) {
            write_error("dd", output_path.unwrap_or("standard output"), errno);
            exit_code = 1;
            break;
        }
        if length == block_size {
            full_out += 1;
        } else {
            partial_out += 1;
        }
        bytes_out += length as u64;
    }

    write_stderr(&format!(
        "{}+{} records in\n{}+{} records out\n{} bytes copied\n",
        full_in, partial_in, full_out, partial_out, bytes_out
    ));
    raw::raw_exit(exit_code)
}

fn invalid_operand(argument: &str) -> ! {
    write_stderr("dd: invalid operand '");
    write_stderr(argument);
    die("'")
}

/// A decimal number with an optional k, M or G (powers of 1024) suffix.
fn parse_size(text: &str) -> Option<u64> {
    let (digits, multiplier) = match text.as_bytes().last()? {
        b'k' => (&text[..text.len() - 1], 1u64 << 10),
        b'M' => (&text[..text.len() - 1], 1 << 20),
        b'G' => (&text[..text.len() - 1], 1 << 30),
        _ => (text, 1),
    };
    digits.parse::<u64>().ok()?.checked_mul(multiplier)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
