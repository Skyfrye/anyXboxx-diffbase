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
        pc_icons(app, ui);
        let features = &mut app.settings.options.features;
        ui.add_space(tokens::S);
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
        } else if !hw.takes_dlss() {
            hint(
                ui,
                "DLSS runs on RTX 40 cards and later: on this card the title's own upscaler runs, as the engine picks it.",
            );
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
                ui.add_space(tokens::S);
                toggle_row(
                    ui,
                    "Ray reconstruction (DLSS denoises the ray-traced light)",
                    &mut features.ray_reconstruction,
                );
                if features.ray_reconstruction {
                    if let Some(model) = features.rr_model() {
                        hint(ui, &format!("Ray reconstruction model: {}", model.display()));
                    } else {
                        ui.label(
                            tokens::caption(
                                "No nvngx_dlssd.dll beside the DLSS model or in %LOCALAPPDATA%\\victory\\dlss: DLSS runs without ray reconstruction. Put the one of a game you own there.",
                            )
                            .color(theme::WARN),
                        );
                    }
                }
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

/// The PC key icons: the switch, what is made, and a button to make them now.
fn pc_icons(app: &mut App, ui: &mut Ui) {
    use crate::pc_icons::State;
    let before = app.settings.options.features.pc_icons;
    toggle_row(
        ui,
        "PC key icons: keyboard and mouse in place of the controller's buttons",
        &mut app.settings.options.features.pc_icons,
    );
    if app.settings.options.features.pc_icons != before {
        app.refresh_pc_icons();
    }
    hint(
        ui,
        "Made once from your own data.rpf (read only, never changed) into the launcher's folder; the game reads them in place of the originals. The keys follow the icons (Controls card). Icons from neverresetbr/iconicpink-blue.",
    );
    if !app.settings.options.features.pc_icons {
        return;
    }
    let mut make = false;
    match &app.pc_icons {
        State::Making => hint(ui, "Making the icons from data.rpf..."),
        State::Ready(made) => {
            hint(
                ui,
                &format!(
                    "Made for this copy of the game: 38 icons{}{}.",
                    if made.approved == 38 { "" } else { " (some differ from the approved drawings)" },
                    if made.ttpf.is_some() { " and the controls screen's keyboard" } else { "" }
                ),
            );
        }
        State::Failed(_, why) => {
            ui.label(tokens::caption(format!("The icons could not be made: {why}")).color(theme::WARN));
            make = widgets::secondary_button(ui, true, "Try again").clicked();
        }
        State::Idle if app.settings.game_path().is_none() => hint(ui, "Choose the game folder first."),
        State::Idle => {
            hint(ui, "Made at the next Play (a few seconds).");
            make = widgets::secondary_button(ui, !app.is_busy(), "Make them now").clicked();
        }
    }
    if make {
        app.make_pc_icons();
    }
}
