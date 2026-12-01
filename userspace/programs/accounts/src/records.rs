// accounts/src/records.rs — reading and editing the three account files.
//
// Pure text functions, with no system calls, so the host tests
// (`accounts-tests`) can include this file with `#[path]` and run it on the
// development machine. The programs read a file, pass its text here, and
// write back the text that comes out.
//
// The files are the classic Unix ones, one record per line, fields split by
// ':' (POSIX.1-2017 <pwd.h> and <grp.h> name the fields; the files
// themselves follow Linux passwd(5), shadow(5) and group(5)):
//
//   /system/config/passwd   name:x:uid:gid:comment:home:shell
//   /system/config/shadow   name:hash:lastchg:min:max:warn:inactive:expire:
//   /system/config/group    name:x:gid:member,member,...
//
// "x" says the password lives in shadow, which only root can read (mode
// 0600); passwd and group stay world-readable because `ls`, `id` and
// `groups` need the names.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// The lowest id `useradd` gives out; lower ids are for the system.
pub const FIRST_REGULAR_ID: u32 = 1000;

/// One line of the passwd file.
#[derive(Debug, PartialEq, Eq)]
pub struct PasswdEntry<'a> {
    pub name: &'a str,
    pub user_id: u32,
    pub group_id: u32,
    pub home: &'a str,
    pub shell: &'a str,
}

/// One line of the group file.
#[derive(Debug, PartialEq, Eq)]
pub struct GroupEntry<'a> {
    pub name: &'a str,
    pub group_id: u32,
    /// Comma-separated user names; empty when the group has no extra members.
    pub members: &'a str,
}

impl GroupEntry<'_> {
    pub fn has_member(&self, user: &str) -> bool {
        !user.is_empty() && self.members.split(',').any(|member| member == user)
    }
}

/// Parse "name:x:uid:gid:comment:home:shell"; None for a malformed line.
pub fn parse_passwd_line(line: &str) -> Option<PasswdEntry<'_>> {
    let fields: Vec<&str> = line.split(':').collect();
    if fields.len() != 7 {
        return None;
    }
    Some(PasswdEntry {
        name: fields[0],
        user_id: fields[2].parse().ok()?,
        group_id: fields[3].parse().ok()?,
        home: fields[5],
        shell: fields[6],
    })
}

/// Parse "name:x:gid:members"; None for a malformed line.
pub fn parse_group_line(line: &str) -> Option<GroupEntry<'_>> {
    let fields: Vec<&str> = line.split(':').collect();
    if fields.len() != 4 {
        return None;
    }
    Some(GroupEntry { name: fields[0], group_id: fields[2].parse().ok()?, members: fields[3] })
}

pub fn users(passwd: &str) -> impl Iterator<Item = PasswdEntry<'_>> {
    passwd.lines().filter_map(parse_passwd_line)
}

pub fn groups(group: &str) -> impl Iterator<Item = GroupEntry<'_>> {
    group.lines().filter_map(parse_group_line)
}

pub fn find_user<'a>(passwd: &'a str, name: &str) -> Option<PasswdEntry<'a>> {
    users(passwd).find(|entry| entry.name == name)
}

pub fn find_user_by_id(passwd: &str, user_id: u32) -> Option<PasswdEntry<'_>> {
    users(passwd).find(|entry| entry.user_id == user_id)
}

/// A group by name, or by number when `name_or_id` is decimal (as
/// `useradd -g` accepts both).
pub fn find_group<'a>(group: &'a str, name_or_id: &str) -> Option<GroupEntry<'a>> {
    let id: Option<u32> = name_or_id.parse().ok();
    groups(group).find(|entry| entry.name == name_or_id || Some(entry.group_id) == id)
}

/// The hash field of `name` in the shadow file.
pub fn shadow_field<'a>(shadow: &'a str, name: &str) -> Option<&'a str> {
    shadow.lines().find_map(|line| {
        let mut fields = line.split(':');
        if fields.next()? != name {
            return None;
        }
        fields.next()
    })
}

/// The shadow file with the hash field of `name` replaced by `field`, every
/// other byte unchanged. None when `name` has no shadow line.
pub fn replace_shadow_field(shadow: &str, name: &str, field: &str) -> Option<String> {
    let mut found = false;
    let edited = map_lines(shadow, |line| {
        let mut fields: Vec<&str> = line.split(':').collect();
        if fields.len() < 2 || fields[0] != name {
            return None;
        }
        found = true;
        fields[1] = field;
        Some(fields.join(":"))
    });
    found.then_some(edited)
}

/// The group file with `user` added to the member list of `group_name`.
/// None when the group does not exist; unchanged when `user` is already a
/// member.
pub fn add_group_member(group: &str, group_name: &str, user: &str) -> Option<String> {
    let mut found = false;
    let edited = map_lines(group, |line| {
        let entry = parse_group_line(line).filter(|entry| entry.name == group_name)?;
        found = true;
        if entry.has_member(user) {
            return None;
        }
        Some(if entry.members.is_empty() { format!("{}{}", line, user) } else { format!("{},{}", line, user) })
    });
    found.then_some(edited)
}

/// Names of the groups of `user`: the primary group `primary_group_id`
/// first (its number when the group file does not name it), then every
/// group that lists `user` as a member, each once.
pub fn group_names_of(group: &str, user: &str, primary_group_id: u32) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    names.push(match groups(group).find(|entry| entry.group_id == primary_group_id) {
        Some(entry) => String::from(entry.name),
        None => format!("{}", primary_group_id),
    });
    for entry in groups(group).filter(|entry| entry.has_member(user)) {
        if !names.iter().any(|name| name == entry.name) {
            names.push(String::from(entry.name));
        }
    }
    names
}

/// The lowest id >= FIRST_REGULAR_ID that is neither a user id in `passwd`
/// nor a group id in `group`, so the new user and its own group can share
/// one number, as on most Unix systems.
pub fn next_free_id(passwd: &str, group: &str) -> u32 {
    let mut candidate = FIRST_REGULAR_ID;
    while users(passwd).any(|entry| entry.user_id == candidate)
        || groups(group).any(|entry| entry.group_id == candidate)
    {
        candidate += 1;
    }
    candidate
}

/// A user or group name `useradd` accepts: 1 to 32 bytes of lowercase
/// letters, digits, '_' and '-', not starting with a digit or '-' (the
/// portable subset that Linux useradd(8) recommends). It keeps ':' and
/// newlines out of the files and keeps names from looking like numbers or
/// options.
pub fn valid_user_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && (bytes[0].is_ascii_lowercase() || bytes[0] == b'_')
        && bytes.iter().all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// True when `text` can be stored as one field: no ':' and no newline.
pub fn valid_field(text: &str) -> bool {
    !text.contains(':') && !text.contains('\n')
}

/// Append `line` as a new record, adding the missing final newline of the
/// file first if needed.
pub fn append_line(content: &str, line: &str) -> String {
    let mut result = String::from(content);
    if !result.is_empty() && !result.ends_with('\n') {
        result.push('\n');
    }
    result.push_str(line);
    result.push('\n');
    result
}

/// Rebuild `content` line by line: `edit` returns the replacement of a line
/// or None to keep it. Every line ends with '\n' in the result.
fn map_lines(content: &str, mut edit: impl FnMut(&str) -> Option<String>) -> String {
    let mut result = String::new();
    for line in content.lines() {
        match edit(line) {
            Some(replacement) => result.push_str(&replacement),
            None => result.push_str(line),
        }
        result.push('\n');
    }
    result
}
