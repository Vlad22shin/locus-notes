#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod graph;
mod preview;
mod vault;

use eframe::egui;
use std::{path::PathBuf, sync::Arc};

fn main() -> eframe::Result<()> {
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/locus.png"))
        .expect("valid embedded window icon");
    eframe::run_native(
        "Locus Notes",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1260.0, 800.0])
                .with_min_inner_size([800.0, 530.0])
                .with_icon(Arc::new(icon)),
            renderer: eframe::Renderer::Glow,
            ..Default::default()
        },
        Box::new(move |context| Ok(Box::new(app::Locus::new(context, path)))),
    )
}
