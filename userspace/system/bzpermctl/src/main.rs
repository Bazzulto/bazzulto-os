//! bzpermctl — manage the Binary Permission Model policy store.
//!
//!   bzpermctl list             every record: decision, hash prefix, path
//!   bzpermctl add <binary>     always allow this binary without asking
//!   bzpermctl deny <binary>    never run this binary
//!   bzpermctl remove <binary>  forget the record; the user is asked again
//!   bzpermctl verify <binary>  print the record of this binary, if any
//!
//! Records are the files permissiond reads: /system/config/policies/<hash>,
//! holding `allow` or `deny` and the path of the binary. Only uid 0 can
//! change them.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::string::String;
use bazzulto_io::directory::read_dir;
use bazzulto_io::file::File;
use bazzulto_system::raw;
use coreutils::{args, die, write_stderr, write_stdout};

#[path = "../../../../kernel/src/crypto/sha256.rs"]
mod sha256;
#[path = "../../../../kernel/src/crypto/binary_hash.rs"]
mod binary_hash;

const POLICY_DIRECTORY: &str = "/system/config/policies";
const USAGE: &str = "usage: bzpermctl list | add <binary> | deny <binary> | remove <binary> | verify <binary>";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let command = arguments.get(1).map(String::as_str);
    let binary = arguments.get(2).map(String::as_str);
    let exit_code = match (command, binary) {
        (Some("list"), None) => list(),
        (Some("add"), Some(binary)) => record(binary, "allow"),
        (Some("deny"), Some(binary)) => record(binary, "deny"),
        (Some("remove"), Some(binary)) => remove(binary),
        (Some("verify"), Some(binary)) => verify(binary),
        _ => die(USAGE),
    };
    raw::raw_exit(exit_code)
}

fn read_text(path: &str) -> Option<String> {
    File::open(path).ok()?.read_to_string().ok()
}

/// Path of the policy record that belongs to a binary.
fn record_path(binary: &str) -> String {
    let contents = match File::open(binary).and_then(|file| file.read_to_end()) {
        Ok(contents) => contents,
        Err(_) => die_about(binary, "cannot read"),
    };
    let Some(digest) = binary_hash::binary_hash(&contents) else {
        die_about(binary, "not an executable");
    };
    let mut hex = [0u8; 64];
    sha256::hex_digest(&digest, &mut hex);
    let mut path = String::from(POLICY_DIRECTORY);
    path.push('/');
    path.push_str(core::str::from_utf8(&hex).unwrap_or(""));
    path
}

fn die_about(binary: &str, problem: &str) -> ! {
    write_stderr("bzpermctl: ");
    write_stderr(problem);
    write_stderr(" '");
    write_stderr(binary);
    die("'")
}

fn nul_terminated(path: &str) -> alloc::vec::Vec<u8> {
    let mut bytes = alloc::vec::Vec::from(path.as_bytes());
    bytes.push(0);
    bytes
}

fn list() -> i32 {
    for name in read_dir(POLICY_DIRECTORY).unwrap_or_default() {
        let mut path = String::from(POLICY_DIRECTORY);
        path.push('/');
        path.push_str(&name);
        let Some(record) = read_text(&path) else { continue };
        let mut lines = record.lines();
        write_stdout(lines.next().unwrap_or("?"));
        write_stdout("\t");
        write_stdout(name.get(..12).unwrap_or(&name));
        write_stdout("\t");
        write_stdout(lines.next().unwrap_or("?"));
        write_stdout("\n");
    }
    0
}

fn record(binary: &str, decision: &str) -> i32 {
    let path = nul_terminated(&record_path(binary));
    let fd = raw::raw_creat(path.as_ptr(), 0o644);
    if fd < 0 {
        die("bzpermctl: cannot write the policy store (are you uid 0?)");
    }
    for part in [decision, "\n", binary, "\n"] {
        raw::raw_write(fd as i32, part.as_ptr(), part.len());
    }
    raw::raw_close(fd as i32);
    0
}

fn remove(binary: &str) -> i32 {
    let path = nul_terminated(&record_path(binary));
    if raw::raw_unlink(path.as_ptr()) < 0 {
        die_about(binary, "no removable record for");
    }
    0
}

fn verify(binary: &str) -> i32 {
    match read_text(&record_path(binary)) {
        Some(record) => {
            write_stdout(record.lines().next().unwrap_or("?"));
            write_stdout("\n");
            0
        }
        None => {
            write_stdout("no record\n");
            1
        }
    }
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
