//! The main window.

use std::path::PathBuf;
use std::sync::Arc;

use compreviz_core::{Document, FORMATS, Format, Severity};
use eframe::egui::{self, Align, Key, KeyboardShortcut, Layout, Modifiers, RichText, Ui};

use crate::dictionary::{DictionaryView, Request};
use crate::inspector::{Inspector, swatch};
use crate::loading::{Failure, Input, Loading};
use crate::overview::Overview;
use crate::session::Session;
use crate::statistics::StatisticsView;
use crate::tree::Tree;
use crate::update::{self, Updater};
use crate::view::{Mode, View};
use crate::{NAME, text, theme};

/// The name under which the setting is stored.
const CHECK_AT_START: &str = "check_for_updates_at_start";

const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);

/// What the middle of the window shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    File(Mode),
    Statistics,
    Dictionary,
}

enum State {
    Empty,
    Loading(Loading),
    Failed(Input, Failure),
    Open(Box<OpenFile>),
}

struct OpenFile {
    session: Session,
    tree: Tree,
    view: View,
    overview: Overview,
    inspector: Inspector,
    statistics: StatisticsView,
    dictionary: DictionaryView,
}

impl OpenFile {
    fn new(doc: Document, input: Input) -> Box<Self> {
        Box::new(Self {
            tree: Tree::new(&doc),
            view: View::new(),
            overview: Overview::default(),
            inspector: Inspector::default(),
            statistics: StatisticsView::default(),
            dictionary: DictionaryView::default(),
            session: Session::new(doc, input),
        })
    }
}

pub struct App {
    ctx: egui::Context,
    state: State,
    /// Kept when another file is opened.
    page: Page,
    updater: Updater,
    check_at_start: bool,
}

impl App {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            ctx: ctx.clone(),
            state: State::Empty,
            page: Page::File(Mode::Hex),
            updater: Updater::new(update::RELEASES),
            check_at_start: true,
        }
    }

    /// Applies the settings of the last time. Checks for updates if the user
    /// did not turn that off, and this app was not built by hand.
    pub fn restore(&mut self, storage: Option<&dyn eframe::Storage>) {
        if let Some(check) = storage.and_then(|it| eframe::get_value(it, CHECK_AT_START)) {
            self.check_at_start = check;
        }
        if self.check_at_start && update::CAN_INSTALL {
            self.updater.check(false, &self.ctx);
        }
    }

    /// Checks for updates somewhere else than on GitHub.
    pub fn check_for_updates_at(&mut self, url: &str) {
        self.updater = Updater::new(url);
        self.updater.check(true, &self.ctx);
    }

    /// Starts a new process with the same file, and closes this one.
    fn restart(&mut self, app: PathBuf) {
        let mut command = std::process::Command::new(app);
        if let State::Open(file) = &self.state
            && let Input::Path(path) = &file.session.input
        {
            command.arg(path);
        }
        if command.spawn().is_ok() {
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Opens a file, detecting its format unless one is given.
    pub fn open_path(&mut self, path: PathBuf, format: Option<&'static dyn Format>) {
        self.open(Input::Path(path), format);
    }

    /// Opens a file that is already in memory.
    pub fn open_bytes(&mut self, name: &str, data: Arc<[u8]>) {
        self.open(Input::Bytes(name.into(), data), None);
    }

    /// Loads a preset dictionary for the open file.
    pub fn open_dictionary(&mut self, data: Vec<u8>) {
        if let State::Open(file) = &mut self.state {
            file.dictionary.load(&self.ctx, &file.session, || Ok(data));
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.state, State::Loading(_))
    }

    fn open(&mut self, input: Input, format: Option<&'static dyn Format>) {
        let title = format!("{} – {NAME}", input.name());
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        self.state = State::Loading(Loading::start(input, format, &self.ctx));
    }

    fn choose_file(&mut self) {
        if let Some(path) = rfd::FileDialog::new().pick_file() {
            self.open_path(path, None);
        }
    }

    fn poll(&mut self) {
        if let State::Loading(loading) = &self.state
            && let Some(result) = loading.poll()
        {
            let input = loading.input.clone();
            self.state = match result {
                Ok(doc) => State::Open(OpenFile::new(doc, input)),
                Err(failure) => State::Failed(input, failure),
            };
        }
        if let State::Open(file) = &mut self.state {
            file.session.poll();
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        self.poll();
        let dropped = ui.input_mut(|input| {
            let path = input.raw.dropped_files.first().map(|file| file.path().to_path_buf());
            (path, input.consume_shortcut(&OPEN))
        });
        if let Some(path) = dropped.0 {
            self.open_path(path, None);
        } else if dropped.1 {
            self.choose_file();
        }

        let reopen = self.toolbar(ui);
        if let Some((input, format)) = reopen {
            self.open(input, format);
        }
        if let Some(app) = self.updater.show(ui) {
            self.restart(app);
        }
        match &mut self.state {
            State::Open(file) => match show_file(file, self.page, ui) {
                Some(Request::Go(bit)) => {
                    self.page = Page::File(Mode::Hex);
                    file.session.select_bit(bit, ui.ctx());
                }
                Some(Request::Replace(doc)) => {
                    *file = OpenFile::new(*doc, file.session.input.clone());
                }
                None => {}
            },
            _ => self.show_message(ui),
        }
    }

    /// Returns a request to interpret the file as another format.
    fn toolbar(&mut self, ui: &mut Ui) -> Option<(Input, Option<&'static dyn Format>)> {
        let mut reopen = None;
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                let hint = format!("Open a compressed file ({})", ui.ctx().format_shortcut(&OPEN));
                if ui.button("Open…").on_hover_text(hint).clicked() {
                    self.choose_file();
                }
                if let State::Open(file) = &self.state {
                    let session = &file.session;
                    let doc = &session.doc;
                    ui.separator();
                    ui.strong(session.input.name());
                    let label = ui.label("Format");
                    egui::ComboBox::from_id_salt("format")
                        .selected_text(doc.format().name())
                        .show_ui(ui, |ui| {
                            for &format in FORMATS {
                                let current = format.id() == doc.format().id();
                                if ui.selectable_label(current, format.name()).clicked() && !current
                                {
                                    reopen = Some((session.input.clone(), Some(format)));
                                }
                            }
                        })
                        .response
                        .labelled_by(label.id);
                    let (from, to) = (doc.total_bits() / 8, doc.output_len());
                    ui.label(format!(
                        "{} on disk, {} decompressed ({})",
                        text::size(from),
                        text::size(to),
                        text::ratio(from, to)
                    ));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.help_menu(ui);
                    theme_menu(ui);
                    if matches!(self.state, State::Open(_)) {
                        ui.separator();
                        let hint = "What copies refer to";
                        ui.selectable_value(&mut self.page, Page::Dictionary, "Dictionary")
                            .on_hover_text(hint);
                        let hint = "What the data looks like, and how small it could be";
                        ui.selectable_value(&mut self.page, Page::Statistics, "Statistics")
                            .on_hover_text(hint);
                        ui.separator();
                        for (mode, name, hint) in [
                            (Mode::List, "List", "One line for every element, with its meaning"),
                            (Mode::Bits, "Bits", "Every bit, in the order it is read"),
                            (
                                Mode::Hex,
                                "Hex",
                                "Every byte; colours show which bits belong together",
                            ),
                        ] {
                            ui.selectable_value(&mut self.page, Page::File(mode), name)
                                .on_hover_text(hint);
                        }
                    }
                });
            });
            ui.add_space(2.0);
        });
        reopen
    }

    fn help_menu(&mut self, ui: &mut Ui) {
        ui.menu_button("Help", |ui| {
            ui.weak(format!("{NAME} {}", update::VERSION));
            if ui.button("Check for updates").clicked() {
                self.updater.check(true, ui.ctx());
            }
            if update::CAN_INSTALL {
                ui.checkbox(&mut self.check_at_start, "Check at every start");
            }
            ui.separator();
            ui.hyperlink_to("Website", update::WEBSITE);
        });
    }

    /// Fills the window when there is no file to show.
    fn show_message(&mut self, ui: &mut Ui) {
        enum Request {
            Choose,
            Cancel,
            OpenAs(Input, &'static dyn Format),
        }
        let mut request = None;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(ui.available_height() * 0.3);
            ui.vertical_centered(|ui| match &self.state {
                State::Empty => {
                    ui.heading("Open or drop a compressed file");
                    ui.add_space(6.0);
                    let names: Vec<_> = FORMATS.iter().map(|format| format.name()).collect();
                    ui.weak(names.join(", "));
                    ui.add_space(14.0);
                    if ui.button("Open…").clicked() {
                        request = Some(Request::Choose);
                    }
                }
                State::Loading(loading) => {
                    ui.heading(format!("Analysing {}", loading.input.name()));
                    ui.add_space(10.0);
                    ui.add(egui::ProgressBar::new(loading.progress()).desired_width(320.0));
                    ui.add_space(10.0);
                    if ui.button("Cancel").clicked() {
                        request = Some(Request::Cancel);
                    }
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
                }
                State::Failed(input, Failure::Unreadable(reason)) => {
                    ui.heading(format!("Could not open {}", input.name()));
                    ui.add_space(6.0);
                    ui.label(reason);
                }
                State::Failed(input, Failure::Unrecognized) => {
                    ui.heading(format!("The format of {} was not recognised", input.name()));
                    ui.add_space(6.0);
                    ui.label("Raw deflate and raw Snappy have no signature, so a damaged file cannot be detected.");
                    ui.label("If you know the format, open the file as:");
                    ui.add_space(10.0);
                    for &format in FORMATS {
                        if ui.button(format.name()).clicked() {
                            request = Some(Request::OpenAs(input.clone(), format));
                        }
                    }
                }
                State::Open(_) => {}
            });
        });
        match request {
            Some(Request::Choose) => self.choose_file(),
            Some(Request::Cancel) => self.state = State::Empty,
            Some(Request::OpenAs(input, format)) => self.open(input, Some(format)),
            None => {}
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, CHECK_AT_START, &self.check_at_start);
    }
}

fn show_file(file: &mut OpenFile, page: Page, ui: &mut Ui) -> Option<Request> {
    let OpenFile { session, tree, view, overview, inspector, statistics, dictionary } = file;
    let mut request = None;
    if ui.memory(|m| m.focused().is_none()) {
        let step = ui.input_mut(|input| {
            let mut pressed = |key| input.consume_key(Modifiers::NONE, key);
            (pressed(Key::ArrowLeft), pressed(Key::ArrowRight))
        });
        if step.0 != step.1 {
            session.step(step.1, ui.ctx());
        }
    }

    egui::Panel::top("overview").show(ui, |ui| {
        ui.add_space(2.0);
        overview.show(ui, session);
        legend(ui);
        ui.add_space(2.0);
    });
    problems(ui, session);
    egui::Panel::left("outline").default_size(290.0).min_size(160.0).show(ui, |ui| {
        tree.show(ui, session);
    });
    egui::Panel::right("inspector").default_size(340.0).min_size(240.0).show(ui, |ui| {
        ui.add_space(4.0);
        inspector.show(ui, session);
    });
    let frame = egui::Frame::new().fill(theme::surface(ui.visuals()));
    match page {
        Page::File(mode) => {
            view.mode = mode;
            egui::CentralPanel::default().frame(frame).show(ui, |ui| view.show(ui, session));
        }
        Page::Statistics => {
            egui::CentralPanel::default()
                .frame(frame.inner_margin(12))
                .show(ui, |ui| statistics.show(ui, session));
        }
        Page::Dictionary => {
            egui::CentralPanel::default()
                .frame(frame.inner_margin(12))
                .show(ui, |ui| request = dictionary.show(ui, session));
        }
    }
    request
}

fn theme_menu(ui: &mut Ui) {
    use egui::ThemePreference::{Dark, Light, System};
    ui.menu_button("Theme", |ui| {
        let current = ui.ctx().options(|options| options.theme_preference);
        for (theme, name) in [(System, "Same as system"), (Light, "Light"), (Dark, "Dark")] {
            if ui.selectable_label(current == theme, name).clicked() {
                ui.ctx().set_theme(theme);
            }
        }
    });
}

fn legend(ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        for (role, name) in theme::LEGEND {
            swatch(ui, theme::role(role, ui.visuals()));
            ui.label(RichText::new(name).small());
            ui.add_space(8.0);
        }
        swatch(ui, theme::source(ui.visuals()));
        ui.label(RichText::new("Source of the selected copy").small());
    });
}

/// Lists what is wrong with the file, if anything.
fn problems(ui: &mut Ui, session: &mut Session) {
    let doc = session.doc.clone();
    let problems = doc.diagnostics();
    if problems.is_empty() {
        return;
    }
    let rows = problems.len().min(5) as f32;
    egui::Panel::bottom("problems").resizable(true).default_size(14.0 + rows * 22.0).show(
        ui,
        |ui| {
            ui.add_space(4.0);
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(
                ui,
                18.0,
                problems.len(),
                |ui, range| {
                    for problem in &problems[range] {
                        ui.horizontal(|ui| {
                            let (name, color) = match problem.severity {
                                Severity::Error => ("Error", ui.visuals().error_fg_color),
                                Severity::Warning => ("Warning", ui.visuals().warn_fg_color),
                            };
                            ui.label(RichText::new(name).color(color).strong());
                            if ui.link(text::offset(problem.bit)).clicked() {
                                session.select_bit(problem.bit, ui.ctx());
                            }
                            ui.label(&problem.message);
                        });
                    }
                },
            );
        },
    );
}
