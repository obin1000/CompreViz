//! Reading and analysing files without blocking the interface.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

use compreviz_core::{Control, Document, Format, ParseError};
use eframe::egui;

/// Where the bytes come from.
#[derive(Clone)]
pub enum Input {
    Path(PathBuf),
    /// Already in memory, with the name of the file.
    Bytes(String, Arc<[u8]>),
}

impl Input {
    pub fn name(&self) -> String {
        match self {
            Self::Path(path) => {
                path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
            }
            Self::Bytes(name, _) => name.clone(),
        }
    }
}

pub enum Failure {
    Unreadable(String),
    Unrecognized,
}

pub struct Loading {
    pub input: Input,
    control: Arc<Control>,
    result: Receiver<Result<Document, Failure>>,
    size: Arc<std::sync::OnceLock<u64>>,
}

impl Loading {
    pub fn start(input: Input, format: Option<&'static dyn Format>, ctx: &egui::Context) -> Self {
        let control = Arc::new(Control::default());
        let size = Arc::new(std::sync::OnceLock::new());
        let (sender, result) = channel();
        let this =
            Self { input: input.clone(), control: control.clone(), result, size: size.clone() };
        let ctx = ctx.clone();
        thread::spawn(move || {
            let name = input.name();
            let data = match input {
                Input::Bytes(_, data) => Ok(data),
                Input::Path(path) => std::fs::read(path).map(Arc::from),
            };
            let result = match data {
                Err(error) => Err(Failure::Unreadable(error.to_string())),
                Ok(data) => {
                    let _ = size.set(data.len() as u64);
                    match Document::parse(data, format, &name, &control) {
                        Ok(doc) => Ok(doc),
                        Err(ParseError::Unrecognized) => Err(Failure::Unrecognized),
                        // Nobody is waiting for the result any more.
                        Err(ParseError::Cancelled) => return,
                    }
                }
            };
            let _ = sender.send(result);
            ctx.request_repaint();
        });
        this
    }

    pub fn poll(&self) -> Option<Result<Document, Failure>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(Failure::Unreadable("The analysis stopped unexpectedly.".into())))
            }
        }
    }

    pub fn progress(&self) -> f32 {
        match self.size.get() {
            Some(&size) if size > 0 => {
                (self.control.position() as f64 / (size as f64 * 8.0)) as f32
            }
            _ => 0.0,
        }
    }
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.control.cancel();
    }
}
