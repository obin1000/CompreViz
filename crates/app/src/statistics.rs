//! Properties, distributions and models of the data in the file or a part of
//! it.

use compreviz_core::{Analysis, Distribution, NodeId, Role};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Ui, pos2, vec2,
};

use crate::background::Task;
use crate::session::Session;
use crate::{text, theme};

const CHART_HEIGHT: f32 = 76.0;
/// Charts of more different values than this group them by size.
const MAX_SINGLE_VALUES: u64 = 300;

#[derive(Default)]
pub struct StatisticsView {
    /// The part of the file that the statistics are about.
    scope: Option<Option<NodeId>>,
    task: Option<Task<Option<Analysis>>>,
    analysis: Option<Analysis>,
}

/// The smallest part around the selection that has decompressed data.
/// `None` stands for the whole file.
pub fn scope(session: &Session) -> Option<NodeId> {
    let path = session.doc.path(session.selected_node()?);
    path.into_iter().rev().find(|&id| !session.doc.node(id).output.is_empty())
}

/// Says what a page is about, with a way back to the whole file.
pub fn scope_heading(ui: &mut Ui, session: &mut Session, scope: Option<NodeId>) {
    ui.horizontal_wrapped(|ui| {
        let Some(id) = scope else {
            ui.label(RichText::new("Whole file").size(16.0).strong());
            ui.weak("Select a part of the file to see only that.");
            return;
        };
        let path = session.doc.path(id);
        let titles: Vec<_> = path.iter().map(|&id| session.doc.node(id).title()).collect();
        ui.label(RichText::new(titles.join(" › ")).size(16.0).strong());
        if ui.button("Show the whole file").clicked() {
            session.deselect();
        }
    });
}

impl StatisticsView {
    pub fn show(&mut self, ui: &mut Ui, session: &mut Session) {
        let scope = scope(session);
        if self.scope != Some(scope) {
            self.scope = Some(scope);
            self.analysis = None;
            let doc = session.doc.clone();
            self.task =
                Some(Task::start(ui.ctx(), move |keep_going| doc.analyse(scope, keep_going)));
        }
        if let Some(result) = self.task.as_ref().and_then(Task::poll) {
            self.analysis = result;
            self.task = None;
        }

        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            scope_heading(ui, session, scope);
            let Some(analysis) = &self.analysis else {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Decompressing the data to count its values");
                });
                return;
            };
            let bits = scope.map_or(session.doc.total_bits(), |id| session.doc.node(id).bits.len());
            models(ui, analysis, bits);
            properties(ui, analysis);
            distributions(ui, analysis);
            ui.add_space(12.0);
        });
    }
}

pub fn section(ui: &mut Ui, title: &str, explanation: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(title).strong());
    ui.weak(explanation);
    ui.add_space(4.0);
}

fn models(ui: &mut Ui, analysis: &Analysis, bits_on_disk: u64) {
    let count = analysis.output.count();
    if count == 0 {
        return;
    }
    section(
        ui,
        "How small could it be?",
        "The models leave out the cost of storing the frequencies, so they flatter small files.",
    );
    let rows = [
        ("Decompressed", "Every byte takes 8 bits", count as f64 * 8.0, false),
        (
            "Order 0 model",
            "Every byte is coded ideally, by how often it occurs. No code for single bytes can do better without using what is around them.",
            analysis.order_0_bits(),
            false,
        ),
        (
            "Order 1 model",
            "Every byte is coded ideally, by how often it follows the byte before it",
            analysis.order_1_bits(),
            false,
        ),
        ("On disk", "The real size, with all headers and tables", bits_on_disk as f64, true),
    ];
    let longest = rows.iter().map(|row| row.2).fold(1.0, f64::max);
    egui::Grid::new("models").num_columns(4).spacing([14.0, 6.0]).show(ui, |ui| {
        for (name, explanation, bits, is_real) in rows {
            ui.label(name).on_hover_text(explanation);
            let (rect, response) = ui.allocate_exact_size(vec2(260.0, 12.0), Sense::hover());
            response.on_hover_text(explanation);
            let width = (rect.width() * (bits / longest) as f32).max(1.0);
            let bar = Rect::from_min_size(rect.min, vec2(width, rect.height()));
            ui.painter().rect_filled(
                bar,
                3,
                if is_real { ui.visuals().strong_text_color() } else { neutral(ui) },
            );
            ui.label(text::size((bits / 8.0).ceil() as u64));
            ui.weak(format!("{:.2} bits per byte", bits / count as f64));
            ui.end_row();
        }
    });
    if analysis.unknown > 0 {
        ui.weak(format!(
            "{} from outside the file could not be counted.",
            text::plural(analysis.unknown, "byte")
        ));
    }
}

fn properties(ui: &mut Ui, analysis: &Analysis) {
    section(
        ui,
        "Properties",
        "Entropy is the least an ideal code needs for a value, on average, if it only knows how often each one occurs.",
    );
    egui::Grid::new("properties").num_columns(8).spacing([16.0, 5.0]).striped(true).show(
        ui,
        |ui| {
            for heading in
                ["", "Count", "Distinct", "Min", "Max", "Mean", "Std. deviation", "Entropy"]
            {
                ui.weak(heading);
            }
            ui.end_row();
            for (name, _, values) in data_sets(analysis) {
                ui.label(name);
                let (Some(min), Some(max), Some(mean), Some(variance), Some(entropy)) = (
                    values.min(),
                    values.max(),
                    values.mean(),
                    values.variance(),
                    values.entropy(),
                ) else {
                    ui.weak("none");
                    ui.end_row();
                    continue;
                };
                for value in [values.count(), values.distinct(), min, max] {
                    ui.label(text::count(value));
                }
                ui.label(text::decimal(mean));
                ui.label(text::decimal(variance.sqrt()))
                    .on_hover_text(format!("Variance {}", text::decimal(variance)));
                ui.label(format!("{entropy:.2} bits"));
                ui.end_row();
            }
        },
    );
}

/// Everything that is counted, with the part of the file it is about.
fn data_sets(analysis: &Analysis) -> [(&'static str, Option<Role>, &Distribution); 6] {
    [
        ("Bytes on disk", None, &analysis.stored),
        ("Decompressed bytes", None, &analysis.output),
        ("Literal bytes", Some(Role::Literal), &analysis.literals),
        ("Literals in a row", Some(Role::Literal), &analysis.literal_runs),
        ("Copy lengths", Some(Role::Copy), &analysis.copy_lengths),
        ("Copy distances", Some(Role::Copy), &analysis.copy_distances),
    ]
}

fn distributions(ui: &mut Ui, analysis: &Analysis) {
    section(ui, "Distributions", "How often each value occurs. Point at a bar for the numbers.");
    for (i, (name, role, values)) in data_sets(analysis).into_iter().enumerate() {
        if values.count() == 0 {
            continue;
        }
        let color = role.map_or(neutral(ui), |role| theme::role(role, ui.visuals()));
        let chart = if i < 3 { Chart::of_bytes(values) } else { Chart::of_numbers(values) };
        chart.show(ui, name, color);
    }
}

/// For data that is neither literals nor copies. The other colours already
/// have a meaning.
fn neutral(ui: &Ui) -> Color32 {
    ui.visuals().text_color().gamma_multiply(0.75)
}

struct Bar {
    label: String,
    count: u64,
}

struct Chart {
    bars: Vec<Bar>,
    /// Labels below the bars with these numbers.
    ticks: Vec<(usize, String)>,
}

impl Chart {
    fn of_bytes(values: &Distribution) -> Self {
        let mut bars: Vec<_> = (0..=255u8)
            .map(|byte| {
                let label = match byte {
                    b' ' => "0x20, a space".into(),
                    b'!'..=b'~' => format!("0x{byte:02x}, '{}'", byte as char),
                    _ => format!("0x{byte:02x}"),
                };
                Bar { label, count: 0 }
            })
            .collect();
        for (value, count) in values.iter() {
            bars[value as usize].count = count;
        }
        let ticks = (0..256).step_by(32).map(|byte| (byte, format!("{byte:02x}"))).collect();
        Self { bars, ticks }
    }

    /// One bar for every value if there are not too many, otherwise one for
    /// every power of two.
    fn of_numbers(values: &Distribution) -> Self {
        let max = values.max().unwrap_or(0);
        if max <= MAX_SINGLE_VALUES {
            let mut bars: Vec<_> =
                (0..=max).map(|value| Bar { label: value.to_string(), count: 0 }).collect();
            for (value, count) in values.iter() {
                bars[value as usize].count = count;
            }
            let step = [1, 2, 5, 10, 20, 50].into_iter().find(|step| max / step <= 12);
            let step = step.unwrap_or(50) as usize;
            let ticks = (0..bars.len()).step_by(step).map(|i| (i, i.to_string())).collect();
            return Self { bars, ticks };
        }
        let group = |value: u64| value.checked_ilog2().unwrap_or(0) as usize;
        let mut bars: Vec<_> = (0..=group(max))
            .map(|power| {
                let (from, to) = (1u64 << power, (1u64 << power) - 1 + (1u64 << power));
                let label = if from == to {
                    text::count(from)
                } else {
                    format!("{} to {}", text::count(from), text::count(to))
                };
                Bar { label, count: 0 }
            })
            .collect();
        for (value, count) in values.iter() {
            bars[group(value)].count += count;
        }
        let ticks = (0..bars.len()).step_by(2).map(|i| (i, short(1u64 << i))).collect();
        Self { bars, ticks }
    }

    fn show(&self, ui: &mut Ui, name: &str, color: Color32) {
        let total: u64 = self.bars.iter().map(|bar| bar.count).sum();
        let highest = self.bars.iter().map(|bar| bar.count).max().unwrap_or(0).max(1);
        let share = |count: u64| format!("{:.1}%", count as f64 / total as f64 * 100.0);
        let width = ui.available_width().clamp(320.0, 900.0) - 8.0;
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(name);
            ui.weak(format!("highest bar {}", share(highest)));
        });

        let label_height = 16.0;
        let (area, response) =
            ui.allocate_exact_size(vec2(width, CHART_HEIGHT + label_height), Sense::hover());
        let base = area.top() + CHART_HEIGHT;
        let step = width / self.bars.len() as f32;
        let gap = if step >= 6.0 { 2.0 } else { 0.0 };
        let column = |i: usize| {
            let left = area.left() + i as f32 * step;
            Rect::from_min_max(pos2(left, area.top()), pos2(left + step - gap, base))
        };
        let pointed = response
            .hover_pos()
            .map(|pos| (((pos.x - area.left()) / step) as usize).min(self.bars.len() - 1));

        let painter = ui.painter();
        let line = ui.visuals().widgets.noninteractive.bg_stroke;
        painter.hline(area.x_range(), base, line);
        if let Some(i) = pointed {
            painter.rect_filled(column(i), 0, ui.visuals().faint_bg_color);
            painter.vline(column(i).center().x, area.top()..=base, line);
        }
        for (i, bar) in self.bars.iter().enumerate().filter(|(_, bar)| bar.count > 0) {
            let mut rect = column(i);
            let height = (bar.count as f32 / highest as f32 * CHART_HEIGHT).max(1.0);
            rect.min.y = base - height;
            let radius = if step >= 6.0 { 3 } else { 0 };
            painter.rect_filled(rect, CornerRadius { nw: radius, ne: radius, sw: 0, se: 0 }, color);
        }
        for (i, label) in &self.ticks {
            let x = column(*i).center().x;
            let align = if *i == 0 && step < 6.0 { Align2::LEFT_TOP } else { Align2::CENTER_TOP };
            let font = FontId::proportional(10.0);
            painter.text(pos2(x, base + 3.0), align, label, font, ui.visuals().weak_text_color());
        }
        if let Some(bar) = pointed.map(|i| &self.bars[i]) {
            response.on_hover_ui_at_pointer(|ui| {
                ui.strong(&bar.label);
                ui.label(format!("{} ({})", text::count(bar.count), share(bar.count)));
            });
        }
    }
}

/// A power of two in a few characters.
fn short(value: u64) -> String {
    match value.ilog2() {
        0..10 => value.to_string(),
        10..20 => format!("{}K", value >> 10),
        20..30 => format!("{}M", value >> 20),
        _ => format!("{}G", value >> 30),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(chart: &Chart) -> Vec<(&str, u64)> {
        let bars = chart.bars.iter().filter(|bar| bar.count > 0);
        bars.map(|bar| (bar.label.as_str(), bar.count)).collect()
    }

    #[test]
    fn groups_numbers_only_if_there_are_many() {
        let mut values = Distribution::default();
        [3, 3, 258].into_iter().for_each(|value| values.add(value));
        let chart = Chart::of_numbers(&values);
        assert_eq!(counts(&chart), [("3", 2), ("258", 1)]);

        [1, 1023, 1024, 2047, 32_768].into_iter().for_each(|value| values.add(value));
        let chart = Chart::of_numbers(&values);
        assert_eq!(
            counts(&chart),
            [
                ("1", 1),
                ("2 to 3", 2),
                ("256 to 511", 1),
                ("512 to 1,023", 1),
                ("1,024 to 2,047", 2),
                ("32,768 to 65,535", 1),
            ]
        );
        assert_eq!(chart.ticks.last().unwrap().1, "16K");
    }
}
