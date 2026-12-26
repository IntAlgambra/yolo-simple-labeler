#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cut;
mod editor;
mod export;
mod ffmpeg;
mod import;
mod media;
mod previews;
mod project;
mod recent;
mod ui;
mod video;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_title("Simple Labeler"),
        ..Default::default()
    };
    eframe::run_native(
        "Simple Labeler",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
