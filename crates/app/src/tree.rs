//! The outline of the file on the left.

use std::collections::HashSet;

use compreviz_core::{Document, NodeId};
use eframe::egui::{self, Align2, FontId, Rect, Sense, pos2, vec2};

use crate::session::{Selection, Session};
use crate::{text, theme};

const ROW: f32 = 22.0;
const INDENT: f32 = 14.0;

pub struct Tree {
    expanded: HashSet<NodeId>,
    /// Nodes whose ancestors are all expanded.
    rows: Vec<NodeId>,
    /// The selection the tree has already scrolled to.
    shown: Option<NodeId>,
    scroll_offset: f32,
}

impl Tree {
    pub fn new(doc: &Document) -> Self {
        // Open as many levels as stay easy to take in, but never show just a
        // single closed item.
        const COMFORTABLE: usize = 40;
        let mut expanded = HashSet::new();
        for depth in 0.. {
            let nodes = || doc.nodes().iter().filter(move |node| node.depth == depth);
            let is_long = doc.nodes().iter().filter(|n| n.depth == depth + 1).nth(COMFORTABLE);
            if nodes().next().is_none() || is_long.is_some() && nodes().nth(1).is_some() {
                break;
            }
            let ids = (0..doc.nodes().len() as NodeId).filter(|&id| doc.node(id).depth == depth);
            expanded.extend(ids.filter(|&id| doc.node(id).subtree_end > id + 1));
        }
        let mut tree = Self { expanded, rows: Vec::new(), shown: None, scroll_offset: 0.0 };
        tree.update_rows(doc);
        tree
    }

    fn update_rows(&mut self, doc: &Document) {
        self.rows.clear();
        let mut id = 0;
        while (id as usize) < doc.nodes().len() {
            self.rows.push(id);
            id = if self.expanded.contains(&id) { id + 1 } else { doc.node(id).subtree_end };
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, session: &mut Session) {
        let doc = session.doc.clone();
        let selected = session.selected_node();
        let mut scroll = egui::ScrollArea::vertical().auto_shrink(false);
        if selected != self.shown {
            self.shown = selected;
            if let Some(id) = selected {
                scroll = self.reveal(&doc, id, scroll, ui);
            }
        }

        ui.spacing_mut().item_spacing.y = 0.0;
        let mut toggled = None;
        let output = scroll.show_rows(ui, ROW, self.rows.len(), |ui, range| {
            for &id in &self.rows[range] {
                let node = doc.node(id);
                let (rect, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                let title = node.title();
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::TreeItem,
                        true,
                        selected == Some(id),
                        &title,
                    )
                });
                let visuals = ui.visuals();
                if selected == Some(id) {
                    ui.painter().rect_filled(rect, 3, visuals.selection.bg_fill);
                } else if response.hovered() {
                    ui.painter().rect_filled(rect, 3, visuals.widgets.hovered.weak_bg_fill);
                }

                let mut x = rect.left() + 4.0 + f32::from(node.depth) * INDENT;
                let is_parent = node.subtree_end > id + 1;
                let arrow = Rect::from_min_size(pos2(x, rect.top()), vec2(INDENT, ROW));
                if is_parent {
                    let c = arrow.center();
                    let points = if self.expanded.contains(&id) {
                        [vec2(-4.0, -2.0), vec2(4.0, -2.0), vec2(0.0, 3.0)]
                    } else {
                        [vec2(-2.0, -4.0), vec2(3.0, 0.0), vec2(-2.0, 4.0)]
                    };
                    ui.painter().add(egui::Shape::convex_polygon(
                        points.map(|offset| c + offset).to_vec(),
                        visuals.weak_text_color(),
                        egui::Stroke::NONE,
                    ));
                }
                x += INDENT + 2.0;
                if !is_parent {
                    let swatch =
                        Rect::from_center_size(pos2(x + 4.0, rect.center().y), vec2(8.0, 8.0));
                    ui.painter().rect_filled(swatch, 2, theme::role(node.role, visuals));
                    x += 14.0;
                }

                let color = if selected == Some(id) {
                    visuals.selection.stroke.color
                } else {
                    visuals.text_color()
                };
                let size = ui.painter().text(
                    pos2(rect.right() - 6.0, rect.center().y),
                    Align2::RIGHT_CENTER,
                    text::bit_len(node.bits.len()),
                    FontId::proportional(11.5),
                    if selected == Some(id) { color } else { visuals.weak_text_color() },
                );
                let label =
                    Rect::from_min_max(pos2(x, rect.top()), pos2(size.left() - 6.0, rect.bottom()));
                let font = FontId::proportional(13.0);
                let width = |text: &str| {
                    ui.painter().layout_no_wrap(text.to_owned(), font.clone(), color).size().x
                };
                let shown = text::shorten_name(&title, &node.detail, |t| width(t) <= label.width());
                let drawn = ui.painter().with_clip_rect(label.intersect(ui.clip_rect())).text(
                    label.left_center(),
                    Align2::LEFT_CENTER,
                    &shown,
                    font,
                    color,
                );

                // Names of files in an archive can be long.
                let response = if shown != title || drawn.right() > label.right() {
                    response.on_hover_text(&title)
                } else {
                    response
                };
                if response.clicked() {
                    let on_arrow =
                        response.interact_pointer_pos().is_some_and(|p| arrow.contains(p));
                    if is_parent && on_arrow {
                        toggled = Some(id);
                    } else {
                        self.shown = Some(id);
                        session.select_and_reveal(Selection::Node(id), ui.ctx());
                    }
                }
                if is_parent && response.double_clicked() {
                    toggled = Some(id);
                }
            }
        });
        self.scroll_offset = output.state.clamped_offset().y;
        if let Some(id) = toggled {
            if !self.expanded.remove(&id) {
                self.expanded.insert(id);
            }
            self.update_rows(&doc);
        }
    }

    /// Expands the ancestors of `id` and scrolls to it if it is out of sight.
    fn reveal(
        &mut self,
        doc: &Document,
        id: NodeId,
        scroll: egui::ScrollArea,
        ui: &egui::Ui,
    ) -> egui::ScrollArea {
        let path = doc.path(id);
        let before = self.expanded.len();
        self.expanded.extend(&path[..path.len() - 1]);
        if self.expanded.len() != before {
            self.update_rows(doc);
        }
        let Ok(row) = self.rows.binary_search(&id) else { return scroll };
        let height = ui.available_height();
        let position = row as f32 * ROW;
        if (self.scroll_offset..self.scroll_offset + height - ROW).contains(&position) {
            return scroll;
        }
        let top = (position - height / 2.0).max(0.0);
        scroll.vertical_scroll_offset(top)
    }
}
