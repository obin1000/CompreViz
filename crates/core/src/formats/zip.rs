//! ZIP, as described in PKWARE's APPNOTE.TXT.
//!
//! The central directory at the end says where the entries are. Without it,
//! they are read one after the other from the start of the file.

use super::deflate::{self, Checksum};
use super::gzip::utc;
use super::sealed::Codec;
use super::{ByteFields, Format, Match, le_u16, le_u32};
use crate::document::{Builder, Stop};
use crate::model::*;

const LOCAL: &[u8] = b"PK\x03\x04";
const CENTRAL: &[u8] = b"PK\x01\x02";
const DESCRIPTOR: &[u8] = b"PK\x07\x08";
const END: &[u8] = b"PK\x05\x06";
const END_64: &[u8] = b"PK\x06\x06";
const LOCATOR_64: &[u8] = b"PK\x06\x07";

/// Lengths without names, comments and extra fields.
const LOCAL_LEN: usize = 30;
const CENTRAL_LEN: usize = 46;
const END_LEN: usize = 22;
const END_64_LEN: usize = 56;
const LOCATOR_64_LEN: usize = 20;

const ENCRYPTED: u16 = 1;
const HAS_DESCRIPTOR: u16 = 1 << 3;
const UTF_8: u16 = 1 << 11;

const STORED: u16 = 0;
const DEFLATE: u16 = 8;

const ZIP64_EXTRA: u16 = 1;

/// The upper half of code page 437, which names are in without further notice.
const CODE_PAGE_437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

pub struct Zip;

fn le_u64(data: &[u8], at: usize) -> u64 {
    u64::from(le_u32(data, at)) | u64::from(le_u32(data, at + 4)) << 32
}

fn bit(byte: usize) -> u64 {
    byte as u64 * 8
}

fn has(data: &[u8], at: usize, signature: &[u8]) -> bool {
    data.get(at..).is_some_and(|rest| rest.starts_with(signature))
}

/// What a header says about its entry.
#[derive(Clone, Copy)]
struct Header<'a> {
    flags: u16,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    name: &'a [u8],
    /// Where the local header is. Only in the central directory.
    offset: u64,
    /// Length of the header itself.
    len: usize,
}

impl Header<'_> {
    fn name(&self) -> String {
        decode_text(self.name, self.flags)
    }
}

fn read_local(data: &[u8], at: usize) -> Option<Header<'_>> {
    let h = data.get(at..at.checked_add(LOCAL_LEN)?)?;
    if !h.starts_with(LOCAL) {
        return None;
    }
    let (name_len, extra_len) = (le_u16(h, 26) as usize, le_u16(h, 28) as usize);
    let len = LOCAL_LEN + name_len + extra_len;
    let rest = data.get(at + LOCAL_LEN..at + len)?;
    let (name, extra) = rest.split_at(name_len);
    let [size, compressed] =
        with_zip64([le_u32(h, 22).into(), le_u32(h, 18).into()], u64::from(u32::MAX), extra);
    Some(Header {
        flags: le_u16(h, 6),
        method: le_u16(h, 8),
        crc: le_u32(h, 14),
        compressed,
        size,
        name,
        offset: 0,
        len,
    })
}

fn read_central(data: &[u8], at: usize) -> Option<Header<'_>> {
    let h = data.get(at..at.checked_add(CENTRAL_LEN)?)?;
    if !h.starts_with(CENTRAL) {
        return None;
    }
    let [name_len, extra_len, comment_len] = [28, 30, 32].map(|at| le_u16(h, at) as usize);
    let len = CENTRAL_LEN + name_len + extra_len + comment_len;
    let rest = data.get(at + CENTRAL_LEN..at + len)?;
    let (name, rest) = rest.split_at(name_len);
    let [size, compressed, offset] = with_zip64(
        [le_u32(h, 24).into(), le_u32(h, 20).into(), le_u32(h, 42).into()],
        u64::from(u32::MAX),
        &rest[..extra_len],
    );
    Some(Header {
        flags: le_u16(h, 8),
        method: le_u16(h, 10),
        crc: le_u32(h, 16),
        compressed,
        size,
        name,
        offset,
        len,
    })
}

/// Replaces values that did not fit by the ones in the ZIP64 extra field,
/// which holds only those, in this order.
fn with_zip64<const N: usize>(mut values: [u64; N], full: u64, extra: &[u8]) -> [u64; N] {
    let Some((_, _, large)) = extra_records(extra).find(|(_, id, _)| *id == ZIP64_EXTRA) else {
        return values;
    };
    let mut large = large.as_chunks::<8>().0.iter();
    for value in values.iter_mut().filter(|value| **value == full) {
        let Some(stored) = large.next() else { break };
        *value = u64::from_le_bytes(*stored);
    }
    values
}

/// The position, kind and contents of each complete extra field.
fn extra_records(extra: &[u8]) -> impl Iterator<Item = (usize, u16, &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let start = at;
        let head = extra.get(start..start + 4)?;
        let end = start + 4 + le_u16(head, 2) as usize;
        let contents = extra.get(start + 4..end)?;
        at = end;
        Some((start, le_u16(head, 0), contents))
    })
}

fn decode_text(bytes: &[u8], flags: u16) -> String {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) if flags & UTF_8 != 0 => String::from_utf8_lossy(bytes).into_owned(),
        Err(_) => {
            let upper: Vec<char> = CODE_PAGE_437.chars().collect();
            let decode = |&byte: &u8| match byte {
                0..128 => byte as char,
                _ => upper[byte as usize - 128],
            };
            bytes.iter().map(decode).collect()
        }
    };
    if !text.contains(char::is_control) {
        return text;
    }
    let escape =
        |c: char| if c.is_control() { c.escape_default().collect() } else { c.to_string() };
    text.chars().map(escape).collect()
}

/// The last record of the file. Its comment should reach the end of the file,
/// but other data can follow.
fn find_end(data: &[u8]) -> Option<usize> {
    let last = data.len().checked_sub(END_LEN)?;
    let first = last.saturating_sub(usize::from(u16::MAX));
    let mut fallback = None;
    for at in (first..=last).rev().filter(|&at| has(data, at, END)) {
        let end = at + END_LEN + le_u16(data, at + 20) as usize;
        if end == data.len() {
            return Some(at);
        }
        if end < data.len() && fallback.is_none() {
            fallback = Some(at);
        }
    }
    fallback
}

struct Directory<'a> {
    start: usize,
    /// The headers and where they are.
    headers: Vec<(usize, Header<'a>)>,
    /// How much data there is before the archive. Offsets do not count it.
    base: usize,
    end: usize,
    end_64: Option<usize>,
    /// The number of entries according to the end record.
    count: u64,
}

fn read_directory(data: &[u8]) -> Result<Directory<'_>, (u64, String)> {
    let end = find_end(data).ok_or_else(|| {
        (bit(data.len()), "There is no end record. The file may be cut off.".into())
    })?;
    let mut count = u64::from(le_u16(data, end + 10));
    let mut size = u64::from(le_u32(data, end + 12));
    let mut offset = u64::from(le_u32(data, end + 16));
    if le_u16(data, end + 4) != 0 && le_u16(data, end + 4) != u16::MAX {
        let message = "This is one part of an archive that is split over several files.";
        return Err((bit(end + 4), message.into()));
    }

    let mut end_64 = None;
    if let Some(locator) = end.checked_sub(LOCATOR_64_LEN).filter(|&at| has(data, at, LOCATOR_64)) {
        let is_record = |at: &usize| {
            has(data, *at, END_64) && at.checked_add(END_64_LEN).is_some_and(|end| end <= locator)
        };
        // Data before the archive makes the stated offset wrong.
        let stated = usize::try_from(le_u64(data, locator + 8)).ok();
        let usual = locator.checked_sub(END_64_LEN);
        end_64 = stated.filter(is_record).or(usual.filter(is_record));
        if let Some(at) = end_64 {
            count = le_u64(data, at + 32);
            size = le_u64(data, at + 40);
            offset = le_u64(data, at + 48);
        }
    }

    let tail = end_64.unwrap_or(end);
    let is_start =
        |at: &usize| *at <= tail && (has(data, *at, CENTRAL) || count == 0 && *at == tail);
    let before_tail = usize::try_from(size).ok().and_then(|size| tail.checked_sub(size));
    let stated = usize::try_from(offset).ok();
    let start = before_tail.filter(is_start).or(stated.filter(is_start)).ok_or_else(|| {
        let message = format!("There is no central directory at offset {offset:#x}.");
        (bit(end + 16), message)
    })?;
    let mut headers = Vec::new();
    let mut at = start;
    while let Some(header) = read_central(&data[..tail], at) {
        headers.push((at, header));
        at += header.len;
    }
    let base = stated.and_then(|stated| start.checked_sub(stated)).unwrap_or(0);
    Ok(Directory { start, headers, base, end, end_64, count })
}

/// What an entry says about its data, to compare with the central directory.
struct Stated {
    crc: u32,
    compressed: u64,
    size: u64,
}

/// Adds an entry whose header is at the current position. It must end at
/// `limit` at the latest.
fn entry(
    b: &mut Builder,
    ordinal: u32,
    limit: usize,
    central: Option<&Header>,
) -> Result<Option<Stated>, Stop> {
    let whole = b.data;
    let start = (b.position() / 8) as usize;
    let Some(local) = read_local(&whole[..limit], start) else {
        return Err(Stop::corrupt(bit(start), "The header of this entry is cut off."));
    };
    let depth = b.depth();
    b.open("Entry", Some(ordinal), local.name())?;
    b.start_file();
    let data_start = start + local.len;
    let count = local_fields(whole, start).len() as u32;
    b.leaf("Header", Tag::ZipLocal, Role::Framing, bit(data_start), count);

    let has_descriptor = local.flags & HAS_DESCRIPTOR != 0;
    let known = match central {
        Some(central) => Some(central.compressed),
        None => (!has_descriptor || local.compressed > 0).then_some(local.compressed),
    };
    let available = (limit - data_start) as u64;
    if let Some(known) = known.filter(|&known| known > available) {
        b.diagnose(
            Severity::Error,
            bit(data_start),
            format!(
                "This entry should have {known} bytes of data, but there are only {available}."
            ),
        );
    }
    let mut data_end = data_start + known.unwrap_or(available).min(available) as usize;

    let output_start = b.output;
    // Unknown if the data cannot be decompressed.
    let mut actual = None;
    let is_encrypted = local.flags & ENCRYPTED != 0;
    if !is_encrypted && local.method == DEFLATE && known != Some(0) {
        b.data = &whole[..data_end];
        let crc = Checksum::Crc32(crc32fast::Hasher::new());
        let result = deflate::parse_stream(b, bit(data_start), crc, false);
        b.data = whole;
        match result {
            Ok((end, crc)) => {
                actual = crc;
                let end = (end / 8) as usize;
                if known.is_none() {
                    data_end = end;
                } else if end < data_end {
                    let unused = data_end - end;
                    let message = format!("The compressed data ends {unused} bytes early.");
                    b.diagnose(Severity::Error, bit(end), message);
                    b.leaf("Unused data", Tag::Opaque, Role::Error, bit(data_end), 1);
                }
            }
            Err(Stop::Corrupt { bit: at, message }) if known.is_some() => {
                b.diagnose(Severity::Error, at, message);
                b.close_to(depth + 1);
                b.leaf("Unparsed data", Tag::Opaque, Role::Error, bit(data_end), 1);
            }
            Err(stop) => return Err(stop),
        }
    } else if known.is_none() {
        let message = "Without a central directory, the size of this entry is not known.";
        return Err(Stop::corrupt(bit(data_start), message));
    } else if is_encrypted || !matches!(local.method, STORED | DEFLATE) {
        if data_end > data_start {
            let (label, message) = if is_encrypted {
                ("Encrypted data", "This entry is encrypted.".to_owned())
            } else {
                let method = method_name(local.method);
                ("Compressed data", format!("Compression method {method} is not supported."))
            };
            b.diagnose(Severity::Warning, bit(data_start), message);
            b.leaf(label, Tag::Opaque, Role::Error, bit(data_end), 1);
        }
    } else {
        if data_end > data_start {
            deflate::stored(b, data_start, data_end)?;
        }
        actual = Some(crc32fast::hash(&whole[data_start..data_end]));
    }

    let compressed = (data_end - data_start) as u64;
    let size = b.output - output_start;
    let mut stated = Stated { crc: local.crc, compressed: local.compressed, size: local.size };
    let mut places = [start + 14, start + 22];
    if has_descriptor {
        let size = actual.map(|_| size);
        let Some(len) = descriptor_len(&whole[..limit], data_end, compressed, size) else {
            b.diagnose(Severity::Error, bit(data_end), "The data descriptor is missing.");
            b.close();
            return Ok(None);
        };
        let count = descriptor_fields(whole, data_end, len).len() as u32;
        let end = bit(data_end + len);
        b.leaf("Data descriptor", Tag::ZipDescriptor, Role::Checksum, end, count);
        let (at, wide) = descriptor_layout(data_end, len);
        stated = Stated {
            crc: le_u32(whole, at),
            compressed: if wide { le_u64(whole, at + 4) } else { le_u32(whole, at + 4).into() },
            size: if wide { le_u64(whole, at + 12) } else { le_u32(whole, at + 8).into() },
        };
        places = [at, at + if wide { 12 } else { 8 }];
    }
    if let Some(crc) = actual {
        if crc != stated.crc {
            let message = format!("CRC-32 is {:#010x}, but the data has {crc:#010x}.", stated.crc);
            b.diagnose(Severity::Error, bit(places[0]), message);
        }
        if size != stated.size {
            let message = format!(
                "Uncompressed size is given as {}, but the data has {size} bytes.",
                stated.size
            );
            b.diagnose(Severity::Error, bit(places[1]), message);
        }
    }
    b.close();
    Ok(Some(stated))
}

/// Where the values of a descriptor start, after an optional signature, and
/// whether its sizes take 8 bytes.
fn descriptor_layout(at: usize, len: usize) -> (usize, bool) {
    (if matches!(len, 16 | 24) { at + 4 } else { at }, len >= 20)
}

/// A descriptor does not say which of its four forms it has, so this looks
/// for one that fits the data and what comes next.
fn descriptor_len(data: &[u8], at: usize, compressed: u64, size: Option<u64>) -> Option<usize> {
    let has_signature = has(data, at, DESCRIPTOR);
    let fits = |&len: &usize| {
        if data.len() < at + len || matches!(len, 16 | 24) && !has_signature {
            return false;
        }
        let (at, wide) = descriptor_layout(at, len);
        let (stated, stated_size) = if wide {
            (le_u64(data, at + 4), le_u64(data, at + 12))
        } else {
            (le_u32(data, at + 4).into(), le_u32(data, at + 8).into())
        };
        stated == compressed && size.is_none_or(|size| size == stated_size)
    };
    let ends_well = |&len: &usize| data.len() == at + len || has(data, at + len, b"PK");
    let fitting: Vec<_> = [16, 24, 12, 20].into_iter().filter(fits).collect();
    let best = fitting.iter().copied().find(ends_well).or(fitting.first().copied());
    // One with wrong values is still better than none.
    best.or((has_signature && data.len() >= at + 16).then_some(16))
}

/// Adds what is between the known parts of the file.
fn other_data(b: &mut Builder, end: usize) {
    let start = (b.position() / 8) as usize;
    if start >= end {
        return;
    }
    if b.data[start..end].iter().all(|&byte| byte == 0) {
        b.leaf("Zero padding", Tag::Opaque, Role::Padding, bit(end), 1);
        return;
    }
    let message = format!("{} bytes here are not part of the archive.", end - start);
    b.diagnose(Severity::Warning, bit(start), message);
    b.leaf("Other data", Tag::Opaque, Role::Error, bit(end), 1);
}

fn central_leaf(b: &mut Builder, at: usize, header: &Header) {
    let count = central_fields(b.data, at).len() as u32;
    let end = bit(at + header.len);
    if let Some(node) = b.leaf("Entry", Tag::ZipCentral, Role::Framing, end, count) {
        node.detail = header.name().into();
    }
}

/// Adds the last record and what follows it.
fn end_record(b: &mut Builder, at: usize) {
    let comment = le_u16(b.data, at + 20) as usize;
    let end = bit(at + END_LEN + comment);
    let count = end_fields(b.data, at).len() as u32;
    b.leaf("End record", Tag::ZipEnd, Role::Framing, end, count);
    deflate::trailing(b, end);
}

fn end_64_len(data: &[u8], at: usize) -> usize {
    usize::try_from(le_u64(data, at + 4)).unwrap_or(usize::MAX).saturating_add(12)
}

fn end_64_record(b: &mut Builder, at: usize, limit: usize) {
    let len = end_64_len(b.data, at).clamp(END_64_LEN, limit - at);
    let count = end_64_fields(b.data, at, len).len() as u32;
    b.leaf("ZIP64 end record", Tag::ZipEnd64, Role::Framing, bit(at + len), count);
}

fn locator_64(b: &mut Builder, at: usize) {
    let count = locator_64_fields(b.data, at).len() as u32;
    let end = bit(at + LOCATOR_64_LEN);
    b.leaf("ZIP64 locator", Tag::ZipLocator64, Role::Framing, end, count);
}

fn parse_with_directory(b: &mut Builder, directory: &Directory) -> Result<(), Stop> {
    let data = b.data;
    let position = |header: &Header| {
        let at = usize::try_from(header.offset).ok()?.checked_add(directory.base)?;
        (at < directory.start && has(data, at, LOCAL)).then_some(at)
    };
    let mut places: Vec<_> = directory
        .headers
        .iter()
        .enumerate()
        .filter_map(|(index, (_, header))| Some((position(header)?, index)))
        .collect();
    places.sort_unstable();

    let mut found: Vec<Option<(Header, Option<Stated>)>> = Vec::new();
    found.resize_with(directory.headers.len(), || None);
    let mut overlapping = vec![false; directory.headers.len()];
    for (i, &(at, index)) in places.iter().enumerate() {
        let is_repeated = i > 0 && places[i - 1].0 == at;
        if is_repeated || bit(at) < b.position() {
            overlapping[index] = true;
            continue;
        }
        other_data(b, at);
        let next = places[i + 1..].iter().map(|place| place.0).find(|&next| next > at);
        let limit = next.unwrap_or(directory.start);
        let (_, central) = &directory.headers[index];
        match entry(b, i as u32 + 1, limit, Some(central)) {
            Ok(stated) => found[index] = read_local(data, at).map(|local| (local, stated)),
            Err(Stop::Corrupt { bit, message }) => b.diagnose(Severity::Error, bit, message),
            Err(stop) => return Err(stop),
        }
    }
    other_data(b, directory.start);

    if !directory.headers.is_empty() {
        b.open("Central directory", None, "")?;
        for (index, (at, header)) in directory.headers.iter().enumerate() {
            central_leaf(b, *at, header);
            match &found[index] {
                Some((local, stated)) => compare(b, *at, header, local, stated.as_ref()),
                None if overlapping[index] => b.diagnose(
                    Severity::Error,
                    bit(at + 42),
                    "This entry overlaps with another one.",
                ),
                None if position(header).is_none() => b.diagnose(
                    Severity::Error,
                    bit(at + 42),
                    format!("There is no entry at offset {:#x}.", header.offset),
                ),
                None => {}
            }
        }
        b.close();
    }
    let actual = directory.headers.len() as u64;
    if directory.count != actual {
        let at = directory.end_64.map_or(directory.end + 10, |at| at + 32);
        let message =
            format!("The archive should have {} entries, but has {actual}.", directory.count);
        b.diagnose(Severity::Error, bit(at), message);
    }
    if let Some(at) = directory.end_64 {
        other_data(b, at);
        let locator = directory.end - LOCATOR_64_LEN;
        end_64_record(b, at, locator);
        other_data(b, locator);
        locator_64(b, locator);
    }
    other_data(b, directory.end);
    end_record(b, directory.end);
    Ok(())
}

/// Reports where the central directory and an entry contradict each other.
fn compare(b: &mut Builder, at: usize, central: &Header, local: &Header, stated: Option<&Stated>) {
    let mut differs = |offset: usize, what: &str, here: String, there: String| {
        if here != there {
            let message = format!("{what} is {here} here, but {there} at the entry itself.");
            b.diagnose(Severity::Error, bit(at + offset), message);
        }
    };
    let method = |header: &Header| method_name(header.method);
    differs(10, "Compression method", method(central), method(local));
    if central.name != local.name {
        differs(CENTRAL_LEN, "File name", central.name(), local.name());
    }
    let Some(stated) = stated else { return };
    differs(16, "CRC-32", format!("{:#010x}", central.crc), format!("{:#010x}", stated.crc));
    let (here, there) = (central.compressed.to_string(), stated.compressed.to_string());
    differs(20, "Compressed size", here, there);
    differs(24, "Uncompressed size", central.size.to_string(), stated.size.to_string());
}

fn parse_in_order(b: &mut Builder) -> Result<(), Stop> {
    let data = b.data;
    let mut ordinal = 0;
    let depth = b.depth();
    loop {
        let at = (b.position() / 8) as usize;
        let is_complete = |len: usize| data.len() - at >= len;
        if has(data, at, CENTRAL)
            && let Some(header) = read_central(data, at)
        {
            if b.depth() == depth {
                b.open("Central directory", None, "")?;
            }
            central_leaf(b, at, &header);
            continue;
        }
        b.close_to(depth);
        if at == data.len() {
            return Ok(());
        } else if has(data, at, LOCAL) {
            ordinal += 1;
            entry(b, ordinal, data.len(), None)?;
        } else if has(data, at, END_64) && is_complete(END_64_LEN) {
            end_64_record(b, at, data.len());
        } else if has(data, at, LOCATOR_64) && is_complete(LOCATOR_64_LEN) {
            locator_64(b, at);
        } else if has(data, at, END)
            && is_complete(END_LEN)
            && is_complete(END_LEN + le_u16(data, at + 20) as usize)
        {
            end_record(b, at);
            return Ok(());
        } else {
            return Err(Stop::corrupt(bit(at), "There is no complete ZIP record here."));
        }
    }
}

fn method_name(method: u16) -> String {
    let name = match method {
        0 => "stored",
        1 => "Shrink",
        2..=5 => "Reduce",
        6 => "Implode",
        8 => "deflate",
        9 => "Deflate64",
        10 => "PKWARE DCL Implode",
        12 => "bzip2",
        14 => "LZMA",
        18 => "IBM TERSE",
        19 => "IBM LZ77",
        20 | 93 => "Zstandard",
        94 => "MP3",
        95 => "XZ",
        96 => "JPEG",
        97 => "WavPack",
        98 => "PPMd",
        99 => "AES encryption",
        _ => "unknown",
    };
    format!("{method} ({name})")
}

fn system_name(system: u8) -> &'static str {
    match system {
        0 => "DOS, Windows",
        3 => "Unix",
        7 => "Macintosh",
        10 => "Windows NTFS",
        19 => "macOS",
        _ => "other",
    }
}

fn flag_names(flags: u16, method: u16) -> String {
    let level = match flags >> 1 & 3 {
        _ if method != DEFLATE => "",
        0 => "",
        1 => "best compression",
        2 => "fast",
        _ => "fastest",
    };
    let names = [
        (flags & ENCRYPTED != 0, "encrypted"),
        (!level.is_empty(), level),
        (flags & HAS_DESCRIPTOR != 0, "sizes after the data"),
        (flags & 1 << 6 != 0, "strong encryption"),
        (flags & UTF_8 != 0, "UTF-8 names"),
    ];
    let set: Vec<_> = names.iter().filter(|(is_set, _)| *is_set).map(|(_, name)| *name).collect();
    let set = if set.is_empty() { "none".into() } else { set.join(", ") };
    format!("{flags:#06x} ({set})")
}

fn dos_time(data: &[u8], at: usize) -> String {
    let (time, date) = (le_u16(data, at), le_u16(data, at + 2));
    if date == 0 {
        return "not set".into();
    }
    format!(
        "{}-{:02}-{:02} {:02}:{:02}:{:02}, local time",
        1980 + (date >> 9),
        date >> 5 & 15,
        date & 31,
        time >> 11,
        time >> 5 & 63,
        (time & 31) * 2
    )
}

/// Sizes and offsets that are too large for a field are in the extra data.
fn small_value(value: u32, unit: &str) -> String {
    if value == u32::MAX { "in the ZIP64 extra field".into() } else { format!("{value}{unit}") }
}

fn add_extra(f: &mut ByteFields, extra: &[u8]) {
    let mut end = 0;
    for (start, id, contents) in extra_records(extra) {
        let bytes = format!("{} bytes", contents.len());
        let (name, value) = match id {
            ZIP64_EXTRA => {
                let values = contents.as_chunks::<8>().0.iter();
                let values = values.map(|value| u64::from_le_bytes(*value).to_string());
                ("ZIP64 values", values.collect::<Vec<_>>().join(", "))
            }
            0x000a if contents.len() >= 16 => {
                // Units of 100 ns since 1601.
                let seconds = le_u64(contents, 8) / 10_000_000;
                let unix = seconds.checked_sub(11_644_473_600).and_then(|s| u32::try_from(s).ok());
                ("NTFS times", unix.map_or(bytes, |time| format!("modified {}", utc(time))))
            }
            0x5455 if contents.len() >= 5 && contents[0] & 1 != 0 => {
                ("Unix times", format!("modified {}", utc(le_u32(contents, 1))))
            }
            0x5455 => ("Unix times", bytes),
            0x5855 | 0x7855 | 0x7875 => ("Unix user and group", bytes),
            0x6375 => ("Unicode comment", bytes),
            0x7075 => ("Unicode name", bytes),
            0x9901 => ("AES encryption", bytes),
            0xcafe => ("Java archive", bytes),
            0xd935 => ("Android alignment", bytes),
            _ => ("Extra field", format!("{id:#06x}, {bytes}")),
        };
        f.add(name, 4 + contents.len(), Role::Framing, value);
        end = start + 4 + contents.len();
    }
    if end < extra.len() {
        f.add("Extra data", extra.len() - end, Role::Framing, "not in the usual form");
    }
}

fn local_fields(data: &[u8], start: usize) -> Vec<Field> {
    let Some(header) = read_local(data, start) else { return Vec::new() };
    let h = &data[start..start + header.len];
    let mut f = ByteFields::new(start);
    let framing = Role::Framing;
    f.add("Signature", 4, framing, "PK 03 04");
    f.add("Version needed", 2, framing, version(h[4]));
    f.add("Flags", 2, framing, flag_names(header.flags, header.method));
    f.add("Compression method", 2, framing, method_name(header.method));
    f.add("Modification time", 4, framing, dos_time(h, 10));
    f.add("CRC-32", 4, Role::Checksum, format!("{:#010x}", header.crc));
    f.add("Compressed size", 4, framing, small_value(le_u32(h, 18), " bytes"));
    f.add("Uncompressed size", 4, framing, small_value(le_u32(h, 22), " bytes"));
    let extra_len = le_u16(h, 28) as usize;
    f.add("Name length", 2, framing, format!("{} bytes", header.name.len()));
    f.add("Extra length", 2, framing, format!("{extra_len} bytes"));
    if !header.name.is_empty() {
        f.add("File name", header.name.len(), framing, header.name());
    }
    add_extra(&mut f, &h[h.len() - extra_len..]);
    f.fields
}

fn version(version: u8) -> String {
    format!("{}.{}", version / 10, version % 10)
}

fn central_fields(data: &[u8], start: usize) -> Vec<Field> {
    let Some(header) = read_central(data, start) else { return Vec::new() };
    let h = &data[start..start + header.len];
    let mut f = ByteFields::new(start);
    let framing = Role::Framing;
    f.add("Signature", 4, framing, "PK 01 02");
    f.add("Made by", 2, framing, format!("{}, version {}", system_name(h[5]), version(h[4])));
    f.add("Version needed", 2, framing, version(h[6]));
    f.add("Flags", 2, framing, flag_names(header.flags, header.method));
    f.add("Compression method", 2, framing, method_name(header.method));
    f.add("Modification time", 4, framing, dos_time(h, 12));
    f.add("CRC-32", 4, Role::Checksum, format!("{:#010x}", header.crc));
    f.add("Compressed size", 4, framing, small_value(le_u32(h, 20), " bytes"));
    f.add("Uncompressed size", 4, framing, small_value(le_u32(h, 24), " bytes"));
    let [extra_len, comment_len] = [30, 32].map(|at| le_u16(h, at) as usize);
    f.add("Name length", 2, framing, format!("{} bytes", header.name.len()));
    f.add("Extra length", 2, framing, format!("{extra_len} bytes"));
    f.add("Comment length", 2, framing, format!("{comment_len} bytes"));
    f.add("Disk", 2, framing, le_u16(h, 34).to_string());
    let kind = if le_u16(h, 36) & 1 != 0 { "text" } else { "not marked as text" };
    f.add("Internal attributes", 2, framing, kind);
    let attributes = le_u32(h, 38);
    let shown = match attributes >> 16 {
        0 => format!("{attributes:#010x}"),
        mode => format!("{attributes:#010x} (Unix mode {mode:o})"),
    };
    f.add("External attributes", 4, framing, shown);
    let offset = le_u32(h, 42);
    let shown = if offset == u32::MAX { small_value(offset, "") } else { format!("{offset:#x}") };
    f.add("Offset of the entry", 4, framing, shown);
    if !header.name.is_empty() {
        f.add("File name", header.name.len(), framing, header.name());
    }
    let comment_start = h.len() - comment_len;
    add_extra(&mut f, &h[comment_start - extra_len..comment_start]);
    if comment_len > 0 {
        let comment = decode_text(&h[comment_start..], header.flags);
        f.add("Comment", comment_len, framing, comment);
    }
    f.fields
}

fn descriptor_fields(data: &[u8], start: usize, len: usize) -> Vec<Field> {
    let (at, wide) = descriptor_layout(start, len);
    let mut f = ByteFields::new(start);
    if at > start {
        f.add("Signature", 4, Role::Framing, "PK 07 08");
    }
    f.add("CRC-32", 4, Role::Checksum, format!("{:#010x}", le_u32(data, at)));
    let width = if wide { 8 } else { 4 };
    for name in ["Compressed size", "Uncompressed size"] {
        let value = if wide { le_u64(data, f.pos) } else { le_u32(data, f.pos).into() };
        f.add(name, width, Role::Framing, format!("{value} bytes"));
    }
    f.fields
}

fn end_fields(data: &[u8], start: usize) -> Vec<Field> {
    let h = &data[start..];
    let mut f = ByteFields::new(start);
    let framing = Role::Framing;
    f.add("Signature", 4, framing, "PK 05 06");
    f.add("This disk", 2, framing, le_u16(h, 4).to_string());
    f.add("Disk of the central directory", 2, framing, le_u16(h, 6).to_string());
    // On this disk and in total: the same, unless the archive is split.
    let entries = format!("{} (on this disk: {})", le_u16(h, 10), le_u16(h, 8));
    f.add("Entries", 4, framing, entries);
    f.add("Size of the central directory", 4, framing, small_value(le_u32(h, 12), " bytes"));
    f.add("Offset of the central directory", 4, framing, format!("{:#x}", le_u32(h, 16)));
    let comment = le_u16(h, 20) as usize;
    f.add("Comment length", 2, framing, format!("{comment} bytes"));
    if comment > 0 {
        f.add("Comment", comment, framing, decode_text(&h[END_LEN..END_LEN + comment], 0));
    }
    f.fields
}

fn end_64_fields(data: &[u8], start: usize, len: usize) -> Vec<Field> {
    let h = &data[start..];
    let mut f = ByteFields::new(start);
    let framing = Role::Framing;
    f.add("Signature", 4, framing, "PK 06 06");
    f.add("Size of this record", 8, framing, format!("{} more bytes", le_u64(h, 4)));
    f.add("Made by", 2, framing, format!("{}, version {}", system_name(h[13]), version(h[12])));
    f.add("Version needed", 2, framing, version(h[14]));
    f.add("This disk", 4, framing, le_u32(h, 16).to_string());
    f.add("Disk of the central directory", 4, framing, le_u32(h, 20).to_string());
    f.add("Entries on this disk", 8, framing, le_u64(h, 24).to_string());
    f.add("Entries", 8, framing, le_u64(h, 32).to_string());
    f.add("Size of the central directory", 8, framing, format!("{} bytes", le_u64(h, 40)));
    f.add("Offset of the central directory", 8, framing, format!("{:#x}", le_u64(h, 48)));
    if len > END_64_LEN {
        let more = len - END_64_LEN;
        f.add("Extensible data", more, framing, format!("{more} bytes"));
    }
    f.fields
}

fn locator_64_fields(data: &[u8], start: usize) -> Vec<Field> {
    let h = &data[start..];
    let mut f = ByteFields::new(start);
    f.add("Signature", 4, Role::Framing, "PK 06 07");
    f.add("Disk of the ZIP64 end record", 4, Role::Framing, le_u32(h, 4).to_string());
    f.add("Offset of the ZIP64 end record", 8, Role::Framing, format!("{:#x}", le_u64(h, 8)));
    f.add("Number of disks", 4, Role::Framing, le_u32(h, 16).to_string());
    f.fields
}

impl Format for Zip {
    fn id(&self) -> &'static str {
        "zip"
    }

    fn name(&self) -> &'static str {
        "ZIP"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &[
            "zip", "docx", "xlsx", "pptx", "odt", "ods", "odp", "epub", "jar", "apk", "whl",
            "nupkg", "vsix", "xpi", "cbz", "3mf", "kmz",
        ]
    }
}

impl Codec for Zip {
    fn recognize(&self, data: &[u8]) -> Match {
        let is_archive = has(data, 0, LOCAL) || has(data, 0, END) || {
            // Programs can carry an archive at their end.
            let is_last = |&at: &usize| at + END_LEN + le_u16(data, at + 20) as usize == data.len();
            find_end(data).filter(is_last).is_some()
                && read_directory(data).is_ok_and(|directory| !directory.headers.is_empty())
        };
        if is_archive { Match::Certain } else { Match::No }
    }

    fn parse(&self, b: &mut Builder) -> Result<(), Stop> {
        match read_directory(b.data) {
            Ok(directory) => parse_with_directory(b, &directory),
            Err((at, message)) => {
                b.diagnose(Severity::Error, at, message);
                parse_in_order(b)
            }
        }
    }

    fn fields(&self, data: &[u8], node: &Node) -> Vec<Field> {
        let (start, end) = (node.bits.first_byte() as usize, node.bits.end_byte() as usize);
        match node.tag {
            Tag::ZipLocal => local_fields(data, start),
            Tag::ZipDescriptor => descriptor_fields(data, start, end - start),
            Tag::ZipCentral => central_fields(data, start),
            Tag::ZipEnd64 => end_64_fields(data, start, end - start),
            Tag::ZipLocator64 => locator_64_fields(data, start),
            Tag::ZipEnd => end_fields(data, start),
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
    use super::*;

    #[test]
    fn decodes_names() {
        assert_eq!(CODE_PAGE_437.chars().count(), 128);
        assert_eq!(decode_text(b"caf\x82", 0), "café");
        assert_eq!(decode_text("café".as_bytes(), 0), "café");
        assert_eq!(decode_text(b"caf\x82", UTF_8), "caf\u{fffd}");
        assert_eq!(decode_text(b"a\nb", 0), "a\\nb");
    }

    #[test]
    fn finds_the_form_of_a_descriptor() {
        for signature in [&b""[..], DESCRIPTOR] {
            for wide in [false, true] {
                for (compressed, size) in [(2u64, 0u64), (0, 0), (700, 9000)] {
                    let mut data = signature.to_vec();
                    data.extend([1, 2, 3, 4]);
                    for value in [compressed, size] {
                        data.extend(&value.to_le_bytes()[..if wide { 8 } else { 4 }]);
                    }
                    let len = data.len();
                    data.extend(LOCAL);
                    data.extend([0; 30]);
                    assert_eq!(descriptor_len(&data, 0, compressed, Some(size)), Some(len));
                    assert_eq!(descriptor_len(&data[..len], 0, compressed, None), Some(len));
                }
            }
        }
    }
}
