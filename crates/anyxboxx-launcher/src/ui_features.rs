//! The "Features" card of the Play page: this line's optional switches (`features`), each with
//! what it costs and how far it is measured.

use eframe::egui::{self, Ui};

use crate::app::App;
use crate::features::{self, Lighting};
use crate::host::GpuVendor;
use crate::ui_options::{card_title, hint, pills, toggle_row};
use crate::{theme, tokens, widgets};

pub fn card(app: &mut App, ui: &mut Ui) {
    theme::card(ui, |ui| {
        card_title(ui, "Features");
        let nvidia = app.gpu == GpuVendor::Nvidia;
        let hw = app.hardware;
        let mut pick_model = false;
        let features = &mut app.settings.options.features;
        toggle_row(ui, "Stats overlay (F3 in game)", &mut features.overlay);
        hint(
            ui,
            "Frame rate, frame time, memory and textures in the upper left corner.",
        );
        ui.add_space(tokens::S);
        ui.label(tokens::body("Lighting").strong());
        // A card known to lack DXR 1.1 is not offered the RT cores: they would not run there.
        let offered: Vec<Lighting> = Lighting::ALL
            .into_iter()
            .filter(|l| *l != Lighting::RtCores || hw.dxr != Some(false))
            .collect();
        let mut shown = features.lighting_on(&hw);
        pills(ui, &mut shown, &offered, Lighting::label);
        if shown != features.lighting_on(&hw) {
            features.lighting = Some(shown);
        }
        let runs = features.lighting_on(&hw);
        hint(ui, runs.description());
        if features.lighting.is_none() {
            hint(
                ui,
                if hw.rt_by_default() {
                    "Chosen for this card: DXR 1.1 and 12 GB or more."
                } else {
                    "Chosen for this card: the RT cores are the default only with DXR 1.1 and 12 GB or more of card memory."
                },
            );
        } else if widgets::secondary_button(ui, true, "Choose for this card").clicked() {
            features.lighting = None;
        }
        match hw.dxr {
            Some(false) if features.lighting == Some(Lighting::RtCores) => {
                ui.label(
                    tokens::caption(
                        "This card does not have DXR 1.1 (ray queries): the RT cores cannot run, so the game runs without ray tracing.",
                    )
                    .color(theme::WARN),
                );
            }
            None if runs == Lighting::RtCores => hint(
                ui,
                "The card's DXR support could not be read: the RT cores are asked for. Pick Off if the card has no DXR 1.1.",
            ),
            _ => {}
        }
        ui.add_enabled_ui(runs != Lighting::Builder, |ui| {
            toggle_row(
                ui,
                "Natural eyes (reflections bounded; not with the title's builder)",
                &mut features.natural_eyes,
            );
        });
        ui.add_space(tokens::S);
        toggle_row(
            ui,
            "Skin confetti fix (experimental: uploads keep what the card wrote)",
            &mut features.confetti_fix,
        );
        ui.add_space(tokens::S);
        ui.add_enabled_ui(nvidia, |ui| {
            toggle_row(
                ui,
                "NVIDIA DLSS in place of the title's upscaler (experimental)",
                &mut features.dlss,
            );
        });
        if !nvidia {
            hint(ui, "DLSS needs an NVIDIA RTX card.");
        }
        if features.dlss && nvidia {
            hint(ui, "The DLSS preset (how much is rendered before DLSS upscales it) is picked on the Display card.");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut features.dlss_dll)
                        .hint_text("nvngx_dlss.dll or its folder")
                        .desired_width(ui.available_width() - 90.0),
                );
                pick_model = widgets::secondary_button(ui, true, "Browse").clicked();
            });
            if features::dlss_model_found(&features.dlss_dll) {
                hint(ui, "DLSS model found.");
            } else {
                ui.label(
                    tokens::caption(
                        "Pick the nvngx_dlss.dll of a game you own: it is never shipped here. Without it the title's own upscaler runs.",
                    )
                    .color(theme::WARN),
                );
            }
        }
        if pick_model {
            app.pick_dlss_model();
        }
    });
}
