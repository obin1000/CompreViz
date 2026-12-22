use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::formats::{FORMATS, Format, Match};
use crate::model::*;

/// Files with more structural parts than this are only analysed up to there.
const MAX_NODES: usize = 4_000_000;
const MAX_DIAGNOSTICS: usize = 10_000;
const CACHED_PAGES: usize = 1024;

/// Lets another thread follow and cancel [`Document::parse`].
#[derive(Default)]
pub struct Control {
    cancelled: AtomicBool,
    position: AtomicU64,
}

impl Control {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// The bit offset that analysis has reached.
    pub fn position(&self) -> u64 {
        self.position.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    Cancelled,
    Unrecognized,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "Analysis was cancelled.",
            Self::Unrecognized => "This does not look like a supported compressed format.",
        })
    }
}

impl std::error::Error for ParseError {}

/// Why a format stopped before the end of the file.
#[derive(Debug)]
pub(crate) enum Stop {
    Cancelled,
    TooManyNodes,
    Corrupt { bit: u64, message: String },
}

impl Stop {
    pub fn corrupt(bit: u64, message: impl Into<String>) -> Self {
        Self::Corrupt { bit, message: message.into() }
    }
}

/// The last bytes of output before `end`, kept so that following a chain of
/// copies does not have to go all the way back to the first literal.
pub(crate) struct Snapshot {
    pub end: u64,
    pub bytes: Box<[u8]>,
}

/// Collects the structure while a format walks through the file.
pub(crate) struct Builder<'a> {
    pub data: &'a [u8],
    /// The preset dictionary, once it is known.
    pub dictionary: Option<&'a [u8]>,
    /// Decompressed bytes produced so far.
    pub output: u64,
    pub snapshots: Vec<Snapshot>,
    control: &'a Control,
    nodes: Vec<Node>,
    segments: Vec<Segment>,
    pages: Vec<PageStart>,
    diagnostics: Vec<Diagnostic>,
    errors: usize,
    open: Vec<NodeId>,
    /// Where the output of each file in an archive starts.
    files: Vec<u64>,
    /// End of the last leaf. Leaves cover the file without gaps.
    covered: u64,
}

impl<'a> Builder<'a> {
    fn new(data: &'a [u8], control: &'a Control) -> Self {
        Self {
            data,
            dictionary: None,
            output: 0,
            snapshots: Vec::new(),
            control,
            nodes: Vec::new(),
            segments: Vec::new(),
            pages: Vec::new(),
            diagnostics: Vec::new(),
            errors: 0,
            open: Vec::new(),
            files: Vec::new(),
            covered: 0,
        }
    }

    pub fn total_bits(&self) -> u64 {
        self.data.len() as u64 * 8
    }

    /// The end of the last leaf.
    pub fn position(&self) -> u64 {
        self.covered
    }

    /// How many nodes are open.
    pub fn depth(&self) -> usize {
        self.open.len()
    }

    /// Closes nodes until only `depth` are open.
    pub fn close_to(&mut self, depth: usize) {
        while self.open.len() > depth {
            self.close();
        }
    }

    /// The output that follows belongs to another file than before.
    pub fn start_file(&mut self) {
        self.files.push(self.output);
    }

    pub fn diagnose(&mut self, severity: Severity, bit: u64, message: impl Into<String>) {
        self.errors += usize::from(severity == Severity::Error);
        if self.diagnostics.len() < MAX_DIAGNOSTICS {
            self.diagnostics.push(Diagnostic { severity, bit, message: message.into() });
        }
    }

    pub fn error_count(&self) -> usize {
        self.errors
    }

    fn push(&mut self, label: &'static str, tag: Tag, role: Role, bits: BitRange) -> NodeId {
        let id = self.nodes.len() as NodeId;
        self.nodes.push(Node {
            label,
            ordinal: None,
            detail: Cow::Borrowed(""),
            role,
            bits,
            output: self.output..self.output,
            depth: self.open.len() as u8,
            subtree_end: id + 1,
            segment: None,
            field_count: 0,
            tag,
            aux: 0,
        });
        id
    }

    /// Starts a node that contains the ones added until [`Self::close`].
    pub fn open(
        &mut self,
        label: &'static str,
        ordinal: Option<u32>,
        detail: impl Into<Cow<'static, str>>,
    ) -> Result<NodeId, Stop> {
        if self.nodes.len() >= MAX_NODES {
            return Err(Stop::TooManyNodes);
        }
        if self.control.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        self.control.position.store(self.covered, Ordering::Relaxed);
        let at = BitRange::new(self.covered, self.covered);
        let id = self.push(label, Tag::Container, Role::Framing, at);
        self.nodes[id as usize].ordinal = ordinal;
        self.nodes[id as usize].detail = detail.into();
        self.open.push(id);
        Ok(id)
    }

    pub fn close(&mut self) {
        let id = self.open.pop().expect("a node is open");
        let end = self.nodes.len() as NodeId;
        let node = &mut self.nodes[id as usize];
        node.subtree_end = end;
        node.bits.end = self.covered;
        node.output.end = self.output;
    }

    /// Adds a leaf from the end of the previous one up to `end`. Empty leaves
    /// are left out.
    pub fn leaf(
        &mut self,
        label: &'static str,
        tag: Tag,
        role: Role,
        end: u64,
        field_count: u32,
    ) -> Option<&mut Node> {
        if end == self.covered {
            return None;
        }
        let id = self.push(label, tag, role, BitRange::new(self.covered, end));
        self.covered = end;
        let node = &mut self.nodes[id as usize];
        node.field_count = field_count;
        Some(node)
    }

    /// Adds a leaf made of elements. `decode` must report them in order,
    /// starting where the previous leaf ended; whatever it reported before
    /// failing is kept.
    pub fn segment(
        &mut self,
        label: &'static str,
        tag: Tag,
        aux: u64,
        history_start: u64,
        decode: impl FnOnce(&mut dyn FnMut(Element) -> Result<(), Stop>) -> Result<(), Stop>,
    ) -> Result<(), Stop> {
        let first_page = self.pages.len() as u32;
        let (start, output_start) = (self.covered, self.output);
        let (mut end, mut output) = (start, output_start);
        let mut count = 0u64;
        let mut stats = Stats::default();

        let result = decode(&mut |element| {
            debug_assert_eq!((element.bits.start, element.output_start), (end, output));
            if count.is_multiple_of(PAGE_ELEMENTS) {
                if self.control.is_cancelled() {
                    return Err(Stop::Cancelled);
                }
                self.control.position.store(end, Ordering::Relaxed);
                self.pages.push(PageStart { bit: end, output });
            }
            stats.record(&element);
            count += 1;
            end = element.bits.end;
            output = element.output_end();
            Ok(())
        });

        if count > 0 {
            let id = self.segments.len() as SegmentId;
            let node = self.nodes.len() as NodeId;
            if let Some(leaf) = self.leaf(label, tag, Role::Literal, end, 0) {
                leaf.output.end = output;
                leaf.segment = Some(id);
                leaf.aux = aux;
            }
            self.segments.push(Segment {
                node,
                bits: BitRange::new(start, end),
                output: output_start..output,
                element_count: count,
                history_start,
                stats,
                first_page,
            });
            self.output = output;
        }
        result
    }

    fn finish(mut self, format: &'static dyn Format, result: Result<(), Stop>) -> Option<Parts> {
        let mut label = "Unparsed data";
        match result {
            Ok(()) => {}
            Err(Stop::Cancelled) => return None,
            Err(Stop::Corrupt { bit, message }) => self.diagnose(Severity::Error, bit, message),
            Err(Stop::TooManyNodes) => {
                label = "Not analysed";
                self.diagnose(
                    Severity::Warning,
                    self.covered,
                    format!("More than {MAX_NODES} parts; the rest of the file is not analysed."),
                );
            }
        }
        self.close_to(0);
        self.leaf(label, Tag::Opaque, Role::Error, self.total_bits(), 1);
        Some(Parts {
            format,
            nodes: self.nodes,
            segments: self.segments,
            pages: self.pages,
            snapshots: self.snapshots,
            diagnostics: self.diagnostics,
            files: self.files,
            output_len: self.output,
        })
    }
}

struct Parts {
    format: &'static dyn Format,
    nodes: Vec<Node>,
    segments: Vec<Segment>,
    pages: Vec<PageStart>,
    snapshots: Vec<Snapshot>,
    diagnostics: Vec<Diagnostic>,
    files: Vec<u64>,
    output_len: u64,
}

pub(crate) type Page = Arc<Vec<Element>>;

#[derive(Default)]
struct PageCache {
    pages: HashMap<(SegmentId, u32), (Page, u64)>,
    clock: u64,
}

/// A compressed file and its structure.
pub struct Document {
    data: Arc<[u8]>,
    dictionary: Option<Arc<[u8]>>,
    parts: Parts,
    leaves: Vec<NodeId>,
    cache: Mutex<PageCache>,
}

impl Document {
    /// Analyses `data`. Corrupt files are not an error: they produce a
    /// document that describes everything up to the damage, plus
    /// [`Diagnostic`]s.
    ///
    /// Without an explicit `format`, it is detected from the contents, with
    /// the extension of `file_name` as a tie-breaker.
    pub fn parse(
        data: Arc<[u8]>,
        format: Option<&'static dyn Format>,
        file_name: &str,
        control: &Control,
    ) -> Result<Self, ParseError> {
        let attempt = |format: &'static dyn Format| {
            let mut builder = Builder::new(&data, control);
            let result = format.parse(&mut builder);
            builder.finish(format, result).ok_or(ParseError::Cancelled)
        };
        let parts = match format {
            Some(format) => attempt(format)?,
            None => Self::detect(&data, file_name, attempt)?,
        };
        Ok(Self::new(data, None, parts))
    }

    /// Analyses the same data with a preset dictionary.
    pub(crate) fn parse_again(
        &self,
        dictionary: Arc<[u8]>,
        control: &Control,
    ) -> Result<Self, ParseError> {
        let mut builder = Builder::new(&self.data, control);
        builder.dictionary = Some(&dictionary);
        let result = self.format().parse(&mut builder);
        let parts = builder.finish(self.format(), result).ok_or(ParseError::Cancelled)?;
        Ok(Self::new(self.data.clone(), Some(dictionary), parts))
    }

    fn new(data: Arc<[u8]>, dictionary: Option<Arc<[u8]>>, parts: Parts) -> Self {
        let leaves = (0..parts.nodes.len() as NodeId)
            .filter(|&id| parts.nodes[id as usize].subtree_end == id + 1)
            .collect();
        Self { data, dictionary, parts, leaves, cache: Mutex::default() }
    }

    fn detect(
        data: &[u8],
        file_name: &str,
        attempt: impl Fn(&'static dyn Format) -> Result<Parts, ParseError>,
    ) -> Result<Parts, ParseError> {
        if data.is_empty() {
            return Err(ParseError::Unrecognized);
        }
        let extension = file_name.rsplit_once('.').map_or("", |(_, ext)| ext).to_lowercase();
        let has_extension = |f: &dyn Format| f.extensions().contains(&extension.as_str());

        let mut possible = Vec::new();
        for &format in FORMATS {
            match format.recognize(data) {
                Match::Certain => return attempt(format),
                Match::Possible => possible.push(format),
                Match::No => {}
            }
        }
        possible.sort_by_key(|&f| !has_extension(f));

        // Formats without a signature count only if the whole file makes sense.
        let mut fallback = None;
        for format in possible {
            let parts = attempt(format)?;
            if parts.diagnostics.is_empty() {
                return Ok(parts);
            }
            let plausible = has_extension(format)
                || format.id() == "zlib" && parts.segments.iter().any(|s| s.element_count > 1);
            if fallback.is_none() && plausible {
                fallback = Some(parts);
            }
        }
        fallback.ok_or(ParseError::Unrecognized)
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The preset dictionary, if it was loaded.
    pub fn dictionary(&self) -> Option<&[u8]> {
        self.dictionary.as_deref()
    }

    pub fn format(&self) -> &'static dyn Format {
        self.parts.format
    }

    pub fn total_bits(&self) -> u64 {
        self.data.len() as u64 * 8
    }

    pub fn output_len(&self) -> u64 {
        self.parts.output_len
    }

    /// Where the file that `output` belongs to starts in the output. An
    /// archive holds several; other formats produce one.
    pub fn file_start(&self, output: u64) -> u64 {
        let files = &self.parts.files;
        let after = files.partition_point(|&start| start <= output);
        after.checked_sub(1).map_or(0, |index| files[index])
    }

    pub fn nodes(&self) -> &[Node] {
        &self.parts.nodes
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.parts.nodes[id as usize]
    }

    /// The nodes without children. They cover the file without gaps.
    pub fn leaves(&self) -> &[NodeId] {
        &self.leaves
    }

    pub fn segments(&self) -> &[Segment] {
        &self.parts.segments
    }

    pub fn segment(&self, id: SegmentId) -> &Segment {
        &self.parts.segments[id as usize]
    }

    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.parts.diagnostics
    }

    pub(crate) fn snapshots(&self) -> &[Snapshot] {
        &self.parts.snapshots
    }

    /// Whether the contents of a leaf are read bit by bit, starting at the
    /// least significant bit of each byte. Otherwise they are whole bytes.
    pub fn is_bit_packed(&self, id: NodeId) -> bool {
        let node = self.node(id);
        matches!(node.tag, Tag::DeflateBlockHeader | Tag::DeflateSymbols)
            || !node.bits.is_byte_aligned()
    }

    /// Index into [`Self::leaves`] of the leaf containing `bit`.
    pub fn leaf_index_at(&self, bit: u64) -> Option<usize> {
        let index = self.leaves.partition_point(|&id| self.node(id).bits.end <= bit);
        (index < self.leaves.len()).then_some(index)
    }

    /// The enclosing nodes, outermost first, ending with `id` itself.
    pub fn path(&self, id: NodeId) -> Vec<NodeId> {
        let mut path = Vec::new();
        let mut range: Range<NodeId> = 0..self.parts.nodes.len() as NodeId;
        while range.start < range.end {
            let end = self.node(range.start).subtree_end;
            if id >= end {
                range.start = end;
                continue;
            }
            path.push(range.start);
            if range.start == id {
                break;
            }
            range = range.start + 1..end;
        }
        path
    }

    /// The values stored in a leaf. Empty for leaves made of elements.
    pub fn fields(&self, id: NodeId) -> Vec<Field> {
        let node = self.node(id);
        if node.segment.is_some() {
            return Vec::new();
        }
        match node.tag {
            Tag::Container => Vec::new(),
            Tag::Opaque => {
                let bytes = node.bits.len().div_ceil(8);
                let value = if node.bits.is_byte_aligned() {
                    format!("{bytes} bytes")
                } else {
                    format!("{} bits", node.bits.len())
                };
                vec![Field::new("Data", value, node.bits, node.role)]
            }
            _ => self.format().fields(&self.data, node),
        }
    }

    /// The entropy codes defined by a node, if any.
    pub fn code_tables(&self, id: NodeId) -> Vec<CodeTable> {
        self.format().code_tables(&self.data, self.node(id))
    }

    /// Splits an element into the individual codes and values it consists of.
    pub fn element_fields(&self, element: ElementRef) -> Vec<Field> {
        let node = self.node(self.segment(element.segment).node);
        self.format().element_fields(&self.data, node, &self.element(element))
    }

    pub fn element(&self, at: ElementRef) -> Element {
        self.page(at.segment, (at.index / PAGE_ELEMENTS) as u32)
            [(at.index % PAGE_ELEMENTS) as usize]
    }

    pub(crate) fn page_starts(&self, id: SegmentId) -> &[PageStart] {
        let segment = self.segment(id);
        let first = segment.first_page as usize;
        &self.parts.pages[first..first + segment.page_count() as usize]
    }

    pub(crate) fn page(&self, id: SegmentId, page: u32) -> Page {
        {
            let mut cache = self.cache.lock().expect("no panics while locked");
            cache.clock += 1;
            let clock = cache.clock;
            if let Some((elements, used)) = cache.pages.get_mut(&(id, page)) {
                *used = clock;
                return elements.clone();
            }
        }

        let segment = self.segment(id);
        let before = u64::from(page) * PAGE_ELEMENTS;
        let count = (segment.element_count - before).min(PAGE_ELEMENTS) as usize;
        let mut elements = Vec::with_capacity(count);
        let start = self.page_starts(id)[page as usize];
        self.format().decode(&self.data, self.node(segment.node), start, &mut |element| {
            elements.push(element);
            elements.len() < count
        });
        assert_eq!(elements.len(), count, "decoding again gives the same elements");
        let elements = Arc::new(elements);

        let mut cache = self.cache.lock().expect("no panics while locked");
        if cache.pages.len() >= CACHED_PAGES {
            let oldest = cache.pages.iter().min_by_key(|(_, (_, used))| *used);
            let oldest = *oldest.expect("the cache is full").0;
            cache.pages.remove(&oldest);
        }
        let clock = cache.clock;
        cache.pages.insert((id, page), (elements.clone(), clock));
        elements
    }

    /// The element containing `bit`, if it is part of a segment.
    pub fn element_at_bit(&self, bit: u64) -> Option<ElementRef> {
        let leaf = self.leaves[self.leaf_index_at(bit)?];
        let segment = self.node(leaf).segment?;
        let page = self.page_starts(segment).partition_point(|p| p.bit <= bit) - 1;
        let in_page =
            self.page(segment, page as u32).partition_point(|element| element.bits.end <= bit);
        Some(ElementRef { segment, index: page as u64 * PAGE_ELEMENTS + in_page as u64 })
    }
}
