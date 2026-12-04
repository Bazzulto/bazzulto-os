// firmware/acpi/iort.rs - The IORT: which ITS a PCIe function's MSIs reach,
// and under which DeviceID.
//
// The IO Remapping Table (signature `IORT`, Arm DEN0049 "IO Remapping
// Table", required by BBR DEN0044 §7.3.1 on machines with an ITS or an
// SMMU) describes how device identifiers flow from a device to the
// interrupt controller and the IOMMU. A GICv3 ITS tells devices apart by
// DeviceID, a number the device cannot choose: the platform derives it from
// the PCIe requester ID, and the IORT is where the platform says how.
//
// The table is the 36-byte header, then (DEN0049 "IORT Table structure")
// `Number of IORT Nodes` at 36, `Offset to Array of IORT Nodes` at 40 and 4
// reserved bytes; the nodes start at the offset, back to back. Every node
// begins with the same 16 bytes:
//
// | Offset | Size | Field |
// |---|---|---|
// | 0 | 1 | Type: 0 ITS group, 1 named component, 2 PCI root complex, 3 SMMUv1/v2, 4 SMMUv3, 5 PMCG, 6 RMR |
// | 1 | 2 | Length of the whole node |
// | 3 | 1 | Revision |
// | 4 | 4 | Identifier |
// | 8 | 4 | Number of ID mappings |
// | 12 | 4 | Reference to ID array: offset from the node's start |
//
// Type-specific fields follow at offset 16. The two this file reads:
//
// - ITS group (type 0): `Number of ITSs` at 16, then that many GIC ITS
//   identifiers (4 bytes each) at 20. An identifier is the `GIC ITS ID`
//   of a MADT GIC ITS structure (`madt.rs`).
// - PCI root complex (type 2): an 8-byte memory access properties field at
//   16 (its first dword is the `Cache Coherent Attribute`: 1 when the
//   devices behind the root complex do cache-coherent DMA, 0 when not),
//   `ATS Attribute` at 24 and `PCI Segment Number` at 28.
//
// An ID mapping is 20 bytes: `Input base`, `Number of IDs` (the range size
// minus one), `Output base`, `Output reference` (the offset, from the start
// of the IORT, of the node the IDs go to) and `Flags` (bit 0, "single
// mapping": every input ID maps to `Output base`; only a named component
// or a root complex may use it). An ID `i` in `Input base ..= Input base +
// Number of IDs` becomes `Output base + (i - Input base)` at the target.
//
// ```mermaid
// flowchart LR
//     D["PCIe function: requester ID 0x0108"] --> R["root complex node, segment 0"]
//     R -- "mapping: input 0..0xFFFF -> output base 0" --> S["SMMUv3 node (when present)"]
//     R -- "mapping to the ITS group" --> G["ITS group: ITS ID 0"]
//     S -- "its own mapping" --> G
//     G --> M["MADT GIC ITS ID 0: ITS registers"]
// ```
//
// `Iort::its_route` follows that graph: from the root complex of the
// function's segment it takes every mapping whose input range holds the
// ID, passes through any node that is not an ITS group (an SMMU re-maps
// the ID again), and stops at the first ITS group, returning the ITS
// identifier and the ID as it arrives there: the DeviceID.
//
// `Iort::new` checks every node once (its `Length`, the mapping array and
// the fixed fields all inside the node and the table), like `Madt::new`, so
// the lookups never fail on a short read, they just find nothing.
//
// Revision 3 and later nodes carry more fields (memory address size limit,
// PASID capabilities); the offsets above did not change between revisions.

use super::tables::{read_u16, read_u32, Refusal, Table, HEADER_LENGTH};

const NODES_OFFSET_FIELD: usize = HEADER_LENGTH + 4;
const NODE_COUNT_FIELD: usize = HEADER_LENGTH;
const NODE_HEADER_LENGTH: usize = 16;
const MAPPING_LENGTH: usize = 20;

pub const NODE_ITS_GROUP: u8 = 0;
pub const NODE_NAMED_COMPONENT: u8 = 1;
pub const NODE_ROOT_COMPLEX: u8 = 2;

/// Root complex node: the `Cache Coherent Attribute`, the first dword of the
/// memory access properties (DEN0049 Table 6; the field offset is from the
/// node layout above, not checked against the PDF).
const ROOT_COMPLEX_COHERENT_FIELD: usize = 16;
const COHERENT_ATTRIBUTE_COHERENT: u32 = 1;

/// Mapping `Flags` bit 0: every input ID maps to `Output base`.
const MAPPING_SINGLE: u32 = 1;

/// A chain longer than this is a loop or nonsense: root complex, SMMU,
/// ITS group is the longest real one.
const MAX_CHAIN: usize = 8;

/// Where a function's MSIs go: the ITS identifier (a MADT `GIC ITS ID`)
/// and the DeviceID the ITS sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItsRoute {
    pub its_identifier: u32,
    pub device_id: u32,
}

/// A checked IORT.
#[derive(Clone, Copy)]
pub struct Iort<'a> {
    bytes: &'a [u8],
    first_node: usize,
    node_count: u32,
}

#[derive(Clone, Copy)]
struct Node<'a> {
    bytes: &'a [u8],
}

impl<'a> Node<'a> {
    fn node_type(&self) -> u8 {
        self.bytes[0]
    }

    fn mapping_count(&self) -> usize {
        read_u32(self.bytes, 8).unwrap_or(0) as usize
    }

    fn mapping_array(&self) -> usize {
        read_u32(self.bytes, 12).unwrap_or(0) as usize
    }
}

impl<'a> Iort<'a> {
    pub fn new(table: Table<'a>) -> Result<Iort<'a>, Refusal> {
        let bytes = table.bytes;
        let malformed = |what| Refusal::Malformed("IORT", what);
        let node_count = read_u32(bytes, NODE_COUNT_FIELD).ok_or(malformed("shorter than its fixed fields (DEN0049 IORT)"))?;
        let first_node = read_u32(bytes, NODES_OFFSET_FIELD).ok_or(malformed("shorter than its fixed fields (DEN0049 IORT)"))? as usize;
        let iort = Iort { bytes, first_node, node_count };
        let mut offset = first_node;
        for _ in 0..node_count {
            let header = bytes.get(offset..offset + NODE_HEADER_LENGTH).ok_or(malformed("node header past the end (DEN0049 IORT node)"))?;
            let length = read_u16(header, 1).unwrap_or(0) as usize;
            if length < NODE_HEADER_LENGTH || offset + length > bytes.len() {
                return Err(malformed("node Length outside the table (DEN0049 IORT node)"));
            }
            let node = Node { bytes: &bytes[offset..offset + length] };
            let mappings_end = node.mapping_array().checked_add(node.mapping_count().saturating_mul(MAPPING_LENGTH));
            if node.mapping_count() != 0 && mappings_end.map_or(true, |end| end > length) {
                return Err(malformed("ID mapping array outside its node (DEN0049 ID mapping)"));
            }
            let fixed_end = match node.node_type() {
                NODE_ITS_GROUP => 20 + 4 * read_u32(node.bytes, 16).unwrap_or(u32::MAX) as usize,
                NODE_ROOT_COMPLEX => 32,
                _ => NODE_HEADER_LENGTH,
            };
            if fixed_end > length {
                return Err(malformed("node shorter than its fixed fields (DEN0049 IORT node)"));
            }
            offset += length;
        }
        Ok(iort)
    }

    /// The node at `offset` from the start of the table, if one starts
    /// there. A mapping's `Output reference` points at a node's first byte.
    fn node_at(&self, offset: usize) -> Option<Node<'a>> {
        let mut at = self.first_node;
        for _ in 0..self.node_count {
            let length = read_u16(self.bytes, at + 1)? as usize;
            if at == offset {
                return Some(Node { bytes: self.bytes.get(at..at + length)? });
            }
            at += length;
        }
        None
    }

    fn nodes(&self) -> impl Iterator<Item = Node<'a>> + 'a {
        let iort = *self;
        let mut at = iort.first_node;
        (0..iort.node_count).filter_map(move |_| {
            let length = read_u16(iort.bytes, at + 1)? as usize;
            let node = Node { bytes: iort.bytes.get(at..at + length)? };
            at += length;
            Some(node)
        })
    }

    /// The ITS and DeviceID for requester ID `requester_id` of PCI segment
    /// `segment`, or `None` when the IORT gives no path to an ITS group
    /// (the function then has no MSI target here).
    pub fn its_route(&self, segment: u16, requester_id: u32) -> Option<ItsRoute> {
        self.nodes()
            .filter(|node| node.node_type() == NODE_ROOT_COMPLEX && read_u32(node.bytes, 28) == Some(segment as u32))
            .find_map(|root_complex| self.follow(root_complex, requester_id, 0))
    }

    /// Whether the root complex of PCI segment `segment` says its devices do
    /// cache-coherent DMA (`Cache Coherent Attribute` = 1). `None` when the
    /// IORT has no root complex for the segment; the caller then treats DMA
    /// as non-coherent (baseline section 4, decision D14).
    pub fn root_complex_coherent(&self, segment: u16) -> Option<bool> {
        let root_complex = self
            .nodes()
            .find(|node| node.node_type() == NODE_ROOT_COMPLEX && read_u32(node.bytes, 28) == Some(segment as u32))?;
        Some(read_u32(root_complex.bytes, ROOT_COMPLEX_COHERENT_FIELD)? == COHERENT_ATTRIBUTE_COHERENT)
    }

    fn follow(&self, node: Node<'a>, id: u32, depth: usize) -> Option<ItsRoute> {
        if depth >= MAX_CHAIN {
            return None;
        }
        for index in 0..node.mapping_count() {
            let mapping = node.mapping_array() + index * MAPPING_LENGTH;
            let input_base = read_u32(node.bytes, mapping)?;
            let id_count = read_u32(node.bytes, mapping + 4)?;
            let output_base = read_u32(node.bytes, mapping + 8)?;
            let output_reference = read_u32(node.bytes, mapping + 12)? as usize;
            let flags = read_u32(node.bytes, mapping + 16)?;
            let output_id = if flags & MAPPING_SINGLE != 0 {
                // Only these two node types may use a single mapping
                // (DEN0049 ID mapping); on another it is a firmware bug and
                // the mapping is skipped, as Linux does.
                if !matches!(node.node_type(), NODE_NAMED_COMPONENT | NODE_ROOT_COMPLEX) {
                    continue;
                }
                output_base
            } else {
                // `Number of IDs` is the size of the range minus one.
                let offset_in_range = id.checked_sub(input_base)?;
                if offset_in_range > id_count {
                    continue;
                }
                output_base.checked_add(offset_in_range)?
            };
            let Some(target) = self.node_at(output_reference) else { continue };
            if target.node_type() == NODE_ITS_GROUP {
                // Any ITS of the group serves the device (DEN0049 ITS
                // group node); the first is used.
                if read_u32(target.bytes, 16)? == 0 {
                    continue;
                }
                return Some(ItsRoute { its_identifier: read_u32(target.bytes, 20)?, device_id: output_id });
            }
            if let Some(route) = self.follow(target, output_id, depth + 1) {
                return Some(route);
            }
        }
        None
    }

}
