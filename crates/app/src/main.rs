// No console window next to the application on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([800.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        compreviz::NAME,
        options,
        Box::new(|cc| {
            let mut app = compreviz::App::new(&cc.egui_ctx);
            app.restore(cc.storage);
            if let Some(path) = std::env::args_os().nth(1) {
                app.open_path(path.into(), None);
            }
            Ok(Box::new(app))
        }),
    )
}
