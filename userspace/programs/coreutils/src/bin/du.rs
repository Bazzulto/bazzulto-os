// POSIX — du [-a|-s] [-k|-h] [file...]
//
// Report the space used by each file hierarchy, in 512-byte units, or
// 1024-byte units with -k, or human-readable sizes (powers of 1024) with
// -h. Directories are reported after their contents; -a also reports every
// file, -s only each operand. Symbolic links are not followed, and a file
// with several hard links is counted once.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, directory_entries, file_status, join_path, parse_options, write_error, write_stdout};

const USAGE: &str = "usage: du [-a|-s] [-k|-h] [file...]";

struct Walk {
    every_file: bool,
    summary_only: bool,
    unit: Unit,
    seen_links: Vec<(u64, u64)>,
    failed: bool,
}

#[derive(Clone, Copy)]
enum Unit {
    Blocks512,
    Kilobytes,
    Human,
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("du", &arguments, "ashk", USAGE, 1);
    let mut walk = Walk { every_file: false, summary_only: false, unit: Unit::Blocks512, seen_links: Vec::new(), failed: false };
    for (flag, _) in options {
        match flag {
            'a' => walk.every_file = true,
            's' => walk.summary_only = true,
            'k' => walk.unit = Unit::Kilobytes,
            _ => walk.unit = Unit::Human,
        }
    }
    let operands = if operands.is_empty() { alloc::vec!["."] } else { operands };
    for path in operands {
        if let Some(blocks) = walk.visit(path, true) {
            if walk.summary_only {
                walk.report(blocks, path);
            }
        }
    }
    raw::raw_exit(if walk.failed { 1 } else { 0 })
}

impl Walk {
    /// Total 512-byte blocks under `path`, reporting along the way.
    fn visit(&mut self, path: &str, is_operand: bool) -> Option<u64> {
        let status = match file_status(path) {
            Ok(status) => status,
            Err(errno) => {
                write_error("du", path, errno);
                self.failed = true;
                return None;
            }
        };
        if !status.is_directory() && status.link_count > 1 {
            if self.seen_links.contains(&(status.device, status.inode)) {
                return Some(0);
            }
            self.seen_links.push((status.device, status.inode));
        }
        let mut blocks = status.blocks;
        if !status.is_directory() {
            if !self.summary_only && (self.every_file || is_operand) {
                self.report(blocks, path);
            }
            return Some(blocks);
        }
        match directory_entries(path) {
            Ok(names) => {
                for name in names {
                    blocks += self.visit(&join_path(path, &name), false).unwrap_or(0);
                }
            }
            Err(errno) => {
                write_error("du", path, errno);
                self.failed = true;
            }
        }
        if !self.summary_only {
            self.report(blocks, path);
        }
        Some(blocks)
    }

    fn report(&self, blocks: u64, path: &str) {
        let size = match self.unit {
            Unit::Blocks512 => format!("{}", blocks),
            Unit::Kilobytes => format!("{}", (blocks + 1) / 2),
            Unit::Human => human_size(blocks * 512),
        };
        write_stdout(&format!("{}\t{}\n", size, path));
    }
}

/// 1024-based size with one decimal below 10, rounded up, as GNU du -h.
fn human_size(bytes: u64) -> String {
    let suffixes = ["", "K", "M", "G", "T"];
    let mut value = bytes;
    let mut remainder = 0;
    let mut index = 0;
    while value >= 1024 && index + 1 < suffixes.len() {
        remainder = value % 1024;
        value /= 1024;
        index += 1;
    }
    if index == 0 {
        return format!("{}", value);
    }
    if value < 10 {
        // Tenths, rounded up.
        let tenths = value * 10 + (remainder * 10 + 1023) / 1024;
        if tenths < 100 {
            return format!("{}.{}{}", tenths / 10, tenths % 10, suffixes[index]);
        }
        return format!("10{}", suffixes[index]);
    }
    format!("{}{}", value + if remainder > 0 { 1 } else { 0 }, suffixes[index])
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
