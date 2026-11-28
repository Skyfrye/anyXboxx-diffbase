//! The "Launch options" card grid of the Play page. The choices are plain data in `options` and
//! `features`; the settings file keeps them between runs. The features card is in `ui_features`.

use eframe::egui::{self, RichText, Ui};

use crate::app::App;
use crate::options::{Keyboard, LogLevel, Preset, WindowMode};
use crate::features::DlssMode;
use crate::output;
use crate::{theme, tokens, ui_features, widgets};

pub fn cards(app: &mut App, ui: &mut Ui) {
    ui.columns(2, |columns| {
        display_card(app, &mut columns[0]);
        controls_card(app, &mut columns[1]);
    });
    ui.add_space(tokens::M);
    ui.columns(2, |columns| {
        ui_features::card(app, &mut columns[0]);
        performance_card(app, &mut columns[1]);
    });
    ui.add_space(tokens::M);
    diagnostics_card(app, ui);
}

pub fn card_title(ui: &mut Ui, text: &str) {
    ui.label(tokens::subtitle(text));
    ui.add_space(tokens::S);
}

pub fn hint(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .color(theme::TEXT_MUTED)
            .size(tokens::CAPTION),
    );
}

/// One pill per choice; the chosen one is lit.
pub fn pills<T: Copy + PartialEq>(
    ui: &mut Ui,
    value: &mut T,
    all: &[T],
    label: impl Fn(T) -> &'static str,
) {
    ui.horizontal_wrapped(|ui| {
        for &choice in all {
            if widgets::pill(ui, *value == choice, label(choice)) {
                *value = choice;
            }
        }
    });
}

pub fn toggle_row(ui: &mut Ui, text: &str, value: &mut bool) {
    ui.horizontal_top(|ui| {
        widgets::toggle(ui, value);
        ui.add(egui::Label::new(tokens::body(text)).wrap());
    });
}

fn display_card(app: &mut App, ui: &mut Ui) {
    theme::card(ui, |ui| {
        card_title(ui, "Display");
        let screen = app.screen;
        let nvidia = app.gpu == crate::host::GpuVendor::Nvidia;
        let options = &mut app.settings.options;
        // The picture always goes out at the screen's size (the largest of the title's own sizes
        // that fits it); what is picked here is how much of it is rendered before it is upscaled.
        let size = options.output.size(screen);
        let features = &mut options.features;
        let dlss = nvidia && features.dlss && crate::features::dlss_model_found(&features.dlss_dll);
        ui.label(tokens::body("Render preset").strong());
        let scale = if dlss {
            pills(ui, &mut features.dlss_mode, &DlssMode::PRESETS, DlssMode::preset_label);
            features.dlss_mode.scale()
        } else {
            pills(ui, &mut options.native_render, &[true, false], |native| {
                if native { "Native · 100%" } else { "Two thirds · 67%" }
            });
            if options.native_render { 1.0 } else { 0.667 }
        };
        let said = match size {
            Some((w, h)) => {
                let render = (
                    (f64::from(w) * scale).round() as u32,
                    (f64::from(h) * scale).round() as u32,
                );
                let by = if dlss { "DLSS" } else { "the title's upscaler" };
                if scale >= 1.0 {
                    format!("Renders at {}, your screen's size.", output::format_size((w, h)))
                } else {
                    format!(
                        "Renders at {} and {by} brings it to {}, your screen's size.",
                        output::format_size(render),
                        output::format_size((w, h))
                    )
                }
            }
            None => "The screen size could not be read: the title's own 3840x2160 is used.".to_string(),
        };
        hint(ui, &said);
        if !dlss {
            hint(
                ui,
                "With DLSS on (Features, an NVIDIA RTX card and a model found) the presets are DLAA, Quality, Balanced, Performance and Ultra performance.",
            );
        }
        ui.add_space(tokens::S);
        pills(ui, &mut options.window, &WindowMode::ALL, WindowMode::label);
    });
}

fn controls_card(app: &mut App, ui: &mut Ui) {
    theme::card(ui, |ui| {
        card_title(ui, "Controls");
        let options = &mut app.settings.options;
        pills(ui, &mut options.keyboard, &Keyboard::ALL, Keyboard::label);
        ui.add_space(tokens::S);
        ui.label(format!("Move: {}", options.keyboard.move_keys()));
        ui.label("Look: the mouse, or I J K L");
        if options.features.pc_icons {
            // `VICTORY_PAD_KEYS=pc`: the keys the icons show.
            ui.label("The keys the PC icons show: A Shift, B R, X Space, Y F");
            ui.label("Bumpers Tab Q, triggers the mouse buttons, stick clicks Ctrl C");
            ui.label("Menu: Esc. View: V. D-pad: the arrows. Enter and Backspace also confirm and go back.");
        } else {
            ui.label(options.keyboard.shoulder_keys());
            ui.label("Confirm: Enter. Back: Backspace. Menu: Esc.");
        }
        ui.add_space(tokens::S);
        ui.label(tokens::body("Mouse").strong());
        hint(
            ui,
            "Click the picture to take the mouse: it turns the camera, left button is the right trigger, right button the left one. F9 takes it or lets it go; switching windows lets it go.",
        );
        ui.add_space(tokens::XS);
        ui.label(tokens::body("F3: stats overlay").strong());
        hint(
            ui,
            "Shows or hides the numbers on the picture (frame rate, memory) when the overlay is on.",
        );
    });
}

fn performance_card(app: &mut App, ui: &mut Ui) {
    theme::card(ui, |ui| {
        card_title(ui, "Performance");
        let nvidia = app.gpu == crate::host::GpuVendor::Nvidia;
        let settings = &mut app.settings;
        pills(
            ui,
            &mut settings.options.preset,
            &Preset::ALL,
            Preset::label,
        );
        hint(ui, settings.options.preset.description());
        ui.add_space(tokens::S);
        toggle_row(
            ui,
            "Translate the shaders before playing (long, once per build and settings)",
            &mut settings.warm_before_play,
        );
        hint(
            ui,
            "Off: the game translates them as it meets them, so the first minutes are slow.",
        );
        ui.add_enabled_ui(settings.warm_before_play, |ui| {
            ui.add(
                egui::Slider::new(&mut settings.jobs, 0..=32)
                    .text("shader workers (0 = every core)"),
            );
            toggle_row(
                ui,
                "Also preload shaders.rpf and the game DLLs",
                &mut settings.options.warm_first,
            );
            toggle_row(
                ui,
                "Always re-warm (otherwise only when the cache is stale)",
                &mut settings.always_rewarm,
            );
        });
        ui.add_space(tokens::S);
        toggle_row(
            ui,
            "Tap Enter (and A) through the start screens for 150 seconds",
            &mut settings.options.auto_a,
        );
        ui.add_enabled_ui(nvidia, |ui| {
            toggle_row(
                ui,
                "NVIDIA Smooth Motion: driver frame generation (RTX 40 and 50 series)",
                &mut settings.options.smooth_motion,
            );
        });
        hint(
            ui,
            if nvidia {
                "Twice the pictures shown, not more responsive. Written into the NVIDIA driver's profile for victory.exe at each launch."
            } else {
                "Smooth Motion is the NVIDIA driver's: not on this card."
            },
        );
    });
}

fn diagnostics_card(app: &mut App, ui: &mut Ui) {
    theme::card(ui, |ui| {
        card_title(ui, "Diagnostics");
        let logs = app.log_folder();
        let settings = &mut app.settings;
        ui.horizontal_wrapped(|ui| {
            ui.label("Log level of VIctory");
            pills(
                ui,
                &mut settings.options.log,
                &LogLevel::ALL,
                LogLevel::label,
            );
        });
        ui.add_space(tokens::S);
        toggle_row(
            ui,
            "Keep the launcher open after the game starts",
            &mut settings.keep_open_after_launch,
        );
        toggle_row(
            ui,
            "Skip the running-game check (only if you are sure no game runs)",
            &mut settings.skip_process_check,
        );
        ui.add_space(tokens::S);
        ui.horizontal_wrapped(|ui| {
            let label = logs
                .as_ref()
                .map_or("unknown".to_string(), |d| d.display().to_string());
            ui.label(tokens::caption(format!("Game logs: {label}")));
            if let Some(dir) = logs
                && widgets::secondary_button(ui, true, "Open logs folder").clicked()
            {
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::process::Command::new("explorer").arg(&dir).spawn();
            }
        });
    });
}
