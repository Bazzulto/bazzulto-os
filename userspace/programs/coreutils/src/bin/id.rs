// POSIX — id | id -G [-n] | id -g [-nr] | id -u [-nr]
//
// Without options: uid=N(name) gid=N(name) [euid=N(name)] [egid=N(name)] [groups=N(name),...]
//   -u  effective user ID       -g  effective group ID
//   -G  all group IDs           -n  names instead of numbers
//   -r  real instead of effective ID

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, die, parse_options, write_stdout, IdentityDatabase};

const USAGE: &str = "usage: id [-G [-n] | -g [-nr] | -u [-nr]]";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("id", &arguments, "Ggnru", USAGE, 1);
    let has = |flag: char| options.iter().any(|(option, _)| *option == flag);
    let selections = ['G', 'g', 'u'].iter().filter(|flag| has(**flag)).count();
    if !operands.is_empty() || selections > 1 || (selections == 0 && (has('n') || has('r'))) || (has('G') && has('r')) {
        die(USAGE);
    }
    let uid  = raw::raw_getuid();
    let gid  = raw::raw_getgid();
    let euid = raw::raw_geteuid();
    let egid = raw::raw_getegid();
    let mut groups_buf = [0u32; 16];
    let group_count = raw::raw_getgroups(16, groups_buf.as_mut_ptr()).max(0) as usize;
    let supplementary = &groups_buf[..group_count];

    let database = IdentityDatabase::load();
    let user  = |id: u32| (id, database.user_name(id));
    let group = |id: u32| (id, database.group_name(id));

    if selections == 1 {
        let ids: Vec<(u32, Option<String>)> = if has('u') {
            alloc::vec![user(if has('r') { uid } else { euid })]
        } else if has('g') {
            alloc::vec![group(if has('r') { gid } else { egid })]
        } else {
            let mut unique: Vec<u32> = Vec::new();
            for id in [egid, gid].into_iter().chain(supplementary.iter().copied()) {
                if !unique.contains(&id) {
                    unique.push(id);
                }
            }
            unique.into_iter().map(group).collect()
        };
        let words: Vec<String> = ids
            .into_iter()
            .map(|(id, name)| match name {
                Some(name) if has('n') => name,
                _ => format!("{}", id),
            })
            .collect();
        write_stdout(&format!("{}\n", words.join(" ")));
        raw::raw_exit(0);
    }

    write_stdout("uid=");
    print_id(user(uid));
    write_stdout(" gid=");
    print_id(group(gid));
    if euid != uid {
        write_stdout(" euid=");
        print_id(user(euid));
    }
    if egid != gid {
        write_stdout(" egid=");
        print_id(group(egid));
    }
    if !supplementary.is_empty() {
        write_stdout(" groups=");
        for (index, id) in supplementary.iter().enumerate() {
            if index > 0 { write_stdout(","); }
            print_id(group(*id));
        }
    }
    write_stdout("\n");
    raw::raw_exit(0)
}

fn print_id((id, name): (u32, Option<String>)) {
    match name {
        Some(name) => write_stdout(&format!("{}({})", id, name)),
        None       => write_stdout(&format!("{}", id)),
    }
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! { raw::raw_exit(1) }
