// Host tests of kernel code that is pure text processing: the Btrfs mount
// option parser. The kernel file is included with #[path], like the BSL
// modules in pure.rs, so it is tested here without booting.

#[path = "../../../../../kernel/src/fs/btrfs/mount_options.rs"]
mod mount_options;

use mount_options::{commit_interval_seconds, DEFAULT_COMMIT_INTERVAL_SECONDS};

// A value no test expects by accident: it differs from the default, so a
// parser that silently fell back to the default would fail.
const NOT_DEFAULT: u64 = DEFAULT_COMMIT_INTERVAL_SECONDS + 7;

#[test]
fn commit_value_is_read() {
    assert_eq!(commit_interval_seconds(&format!("commit={NOT_DEFAULT}")), NOT_DEFAULT);
    assert_eq!(commit_interval_seconds("commit=1"), 1);
}

#[test]
fn commit_among_other_options() {
    assert_eq!(commit_interval_seconds(&format!("noatime,commit={NOT_DEFAULT}")), NOT_DEFAULT);
    assert_eq!(commit_interval_seconds(&format!("commit={NOT_DEFAULT},ssd")), NOT_DEFAULT);
    assert_eq!(commit_interval_seconds(&format!("noatime,commit={NOT_DEFAULT},ssd")), NOT_DEFAULT);
    // A name that only ends in "commit=" is a different option.
    assert_eq!(commit_interval_seconds("nocommit=9"), DEFAULT_COMMIT_INTERVAL_SECONDS);
}

#[test]
fn last_commit_wins() {
    assert_eq!(commit_interval_seconds(&format!("commit=2,commit={NOT_DEFAULT}")), NOT_DEFAULT);
}

#[test]
fn missing_commit_means_default() {
    assert_eq!(commit_interval_seconds(""), DEFAULT_COMMIT_INTERVAL_SECONDS);
    assert_eq!(commit_interval_seconds("noatime,ssd"), DEFAULT_COMMIT_INTERVAL_SECONDS);
}

#[test]
fn unusable_values_mean_default() {
    for options in [
        "commit=0",                     // 0 means the default, as on Linux
        "commit=",                      // empty
        "commit=abc",                   // not a number
        "commit=-3",                    // negative
        "commit=5s",                    // trailing garbage
        "commit=4294967296",            // u32::MAX + 1: would overflow the tick conversion
        "commit=99999999999999999999",  // beyond u64
    ] {
        assert_eq!(commit_interval_seconds(options), DEFAULT_COMMIT_INTERVAL_SECONDS, "{options}");
    }
    assert_eq!(commit_interval_seconds("commit=4294967295"), u32::MAX as u64);
}
