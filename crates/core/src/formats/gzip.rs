//! Gzip, RFC 1952.

use super::deflate::{self, Checksum};
use super::sealed::Codec;
use super::{ByteFields, Format, Match, le_u16, le_u32};
use crate::document::{Builder, Stop};
use crate::model::*;

const MAGIC: [u8; 2] = [0x1f, 0x8b];
const FIXED_LEN: usize = 10;

const HAS_CRC: u8 = 2;
const HAS_EXTRA: u8 = 4;
const HAS_NAME: u8 = 8;
const HAS_COMMENT: u8 = 16;
const RESERVED: u8 = 0xe0;

pub struct Gzip;

/// Byte lengths of the optional parts of a header, in file order.
#[derive(Default)]
struct Optional {
    /// Without the length field.
    extra: Option<usize>,
    /// Including the terminating zero.
    name: Option<usize>,
    comment: Option<usize>,
    has_crc: bool,
}

/// Returns the optional parts and the position after the header.
fn read_header(data: &[u8], start: usize) -> Result<(Optional, usize), Stop> {
    let eof = || Stop::corrupt(data.len() as u64 * 8, "The file ends inside a gzip header.");
    let fixed = data.get(start..start + FIXED_LEN).ok_or_else(eof)?;
    if fixed[2] != 8 {
        let message = format!("Compression method {} is not deflate (8).", fixed[2]);
        return Err(Stop::corrupt((start as u64 + 2) * 8, message));
    }
    let flags = fixed[3];
    let mut pos = start + FIXED_LEN;
    let mut optional = Optional::default();
    if flags & HAS_EXTRA != 0 {
        data.get(pos..pos + 2).ok_or_else(eof)?;
        let len = le_u16(data, pos) as usize;
        optional.extra = Some(len);
        pos += 2 + len;
    }
    let text = |pos: &mut usize| {
        let rest = data.get(*pos..).ok_or_else(eof)?;
        let len = rest.iter().position(|&byte| byte == 0).ok_or_else(eof)? + 1;
        *pos += len;
        Ok::<_, Stop>(len)
    };
    if flags & HAS_NAME != 0 {
        optional.name = Some(text(&mut pos)?);
    }
    if flags & HAS_COMMENT != 0 {
        optional.comment = Some(text(&mut pos)?);
    }
    if flags & HAS_CRC != 0 {
        optional.has_crc = true;
        pos += 2;
    }
    if pos > data.len() { Err(eof()) } else { Ok((optional, pos)) }
}

/// Gzip text is Latin-1.
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect::<String>().escape_debug().to_string()
}

fn operating_system(id: u8) -> &'static str {
    match id {
        0 => "FAT (DOS, Windows)",
        3 => "Unix",
        7 => "Macintosh",
        10 => "NTFS",
        11 => "NTFS (Windows)",
        19 => "Darwin",
        255 => "unknown",
        _ => "other",
    }
}

fn header_fields(data: &[u8], start: usize) -> Vec<Field> {
    let Ok((optional, _)) = read_header(data, start) else { return Vec::new() };
    let h = &data[start..start + FIXED_LEN];
    let mut f = ByteFields::new(start);
    f.add("Magic number", 2, Role::Framing, "1f 8b");
    f.add("Compression method", 1, Role::Framing, "8 (deflate)");
    let names = [
        (1, "text"),
        (HAS_CRC, "header CRC"),
        (HAS_EXTRA, "extra"),
        (HAS_NAME, "name"),
        (HAS_COMMENT, "comment"),
        (RESERVED, "reserved"),
    ];
    let set: Vec<_> = names.iter().filter(|(bit, _)| h[3] & bit != 0).map(|(_, n)| *n).collect();
    let set = if set.is_empty() { "none".into() } else { set.join(", ") };
    f.add("Flags", 1, Role::Framing, format!("{:#04x} ({set})", h[3]));
    let time = le_u32(h, 4);
    let time = if time == 0 { "not set".into() } else { utc(time) };
    f.add("Modification time", 4, Role::Framing, time);
    let level = match h[8] {
        2 => "2 (best compression)".into(),
        4 => "4 (fastest)".into(),
        other => other.to_string(),
    };
    f.add("Extra flags", 1, Role::Framing, level);
    f.add("Operating system", 1, Role::Framing, format!("{} ({})", h[9], operating_system(h[9])));
    if let Some(len) = optional.extra {
        f.add("Extra length", 2, Role::Framing, format!("{len} bytes"));
        if len > 0 {
            f.add("Extra data", len, Role::Framing, format!("{len} bytes"));
        }
    }
    if let Some(len) = optional.name {
        let text = latin1(&data[f.pos..f.pos + len - 1]);
        f.add("File name", len, Role::Framing, text);
    }
    if let Some(len) = optional.comment {
        let text = latin1(&data[f.pos..f.pos + len - 1]);
        f.add("Comment", len, Role::Framing, text);
    }
    if optional.has_crc {
        let crc = le_u16(data, f.pos);
        f.add("Header CRC-16", 2, Role::Checksum, format!("{crc:#06x}"));
    }
    f.fields
}

/// Formats a Unix timestamp without depending on a date library.
pub(super) fn utc(seconds: u32) -> String {
    let (days, time) = (seconds / 86400, seconds % 86400);
    // From Howard Hinnant's "chrono-compatible low-level date algorithms".
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u32::from(month <= 2);
    let (hour, minute, second) = (time / 3600, time / 60 % 60, time % 60);
    format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

impl Format for Gzip {
    fn id(&self) -> &'static str {
        "gzip"
    }

    fn name(&self) -> &'static str {
        "Gzip"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["gz", "tgz", "svgz", "gzip"]
    }
}

impl Codec for Gzip {
    fn recognize(&self, data: &[u8]) -> Match {
        if data.starts_with(&MAGIC) { Match::Certain } else { Match::No }
    }

    fn parse(&self, b: &mut Builder) -> Result<(), Stop> {
        let mut start = 0;
        for ordinal in 1.. {
            if !b.data[start..].starts_with(&MAGIC) {
                if ordinal == 1 {
                    return Err(Stop::corrupt(0, "The file does not start with 1f 8b."));
                }
                deflate::trailing(b, start as u64 * 8);
                break;
            }
            b.open("Gzip member", Some(ordinal), "")?;
            let output_start = b.output;
            let (optional, header_end) = read_header(b.data, start)?;
            let count = 6
                + optional.extra.map_or(0, |len| 1 + u32::from(len > 0))
                + u32::from(optional.name.is_some())
                + u32::from(optional.comment.is_some())
                + u32::from(optional.has_crc);
            b.leaf("Header", Tag::GzipHeader, Role::Framing, header_end as u64 * 8, count);
            if b.data[start + 3] & RESERVED != 0 {
                b.diagnose(
                    Severity::Error,
                    (start as u64 + 3) * 8,
                    "Reserved gzip flags are set; decompressors reject this.",
                );
            }
            if optional.has_crc {
                let stored = le_u16(b.data, header_end - 2);
                let computed = crc32fast::hash(&b.data[start..header_end - 2]) as u16;
                if stored != computed {
                    b.diagnose(
                        Severity::Error,
                        (header_end as u64 - 2) * 8,
                        format!("Header CRC is {stored:#06x}, but the header has {computed:#06x}."),
                    );
                }
            }

            let crc = Checksum::Crc32(crc32fast::Hasher::new());
            let (end, crc) = deflate::parse_stream(b, header_end as u64 * 8, crc, false)?;
            let trailer = (end / 8) as usize;
            if b.data.len() < trailer + 8 {
                return Err(Stop::corrupt(
                    b.total_bits(),
                    "The file ends inside the gzip trailer.",
                ));
            }
            b.leaf("Trailer", Tag::GzipTrailer, Role::Checksum, end + 64, 2);
            let stored = le_u32(b.data, trailer);
            if let Some(computed) = crc.filter(|&crc| crc != stored) {
                b.diagnose(
                    Severity::Error,
                    end,
                    format!("CRC-32 is {stored:#010x}, but the data has {computed:#010x}."),
                );
            }
            let stored = le_u32(b.data, trailer + 4);
            let actual = b.output - output_start;
            if stored != actual as u32 {
                b.diagnose(
                    Severity::Error,
                    end + 32,
                    format!(
                        "Uncompressed size is given as {stored}, but the data has {actual} bytes."
                    ),
                );
            }
            b.close();
            start = trailer + 8;
            if start == b.data.len() {
                break;
            }
        }
        Ok(())
    }

    fn fields(&self, data: &[u8], node: &Node) -> Vec<Field> {
        let start = node.bits.first_byte() as usize;
        match node.tag {
            Tag::GzipHeader => header_fields(data, start),
            Tag::GzipTrailer => {
                let mut f = ByteFields::new(start);
                f.add("CRC-32", 4, Role::Checksum, format!("{:#010x}", le_u32(data, start)));
                let size = le_u32(data, start + 4);
                f.add("Uncompressed size", 4, Role::Framing, format!("{size} bytes (modulo 2^32)"));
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

    fn code_tables(&self, data: &[u8], node: &Node) -> Vec<CodeTable> {
        deflate::code_tables(data, node)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn formats_time() {
        assert_eq!(super::utc(1_000_000_000), "2001-09-09 01:46:40 UTC");
        assert_eq!(super::utc(951_782_400), "2000-02-29 00:00:00 UTC");
        assert_eq!(super::utc(u32::MAX), "2106-02-07 06:28:15 UTC");
    }
}
