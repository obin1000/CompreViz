//! Drives the real interface without a window.
//!
//! Set `COMPREVIZ_SCREENSHOTS` to a folder to also save what it looks like;
//! that needs a GPU or a software renderer.

use std::io::Write;
use std::time::{Duration, Instant};

use compreviz::App;
use eframe::egui::{self, Key, Pos2, Theme, pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::NodeT;
use egui_kittest::kittest::Queryable;

const SAMPLE: &[u8] = include_bytes!("../../core/tests/fixtures/sample.txt");
const GZIP: &[u8] = include_bytes!("../../core/tests/fixtures/gnu-gzip.gz");

const SCREENSHOTS: &str = "COMPREVIZ_SCREENSHOTS";

struct Window {
    harness: Harness<'static, Option<App>>,
}

impl Window {
    fn open(name: &str, data: &[u8], theme: Theme) -> Self {
        let show = |ui: &mut egui::Ui, app: &mut Option<App>| {
            app.get_or_insert_with(|| App::new(ui.ctx())).show(ui);
        };
        let is_for_show = std::env::var_os(SCREENSHOTS).is_some();
        let harness = Harness::builder()
            .with_size([1360.0, 860.0])
            .with_pixels_per_point(if is_for_show { 2.0 } else { 1.0 })
            .with_theme(theme)
            .build_ui_state(show, None);
        let mut window = Self { harness };
        window.harness.step();
        window.app().open_bytes(name, data.into());
        let give_up = Instant::now() + Duration::from_secs(30);
        while window.app().is_loading() {
            assert!(Instant::now() < give_up, "still loading");
            std::thread::sleep(Duration::from_millis(5));
            window.harness.step();
        }
        window.settle();
        window
    }

    fn app(&mut self) -> &mut App {
        self.harness.state_mut().as_mut().expect("created in the first frame")
    }

    /// Lets background work arrive.
    fn settle(&mut self) {
        for _ in 0..6 {
            self.harness.step();
            std::thread::sleep(Duration::from_millis(15));
        }
        self.harness.step();
    }

    fn press(&mut self, key: Key) {
        self.harness.key_press(key);
        self.settle();
    }

    fn click(&mut self, pos: Pos2) {
        self.harness.hover_at(pos);
        self.harness.step();
        self.harness.drag_at(pos);
        self.harness.step();
        self.harness.drop_at(pos);
        self.settle();
    }

    fn click_label(&mut self, label: &str) {
        self.harness.get_by_label(label).click();
        self.settle();
    }

    fn shows(&self, text: &str) -> bool {
        self.harness.query_all_by_label_contains(text).next().is_some()
    }

    fn assert_shows(&self, text: &str) {
        assert!(self.shows(text), "{text:?} is not on screen");
    }

    /// Selects the first copy at or after a place in the binary view.
    fn select_copy(&mut self, pos: Pos2) {
        self.click(pos);
        for _ in 0..60 {
            if self.shows("Copied from") {
                return;
            }
            self.press(Key::ArrowRight);
        }
        panic!("no copy near {pos:?}");
    }

    fn wait_for(&mut self, text: &str) {
        let give_up = Instant::now() + Duration::from_secs(30);
        while !self.shows(text) {
            assert!(Instant::now() < give_up, "{text:?} did not appear");
            self.settle();
        }
    }

    fn wait_while(&mut self, text: &str) {
        let give_up = Instant::now() + Duration::from_secs(30);
        while self.shows(text) {
            assert!(Instant::now() < give_up, "still {text:?}");
            self.settle();
        }
    }

    fn screenshot(&mut self, name: &str) {
        if let Some(folder) = std::env::var_os(SCREENSHOTS) {
            self.harness.remove_cursor();
            self.settle();
            let path = std::path::Path::new(&folder).join(format!("{name}.png"));
            self.harness.render().expect("can render").save(path).expect("can save");
        }
    }
}

fn snappy(data: &[u8]) -> Vec<u8> {
    let mut encoder = snap::write::FrameEncoder::new(Vec::new());
    encoder.write_all(data).unwrap();
    encoder.into_inner().unwrap()
}

#[test]
fn opens_and_steps_through_a_gzip_file() {
    let mut window = Window::open("sample.txt.gz", GZIP, Theme::Dark);
    window.assert_shows("Where the space goes");
    window.assert_shows("Block 1 · dynamic Huffman, final");
    window.screenshot("gzip-summary");

    // Without a selection, stepping starts at the top of the view.
    window.press(Key::ArrowRight);
    window.assert_shows("Magic number");
    window.press(Key::ArrowRight);
    window.assert_shows("Compression method");
    window.press(Key::ArrowLeft);
    window.assert_shows("Magic number");
}

#[test]
fn selecting_in_the_binary_view_explains_a_copy() {
    let mut window = Window::open("sample.txt.gz", GZIP, Theme::Dark);
    window.click_label("Symbols");
    window.assert_shows("Decompresses to");
    window.select_copy(pos2(560.0, 420.0));
    window.assert_shows("How it is stored");
    window.assert_shows("Distance code");
    window.screenshot("gzip-copy");
    window.click_label("Trace back to the original literals");
    window.assert_shows("through at most");
    window.screenshot("gzip-origins");

    window.click_label("Bits");
    window.screenshot("gzip-bits");
    window.click_label("List");
    window.screenshot("gzip-list");
}

#[test]
fn shows_statistics_of_the_file_and_its_parts() {
    let mut data = GZIP.to_vec();
    data.extend(GZIP);
    let mut window = Window::open("two.gz", &data, Theme::Dark);
    window.click_label("Statistics");
    window.wait_while("Decompressing");
    window.assert_shows("Whole file");
    window.assert_shows("Order 1 model");
    // Twice the sample, of 7,972 bytes.
    window.assert_shows("15,944");
    window.assert_shows("Copy distances");
    window.screenshot("statistics");

    window.click_label("Gzip member 2");
    window.wait_while("Decompressing");
    window.assert_shows("7,972");
    assert!(!window.shows("15,944"));
    window.click_label("Show the whole file");
    window.wait_while("Decompressing");
    window.assert_shows("15,944");
}

#[test]
fn lists_repeated_phrases() {
    let mut window = Window::open("sample.txt.gz", GZIP, Theme::Dark);
    window.click_label("Dictionary");
    window.wait_while("Decompressing");
    window.assert_shows("659 copies repeat");
    assert!(!window.shows("Preset dictionary"));
    window.screenshot("phrases");
    window.click_label("Most used");

    let place = window.harness.query_all_by_role(egui::Role::Link);
    let place =
        place.filter_map(|link| link.accesskit_node().label()).find(|l| l.starts_with("0x"));
    window.click_label(&place.expect("a link to the first use"));
    window.assert_shows("How it is stored");
    window.assert_shows("Distance code");
}

#[test]
fn loads_a_preset_dictionary() {
    let file = include_bytes!("../../core/tests/fixtures/python-dictionary.zlib");
    let dictionary = include_bytes!("../../core/tests/fixtures/dictionary.txt");
    let mut window = Window::open("sample.zlib", file, Theme::Dark);
    window.click_label("Dictionary");
    window.wait_while("Decompressing");
    window.assert_shows("Its Adler-32 is");
    window.assert_shows("is not known");

    window.app().open_dictionary(b"something else".to_vec());
    window.wait_for("not the right dictionary");

    window.app().open_dictionary(dictionary.to_vec());
    window.wait_for("The stronger the colour");
    assert!(!window.shows("is not known"));
    window.screenshot("dictionary");
}

#[test]
fn looks_inside_a_zip_file() {
    let file = include_bytes!("../../core/tests/fixtures/tar.zip");
    let mut window = Window::open("tar.zip", file, Theme::Dark);
    window.assert_shows("ZIP");
    window.assert_shows("Entry 3 · sample.txt");
    window.assert_shows("Central directory");
    window.click_label("Entry 4 · map/café.txt");
    window.assert_shows("145 B at 0");
    window.screenshot("zip");
    // The end of the entry before it.
    window.press(Key::ArrowLeft);
    window.assert_shows("Uncompressed size");
    window.assert_shows("7972 bytes");
}

#[test]
fn shows_snappy_in_light_mode() {
    let data: Vec<u8> = SAMPLE.iter().copied().cycle().take(150_000).collect();
    let mut window = Window::open("sample.sz", &snappy(&data), Theme::Light);
    window.assert_shows("Snappy (framed)");
    window.assert_shows("Compressed chunk 2");
    window.click(pos2(640.0, 400.0));
    window.assert_shows("How it is stored");
    window.select_copy(pos2(700.0, 560.0));
    window.assert_shows("Element type");
    window.screenshot("snappy-light");
}

#[test]
fn offers_newer_versions() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/latest", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = std::io::Read::read(&mut stream, &mut [0; 4096]);
            let body = r#"{ "tag_name": "v99.0.0", "assets": [] }"#;
            let _ =
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        }
    });
    let mut window = Window::open("sample.txt.gz", GZIP, Theme::Dark);
    window.app().check_for_updates_at(&url);
    window.harness.step();
    window.wait_while("Checking for updates");
    window.assert_shows("CompreViz 99.0.0 is available.");
    window.screenshot("update");
    window.click_label("Not now");
    assert!(!window.shows("99.0.0"));
}

#[test]
fn rests_when_nothing_happens() {
    let mut window = Window::open("sample.txt.gz", GZIP, Theme::Dark);
    window.click(pos2(560.0, 420.0));
    window.assert_shows("How it is stored");
    // Fails if there are still redraws after a number of frames.
    window.harness.try_run().expect("no further redraws");
}

#[test]
fn lists_problems_and_jumps_to_them() {
    let mut data = GZIP.to_vec();
    let crc = data.len() - 8;
    data[crc] ^= 0xff;
    let mut window = Window::open("damaged.gz", &data, Theme::Dark);
    window.assert_shows("CRC-32 is");
    window.click_label(&format!("0x{crc:x}"));
    window.assert_shows("CRC-32");
    window.assert_shows("Stored as");
    window.screenshot("damaged");
}

#[test]
fn unknown_files_can_be_opened_as_a_format() {
    let mut window = Window::open("notes.txt", b"\x07 not compressed at all", Theme::Dark);
    window.assert_shows("was not recognised");
    window.screenshot("unrecognised");
    window.click_label("Gzip");
    window.assert_shows("does not start with 1f 8b");
}

#[test]
fn large_files_can_be_scrolled_to_the_end() {
    let mut data = Vec::new();
    for i in 0..400_000u64 {
        writeln!(data, "{i} {:x}", i.wrapping_mul(0x9e37_79b9_7f4a_7c15)).unwrap();
    }
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&data).unwrap();
    let mut window = Window::open("large.gz", &encoder.finish().unwrap(), Theme::Dark);
    for mode in ["Hex", "Bits", "List"] {
        window.click_label(mode);
        window.press(Key::Home);
        window.press(Key::End);
        window.press(Key::PageUp);
    }
    window.press(Key::End);
    window.screenshot("large-end");
    // The only member is open, although it has many blocks.
    window.assert_shows("Block 2 ·");
}
