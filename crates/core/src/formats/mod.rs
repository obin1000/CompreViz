//! One module per format. To add a format, implement [`Format`] and list it
//! in [`FORMATS`]; the interface needs no changes.

mod deflate;
mod gzip;
mod snappy;
mod zip;
mod zlib;

use crate::BitRange;
use crate::document::{Builder, Stop};
use crate::model::*;

pub(crate) mod sealed {
    use super::*;

    /// The part of [`Format`] that works on crate-private types.
    pub(crate) trait Codec: Sync {
        /// Describes the whole file to `builder`.
        fn parse(&self, builder: &mut Builder) -> Result<(), Stop>;

        /// The fields of a leaf, covering it without gaps.
        fn fields(&self, data: &[u8], node: &Node) -> Vec<Field>;

        /// Decodes elements of a leaf again from `start`, until `visit`
        /// returns false or the leaf ends.
        fn decode(
            &self,
            data: &[u8],
            node: &Node,
            start: PageStart,
            visit: &mut dyn FnMut(Element) -> bool,
        );

        /// The parts of an element, covering it without gaps.
        fn element_fields(&self, data: &[u8], node: &Node, element: &Element) -> Vec<Field>;

        fn code_tables(&self, _data: &[u8], _node: &Node) -> Vec<CodeTable> {
            Vec::new()
        }

        /// The Adler-32 of the preset dictionary that the file needs.
        fn dictionary_id(&self, _data: &[u8]) -> Option<u32> {
            None
        }

        fn recognize(&self, data: &[u8]) -> Match;
    }
}

/// Whether the start of a file fits a format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    No,
    /// Nothing rules it out, but there is no distinctive signature.
    Possible,
    Certain,
}

/// A supported file format.
#[expect(private_bounds, reason = "formats are defined in this crate")]
pub trait Format: sealed::Codec {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    /// Lower case, without the dot.
    fn extensions(&self) -> &'static [&'static str];
}

pub static FORMATS: &[&dyn Format] = &[
    &gzip::Gzip,
    &zip::Zip,
    &zlib::Zlib,
    &deflate::RawDeflate,
    &snappy::FramedSnappy,
    &snappy::RawSnappy,
];

pub fn format_by_id(id: &str) -> Option<&'static dyn Format> {
    FORMATS.iter().copied().find(|f| f.id() == id)
}

fn le_u16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn le_u32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

/// Shows a byte the way it is written in source code.
fn show_byte(byte: u8) -> String {
    if byte == b' ' || byte.is_ascii_graphic() {
        format!("'{}'", byte as char)
    } else {
        format!("0x{byte:02x}")
    }
}

/// Collects fields that follow each other in whole bytes.
struct ByteFields {
    pos: usize,
    fields: Vec<Field>,
}

impl ByteFields {
    fn new(pos: usize) -> Self {
        Self { pos, fields: Vec::new() }
    }

    fn add(&mut self, name: &str, len: usize, role: Role, value: impl Into<String>) {
        let bits = BitRange::bytes(self.pos, self.pos + len);
        self.fields.push(Field::new(name, value, bits, role));
        self.pos += len;
    }
}
