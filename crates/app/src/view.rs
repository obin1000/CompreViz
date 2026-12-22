//! The binary view: the bytes or bits of the file, grouped by what they are.
//!
//! Every leaf of the structure gets a heading and starts on a new row. Files
//! can have hundreds of millions of rows, more than `egui::ScrollArea` can
//! address with `f32` positions, so scrolling is done here in whole rows.

use std::collections::HashMap;
use std::sync::Arc;

use compreviz_core::{BitRange, Document, ElementKind, Field, NodeId, Role};
use eframe::egui::{
    self, Align2, Color32, FontId, Key, Modifiers, Painter, Pos2, Rect, Sense, Shape, Stroke,
    StrokeKind, Visuals, pos2, vec2,
};

use crate::session::{Selection, Session};
use crate::theme::{self, Shade};
use crate::{inspector, text};

const ROW: f32 = 21.0;
const FONT: FontId = FontId::monospace(13.0);
const SCROLLBAR: f32 = 14.0;
/// Characters reserved for offsets on the left.
const GUTTER: f32 = 12.0;
/// Columns of the list, in characters after the gutter.
const LIST_MEANING: f32 = 7.0;
const LIST_RAW: f32 = 48.0;
/// More lines than this would only be clutter.
const MAX_CONNECTORS: usize = 48;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Hex,
    Bits,
    List,
}

impl Mode {
    /// Width of a byte in characters, including the gap after it.
    fn byte_chars(self) -> f32 {
        if self == Self::Bits { 9.0 } else { 3.0 }
    }
}

/// Which row everything is on.
struct Layout {
    mode: Mode,
    bytes_per_row: u64,
    /// The row of each leaf's heading, and finally the number of rows.
    starts: Vec<u64>,
}

impl Layout {
    fn new(doc: &Document, mode: Mode, bytes_per_row: u64) -> Self {
        let mut row = 0;
        let mut starts = Vec::with_capacity(doc.leaves().len() + 1);
        for &id in doc.leaves() {
            starts.push(row);
            let node = doc.node(id);
            row += 1 + match (mode, node.segment) {
                (Mode::List, Some(segment)) => doc.segment(segment).element_count,
                (Mode::List, None) => node.field_count.into(),
                _ => (node.bits.end_byte() - node.bits.first_byte()).div_ceil(bytes_per_row),
            };
        }
        starts.push(row);
        Self { mode, bytes_per_row, starts }
    }

    fn total(&self) -> u64 {
        *self.starts.last().expect("never empty")
    }

    /// The leaf whose heading or contents are on `row`.
    fn leaf_at(&self, row: u64) -> usize {
        (self.starts.partition_point(|&start| start <= row) - 1).min(self.starts.len() - 2)
    }

    fn row_of(&self, doc: &Document, bit: u64) -> u64 {
        let Some(leaf) = doc.leaf_index_at(bit) else { return self.total() };
        let id = doc.leaves()[leaf];
        let within = match self.mode {
            Mode::List => match doc.element_at_bit(bit) {
                Some(at) => at.index,
                None => {
                    let fields = doc.fields(id);
                    fields.iter().position(|f| f.bits.contains(bit)).unwrap_or(0) as u64
                }
            },
            _ => (bit / 8 - doc.node(id).bits.first_byte()) / self.bytes_per_row,
        };
        self.starts[leaf] + 1 + within
    }

    /// The first bit shown on `row`. Headings stand for the leaf's first bit.
    fn bit_at(&self, doc: &Document, row: u64) -> u64 {
        let leaf = self.leaf_at(row);
        let node = doc.node(doc.leaves()[leaf]);
        let Some(within) = row.checked_sub(self.starts[leaf] + 1) else { return node.bits.start };
        match (self.mode, node.segment) {
            (Mode::List, Some(segment)) => {
                let index = within.min(doc.segment(segment).element_count - 1);
                doc.element(compreviz_core::ElementRef { segment, index }).bits.start
            }
            (Mode::List, None) => doc
                .fields(doc.leaves()[leaf])
                .get(within as usize)
                .map_or(node.bits.start, |field| field.bits.start),
            _ => {
                let byte = node.bits.first_byte() + within * self.bytes_per_row;
                (byte * 8).clamp(node.bits.start, node.bits.end - 1)
            }
        }
    }
}

/// A stretch of bits drawn in one colour.
struct Span {
    bits: BitRange,
    role: Role,
    shade: Shade,
    target: Selection,
}

/// Where something was drawn, for hit testing.
struct Hit {
    rect: Rect,
    target: Selection,
}

pub struct View {
    pub mode: Mode,
    /// The row at the top of the view; may be part of the way into a row.
    top: f64,
    layout: Option<Layout>,
    fields: HashMap<NodeId, Arc<Vec<Field>>>,
}

impl View {
    pub fn new() -> Self {
        Self { mode: Mode::Hex, top: 0.0, layout: None, fields: HashMap::new() }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, session: &mut Session) {
        let doc = session.doc.clone();
        let (outer, response) =
            ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let area = Rect::from_min_max(outer.min, outer.max - vec2(SCROLLBAR, 0.0));
        let probe = ui.painter().layout_no_wrap("0".repeat(100), FONT, Color32::WHITE);
        let char_width = probe.size().x / 100.0;

        let old_mode = self.layout.as_ref().map(|layout| layout.mode);
        self.update_layout(&doc, area, char_width);
        if old_mode.is_some_and(|mode| mode != self.mode)
            && let Some(bits) = session.selected_bits()
            && bits.start < session.visible.end
            && session.visible.start < bits.end
        {
            // Keep looking at the same thing, not just the same place.
            session.reveal = session.reveal.or(Some(bits.start));
        }
        let layout = self.layout.as_ref().expect("just updated");
        let total = layout.total();
        let visible_rows = f64::from(area.height() / ROW);
        let max_top = (total as f64 + 1.0 - visible_rows).max(0.0);

        if response.hovered() {
            let delta = ui.input(|i| i.smooth_scroll_delta.y);
            self.top -= f64::from(delta / ROW);
        }
        self.scroll_with_keys(ui, visible_rows, max_top);
        self.scroll_with_bar(ui, outer, visible_rows, max_top, total);
        let layout = self.layout.as_ref().expect("just updated");
        if let Some(bit) = session.reveal.take() {
            let row = layout.row_of(&doc, bit) as f64;
            if row < self.top + 1.0 || row > self.top + visible_rows - 2.0 {
                self.top = row - (visible_rows / 3.0).floor();
            }
        }
        self.top = self.top.clamp(0.0, max_top);

        if self.fields.len() > 1000 {
            self.fields.clear();
        }
        let painter = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
        let mut frame = Frame {
            doc: &doc,
            layout,
            painter,
            visuals: ui.visuals().clone(),
            area,
            char_width,
            top: self.top,
            hits: Vec::new(),
        };
        frame.paint(&mut self.fields);
        frame.paint_relations(session);
        let hits = frame.hits;

        let first = layout.bit_at(&doc, self.top as u64);
        let end_row = (self.top + visible_rows).ceil() as u64;
        let end = if end_row >= total { doc.total_bits() } else { layout.bit_at(&doc, end_row) };
        session.visible = BitRange::new(first, end.max(first));

        let hovered = response.hover_pos().and_then(|pos| {
            hits.iter().rev().find(|hit| hit.rect.contains(pos)).map(|hit| hit.target)
        });
        if let Some(target) = hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            if response.clicked() {
                session.select(target, ui.ctx());
            }
            if !matches!(target, Selection::Node(_)) {
                response.on_hover_ui_at_pointer(|ui| inspector::tooltip(ui, &doc, target));
            }
        }
    }

    /// Recomputes the layout if needed, keeping the same data at the top.
    fn update_layout(&mut self, doc: &Document, area: Rect, char_width: f32) {
        let chars = area.width() / char_width - GUTTER - 1.0;
        let fitting = (chars / self.mode.byte_chars()).max(1.0) as u64;
        let bytes_per_row = match self.mode {
            Mode::List => 1,
            Mode::Hex => (fitting / 8 * 8).clamp(8, 64),
            Mode::Bits => (fitting / 4 * 4).clamp(4, 16),
        };
        match &self.layout {
            Some(old) if old.mode == self.mode && old.bytes_per_row == bytes_per_row => {}
            Some(old) => {
                let bit = old.bit_at(doc, self.top as u64);
                let at_start = self.top < 1.0;
                let new = Layout::new(doc, self.mode, bytes_per_row);
                self.top = if at_start { 0.0 } else { new.row_of(doc, bit) as f64 };
                self.layout = Some(new);
            }
            None => self.layout = Some(Layout::new(doc, self.mode, bytes_per_row)),
        }
    }

    fn scroll_with_keys(&mut self, ui: &egui::Ui, visible_rows: f64, max_top: f64) {
        if ui.memory(|m| m.focused().is_some()) {
            return;
        }
        ui.input_mut(|input| {
            let mut pressed = |key| input.consume_key(Modifiers::NONE, key);
            if pressed(Key::PageDown) {
                self.top += visible_rows - 2.0;
            }
            if pressed(Key::PageUp) {
                self.top -= visible_rows - 2.0;
            }
            if pressed(Key::ArrowDown) {
                self.top += 1.0;
            }
            if pressed(Key::ArrowUp) {
                self.top -= 1.0;
            }
            if pressed(Key::Home) {
                self.top = 0.0;
            }
            if pressed(Key::End) {
                self.top = max_top;
            }
        });
    }

    fn scroll_with_bar(
        &mut self,
        ui: &egui::Ui,
        outer: Rect,
        visible_rows: f64,
        max_top: f64,
        total: u64,
    ) {
        if max_top <= 0.0 {
            return;
        }
        let track =
            Rect::from_min_max(pos2(outer.right() - SCROLLBAR + 3.0, outer.top()), outer.max);
        let share = (visible_rows / total as f64) as f32;
        let thumb_height = (track.height() * share).clamp(28.0, track.height());
        let travel = track.height() - thumb_height;
        let response = ui.interact(track, ui.scope_id().with("scrollbar"), Sense::click_and_drag());
        if let Some(pos) = response.interact_pointer_pos()
            && travel > 0.0
        {
            let fraction = (pos.y - track.top() - thumb_height / 2.0) / travel;
            self.top = f64::from(fraction.clamp(0.0, 1.0)) * max_top;
        }
        let y = track.top() + travel * (self.top / max_top).clamp(0.0, 1.0) as f32;
        let thumb =
            Rect::from_min_size(pos2(track.left(), y), vec2(track.width() - 2.0, thumb_height));
        let color = ui.style().interact(&response).bg_fill;
        ui.painter().rect_filled(thumb, 4, color);
    }
}

/// Where `bits` are written on the row that shows `row`, in characters after
/// the gutter: at most three pieces, from the first bit to the last.
///
/// Bytes have their most significant bit on the left, except where packed data
/// is written bit by bit. What starts or ends inside a byte can then be in
/// separate places: the rest of the first byte is on its left, and the start
/// of the last byte on its right.
fn columns(mode: Mode, bits: BitRange, row: BitRange, packed: bool) -> Vec<(f32, f32)> {
    let (start, end) = (bits.start.max(row.start), bits.end.min(row.end));
    if start >= end {
        return Vec::new();
    }
    let is_aligned = BitRange::new(start, end).is_byte_aligned();
    let column = |byte: u64, place: u64| {
        let at = byte as f32 * mode.byte_chars();
        match mode {
            // Leaves some space between bytes, because the pieces on both
            // sides of it are not neighbours in the data.
            Mode::Hex if packed && !is_aligned => at - 0.35 + place as f32 / 8.0 * 2.7,
            Mode::Hex => at - 0.5 + place as f32 / 8.0 * 3.0,
            _ => at + place as f32,
        }
    };
    let (first, last) = ((start - row.start) / 8, (end - 1 - row.start) / 8);
    let (from, to) = (start % 8, (end - 1) % 8 + 1);
    if mode == Mode::Bits && packed {
        return vec![(column(first, from), column(last, to))];
    }
    let in_byte = |byte, from, to| (column(byte, 8 - to), column(byte, 8 - from));
    if first == last {
        return vec![in_byte(first, from, to)];
    }
    let mut pieces = Vec::new();
    let (mut whole_start, mut whole_end) = (first, last + 1);
    if from > 0 {
        pieces.push(in_byte(first, from, 8));
        whole_start += 1;
    }
    if to < 8 {
        whole_end -= 1;
    }
    if whole_start < whole_end {
        pieces.push((column(whole_start, 0), column(whole_end - 1, 8)));
    }
    if to < 8 {
        pieces.push(in_byte(last, 0, to));
    }
    pieces
}

/// Everything needed to draw one frame.
struct Frame<'a> {
    doc: &'a Document,
    layout: &'a Layout,
    painter: Painter,
    visuals: Visuals,
    area: Rect,
    char_width: f32,
    top: f64,
    hits: Vec<Hit>,
}

impl Frame<'_> {
    fn y(&self, row: u64) -> f32 {
        self.area.top() + ((row as f64 - self.top) * f64::from(ROW)) as f32
    }

    /// The left edge of a column, counted in characters after the gutter.
    fn x(&self, column: f32) -> f32 {
        self.area.left() + (GUTTER + column) * self.char_width
    }

    fn text(&self, pos: Pos2, text: impl ToString, color: Color32) -> Rect {
        self.painter.text(pos, Align2::LEFT_CENTER, text, FONT, color)
    }

    fn paint(&mut self, cache: &mut HashMap<NodeId, Arc<Vec<Field>>>) {
        let last = (self.top + f64::from(self.area.height() / ROW)).ceil() as u64;
        let last = last.min(self.layout.total());
        let mut row = self.top as u64;
        while row < last {
            let leaf = self.layout.leaf_at(row);
            let id = self.doc.leaves()[leaf];
            let (heading, end) = (self.layout.starts[leaf], self.layout.starts[leaf + 1].min(last));
            if row == heading {
                self.paint_heading(id, row);
                row += 1;
            }
            if row < end {
                let fields =
                    cache.entry(id).or_insert_with(|| Arc::new(self.doc.fields(id))).clone();
                let within = row - heading - 1..end - heading - 1;
                if self.layout.mode == Mode::List {
                    self.paint_list(id, &fields, heading + 1, within);
                } else {
                    self.paint_grid(id, &fields, heading + 1, within);
                }
            }
            row = end.max(row);
        }
    }

    fn paint_heading(&mut self, id: NodeId, row: u64) {
        let node = self.doc.node(id);
        let rect =
            Rect::from_min_size(pos2(self.area.left(), self.y(row)), vec2(self.area.width(), ROW));
        self.painter.rect_filled(rect.shrink2(vec2(0.0, 1.0)), 3, self.visuals.faint_bg_color);
        let swatch = Rect::from_center_size(rect.left_center() + vec2(10.0, 0.0), vec2(8.0, 8.0));
        self.painter.rect_filled(swatch, 2, theme::role(node.role, &self.visuals));

        let path = self.doc.path(id);
        let titles: Vec<_> = path.iter().map(|&id| self.doc.node(id).title()).collect();
        let font = FontId::proportional(13.0);
        let width = |text: &str| {
            let color = self.visuals.strong_text_color();
            self.painter.layout_no_wrap(text.to_owned(), font.clone(), color).size().x
        };
        // Leave some space for the size on the right.
        let available = rect.width() - 22.0 - 80.0;
        let title = titles.join("  ›  ");
        let name = &self.doc.node(path[0]).detail;
        let title = text::shorten_name(&title, name, |text| width(text) <= available);
        let middle = rect.center().y;
        let title = self.painter.text(
            pos2(rect.left() + 22.0, middle),
            Align2::LEFT_CENTER,
            title,
            font.clone(),
            self.visuals.strong_text_color(),
        );
        let mut facts = text::bit_len(node.bits.len());
        if let Some(segment) = node.segment {
            let segment = self.doc.segment(segment);
            if segment.element_count > 1 {
                facts = format!("{} · {facts}", text::plural(segment.element_count, "element"));
            }
            facts.push_str(&format!(
                " to {}",
                text::size(segment.output.end - segment.output.start)
            ));
        }
        let galley = self.painter.layout_no_wrap(facts, font, self.visuals.weak_text_color());
        let x = rect.right() - galley.size().x - 8.0;
        if x > title.right() + 12.0 {
            let y = middle - galley.size().y / 2.0;
            self.painter.galley(pos2(x, y), galley, self.visuals.weak_text_color());
        }
        self.hits.push(Hit { rect, target: Selection::Node(id) });
    }

    /// The coloured parts of a leaf that overlap `range`.
    fn spans(&self, id: NodeId, fields: &[Field], range: BitRange) -> Vec<Span> {
        let Some(segment) = self.doc.node(id).segment else {
            let overlaps = |f: &Field| f.bits.start < range.end && range.start < f.bits.end;
            return fields
                .iter()
                .enumerate()
                .filter(|(_, field)| overlaps(field))
                .map(|(index, field)| Span {
                    bits: field.bits,
                    role: field.role,
                    shade: Shade::alternating(index as u64),
                    target: Selection::Field { node: id, index },
                })
                .collect();
        };
        let mut spans = Vec::new();
        let count = self.doc.segment(segment).element_count;
        let Some(mut at) = self.doc.element_at_bit(range.start) else { return spans };
        while at.index < count {
            let element = self.doc.element(at);
            if element.bits.start >= range.end {
                break;
            }
            let (role, target) = (element.role(), Selection::Element(at));
            let shade = Shade::alternating(at.index);
            let mut bits = element.bits;
            if let ElementKind::LiteralRun { data } = element.kind
                && data * 8 > bits.start
            {
                // Set the instruction apart from the bytes it is about.
                let header = BitRange::new(bits.start, data * 8);
                spans.push(Span { bits: header, role, shade: Shade::Strong, target });
                bits.start = header.end;
            }
            spans.push(Span { bits, role, shade, target });
            at.index += 1;
        }
        spans
    }

    /// The bits shown on a row of a leaf in the grid.
    fn row_bits(&self, id: NodeId, within: u64) -> BitRange {
        let first = self.doc.node(id).bits.first_byte() + within * self.layout.bytes_per_row;
        BitRange::new(first * 8, (first + self.layout.bytes_per_row) * 8)
    }

    /// Where `bits` are drawn on the row at height `y` that shows `row`.
    fn rects(&self, bits: BitRange, row: BitRange, y: f32, packed: bool) -> Vec<Rect> {
        columns(self.layout.mode, bits, row, packed)
            .into_iter()
            .map(|(from, to)| {
                let (left, right) = (self.x(from), self.x(to));
                Rect::from_min_max(pos2(left + 0.5, y + 1.0), pos2(right - 0.5, y + ROW - 1.0))
            })
            .collect()
    }

    fn paint_grid(
        &mut self,
        id: NodeId,
        fields: &[Field],
        first_row: u64,
        rows: std::ops::Range<u64>,
    ) {
        let node = self.doc.node(id);
        let packed = self.doc.is_bit_packed(id);
        let shown = BitRange::new(
            self.row_bits(id, rows.start).start.max(node.bits.start),
            self.row_bits(id, rows.end - 1).end.min(node.bits.end),
        );
        let spans = self.spans(id, fields, shown);
        let mut next = 0;
        for within in rows {
            let y = self.y(first_row + within);
            let row = self.row_bits(id, within);
            while next < spans.len() && spans[next].bits.end <= row.start {
                next += 1;
            }
            for span in spans[next..].iter().take_while(|span| span.bits.start < row.end) {
                let color = theme::fill(span.role, span.shade, &self.visuals);
                for rect in self.rects(span.bits, row, y, packed) {
                    self.painter.rect_filled(rect, 2, color);
                    self.hits.push(Hit { rect, target: span.target });
                }
            }

            let middle = y + ROW / 2.0;
            let offset = format!("{:08x}", row.start / 8);
            let gutter = pos2(self.area.left() + self.char_width, middle);
            self.text(gutter, offset, self.visuals.weak_text_color());
            let end = row.end_byte().min(node.bits.end_byte());
            let content = match self.layout.mode {
                Mode::Hex => {
                    text::hex(self.doc.data(), BitRange::new(row.start, end * 8), u64::MAX)
                }
                _ => self.bit_text(node.bits, row.first_byte()..end, packed),
            };
            self.text(pos2(self.x(0.0), middle), content, self.visuals.strong_text_color());
        }
    }

    /// Bytes written out as bits. Bits that belong to a neighbour are dots.
    fn bit_text(&self, owned: BitRange, bytes: std::ops::Range<u64>, packed: bool) -> String {
        let mut out = String::new();
        for byte in bytes {
            let value = self.doc.data()[byte as usize];
            for i in 0..8 {
                let bit = if packed { i } else { 7 - i };
                out.push(match (owned.contains(byte * 8 + bit), value >> bit & 1) {
                    (false, _) => '·',
                    (true, 0) => '0',
                    (true, _) => '1',
                });
            }
            out.push(' ');
        }
        out
    }

    fn paint_list(
        &mut self,
        id: NodeId,
        fields: &[Field],
        first_row: u64,
        rows: std::ops::Range<u64>,
    ) {
        let packed = self.doc.is_bit_packed(id);
        for within in rows {
            let y = self.y(first_row + within);
            let middle = y + ROW / 2.0;
            let (bits, parts, meaning, target, role);
            if let Some(segment) = self.doc.node(id).segment {
                let at = compreviz_core::ElementRef { segment, index: within };
                let element = self.doc.element(at);
                bits = element.bits;
                parts = self.doc.element_fields(at).iter().map(|f| f.bits).collect();
                meaning = text::element(self.doc, &element);
                role = element.role();
                target = Selection::Element(at);
            } else {
                let Some(field) = fields.get(within as usize) else { continue };
                bits = field.bits;
                parts = vec![field.bits];
                meaning = format!("{}: {}", field.name, field.value);
                role = field.role;
                target = Selection::Field { node: id, index: within as usize };
            }

            let weak = self.visuals.weak_text_color();
            let strong = self.visuals.strong_text_color();
            let row = Rect::from_min_size(pos2(self.area.left(), y), vec2(self.area.width(), ROW));
            self.text(pos2(row.left() + self.char_width, middle), text::offset(bits.start), weak);
            self.text(pos2(self.x(0.0), middle), short_len(bits.len()), weak);
            let shown = Rect::from_min_max(
                pos2(self.x(LIST_MEANING), row.top()),
                pos2(self.x(LIST_RAW - 1.0), row.bottom()),
            );
            self.painter.with_clip_rect(shown.intersect(self.area)).text(
                shown.left_center(),
                Align2::LEFT_CENTER,
                meaning,
                FONT,
                self.visuals.text_color(),
            );

            // Codes are told apart by alternating shades.
            let mut column = LIST_RAW;
            for (i, part) in parts.iter().enumerate() {
                let content = if packed {
                    text::bits(self.doc.data(), *part, 40)
                } else if part.is_byte_aligned() {
                    text::hex(self.doc.data(), *part, 10)
                } else {
                    // Part of a byte, written like the rest of a number.
                    text::bits(self.doc.data(), *part, 8).chars().rev().collect()
                };
                let width = content.chars().count() as f32;
                let rect = Rect::from_min_max(
                    pos2(self.x(column - 0.35), y + 2.0),
                    pos2(self.x(column + width + 0.35), y + ROW - 2.0),
                );
                let color = theme::fill(role, Shade::alternating(i as u64), &self.visuals);
                self.painter.rect_filled(rect, 2, color);
                self.text(pos2(self.x(column), middle), content, strong);
                column += width + 1.0;
            }
            self.hits.push(Hit { rect: row, target });
        }
    }

    /// Outlines the selection and what it refers to, and connects them.
    fn paint_relations(&self, session: &Session) {
        let Some(selected) = session.selected_bits() else { return };
        if let Some(Selection::Node(_)) = session.selection {
            self.paint_node_marker(selected);
            return;
        }
        let green = theme::source(&self.visuals);
        let from = self.outline(selected, Stroke::new(2.0, theme::selection(&self.visuals)));

        let origins = session.details.origins.iter().flat_map(|origins| &origins.literals);
        for (i, source) in origins.enumerate() {
            let to = self.outline(source.bits, Stroke::new(1.0, green));
            if i < MAX_CONNECTORS {
                self.connect(from, to, Stroke::new(1.0, green));
            }
        }
        for (i, source) in session.details.sources.iter().enumerate() {
            let to = self.outline(source.bits, Stroke::new(2.0, green));
            if i < MAX_CONNECTORS {
                self.connect(from, to, Stroke::new(2.0, green));
            }
        }
        // On top again, in case a source touches it.
        self.outline(selected, Stroke::new(2.0, theme::selection(&self.visuals)));
    }

    /// Draws around `bits` where they are visible. Returns the middle of the
    /// first piece; if that is out of sight, a point beyond the edge.
    fn outline(&self, bits: BitRange, stroke: Stroke) -> Pos2 {
        let (doc, layout) = (self.doc, self.layout);
        let first = layout.row_of(doc, bits.start);
        let last = layout.row_of(doc, bits.end - 1);
        let bottom = (self.top + f64::from(self.area.height() / ROW)).ceil() as u64;
        let mut anchor = None;
        for row in first.max(self.top as u64)..=last.min(bottom) {
            let leaf = layout.leaf_at(row);
            let Some(within) = row.checked_sub(layout.starts[leaf] + 1) else { continue };
            let id = doc.leaves()[leaf];
            let y = self.y(row);
            let rects = if layout.mode == Mode::List {
                let left = pos2(self.area.left() + 2.0, y + 1.0);
                vec![Rect::from_min_max(left, pos2(self.area.right() - 2.0, y + ROW - 1.0))]
            } else {
                self.rects(bits, self.row_bits(id, within), y, doc.is_bit_packed(id))
            };
            // Shows that the pieces belong together.
            for pair in rects.windows(2) {
                let y = pair[0].bottom();
                self.painter.hline(pair[0].right()..=pair[1].left(), y, stroke);
            }
            for rect in rects {
                self.painter.rect_stroke(rect, 2, stroke, StrokeKind::Middle);
                if row == first {
                    anchor.get_or_insert(rect.center());
                }
            }
        }
        anchor.unwrap_or_else(|| {
            let y = self.y(first).clamp(self.area.top() - 40.0, self.area.bottom() + 40.0);
            let column = if layout.mode == Mode::List {
                LIST_RAW
            } else {
                let leaf = doc.leaves()[doc.leaf_index_at(bits.start).unwrap_or(0)];
                let byte = bits.start / 8 - doc.node(leaf).bits.first_byte();
                (byte % layout.bytes_per_row) as f32 * layout.mode.byte_chars()
            };
            pos2(self.x(column), y)
        })
    }

    fn connect(&self, from: Pos2, to: Pos2, stroke: Stroke) {
        if !self.area.contains(from) && !self.area.contains(to) {
            return;
        }
        // Bulge sideways when both are on (nearly) the same column.
        let lift = ((to.y - from.y).abs() * 0.4).clamp(14.0, 120.0);
        let sign = if to.y <= from.y { -1.0 } else { 1.0 };
        let points = [from, from + vec2(0.0, sign * lift), to - vec2(0.0, sign * lift), to];
        self.painter.add(Shape::CubicBezier(egui::epaint::CubicBezierShape::from_points_stroke(
            points,
            false,
            Color32::TRANSPARENT,
            stroke,
        )));
        if self.area.contains(to) {
            self.painter.circle_filled(to, 2.5, stroke.color);
        }
    }

    /// A bar in the margin next to everything that belongs to a node.
    fn paint_node_marker(&self, bits: BitRange) {
        if bits.is_empty() {
            return;
        }
        let first = self.layout.row_of(self.doc, bits.start).saturating_sub(1);
        let last = self.layout.row_of(self.doc, bits.end - 1) + 1;
        let top = self.y(first).max(self.area.top() - 10.0);
        let bottom = self.y(last).min(self.area.bottom() + 10.0);
        let bar = Rect::from_min_max(
            pos2(self.area.left(), top + 1.0),
            pos2(self.area.left() + 3.0, bottom - 1.0),
        );
        self.painter.rect_filled(bar, 1, theme::selection(&self.visuals));
    }
}

fn short_len(bits: u64) -> String {
    if bits < 1000 && !bits.is_multiple_of(8) || bits < 32 {
        format!("{bits} b")
    } else {
        format!("{} B", bits.div_ceil(8))
    }
}

#[cfg(test)]
mod tests {
    use compreviz_core::Control;
    use egui_kittest::Harness;

    use super::*;
    use crate::loading::Input;

    /// Which part of a row belongs to a digit, including the space around it.
    fn digit_columns(digit: u64) -> (f32, f32) {
        let at = (digit / 2 * 3) as f32;
        if digit.is_multiple_of(2) { (at - 0.5, at + 1.0) } else { (at + 1.0, at + 2.5) }
    }

    /// The bits that a digit stands for: the high half of a byte comes first.
    fn digit_bits(digit: u64) -> BitRange {
        let start = digit / 2 * 8 + if digit.is_multiple_of(2) { 4 } else { 0 };
        BitRange::new(start, start + 4)
    }

    fn overlaps(a: BitRange, b: BitRange) -> bool {
        a.start < b.end && b.start < a.end
    }

    #[test]
    fn colours_are_under_the_digits_that_hold_the_bits() {
        let row = BitRange::bytes(0, 6);
        for start in 0..48 {
            for end in start + 1..=48 {
                let bits = BitRange::new(start, end);
                for packed in [false, true] {
                    let pieces = columns(Mode::Hex, bits, row, packed);
                    for digit in 0..12 {
                        let (left, right) = digit_columns(digit);
                        let is_coloured = pieces
                            .iter()
                            .any(|piece| piece.0 < right - 0.001 && left + 0.001 < piece.1);
                        let expected = overlaps(bits, digit_bits(digit));
                        assert_eq!(is_coloured, expected, "{bits:?}, digit {digit}, {packed}");
                    }
                }
            }
        }
    }

    /// Every bit has its own place, whichever symbol it belongs to.
    #[test]
    fn neighbours_do_not_overlap() {
        let row = BitRange::bytes(0, 3);
        for mode in [Mode::Hex, Mode::Bits] {
            for packed in [false, true] {
                for (a, b) in (1..24).flat_map(|a| (a + 1..=24).map(move |b| (a, b))) {
                    let before = columns(mode, BitRange::new(0, a), row, packed);
                    let after = columns(mode, BitRange::new(a, b), row, packed);
                    for (p, q) in before.iter().flat_map(|p| after.iter().map(move |q| (p, q))) {
                        let overlap = p.1.min(q.1) - p.0.max(q.0);
                        // Whole bytes may use the space between bytes.
                        assert!(overlap < 0.16, "{mode:?} {packed} 0..{a}..{b}: {p:?} {q:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn clicking_a_digit_selects_what_it_holds() {
        let data: &[u8] = include_bytes!("../../core/tests/fixtures/gnu-gzip.gz");
        let doc = Document::parse(data.into(), None, "", &Control::default()).unwrap();
        let session = Session::new(doc, Input::Bytes("sample.gz".into(), data.into()));
        let mut harness = Harness::builder().with_size([700.0, 600.0]).build_ui_state(
            |ui, (view, session, corner): &mut (View, Session, Pos2)| {
                *corner = ui.max_rect().min;
                view.show(ui, session);
            },
            (View::new(), session, Pos2::ZERO),
        );
        harness.run();
        let probe = harness.ctx.fonts_mut(|fonts| fonts.glyph_width(&FONT, '0'));
        let (view, session, corner) = harness.state();
        let doc = session.doc.clone();
        let layout = view.layout.as_ref().unwrap();
        let first = doc.leaves().iter().position(|&id| doc.is_bit_packed(id)).unwrap();
        let mut places = Vec::new();
        for leaf in first..first + 2 {
            let bits = doc.node(doc.leaves()[leaf]).bits;
            let first_byte = bits.first_byte();
            // The first and last bytes can be shared with other parts.
            for digit in 2..layout.bytes_per_row * 2 {
                let held = digit_bits(digit);
                let held = BitRange::new(held.start + first_byte * 8, held.end + first_byte * 8);
                let column = (digit / 2 * 3 + digit % 2) as f32 + 0.5;
                let row = (layout.starts[leaf] + 1) as f32;
                let offset = vec2((GUTTER + column) * probe, (row + 0.5) * ROW);
                places.push((*corner + offset, held));
            }
        }
        assert!(places.len() > 40);
        for (pos, held) in places {
            harness.state_mut().1.deselect();
            harness.hover_at(pos);
            harness.step();
            harness.drag_at(pos);
            harness.step();
            harness.drop_at(pos);
            harness.step();
            let selected = harness.state().1.selected_bits();
            assert!(
                selected.is_some_and(|bits| overlaps(bits, held)),
                "{selected:?} instead of something in {held:?}"
            );
        }
    }
}
