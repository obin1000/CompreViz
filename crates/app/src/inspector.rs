//! Details about the selection, on the right.

use compreviz_core::{
    BitRange, CodeTable, Document, ElementKind, ElementRef, Field, NodeId, Role, Source, Stats,
};
use eframe::egui::{self, RichText, Ui};

use crate::session::{PREVIEW_BYTES, Selection, Session};
use crate::{text, theme};

/// Longer lists of sources are cut off here.
const MAX_LISTED: usize = 40;

/// Requests that have to wait until the panel is drawn.
enum Action {
    Go(Selection),
    Bit(u64),
    Trace(bool),
}

#[derive(Default)]
pub struct Inspector {
    tables: Option<(NodeId, Vec<CodeTable>)>,
}

impl Inspector {
    pub fn show(&mut self, ui: &mut Ui, session: &mut Session) {
        let mut action = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match session.selection {
            None => summary(ui, &session.doc, &mut action),
            Some(Selection::Node(id)) => {
                node(ui, session, id, &mut action);
                self.code_tables(ui, &session.doc, id);
            }
            Some(Selection::Field { node, index }) => {
                field(ui, session, node, index, &mut action);
                self.code_tables(ui, &session.doc, node);
            }
            Some(Selection::Element(at)) => {
                element(ui, session, at, &mut action);
                self.code_tables(ui, &session.doc, session.doc.segment(at.segment).node);
            }
        });
        match action {
            Some(Action::Go(selection)) => session.select_and_reveal(selection, ui.ctx()),
            Some(Action::Bit(bit)) => session.select_bit(bit, ui.ctx()),
            Some(Action::Trace(on)) => {
                session.trace_origins = on;
                session.work_out_details(ui.ctx());
            }
            None => {}
        }
    }

    fn code_tables(&mut self, ui: &mut Ui, doc: &Document, id: NodeId) {
        if self.tables.as_ref().is_none_or(|(of, _)| *of != id) {
            self.tables = Some((id, doc.code_tables(id)));
        }
        let Some((_, tables)) = &self.tables else { return };
        for table in tables {
            let title = format!("{} ({})", table.name, table.entries.len());
            ui.add_space(4.0);
            egui::CollapsingHeader::new(title).id_salt(table.name).show(ui, |ui| {
                let height = ui.text_style_height(&egui::TextStyle::Monospace);
                egui::ScrollArea::vertical()
                    .id_salt(table.name)
                    .max_height(280.0)
                    .auto_shrink([false, true])
                    .show_rows(ui, height, table.entries.len(), |ui, range| {
                        egui::Grid::new(table.name).num_columns(2).min_col_width(130.0).show(
                            ui,
                            |ui| {
                                for entry in &table.entries[range] {
                                    ui.monospace(&entry.code);
                                    ui.label(&entry.symbol);
                                    ui.end_row();
                                }
                            },
                        );
                    });
            });
        }
    }
}

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(title).strong());
    ui.separator();
}

/// Rows of names and values.
fn facts(ui: &mut Ui, id: &str, rows: &[(&str, String)]) {
    egui::Grid::new(id).num_columns(2).spacing([14.0, 4.0]).show(ui, |ui| {
        for (name, value) in rows {
            ui.weak(*name);
            ui.add(egui::Label::new(value).wrap());
            ui.end_row();
        }
    });
}

fn title(ui: &mut Ui, role: Role, title: &str) {
    ui.horizontal(|ui| {
        swatch(ui, theme::role(role, ui.visuals()));
        ui.add(egui::Label::new(RichText::new(title).size(16.0).strong()).wrap());
    });
    ui.add_space(4.0);
}

pub fn swatch(ui: &mut Ui, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 2, color);
}

fn summary(ui: &mut Ui, doc: &Document, action: &mut Option<Action>) {
    let compressed = doc.total_bits() / 8;
    ui.label(RichText::new(doc.format().name()).size(16.0).strong());
    ui.add_space(4.0);
    facts(
        ui,
        "file",
        &[
            ("On disk", format!("{} ({} bytes)", text::size(compressed), text::count(compressed))),
            (
                "Decompressed",
                format!(
                    "{} ({} bytes)",
                    text::size(doc.output_len()),
                    text::count(doc.output_len())
                ),
            ),
            ("Ratio", text::ratio(compressed, doc.output_len())),
        ],
    );
    let mut stats = Stats::default();
    for segment in doc.segments() {
        stats.add(&segment.stats);
    }
    statistics(ui, &stats, doc.total_bits());
    ui.add_space(12.0);
    ui.weak("Select any part of the file to see what it means. The left and right arrow keys step through it.");
    if ui.button("Select the first part").clicked() {
        *action = Some(Action::Bit(0));
    }
}

/// What the space is used for.
fn statistics(ui: &mut Ui, stats: &Stats, total_bits: u64) {
    if total_bits == 0 {
        return;
    }
    section(ui, "Where the space goes");
    let other = total_bits - stats.literal_bits - stats.copy_bits;
    let share = |bits: u64| format!("{:.1}%", bits as f64 / total_bits as f64 * 100.0);
    egui::Grid::new("statistics").num_columns(4).spacing([12.0, 4.0]).show(ui, |ui| {
        for heading in ["", "Count", "On disk", "Produces"] {
            ui.weak(heading);
        }
        ui.end_row();
        let rows = [
            (
                Role::Literal,
                "Literals",
                Some(stats.literals),
                stats.literal_bits,
                stats.literal_output,
            ),
            (Role::Copy, "Copies", Some(stats.copies), stats.copy_bits, stats.copy_output),
            (Role::Framing, "Other", None, other, 0),
        ];
        for (role, name, count, bits, output) in rows {
            ui.horizontal(|ui| {
                swatch(ui, theme::role(role, ui.visuals()));
                ui.label(name);
            });
            ui.label(count.map_or("".into(), text::count));
            ui.label(format!("{} ({})", text::size(bits.div_ceil(8)), share(bits)));
            ui.label(if count.is_some() { text::size(output) } else { String::new() });
            ui.end_row();
        }
    });
}

fn location(bits: BitRange) -> [(&'static str, String); 2] {
    [("Position", text::offset(bits.start)), ("Size", text::bit_len(bits.len()))]
}

fn parents(
    ui: &mut Ui,
    doc: &Document,
    id: NodeId,
    include_self: bool,
    action: &mut Option<Action>,
) {
    let path = doc.path(id);
    let shown = if include_self { &path[..] } else { &path[..path.len() - 1] };
    if shown.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (i, &parent) in shown.iter().enumerate() {
            if i > 0 {
                ui.weak("›");
            }
            if ui.link(doc.node(parent).title()).clicked() {
                *action = Some(Action::Go(Selection::Node(parent)));
            }
        }
    });
    ui.add_space(2.0);
}

fn node(ui: &mut Ui, session: &Session, id: NodeId, action: &mut Option<Action>) {
    let doc = &*session.doc;
    let node = doc.node(id);
    parents(ui, doc, id, false, action);
    title(ui, node.role, &node.title());
    let mut rows = location(node.bits).to_vec();
    let output = node.output.end - node.output.start;
    if output > 0 {
        rows.push((
            "Produces",
            format!(
                "{} at {}",
                text::size(output),
                text::count(node.output.start - doc.file_start(node.output.start))
            ),
        ));
        rows.push(("Ratio", text::ratio(node.bits.len().div_ceil(8), output)));
    }
    facts(ui, "node", &rows);

    if output > 0 {
        let first = doc.segments().partition_point(|s| s.node < id);
        let mut stats = Stats::default();
        for segment in doc.segments()[first..].iter().take_while(|s| s.node < node.subtree_end) {
            stats.add(&segment.stats);
        }
        statistics(ui, &stats, node.bits.len());
        preview(ui, session, output);
    }
    let fields = doc.fields(id);
    if !fields.is_empty() {
        section(ui, "Contents");
        egui::Grid::new("contents").num_columns(2).spacing([14.0, 4.0]).striped(true).show(
            ui,
            |ui| {
                for (index, field) in fields.iter().enumerate() {
                    if ui.link(&field.name).clicked() {
                        *action = Some(Action::Go(Selection::Field { node: id, index }));
                    }
                    ui.add(egui::Label::new(&field.value).wrap());
                    ui.end_row();
                }
            },
        );
    }
}

fn field(ui: &mut Ui, session: &Session, id: NodeId, index: usize, action: &mut Option<Action>) {
    let doc = &*session.doc;
    let Some(field) = doc.fields(id).into_iter().nth(index) else { return };
    parents(ui, doc, id, true, action);
    title(ui, field.role, &field.name);
    let mut rows = vec![("Value", field.value.clone())];
    rows.extend(location(field.bits));
    rows.push(("Stored as", raw(doc, &field, doc.is_bit_packed(id))));
    facts(ui, "field", &rows);
}

/// The bits or bytes a field consists of.
fn raw(doc: &Document, field: &Field, packed: bool) -> String {
    if packed {
        text::bits(doc.data(), field.bits, 64)
    } else if field.bits.is_byte_aligned() {
        text::hex(doc.data(), field.bits, 16)
    } else {
        text::bits(doc.data(), field.bits, 8).chars().rev().collect()
    }
}

fn element(ui: &mut Ui, session: &Session, at: ElementRef, action: &mut Option<Action>) {
    let doc = &*session.doc;
    let element = doc.element(at);
    let node = doc.segment(at.segment).node;
    parents(ui, doc, node, true, action);
    let name = match element.kind {
        ElementKind::LiteralByte(_) | ElementKind::LiteralRun { .. } => "Literal",
        ElementKind::Copy { .. } => "Copy",
        ElementKind::End => "End of block",
    };
    title(ui, element.role(), name);
    let mut rows = Vec::new();
    match element.kind {
        ElementKind::Copy { distance } => {
            rows.push(("Length", text::plural(element.output_len, "byte")));
            rows.push(("Distance", format!("{} back", text::plural(distance, "byte"))));
        }
        ElementKind::LiteralRun { .. } => {
            rows.push(("Length", text::plural(element.output_len, "byte")));
        }
        ElementKind::LiteralByte(byte) => {
            rows.push(("Byte", text::element(doc, &element).replacen("Literal ", "", 1)));
            rows.push(("Value", format!("{byte} (0x{byte:02x})")));
        }
        ElementKind::End => {}
    }
    rows.extend(location(element.bits));
    rows.push((
        "Element",
        format!(
            "{} of {}",
            text::count(at.index + 1),
            text::count(doc.segment(at.segment).element_count)
        ),
    ));
    if element.output_len > 0 {
        rows.push((
            "Writes at",
            text::count(element.output_start - doc.file_start(element.output_start)),
        ));
    }
    facts(ui, "element", &rows);

    let fields = doc.element_fields(at);
    if fields.len() > 1 || element.output_len == 1 {
        section(ui, "How it is stored");
        let packed = doc.is_bit_packed(node);
        egui::Grid::new("parts").num_columns(3).spacing([12.0, 4.0]).show(ui, |ui| {
            for field in &fields {
                ui.monospace(raw(doc, field, packed));
                ui.weak(&field.name);
                ui.label(&field.value);
                ui.end_row();
            }
        });
    }
    if element.output_len > 0 {
        preview(ui, session, element.output_len);
    }
    if let ElementKind::Copy { distance } = element.kind {
        references(ui, session, &element, distance, action);
    }
}

fn preview(ui: &mut Ui, session: &Session, total: u64) {
    section(ui, "Decompresses to");
    let Some(preview) = &session.details.preview else {
        ui.spinner();
        return;
    };
    ui.add(
        egui::Label::new(RichText::new(text::printable(preview.iter().copied())).monospace())
            .wrap(),
    );
    if preview.iter().flatten().any(|b| !(b' '..=b'~').contains(b)) && preview.len() <= 64 {
        let hex = RichText::new(text::preview_hex(preview)).monospace().weak();
        ui.add(egui::Label::new(hex).wrap());
    }
    if total > PREVIEW_BYTES {
        ui.weak(format!("First {PREVIEW_BYTES} of {} bytes", text::count(total)));
    }
    if preview.iter().any(Option::is_none) {
        ui.weak(
            "Bytes shown as ? could not be determined. They may come from a preset dictionary.",
        );
    }
}

fn references(
    ui: &mut Ui,
    session: &Session,
    element: &compreviz_core::Element,
    distance: u64,
    action: &mut Option<Action>,
) {
    let doc = &*session.doc;
    section(ui, "Copied from");
    if let Some(range) = doc.copied_range(element) {
        let file = doc.file_start(range.start);
        let (start, end) = (text::count(range.start - file), text::count(range.end - 1 - file));
        ui.weak(format!("Decompressed bytes {start} to {end}, produced by:"));
    }
    if distance < element.output_len {
        ui.weak("The copy is longer than its distance, so it repeats its own beginning.");
    }
    if session.details.sources.is_empty() {
        ui.weak("Data outside this file, such as a preset dictionary.");
    }
    source_list(ui, doc, "sources", &session.details.sources, action);

    ui.add_space(8.0);
    let mut trace = session.trace_origins;
    if ui.checkbox(&mut trace, "Trace back to the original literals").changed() {
        *action = Some(Action::Trace(trace));
    }
    if !trace || session.details.sources.is_empty() {
        return;
    }
    let Some(origins) = &session.details.origins else {
        ui.spinner();
        return;
    };
    let chain = u64::from(origins.longest_chain);
    ui.weak(format!(
        "{}, through at most {}:",
        text::plural(origins.literals.len() as u64, "literal"),
        if chain == 1 { "1 copy".into() } else { format!("{} copies", text::count(chain)) },
    ));
    if origins.external {
        ui.weak("Some bytes come from outside this file.");
    }
    source_list(ui, doc, "origins", &origins.literals, action);
}

fn source_list(
    ui: &mut Ui,
    doc: &Document,
    id: &str,
    sources: &[Source],
    action: &mut Option<Action>,
) {
    egui::Grid::new(id).num_columns(2).spacing([12.0, 3.0]).show(ui, |ui| {
        for source in sources.iter().take(MAX_LISTED) {
            let link = egui::Link::new(RichText::new(text::offset(source.bits.start)).monospace());
            if ui.add(link).clicked() {
                *action = Some(Action::Go(Selection::Element(source.element)));
            }
            let line = text::element(doc, &doc.element(source.element));
            ui.add(egui::Label::new(line).truncate());
            ui.end_row();
        }
    });
    if sources.len() > MAX_LISTED {
        ui.weak(format!("and {} more", text::count((sources.len() - MAX_LISTED) as u64)));
    }
}

/// What is under the pointer.
pub fn tooltip(ui: &mut Ui, doc: &Document, target: Selection) {
    match target {
        Selection::Node(id) => {
            ui.label(doc.node(id).title());
        }
        Selection::Field { node, index } => {
            let Some(field) = doc.fields(node).into_iter().nth(index) else { return };
            ui.strong(&field.name);
            ui.label(&field.value);
            ui.weak(format!(
                "{} · {}",
                text::offset(field.bits.start),
                text::bit_len(field.bits.len())
            ));
        }
        Selection::Element(at) => {
            let element = doc.element(at);
            ui.strong(text::element(doc, &element));
            ui.weak(format!(
                "{} · {}",
                text::offset(element.bits.start),
                text::bit_len(element.bits.len())
            ));
        }
    }
}
