#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai;
mod analyzer;
mod app;
mod i18n;
mod pdf_loader;
mod pricing;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("SignQuoter Global — Sign & Channel Letter Estimator")
            .with_inner_size([1280.0, 780.0])
            .with_min_inner_size([880.0, 560.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "SignQuoter Global",
        options,
        Box::new(|cc| Ok(Box::new(app::SignQuoterApp::new(cc)))),
    )
}
