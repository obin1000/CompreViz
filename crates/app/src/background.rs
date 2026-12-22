//! Work that takes too long to do between two frames.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use eframe::egui;

/// Work in the background. It is asked to stop when this is dropped.
pub struct Task<T> {
    result: Receiver<T>,
    is_wanted: Arc<AtomicBool>,
}

impl<T: Send + 'static> Task<T> {
    /// `work` gets a function that says whether to continue.
    pub fn start(
        ctx: &egui::Context,
        work: impl FnOnce(&dyn Fn() -> bool) -> T + Send + 'static,
    ) -> Self {
        let (sender, result) = channel();
        let is_wanted = Arc::new(AtomicBool::new(true));
        let (wanted, ctx) = (is_wanted.clone(), ctx.clone());
        thread::spawn(move || {
            let result = work(&|| wanted.load(Ordering::Relaxed));
            // Fails only when nobody is waiting any more.
            let _ = sender.send(result);
            ctx.request_repaint();
        });
        Self { result, is_wanted }
    }

    pub fn poll(&self) -> Option<T> {
        self.result.try_recv().ok()
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.is_wanted.store(false, Ordering::Relaxed);
    }
}
