//! Snappy, as described by `format_description.txt` and
//! `framing_format.txt` in google/snappy.

use super::sealed::Codec;
use super::{ByteFields, Format, Match, le_u16, le_u32};
use crate::checksum::masked_crc32c;
use crate::document::{Builder, Stop};
use crate::model::*;

/// A stream identifier chunk, which starts every framed file.
const STREAM_START: [u8; 10] = *b"\xff\x06\x00\x00sNaPpY";
/// The most a chunk may hold when decompressed.
const MAX_CHUNK_OUTPUT: usize = 65536;

/// Snappy blocks without framing, as embedded in many other formats.
pub struct RawSnappy;

/// The framing format, usually `.sz`.
pub struct FramedSnappy;

/// Reads the decompressed length. Returns it and the position after it.
fn read_preamble(data: &[u8], start: usize, end: usize) -> Result<(u32, usize), Stop> {
    let mut value = 0u64;
    for (i, &byte) in data[start..end].iter().take(5).enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return match u32::try_from(value) {
                Ok(value) => Ok((value, start + i + 1)),
                Err(_) => Err(Stop::corrupt(
                    start as u64 * 8,
                    "The uncompressed length does not fit in 32 bits.",
                )),
            };
        }
    }
    Err(Stop::corrupt(start as u64 * 8, "The uncompressed length has no end."))
}

/// Reads the element at `pos`, which must be before `end`.
fn read_element(data: &[u8], pos: usize, end: usize, output: u64) -> Result<Element, Stop> {
    let bit = pos as u64 * 8;
    let truncated = || Stop::corrupt(bit, "The data ends inside an element.");
    let tag = data[pos];
    let operand = |len: usize| data[pos + 1..end].get(..len).ok_or_else(truncated);
    let (kind, len, size) = match tag & 3 {
        0 => {
            let (len, header) = match tag >> 2 {
                short @ 0..60 => (u64::from(short) + 1, 1),
                long => {
                    let bytes = operand(long as usize - 59)?;
                    let len = bytes.iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b));
                    (len + 1, 1 + bytes.len())
                }
            };
            let data_at = pos + header;
            if len > (end - data_at) as u64 {
                return Err(Stop::corrupt(
                    bit,
                    format!("A literal of {len} bytes does not fit in the {} left.", end - data_at),
                ));
            }
            (ElementKind::LiteralRun { data: data_at as u64 }, len, header + len as usize)
        }
        1 => {
            let distance = u64::from(tag >> 5) << 8 | u64::from(operand(1)?[0]);
            (ElementKind::Copy { distance }, u64::from(tag >> 2 & 7) + 4, 2)
        }
        2 => {
            let distance = le_u16(operand(2)?, 0).into();
            (ElementKind::Copy { distance }, u64::from(tag >> 2) + 1, 3)
        }
        _ => {
            let distance = le_u32(operand(4)?, 0).into();
            (ElementKind::Copy { distance }, u64::from(tag >> 2) + 1, 5)
        }
    };
    Ok(Element {
        kind,
        bits: BitRange::bytes(pos, pos + size),
        output_start: output,
        output_len: len,
    })
}

/// Describes a Snappy block that takes up `start..end`.
fn parse_block(b: &mut Builder, start: usize, end: usize, limit: usize) -> Result<(), Stop> {
    let data = b.data;
    let (expected, mut pos) = read_preamble(data, start, end)?;
    b.leaf("Uncompressed length", Tag::SnappyPreamble, Role::Framing, pos as u64 * 8, 1);
    if expected as usize > limit {
        return Err(Stop::corrupt(
            start as u64 * 8,
            format!("A chunk may hold at most {limit} bytes, but this one claims {expected}."),
        ));
    }
    let block_start = b.output;
    let mut output = block_start;
    b.segment("Elements", Tag::SnappyElements, 0, block_start, |record| {
        while pos < end {
            let element = read_element(data, pos, end, output)?;
            let produced = output - block_start;
            if let ElementKind::Copy { distance } = element.kind
                && (distance == 0 || distance > produced)
            {
                return Err(Stop::corrupt(
                    element.bits.start,
                    format!("Copies from {distance} bytes back, with {produced} bytes produced."),
                ));
            }
            if produced + element.output_len > expected.into() {
                return Err(Stop::corrupt(
                    element.bits.start,
                    format!("Produces more than the {expected} bytes announced."),
                ));
            }
            record(element)?;
            output = element.output_end();
            pos = element.bits.end_byte() as usize;
        }
        Ok(())
    })?;
    let produced = output - block_start;
    if produced < expected.into() {
        b.diagnose(
            Severity::Error,
            end as u64 * 8,
            format!("Only {produced} of the {expected} bytes announced are present."),
        );
    }
    Ok(())
}

/// Decompresses a block that parsed without errors. Chunks are at most 64 KiB.
fn decompress(data: &[u8], start: usize, end: usize) -> Result<Vec<u8>, Stop> {
    let (len, mut pos) = read_preamble(data, start, end)?;
    let mut out = Vec::with_capacity(len as usize);
    while pos < end {
        let element = read_element(data, pos, end, out.len() as u64)?;
        match element.kind {
            ElementKind::Copy { distance } => {
                let from = out.len() - distance as usize;
                for i in from..from + element.output_len as usize {
                    out.push(out[i]);
                }
            }
            ElementKind::LiteralRun { data: at } => {
                out.extend_from_slice(&data[at as usize..][..element.output_len as usize]);
            }
            _ => unreachable!("not produced by Snappy"),
        }
        pos = element.bits.end_byte() as usize;
    }
    Ok(out)
}

fn chunk_name(id: u8) -> &'static str {
    match id {
        0x00 => "Compressed chunk",
        0x01 => "Uncompressed chunk",
        0x02..=0x7f => "Unknown required chunk",
        0x80..=0xfd => "Skippable chunk",
        0xfe => "Padding chunk",
        0xff => "Stream identifier",
    }
}

/// Describes the contents of a chunk, after its four-byte header.
fn parse_chunk(b: &mut Builder, id: u8, start: usize, end: usize) -> Result<(), Stop> {
    let data = b.data;
    let start_bit = start as u64 * 8;
    match id {
        0x00 | 0x01 => {
            if end - start < 4 {
                return Err(Stop::corrupt(start_bit, "The chunk is too short for its checksum."));
            }
            let body = start + 4;
            b.leaf("Checksum", Tag::SnappyChecksum, Role::Checksum, body as u64 * 8, 1);
            let errors = b.error_count();
            let computed = if id == 0 {
                parse_block(b, body, end, MAX_CHUNK_OUTPUT)?;
                (b.error_count() == errors)
                    .then(|| decompress(data, body, end))
                    .transpose()?
                    .map(|out| masked_crc32c(&out))
            } else {
                if end - body > MAX_CHUNK_OUTPUT {
                    let message = format!("A chunk may hold at most {MAX_CHUNK_OUTPUT} bytes.");
                    b.diagnose(Severity::Error, start_bit, message);
                }
                let element = stored_element(body, end, b.output);
                if end > body {
                    let history = b.output;
                    b.segment("Stored data", Tag::SnappyStored, 0, history, |record| {
                        record(element)
                    })?;
                }
                Some(masked_crc32c(&data[body..end]))
            };
            let stored = le_u32(data, start);
            if let Some(computed) = computed.filter(|&crc| crc != stored) {
                b.diagnose(
                    Severity::Error,
                    start_bit,
                    format!("Masked CRC-32C is {stored:#010x}, but the data has {computed:#010x}."),
                );
            }
        }
        0x02..=0x7f => {
            b.diagnose(
                Severity::Error,
                start_bit - 32,
                format!("Chunk type {id:#04x} is not defined, and decompressors must reject it."),
            );
            b.leaf("Data", Tag::Opaque, Role::Error, end as u64 * 8, 1);
        }
        0x80..=0xfe => {
            b.leaf("Data", Tag::Opaque, Role::Padding, end as u64 * 8, 1);
        }
        0xff => {
            if data[start..end] != STREAM_START[4..] {
                b.diagnose(Severity::Error, start_bit, "The stream identifier is not \"sNaPpY\".");
            }
            b.leaf("Identifier", Tag::Opaque, Role::Framing, end as u64 * 8, 1);
        }
    }
    Ok(())
}

fn stored_element(start: usize, end: usize, output: u64) -> Element {
    Element {
        kind: ElementKind::LiteralRun { data: start as u64 },
        bits: BitRange::bytes(start, end),
        output_start: output,
        output_len: (end - start) as u64,
    }
}

fn fields(data: &[u8], node: &Node) -> Vec<Field> {
    let (start, end) = (node.bits.first_byte() as usize, node.bits.end_byte() as usize);
    let mut f = ByteFields::new(start);
    match node.tag {
        Tag::SnappyChunkHeader => {
            let id = data[start];
            f.add("Chunk type", 1, Role::Framing, format!("{id:#04x} ({})", chunk_name(id)));
            let len = le_u32(data, start) >> 8;
            f.add("Chunk length", 3, Role::Framing, format!("{len} bytes"));
        }
        Tag::SnappyChecksum => {
            let crc = format!("{:#010x}", le_u32(data, start));
            f.add("Masked CRC-32C", 4, Role::Checksum, crc);
        }
        Tag::SnappyPreamble => {
            let len = read_preamble(data, start, end).map_or(0, |(len, _)| len);
            f.add("Uncompressed length", end - start, Role::Framing, format!("{len} bytes"));
        }
        _ => {}
    }
    f.fields
}

fn decode(data: &[u8], node: &Node, start: PageStart, visit: &mut dyn FnMut(Element) -> bool) {
    let end = node.bits.end_byte() as usize;
    if node.tag == Tag::SnappyStored {
        visit(stored_element(node.bits.first_byte() as usize, end, start.output));
        return;
    }
    let mut pos = (start.bit / 8) as usize;
    let mut output = start.output;
    while pos < end {
        // The node only covers elements that could be read.
        let Ok(element) = read_element(data, pos, end, output) else { return };
        if !visit(element) {
            return;
        }
        pos = element.bits.end_byte() as usize;
        output = element.output_end();
    }
}

fn element_fields(data: &[u8], node: &Node, element: &Element) -> Vec<Field> {
    let role = element.role();
    let whole =
        |name| vec![Field::new(name, format!("{} bytes", element.output_len), element.bits, role)];
    if node.tag == Tag::SnappyStored {
        return whole("Data");
    }
    let start = element.bits.start;
    let bits = |from: u64, to: u64| BitRange::new(start + from, start + to);
    let kind = |name: &str| Field::new("Element type", name, bits(0, 2), role);
    let distance = |distance: u64| format!("{distance} back");
    match element.kind {
        ElementKind::LiteralRun { data: at } => {
            let mut fields = vec![kind("0 (literal)")];
            let header = at * 8 - start;
            let len = format!("{} bytes", element.output_len);
            if header == 8 {
                fields.push(Field::new("Length", len, bits(2, 8), role));
            } else {
                let size = format!("in the next {} bytes", header / 8 - 1);
                fields.push(Field::new("Length", size, bits(2, 8), role));
                fields.push(Field::new("Length", len, bits(8, header), role));
            }
            let data = BitRange::new(at * 8, element.bits.end);
            fields.push(Field::new("Data", format!("{} bytes", element.output_len), data, role));
            fields
        }
        ElementKind::Copy { distance: d } => {
            let len = format!("{} bytes", element.output_len);
            if data[element.bits.first_byte() as usize] & 3 == 1 {
                vec![
                    kind("1 (copy, 11-bit distance)"),
                    Field::new("Length", len, bits(2, 5), role),
                    Field::new("Distance, high bits", (d >> 8).to_string(), bits(5, 8), role),
                    Field::new("Distance", distance(d), bits(8, 16), role),
                ]
            } else {
                let size = element.bits.len();
                let name = if size == 24 {
                    "2 (copy, 16-bit distance)"
                } else {
                    "3 (copy, 32-bit distance)"
                };
                vec![
                    kind(name),
                    Field::new("Length", len, bits(2, 8), role),
                    Field::new("Distance", distance(d), bits(8, size), role),
                ]
            }
        }
        _ => Vec::new(),
    }
}

impl Format for FramedSnappy {
    fn id(&self) -> &'static str {
        "snappy-framed"
    }

    fn name(&self) -> &'static str {
        "Snappy (framed)"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["sz"]
    }
}

impl Codec for FramedSnappy {
    fn recognize(&self, data: &[u8]) -> Match {
        if data.starts_with(&STREAM_START) { Match::Certain } else { Match::No }
    }

    fn parse(&self, b: &mut Builder) -> Result<(), Stop> {
        if !b.data.starts_with(&STREAM_START) {
            b.diagnose(Severity::Error, 0, "The file does not start with a stream identifier.");
        }
        let mut start = 0;
        let mut ordinal = 1;
        while start < b.data.len() {
            b.open(chunk_name(b.data[start]), Some(ordinal), "")?;
            let id = b.data[start];
            let body = start + 4;
            if body > b.data.len() {
                return Err(Stop::corrupt(b.total_bits(), "The file ends inside a chunk header."));
            }
            b.leaf("Header", Tag::SnappyChunkHeader, Role::Framing, body as u64 * 8, 2);
            let len = (le_u32(b.data, start) >> 8) as usize;
            let end = body + len;
            if end > b.data.len() {
                let message = format!(
                    "The file ends inside a chunk: {} of {len} bytes are present.",
                    b.data.len() - body
                );
                return Err(Stop::corrupt(b.total_bits(), message));
            }
            match parse_chunk(b, id, body, end) {
                // Chunks are independent, so continue with the next one.
                Err(Stop::Corrupt { bit, message }) => {
                    b.diagnose(Severity::Error, bit, message);
                    b.leaf("Unparsed data", Tag::Opaque, Role::Error, end as u64 * 8, 1);
                }
                other => other?,
            }
            b.close();
            start = end;
            ordinal += 1;
        }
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
}

impl Format for RawSnappy {
    fn id(&self) -> &'static str {
        "snappy"
    }

    fn name(&self) -> &'static str {
        "Snappy (raw)"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["snappy", "snap"]
    }
}

impl Codec for RawSnappy {
    fn recognize(&self, data: &[u8]) -> Match {
        match read_preamble(data, 0, data.len()) {
            // The first element cannot be a copy.
            Ok((len, pos)) if len > 0 && data.get(pos).is_some_and(|tag| tag & 3 == 0) => {
                Match::Possible
            }
            _ => Match::No,
        }
    }

    fn parse(&self, b: &mut Builder) -> Result<(), Stop> {
        b.open("Snappy block", None, "")?;
        parse_block(b, 0, b.data.len(), usize::MAX)?;
        b.close();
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
}
