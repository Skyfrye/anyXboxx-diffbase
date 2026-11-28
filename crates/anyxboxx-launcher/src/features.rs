//! The optional features of this line, each one VIctory switch (or a few), off unless said:
//! the stats overlay (on by default), NVIDIA DLSS, the lighting (ray tracing on the card's RT cores
//! by default where the card has DXR 1.1, the title's own compute builder, or none), the reflection
//! bound that gives natural eyes, the skin confetti fix, and the PC key icons (`pc_icons`, whose
//! variables the plan adds once the icons are made for the game folder). `FEATURE_NAMES` lists
//! every variable this module may set; a test checks each against VIctory's sources.

use serde::{Deserialize, Serialize};

use crate::env::Pair;
use crate::hardware::Hardware;

/// The numbers on the picture, drawn in release builds too; F3 shows and hides them in game.
pub const PANEL: &str = "VICTORY_PANEL";
pub const DLSS: &str = "VICTORY_DLSS";
/// The user's own `nvngx_dlss.dll`, or the folder holding it: never shipped here.
pub const DLSS_DLL: &str = "VICTORY_DLSS_DLL";
pub const DLSS_MODE: &str = "VICTORY_DLSS_MODE";
/// The title's own BVH builder: ray-traced indirect light (interiors lit right), slower.
pub const BVH_BUILDER: &str = "VICTORY_BVH_BUILDER";
/// Ray tracing on the card's RT cores (`anyxboxx::run::RT_CORES` sets these, the builder's switch
/// and the ambient stand-in's; named here for the tests).
#[cfg(test)]
pub const RT_CORES: &str = "VICTORY_RT_CORES";
#[cfg(test)]
pub const RT_CORES_TRACE: &str = "VICTORY_RT_CORES_TRACE";
/// The ambient stand-in (light where the title's rays find nothing): 0 with the RT cores.
#[cfg(test)]
pub const AMBIENT: &str = "VICTORY_AMBIENT";
/// Copies merged under flights' writes settled (4: where the title's bytes differ), with the RT cores.
#[cfg(test)]
pub const MERGE_SETTLE: &str = "VICTORY_MERGE_SETTLE";
pub const BVH_MISS: &str = "VICTORY_BVH_MISS";
/// The ambient stand-in's bound on the reflections: natural eyes with ray tracing off.
pub const AMBIENT_SPECULAR: &str = "VICTORY_AMBIENT_SPECULAR";
pub const AMBIENT_SPECULAR_VALUE: &str = "1.5";
/// Uploads sent after the card wrote a texture keep what the card wrote: the skin "confetti" fix.
pub const FIRST_UPLOAD_FRONT: &str = "VICTORY_FIRST_UPLOAD_FRONT";
/// The file NGX looks for (VIctory's `dlss::MODEL_FILE`).
pub const DLSS_MODEL_FILE: &str = "nvngx_dlss.dll";

#[cfg(test)]
pub const FEATURE_NAMES: [&str; 15] = [
    crate::pc_icons::FILE_OVERLAY,
    crate::pc_icons::FILE_REPLACE,
    crate::pc_icons::PAD_KEYS,
    PANEL,
    DLSS,
    DLSS_DLL,
    DLSS_MODE,
    BVH_BUILDER,
    RT_CORES,
    RT_CORES_TRACE,
    AMBIENT,
    BVH_MISS,
    MERGE_SETTLE,
    AMBIENT_SPECULAR,
    FIRST_UPLOAD_FRONT,
];

/// How the light the title traces rays for is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lighting {
    /// The title's structures built and traced on the card's own ray-tracing hardware (DXR 1.1):
    /// `anyxboxx::run::RT_CORES`. Measured on an RTX 5080 walking the open world at 2560x1440
    /// native (DLAA): 19.3 fps median, 15.4 with the blinking fix (`VICTORY_MERGE_SETTLE=4`).
    #[default]
    RtCores,
    /// The title's own BVH builder in compute programs (`VICTORY_BVH_BUILDER=1`): interiors lit
    /// right, about 14 fps.
    Builder,
    /// No ray tracing: the profile's ambient stand-in (`VICTORY_AMBIENT`) lights what the rays miss.
    Off,
}

impl Lighting {
    pub const ALL: [Lighting; 3] = [Lighting::RtCores, Lighting::Builder, Lighting::Off];

    pub fn label(self) -> &'static str {
        match self {
            Lighting::RtCores => "RT cores",
            Lighting::Builder => "Title's builder",
            Lighting::Off => "Off",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Lighting::RtCores => {
                "Ray tracing on the card's own RT hardware (DXR 1.1), with the fix for blinking plants and blocks. Walking the open world on an RTX 5080 at 2560x1440 native (DLAA): 19.3 fps median before that fix, 15.4 with it. Reflections and GI are not on the RT cores yet."
            }
            Lighting::Builder => {
                "The title's own structure builder run as compute programs: interiors lit right, slower (about 14 fps)."
            }
            Lighting::Off => {
                "No ray tracing: an ambient stand-in lights what the title's rays would. The default on cards without DXR 1.1 or with less than 12 GB."
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DlssMode {
    #[default]
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
    Dlaa,
}

impl DlssMode {
    pub const ALL: [DlssMode; 5] = [
        DlssMode::Quality,
        DlssMode::Balanced,
        DlssMode::Performance,
        DlssMode::UltraPerformance,
        DlssMode::Dlaa,
    ];

    /// The render presets in the Display card's order, the full size first.
    pub const PRESETS: [DlssMode; 5] = [
        DlssMode::Dlaa,
        DlssMode::Quality,
        DlssMode::Balanced,
        DlssMode::Performance,
        DlssMode::UltraPerformance,
    ];

    /// The share of the output size each side is rendered at, before DLSS brings it up.
    pub fn scale(self) -> f64 {
        match self {
            DlssMode::Dlaa => 1.0,
            DlssMode::Quality => 0.667,
            DlssMode::Balanced => 0.58,
            DlssMode::Performance => 0.5,
            DlssMode::UltraPerformance => 0.333,
        }
    }

    /// The preset as the Display card names it, with its render share.
    pub fn preset_label(self) -> &'static str {
        match self {
            DlssMode::Dlaa => "DLAA · 100%",
            DlssMode::Quality => "Quality · 67%",
            DlssMode::Balanced => "Balanced · 58%",
            DlssMode::Performance => "Performance · 50%",
            DlssMode::UltraPerformance => "Ultra perf. · 33%",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            DlssMode::Quality => "Quality",
            DlssMode::Balanced => "Balanced",
            DlssMode::Performance => "Performance",
            DlssMode::UltraPerformance => "Ultra perf.",
            DlssMode::Dlaa => "DLAA",
        }
    }

    /// The value VIctory reads; `None` for Quality, its default.
    fn value(self) -> Option<&'static str> {
        match self {
            DlssMode::Quality => None,
            DlssMode::Balanced => Some("balanced"),
            DlssMode::Performance => Some("performance"),
            DlssMode::UltraPerformance => Some("ultra-performance"),
            DlssMode::Dlaa => Some("dlaa"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Features {
    pub overlay: bool,
    pub dlss: bool,
    /// The DLSS model file or its folder, as picked or typed.
    pub dlss_dll: String,
    pub dlss_mode: DlssMode,
    /// How the traced light is made ([`Lighting`]), as picked; `None` (not picked): the
    /// hardware's default ([`Features::lighting_on`]).
    pub lighting: Option<Lighting>,
    /// Files before version 3: the title's builder on ([`Lighting::Builder`]); read, not written.
    #[serde(skip_serializing)]
    pub ray_tracing: bool,
    /// The reflection bound; not applied with the title's builder (whose rays answer them).
    pub natural_eyes: bool,
    pub confetti_fix: bool,
    /// Keyboard and mouse icons in place of the controller's buttons, and the keys to match
    /// (`pc_icons`); off by default.
    #[serde(default)]
    pub pc_icons: bool,
    /// What these settings were written as: 0 (missing) in files from before 2026-11-28, whose eyes
    /// and confetti boxes were saved off while the NVIDIA profile ran both on ([`Self::migrate`]).
    #[serde(default)]
    pub version: u32,
    /// The launcher looked for a DLSS model once ([`crate::dlss_find`]); not again, so DLSS
    /// turned off stays off.
    #[serde(default)]
    pub dlss_searched: bool,
}

/// [`Features::version`] now (3: [`Features::lighting`], RT cores by default where the hardware
/// takes them; 4: DLSS Quality and the title's two-thirds render size by default; 5: the output
/// is always the screen's size, the render preset picks how much of it is rendered).
pub const FEATURES_VERSION: u32 = 5;

impl Default for Features {
    fn default() -> Self {
        Features {
            overlay: true,
            dlss: false,
            dlss_dll: String::new(),
            // Quality: renders at two thirds of the output (2160p from 1440p, 1080p from 720p) and
            // DLSS brings it up; the user's choice for testers (2026-11-28). DLSS stays off until a
            // model file is found or picked.
            dlss_mode: DlssMode::Quality,
            // Not picked: the RT cores, as measured on this line (2026-11-28), on a card with
            // DXR 1.1 and 12 GB or more; else Off ([`Features::lighting_on`]).
            lighting: None,
            ray_tracing: false,
            // On, as in the measured NVIDIA set (`profiles.toml` windows-nvidia, which sets both):
            // the UI shows what runs.
            natural_eyes: true,
            confetti_fix: true,
            pc_icons: false,
            version: FEATURES_VERSION,
            dlss_searched: false,
        }
    }
}

/// Whether `text` names a DLSS model VIctory can use: the file itself or a folder holding it.
pub fn dlss_model_found(text: &str) -> bool {
    let path = std::path::Path::new(text.trim().trim_matches('"'));
    if text.trim().is_empty() {
        return false;
    }
    if path.is_dir() {
        return path.join(DLSS_MODEL_FILE).is_file();
    }
    path.is_file()
        && path
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(DLSS_MODEL_FILE))
}

impl Features {
    /// Brings features read from an older settings file up to date: before version 1 the eyes and
    /// confetti boxes were saved off by default while the NVIDIA profile ran both on, and an off box
    /// now turns its switch off, so such a file gets them on, as it played.
    pub fn migrate(&mut self) {
        if self.version < 1 {
            self.natural_eyes = true;
            self.confetti_fix = true;
        }
        // Before version 3 the title's builder was a box (`ray_tracing`) and nothing used the RT
        // cores: a box left on keeps the builder, else the hardware's default runs.
        if self.version < 3 && self.ray_tracing {
            self.lighting = Some(Lighting::Builder);
        }
        self.ray_tracing = false;
        // Before version 4 DLAA (the full output size) was the default: a file that kept it moves to
        // Quality, the new default. A mode picked other than DLAA stays.
        if self.version < 4 && self.dlss_mode == DlssMode::Dlaa {
            self.dlss_mode = DlssMode::Quality;
        }
        self.version = FEATURES_VERSION;
    }

    /// The lighting that runs on `hw`. Not picked: the RT cores where they are the default
    /// (DXR 1.1 and 12 GB or more, [`Hardware::rt_by_default`]), else Off. Picked: as picked, but
    /// the RT cores fall back to Off on a card known to lack DXR 1.1.
    pub fn lighting_on(&self, hw: &Hardware) -> Lighting {
        match self.lighting {
            None if hw.rt_by_default() => Lighting::RtCores,
            None => Lighting::Off,
            Some(Lighting::RtCores) if hw.dxr == Some(false) => Lighting::Off,
            Some(lighting) => lighting,
        }
    }

    /// Natural eyes applies: asked for, and not with the title's builder.
    pub fn eyes_apply(&self, hw: &Hardware) -> bool {
        self.natural_eyes && self.lighting_on(hw) != Lighting::Builder
    }

    /// The variables of the features that are on, in this order, on `hw` (for the lighting,
    /// [`Self::lighting_on`]).
    pub fn env_pairs(&self, hw: &Hardware) -> Vec<Pair> {
        let mut pairs: Vec<Pair> = Vec::new();
        let mut push = |k: &str, v: &str| pairs.push((k.to_string(), v.to_string()));
        if self.overlay {
            push(PANEL, "1");
        }
        if self.dlss {
            push(DLSS, "1");
            let dll = self.dlss_dll.trim().trim_matches('"');
            if !dll.is_empty() {
                push(DLSS_DLL, dll);
            }
            if let Some(mode) = self.dlss_mode.value() {
                push(DLSS_MODE, mode);
            }
        }
        match self.lighting_on(hw) {
            Lighting::RtCores => {
                for (k, v) in anyxboxx::run::RT_CORES {
                    push(k, v);
                }
            }
            Lighting::Builder => push(BVH_BUILDER, "1"),
            Lighting::Off => {}
        }
        // Both always said, on or off: the windows-nvidia profile sets them, and a feature turned off
        // (or the eyes' bound with the builder) must not stay on through it. 0 is VIctory's off
        // for both (`ambient.rs`: unset or 0, the title's own; `texture.rs`: only 1 turns it on).
        push(AMBIENT_SPECULAR, if self.eyes_apply(hw) { AMBIENT_SPECULAR_VALUE } else { "0" });
        push(FIRST_UPLOAD_FRONT, if self.confetti_fix { "1" } else { "0" });
        pairs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_presets_run_from_the_full_size_down() {
        let scales: Vec<f64> = DlssMode::PRESETS.iter().map(|m| m.scale()).collect();
        assert_eq!(scales, vec![1.0, 0.667, 0.58, 0.5, 0.333]);
        assert!(DlssMode::PRESETS.iter().all(|m| DlssMode::ALL.contains(m)));
    }

    #[test]
    fn dlaa_kept_from_before_version_4_moves_to_quality_and_a_picked_mode_stays() {
        let mut old: Features = toml::from_str("dlss_mode = \"dlaa\"
version = 3
").unwrap();
        old.migrate();
        assert_eq!(old.dlss_mode, DlssMode::Quality);
        let mut picked: Features = toml::from_str("dlss_mode = \"performance\"
version = 3
").unwrap();
        picked.migrate();
        assert_eq!(picked.dlss_mode, DlssMode::Performance);
        let mut now: Features = toml::from_str("dlss_mode = \"dlaa\"
version = 4
").unwrap();
        now.migrate();
        assert_eq!(now.dlss_mode, DlssMode::Dlaa);
    }

    fn get<'a>(pairs: &'a [Pair], name: &str) -> Option<&'a str> {
        pairs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// The machine the set was tuned on (DXR 1.1, 16 GB, 16 threads).
    const RTX: Hardware = Hardware::TUNED;
    /// A card known to lack DXR 1.1.
    const NO_DXR: Hardware = Hardware {
        dxr: Some(false),
        ..Hardware::TUNED
    };
    /// A card whose DXR support could not be read.
    const UNKNOWN: Hardware = Hardware {
        dxr: None,
        ..Hardware::TUNED
    };

    #[test]
    fn by_default_the_overlay_rt_cores_eyes_and_confetti_fix_are_on() {
        let on = |k: &str, v: &str| (k.to_string(), v.to_string());
        let picked = Features {
            lighting: Some(Lighting::RtCores),
            ..Features::default()
        };
        for (features, hw) in [(Features::default(), RTX), (picked, UNKNOWN)] {
            assert_eq!(
                features.env_pairs(&hw),
                vec![
                    on(PANEL, "1"),
                    on(RT_CORES, "1"),
                    on(RT_CORES_TRACE, "1"),
                    on(BVH_BUILDER, "0"),
                    on(AMBIENT, "0.8"),
                    on(BVH_MISS, "1"),
                    on(MERGE_SETTLE, "4"),
                    on(AMBIENT_SPECULAR, AMBIENT_SPECULAR_VALUE),
                    on(FIRST_UPLOAD_FRONT, "1")
                ]
            );
        }
    }

    /// Not picked, the RT cores run only with DXR 1.1 known and 12 GB or more.
    #[test]
    fn the_default_lighting_follows_the_hardware() {
        let features = Features::default();
        assert_eq!(features.lighting_on(&RTX), Lighting::RtCores);
        assert_eq!(features.lighting_on(&UNKNOWN), Lighting::Off);
        let eight = Hardware {
            vram_mb: Some(8 * 1024),
            ..RTX
        };
        assert_eq!(features.lighting_on(&eight), Lighting::Off);
        // Picked, the RT cores run on an 8 GB card that has DXR 1.1.
        let picked = Features {
            lighting: Some(Lighting::RtCores),
            ..Features::default()
        };
        assert_eq!(picked.lighting_on(&eight), Lighting::RtCores);
        assert_eq!(picked.lighting_on(&NO_DXR), Lighting::Off);
    }

    #[test]
    fn a_card_without_dxr_1_1_runs_without_ray_tracing() {
        let features = Features::default();
        assert_eq!(features.lighting_on(&NO_DXR), Lighting::Off);
        let pairs = features.env_pairs(&NO_DXR);
        for name in [RT_CORES, RT_CORES_TRACE, BVH_BUILDER, AMBIENT, BVH_MISS, MERGE_SETTLE] {
            assert_eq!(get(&pairs, name), None, "{name}");
        }
        assert_eq!(get(&pairs, AMBIENT_SPECULAR), Some(AMBIENT_SPECULAR_VALUE));
        // The builder needs no DXR: asked for, it runs whatever the card says.
        let builder = Features {
            lighting: Some(Lighting::Builder),
            ..Features::default()
        };
        assert_eq!(get(&builder.env_pairs(&NO_DXR), BVH_BUILDER), Some("1"));
    }

    #[test]
    fn the_rt_cores_choice_is_the_published_rt_set() {
        let features = Features::default();
        let pairs = features.env_pairs(&RTX);
        for (name, value) in anyxboxx::run::RT_CORES {
            assert_eq!(get(&pairs, name), Some(*value), "{name}");
        }
        assert_eq!(anyxboxx::run::RT_CORES.len(), 6);
        let off = Features {
            lighting: Some(Lighting::Off),
            ..Features::default()
        };
        assert_eq!(get(&off.env_pairs(&RTX), RT_CORES), None);
    }

    #[test]
    fn an_older_files_eyes_and_confetti_boxes_come_back_on() {
        let mut old: Features = toml::from_str("natural_eyes = false\nconfetti_fix = false\noverlay = false\n").unwrap();
        assert_eq!(old.version, 0);
        old.migrate();
        assert!(old.natural_eyes && old.confetti_fix && !old.overlay);
        assert_eq!(old.version, FEATURES_VERSION);
        // Written now: a box turned off stays off.
        let mut now: Features = toml::from_str("natural_eyes = false\nversion = 1\n").unwrap();
        now.migrate();
        assert!(!now.natural_eyes && now.confetti_fix);
    }

    #[test]
    fn an_older_files_builder_box_stays_the_builder_else_the_rt_cores_run() {
        let mut builder: Features = toml::from_str("ray_tracing = true\nversion = 2\n").unwrap();
        builder.migrate();
        assert_eq!(builder.lighting, Some(Lighting::Builder));
        let mut plain: Features = toml::from_str("ray_tracing = false\nversion = 2\n").unwrap();
        plain.migrate();
        assert_eq!(plain.lighting, None);
        // Written now: the choice, not the old box.
        let text = toml::to_string(&builder).unwrap();
        assert!(
            text.contains("lighting = \"builder\"") && !text.contains("ray_tracing"),
            "{text}"
        );
        let mut again: Features = toml::from_str(&text).unwrap();
        again.migrate();
        assert_eq!(again.lighting, Some(Lighting::Builder));
        let mut off: Features = toml::from_str("lighting = \"off\"\nversion = 3\n").unwrap();
        off.migrate();
        assert_eq!(off.lighting, Some(Lighting::Off));
    }

    #[test]
    fn features_turned_off_turn_the_profiles_values_off() {
        let off = Features {
            natural_eyes: false,
            confetti_fix: false,
            ..Features::default()
        };
        let pairs = off.env_pairs(&RTX);
        assert_eq!(get(&pairs, AMBIENT_SPECULAR), Some("0"));
        assert_eq!(get(&pairs, FIRST_UPLOAD_FRONT), Some("0"));
    }

    #[test]
    fn dlss_names_the_users_model_and_its_mode() {
        let features = Features {
            overlay: false,
            dlss: true,
            dlss_dll: "\"C:\\Games\\Other\\nvngx_dlss.dll\"".to_string(),
            dlss_mode: DlssMode::Performance,
            ..Features::default()
        };
        let pairs = features.env_pairs(&RTX);
        assert_eq!(get(&pairs, DLSS), Some("1"));
        assert_eq!(
            get(&pairs, DLSS_DLL),
            Some("C:\\Games\\Other\\nvngx_dlss.dll")
        );
        assert_eq!(get(&pairs, DLSS_MODE), Some("performance"));
        let quality = Features {
            dlss: true,
            dlss_mode: DlssMode::Quality,
            ..Features::default()
        };
        assert_eq!(Features::default().dlss_mode, DlssMode::Quality);
        assert_eq!(get(&quality.env_pairs(&RTX), DLSS_MODE), None);
        assert_eq!(get(&quality.env_pairs(&RTX), DLSS_DLL), None);
    }

    #[test]
    fn natural_eyes_except_with_the_titles_builder() {
        let mut features = Features {
            natural_eyes: true,
            ..Features::default()
        };
        for lighting in [Lighting::RtCores, Lighting::Off] {
            features.lighting = Some(lighting);
            assert_eq!(
                get(&features.env_pairs(&RTX), AMBIENT_SPECULAR),
                Some("1.5")
            );
        }
        features.lighting = Some(Lighting::Builder);
        let pairs = features.env_pairs(&RTX);
        assert_eq!(get(&pairs, AMBIENT_SPECULAR), Some("0"));
        assert_eq!(get(&pairs, BVH_BUILDER), Some("1"));
        assert_eq!(get(&pairs, RT_CORES), None);
    }

    #[test]
    fn the_confetti_fix_is_its_switch() {
        let features = Features {
            confetti_fix: true,
            overlay: false,
            ..Features::default()
        };
        assert_eq!(
            get(&features.env_pairs(&UNKNOWN), FIRST_UPLOAD_FRONT),
            Some("1")
        );
    }

    #[test]
    fn a_dlss_model_is_the_file_or_a_folder_holding_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!dlss_model_found(&dir.path().display().to_string()));
        let model = dir.path().join(DLSS_MODEL_FILE);
        std::fs::write(&model, b"MZ").expect("write");
        assert!(dlss_model_found(&dir.path().display().to_string()));
        assert!(dlss_model_found(&model.display().to_string()));
        let other = dir.path().join("other.dll");
        std::fs::write(&other, b"MZ").expect("write");
        assert!(!dlss_model_found(&other.display().to_string()));
        assert!(!dlss_model_found(""));
    }
}
