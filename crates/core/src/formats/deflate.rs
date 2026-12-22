//! Deflate, RFC 1951.

use std::sync::LazyLock;

use super::sealed::Codec;
use super::{Format, Match, le_u16, show_byte};
use crate::bits::{BitReader, OutOfData};
use crate::checksum::Adler32;
use crate::document::{Builder, Snapshot, Stop};
use crate::huffman::{DecodeError, Huffman};
use crate::model::*;

const WINDOW: usize = 32 * 1024;

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] =
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DISTANCE_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DISTANCE_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
/// The order in which the lengths of the code length code are stored.
const CODE_LENGTH_ORDER: [usize; 19] =
    [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

struct Codes {
    literal: Huffman,
    distance: Huffman,
}

static FIXED: LazyLock<Codes> = LazyLock::new(|| {
    let lengths: Vec<u8> = (0..288)
        .map(|symbol| match symbol {
            0..144 => 8,
            144..256 => 9,
            256..280 => 7,
            _ => 8,
        })
        .collect();
    Codes {
        literal: Huffman::new(&lengths, false).expect("complete"),
        distance: Huffman::new(&[5; 32], false).expect("complete"),
    }
});

/// A value in a block header.
enum Part {
    Final(bool),
    Type(u32),
    Padding,
    Length(u16),
    LengthCheck(u16),
    LiteralCount(u32),
    DistanceCount(u32),
    CodeLengthCount(u32),
    /// Length of the code for a symbol of the code length code.
    CodeLengthLength {
        symbol: usize,
        length: u32,
    },
    /// `count` consecutive symbols from `first` have codes of this length.
    Lengths {
        first: usize,
        count: usize,
        length: u8,
    },
}

enum Block {
    Stored { len: usize },
    Fixed,
    Dynamic(Box<Codes>),
}

struct Header {
    is_final: bool,
    block: Block,
}

/// Reads a block header, reporting its parts in file order.
fn read_header(r: &mut BitReader, emit: &mut dyn FnMut(Part, BitRange)) -> Result<Header, Stop> {
    fn eof(r: &BitReader) -> impl Fn(OutOfData) -> Stop + use<> {
        let bit = r.pos();
        move |_| Stop::corrupt(bit, "The data ends inside a block header.")
    }
    let mut read = |r: &mut BitReader, count: u32, part: &dyn Fn(u32) -> Part| {
        let start = r.pos();
        let value = r.read(count).map_err(eof(r))?;
        emit(part(value), r.since(start));
        Ok::<u32, Stop>(value)
    };

    let is_final = read(r, 1, &|v| Part::Final(v == 1))? == 1;
    let type_at = r.pos();
    let block = match read(r, 2, &Part::Type)? {
        0 => {
            let padding = (r.pos().next_multiple_of(8) - r.pos()) as u32;
            if padding > 0 {
                read(r, padding, &|_| Part::Padding)?;
            }
            let len_at = r.pos();
            let len = read(r, 16, &|v| Part::Length(v as u16))?;
            let check = read(r, 16, &|v| Part::LengthCheck(v as u16))?;
            if len != check ^ 0xffff {
                return Err(Stop::corrupt(
                    len_at,
                    format!(
                        "Stored block length {len:#06x} does not match its complement {check:#06x}."
                    ),
                ));
            }
            Block::Stored { len: len as usize }
        }
        1 => Block::Fixed,
        2 => {
            let counts_at = r.pos();
            let literals = read(r, 5, &|v| Part::LiteralCount(v + 257))? as usize + 257;
            let distances = read(r, 5, &|v| Part::DistanceCount(v + 1))? as usize + 1;
            let code_lengths = read(r, 4, &|v| Part::CodeLengthCount(v + 4))? as usize + 4;
            if literals > 286 || distances > 30 {
                return Err(Stop::corrupt(
                    counts_at,
                    format!(
                        "Too many codes: {literals} literal/length (at most 286) and {distances} distance (at most 30)."
                    ),
                ));
            }

            let lengths_at = r.pos();
            let mut lengths = [0u8; 19];
            for &symbol in &CODE_LENGTH_ORDER[..code_lengths] {
                lengths[symbol] =
                    read(r, 3, &|length| Part::CodeLengthLength { symbol, length })? as u8;
            }
            let code_length_code = Huffman::new(&lengths, false).map_err(|e| {
                Stop::corrupt(lengths_at, format!("The code length code {}.", e.describe()))
            })?;

            let tables_at = r.pos();
            let mut lengths = [0u8; 286 + 30];
            let total = literals + distances;
            let mut next = 0;
            while next < total {
                let start = r.pos();
                let symbol = code_length_code.decode(r).map_err(|e| match e {
                    DecodeError::OutOfData => eof(r)(OutOfData),
                    DecodeError::InvalidCode => Stop::corrupt(start, "Invalid code length code."),
                })?;
                let (length, count) = match symbol {
                    16 => {
                        let Some(previous) = next.checked_sub(1) else {
                            return Err(Stop::corrupt(
                                start,
                                "Repeats a code length before the first one.",
                            ));
                        };
                        (lengths[previous], 3 + r.read(2).map_err(eof(r))? as usize)
                    }
                    17 => (0, 3 + r.read(3).map_err(eof(r))? as usize),
                    18 => (0, 11 + r.read(7).map_err(eof(r))? as usize),
                    length => (length as u8, 1),
                };
                if next + count > total {
                    return Err(Stop::corrupt(
                        start,
                        "Describes more code lengths than announced.",
                    ));
                }
                lengths[next..next + count].fill(length);
                emit(Part::Lengths { first: next, count, length }, r.since(start));
                next += count;
            }

            if lengths[256] == 0 {
                return Err(Stop::corrupt(tables_at, "The block has no end-of-block code."));
            }
            let build = |lengths: &[u8], name| {
                Huffman::new(lengths, true).map_err(|e| {
                    Stop::corrupt(tables_at, format!("The {name} code {}.", e.describe()))
                })
            };
            Block::Dynamic(Box::new(Codes {
                literal: build(&lengths[..literals], "literal/length")?,
                distance: build(&lengths[literals..total], "distance")?,
            }))
        }
        _ => return Err(Stop::corrupt(type_at, "Block type 3 is not valid.")),
    };
    Ok(Header { is_final, block })
}

/// Decodes the symbols of a block. `visit` returns false to stop early.
#[inline]
fn decode_symbols<E: From<Stop>>(
    r: &mut BitReader,
    codes: &Codes,
    mut output: u64,
    mut visit: impl FnMut(Element) -> Result<bool, E>,
) -> Result<(), E> {
    let fail = |bit, e| {
        E::from(match e {
            DecodeError::OutOfData => Stop::corrupt(bit, "The data ends inside a block."),
            DecodeError::InvalidCode => {
                Stop::corrupt(bit, "This code is not in the Huffman table.")
            }
        })
    };
    loop {
        let start = r.pos();
        let symbol = codes.literal.decode(r).map_err(|e| fail(start, e))?;
        let (kind, output_len) = match symbol {
            0..256 => (ElementKind::LiteralByte(symbol as u8), 1),
            256 => (ElementKind::End, 0),
            _ => {
                let out_of_data = |_| fail(start, DecodeError::OutOfData);
                let i = symbol as usize - 257;
                let Some(&extra) = LENGTH_EXTRA.get(i) else {
                    return Err(Stop::corrupt(
                        start,
                        format!("Length code {symbol} is not valid."),
                    )
                    .into());
                };
                let len = u32::from(LENGTH_BASE[i]) + r.read(extra.into()).map_err(out_of_data)?;
                let distance_at = r.pos();
                let symbol = codes.distance.decode(r).map_err(|e| fail(distance_at, e))? as usize;
                let Some(&extra) = DISTANCE_EXTRA.get(symbol) else {
                    return Err(Stop::corrupt(
                        distance_at,
                        format!("Distance code {symbol} is not valid."),
                    )
                    .into());
                };
                let distance =
                    u32::from(DISTANCE_BASE[symbol]) + r.read(extra.into()).map_err(out_of_data)?;
                (ElementKind::Copy { distance: distance.into() }, u64::from(len))
            }
        };
        let element = Element { kind, bits: r.since(start), output_start: output, output_len };
        output += output_len;
        if !visit(element)? || kind == ElementKind::End {
            return Ok(());
        }
    }
}

/// The checksum a container keeps of its decompressed data.
pub(super) enum Checksum {
    None,
    Crc32(crc32fast::Hasher),
    Adler32(Adler32),
}

impl Checksum {
    fn update(&mut self, data: &[u8]) {
        match self {
            Self::None => {}
            Self::Crc32(crc) => crc.update(data),
            Self::Adler32(adler) => adler.update(data),
        }
    }

    fn finish(self) -> Option<u32> {
        match self {
            Self::None => None,
            Self::Crc32(crc) => Some(crc.finalize()),
            Self::Adler32(adler) => Some(adler.finish()),
        }
    }
}

/// Recent output, needed to compute checksums and to take snapshots.
struct Window {
    bytes: Vec<u8>,
    /// How much of `bytes` is already in the checksum.
    hashed: usize,
    checksum: Checksum,
    /// False once data came from a dictionary that is not in the file.
    is_known: bool,
}

impl Window {
    const FLUSH: usize = 1024 * 1024;

    fn literal(&mut self, byte: u8) {
        self.bytes.push(byte);
    }

    fn copy(&mut self, distance: usize, len: usize) {
        let Some(start) = self.bytes.len().checked_sub(distance) else {
            self.is_known = false;
            self.bytes.resize(self.bytes.len() + len, 0);
            return;
        };
        if distance >= len {
            self.bytes.extend_from_within(start..start + len);
        } else {
            for i in start..start + len {
                self.bytes.push(self.bytes[i]);
            }
        }
    }

    /// Drops old bytes when enough have gathered. `end` is the output
    /// position after the last byte.
    fn flush(&mut self, end: u64, snapshots: &mut Snapshots) {
        if self.bytes.len() < Self::FLUSH + WINDOW {
            return;
        }
        self.checksum.update(&self.bytes[self.hashed..]);
        let old = self.bytes.len() - WINDOW;
        self.bytes.drain(..old);
        self.hashed = self.bytes.len();
        if self.is_known {
            snapshots.offer(end, &self.bytes);
        }
    }

    fn finish(mut self) -> Option<u32> {
        self.checksum.update(&self.bytes[self.hashed..]);
        self.checksum.finish().filter(|_| self.is_known)
    }
}

/// Keeps snapshots a minimum distance apart, widening it as they add up so
/// that files which expand enormously do not exhaust memory.
struct Snapshots {
    taken: Vec<Snapshot>,
    spacing: u64,
}

impl Snapshots {
    const MAX: usize = 4096;

    fn offer(&mut self, end: u64, bytes: &[u8]) {
        if self.taken.last().is_some_and(|last| end - last.end < self.spacing) {
            return;
        }
        if self.taken.len() >= Self::MAX {
            let mut keep = false;
            self.taken.retain(|_| {
                keep = !keep;
                keep
            });
            self.spacing = (self.spacing * 2).max(2 * Window::FLUSH as u64);
        }
        self.taken.push(Snapshot { end, bytes: bytes.into() });
    }
}

/// Describes a deflate stream starting at the current position, up to the
/// next byte boundary. Returns the position after it and the checksum of the
/// output, if it could be computed.
pub(super) fn parse_stream(
    b: &mut Builder,
    start: u64,
    checksum: Checksum,
    has_dictionary: bool,
) -> Result<(u64, Option<u32>), Stop> {
    let stream_start = b.output;
    let mut snapshots = Snapshots { taken: std::mem::take(&mut b.snapshots), spacing: 0 };
    // Copies cannot reach any further back into a dictionary.
    let dictionary = b.dictionary.filter(|_| has_dictionary).unwrap_or_default();
    let bytes = dictionary[dictionary.len().saturating_sub(WINDOW)..].to_vec();
    let mut window = Window { hashed: bytes.len(), bytes, checksum, is_known: true };
    let result = parse_blocks(b, start, stream_start, has_dictionary, &mut window, &mut snapshots);
    b.snapshots = snapshots.taken;
    Ok((result?, window.finish()))
}

fn parse_blocks(
    b: &mut Builder,
    start: u64,
    stream_start: u64,
    has_dictionary: bool,
    window: &mut Window,
    snapshots: &mut Snapshots,
) -> Result<u64, Stop> {
    let mut r = BitReader::new(b.data, start);
    let before = window.bytes.len() as u64;
    let is_unlimited = has_dictionary && b.dictionary.is_none();
    for ordinal in 1.. {
        let header_at = r.pos();
        let mut kind = 3;
        let mut parts = 0;
        let mut parts_end = header_at;
        let header = read_header(&mut r, &mut |part, bits| {
            if let Part::Type(value) = part {
                kind = value;
            }
            parts += 1;
            parts_end = bits.end;
        });
        let is_final =
            b.data.get((header_at / 8) as usize).is_some_and(|v| v >> (header_at % 8) & 1 == 1);
        let detail = match (kind, is_final) {
            (0, false) => "stored",
            (0, true) => "stored, final",
            (1, false) => "fixed Huffman",
            (1, true) => "fixed Huffman, final",
            (2, false) => "dynamic Huffman",
            (2, true) => "dynamic Huffman, final",
            _ => "",
        };
        b.open("Block", Some(ordinal), detail)?;
        let (label, role) = if kind == 2 {
            ("Header and code tables", Role::Table)
        } else {
            ("Header", Role::Framing)
        };
        // A damaged header still shows the parts that could be read.
        b.leaf(label, Tag::DeflateBlockHeader, role, parts_end, parts);
        let header = header?;

        let codes = match &header.block {
            Block::Stored { len } => {
                parse_stored(b, &mut r, *len, window)?;
                window.flush(b.output, snapshots);
                None
            }
            Block::Fixed => Some(&*FIXED),
            Block::Dynamic(codes) => Some(&**codes),
        };
        if let Some(codes) = codes {
            let output = b.output;
            b.segment("Symbols", Tag::DeflateSymbols, header_at, stream_start, |record| {
                decode_symbols(&mut r, codes, output, |element| {
                    match element.kind {
                        ElementKind::LiteralByte(byte) => window.literal(byte),
                        ElementKind::Copy { distance } => {
                            let available = element.output_start - stream_start + before;
                            if distance > available && !is_unlimited {
                                return Err(Stop::corrupt(
                                    element.bits.start,
                                    format!(
                                        "Copies from {distance} bytes back, but only {available} bytes are available."
                                    ),
                                ));
                            }
                            window.copy(distance as usize, element.output_len as usize);
                        }
                        _ => {}
                    }
                    record(element)?;
                    window.flush(element.output_end(), snapshots);
                    Ok(true)
                })
            })?;
        }
        b.close();
        if header.is_final {
            break;
        }
    }
    r.align_to_byte();
    b.leaf("Padding", Tag::Opaque, Role::Padding, r.pos(), 1);
    Ok(r.pos())
}

fn parse_stored(
    b: &mut Builder,
    r: &mut BitReader,
    len: usize,
    window: &mut Window,
) -> Result<(), Stop> {
    let start = (r.pos() / 8) as usize;
    let available = (b.data.len() - start).min(len);
    if available > 0 {
        let element = stored_element(start, available, b.output);
        // Nothing in this segment is a copy, so the history does not matter.
        let history = b.output;
        b.segment("Stored data", Tag::DeflateStored, 0, history, |record| record(element))?;
        window.bytes.extend_from_slice(&b.data[start..start + available]);
    }
    if available < len {
        return Err(Stop::corrupt(
            b.total_bits(),
            format!("The data ends inside a stored block: {available} of {len} bytes are present."),
        ));
    }
    r.skip(len as u32 * 8).expect("checked above");
    Ok(())
}

/// Adds bytes that a container stores as they are.
pub(super) fn stored(b: &mut Builder, start: usize, end: usize) -> Result<(), Stop> {
    let element = stored_element(start, end - start, b.output);
    b.segment("Stored data", Tag::DeflateStored, 0, b.output, |record| record(element))
}

fn stored_element(start: usize, len: usize, output: u64) -> Element {
    Element {
        kind: ElementKind::LiteralRun { data: start as u64 },
        bits: BitRange::bytes(start, start + len),
        output_start: output,
        output_len: len as u64,
    }
}

/// The codes of the block whose header is at `bit`.
fn codes_at(data: &[u8], bit: u64) -> Option<Box<Codes>> {
    match read_header(&mut BitReader::new(data, bit), &mut |_, _| {}).ok()?.block {
        Block::Dynamic(codes) => Some(codes),
        _ => None,
    }
}

pub(super) fn fields(data: &[u8], node: &Node) -> Vec<Field> {
    if node.tag != Tag::DeflateBlockHeader {
        return Vec::new();
    }
    // In a container, other data can follow a header that is cut off.
    let data = &data[..node.bits.end_byte() as usize];
    let mut fields = Vec::new();
    let mut literals = 0;
    // An error means the header is damaged; the parts before it are shown.
    let _ = read_header(&mut BitReader::new(data, node.bits.start), &mut |part, bits| {
        let (name, value, role) = match part {
            Part::Final(v) => {
                ("Final block".into(), if v { "yes" } else { "no" }.into(), Role::Framing)
            }
            Part::Type(v) => {
                let name = ["stored", "fixed Huffman", "dynamic Huffman", "invalid"][v as usize];
                ("Block type".into(), format!("{v} ({name})"), Role::Framing)
            }
            Part::Padding => ("Padding".into(), "up to the next byte".into(), Role::Padding),
            Part::Length(v) => ("Length".into(), format!("{v} bytes"), Role::Framing),
            Part::LengthCheck(v) => {
                ("Length complement".into(), format!("{v:#06x}"), Role::Checksum)
            }
            Part::LiteralCount(v) => {
                literals = v as usize;
                ("Literal/length codes".into(), v.to_string(), Role::Framing)
            }
            Part::DistanceCount(v) => ("Distance codes".into(), v.to_string(), Role::Framing),
            Part::CodeLengthCount(v) => ("Code length codes".into(), v.to_string(), Role::Framing),
            Part::CodeLengthLength { symbol, length } => {
                let meaning = match symbol {
                    16 => "repeat previous".into(),
                    17 => "3–10 zeros".into(),
                    18 => "11–138 zeros".into(),
                    n => format!("length {n}"),
                };
                (format!("Code length code: {meaning}"), code_length(length as u8), Role::Table)
            }
            Part::Lengths { first, count, length } => {
                let last = first + count - 1;
                (symbol_range(first, last, literals), code_length(length), Role::Table)
            }
        };
        fields.push(Field { name, value, bits, role });
    });
    fields
}

fn code_length(length: u8) -> String {
    match length {
        0 => "unused".into(),
        1 => "1 bit".into(),
        n => format!("{n} bits"),
    }
}

/// Names the symbols `first..=last` of the combined list of code lengths, in
/// which distance symbols follow the `literals` literal/length ones.
fn symbol_range(first: usize, last: usize, literals: usize) -> String {
    let name = |i: usize| {
        if i < literals {
            literal_symbol(i as u16)
        } else {
            format!("distance {}", distance_symbol((i - literals) as u16))
        }
    };
    if first == last { name(first) } else { format!("{} … {}", name(first), name(last)) }
}

fn literal_symbol(symbol: u16) -> String {
    match symbol {
        0..256 => show_byte(symbol as u8),
        256 => "end of block".into(),
        _ => match LENGTH_BASE.get(symbol as usize - 257) {
            Some(&base) => {
                let extra = LENGTH_EXTRA[symbol as usize - 257];
                format!("length {}", value_range(base.into(), extra))
            }
            None => format!("invalid length {symbol}"),
        },
    }
}

fn distance_symbol(symbol: u16) -> String {
    match DISTANCE_BASE.get(symbol as usize) {
        Some(&base) => value_range(base.into(), DISTANCE_EXTRA[symbol as usize]),
        None => format!("invalid {symbol}"),
    }
}

fn value_range(base: u32, extra: u8) -> String {
    if extra == 0 { base.to_string() } else { format!("{base}–{}", base + (1 << extra) - 1) }
}

pub(super) fn decode(
    data: &[u8],
    node: &Node,
    start: PageStart,
    visit: &mut dyn FnMut(Element) -> bool,
) {
    if node.tag == Tag::DeflateStored {
        let (first, end) = (node.bits.first_byte() as usize, node.bits.end_byte() as usize);
        visit(stored_element(first, end - first, start.output));
        return;
    }
    let dynamic = codes_at(data, node.aux);
    let codes = dynamic.as_deref().unwrap_or(&FIXED);
    let mut r = BitReader::new(data, start.bit);
    // Errors are past the last element, which was found when parsing.
    let _ = decode_symbols(&mut r, codes, start.output, |e| Ok::<_, Stop>(visit(e)));
}

pub(super) fn element_fields(data: &[u8], node: &Node, element: &Element) -> Vec<Field> {
    let whole =
        |name: &str, value: String| vec![Field::new(name, value, element.bits, element.role())];
    match element.kind {
        ElementKind::LiteralByte(byte) => whole("Literal", show_byte(byte)),
        ElementKind::LiteralRun { .. } => whole("Data", format!("{} bytes", element.output_len)),
        ElementKind::End => whole("End of block", String::new()),
        ElementKind::Copy { distance } => {
            let dynamic = codes_at(data, node.aux);
            let codes = dynamic.as_deref().unwrap_or(&FIXED);
            let mut r = BitReader::new(data, element.bits.start);
            let mut fields = Vec::new();
            let mut code = |table: &Huffman, name: &str, r: &mut BitReader| {
                let start = r.pos();
                let symbol = table.decode(r).unwrap_or_default();
                let shown =
                    if name == "Length" { literal_symbol(symbol) } else { distance_symbol(symbol) };
                let shown = shown.trim_start_matches("length ").to_owned();
                fields.push(Field::new(format!("{name} code"), shown, r.since(start), Role::Copy));
                let extra = if name == "Length" {
                    LENGTH_EXTRA.get((symbol as usize).wrapping_sub(257))
                } else {
                    DISTANCE_EXTRA.get(symbol as usize)
                };
                let extra = u32::from(extra.copied().unwrap_or(0));
                if extra > 0 {
                    let start = r.pos();
                    let value = r.read(extra).unwrap_or_default();
                    let total = if name == "Length" { element.output_len } else { distance };
                    let shown = format!("+{value} = {total}");
                    fields.push(Field::new(
                        format!("{name} extra bits"),
                        shown,
                        r.since(start),
                        Role::Copy,
                    ));
                }
            };
            code(&codes.literal, "Length", &mut r);
            code(&codes.distance, "Distance", &mut r);
            fields
        }
    }
}

pub(super) fn code_tables(data: &[u8], node: &Node) -> Vec<CodeTable> {
    let (header, data) = match node.tag {
        Tag::DeflateBlockHeader => (node.bits.start, &data[..node.bits.end_byte() as usize]),
        Tag::DeflateSymbols => (node.aux, data),
        _ => return Vec::new(),
    };
    let block = match read_header(&mut BitReader::new(data, header), &mut |_, _| {}) {
        Ok(header) => header.block,
        Err(_) => return Vec::new(),
    };
    let codes = match &block {
        Block::Stored { .. } => return Vec::new(),
        Block::Fixed => &*FIXED,
        Block::Dynamic(codes) => codes,
    };
    let table = |name, huffman: &Huffman, symbol: fn(u16) -> String| CodeTable {
        name,
        entries: huffman
            .codes()
            .into_iter()
            .map(|(s, code, len)| CodeEntry {
                symbol: symbol(s),
                code: format!("{code:0len$b}", len = len as usize),
            })
            .collect(),
    };
    vec![
        table("Literal/length code", &codes.literal, literal_symbol),
        table("Distance code", &codes.distance, distance_symbol),
    ]
}

/// Adds whatever follows the compressed data.
pub(super) fn trailing(b: &mut Builder, from: u64) {
    let end = b.total_bits();
    if from == end {
        return;
    }
    let rest = &b.data[(from / 8) as usize..];
    if rest.iter().all(|&byte| byte == 0) {
        b.leaf("Zero padding", Tag::Opaque, Role::Padding, end, 1);
    } else {
        b.diagnose(
            Severity::Warning,
            from,
            format!("{} bytes follow the end of the compressed data.", rest.len()),
        );
        b.leaf("Trailing data", Tag::Opaque, Role::Error, end, 1);
    }
}

/// Deflate without a container.
pub struct RawDeflate;

impl Format for RawDeflate {
    fn id(&self) -> &'static str {
        "deflate"
    }

    fn name(&self) -> &'static str {
        "Raw deflate"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["deflate", "df"]
    }
}

impl Codec for RawDeflate {
    fn recognize(&self, data: &[u8]) -> Match {
        let plausible = match data[0] >> 1 & 3 {
            0 => data.len() >= 5 && le_u16(data, 1) == !le_u16(data, 3),
            3 => false,
            _ => true,
        };
        if plausible { Match::Possible } else { Match::No }
    }

    fn parse(&self, b: &mut Builder) -> Result<(), Stop> {
        let (end, _) = parse_stream(b, 0, Checksum::None, false)?;
        trailing(b, end);
        Ok(())
    }

    fn fields(&self, data: &[u8], node: &Node) -> Vec<Field> {
        fields(data, node)
    }

    fn decode(
        &self,
        data: &[u8],
        node: &Node,
        start: PageStart,
        visit: &mut dyn FnMut(Element) -> bool,
    ) {
        decode(data, node, start, visit);
    }

    fn element_fields(&self, data: &[u8], node: &Node, element: &Element) -> Vec<Field> {
        element_fields(data, node, element)
    }

    fn code_tables(&self, data: &[u8], node: &Node) -> Vec<CodeTable> {
        code_tables(data, node)
    }
}
