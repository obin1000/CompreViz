# CompreViz: a visualizer for compressed files

CompreViz is a desktop app that shows how **ZIP, gzip, zlib, deflate and
Snappy** files are structured on disk: the blocks, the Huffman tables, every
literal and every LZ77 copy, and what each copy refers to. Think of it as a hex
viewer that understands compression.

It shows the compressed file itself, not the decompressed contents. It is meant
for people who write encoders and decoders, debug corrupt files, or want to
learn how compression formats work. It is written in Rust.

![CompreViz showing a gzip file in hex, with lines from a selected LZ77 copy to its source and to the original literals](docs/hex.png)

*A selected copy (white), the element it copies from, and the literals it
originally came from (green).*

## Features

- See every header field, block, code table, symbol and checksum in place, with
  colours that follow exact bit boundaries
- Follow an LZ77 back-reference to the elements that produced its bytes, or all
  the way back to the original literals
- Read the stored bits of any symbol: Huffman code, extra bits, length, distance
- See where the space goes: literals, copies and overhead, per file and block
- Measure the data: entropy, minimum, maximum, spread and distribution of its
  values, and how small simple models could make it
- See which phrases the copies repeat, and how a preset dictionary is used
- Inspect corrupt files up to the damage, with a list of problems
- Open files of 100 MB and more

## Screenshots

### Inside a ZIP file

![A ZIP file with its entries, their headers and deflate blocks, and the central directory](docs/zip.png)

### Snappy, in the light theme

![A framed Snappy file with its chunks, checksums, literals and copies](docs/snappy.png)

### Bit by bit

Deflate symbols rarely start or end on a byte. The bits view shows where they
really are.

![A deflate block shown as bits, coloured per Huffman-coded symbol](docs/bits.png)

### One symbol per line

![A list of deflate literals and copies with their Huffman codes and extra bits](docs/list.png)

### Statistics

![Sizes according to two entropy models, a table with properties of the data, and histograms](docs/statistics.png)

### Dictionary

![A preset dictionary, coloured by how many copies use each byte, above a list of repeated phrases](docs/dictionary.png)

### Damaged files

![A gzip file with a wrong CRC-32, reported below the hex view](docs/damaged.png)

## Formats

| Format | Notes |
|---|---|
| ZIP | Every entry, the central directory and ZIP64; also `.docx`, `.jar`, `.apk` and other files that are ZIP inside. Stored and deflate entries are decoded; for other methods, encrypted and split archives only the headers are shown |
| Gzip | Several members, optional header fields, both checks verified |
| Zlib | With preset dictionaries, which you can load |
| Raw deflate | Has no signature; detected if the whole file is valid |
| Snappy, framed (`.sz`) | Checksums verified; a damaged chunk does not hide the next |
| Snappy, raw | Has no signature; detected if the whole file is valid |

If detection fails, or is wrong, the format can be chosen by hand.

## Installing

Download CompreViz from the
[latest release](https://github.com/obin1000/CompreViz/releases/latest):

| System | File |
|---|---|
| Windows (x86-64) | `compreviz-windows-x86_64.exe` |
| Linux (x86-64) | `compreviz-linux-x86_64.tar.gz` |
| macOS (Apple silicon) | `compreviz-macos-arm64.tar.gz` |

It is a single file that needs no installation. The downloads are not signed,
so Windows and macOS warn about them the first time.

### Updates

A downloaded CompreViz asks GitHub at every start whether there is a newer
release, and offers to install it. Nothing is downloaded until you choose
*Update*. The check can be turned off, or done by hand, in the *Help* menu. An
app that you built yourself only checks when you ask, and never replaces itself.

### Building it yourself

With [Rust](https://rustup.rs) installed:

    git clone https://github.com/obin1000/CompreViz
    cd CompreViz
    cargo run --release -- FILE

The file is optional: you can also drop one on the window.

On Windows, a checkout with a very long path can make the linker fail with
`LNK1104`. Set `CARGO_TARGET_DIR` to a short path to avoid it.

## Using it

- The **strip** at the top is the whole file. Blue and orange show how each
  block divides its bits between literals and copies. Click to go there.
- The **outline** on the left lists the parts of the file.
- The **binary view** shows them as **hex**, as **bits**, or as a **list** with
  one line per element. Deflate is packed from the least significant bit up, so
  the bits view writes them in that order. Hex digits are written the usual way,
  highest first, and the colours follow the digits. So a symbol that crosses
  into another byte is in two places: on the left of the first byte, and on the
  right of the next one. A line connects them when you select the symbol.
- Selecting a copy outlines the elements that produced the bytes it repeats.
  These can be copies too; *Trace back to the original literals* follows them
  all the way.
- **Statistics** describes the values in the file or the selected part, and
  compares its size with two models. *Order 0* codes every byte ideally by how
  often it occurs, *order 1* by how often it follows the byte before it.
- **Dictionary** lists the phrases that copies repeat. If a zlib file needs a
  preset dictionary, load it there to decompress everything and to see which
  parts of it are used.
- In a ZIP file, positions in decompressed data count from the start of the
  entry. Problems include headers that contradict the central directory.
- Damaged files show everything up to the damage, with a list of problems. In a
  ZIP file, damage to one entry does not hide the others.

| Key | |
|---|---|
| Left, right | Previous or next element |
| Up, down, Page Up, Page Down, Home, End | Scroll |
| Ctrl+O | Open |

## How it works

`crates/core` parses files and has no interface code. One pass over the file
records the tree of parts, and the position of every 1024th symbol. Everything
else is decoded again when it is looked at, so there is no need to keep a record
of each symbol.

A copy names a place in the *decompressed* output. To show what that means in
the file, `references.rs` maps the place back to the elements that produced it.

`crates/app` is the interface, made with [egui](https://github.com/emilk/egui).
It knows nothing about individual formats.

### Adding a format

Add a module to `crates/core/src/formats`, implement `Format` and `Codec`, and
list it in `FORMATS`. A format describes its headers as fields and its data as
elements: literals and copies. The interface needs no changes.

### Speed

Measured with a 102 MB gzip file (48 million symbols) on an i7-11800H: 2.5 s to
analyse, 0.1 ms to jump to any place, about 400 MB of memory. Tracing a copy
back to its literals took up to 3 s, through 39,642 copies; it runs in the
background.

## Tests

    cargo test

The parsers are compared with zlib-rs and the `snap` crate, on valid and on
randomly damaged files. The interface tests run without a window; set
`COMPREVIZ_SCREENSHOTS` to a folder to see what they see.

`cargo run --release -p compreviz-core --example measure -- FILE` measures how
long a file takes to analyse.

## Releasing

Raise `version` in `Cargo.toml`, run `cargo check` to update `Cargo.lock`, and
commit both. Then push a tag with the same version:

    git tag v0.2.0
    git push origin v0.2.0

GitHub tests and builds the app on all systems and publishes the release.
Existing apps offer it at their next start.

## Licence

MIT or Apache 2.0, whichever you prefer.
