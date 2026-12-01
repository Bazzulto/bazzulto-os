// fs/btrfs/mount_options.rs — Parse the Btrfs mount options.
//
// Pure functions on text, with no kernel dependency, so the host test crate
// includes this file with `#[path]` and tests it on the build machine
// (`userspace/libraries/bsl/bsl-tests/tests/kernel_pure.rs`).
//
// The options come from the kernel command line, `rootflags=...` (Linux's
// name for the root file system's mount options), as one comma-separated
// string such as `noatime,commit=10`.

/// `commit=` when the mount options do not give a usable one, in seconds.
/// Linux uses 30; a shorter window loses less on a power cut, and the
/// commit is cheap.
pub const DEFAULT_COMMIT_INTERVAL_SECONDS: u64 = 5;

/// The `commit=N` value of a comma-separated mount option string, in
/// seconds between automatic commits.
///
/// - Options other than `commit=` are ignored; when `commit=` appears more
///   than once, the last one wins (a later option overrides an earlier one).
/// - `commit=0` means the default, as on Linux (`btrfs_parse_param`).
/// - A value that is empty, not a decimal number, or above `u32::MAX`
///   (about 136 years) also means the default, so the conversion to timer
///   ticks (`seconds * 1000`) cannot overflow a `u64`.
pub fn commit_interval_seconds(options: &str) -> u64 {
    options.split(',')
        .filter_map(|option| option.strip_prefix("commit="))
        .last()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|&seconds| seconds > 0)
        .map_or(DEFAULT_COMMIT_INTERVAL_SECONDS, u64::from)
}
