//! An open document and what is selected in it.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use compreviz_core::{BitRange, Document, ElementRef, NodeId, Origins, Preview, Source};
use eframe::egui;

use crate::loading::Input;

pub const PREVIEW_BYTES: u64 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Node(NodeId),
    Field { node: NodeId, index: usize },
    Element(ElementRef),
}

/// Facts about the selection that may take a moment to work out.
#[derive(Default)]
pub struct Details {
    /// What a selected copy refers to.
    pub sources: Vec<Source>,
    pub preview: Option<Preview>,
    pub origins: Option<Origins>,
    pending: Option<Pending>,
}

/// Work in the background. It stops when this is dropped.
struct Pending {
    findings: Receiver<Finding>,
    is_wanted: Arc<AtomicBool>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.is_wanted.store(false, Ordering::Relaxed);
    }
}

enum Finding {
    Preview(Preview),
    Origins(Origins),
}

pub struct Session {
    pub doc: Arc<Document>,
    pub input: Input,
    pub selection: Option<Selection>,
    pub details: Details,
    /// Follow copies all the way to literals.
    pub trace_origins: bool,
    /// The view should bring this bit into sight.
    pub reveal: Option<u64>,
    /// The part of the file on screen.
    pub visible: BitRange,
}

impl Session {
    pub fn new(doc: Document, input: Input) -> Self {
        Self {
            doc: Arc::new(doc),
            input,
            selection: None,
            details: Details::default(),
            trace_origins: false,
            reveal: None,
            visible: BitRange::default(),
        }
    }

    pub fn selected_bits(&self) -> Option<BitRange> {
        Some(match self.selection? {
            Selection::Node(id) => self.doc.node(id).bits,
            Selection::Field { node, index } => self.doc.fields(node).get(index)?.bits,
            Selection::Element(at) => self.doc.element(at).bits,
        })
    }

    pub fn selected_output(&self) -> Option<Range<u64>> {
        match self.selection? {
            Selection::Node(id) => Some(self.doc.node(id).output.clone()),
            Selection::Field { .. } => None,
            Selection::Element(at) => {
                let element = self.doc.element(at);
                Some(element.output_start..element.output_end())
            }
        }
    }

    /// The leaf or container the selection is in.
    pub fn selected_node(&self) -> Option<NodeId> {
        Some(match self.selection? {
            Selection::Node(id) | Selection::Field { node: id, .. } => id,
            Selection::Element(at) => self.doc.segment(at.segment).node,
        })
    }

    pub fn select(&mut self, selection: Selection, ctx: &egui::Context) {
        if self.selection != Some(selection) {
            self.selection = Some(selection);
            self.work_out_details(ctx);
        }
    }

    pub fn deselect(&mut self) {
        self.selection = None;
        self.details = Details::default();
    }

    pub fn select_and_reveal(&mut self, selection: Selection, ctx: &egui::Context) {
        self.select(selection, ctx);
        self.reveal = self.selected_bits().map(|bits| bits.start);
    }

    /// Selects the smallest part that contains `bit`.
    pub fn select_bit(&mut self, bit: u64, ctx: &egui::Context) {
        let bit = bit.min(self.doc.total_bits().saturating_sub(1));
        if let Some(selection) = self.at_bit(bit) {
            self.select(selection, ctx);
            self.reveal = Some(bit);
        }
    }

    pub fn at_bit(&self, bit: u64) -> Option<Selection> {
        let leaf = self.doc.leaves()[self.doc.leaf_index_at(bit)?];
        if let Some(at) = self.doc.element_at_bit(bit) {
            return Some(Selection::Element(at));
        }
        let index = self.doc.fields(leaf).iter().position(|field| field.bits.contains(bit))?;
        Some(Selection::Field { node: leaf, index })
    }

    /// Selects the part before or after the selected one.
    pub fn step(&mut self, forward: bool, ctx: &egui::Context) {
        let bit = match self.selected_bits() {
            None => self.visible.start,
            Some(bits) if forward => bits.end,
            Some(bits) => match bits.start.checked_sub(1) {
                Some(bit) => bit,
                None => return,
            },
        };
        if bit < self.doc.total_bits() {
            self.select_bit(bit, ctx);
            self.reveal = self.selected_bits().map(|bits| bits.start);
        }
    }

    pub fn work_out_details(&mut self, ctx: &egui::Context) {
        self.details = Details::default();
        if let Some(Selection::Element(at)) = self.selection {
            self.details.sources = self.doc.sources(at);
        }
        let Some(output) = self.selected_output().filter(|output| !output.is_empty()) else {
            return;
        };
        let output = output.start..output.end.min(output.start + PREVIEW_BYTES);
        let trace = self.trace_origins && !self.details.sources.is_empty();

        let (sender, findings) = channel();
        let is_wanted = Arc::new(AtomicBool::new(true));
        self.details.pending = Some(Pending { findings, is_wanted: is_wanted.clone() });
        let (doc, ctx) = (self.doc.clone(), ctx.clone());
        thread::spawn(move || {
            let keep_going = || is_wanted.load(Ordering::Relaxed);
            // Sending fails only when the selection has changed.
            let _ = sender.send(Finding::Preview(doc.preview(output.clone(), &keep_going)));
            ctx.request_repaint();
            if trace {
                let _ = sender.send(Finding::Origins(doc.origins(output, &keep_going)));
                ctx.request_repaint();
            }
        });
    }

    /// Collects results from the background.
    pub fn poll(&mut self) {
        while let Some(Ok(finding)) = self.details.pending.as_ref().map(|p| p.findings.try_recv()) {
            match finding {
                Finding::Preview(preview) => self.details.preview = Some(preview),
                Finding::Origins(origins) => self.details.origins = Some(origins),
            }
        }
    }
}
