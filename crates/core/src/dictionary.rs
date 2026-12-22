//! What copies refer to, seen as a dictionary.
//!
//! Most formats have no dictionary of their own: earlier output serves as
//! one. Its entries are then the phrases that copies repeat. Zlib can also
//! start with a dictionary that both sides must already have.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use crate::checksum::Adler32;
use crate::document::Document;
use crate::model::*;

/// A piece of data that copies repeat as a whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Phrase {
    pub bytes: Vec<u8>,
    /// How many copies produce exactly this.
    pub uses: u64,
    /// Where the first of those copies is.
    pub first: u64,
}

impl Phrase {
    /// The decompressed bytes that this phrase stands for.
    pub fn output(&self) -> u64 {
        self.uses * self.bytes.len() as u64
    }
}

/// What [`Document::phrases`] found.
#[derive(Clone, Debug, Default)]
pub struct Phrases {
    /// The phrases that produce the most output, in that order.
    pub by_output: Vec<Phrase>,
    /// The phrases that are used most often, in that order.
    pub by_uses: Vec<Phrase>,
    /// The number of different phrases, or a lower bound if some were dropped.
    pub distinct: u64,
    pub copies: u64,
    /// There were too many phrases to remember them all, so rare ones were
    /// dropped along the way. Numbers of uses can then be too low.
    pub is_approximate: bool,
    /// Copies whose data could not be determined.
    pub unknown: u64,
    /// For every byte of the preset dictionary, how many copies use it. Empty
    /// if none is loaded.
    pub dictionary_uses: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DictionaryError {
    /// The file does not need one.
    NotNeeded,
    /// The Adler-32 checksums differ.
    Wrong {
        expected: u32,
        found: u32,
    },
    Cancelled,
}

impl fmt::Display for DictionaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotNeeded => f.write_str("This file does not need a dictionary."),
            Self::Wrong { expected, found } => write!(
                f,
                "This is not the right dictionary: its Adler-32 is {found:#010x} instead of {expected:#010x}."
            ),
            Self::Cancelled => f.write_str("Loading the dictionary was cancelled."),
        }
    }
}

impl std::error::Error for DictionaryError {}

/// More phrases than this are not kept at the same time.
const MAX_PHRASES: usize = 1_000_000;

impl Document {
    /// The Adler-32 of the preset dictionary that this file needs, if any.
    pub fn needed_dictionary(&self) -> Option<u32> {
        self.format().dictionary_id(self.data())
    }

    /// Analyses the file again with the preset dictionary it needs.
    pub fn with_dictionary(
        &self,
        dictionary: Arc<[u8]>,
        control: &crate::Control,
    ) -> Result<Self, DictionaryError> {
        let expected = self.needed_dictionary().ok_or(DictionaryError::NotNeeded)?;
        let mut adler = Adler32::new();
        adler.update(&dictionary);
        let found = adler.finish();
        if found != expected {
            return Err(DictionaryError::Wrong { expected, found });
        }
        self.parse_again(dictionary, control).map_err(|_| DictionaryError::Cancelled)
    }

    /// Lists the phrases that copies in a node repeat, or in the whole file:
    /// at most `limit` in each order. That decompresses the data, so
    /// `keep_going` is asked regularly whether to continue; `None` if not.
    pub fn phrases(
        &self,
        node: Option<NodeId>,
        limit: usize,
        keep_going: &dyn Fn() -> bool,
    ) -> Option<Phrases> {
        self.phrases_within(node, limit, MAX_PHRASES, keep_going)
    }

    pub(crate) fn phrases_within(
        &self,
        node: Option<NodeId>,
        limit: usize,
        most: usize,
        keep_going: &dyn Fn() -> bool,
    ) -> Option<Phrases> {
        let mut result = Phrases::default();
        let dictionary_len = self.dictionary().map_or(0, <[u8]>::len) as u64;
        // Changes in the number of uses from one byte to the next.
        let mut changes = vec![0i64; dictionary_len as usize + 1];
        // The number of uses, and the place of the first one.
        let mut found: HashMap<Box<[u8]>, (u64, u64)> = HashMap::new();
        let mut rare = 0;
        let mut bytes = Vec::new();

        let finished = self.replay(node, keep_going, &mut |element, output| {
            let ElementKind::Copy { distance } = element.kind else { return };
            result.copies += 1;
            // How far before the output the copy starts.
            let before = distance.saturating_sub(element.output_start);
            if before > 0 && before <= dictionary_len {
                let start = dictionary_len - before;
                let end = (start + element.output_len.min(distance)).min(dictionary_len);
                changes[start as usize] += 1;
                changes[end as usize] -= 1;
            }

            bytes.clear();
            bytes.extend(output.iter().flatten());
            if bytes.len() < output.len() {
                result.unknown += 1;
                return;
            }
            if let Some((uses, _)) = found.get_mut(&bytes[..]) {
                *uses += 1;
                return;
            }
            while found.len() >= most {
                result.is_approximate = true;
                rare += 1;
                found.retain(|_, (uses, _)| *uses > rare);
            }
            found.insert(bytes[..].into(), (1, element.bits.start));
        });
        if !finished {
            return None;
        }

        if dictionary_len > 0 {
            let mut uses = 0;
            let sums = changes[..dictionary_len as usize].iter().map(|change| {
                uses += change;
                uses as u32
            });
            result.dictionary_uses = sums.collect();
        }
        result.distinct = found.len() as u64;
        let mut all: Vec<_> = found.iter().map(|(bytes, found)| (&**bytes, *found)).collect();
        let mut first_by = |order: &dyn Fn(u64, u64) -> (u64, u64)| {
            all.sort_unstable_by_key(|(bytes, (uses, first))| {
                (Reverse(order(*uses, uses * bytes.len() as u64)), *first)
            });
            let phrase = |&(bytes, (uses, first)): &(&[u8], (u64, u64))| Phrase {
                bytes: bytes.to_vec(),
                uses,
                first,
            };
            all.iter().take(limit).map(phrase).collect::<Vec<_>>()
        };
        result.by_output = first_by(&|uses, output| (output, uses));
        result.by_uses = first_by(&|uses, output| (uses, output));
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With room for few phrases, frequent ones still come out on top.
    #[test]
    fn drops_rare_phrases_first() {
        let data: &[u8] = include_bytes!("../tests/fixtures/gnu-gzip.gz");
        let doc = Document::parse(data.into(), None, "", &crate::Control::default()).unwrap();
        let all = doc.phrases(None, usize::MAX, &|| true).unwrap();
        let some = doc.phrases_within(None, usize::MAX, 100, &|| true).unwrap();
        assert!(!all.is_approximate && some.is_approximate);
        assert!(all.distinct > 100 && some.distinct <= 100);
        assert_eq!(all.by_uses[0].bytes, some.by_uses[0].bytes);
        for phrase in &some.by_uses {
            let exact = all.by_uses.iter().find(|p| p.bytes == phrase.bytes).unwrap();
            assert!(phrase.uses <= exact.uses);
        }
    }
}
