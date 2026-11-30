// ustar header encoding and decoding (POSIX.1-2017 pax, "ustar Interchange
// Format"). No system calls, so the host tests include it with #[path].

use alloc::format;
use alloc::string::String;

pub const BLOCK_SIZE: usize = 512;

const NAME: usize = 0;
const MODE: usize = 100;
const USER_ID: usize = 108;
const GROUP_ID: usize = 116;
const SIZE: usize = 124;
const MODIFY_TIME: usize = 136;
const CHECKSUM: usize = 148;
const TYPE_FLAG: usize = 156;
const LINK_NAME: usize = 157;
const MAGIC: usize = 257;
const USER_NAME: usize = 265;
const GROUP_NAME: usize = 297;
const PREFIX: usize = 345;
const HEADER_END: usize = 500;

pub const TYPE_REGULAR: u8 = b'0';
// Pre-POSIX archives mark regular files with NUL; '7' is a contiguous file.
pub const TYPE_REGULAR_OLD: u8 = 0;
pub const TYPE_CONTIGUOUS: u8 = b'7';
pub const TYPE_SYMLINK: u8 = b'2';
pub const TYPE_DIRECTORY: u8 = b'5';
// pax extended header for the next member, and pax global header.
pub const TYPE_PAX_NEXT: u8 = b'x';
pub const TYPE_PAX_GLOBAL: u8 = b'g';

pub struct Header {
    pub name: String,
    pub mode: u32,
    pub user_id: u64,
    pub group_id: u64,
    pub size: u64,
    pub modify_time: u64,
    pub type_flag: u8,
    pub link_target: String,
    pub user_name: String,
    pub group_name: String,
}

impl Header {
    pub fn is_regular(&self) -> bool {
        matches!(self.type_flag, TYPE_REGULAR | TYPE_REGULAR_OLD | TYPE_CONTIGUOUS)
    }

    /// Bytes of member data that follow the header, padded to whole blocks.
    /// Links, devices, directories and FIFOs carry none even if they declare a
    /// size; every other type (files, pax and GNU extensions) does.
    pub fn data_blocks_size(&self) -> u64 {
        let size = if (b'1'..=b'6').contains(&self.type_flag) { 0 } else { self.size };
        (size + BLOCK_SIZE as u64 - 1) / BLOCK_SIZE as u64 * BLOCK_SIZE as u64
    }
}

pub enum BuildError {
    NameTooLong,
    ValueTooLarge,
}

/// Encode `header`. A directory name should end with '/'.
pub fn build_header(header: &Header) -> Result<[u8; BLOCK_SIZE], BuildError> {
    let mut block = [0u8; BLOCK_SIZE];
    let name = header.name.as_str();
    // A long name is split at a slash into prefix (155 bytes) and name (100).
    let (prefix, base) = if name.len() <= 100 {
        ("", name)
    } else {
        let split = name
            .char_indices()
            .filter(|&(index, character)| character == '/' && index <= 155 && (1..=100).contains(&(name.len() - index - 1)))
            .map(|(index, _)| index)
            .last()
            .ok_or(BuildError::NameTooLong)?;
        (&name[..split], &name[split + 1..])
    };
    if header.link_target.len() > 100 {
        return Err(BuildError::NameTooLong);
    }
    block[NAME..NAME + base.len()].copy_from_slice(base.as_bytes());
    write_octal(&mut block[MODE..MODE + 8], header.mode as u64 & 0o7777)?;
    write_octal(&mut block[USER_ID..USER_ID + 8], header.user_id)?;
    write_octal(&mut block[GROUP_ID..GROUP_ID + 8], header.group_id)?;
    write_octal(&mut block[SIZE..SIZE + 12], header.size)?;
    write_octal(&mut block[MODIFY_TIME..MODIFY_TIME + 12], header.modify_time)?;
    block[TYPE_FLAG] = header.type_flag;
    block[LINK_NAME..LINK_NAME + header.link_target.len()].copy_from_slice(header.link_target.as_bytes());
    block[MAGIC..MAGIC + 8].copy_from_slice(b"ustar\x0000");
    // Names that do not fit are left out; readers fall back to the ids.
    for (offset, text) in [(USER_NAME, &header.user_name), (GROUP_NAME, &header.group_name)] {
        if text.len() < 32 {
            block[offset..offset + text.len()].copy_from_slice(text.as_bytes());
        }
    }
    block[PREFIX..PREFIX + prefix.len()].copy_from_slice(prefix.as_bytes());
    let checksum = header_checksum(&block);
    block[CHECKSUM..CHECKSUM + 8].copy_from_slice(format!("{:06o}\0 ", checksum).as_bytes());
    Ok(block)
}

/// Decode a header block: Ok(None) for a zero block (end of archive), Err
/// when the checksum does not match.
pub fn parse_header(block: &[u8; BLOCK_SIZE]) -> Result<Option<Header>, ()> {
    if block.iter().all(|&byte| byte == 0) {
        return Ok(None);
    }
    if parse_octal(&block[CHECKSUM..CHECKSUM + 8]) != header_checksum(block) as u64 {
        return Err(());
    }
    // The old GNU format ("ustar  \0") uses the prefix bytes for other data.
    let is_ustar = &block[MAGIC..MAGIC + 6] == b"ustar\0";
    let base = field_text(&block[NAME..NAME + 100]);
    let prefix = if is_ustar { field_text(&block[PREFIX..HEADER_END]) } else { String::new() };
    Ok(Some(Header {
        name: if prefix.is_empty() { base } else { format!("{}/{}", prefix, base) },
        mode: parse_octal(&block[MODE..MODE + 8]) as u32 & 0o7777,
        user_id: parse_octal(&block[USER_ID..USER_ID + 8]),
        group_id: parse_octal(&block[GROUP_ID..GROUP_ID + 8]),
        size: parse_octal(&block[SIZE..SIZE + 12]),
        modify_time: parse_octal(&block[MODIFY_TIME..MODIFY_TIME + 12]),
        type_flag: block[TYPE_FLAG],
        link_target: field_text(&block[LINK_NAME..LINK_NAME + 100]),
        user_name: field_text(&block[USER_NAME..USER_NAME + 32]),
        group_name: field_text(&block[GROUP_NAME..GROUP_NAME + 32]),
    }))
}

/// Apply the records of a pax extended header ("<length> <key>=<value>\n"
/// each) to the member that follows it. Unknown keys are ignored.
pub fn apply_pax_records(header: &mut Header, data: &[u8]) {
    let mut rest = data;
    while let Some(space) = rest.iter().position(|&byte| byte == b' ') {
        let length = match core::str::from_utf8(&rest[..space]).ok().and_then(|text| text.parse::<usize>().ok()) {
            Some(length) if length > space + 1 && length <= rest.len() => length,
            _ => return,
        };
        let record = &rest[space + 1..length - 1];
        rest = &rest[length..];
        let Some(equals) = record.iter().position(|&byte| byte == b'=') else { continue };
        let value = String::from_utf8_lossy(&record[equals + 1..]).into_owned();
        // Fractional seconds are dropped.
        let number = || value.split('.').next().and_then(|digits| digits.parse::<u64>().ok());
        match &record[..equals] {
            b"path" => header.name = value,
            b"linkpath" => header.link_target = value,
            b"uname" => header.user_name = value,
            b"gname" => header.group_name = value,
            b"size" => header.size = number().unwrap_or(header.size),
            b"mtime" => header.modify_time = number().unwrap_or(header.modify_time),
            b"uid" => header.user_id = number().unwrap_or(header.user_id),
            b"gid" => header.group_id = number().unwrap_or(header.group_id),
            _ => {}
        }
    }
}

/// "-rw-r--r-- user/group      size YYYY-MM-DD HH:MM name", as GNU tar -tv
/// prints it (times in UTC).
pub fn verbose_line(header: &Header) -> String {
    let type_character = match header.type_flag {
        TYPE_DIRECTORY => 'd',
        TYPE_SYMLINK => 'l',
        b'1' => 'h',
        b'3' => 'c',
        b'4' => 'b',
        b'6' => 'p',
        _ => '-',
    };
    let mut mode = String::new();
    mode.push(type_character);
    for (shift, special_bit, letter) in [(6u32, 0o4000u32, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = (header.mode >> shift) & 0o7;
        mode.push(if bits & 4 != 0 { 'r' } else { '-' });
        mode.push(if bits & 2 != 0 { 'w' } else { '-' });
        mode.push(match (header.mode & special_bit != 0, bits & 1 != 0) {
            (true, true) => letter,
            (true, false) => letter.to_ascii_uppercase(),
            (false, true) => 'x',
            (false, false) => '-',
        });
    }
    let user = if header.user_name.is_empty() { format!("{}", header.user_id) } else { header.user_name.clone() };
    let group = if header.group_name.is_empty() { format!("{}", header.group_id) } else { header.group_name.clone() };
    let owner = format!("{}/{}", user, group);
    let size = format!("{}", header.size);
    // GNU tar pads owner and size to a combined width of at least 19.
    let width = 19usize.saturating_sub(owner.len()).max(size.len());
    let mut line = format!("{} {} {:>width$} {} {}", mode, owner, size, date_text(header.modify_time), header.name, width = width);
    if header.type_flag == TYPE_SYMLINK {
        line.push_str(" -> ");
        line.push_str(&header.link_target);
    }
    line
}

/// "YYYY-MM-DD HH:MM" of seconds since the epoch, UTC.
fn date_text(seconds: u64) -> String {
    // Howard Hinnant, "chrono-Compatible Low-Level Date Algorithms", civil_from_days.
    let days = (seconds / 86400) as i64 + 719468;
    let era = days.div_euclid(146097);
    let day_of_era = days - era * 146097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
    let time_of_day = seconds % 86400;
    format!("{:04}-{:02}-{:02} {:02}:{:02}", year, month, day, time_of_day / 3600, time_of_day % 3600 / 60)
}

/// Zero-padded octal digits filling the field except its final NUL.
fn write_octal(field: &mut [u8], value: u64) -> Result<(), BuildError> {
    let width = field.len() - 1;
    let digits = format!("{:0width$o}", value, width = width);
    if digits.len() > width {
        return Err(BuildError::ValueTooLarge);
    }
    field[..width].copy_from_slice(digits.as_bytes());
    Ok(())
}

/// Sum of the header bytes with the checksum field read as spaces.
fn header_checksum(block: &[u8; BLOCK_SIZE]) -> u32 {
    block
        .iter()
        .enumerate()
        .map(|(index, &byte)| if (CHECKSUM..CHECKSUM + 8).contains(&index) { b' ' as u32 } else { byte as u32 })
        .sum()
}

fn field_text(field: &[u8]) -> String {
    let length = field.iter().position(|&byte| byte == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..length]).into_owned()
}

fn parse_octal(field: &[u8]) -> u64 {
    field
        .iter()
        .skip_while(|&&byte| byte == b' ')
        .take_while(|&&byte| (b'0'..=b'7').contains(&byte))
        .fold(0u64, |value, &byte| value.wrapping_mul(8).wrapping_add((byte - b'0') as u64))
}
