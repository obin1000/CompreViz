//! What copies refer to: a preset dictionary, and the phrases they repeat.

use std::path::PathBuf;

use compreviz_core::{Document, NodeId, Phrase, Phrases, Role};
use eframe::egui::{self, Align2, FontId, Rect, RichText, Sense, Ui, pos2, vec2};

use crate::background::Task;
use crate::session::Session;
use crate::statistics::{scope, scope_heading, section};
use crate::{text, theme};

/// How many phrases are listed.
const LISTED: usize = 500;
/// How much of a phrase fits in the list.
const SHOWN_CHARS: usize = 48;
/// Bytes of a dictionary on one row.
const PER_ROW: usize = 64;

/// Things that concern more than this page.
pub enum Request {
    /// Show this place in the file.
    Go(u64),
    /// Continue with this version of the document.
    Replace(Box<Document>),
}

#[derive(Default)]
pub struct DictionaryView {
    /// The part of the file that the phrases are from.
    scope: Option<Option<NodeId>>,
    task: Option<Task<Option<Phrases>>>,
    phrases: Option<Phrases>,
    by_uses: bool,
    loading: Option<Task<Result<Document, String>>>,
    failure: Option<String>,
}

impl DictionaryView {
    /// Loads a preset dictionary for the document.
    pub fn load(
        &mut self,
        ctx: &egui::Context,
        session: &Session,
        read: impl FnOnce() -> std::io::Result<Vec<u8>> + Send + 'static,
    ) {
        self.failure = None;
        let doc = session.doc.clone();
        self.loading = Some(Task::start(ctx, move |_| {
            let dictionary = read().map_err(|error| error.to_string())?;
            doc.with_dictionary(dictionary.into(), &Default::default())
                .map_err(|error| error.to_string())
        }));
    }

    pub fn show(&mut self, ui: &mut Ui, session: &mut Session) -> Option<Request> {
        let scope = scope(session);
        if self.scope != Some(scope) {
            self.scope = Some(scope);
            self.phrases = None;
            let doc = session.doc.clone();
            self.task = Some(Task::start(ui.ctx(), move |keep_going| {
                doc.phrases(scope, LISTED, keep_going)
            }));
        }
        if let Some(result) = self.task.as_ref().and_then(Task::poll) {
            self.phrases = result;
            self.task = None;
        }
        let mut request = None;
        if let Some(result) = self.loading.as_ref().and_then(Task::poll) {
            self.loading = None;
            match result {
                Ok(doc) => request = Some(Request::Replace(Box::new(doc))),
                Err(reason) => self.failure = Some(reason),
            }
        }

        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            scope_heading(ui, session, scope);
            if let Some(adler) = session.doc.needed_dictionary() {
                self.preset(ui, session, adler);
            }
            section(
                ui,
                "Repeated phrases",
                "Copies repeat earlier output, which serves as a dictionary. These are the pieces they take from it.",
            );
            let Some(phrases) = &self.phrases else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Decompressing the data to find its phrases");
                });
                return;
            };
            if let Some(bit) = list(ui, phrases, &mut self.by_uses) {
                request = Some(Request::Go(bit));
            }
            ui.add_space(12.0);
        });
        request
    }

    fn preset(&mut self, ui: &mut Ui, session: &Session, adler: u32) {
        section(
            ui,
            "Preset dictionary",
            "This file starts with a dictionary that is not stored in it.",
        );
        if let Some(dictionary) = session.doc.dictionary() {
            let uses = self.phrases.as_ref().map_or(&[][..], |phrases| &phrases.dictionary_uses);
            contents(ui, dictionary, uses);
            return;
        }
        ui.horizontal(|ui| {
            ui.label(format!("Its Adler-32 is {adler:#010x}."));
            if self.loading.is_some() {
                ui.spinner();
            } else if ui.button("Load dictionary…").clicked()
                && let Some(path) = rfd::FileDialog::new().pick_file()
            {
                self.load(ui.ctx(), session, move || std::fs::read::<PathBuf>(path));
            }
        });
        if let Some(reason) = &self.failure {
            ui.colored_label(ui.visuals().error_fg_color, reason);
        }
    }
}

/// Shows a dictionary as text, tinted by how many copies use each byte.
fn contents(ui: &mut Ui, dictionary: &[u8], uses: &[u32]) {
    let most = uses.iter().copied().max().unwrap_or(0);
    let used = uses.iter().filter(|&&uses| uses > 0).count() as u64;
    if !uses.is_empty() {
        ui.label(format!(
            "Copies use {} of {}. The stronger the colour, the more copies use a byte.",
            text::count(used),
            text::plural(dictionary.len() as u64, "byte"),
        ));
        ui.add_space(4.0);
    }

    let font = FontId::monospace(13.0);
    let char_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));
    let (row_height, gutter) = (19.0, 7.0 * char_width);
    let rows = dictionary.len().div_ceil(PER_ROW);
    let size = vec2(gutter + PER_ROW as f32 * char_width, rows as f32 * row_height);
    let (area, response) = ui.allocate_exact_size(size, Sense::hover());
    let visible = ui.clip_rect();
    let (weak, strong) = (ui.visuals().weak_text_color(), ui.visuals().strong_text_color());
    let copy = theme::role(Role::Copy, ui.visuals());
    let surface = theme::surface(ui.visuals());
    for (row, bytes) in dictionary.chunks(PER_ROW).enumerate() {
        let y = area.top() + row as f32 * row_height;
        if y + row_height < visible.top() || y > visible.bottom() {
            continue;
        }
        let middle = y + row_height / 2.0;
        let left = area.left() + gutter;
        let offset = format!("{:05x}", row * PER_ROW);
        ui.painter().text(
            pos2(area.left(), middle),
            Align2::LEFT_CENTER,
            offset,
            font.clone(),
            weak,
        );
        // One rectangle for neighbours that are used equally often.
        let counts = uses.get(row * PER_ROW..row * PER_ROW + bytes.len()).unwrap_or_default();
        let mut column = 0;
        for run in counts.chunk_by(|a, b| a == b) {
            let from = left + column as f32 * char_width;
            column += run.len();
            if run[0] > 0 {
                let strength = f64::from(run[0]).ln_1p() / f64::from(most).ln_1p();
                let rect = Rect::from_min_max(
                    pos2(from, y + 1.0),
                    pos2(left + column as f32 * char_width, y + row_height - 1.0),
                );
                let color = theme::mix(surface, copy, 0.15 + 0.5 * strength as f32);
                ui.painter().rect_filled(rect, 0, color);
            }
        }
        let line = text::printable(bytes.iter().map(|&byte| Some(byte)));
        ui.painter().text(pos2(left, middle), Align2::LEFT_CENTER, line, font.clone(), strong);
    }

    let pointed = response.hover_pos().and_then(|pos| {
        let column = (pos.x - area.left() - gutter) / char_width;
        let row = ((pos.y - area.top()) / row_height) as usize;
        let index = row * PER_ROW + column as usize;
        (column >= 0.0 && column < PER_ROW as f32 && index < dictionary.len()).then_some(index)
    });
    if let Some(index) = pointed {
        response.on_hover_ui_at_pointer(|ui| {
            ui.strong(format!("Byte {} from the start", text::count(index as u64)));
            ui.label(format!("0x{:02x}", dictionary[index]));
            if let Some(&uses) = uses.get(index) {
                ui.label(format!("Used by {}", copies(uses.into())));
            }
        });
    }
}

fn copies(count: u64) -> String {
    if count == 1 { "1 copy".into() } else { format!("{} copies", text::count(count)) }
}

/// Lists phrases. Returns the place of the one that was clicked.
fn list(ui: &mut Ui, phrases: &Phrases, by_uses: &mut bool) -> Option<u64> {
    if phrases.copies == 0 {
        ui.label("There are no copies here.");
        return None;
    }
    let mut summary = format!(
        "{} repeat {}{} different phrases.",
        copies(phrases.copies),
        if phrases.is_approximate { "at least " } else { "" },
        text::count(phrases.distinct),
    );
    if phrases.unknown > 0 {
        summary += &format!(" The data of {} is not known.", copies(phrases.unknown));
    }
    ui.label(summary);
    if phrases.is_approximate {
        ui.weak("There are too many to remember them all, so the numbers of uses can be too low.");
    }
    ui.horizontal(|ui| {
        ui.weak("Sort by");
        ui.selectable_value(by_uses, false, "Most output");
        ui.selectable_value(by_uses, true, "Most used");
    });
    ui.add_space(4.0);

    let shown = if *by_uses { &phrases.by_uses } else { &phrases.by_output };
    let mut go = None;
    egui::Grid::new("phrases").num_columns(5).spacing([16.0, 5.0]).striped(true).show(ui, |ui| {
        for heading in ["Phrase", "Length", "Uses", "Produces", "First use"] {
            ui.weak(heading);
        }
        ui.end_row();
        for phrase in shown {
            contents_of(ui, phrase);
            ui.label(text::count(phrase.bytes.len() as u64));
            ui.label(text::count(phrase.uses));
            ui.label(text::size(phrase.output()));
            let place = RichText::new(text::offset(phrase.first)).monospace();
            if ui.link(place).on_hover_text("Show it in the file").clicked() {
                go = Some(phrase.first);
            }
            ui.end_row();
        }
    });
    if phrases.distinct > shown.len() as u64 {
        ui.weak(format!("and {} more", text::count(phrases.distinct - shown.len() as u64)));
    }
    go
}

fn contents_of(ui: &mut Ui, phrase: &Phrase) {
    let bytes = &phrase.bytes;
    let start = bytes.iter().take(SHOWN_CHARS).map(|&byte| Some(byte));
    let more = if bytes.len() > SHOWN_CHARS { "…" } else { "" };
    let line = text::printable(start) + more;
    let color = theme::fill(Role::Copy, theme::Shade::Even, ui.visuals());
    let line = RichText::new(line).monospace().background_color(color).strong();
    ui.label(line).on_hover_ui(|ui| {
        ui.set_max_width(420.0);
        ui.monospace(text::printable(bytes.iter().map(|&byte| Some(byte))));
        let hex = text::hex(bytes, compreviz_core::BitRange::bytes(0, bytes.len()), 64);
        ui.label(RichText::new(hex).monospace().weak());
    });
}
