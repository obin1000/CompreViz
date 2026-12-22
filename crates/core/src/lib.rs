//! Parses compressed files into their on-disk structure.
//!
//! Ordinary decompressors throw the structure away: which bits encode which
//! symbol, where tables live, what a copy refers to. This crate keeps it.
//!
//! [`Document::parse`] makes one pass over the file and records a tree of
//! [`Node`]s plus a sparse index of the compressed symbols. Individual
//! [`Element`]s (literals and copies) are decoded again on demand, a page at a
//! time, so memory use stays far below one record per symbol.
//!
//! Every position is a **bit offset into the file**. Within a byte, bit 0 is
//! the least significant bit, which is the order deflate consumes them in.

mod bits;
mod checksum;
mod dictionary;
mod document;
pub mod formats;
mod huffman;
mod model;
mod references;
mod statistics;

pub use dictionary::{DictionaryError, Phrase, Phrases};
pub use document::{Control, Document, ParseError};
pub use formats::{FORMATS, Format, Match, format_by_id};
pub use model::*;
pub use references::{Origins, Preview, Source};
pub use statistics::{Analysis, Distribution};
