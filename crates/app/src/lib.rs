//! The desktop interface. It knows nothing about individual formats; all it
//! shows comes from `compreviz_core::Document`.

mod app;
mod background;
mod dictionary;
mod inspector;
mod loading;
mod overview;
mod session;
mod statistics;
mod text;
mod theme;
mod tree;
mod update;
mod view;

pub use app::App;

/// Shown in the title bar.
pub const NAME: &str = "CompreViz";
