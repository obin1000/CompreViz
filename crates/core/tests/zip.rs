//! Checks ZIP files made by other programs, and unusual ones made here.

use std::io::Write;

use compreviz_core::*;
use flate2::Compression;

const SAMPLE: &[u8] = include_bytes!("fixtures/sample.txt");
const WORDS: &[u8] = include_bytes!("fixtures/dictionary.txt");

fn open(data: &[u8]) -> Document {
    let doc = Document::parse(data.into(), None, "", &Control::default()).unwrap();
    assert_eq!(doc.format().id(), "zip");
    check_invariants(&doc);
    doc
}

/// Leaves cover the file, and fields cover the leaves.
fn check_invariants(doc: &Document) {
    let mut at = 0;
    for &id in doc.leaves() {
        let node = doc.node(id);
        assert_eq!(node.bits.start, at, "gap before {}", node.title());
        at = node.bits.end;
        if node.segment.is_none() && !node.bits.is_empty() {
            let fields = doc.fields(id);
            assert_eq!(fields.len(), node.field_count as usize, "{}", node.title());
            let mut field_at = node.bits.start;
            for field in fields {
                assert_eq!(field.bits.start, field_at, "gap before {}", field.name);
                field_at = field.bits.end;
            }
            assert_eq!(field_at, node.bits.end, "{}", node.title());
        }
    }
    assert_eq!(at, doc.total_bits());
    let mut output = 0;
    for (segment, about) in doc.segments().iter().enumerate() {
        assert_eq!(about.output.start, output);
        output = about.output.end;
        let last = ElementRef { segment: segment as u32, index: about.element_count - 1 };
        assert_eq!(doc.element(last).output_end(), output);
    }
    assert_eq!(output, doc.output_len());
}

/// The names and contents of the entries.
fn contents(doc: &Document) -> Vec<(String, Vec<u8>)> {
    let entries = doc.nodes().iter().filter(|node| node.label == "Entry" && node.depth == 0);
    entries
        .map(|node| {
            let bytes = doc.preview(node.output.clone(), &|| true);
            (node.detail.to_string(), bytes.into_iter().map(|b| b.expect("known")).collect())
        })
        .collect()
}

fn messages(doc: &Document) -> Vec<&str> {
    doc.diagnostics().iter().map(|d| d.message.as_str()).collect()
}

#[track_caller]
fn assert_reports(doc: &Document, expected: &[&str]) {
    let found = messages(doc);
    assert_eq!(found.len(), expected.len(), "{found:?}");
    for (found, expected) in found.iter().zip(expected) {
        assert!(found.contains(expected), "{found:?} does not contain {expected:?}");
    }
}

fn field(doc: &Document, label: &str, name: &str) -> String {
    let mut nodes = 0..doc.nodes().len() as NodeId;
    let id = nodes.find(|&id| doc.node(id).label == label).expect("there is such a part");
    let fields = doc.fields(id);
    fields.into_iter().find(|field| field.name == name).expect("there is such a field").value
}

#[test]
fn files_from_other_programs() {
    let file = |name: &str, bytes: &[u8]| (name.to_owned(), bytes.to_vec());
    let cases: [(&[u8], _); 4] = [
        (
            include_bytes!("fixtures/explorer.zip"),
            vec![file("sample.txt", SAMPLE), file("map/café.txt", WORDS)],
        ),
        (
            include_bytes!("fixtures/powershell5.zip"),
            vec![file("map\\café.txt", WORDS), file("empty.txt", b""), file("sample.txt", SAMPLE)],
        ),
        (
            include_bytes!("fixtures/powershell7.zip"),
            vec![file("map/café.txt", WORDS), file("empty.txt", b""), file("sample.txt", SAMPLE)],
        ),
        (
            include_bytes!("fixtures/tar.zip"),
            vec![
                file("empty.txt", b""),
                file("map/", b""),
                file("sample.txt", SAMPLE),
                file("map/café.txt", WORDS),
            ],
        ),
    ];
    for (data, expected) in cases {
        let doc = open(data);
        assert_reports(&doc, &[]);
        assert_eq!(contents(&doc), expected);
    }

    // ZIP64, data descriptors, a comment and a method that is not supported.
    let doc = open(include_bytes!("fixtures/python.zip"));
    assert_reports(&doc, &["Compression method 12 (bzip2) is not supported."]);
    assert_eq!(
        contents(&doc),
        [
            file("stream.txt", SAMPLE),
            file("stored.txt", WORDS),
            file("empty/", b""),
            file("café.bz2.txt", b""),
        ]
    );
    assert_eq!(field(&doc, "End record", "Comment"), "Made with Python");
    assert_eq!(field(&doc, "Header", "Modification time"), "2024-05-06 07:08:10, local time");
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), Compression::new(6));
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// How an archive is written.
#[derive(Clone, Copy, Default)]
struct Style {
    is_64: bool,
    has_descriptor: bool,
    has_signature: bool,
    is_stored: bool,
    /// Offsets count from the start of the file, not of the archive.
    counts_prefix: bool,
}

struct Archive {
    bytes: Vec<u8>,
    /// Where each entry, the central directory and the end record are.
    entries: Vec<usize>,
    directory: usize,
    end: usize,
}

fn archive(files: &[(&str, &[u8])], prefix: &[u8], style: Style) -> Archive {
    let mut out = prefix.to_vec();
    let base = if style.counts_prefix { 0 } else { prefix.len() };
    let mut entries = Vec::new();
    let mut central = Vec::new();
    let full = [0xff; 4];
    for (name, content) in files {
        let data = if style.is_stored { content.to_vec() } else { deflate(content) };
        let crc = crc32fast::hash(content).to_le_bytes();
        let (size, len) = (content.len() as u64, data.len() as u64);
        let offset = out.len() - base;
        entries.push(out.len());
        let flags = if style.has_descriptor { 8u16 } else { 0 };
        let method = if style.is_stored { 0u16 } else { 8 };
        let mut common = Vec::new();
        common.extend(45u16.to_le_bytes());
        common.extend(flags.to_le_bytes());
        common.extend(method.to_le_bytes());
        common.extend([0; 4]);
        let narrow = |value: u64| (value as u32).to_le_bytes();

        out.extend(b"PK\x03\x04");
        out.extend(&common);
        if style.has_descriptor {
            out.extend([0; 12]);
        } else {
            out.extend(crc);
            out.extend(if style.is_64 { full } else { narrow(len) });
            out.extend(if style.is_64 { full } else { narrow(size) });
        }
        let extra_64 = style.is_64 && !style.has_descriptor;
        out.extend((name.len() as u16).to_le_bytes());
        out.extend((if extra_64 { 20u16 } else { 0 }).to_le_bytes());
        out.extend(name.as_bytes());
        if extra_64 {
            out.extend([1, 0, 16, 0]);
            out.extend(size.to_le_bytes());
            out.extend(len.to_le_bytes());
        }
        out.extend(&data);
        if style.has_descriptor {
            if style.has_signature {
                out.extend(b"PK\x07\x08");
            }
            out.extend(crc);
            for value in [len, size] {
                out.extend(&value.to_le_bytes()[..if style.is_64 { 8 } else { 4 }]);
            }
        }

        central.extend(b"PK\x01\x02\x2d\x00");
        central.extend(&common);
        central.extend(crc);
        central.extend(if style.is_64 { full } else { narrow(len) });
        central.extend(if style.is_64 { full } else { narrow(size) });
        central.extend((name.len() as u16).to_le_bytes());
        central.extend((if style.is_64 { 28u16 } else { 0 }).to_le_bytes());
        central.extend([0; 10]);
        central.extend(if style.is_64 { full } else { narrow(offset as u64) });
        central.extend(name.as_bytes());
        if style.is_64 {
            central.extend([1, 0, 24, 0]);
            for value in [size, len, offset as u64] {
                central.extend(value.to_le_bytes());
            }
        }
    }
    let directory = out.len();
    let (count, size, offset) = (files.len() as u64, central.len() as u64, directory - base);
    out.extend(central);
    if style.is_64 {
        let at = out.len() - base;
        out.extend(b"PK\x06\x06");
        out.extend(44u64.to_le_bytes());
        out.extend([45, 0, 45, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        for value in [count, count, size, offset as u64] {
            out.extend(value.to_le_bytes());
        }
        out.extend(b"PK\x06\x07\0\0\0\0");
        out.extend((at as u64).to_le_bytes());
        out.extend(1u32.to_le_bytes());
    }
    let end = out.len();
    out.extend(b"PK\x05\x06\0\0\0\0");
    if style.is_64 {
        out.extend([0xff; 12]);
    } else {
        out.extend((count as u16).to_le_bytes());
        out.extend((count as u16).to_le_bytes());
        out.extend((size as u32).to_le_bytes());
        out.extend((offset as u32).to_le_bytes());
    }
    out.extend([0; 2]);
    Archive { bytes: out, entries, directory, end }
}

const FILES: [(&str, &[u8]); 4] =
    [("a.txt", SAMPLE), ("nothing", b""), ("map/b.txt", WORDS), ("c", b"PK\x03\x04 is no header")];

fn owned(files: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
    files.iter().map(|(name, content)| (name.to_string(), content.to_vec())).collect()
}

#[test]
fn every_way_to_write_an_archive() {
    for i in 0..32 {
        let style = Style {
            is_64: i & 1 != 0,
            has_descriptor: i & 2 != 0,
            has_signature: i & 4 != 0,
            is_stored: i & 8 != 0,
            counts_prefix: i & 16 != 0,
        };
        let doc = open(&archive(&FILES, b"", style).bytes);
        assert_reports(&doc, &[]);
        assert_eq!(contents(&doc), owned(&FILES), "{i}");

        let doc = open(&archive(&FILES, b"MZ, a program", style).bytes);
        assert_reports(&doc, &["13 bytes here are not part of the archive."]);
        assert_eq!(contents(&doc), owned(&FILES), "{i}");
    }
    let empty = open(&archive(&[], b"", Style::default()).bytes);
    assert_reports(&empty, &[]);
    assert_eq!(empty.output_len(), 0);
}

/// Without the directory, entries are found from the start, unless only the
/// missing part knows their size.
#[test]
fn archives_that_are_cut_off() {
    for i in 0..8 {
        let style = Style {
            is_64: i & 1 != 0,
            has_descriptor: i & 2 != 0,
            has_signature: true,
            is_stored: i & 4 != 0,
            ..Style::default()
        };
        let whole = archive(&FILES, b"", style);
        for end in [whole.directory, whole.end] {
            let doc = open(&whole.bytes[..end]);
            if style.is_stored && style.has_descriptor {
                assert_reports(&doc, &["There is no end record", "is not known"]);
            } else {
                assert_reports(&doc, &["There is no end record"]);
                assert_eq!(contents(&doc), owned(&FILES));
            }
        }
        for end in 4..whole.bytes.len() {
            let doc = open(&whole.bytes[..end]);
            assert!(!doc.diagnostics().is_empty(), "{end}");
        }
    }
}

#[test]
fn damage_stays_in_one_entry() {
    let whole = archive(&FILES, b"", Style::default());
    let mut data = whole.bytes.clone();
    // An invalid block type, right after the header and the name.
    data[whole.entries[0] + 35] = 0xff;
    let doc = open(&data);
    assert_reports(&doc, &["Block type 3"]);
    assert_eq!(contents(&doc)[1..], owned(&FILES)[1..]);

    let change = |at: usize| {
        let mut data = whole.bytes.clone();
        data[at] ^= 1;
        data
    };
    let (entry, central, end) = (whole.entries[0], whole.directory, whole.end);
    let cases: [(usize, &[&str]); 8] = [
        (entry + 14, &["CRC-32 is", "at the entry itself"]),
        (entry + 22, &["Uncompressed size is given as 7973", "at the entry itself"]),
        (entry + 18, &["Compressed size is"]),
        (entry + 30, &["File name is a.txt here, but `.txt"]),
        (central + 16, &["CRC-32 is"]),
        (central + 24, &["Uncompressed size is 7973 here, but 7972"]),
        (central + 42, &["not part of the archive", "There is no entry at offset 0x1"]),
        (end + 10, &["The archive should have 5 entries, but has 4"]),
    ];
    for (at, expected) in cases {
        let doc = open(&change(at));
        assert_reports(&doc, expected);
        assert_eq!(contents(&doc).last(), owned(&FILES).last());
        for problem in doc.diagnostics() {
            assert!(doc.leaf_index_at(problem.bit).is_some());
        }
    }

    let mut encrypted = whole.bytes.clone();
    encrypted[entry + 6] |= 1;
    assert_reports(&open(&encrypted), &["This entry is encrypted."]);
    let mut other = [&whole.bytes[..], b"more"].concat();
    assert_reports(&open(&other), &["4 bytes follow"]);
    // Two entries that claim the same data.
    other.truncate(whole.bytes.len());
    other[central + 46 + 5 + 42..][..4].fill(0);
    assert_reports(&open(&other), &["not part of the archive", "overlaps"]);
}

/// Each place is read once, however many entries point to it.
#[test]
fn many_entries_in_one_place() {
    const COUNT: usize = 200_000;
    // A header whose name does not fit, so that nothing is read there.
    let mut data = b"PK\x03\x04".to_vec();
    data.extend([0xff; 26]);
    let start = data.len() as u32;
    let mut central = [0; 46];
    central[..4].copy_from_slice(b"PK\x01\x02");
    data.extend(central.repeat(COUNT));
    data.extend(b"PK\x05\x06\0\0\0\0");
    data.extend([COUNT as u16; 2].map(u16::to_le_bytes).as_flattened());
    data.extend((46 * COUNT as u32).to_le_bytes());
    data.extend(start.to_le_bytes());
    data.extend([0; 2]);
    let doc = Document::parse(data.into(), None, "", &Control::default()).unwrap();
    assert!(messages(&doc)[0].contains("The header of this entry is cut off"));
    assert!(messages(&doc).iter().any(|message| message.contains("overlaps")));
}

/// Positions and copies are about one entry, not the whole archive.
#[test]
fn entries_are_separate() {
    let files = [("first", SAMPLE), ("second", SAMPLE)];
    let doc = open(&archive(&files, b"", Style::default()).bytes);
    let len = SAMPLE.len() as u64;
    assert_eq!(doc.output_len(), 2 * len);
    assert_eq!(doc.file_start(0), 0);
    assert_eq!(doc.file_start(len - 1), 0);
    assert_eq!(doc.file_start(len), len);
    assert_eq!(doc.file_start(2 * len - 1), len);
    assert!(doc.segments().iter().any(|segment| segment.history_start == len));
    let second = doc.nodes().iter().position(|node| node.detail == "second").unwrap();
    let analysis = doc.analyse(Some(second as NodeId), &|| true).unwrap();
    assert_eq!(analysis.output.count(), len);
    assert_eq!(analysis.unknown, 0);
}

#[test]
fn random_damage() {
    let mut state = 88172645463325252u64;
    let mut random = move |limit: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % limit as u64) as usize
    };
    let files: Vec<_> = (0..8)
        .map(|i| {
            let style = Style {
                is_64: i & 1 != 0,
                has_descriptor: i & 2 != 0,
                has_signature: i & 4 != 0,
                is_stored: i == 5,
                counts_prefix: false,
            };
            archive(&[("a", &SAMPLE[..700]), ("b/", b""), ("c", WORDS)], b"", style)
        })
        .chain([])
        .collect();
    for round in 0..12_000 {
        let whole = &files[round % files.len()];
        let mut data = whole.bytes.clone();
        for _ in 0..1 + random(4) {
            // Mostly in the headers, where the rules are.
            let at = match random(4) {
                0 => random(data.len()),
                1 => whole.entries[random(3)] + random(60),
                2 => whole.directory + random(data.len() - whole.directory),
                _ => whole.end - random(80).min(whole.end),
            };
            let at = at.min(data.len() - 1);
            data[at] = match random(4) {
                0 => 0,
                1 => 0xff,
                2 => data[random(data.len())],
                _ => random(256) as u8,
            };
        }
        if random(4) == 0 {
            data.truncate(1 + random(data.len()));
        }
        let format = format_by_id("zip");
        let doc = Document::parse(data.into(), format, "", &Control::default()).unwrap();
        check_invariants(&doc);
        doc.preview(0..doc.output_len().min(500), &|| true);
    }
}
