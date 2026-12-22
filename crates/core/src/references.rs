//! Following copies back to the data they repeat.
//!
//! A copy names a place in the *decompressed* output, not in the file. To show
//! what it refers to, that place has to be mapped back to the elements which
//! produced it, and those may be copies themselves.

use std::collections::HashMap;
use std::ops::Range;

use crate::document::{Document, Page};
use crate::model::*;

/// An element, or part of one, that supplies data to a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub element: ElementRef,
    /// The bits concerned: the whole element, except that for bytes stored
    /// verbatim it is only the bytes that are used.
    pub bits: BitRange,
}

/// What [`Document::origins`] found.
#[derive(Clone, Debug, Default)]
pub struct Origins {
    pub literals: Vec<Source>,
    /// The most copies any byte passed through.
    pub longest_chain: u32,
    /// Some bytes come from outside the file, such as a preset dictionary.
    pub external: bool,
    /// Tracing was stopped before every byte was done.
    pub incomplete: bool,
}

/// Decompressed bytes; `None` where a byte could not be determined.
pub type Preview = Vec<Option<u8>>;

/// Remembers the last page, since neighbouring bytes tend to share it.
#[derive(Default)]
struct Cursor {
    page: Option<(ElementRef, Range<u64>, Page)>,
}

impl Cursor {
    fn element_at(&mut self, doc: &Document, pos: u64) -> Option<(ElementRef, Element)> {
        if !self.page.as_ref().is_some_and(|(_, output, _)| output.contains(&pos)) {
            let segments = doc.segments();
            let id = segments.partition_point(|s| s.output.end <= pos);
            if !segments.get(id)?.output.contains(&pos) {
                return None;
            }
            let id = id as SegmentId;
            let page = doc.page_starts(id).partition_point(|p| p.output <= pos) - 1;
            let elements = doc.page(id, page as u32);
            let output = elements.first()?.output_start..elements.last()?.output_end();
            let first = ElementRef { segment: id, index: page as u64 * PAGE_ELEMENTS };
            self.page = Some((first, output, elements));
        }
        let (first, _, elements) = self.page.as_ref()?;
        let i = elements.partition_point(|e| e.output_end() <= pos);
        let at = ElementRef { segment: first.segment, index: first.index + i as u64 };
        Some((at, elements[i]))
    }
}

/// The part of `element` that produces the output byte at `pos`.
fn used_bits(element: &Element, output: Range<u64>) -> BitRange {
    match element.kind {
        ElementKind::LiteralRun { data } => {
            let start = output.start.max(element.output_start) - element.output_start;
            let end = output.end.min(element.output_end()) - element.output_start;
            BitRange::new((data + start) * 8, (data + end) * 8)
        }
        _ => element.bits,
    }
}

impl Document {
    /// The element that produces the output byte at `pos`.
    pub fn element_at_output(&self, pos: u64) -> Option<ElementRef> {
        Cursor::default().element_at(self, pos).map(|(at, _)| at)
    }

    /// The output range a copy repeats. A copy longer than its distance
    /// repeats its own beginning; only the part before the copy is returned.
    /// `None` if the element is not a copy, or if it starts before the
    /// beginning of the output.
    pub fn copied_range(&self, element: &Element) -> Option<Range<u64>> {
        let ElementKind::Copy { distance } = element.kind else { return None };
        let start = element.output_start.checked_sub(distance)?;
        Some(start..start + distance.min(element.output_len))
    }

    /// The elements that directly produced the bytes a copy repeats. They may
    /// be copies themselves; see [`Self::origins`].
    pub fn sources(&self, at: ElementRef) -> Vec<Source> {
        let segment = self.segment(at.segment);
        let Some(range) = self.copied_range(&self.element(at)) else { return Vec::new() };
        let mut cursor = Cursor::default();
        let mut sources = Vec::new();
        // Anything before this comes from a preset dictionary.
        let mut pos = range.start.max(segment.history_start);
        while pos < range.end {
            let Some((element, found)) = cursor.element_at(self, pos) else { break };
            sources.push(Source { element, bits: used_bits(&found, range.clone()) });
            pos = found.output_end();
        }
        sources
    }

    /// Decompresses just `range`, for as long as `keep_going` says so.
    pub fn preview(&self, range: Range<u64>, keep_going: &dyn Fn() -> bool) -> Preview {
        let mut resolver = Resolver {
            doc: self,
            cursor: Cursor::default(),
            keep_going,
            steps: 0,
            known: HashMap::new(),
            path: Vec::new(),
        };
        range.map(|pos| resolver.resolve(pos)).collect()
    }

    /// Follows `range` through any number of copies to the literals it was
    /// originally made of. In large files that can take seconds, so
    /// `keep_going` is asked regularly whether to continue.
    pub fn origins(&self, range: Range<u64>, keep_going: &dyn Fn() -> bool) -> Origins {
        let mut cursor = Cursor::default();
        let mut result = Origins::default();
        let mut pending = Pending::default();
        pending.add(Part { start: range.start, end: range.end, copies: 0 });

        // Working from the end of the output backwards, everything that leads
        // to an element is known by the time it is reached. That way each
        // element is visited once, however many chains go through it.
        let mut steps = 0u32;
        while let Some(part) = pending.take_last() {
            steps = steps.wrapping_add(1);
            if steps.is_multiple_of(1024) && !keep_going() {
                result.incomplete = true;
                break;
            }
            let Some((at, element)) = cursor.element_at(self, part.end - 1) else {
                result.incomplete = true;
                break;
            };
            if part.start < element.output_start {
                pending.add(Part { end: element.output_start, ..part });
            }
            let used = part.start.max(element.output_start)..part.end;
            let ElementKind::Copy { distance } = element.kind else {
                result.longest_chain = result.longest_chain.max(part.copies);
                let source = Source { element: at, bits: used_bits(&element, used) };
                match result.literals.last_mut() {
                    // Join neighbouring bytes of a verbatim run.
                    Some(next) if next.element == at && next.bits.start == source.bits.end => {
                        next.bits.start = source.bits.start;
                    }
                    _ => result.literals.push(source),
                }
                continue;
            };

            // A copy that overlaps itself repeats its first `distance` bytes.
            let (from, to) = (used.start - element.output_start, used.end - element.output_start);
            let (first, last) = (from % distance, (to - 1) % distance + 1);
            let pieces = if to - from >= distance {
                [Some(0..distance), None]
            } else if first < last {
                [Some(first..last), None]
            } else {
                [Some(0..last), Some(first..distance)]
            };
            let history = self.segment(at.segment).history_start;
            for piece in pieces.into_iter().flatten() {
                // Positions before the history belong to a dictionary.
                let base = element.output_start + piece.start;
                let end = (element.output_start + piece.end).saturating_sub(distance);
                let start = base.saturating_sub(distance).max(history);
                result.external |= base < history + distance;
                if start < end {
                    pending.add(Part { start, end, copies: part.copies + 1 });
                }
            }
        }
        result.literals.reverse();
        result
    }
}

/// Output bytes whose origin is still to be found.
#[derive(Clone, Copy)]
struct Part {
    start: u64,
    end: u64,
    /// The most copies passed through to get here.
    copies: u32,
}

/// Parts in ascending order, without overlap.
#[derive(Default)]
struct Pending(Vec<Part>);

impl Pending {
    fn take_last(&mut self) -> Option<Part> {
        self.0.pop()
    }

    fn add(&mut self, mut new: Part) {
        let mut i = self.0.partition_point(|part| part.end <= new.start);
        while new.start < new.end {
            let Some(&old) = self.0.get(i).filter(|old| old.start < new.end) else {
                self.insert(i, new);
                return;
            };
            if new.start < old.start {
                i += self.insert(i, Part { end: old.start, ..new });
                new.start = old.start;
            }
            // Where both apply, the longer chain counts.
            let shared = new.start..new.end.min(old.end);
            if new.copies > old.copies {
                self.0.remove(i);
                let pieces = [
                    Part { end: shared.start, ..old },
                    Part { start: shared.start, end: shared.end, copies: new.copies },
                    Part { start: shared.end, ..old },
                ];
                for piece in pieces.into_iter().filter(|piece| piece.start < piece.end) {
                    self.0.insert(i, piece);
                    i += 1;
                }
            } else {
                i += 1;
            }
            new.start = shared.end;
        }
    }

    /// Inserts a part between its neighbours, joining it with the one before
    /// if possible. Returns how many parts were added.
    fn insert(&mut self, i: usize, part: Part) -> usize {
        if let Some(before) = i.checked_sub(1).and_then(|i| self.0.get_mut(i))
            && before.end == part.start
            && before.copies == part.copies
        {
            before.end = part.end;
            return 0;
        }
        self.0.insert(i, part);
        1
    }
}

/// Finds the value of output bytes by following copies until a literal or a
/// snapshot of the output.
struct Resolver<'a> {
    doc: &'a Document,
    cursor: Cursor,
    keep_going: &'a dyn Fn() -> bool,
    steps: u32,
    /// Every byte passed on the way, since chains tend to join up.
    known: HashMap<u64, Option<u8>>,
    path: Vec<u64>,
}

impl Resolver<'_> {
    /// Snapshots keep chains far shorter than this in ordinary files.
    const MAX_STEPS: u32 = 4_000_000;

    fn resolve(&mut self, mut pos: u64) -> Option<u8> {
        let value = loop {
            if let Some(&value) = self.known.get(&pos) {
                break value;
            }
            self.path.push(pos);
            match self.step(pos) {
                Ok(next) => pos = next,
                Err(value) => break value,
            }
        };
        for pos in self.path.drain(..) {
            self.known.insert(pos, value);
        }
        value
    }

    /// Finds the position that the byte at `pos` was copied from, or its
    /// value if it was not copied.
    fn step(&mut self, pos: u64) -> Result<u64, Option<u8>> {
        self.steps += 1;
        if self.steps > Self::MAX_STEPS || self.steps.is_multiple_of(1024) && !(self.keep_going)() {
            self.steps = Self::MAX_STEPS;
            return Err(None);
        }
        if let Some(value) = self.snapshot_byte(pos) {
            return Err(Some(value));
        }
        let (at, element) = self.cursor.element_at(self.doc, pos).ok_or(None)?;
        let offset = pos - element.output_start;
        match element.kind {
            ElementKind::LiteralByte(value) => Err(Some(value)),
            ElementKind::LiteralRun { data } => {
                Err(Some(self.doc.data()[(data + offset) as usize]))
            }
            ElementKind::Copy { distance } => {
                let source = element.output_start + offset % distance;
                let history = self.doc.segment(at.segment).history_start;
                match source.checked_sub(distance) {
                    Some(next) if next >= history => Ok(next),
                    Some(_) => Err(None),
                    None => Err(self.dictionary_byte(distance - source)),
                }
            }
            ElementKind::End => unreachable!("produces no output"),
        }
    }

    /// The byte this far before the start of the output.
    fn dictionary_byte(&self, before: u64) -> Option<u8> {
        let dictionary = self.doc.dictionary()?;
        dictionary.len().checked_sub(before as usize).map(|index| dictionary[index])
    }

    fn snapshot_byte(&self, pos: u64) -> Option<u8> {
        let snapshots = self.doc.snapshots();
        let snapshot = snapshots.get(snapshots.partition_point(|s| s.end <= pos))?;
        let index = pos.checked_sub(snapshot.end - snapshot.bytes.len() as u64)?;
        snapshot.bytes.get(index as usize).copied()
    }
}
