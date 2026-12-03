// firmware/devicetree/fdt.rs - Read a flattened devicetree (FDT, a "DTB").
//
// A devicetree describes the hardware a machine has: its CPUs, its
// interrupt controller, its devices and their registers. Firmware that
// follows Arm EBBR passes one to the OS (EBBR §2.4); Limine hands it over
// unchanged except for the `memory@` nodes it removes (Limine PROTOCOL.md,
// "Device Tree Blob Feature").
//
// The binary format (DTSpec v0.4 §5, "Flattened Devicetree (DTB) Format"):
//
// ```text
// +--------------------+ offset 0
// | header (40 bytes)  |  magic 0xd00dfeed, total size, block offsets, version
// +--------------------+
// | memory reservation |  (ignored: RAM comes from the Limine memory map)
// +--------------------+ off_dt_struct
// | structure block    |  a stream of 32-bit big-endian tokens:
// |                    |    FDT_BEGIN_NODE name\0 (padded to 4)
// |                    |    FDT_PROP len nameoff value (padded to 4)
// |                    |    FDT_END_NODE, FDT_NOP, FDT_END
// +--------------------+ off_dt_strings
// | strings block      |  property names, NUL-terminated, shared
// +--------------------+
// ```
//
// The tree is a nesting of BEGIN_NODE/END_NODE pairs; a node's properties
// come before its children. Nothing here allocates: the kernel reads the
// devicetree before its heap exists (it must know which device registers
// to map). A node is a position in the structure block, so walking to a
// parent or a phandle means scanning from the start; a devicetree is a few
// kilobytes, and the kernel does it a handful of times at boot.
//
// `Fdt::new` checks the whole blob once (bounds, token order, balanced
// nodes, string offsets). Every other function relies on that check and
// never indexes outside the blob.
//
// This file uses only `core`, so the host tests in
// userspace/libraries/bsl/bsl-tests/tests/devicetree.rs compile it as is.

/// Header magic, DTSpec §5.2.
const FDT_MAGIC: u32 = 0xd00d_feed;
/// The format version this reader understands. DTSpec §5.2: version 17;
/// `last_comp_version` 16 means a reader of version 16 can still read it.
const FDT_VERSION_REQUIRED: u32 = 17;
const FDT_LAST_COMPATIBLE_VERSION: u32 = 16;
/// The header is ten 32-bit fields (DTSpec §5.2, `struct fdt_header`).
const FDT_HEADER_BYTES: usize = 40;

// Structure block tokens, DTSpec §5.4.1.
const FDT_BEGIN_NODE: u32 = 0x1;
const FDT_END_NODE: u32 = 0x2;
const FDT_PROP: u32 = 0x3;
const FDT_NOP: u32 = 0x4;
const FDT_END: u32 = 0x9;

/// Deepest nesting `Fdt::new` accepts. Real trees are 4 to 6 levels deep;
/// the limit only keeps the ancestor scans bounded on a broken blob.
pub const MAX_DEPTH: usize = 32;

/// Why a blob is not a usable devicetree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FdtError {
    /// The first word is not 0xd00dfeed.
    BadMagic,
    /// The header's sizes and offsets do not fit in the blob.
    Truncated,
    /// `version` < 17 or `last_comp_version` > 16.
    UnsupportedVersion,
    /// The structure block is not a well-formed token stream.
    Malformed,
}

impl FdtError {
    /// The refusal text, as `[dt] refused: <what> missing or malformed (<citation>)`
    /// needs it (docs/specs/arm-platform-baseline.md §13).
    pub fn describe(self) -> &'static str {
        match self {
            FdtError::BadMagic => "devicetree header magic missing or malformed (DTSpec v0.4 §5.2)",
            FdtError::Truncated => "devicetree header sizes missing or malformed (DTSpec v0.4 §5.2)",
            FdtError::UnsupportedVersion => "devicetree version 17 missing or malformed (DTSpec v0.4 §5.2, EBBR §2.4.2)",
            FdtError::Malformed => "devicetree structure block missing or malformed (DTSpec v0.4 §5.4)",
        }
    }
}

fn read_be32(bytes: &[u8], offset: usize) -> Option<u32> {
    let word = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([word[0], word[1], word[2], word[3]]))
}

fn align4(value: usize) -> usize {
    (value + 3) & !3
}

/// The bytes before the first NUL of `bytes`, or `None` without a NUL.
fn until_nul(bytes: &[u8]) -> Option<&[u8]> {
    bytes.iter().position(|&byte| byte == 0).map(|end| &bytes[..end])
}

/// A checked devicetree blob. Cheap to copy: two slices.
#[derive(Clone, Copy)]
pub struct Fdt<'a> {
    structure: &'a [u8],
    strings: &'a [u8],
    total_size: usize,
}

/// One token of the structure block, decoded.
enum Token<'a> {
    BeginNode { name: &'a [u8] },
    EndNode,
    Property { name: &'a [u8], value: &'a [u8] },
    Nop,
    End,
}

impl<'a> Fdt<'a> {
    /// Check `blob` and return a reader for it. `blob` may be longer than
    /// the devicetree; only the header's `totalsize` bytes are used.
    pub fn new(blob: &'a [u8]) -> Result<Self, FdtError> {
        let header = |index: usize| read_be32(blob, index * 4).ok_or(FdtError::Truncated);
        if header(0)? != FDT_MAGIC {
            return Err(FdtError::BadMagic);
        }
        let total_size = header(1)? as usize;
        let structure_offset = header(2)? as usize;
        let strings_offset = header(3)? as usize;
        let version = header(5)?;
        let last_compatible_version = header(6)?;
        let strings_size = header(8)? as usize;
        let structure_size = header(9)? as usize;
        if version < FDT_VERSION_REQUIRED || last_compatible_version > FDT_LAST_COMPATIBLE_VERSION {
            return Err(FdtError::UnsupportedVersion);
        }
        if total_size < FDT_HEADER_BYTES || total_size > blob.len() {
            return Err(FdtError::Truncated);
        }
        let blob = &blob[..total_size];
        let structure = structure_offset
            .checked_add(structure_size)
            .and_then(|end| blob.get(structure_offset..end))
            .ok_or(FdtError::Truncated)?;
        let strings = strings_offset
            .checked_add(strings_size)
            .and_then(|end| blob.get(strings_offset..end))
            .ok_or(FdtError::Truncated)?;
        let fdt = Fdt { structure, strings, total_size };
        fdt.validate()?;
        Ok(fdt)
    }

    /// Read a devicetree from memory whose length is not known yet: the
    /// header says it.
    ///
    /// # Safety
    /// `address` must point to readable memory holding at least the
    /// header, and then at least `totalsize` bytes, for lifetime `'a`.
    pub unsafe fn from_address(address: *const u8) -> Result<Self, FdtError> {
        let header = core::slice::from_raw_parts(address, 8);
        if read_be32(header, 0) != Some(FDT_MAGIC) {
            return Err(FdtError::BadMagic);
        }
        let total_size = read_be32(header, 4).unwrap_or(0) as usize;
        Fdt::new(core::slice::from_raw_parts(address, total_size.max(FDT_HEADER_BYTES)))
    }

    /// Size of the blob in bytes (the header's `totalsize`).
    pub fn total_size(&self) -> usize {
        self.total_size
    }

    /// Decode the token at `offset`; return it and the offset after it.
    fn token_at(&self, offset: usize) -> Result<(Token<'a>, usize), FdtError> {
        let structure = self.structure;
        let token = read_be32(structure, offset).ok_or(FdtError::Malformed)?;
        let after_token = offset + 4;
        match token {
            FDT_BEGIN_NODE => {
                let name = until_nul(structure.get(after_token..).ok_or(FdtError::Malformed)?)
                    .ok_or(FdtError::Malformed)?;
                Ok((Token::BeginNode { name }, align4(after_token + name.len() + 1)))
            }
            FDT_END_NODE => Ok((Token::EndNode, after_token)),
            FDT_PROP => {
                let length = read_be32(structure, after_token).ok_or(FdtError::Malformed)? as usize;
                let name_offset = read_be32(structure, after_token + 4).ok_or(FdtError::Malformed)? as usize;
                let value_start = after_token + 8;
                let value = value_start
                    .checked_add(length)
                    .and_then(|end| structure.get(value_start..end))
                    .ok_or(FdtError::Malformed)?;
                let name = until_nul(self.strings.get(name_offset..).ok_or(FdtError::Malformed)?)
                    .ok_or(FdtError::Malformed)?;
                Ok((Token::Property { name, value }, align4(value_start + length)))
            }
            FDT_NOP => Ok((Token::Nop, after_token)),
            FDT_END => Ok((Token::End, after_token)),
            _ => Err(FdtError::Malformed),
        }
    }

    /// Walk every token once: the stream must start with the root node,
    /// keep properties before children, balance its nodes and end with
    /// FDT_END (DTSpec §5.4.2).
    fn validate(&self) -> Result<(), FdtError> {
        let mut offset = 0;
        let mut depth = 0usize;
        let mut seen_root = false;
        let mut children_started = false;
        loop {
            let (token, next) = self.token_at(offset)?;
            match token {
                Token::BeginNode { .. } => {
                    if depth == 0 && seen_root {
                        return Err(FdtError::Malformed);
                    }
                    seen_root = true;
                    depth += 1;
                    if depth > MAX_DEPTH {
                        return Err(FdtError::Malformed);
                    }
                    children_started = false;
                }
                Token::EndNode => {
                    if depth == 0 {
                        return Err(FdtError::Malformed);
                    }
                    depth -= 1;
                    children_started = true;
                }
                Token::Property { .. } => {
                    if depth == 0 || children_started {
                        return Err(FdtError::Malformed);
                    }
                }
                Token::Nop => {}
                Token::End => {
                    return if depth == 0 && seen_root { Ok(()) } else { Err(FdtError::Malformed) };
                }
            }
            offset = next;
        }
    }

    /// The root node `/`.
    pub fn root(&self) -> Node<'a> {
        let mut offset = 0;
        // Skip leading NOPs; `validate` proved a BEGIN_NODE follows.
        while let Ok((Token::Nop, next)) = self.token_at(offset) {
            offset = next;
        }
        self.node_at(offset)
    }

    fn node_at(&self, offset: usize) -> Node<'a> {
        let name = match self.token_at(offset) {
            Ok((Token::BeginNode { name }, _)) => name,
            _ => &[],
        };
        Node { fdt: *self, offset, name }
    }

    /// Every node, depth first, root first.
    pub fn nodes(&self) -> impl Iterator<Item = Node<'a>> + 'a {
        let fdt = *self;
        let mut offset = 0;
        core::iter::from_fn(move || loop {
            let (token, next) = fdt.token_at(offset).ok()?;
            let here = offset;
            offset = next;
            match token {
                Token::BeginNode { .. } => return Some(fdt.node_at(here)),
                Token::End => return None,
                _ => {}
            }
        })
    }

    /// The node at an absolute path such as `/cpus/cpu@0`. Each component
    /// matches a node name exactly, or a name without its `@unit-address`
    /// when the component has none (DTSpec §2.2.3).
    pub fn find_node(&self, path: &str) -> Option<Node<'a>> {
        if !path.starts_with('/') {
            return None;
        }
        let mut node = self.root();
        for component in path.split('/').filter(|component| !component.is_empty()) {
            node = node.children().find(|child| child.name_matches(component.as_bytes()))?;
        }
        Some(node)
    }

    /// The node whose `phandle` property is `phandle` (DTSpec §2.3.3).
    pub fn find_phandle(&self, phandle: u32) -> Option<Node<'a>> {
        self.nodes().find(|node| node.property_u32("phandle") == Some(phandle))
    }

    /// The parent of `node`, `None` for the root.
    pub fn parent(&self, node: Node<'a>) -> Option<Node<'a>> {
        let mut stack = [0usize; MAX_DEPTH];
        let mut depth = 0usize;
        let mut offset = 0;
        loop {
            let (token, next) = self.token_at(offset).ok()?;
            match token {
                Token::BeginNode { .. } => {
                    if offset == node.offset {
                        return if depth == 0 { None } else { Some(self.node_at(stack[depth - 1])) };
                    }
                    stack[depth] = offset;
                    depth += 1;
                }
                Token::EndNode => depth -= 1,
                Token::End => return None,
                _ => {}
            }
            offset = next;
        }
    }

    /// Resolve an alias name (`serial0`) through `/aliases` (DTSpec §3.3).
    pub fn alias(&self, name: &str) -> Option<&'a str> {
        self.find_node("/aliases")?.property_str(name)
    }

    /// The node a path or an alias names, as `/chosen` `stdout-path` uses
    /// them: an absolute path, or an alias, either one optionally followed
    /// by `:` and options such as `115200n8` (DTSpec §3.6).
    pub fn find_node_by_path_or_alias(&self, text: &str) -> Option<Node<'a>> {
        let path = text.split(':').next()?;
        if path.starts_with('/') {
            self.find_node(path)
        } else {
            self.find_node(self.alias(path)?)
        }
    }
}

/// A node of the tree: a position in the structure block.
#[derive(Clone, Copy)]
pub struct Node<'a> {
    fdt: Fdt<'a>,
    offset: usize,
    name: &'a [u8],
}

impl<'a> PartialEq for Node<'a> {
    fn eq(&self, other: &Self) -> bool {
        self.offset == other.offset
    }
}

impl<'a> Node<'a> {
    /// The node's name with its unit address (`pl011@9000000`); empty for the root.
    pub fn name(&self) -> &'a str {
        core::str::from_utf8(self.name).unwrap_or("")
    }

    fn name_matches(&self, component: &[u8]) -> bool {
        if self.name == component {
            return true;
        }
        !component.contains(&b'@') && self.name.split(|&byte| byte == b'@').next() == Some(component)
    }

    /// The node's properties, in blob order, as (name, value) pairs.
    pub fn properties(&self) -> impl Iterator<Item = (&'a str, &'a [u8])> + 'a {
        let fdt = self.fdt;
        let mut offset = match fdt.token_at(self.offset) {
            Ok((_, next)) => next,
            Err(_) => usize::MAX,
        };
        core::iter::from_fn(move || loop {
            let (token, next) = fdt.token_at(offset).ok()?;
            offset = next;
            match token {
                Token::Property { name, value } => {
                    return Some((core::str::from_utf8(name).unwrap_or(""), value));
                }
                Token::Nop => {}
                _ => return None,
            }
        })
    }

    /// The value of property `name`, if the node has it.
    pub fn property(&self, name: &str) -> Option<&'a [u8]> {
        self.properties().find(|(property, _)| *property == name).map(|(_, value)| value)
    }

    /// A property holding one 32-bit cell (DTSpec §2.2.4, `<u32>`).
    pub fn property_u32(&self, name: &str) -> Option<u32> {
        let value = self.property(name)?;
        if value.len() == 4 { read_be32(value, 0) } else { None }
    }

    /// A property holding one string (DTSpec §2.2.4, `<string>`).
    pub fn property_str(&self, name: &str) -> Option<&'a str> {
        core::str::from_utf8(until_nul(self.property(name)?)?).ok()
    }

    /// The strings of a `<stringlist>` property such as `compatible`.
    pub fn property_strings(&self, name: &str) -> impl Iterator<Item = &'a str> + 'a {
        self.property(name)
            .unwrap_or(&[])
            .split(|&byte| byte == 0)
            .filter(|entry| !entry.is_empty())
            .filter_map(|entry| core::str::from_utf8(entry).ok())
    }

    /// True when `compatible` lists `model` (DTSpec §2.3.1).
    pub fn is_compatible(&self, model: &str) -> bool {
        self.property_strings("compatible").any(|entry| entry == model)
    }

    /// False when `status` says the device is not usable. A missing
    /// `status`, `"okay"` and `"ok"` mean enabled (DTSpec §2.3.4).
    pub fn is_enabled(&self) -> bool {
        match self.property_str("status") {
            None => true,
            Some(status) => status == "okay" || status == "ok",
        }
    }

    /// The direct children, in blob order.
    pub fn children(&self) -> impl Iterator<Item = Node<'a>> + 'a {
        let fdt = self.fdt;
        let mut offset = match fdt.token_at(self.offset) {
            Ok((_, next)) => next,
            Err(_) => usize::MAX,
        };
        let mut depth = 0usize;
        core::iter::from_fn(move || loop {
            let (token, next) = fdt.token_at(offset).ok()?;
            let here = offset;
            offset = next;
            match token {
                Token::BeginNode { .. } => {
                    depth += 1;
                    if depth == 1 {
                        return Some(fdt.node_at(here));
                    }
                }
                Token::EndNode => {
                    if depth == 0 {
                        return None;
                    }
                    depth -= 1;
                }
                Token::End => return None,
                _ => {}
            }
        })
    }

    /// The node's parent, `None` for the root.
    pub fn parent(&self) -> Option<Node<'a>> {
        self.fdt.parent(*self)
    }

    /// The devicetree this node belongs to.
    pub fn tree(&self) -> Fdt<'a> {
        self.fdt
    }
}

/// Read a number of `cells` 32-bit cells (one or two, DTSpec §2.2.4) from
/// the start of `bytes`; `None` for other widths or too few bytes.
pub fn read_cells(bytes: &[u8], cells: u32) -> Option<u64> {
    match cells {
        0 => Some(0),
        1 => read_be32(bytes, 0).map(u64::from),
        2 => Some((u64::from(read_be32(bytes, 0)?) << 32) | u64::from(read_be32(bytes, 4)?)),
        _ => None,
    }
}

/// The 32-bit cell at `index` of a property value.
pub fn cell(bytes: &[u8], index: usize) -> Option<u32> {
    read_be32(bytes, index * 4)
}
