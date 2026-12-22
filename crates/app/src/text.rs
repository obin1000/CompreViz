//! Turning values into text.

use compreviz_core::{BitRange, Document, Element, ElementKind, Preview};

pub fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A number that is not negative, with one decimal.
pub fn decimal(value: f64) -> String {
    let tenths = (value * 10.0).round() as u64;
    format!("{}.{}", count(tenths / 10), tenths % 10)
}

pub fn plural(value: u64, singular: &str) -> String {
    let s = if value == 1 { "" } else { "s" };
    format!("{} {singular}{s}", count(value))
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1023.95 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// A length in bits, given in bytes where that is exact and not too long.
pub fn bit_len(bits: u64) -> String {
    match bits {
        0..8 => plural(bits, "bit"),
        _ if bits.is_multiple_of(8) && bits < 80_000 => plural(bits / 8, "byte"),
        _ if bits < 1024 => plural(bits, "bit"),
        _ => size(bits.div_ceil(8)),
    }
}

/// A byte offset, followed by the bit within that byte if it is not 0.
pub fn offset(bit: u64) -> String {
    match bit % 8 {
        0 => format!("0x{:x}", bit / 8),
        rest => format!("0x{:x}.{rest}", bit / 8),
    }
}

pub fn ratio(compressed: u64, original: u64) -> String {
    if original == 0 {
        return "–".into();
    }
    format!("{:.1}%", compressed as f64 / original as f64 * 100.0)
}

/// The bits of a range in the order they are read, first bit first.
pub fn bits(data: &[u8], range: BitRange, max: u64) -> String {
    let end = range.end.min(range.start.saturating_add(max));
    let mut out: String = (range.start..end)
        .map(|bit| if data[(bit / 8) as usize] >> (bit % 8) & 1 == 1 { '1' } else { '0' })
        .collect();
    if end < range.end {
        out.push('…');
    }
    out
}

pub fn hex(data: &[u8], range: BitRange, max: u64) -> String {
    let end = range.end_byte().min(range.first_byte().saturating_add(max));
    let bytes = &data[range.first_byte() as usize..end as usize];
    let mut out = bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
    if end < range.end_byte() {
        out.push_str(" …");
    }
    out
}

/// Bytes as text on one line, with a dot for what cannot be shown.
pub fn printable(bytes: impl IntoIterator<Item = Option<u8>>) -> String {
    bytes
        .into_iter()
        .map(|byte| match byte {
            Some(b @ b' '..=b'~') => b as char,
            Some(b'\n') => '¶',
            Some(_) => '·',
            None => '?',
        })
        .collect()
}

pub fn preview_hex(preview: &Preview) -> String {
    let bytes = preview.iter().map(|b| b.map_or("??".into(), |b| format!("{b:02x}")));
    bytes.collect::<Vec<_>>().join(" ")
}

/// One line that says what an element does.
pub fn element(doc: &Document, element: &Element) -> String {
    match element.kind {
        ElementKind::LiteralByte(byte) => match byte {
            b' '..=b'~' => format!("Literal '{}'", byte as char),
            _ => format!("Literal 0x{byte:02x}"),
        },
        ElementKind::LiteralRun { data } => {
            const SHOWN: u64 = 24;
            let end = (data + element.output_len.min(SHOWN)) as usize;
            let start = &doc.data()[data as usize..end];
            let more = if element.output_len > SHOWN { "…" } else { "" };
            format!(
                "Literal, {}: {}{more}",
                plural(element.output_len, "byte"),
                printable(start.iter().map(|&b| Some(b))),
            )
        }
        ElementKind::Copy { distance } => {
            let repeats = if distance < element.output_len { ", repeating" } else { "" };
            format!(
                "Copy {} from {} back{repeats}",
                plural(element.output_len, "byte"),
                count(distance)
            )
        }
        ElementKind::End => "End of block".into(),
    }
}

/// Leaves out the start of a file name in `title` until it fits: the folders
/// say less than the end.
pub fn shorten_name(title: &str, name: &str, fits: impl Fn(&str) -> bool) -> String {
    let Some(at) = title.find(name).filter(|_| name.contains(['/', '\\'])) else {
        return title.to_owned();
    };
    if fits(title) {
        return title.to_owned();
    }
    let (before, after) = (&title[..at], &title[at + name.len()..]);
    let starts: Vec<usize> = name.char_indices().map(|(start, _)| start).skip(1).collect();
    let shorten = |start: &usize| format!("{before}…{}{after}", &name[*start..]);
    let first = starts.partition_point(|start| !fits(&shorten(start)));
    starts.get(first).or(starts.last()).map_or(title.to_owned(), shorten)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_numbers() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(decimal(0.04), "0.0");
        assert_eq!(decimal(1442.96), "1,443.0");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1024 * 1024 - 1), "1.0 MiB");
        assert_eq!(offset(83), "0xa.3");
        assert_eq!(bit_len(8), "1 byte");
        assert_eq!(bit_len(9), "9 bits");
        assert_eq!(bit_len(69_393 * 8), "67.8 KiB");
    }

    #[test]
    fn shows_bits_in_reading_order() {
        assert_eq!(bits(&[0b0000_0101, 1], BitRange::new(0, 9), 99), "101000001");
        assert_eq!(bits(&[0b0000_0101, 1], BitRange::new(0, 9), 3), "101…");
    }

    #[test]
    fn shortens_names_at_the_start() {
        let shorten = |title: &str, name: &str, max: usize| {
            shorten_name(title, name, |text| text.chars().count() <= max)
        };
        let title = "Entry 1 · some/café/file.txt › Header";
        assert_eq!(shorten(title, "some/café/file.txt", 50), title);
        assert_eq!(shorten(title, "some/café/file.txt", 30), "Entry 1 · …é/file.txt › Header");
        assert_eq!(shorten(title, "some/café/file.txt", 5), "Entry 1 · …t › Header");
        assert_eq!(shorten("Block 1 · final", "final", 5), "Block 1 · final");
        assert_eq!(shorten("Entry 1 · /", "/", 5), "Entry 1 · /");
        assert_eq!(shorten("Header", "", 5), "Header");
    }
}
