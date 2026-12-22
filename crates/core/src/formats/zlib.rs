//! Zlib, RFC 1950.

use super::deflate::{self, Checksum};
use super::sealed::Codec;
use super::{ByteFields, Format, Match};
use crate::checksum::Adler32;
use crate::document::{Builder, Stop};
use crate::model::*;

const HAS_DICTIONARY: u8 = 0x20;

pub struct Zlib;

fn be_u32(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

impl Format for Zlib {
    fn id(&self) -> &'static str {
        "zlib"
    }

    fn name(&self) -> &'static str {
        "Zlib"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["zlib", "zz", "z"]
    }
}

impl Codec for Zlib {
    fn recognize(&self, data: &[u8]) -> Match {
        match *data {
            [cmf, flags, ..]
                if cmf & 15 == 8
                    && cmf >> 4 <= 7
                    && u16::from_be_bytes([cmf, flags]).is_multiple_of(31) =>
            {
                Match::Possible
            }
            _ => Match::No,
        }
    }

    fn parse(&self, b: &mut Builder) -> Result<(), Stop> {
        let eof = |b: &Builder, what: &str| {
            Stop::corrupt(b.total_bits(), format!("The file ends inside the zlib {what}."))
        };
        b.open("Zlib stream", None, "")?;
        let &[cmf, flags, ..] = b.data else { return Err(eof(b, "header")) };
        if cmf & 15 != 8 {
            let message = format!("Compression method {} is not deflate (8).", cmf & 15);
            return Err(Stop::corrupt(0, message));
        }
        let has_dictionary = flags & HAS_DICTIONARY != 0;
        let header_len = if has_dictionary { 6 } else { 2 };
        if b.data.len() < header_len {
            return Err(eof(b, "header"));
        }
        // Each of the first two bytes holds several values.
        let count = if has_dictionary { 6 } else { 5 };
        b.leaf("Header", Tag::ZlibHeader, Role::Framing, header_len as u64 * 8, count);
        if cmf >> 4 > 7 {
            b.diagnose(Severity::Error, 4, "The window is larger than the 32 KiB zlib allows.");
        }
        if !u16::from_be_bytes([cmf, flags]).is_multiple_of(31) {
            b.diagnose(Severity::Error, 8, "The zlib header check does not add up.");
        }

        let adler = Checksum::Adler32(Adler32::new());
        let (end, adler) = deflate::parse_stream(b, header_len as u64 * 8, adler, has_dictionary)?;
        let trailer = (end / 8) as usize;
        if b.data.len() < trailer + 4 {
            return Err(eof(b, "checksum"));
        }
        b.leaf("Trailer", Tag::ZlibTrailer, Role::Checksum, end + 32, 1);
        let stored = be_u32(b.data, trailer);
        if let Some(computed) = adler.filter(|&adler| adler != stored) {
            b.diagnose(
                Severity::Error,
                end,
                format!("Adler-32 is {stored:#010x}, but the data has {computed:#010x}."),
            );
        }
        b.close();
        deflate::trailing(b, end + 32);
        Ok(())
    }

    fn fields(&self, data: &[u8], node: &Node) -> Vec<Field> {
        let start = node.bits.first_byte() as usize;
        match node.tag {
            Tag::ZlibHeader => {
                let (cmf, flags) = (data[0], data[1]);
                let bits = |from, to| BitRange::new(from, to);
                let level = ["fastest", "fast", "default", "best"][(flags >> 6) as usize];
                let window = 1u32 << (cmf >> 4) << 8;
                let yes_no = if flags & HAS_DICTIONARY != 0 { "yes" } else { "no" };
                let f = Role::Framing;
                let mut fields = vec![
                    Field::new("Compression method", "8 (deflate)", bits(0, 4), f),
                    Field::new("Window size", format!("{window} bytes"), bits(4, 8), f),
                    Field::new(
                        "Header check",
                        (flags & 31).to_string(),
                        bits(8, 13),
                        Role::Checksum,
                    ),
                    Field::new("Preset dictionary", yes_no, bits(13, 14), f),
                    Field::new("Compression level", level, bits(14, 16), f),
                ];
                if flags & HAS_DICTIONARY != 0 {
                    let id = format!("{:#010x}", be_u32(data, 2));
                    fields.push(Field::new(
                        "Dictionary Adler-32",
                        id,
                        bits(16, 48),
                        Role::Checksum,
                    ));
                }
                fields
            }
            Tag::ZlibTrailer => {
                let mut f = ByteFields::new(start);
                f.add("Adler-32", 4, Role::Checksum, format!("{:#010x}", be_u32(data, start)));
                f.fields
            }
            _ => deflate::fields(data, node),
        }
    }

    fn decode(
        &self,
        data: &[u8],
        node: &Node,
        start: PageStart,
        visit: &mut dyn FnMut(Element) -> bool,
    ) {
        deflate::decode(data, node, start, visit);
    }

    fn element_fields(&self, data: &[u8], node: &Node, element: &Element) -> Vec<Field> {
        deflate::element_fields(data, node, element)
    }

    fn dictionary_id(&self, data: &[u8]) -> Option<u32> {
        let has_dictionary = data.len() >= 6 && data[1] & HAS_DICTIONARY != 0;
        has_dictionary.then(|| be_u32(data, 2))
    }

    fn code_tables(&self, data: &[u8], node: &Node) -> Vec<CodeTable> {
        deflate::code_tables(data, node)
    }
}
