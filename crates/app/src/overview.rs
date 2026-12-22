//! The strip along the top that shows the whole file at once.

use compreviz_core::{Document, Role, Stats};
use eframe::egui::{self, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::session::Session;
use crate::{text, theme};

const HEIGHT: f32 = 44.0;

/// What a column of pixels stands for.
#[derive(Clone, Copy)]
enum Column {
    /// Shares of the bits spent on literals and copies.
    Data {
        literal: f32,
    },
    Other(Role),
}

#[derive(Default)]
pub struct Overview {
    columns: Vec<Column>,
}

impl Overview {
    fn update(&mut self, doc: &Document, width: usize) {
        if self.columns.len() == width {
            return;
        }
        let total = doc.total_bits();
        self.columns = (0..width as u64)
            .map(|x| {
                // Go by the largest part in the column, or small ones would
                // stand out where they happen to be hit.
                let node = [1, 2, 3]
                    .into_iter()
                    .filter_map(|quarter| {
                        let bit = (u128::from(total) * u128::from(4 * x + quarter)
                            / (4 * width as u128)) as u64;
                        let leaf = doc.leaf_index_at(bit)?;
                        Some(doc.node(doc.leaves()[leaf]))
                    })
                    .max_by_key(|node| node.bits.len())
                    .expect("inside the file");
                match node.segment {
                    Some(segment) => {
                        let Stats { literal_bits, copy_bits, .. } = doc.segment(segment).stats;
                        let sum = (literal_bits + copy_bits).max(1);
                        Column::Data { literal: literal_bits as f32 / sum as f32 }
                    }
                    None => Column::Other(node.role),
                }
            })
            .collect();
    }

    pub fn show(&mut self, ui: &mut egui::Ui, session: &mut Session) {
        let doc = session.doc.clone();
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::click_and_drag());
        let total = doc.total_bits();
        if total == 0 || rect.width() < 1.0 {
            return;
        }
        self.update(&doc, rect.width() as usize);

        let painter = ui.painter().with_clip_rect(rect.expand(2.0));
        let visuals = ui.visuals();
        let bar = rect.shrink2(vec2(0.0, 5.0));
        let paint = |x: f32, from: f32, to: f32, color: Color32| {
            let y = |share: f32| bar.top() + bar.height() * share;
            painter.rect_filled(
                Rect::from_min_max(pos2(x, y(from)), pos2(x + 1.0, y(to))),
                0,
                color,
            );
        };
        for (i, column) in self.columns.iter().enumerate() {
            let x = rect.left() + i as f32;
            match *column {
                Column::Data { literal } => {
                    paint(x, 0.0, literal, theme::role(Role::Literal, visuals));
                    paint(x, literal, 1.0, theme::role(Role::Copy, visuals));
                }
                Column::Other(role) => paint(x, 0.0, 1.0, theme::role(role, visuals)),
            }
        }

        let x = |bit: u64| rect.left() + (bit as f64 / total as f64) as f32 * rect.width();
        // Separate the parts, unless they are too narrow to tell apart.
        if doc.leaves().len() as f32 * 8.0 < rect.width() {
            for &id in &doc.leaves()[1..] {
                let x = x(doc.node(id).bits.start);
                painter.vline(x, bar.y_range(), Stroke::new(1.0, theme::surface(visuals)));
            }
        }
        let green = Stroke::new(1.5, theme::source(visuals));
        for source in session.details.sources.iter().take(500) {
            painter.vline(x(source.bits.start), rect.y_range(), green);
        }
        if let Some(bits) = session.selected_bits() {
            let stroke = Stroke::new(1.5, theme::selection(visuals));
            painter.vline(x(bits.start), rect.y_range(), stroke);
        }

        let (left, right) = (x(session.visible.start), x(session.visible.end));
        let window = Rect::from_x_y_ranges(left..=right.max(left + 4.0), rect.y_range());
        painter.rect(
            window,
            3,
            theme::selection(visuals).gamma_multiply(0.18),
            Stroke::new(1.5, theme::selection(visuals)),
            StrokeKind::Inside,
        );

        let bit_at = |x: f32| {
            let share = ((x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            ((f64::from(share) * total as f64) as u64).min(total - 1)
        };
        if let Some(pos) = response.interact_pointer_pos() {
            session.reveal = Some(bit_at(pos.x));
        }
        if let Some(pos) = response.hover_pos() {
            let bit = bit_at(pos.x);
            response.on_hover_ui_at_pointer(|ui| {
                let leaf = doc.leaves()[doc.leaf_index_at(bit).expect("inside the file")];
                let path = doc.path(leaf);
                for &id in &path {
                    ui.label(doc.node(id).title());
                }
                ui.weak(format!(
                    "at {} · {}",
                    text::offset(bit / 8 * 8),
                    text::bit_len(doc.node(leaf).bits.len())
                ));
                if let Some(Column::Data { literal }) =
                    self.columns.get((pos.x - rect.left()) as usize)
                {
                    ui.weak(format!(
                        "{:.0}% of the bits hold literals, {:.0}% copies",
                        literal * 100.0,
                        100.0 - literal * 100.0
                    ));
                }
            });
        }
    }
}
