use std::borrow::Cow;
use std::ops::Range;

/// A half-open range of bit offsets into the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct BitRange {
    pub start: u64,
    pub end: u64,
}

impl BitRange {
    pub fn new(start: u64, end: u64) -> Self {
        debug_assert!(start <= end);
        Self { start, end }
    }

    /// A range covering whole bytes.
    pub fn bytes(start: usize, end: usize) -> Self {
        Self::new(start as u64 * 8, end as u64 * 8)
    }

    pub fn len(&self) -> u64 {
        self.end - self.start
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }

    pub fn contains(&self, bit: u64) -> bool {
        self.start <= bit && bit < self.end
    }

    pub fn is_byte_aligned(&self) -> bool {
        self.start.is_multiple_of(8) && self.end.is_multiple_of(8)
    }

    /// Index of the first byte touched by this range.
    pub fn first_byte(&self) -> u64 {
        self.start / 8
    }

    /// One past the last byte touched by this range.
    pub fn end_byte(&self) -> u64 {
        self.end.div_ceil(8)
    }
}

/// What a run of bits is *for*. The interface colours by role, so formats
/// share one visual vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// Magic numbers, lengths, flags, block headers.
    Framing,
    /// Descriptions of the entropy codes used by the data that follows.
    Table,
    Checksum,
    Literal,
    Copy,
    /// End-of-block codes.
    Marker,
    /// Bits that carry no information.
    Padding,
    /// Bits that could not be understood.
    Error,
}

pub type NodeId = u32;
pub type SegmentId = u32;

/// One structural part of the file. Nodes are stored in file order, parents
/// before their children, so the children of a node directly follow it.
#[derive(Clone, Debug)]
pub struct Node {
    pub label: &'static str,
    /// For repeated parts, the 1-based position in the file.
    pub ordinal: Option<u32>,
    /// A short qualifier, such as the block type or the name of a file.
    pub detail: Cow<'static, str>,
    pub role: Role,
    pub bits: BitRange,
    /// The part of the decompressed output this node produces.
    pub output: Range<u64>,
    pub depth: u8,
    /// One past the last descendant; `id + 1` for a leaf.
    pub subtree_end: NodeId,
    /// Present on leaves that produce output.
    pub segment: Option<SegmentId>,
    /// How many [`Field`]s the leaf holds; 0 if it is made of elements.
    pub field_count: u32,
    pub(crate) tag: Tag,
    /// Meaning depends on the tag.
    pub(crate) aux: u64,
}

/// Tells a format how to read the contents of its nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tag {
    Container,
    /// Bits without further structure.
    Opaque,
    GzipHeader,
    GzipTrailer,
    ZlibHeader,
    ZlibTrailer,
    DeflateBlockHeader,
    /// `aux` is the bit offset of the block header.
    DeflateSymbols,
    DeflateStored,
    SnappyChunkHeader,
    SnappyChecksum,
    SnappyPreamble,
    SnappyElements,
    /// Bytes stored as they are.
    SnappyStored,
    ZipLocal,
    ZipDescriptor,
    ZipCentral,
    ZipEnd64,
    ZipLocator64,
    ZipEnd,
}

impl Node {
    pub fn title(&self) -> String {
        let mut title = self.label.to_owned();
        if let Some(n) = self.ordinal {
            title.push_str(&format!(" {n}"));
        }
        if !self.detail.is_empty() {
            title.push_str(" · ");
            title.push_str(&self.detail);
        }
        title
    }
}

/// A named value stored in the file.
#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    pub value: String,
    pub bits: BitRange,
    pub role: Role,
}

impl Field {
    pub(crate) fn new(
        name: impl Into<String>,
        value: impl Into<String>,
        bits: BitRange,
        role: Role,
    ) -> Self {
        Self { name: name.into(), value: value.into(), bits, role }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementKind {
    /// One byte, stored as an entropy code.
    LiteralByte(u8),
    /// Bytes stored verbatim, starting at this byte offset in the file.
    LiteralRun { data: u64 },
    /// Repeats earlier output, starting `distance` bytes back.
    Copy { distance: u64 },
    /// Produces nothing; ends the segment.
    End,
}

/// One instruction to the decompressor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Element {
    pub kind: ElementKind,
    pub bits: BitRange,
    pub output_start: u64,
    pub output_len: u64,
}

impl Element {
    pub fn output_end(&self) -> u64 {
        self.output_start + self.output_len
    }

    pub fn role(&self) -> Role {
        match self.kind {
            ElementKind::LiteralByte(_) | ElementKind::LiteralRun { .. } => Role::Literal,
            ElementKind::Copy { .. } => Role::Copy,
            ElementKind::End => Role::Marker,
        }
    }
}

/// Identifies an [`Element`] within a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ElementRef {
    pub segment: SegmentId,
    pub index: u64,
}

/// Where the bits and output of a segment went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub literals: u64,
    pub literal_bits: u64,
    pub literal_output: u64,
    pub copies: u64,
    pub copy_bits: u64,
    pub copy_output: u64,
}

impl Stats {
    pub(crate) fn record(&mut self, element: &Element) {
        match element.role() {
            Role::Literal => {
                self.literals += 1;
                self.literal_bits += element.bits.len();
                self.literal_output += element.output_len;
            }
            Role::Copy => {
                self.copies += 1;
                self.copy_bits += element.bits.len();
                self.copy_output += element.output_len;
            }
            _ => {}
        }
    }

    pub fn add(&mut self, other: &Stats) {
        self.literals += other.literals;
        self.literal_bits += other.literal_bits;
        self.literal_output += other.literal_output;
        self.copies += other.copies;
        self.copy_bits += other.copy_bits;
        self.copy_output += other.copy_output;
    }
}

/// A run of elements decoded with one set of rules.
#[derive(Clone, Debug)]
pub struct Segment {
    pub node: NodeId,
    pub bits: BitRange,
    pub output: Range<u64>,
    pub element_count: u64,
    /// Copies cannot reach back past this output position.
    pub history_start: u64,
    pub stats: Stats,
    pub(crate) first_page: u32,
}

impl Segment {
    pub fn page_count(&self) -> u32 {
        self.element_count.div_ceil(PAGE_ELEMENTS) as u32
    }
}

/// Elements are decoded on demand in pages of this size.
pub const PAGE_ELEMENTS: u64 = 1024;

/// Where decoding of a page of elements starts.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PageStart {
    pub bit: u64,
    pub output: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Warning,
    Error,
}

/// Something wrong or surprising in the file.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub severity: Severity,
    pub bit: u64,
    pub message: String,
}

/// An entropy code, in the order the codes are assigned.
#[derive(Clone, Debug)]
pub struct CodeTable {
    pub name: &'static str,
    pub entries: Vec<CodeEntry>,
}

#[derive(Clone, Debug)]
pub struct CodeEntry {
    pub symbol: String,
    /// The code as it appears in the file, first bit first.
    pub code: String,
}
