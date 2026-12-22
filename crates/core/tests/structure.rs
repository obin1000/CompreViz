//! Checks the parsers against independent encoders and decoders.

use std::io::{Read, Write};
use std::sync::Arc;

use compreviz_core::*;
use flate2::Compression;

const SAMPLE: &[u8] = include_bytes!("fixtures/sample.txt");

fn open(data: &[u8], format: Option<&str>, name: &str) -> Result<Document, ParseError> {
    let format = format.map(|id| format_by_id(id).expect("known format"));
    Document::parse(data.into(), format, name, &Control::default())
}

/// Small deterministic generator, so failures can be reproduced.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
}

/// Text-like data with short-range and long-range repetition.
fn text(len: usize, seed: u64) -> Vec<u8> {
    let mut random = Random(seed);
    let mut out = Vec::new();
    while out.len() < len {
        match random.below(20) {
            0 => out.extend(std::iter::repeat_n(b'-', random.below(600))),
            1 => out.extend((0..random.below(40)).map(|_| random.next() as u8)),
            2 if out.len() > 100 => {
                let from = random.below(out.len() - 50);
                out.extend_from_within(from..from + 50);
            }
            n => write!(out, "field{n}={} ", random.below(500)).unwrap(),
        }
    }
    out.truncate(len);
    out
}

fn noise(len: usize) -> Vec<u8> {
    let mut random = Random(99);
    (0..len).map(|_| random.next() as u8).collect()
}

/// Everything that must hold for any document, valid or corrupt.
fn check_invariants(doc: &Document) {
    // Leaves cover the file without gaps.
    let mut at = 0;
    for &id in doc.leaves() {
        let node = doc.node(id);
        assert_eq!(node.bits.start, at, "gap before {}", node.title());
        at = node.bits.end;
        assert_eq!(doc.path(id).last(), Some(&id));
        if node.segment.is_none() && !node.bits.is_empty() {
            let fields = doc.fields(id);
            assert_eq!(fields.len(), node.field_count as usize, "{}", node.title());
            check_fields(&fields, node.bits);
        }
    }
    assert_eq!(at, doc.total_bits());

    // Elements cover their segment without gaps, and the output too.
    let mut output = 0;
    for (id, segment) in doc.segments().iter().enumerate() {
        assert_eq!(segment.output.start, output);
        let mut bit = segment.bits.start;
        let mut stats = Stats::default();
        for index in 0..segment.element_count {
            let at = ElementRef { segment: id as u32, index };
            let element = doc.element(at);
            assert_eq!((element.bits.start, element.output_start), (bit, output));
            bit = element.bits.end;
            output = element.output_end();
            if index % 61 == 0 {
                check_fields(&doc.element_fields(at), element.bits);
                assert_eq!(doc.element_at_bit(element.bits.start), Some(at));
                assert_eq!(doc.element_at_bit(element.bits.end - 1), Some(at));
                if element.output_len > 0 {
                    assert_eq!(doc.element_at_output(element.output_start), Some(at));
                    assert_eq!(doc.element_at_output(element.output_end() - 1), Some(at));
                }
            }
            match element.role() {
                Role::Literal => stats.literals += 1,
                Role::Copy => stats.copies += 1,
                _ => {}
            }
        }
        assert_eq!(bit, segment.bits.end);
        assert_eq!(output, segment.output.end);
        assert_eq!((stats.literals, stats.copies), (segment.stats.literals, segment.stats.copies));
    }
    assert_eq!(output, doc.output_len());
}

fn check_fields(fields: &[Field], bits: BitRange) {
    let mut at = bits.start;
    for field in fields {
        assert_eq!(field.bits.start, at, "gap before {}", field.name);
        at = field.bits.end;
    }
    assert_eq!(at, bits.end);
}

/// The document is valid and stands for `expected`.
fn check_contents(doc: &Document, expected: &[u8]) {
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
    check_invariants(doc);
    assert_eq!(doc.output_len(), expected.len() as u64);
    let preview = doc.preview(0..expected.len() as u64, &|| true);
    assert!(preview.iter().zip(expected).all(|(got, want)| *got == Some(*want)));

    // Origins must be literals holding the right bytes.
    let mut random = Random(5);
    for _ in 0..50.min(expected.len()) {
        let pos = random.below(expected.len());
        let origins = doc.origins(pos as u64..pos as u64 + 1, &|| true);
        assert!(!origins.incomplete && !origins.external);
        let [origin] = origins.literals[..] else { panic!("one byte has one origin") };
        let value = match doc.element(origin.element).kind {
            ElementKind::LiteralByte(value) => value,
            ElementKind::LiteralRun { .. } => doc.data()[origin.bits.first_byte() as usize],
            other => panic!("{other:?} is not a literal"),
        };
        assert_eq!(value, expected[pos]);
    }

    // Direct sources hold the bytes that are copied.
    for segment in 0..doc.segments().len() as u32 {
        let count = doc.segment(segment).element_count;
        for index in (0..count).step_by(97) {
            let at = ElementRef { segment, index };
            let element = doc.element(at);
            let Some(range) = doc.copied_range(&element) else { continue };
            let sources = doc.sources(at);
            let first = doc.element(sources.first().unwrap().element);
            let last = doc.element(sources.last().unwrap().element);
            assert!(first.output_start <= range.start && range.start < first.output_end());
            assert!(last.output_start < range.end && range.end <= last.output_end());
        }
    }
}

fn small_samples() -> Vec<Vec<u8>> {
    vec![Vec::new(), b"a".to_vec(), SAMPLE.to_vec()]
}

fn run_sample() -> Vec<Vec<u8>> {
    vec![vec![b'x'; 300_000]]
}

fn noise_sample() -> Vec<Vec<u8>> {
    vec![noise(100_000)]
}

fn text_sample() -> Vec<Vec<u8>> {
    vec![text(400_000, 1)]
}

fn gzip(data: &[u8], level: u32) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Compression::new(level));
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn raw_deflate(data: &[u8], level: u32) -> Vec<u8> {
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), Compression::new(level));
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn framed_snappy(data: &[u8]) -> Vec<u8> {
    let mut encoder = snap::write::FrameEncoder::new(Vec::new());
    encoder.write_all(data).unwrap();
    encoder.into_inner().unwrap()
}

fn check_deflate_family(samples: Vec<Vec<u8>>) {
    for data in samples {
        for level in [0, 1, 6, 9] {
            let doc = open(&gzip(&data, level), None, "").unwrap();
            assert_eq!(doc.format().id(), "gzip");
            check_contents(&doc, &data);

            let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), Compression::new(level));
            encoder.write_all(&data).unwrap();
            let doc = open(&encoder.finish().unwrap(), None, "").unwrap();
            assert_eq!(doc.format().id(), "zlib");
            check_contents(&doc, &data);

            let doc = open(&raw_deflate(&data, level), Some("deflate"), "").unwrap();
            check_contents(&doc, &data);
        }
    }
}

fn check_snappy(samples: Vec<Vec<u8>>) {
    for data in samples {
        let raw = snap::raw::Encoder::new().compress_vec(&data).unwrap();
        check_contents(&open(&raw, Some("snappy"), "").unwrap(), &data);
        if !data.is_empty() {
            let doc = open(&framed_snappy(&data), None, "").unwrap();
            assert_eq!(doc.format().id(), "snappy-framed");
            check_contents(&doc, &data);
        }
    }
}

/// One test per kind of data, so that they run in parallel.
macro_rules! format_tests {
    ($($module:ident: $samples:ident;)*) => {$(
        mod $module {
            #[test]
            fn deflate_family() {
                super::check_deflate_family(super::$samples());
            }

            #[test]
            fn snappy() {
                super::check_snappy(super::$samples());
            }
        }
    )*};
}

format_tests! {
    small: small_samples;
    runs: run_sample;
    noise_data: noise_sample;
    text_data: text_sample;
}

#[test]
fn other_encoders() {
    let gz = open(include_bytes!("fixtures/gnu-gzip.gz"), None, "").unwrap();
    check_contents(&gz, SAMPLE);
    let header = gz.fields(gz.leaves()[0]);
    assert!(header.iter().any(|f| f.name == "File name" && f.value == "sample.txt"));

    let zlib = open(include_bytes!("fixtures/python-zlib.zlib"), None, "").unwrap();
    check_contents(&zlib, SAMPLE);

    let fixed = open(include_bytes!("fixtures/python-fixed.deflate"), None, "x.deflate").unwrap();
    assert_eq!(fixed.format().id(), "deflate");
    assert!(fixed.nodes().iter().any(|n| n.detail == "fixed Huffman, final"));
    check_contents(&fixed, SAMPLE);
}

#[test]
fn preset_dictionary_is_reported_as_external() {
    let doc = open(include_bytes!("fixtures/python-dictionary.zlib"), None, "").unwrap();
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
    check_invariants(&doc);
    assert_eq!(doc.output_len(), SAMPLE.len() as u64);
    let preview = doc.preview(0..SAMPLE.len() as u64, &|| true);
    assert!(preview.iter().zip(SAMPLE).all(|(got, want)| got.is_none_or(|got| got == *want)));
    assert!(preview.iter().any(Option::is_none));
    assert!(doc.origins(0..SAMPLE.len() as u64, &|| true).external);
}

#[test]
fn headerless_formats_are_detected() {
    let data = text(50_000, 3);
    assert_eq!(open(&raw_deflate(&data, 6), None, "").unwrap().format().id(), "deflate");
    let raw = snap::raw::Encoder::new().compress_vec(&data).unwrap();
    assert_eq!(open(&raw, None, "").unwrap().format().id(), "snappy");
    for other in [&data[..], &noise(5000), b"", b"\x01"] {
        assert_eq!(open(other, None, "").err(), Some(ParseError::Unrecognized));
    }
}

#[test]
fn several_gzip_members_and_trailing_data() {
    let mut data = gzip(b"first first first", 6);
    data.extend(gzip(b"second", 6));
    let doc = open(&data, None, "").unwrap();
    check_contents(&doc, b"first first firstsecond");
    assert_eq!(doc.nodes().iter().filter(|n| n.label == "Gzip member").count(), 2);

    data.extend(b"junk");
    let doc = open(&data, None, "").unwrap();
    check_invariants(&doc);
    assert_eq!(doc.diagnostics().len(), 1);
    assert_eq!(doc.diagnostics()[0].severity, Severity::Warning);
}

#[test]
fn damage_is_located() {
    // A checksum mismatch leaves the structure intact.
    let mut data = gzip(SAMPLE, 6);
    let crc_at = data.len() - 8;
    data[crc_at] ^= 1;
    let doc = open(&data, None, "").unwrap();
    check_invariants(&doc);
    assert_eq!(doc.diagnostics()[0].bit, crc_at as u64 * 8);

    // Everything before a truncation is still described.
    let data = gzip(SAMPLE, 6);
    let doc = open(&data[..data.len() / 2], None, "").unwrap();
    check_invariants(&doc);
    assert_eq!(doc.diagnostics().len(), 1);
    assert!(doc.output_len() > 1000);
    let preview = doc.preview(0..doc.output_len(), &|| true);
    assert!(preview.iter().zip(SAMPLE).all(|(got, want)| *got == Some(*want)));

    // One bad Snappy chunk does not hide the ones after it.
    let content = text(200_000, 8);
    let mut data = framed_snappy(&content);
    data[10 + 4 + 4 + 3] = 0xff;
    let doc = open(&data, None, "").unwrap();
    check_invariants(&doc);
    assert!(!doc.diagnostics().is_empty());
    let last = doc.nodes().iter().rfind(|n| n.depth == 0).unwrap();
    assert_eq!(last.bits.end, doc.total_bits());
    assert!(!last.output.is_empty());
}

/// Randomly damaged files must never panic, and must be accepted exactly when
/// an independent decoder accepts them.
#[test]
fn damaged_files_agree_with_other_decoders() {
    let mut random = Random(2024);
    let sources: Vec<Vec<u8>> = vec![
        SAMPLE[..3000].to_vec(),
        text(2000, 4),
        b"abcabcabcabc".to_vec(),
        noise(300),
        vec![b'z'; 5000],
    ];
    let (mut accepted, mut rejected) = (0, 0);
    for round in 0..6000 {
        let source = &sources[round % sources.len()];
        let is_deflate = random.below(2) == 0;
        let mut data = if is_deflate {
            raw_deflate(source, [0, 1, 6, 9][random.below(4)])
        } else {
            snap::raw::Encoder::new().compress_vec(source).unwrap()
        };
        for _ in 0..random.below(4) {
            let at = random.below(data.len());
            // Damage headers more often; that is where the rules are.
            let at = if random.below(2) == 0 { at % 80.min(data.len()) } else { at };
            data[at] ^= 1 << random.below(8);
        }
        if random.below(8) == 0 {
            data.truncate(random.below(data.len()).max(1));
        }

        let expected = if is_deflate {
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(&data[..]).read_to_end(&mut out).ok().map(|_| out)
        } else {
            snap::raw::Decoder::new().decompress_vec(&data).ok()
        };
        let id = if is_deflate { "deflate" } else { "snappy" };
        let doc = open(&data, Some(id), "").unwrap();
        check_invariants(&doc);
        let ok = doc.diagnostics().iter().all(|d| d.severity == Severity::Warning);
        assert_eq!(ok, expected.is_some(), "round {round} ({id}): {:?}", doc.diagnostics());
        if let Some(expected) = expected {
            accepted += 1;
            let preview = doc.preview(0..doc.output_len(), &|| true);
            assert_eq!(preview, expected.iter().map(|&b| Some(b)).collect::<Vec<_>>());
        } else {
            rejected += 1;
        }
    }
    assert!(accepted > 500 && rejected > 500, "{accepted} accepted, {rejected} rejected");
}

/// Containers add checks of their own; here only the invariants matter.
#[test]
fn damaged_containers_do_not_panic() {
    let mut random = Random(77);
    let content = text(150_000, 6);
    let files = [
        gzip(SAMPLE, 6),
        include_bytes!("fixtures/python-dictionary.zlib").to_vec(),
        framed_snappy(&content[..70_000]),
    ];
    for round in 0..1500 {
        let mut data = files[round % files.len()].clone();
        for _ in 0..1 + random.below(3) {
            let at = random.below(data.len());
            let at = if random.below(2) == 0 { at % 40 } else { at };
            data[at] = random.next() as u8;
        }
        data.truncate(data.len() - random.below(data.len()) * random.below(2));
        if data.is_empty() {
            continue;
        }
        for &format in FORMATS {
            let doc = open(&data, Some(format.id()), "").unwrap();
            check_invariants(&doc);
            doc.preview(0..doc.output_len().min(2000), &|| true);
        }
    }
}

#[test]
fn output_far_into_a_large_file() {
    let content = text(5_000_000, 12);
    let doc = open(&gzip(&content, 6), None, "").unwrap();
    assert!(doc.diagnostics().is_empty());
    let at = content.len() - 500;
    let preview = doc.preview(at as u64..content.len() as u64, &|| true);
    assert!(preview.iter().zip(&content[at..]).all(|(got, want)| *got == Some(*want)));
}

/// Compares tracing with the obvious way: one byte and one copy at a time.
#[test]
fn origins_match_a_plain_walk() {
    let mut random = Random(31);
    let files = [
        gzip(&text(60_000, 21), 6),
        gzip(&[b"ab".repeat(3000), text(3000, 22), vec![b'q'; 3000]].concat(), 9),
        snap::raw::Encoder::new().compress_vec(&text(60_000, 23)).unwrap(),
        include_bytes!("fixtures/python-dictionary.zlib").to_vec(),
    ];
    for file in files {
        let doc = open(&file, None, "").unwrap();
        for _ in 0..300 {
            let start = random.below(doc.output_len() as usize) as u64;
            let end = (start + 1 + random.below(258) as u64).min(doc.output_len());
            let mut elements = std::collections::BTreeSet::new();
            let (mut longest, mut external) = (0, false);
            for mut pos in start..end {
                let mut copies = 0;
                loop {
                    let at = doc.element_at_output(pos).unwrap();
                    let element = doc.element(at);
                    let ElementKind::Copy { distance } = element.kind else {
                        elements.insert(at);
                        longest = longest.max(copies);
                        break;
                    };
                    let source = element.output_start + (pos - element.output_start) % distance;
                    copies += 1;
                    match source.checked_sub(distance) {
                        Some(next) => pos = next,
                        None => {
                            external = true;
                            break;
                        }
                    }
                }
            }
            let origins = doc.origins(start..end, &|| true);
            let mut found: Vec<_> = origins.literals.iter().map(|s| s.element).collect();
            found.dedup();
            assert_eq!(found, elements.into_iter().collect::<Vec<_>>());
            assert_eq!((origins.longest_chain, origins.external), (longest, external));
        }
    }
}

#[test]
fn cancelling_stops() {
    let control = Control::default();
    control.cancel();
    let result = Document::parse(Arc::from(gzip(SAMPLE, 6)), None, "", &control);
    assert_eq!(result.err(), Some(ParseError::Cancelled));
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6 * b.abs().max(1.0)
}

/// Checks an analysis against the decompressed bytes it is about, counted in
/// the most direct way.
fn check_analysis(analysis: &Analysis, expected: &[u8]) {
    let count = |byte: u8| expected.iter().filter(|&&b| b == byte).count() as u64;
    let counts: Vec<_> = (0..=255).map(|b| (u64::from(b), count(b))).collect();
    let counts: Vec<_> = counts.into_iter().filter(|&(_, count)| count > 0).collect();
    assert_eq!(analysis.output.iter().collect::<Vec<_>>(), counts);
    assert_eq!(analysis.unknown, 0);

    let stats = &analysis.stats;
    assert_eq!(analysis.copy_lengths.count(), stats.copies);
    assert_eq!(analysis.copy_distances.count(), stats.copies);
    let total = |d: &Distribution| d.iter().map(|(value, count)| value * count).sum::<u64>();
    assert_eq!(total(&analysis.copy_lengths), stats.copy_output);
    assert_eq!(total(&analysis.literal_runs), stats.literal_output);
    assert_eq!(analysis.literals.count(), stats.literal_output);
}

#[test]
fn statistics_match_other_calculations() {
    // Worked out with a few lines of Python.
    let raw_snappy = snap::raw::Encoder::new().compress_vec(SAMPLE).unwrap();
    for file in [gzip(SAMPLE, 0), gzip(SAMPLE, 9), framed_snappy(SAMPLE), raw_snappy] {
        let doc = open(&file, None, "x.snappy").unwrap();
        let analysis = doc.analyse(None, &|| true).unwrap();
        check_analysis(&analysis, SAMPLE);
        assert_eq!((analysis.output.min(), analysis.output.max()), (Some(10), Some(121)));
        assert_eq!(analysis.output.distinct(), 35);
        assert!(close(analysis.output.mean().unwrap(), 87.42574009031611));
        assert!(close(analysis.output.variance().unwrap(), 988.2352029771032));
        assert!(close(analysis.order_0_bits(), 35794.64960404003));
        assert!(close(analysis.order_1_bits(), 15221.722400876999));
        assert_eq!(analysis.stored.count(), file.len() as u64);
    }
}

#[test]
fn statistics_of_parts() {
    // Large enough for several blocks, and for old output to be dropped.
    let content = [text(1_500_000, 41), noise(70_000), text(200_000, 42)].concat();
    let gz = [gzip(&content, 6), gzip(&content[..50_000], 1)].concat();
    let both = [&content[..], &content[..50_000]].concat();
    for (file, expected) in [(gz, &both), (framed_snappy(&content), &content)] {
        let doc = open(&file, None, "").unwrap();
        check_analysis(&doc.analyse(None, &|| true).unwrap(), expected);
        let nodes: Vec<_> = (0..doc.nodes().len() as NodeId)
            .filter(|&id| !doc.node(id).output.is_empty())
            .collect();
        assert!(nodes.len() > 20);
        for &id in nodes.iter().step_by(nodes.len() / 20) {
            let output = &doc.node(id).output;
            let analysis = doc.analyse(Some(id), &|| true).unwrap();
            check_analysis(&analysis, &expected[output.start as usize..output.end as usize]);
        }
    }
}

#[test]
fn statistics_of_unusual_files() {
    // A copy from further back than any encoder goes: 100,000 bytes of noise,
    // of which the first 64 are repeated.
    let mut content = noise(100_000);
    let mut file = vec![0xe0, 0x8d, 0x06, 62 << 2, 0x9f, 0x86, 0x01];
    file.extend(&content);
    file.extend([63 << 2 | 3, 0xa0, 0x86, 0x01, 0x00]);
    content.extend_from_within(..64);
    let doc = open(&file, Some("snappy"), "").unwrap();
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
    let analysis = doc.analyse(None, &|| true).unwrap();
    check_analysis(&analysis, &content);
    assert_eq!(analysis.copy_distances.max(), Some(100_000));

    // Data from a dictionary is counted apart.
    let doc = open(include_bytes!("fixtures/python-dictionary.zlib"), None, "").unwrap();
    let analysis = doc.analyse(None, &|| true).unwrap();
    let missing = doc.preview(0..doc.output_len(), &|| true).iter().filter(|b| b.is_none()).count();
    assert_eq!(analysis.unknown, missing as u64);
    assert_eq!(analysis.output.count() + analysis.unknown, doc.output_len());

    // Damaged and empty files have statistics too.
    let half = gzip(SAMPLE, 6);
    let doc = open(&half[..half.len() / 2], None, "").unwrap();
    let analysis = doc.analyse(None, &|| true).unwrap();
    check_analysis(&analysis, &SAMPLE[..doc.output_len() as usize]);
    let doc = open(&gzip(b"", 6), None, "").unwrap();
    assert_eq!(doc.analyse(None, &|| true).unwrap().order_1_bits(), 0.0);

    let doc = open(&gzip(SAMPLE, 6), None, "").unwrap();
    assert!(doc.analyse(None, &|| false).is_none());
}

const DICTIONARY: &[u8] = include_bytes!("fixtures/dictionary.txt");
const ADLER: u32 = 0x2dbd353d;

#[test]
fn preset_dictionary_can_be_loaded() {
    let doc = open(include_bytes!("fixtures/python-dictionary.zlib"), None, "").unwrap();
    // According to Python.
    assert_eq!(doc.needed_dictionary(), Some(ADLER));
    let control = Control::default();
    let wrong = doc.with_dictionary(DICTIONARY[1..].into(), &control).err();
    assert!(matches!(wrong, Some(DictionaryError::Wrong { expected: ADLER, .. })), "{wrong:?}");
    let missing = doc.phrases(None, 1000, &|| true).unwrap();
    assert!(missing.unknown > 0 && missing.dictionary_uses.is_empty());

    let doc = doc.with_dictionary(DICTIONARY.into(), &control).unwrap();
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
    check_invariants(&doc);
    let expected: Vec<_> = SAMPLE.iter().map(|&b| Some(b)).collect();
    assert_eq!(doc.preview(0..SAMPLE.len() as u64, &|| true), expected);
    check_analysis(&doc.analyse(None, &|| true).unwrap(), SAMPLE);
    let phrases = doc.phrases(None, 1000, &|| true).unwrap();
    assert_eq!(phrases.unknown, 0);
    assert_eq!(phrases.dictionary_uses, dictionary_uses(&doc));
    assert!(phrases.dictionary_uses.iter().any(|&uses| uses > 0));

    let doc = open(&gzip(SAMPLE, 6), None, "").unwrap();
    let error = doc.with_dictionary(DICTIONARY.into(), &control).err();
    assert_eq!(error, Some(DictionaryError::NotNeeded));
}

/// Counts one copied byte at a time how the dictionary is used.
fn dictionary_uses(doc: &Document) -> Vec<u32> {
    let len = doc.dictionary().unwrap().len();
    let mut uses = vec![0; len];
    for (segment, about) in doc.segments().iter().enumerate() {
        for index in 0..about.element_count {
            let element = doc.element(ElementRef { segment: segment as u32, index });
            let ElementKind::Copy { distance } = element.kind else { continue };
            for i in 0..element.output_len.min(distance) {
                let pos = (len as u64 + element.output_start + i) as i64 - distance as i64;
                if pos < len as i64 {
                    uses[pos as usize] += 1;
                }
            }
        }
    }
    uses
}

/// Only the last 32 KiB of a dictionary can be reached.
#[test]
fn large_preset_dictionary() {
    let dictionary = noise(100_000);
    let content = [&dictionary[70_000..90_000], &text(50_000, 9), &dictionary[95_000..]].concat();
    let mut encoder = flate2::Compress::new(Compression::new(9), true);
    encoder.set_dictionary(&dictionary).unwrap();
    let mut file = Vec::with_capacity(200_000);
    let status = encoder.compress_vec(&content, &mut file, flate2::FlushCompress::Finish).unwrap();
    assert_eq!(status, flate2::Status::StreamEnd);
    assert!(file.len() < 40_000, "the dictionary is used");

    let doc = open(&file, Some("zlib"), "").unwrap();
    let doc = doc.with_dictionary(dictionary.into(), &Control::default()).unwrap();
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
    let expected: Vec<_> = content.iter().map(|&b| Some(b)).collect();
    assert_eq!(doc.preview(0..content.len() as u64, &|| true), expected);
    let phrases = doc.phrases(None, 1000, &|| true).unwrap();
    assert_eq!(phrases.dictionary_uses, dictionary_uses(&doc));
}

#[test]
fn phrases_match_plain_counts() {
    let content = text(300_000, 51);
    let two = [gzip(&content, 6), gzip(&content[..90_000], 9)].concat();
    for (file, content) in [
        (two, [&content[..], &content[..90_000]].concat()),
        (framed_snappy(&content), content.clone()),
    ] {
        let doc = open(&file, None, "").unwrap();
        let last = doc.nodes().iter().rposition(|n| n.depth == 0 && !n.output.is_empty());
        for node in [None, last.map(|id| id as NodeId)] {
            let mut counts = std::collections::HashMap::new();
            let mut copies = 0;
            for (segment, about) in doc.segments().iter().enumerate() {
                let id = node.unwrap_or(0);
                if node.is_some() && !(id..doc.node(id).subtree_end).contains(&about.node) {
                    continue;
                }
                for index in 0..about.element_count {
                    let element = doc.element(ElementRef { segment: segment as u32, index });
                    if element.role() == Role::Copy {
                        let output = element.output_start as usize..element.output_end() as usize;
                        let entry =
                            counts.entry(&content[output]).or_insert((0, element.bits.start));
                        entry.0 += 1;
                        copies += 1;
                    }
                }
            }
            let phrases = doc.phrases(node, usize::MAX, &|| true).unwrap();
            assert!(!phrases.is_approximate);
            assert_eq!((phrases.copies, phrases.unknown), (copies, 0));
            assert_eq!(phrases.distinct, counts.len() as u64);
            for list in [&phrases.by_output, &phrases.by_uses] {
                assert_eq!(list.len(), counts.len());
                for phrase in list {
                    assert_eq!(counts[&phrase.bytes[..]], (phrase.uses, phrase.first));
                }
            }
            assert!(phrases.by_output.is_sorted_by(|a, b| a.output() >= b.output()));
            assert!(phrases.by_uses.is_sorted_by(|a, b| a.uses >= b.uses));
            assert_eq!(doc.phrases(node, 5, &|| true).unwrap().by_uses, phrases.by_uses[..5]);
        }
    }
    let doc = open(&gzip(SAMPLE, 6), None, "").unwrap();
    assert!(doc.phrases(None, 5, &|| false).is_none());
}
