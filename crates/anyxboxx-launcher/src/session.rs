//! What the window asks for, turned into a launch plan or a refusal. The window keeps text
//! fields; this module reads them, so the rules are tested without any window.

use std::path::{Path, PathBuf};

use crate::detached;
use crate::env::{self, EnvError};
use crate::hardware::{self, Hardware};
use crate::launch::Plan;
use crate::options::LaunchOptions;
use crate::processes::{self, GuardError, ProcessSource};
use crate::profile::Profile;
use crate::warm_state;
use anyxboxx::run::Victory;

/// The window's fields, as typed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    pub game_dir: String,
    /// The advanced panel: one `KEY=VALUE` per line.
    pub overrides: String,
    /// Worker threads of the translate step; 0 means every core.
    pub jobs: u32,
    /// The advanced panel's override of the one-game guard (for hosts without `tasklist`).
    pub skip_process_check: bool,
    /// The Play page's launch options.
    pub options: LaunchOptions,
    /// Keep the launcher open after the game started (off: it closes once the game is up).
    pub keep_open_after_launch: bool,
    /// "Always re-warm before launch": the shader warm runs even when the marker is current.
    pub always_rewarm: bool,
    /// Translate the game's shaders before PLAY starts it, when the cache is stale (off: the game
    /// translates them as it meets them, slow for the first minutes).
    pub warm_before_play: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("choose the game folder first (the one holding game_scarlett_master.exe)")]
    NoGameFolder,
    #[error(transparent)]
    Env(#[from] EnvError),
}

impl Settings {
    /// The game folder as a path, when one was typed.
    pub fn game_path(&self) -> Option<PathBuf> {
        let trimmed = self.game_dir.trim().trim_matches('"');
        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
    }

    /// The jobs limit, `None` for every core.
    pub fn jobs_limit(&self) -> Option<usize> {
        (self.jobs > 0).then_some(self.jobs as usize)
    }
}

/// The launch plan for `profile`, with the user's overrides applied, for this PC's main screen and
/// hardware (the card's memory, the threads, DXR 1.1: `hardware`).
pub fn make_plan(
    settings: &Settings,
    repo: &Path,
    victory_exe: Option<&Path>,
    profile: &Profile,
) -> Result<Plan, SessionError> {
    let host = Machine {
        screen: crate::screen::primary_size(),
        hw: Hardware::current(),
    };
    make_plan_on(settings, repo, victory_exe, profile, host)
}

/// What the plan reads of the PC: the main screen's size and the hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Machine {
    pub screen: Option<(u32, u32)>,
    pub hw: Hardware,
}

/// [`make_plan`] on the PC `host` describes.
pub fn make_plan_on(
    settings: &Settings,
    repo: &Path,
    victory_exe: Option<&Path>,
    profile: &Profile,
    host: Machine,
) -> Result<Plan, SessionError> {
    let game_dir = settings.game_path().ok_or(SessionError::NoGameFolder)?;
    // The profile's switches the lighting leaves out (the sun shadow traces' 0 with the RT cores);
    // the user's own overrides can still set them.
    let mut profile = profile.clone();
    for name in settings.options.features.profile_drops(&host.hw) {
        profile.env.remove(*name);
    }
    let profile = &profile;
    // The hardware's values first: the Play page's choices (a card preset) and the user's own
    // overrides come after them and win.
    let mut overrides = hardware::scaled(&profile.env, &host.hw);
    overrides.extend(settings.options.env_pairs(host.screen, &host.hw));
    // The PC key icons, once made for this game folder (`App::start` makes them first).
    if settings.options.features.pc_icons
        && let Some(made) = crate::pc_icons::ready(&game_dir)
    {
        overrides.extend(crate::pc_icons::env_pairs(&made));
    }
    overrides.extend(env::parse_overrides(&settings.overrides)?);
    let env = env::build_env(&game_dir, profile, &overrides)?;
    let victory = match victory_exe {
        Some(exe) => Victory::prebuilt(exe),
        None => Victory::locate(repo, false),
    };
    let warm = victory.ok().and_then(|victory| {
        let marker = warm_state::marker_path(std::env::var_os("LOCALAPPDATA").as_deref());
        crate::launch::warm_check(
            &victory.exe,
            &env,
            &game_dir,
            settings.always_rewarm,
            marker,
        )
    });
    let game_log = detached::log_dir(
        crate::picker::launcher_dir().as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
    )
    .map(|dir| detached::game_log_path(&dir, unix_now()));
    Ok(Plan {
        repo: repo.to_path_buf(),
        victory_exe: victory_exe.map(Path::to_path_buf),
        game_dir,
        env,
        jobs: settings.jobs_limit(),
        game_log,
        warm,
    })
}

/// Seconds since the Unix epoch, for the log file name of one launch.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The one-game guard, unless the user skips it in the advanced panel.
pub fn guard(settings: &Settings, source: &impl ProcessSource) -> Result<(), GuardError> {
    if settings.skip_process_check {
        return Ok(());
    }
    processes::ensure_no_game_running(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::GpuVendor;
    use crate::profile::Profiles;
    use std::io;

    struct Fake(io::Result<Vec<String>>);

    impl ProcessSource for Fake {
        fn image_names(&self) -> io::Result<Vec<String>> {
            match &self.0 {
                Ok(names) => Ok(names.clone()),
                Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
            }
        }
    }

    fn game_folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("game_scarlett_master.exe"), b"x").expect("write");
        dir
    }

    fn profile() -> Profile {
        Profiles::embedded()
            .expect("profiles")
            .select(crate::host::Host::Windows, GpuVendor::Nvidia)
            .clone()
    }

    #[test]
    fn plan_needs_a_game_folder() {
        let settings = Settings::default();
        assert!(matches!(
            make_plan(&settings, Path::new("."), None, &profile()),
            Err(SessionError::NoGameFolder)
        ));
    }

    #[test]
    fn plan_takes_the_jobs_limit_and_the_profile_env() {
        let dir = game_folder();
        let settings = Settings {
            game_dir: format!("\"{}\"", dir.path().display()),
            jobs: 6,
            ..Settings::default()
        };
        let plan = make_plan(&settings, Path::new("repo"), None, &profile()).expect("plan");
        assert_eq!(plan.jobs, Some(6));
        assert_eq!(plan.game_dir, dir.path());
        assert!(plan.env.iter().any(|(k, _)| k == "VICTORY_RELAY"));
    }

    /// The play set of 2026-11-29 (nb3/ports 4f4ceb88, played on an RTX 5080): the NVIDIA set
    /// with the RT cores' closest-hit GI and reflections (`VICTORY_AMBIENT=0`), the sun shadow
    /// traces on (no `VICTORY_RT_SHADOW_TRACE`), and DLSS Quality with ray reconstruction, less
    /// what is the player's own (the game folder, the two DLSS models' paths), what the screen
    /// gives (2560x1440, native), and two switches of the harness that VIctory does not read
    /// (`VICTORY_DISCORD`, `VICTORY_TITLE_PRIORITIES`).
    const TEST_BUILD: &[(&str, &str)] = &[
        ("VICTORY_AMBIENT", "0"),
        ("VICTORY_AMBIENT_SPECULAR", "1.5"),
        ("VICTORY_BACKGROUND_CORES", "1"),
        ("VICTORY_BVH_BUILDER", "0"),
        ("VICTORY_BVH_MISS", "1"),
        ("VICTORY_CARD_BUFFERS_MB", "1536"),
        ("VICTORY_CARD_BUFFERS_MIN_KB", "64"),
        ("VICTORY_CARD_REHASH_RUNS", "1"),
        ("VICTORY_CARD_RESERVE_BUDGETS", "1"),
        ("VICTORY_CARD_STEPS", "2"),
        ("VICTORY_CARD_WINDOWS_MB", "1024"),
        ("VICTORY_DLSS", "1"),
        ("VICTORY_DLSS_RR", "1"),
        ("VICTORY_FIRST_UPLOAD_FRONT", "1"),
        ("VICTORY_HELPERS_ABOVE", "1"),
        ("VICTORY_INDIRECT_BATCH", "2"),
        ("VICTORY_INDIRECT_WINDOW", "1"),
        ("VICTORY_JOIN_COPIES", "1"),
        ("VICTORY_JOIN_PARTS", "1"),
        ("VICTORY_LAND_THREADS", "6"),
        ("VICTORY_LANE_CORE", "1"),
        ("VICTORY_MAP_THREADS", "1"),
        ("VICTORY_MERGE_SETTLE", "4"),
        ("VICTORY_MOVIE_PLANES", "1"),
        ("VICTORY_OUTPUT", "2560x1440"),
        ("VICTORY_PANEL", "1"),
        ("VICTORY_PLACED_ORDER", "1"),
        ("VICTORY_PLACED_SOURCE", "1"),
        ("VICTORY_PORT_JOURNAL", "1"),
        ("VICTORY_RAM_LINE", "0"),
        ("VICTORY_RELAY", "2"),
        ("VICTORY_RELAY_COPY", "1"),
        ("VICTORY_RENDER_SCALE", "1.0"),
        ("VICTORY_RESIDENCY", "1"),
        ("VICTORY_RT_CORES", "1"),
        ("VICTORY_RT_CORES_HIT", "1"),
        ("VICTORY_RT_CORES_HIT_ONLY", "ScreenProbes_TraceRays,IrradianceCache_GatherVBuffer,GatherAlphaVBuffer,Primary_GatherVBuffer"),
        ("VICTORY_RT_CORES_TRACE", "1"),
        ("VICTORY_RT_TRACE_MASKS", "1"),
        ("VICTORY_SHARE_PRELUDE", "1"),
        ("VICTORY_SHOW_AFTER", "1"),
        ("VICTORY_SLOT_WAIT", "1"),
        ("VICTORY_TEXTURE_NO_WAIT", "1"),
        ("VICTORY_TEXTURE_ROOM_PERCENT", "96"),
        ("VICTORY_THIN", "1"),
        ("VICTORY_THIN_THREADS", "12"),
        ("VICTORY_UNDER_THREADS", "8"),
        ("VICTORY_UPLOAD_AHEAD", "1"),
        ("VICTORY_WIDE_BACK", "1"),
        ("VICTORY_WIDE_COPY", "1"),
    ];

    const RTX_1440: Machine = Machine {
        screen: Some((2560, 1440)),
        hw: Hardware::TUNED,
    };

    fn sorted_env(plan: &Plan) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = plan
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.to_string_lossy().into_owned()))
            .collect();
        env.sort();
        env
    }

    fn value(env: &[(String, String)], name: &str) -> Option<String> {
        env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
    }

    /// The launcher's defaults on an NVIDIA card with DXR 1.1 and a 2560x1440 screen, once the
    /// first start found a DLSS model: exactly the test build.
    #[test]
    fn the_defaults_on_an_rtx_card_are_the_test_build() {
        let dir = game_folder();
        let model = dir.path().join("nvngx_dlss.dll");
        std::fs::write(&model, b"MZ").expect("write");
        // Ray reconstruction's model beside it, as games ship them.
        let rr = dir.path().join("nvngx_dlssd.dll");
        std::fs::write(&rr, b"MZ").expect("write");
        let mut settings = Settings {
            game_dir: dir.path().display().to_string(),
            ..Settings::default()
        };
        let features = &mut settings.options.features;
        features.dlss = true;
        features.dlss_dll = model.display().to_string();
        let plan =
            make_plan_on(&settings, Path::new("repo"), None, &profile(), RTX_1440).expect("plan");
        // The play set renders native; the launcher's defaults render at two thirds with DLSS
        // Quality (the engine's default mode, so no mode is set), all else the same.
        let mut expected: Vec<(String, String)> = TEST_BUILD
            .iter()
            .filter(|(k, _)| !matches!(*k, "VICTORY_RENDER_SCALE"))
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        expected.push((
            "VICTORY_GAME_DIR".to_string(),
            dir.path().display().to_string(),
        ));
        expected.push(("VICTORY_DLSS_DLL".to_string(), model.display().to_string()));
        expected.push(("VICTORY_DLSS_RR_DLL".to_string(), rr.display().to_string()));
        expected.sort();
        assert_eq!(sorted_env(&plan), expected);
    }

    /// Without DXR 1.1 the same choices run the profile's set without ray tracing.
    #[test]
    fn a_card_without_dxr_1_1_gets_the_set_without_ray_tracing() {
        let dir = game_folder();
        let settings = Settings {
            game_dir: dir.path().display().to_string(),
            ..Settings::default()
        };
        let host = Machine {
            hw: Hardware {
                dxr: Some(false),
                ..Hardware::TUNED
            },
            ..RTX_1440
        };
        let plan =
            make_plan_on(&settings, Path::new("repo"), None, &profile(), host).expect("plan");
        let env = sorted_env(&plan);
        assert_eq!(value(&env, "VICTORY_RT_CORES"), None);
        assert_eq!(value(&env, "VICTORY_RT_CORES_TRACE"), None);
        assert_eq!(value(&env, "VICTORY_MERGE_SETTLE"), None);
        assert_eq!(value(&env, "VICTORY_RT_CORES_HIT"), None);
        assert_eq!(value(&env, "VICTORY_AMBIENT").as_deref(), Some("0.8"));
        // Without the RT cores the profile's 0 keeps the sun shadow traces out (no builder).
        assert_eq!(value(&env, "VICTORY_RT_SHADOW_TRACE").as_deref(), Some("0"));
        assert_eq!(value(&env, "VICTORY_OUTPUT").as_deref(), Some("2560x1440"));
    }

    /// Every preset and option of the Play page reaches the plan: the card presets' reservations,
    /// the size, the render scale, the DLSS mode, the lighting, the window, the keys, the overlay.
    #[test]
    fn each_choice_of_the_play_page_reaches_the_plan() {
        use crate::features::{DlssMode, Lighting};
        use crate::options::{Keyboard, LogLevel, Preset, WindowMode};
        use crate::output::Output;
        let dir = game_folder();
        let plan_of = |edit: &dyn Fn(&mut Settings)| {
            let mut settings = Settings {
                game_dir: dir.path().display().to_string(),
                ..Settings::default()
            };
            edit(&mut settings);
            let plan = make_plan_on(&settings, Path::new("repo"), None, &profile(), RTX_1440)
                .expect("plan");
            sorted_env(&plan)
        };
        for preset in Preset::ALL {
            let env = plan_of(&|s: &mut Settings| s.options.preset = preset);
            for (name, wanted) in preset.overrides() {
                assert_eq!(value(&env, &name), Some(wanted), "{preset:?} {name}");
            }
        }
        let env = plan_of(&|s: &mut Settings| s.options.preset = Preset::Fast);
        assert_eq!(
            value(&env, "VICTORY_CARD_BUFFERS_MB").as_deref(),
            Some("1536")
        );
        let env = plan_of(&|s: &mut Settings| {
            s.options.output = Output::P1080;
            s.options.native_render = false;
        });
        assert_eq!(value(&env, "VICTORY_OUTPUT").as_deref(), Some("1920x1080"));
        assert_eq!(value(&env, "VICTORY_RENDER_SCALE"), None);
        let env = plan_of(&|s: &mut Settings| s.options.output = Output::P2160);
        assert_eq!(value(&env, "VICTORY_OUTPUT").as_deref(), Some("3840x2160"));
        assert_eq!(value(&env, "VICTORY_RENDER_SCALE"), None);
        let env = plan_of(&|s: &mut Settings| {
            s.options.output = Output::P2160;
            s.options.native_render = true;
        });
        assert_eq!(value(&env, "VICTORY_RENDER_SCALE").as_deref(), Some("1.0"));
        let env = plan_of(&|s: &mut Settings| s.options.output = Output::TitleDefault);
        assert_eq!(value(&env, "VICTORY_OUTPUT"), None);
        assert_eq!(value(&env, "VICTORY_RENDER_SCALE"), None);
        for (mode, wanted) in [
            (DlssMode::Quality, None),
            (DlssMode::Balanced, Some("balanced")),
            (DlssMode::Performance, Some("performance")),
            (DlssMode::UltraPerformance, Some("ultra-performance")),
            (DlssMode::Dlaa, Some("dlaa")),
        ] {
            let env = plan_of(&|s: &mut Settings| {
                s.options.features.dlss = true;
                s.options.features.dlss_mode = mode;
            });
            assert_eq!(value(&env, "VICTORY_DLSS").as_deref(), Some("1"));
            assert_eq!(
                value(&env, "VICTORY_DLSS_MODE").as_deref(),
                wanted,
                "{mode:?}"
            );
        }
        let env =
            plan_of(&|s: &mut Settings| s.options.features.lighting = Some(Lighting::Builder));
        assert_eq!(value(&env, "VICTORY_BVH_BUILDER").as_deref(), Some("1"));
        assert_eq!(value(&env, "VICTORY_RT_CORES"), None);
        assert_eq!(value(&env, "VICTORY_AMBIENT").as_deref(), Some("0.8"));
        // A user override still sets what the RT cores leave out of the profile.
        let env = plan_of(&|s: &mut Settings| s.overrides = "VICTORY_RT_SHADOW_TRACE=off".to_string());
        assert_eq!(value(&env, "VICTORY_RT_SHADOW_TRACE").as_deref(), Some("off"));
        assert_eq!(value(&plan_of(&|_: &mut Settings| {}), "VICTORY_RT_SHADOW_TRACE"), None);
        let env = plan_of(&|s: &mut Settings| s.options.features.lighting = Some(Lighting::Off));
        assert_eq!(value(&env, "VICTORY_RT_CORES"), None);
        assert_eq!(value(&env, "VICTORY_BVH_BUILDER"), None);
        let env = plan_of(&|s: &mut Settings| {
            s.options.window = WindowMode::Borderless;
            s.options.keyboard = Keyboard::Qwertz;
            s.options.log = LogLevel::Info;
            s.options.auto_a = true;
            s.options.features.overlay = false;
        });
        assert_eq!(
            value(&env, "VICTORY_WINDOW_MODE").as_deref(),
            Some("borderless")
        );
        assert_eq!(value(&env, "VICTORY_KEYBOARD").as_deref(), Some("qwertz"));
        assert_eq!(value(&env, "VICTORY_LOG").as_deref(), Some("info"));
        assert!(value(&env, "VICTORY_KEYS").is_some());
        assert_eq!(value(&env, "VICTORY_PANEL"), None);
    }

    /// A smaller machine (8 GB card, 12 threads, DXR 1.1): smaller reservations and fewer
    /// workers, no ray tracing unless picked, and a card preset still wins over the scaling.
    #[test]
    fn a_smaller_machine_gets_scaled_values() {
        use crate::options::Preset;
        let dir = game_folder();
        let small = Machine {
            screen: Some((1920, 1080)),
            hw: Hardware {
                dxr: Some(true),
                vram_mb: Some(8 * 1024),
                threads: Some(12),
                dlss_card: Some(true),
            },
        };
        let mut settings = Settings {
            game_dir: dir.path().display().to_string(),
            ..Settings::default()
        };
        let plan =
            make_plan_on(&settings, Path::new("repo"), None, &profile(), small).expect("plan");
        let env = sorted_env(&plan);
        for (name, wanted) in [
            ("VICTORY_CARD_BUFFERS_MB", "512"),
            ("VICTORY_CARD_WINDOWS_MB", "256"),
            ("VICTORY_TEXTURE_ROOM_PERCENT", "80"),
            ("VICTORY_THIN_THREADS", "8"),
            ("VICTORY_UNDER_THREADS", "6"),
            ("VICTORY_LAND_THREADS", "4"),
            ("VICTORY_OUTPUT", "1920x1080"),
        ] {
            assert_eq!(value(&env, name).as_deref(), Some(wanted), "{name}");
        }
        assert_eq!(value(&env, "VICTORY_RT_CORES"), None);
        settings.options.preset = Preset::LowVram;
        let plan =
            make_plan_on(&settings, Path::new("repo"), None, &profile(), small).expect("plan");
        let env = sorted_env(&plan);
        assert_eq!(value(&env, "VICTORY_CARD_WINDOWS_MB").as_deref(), Some("0"));
    }

    #[test]
    fn zero_jobs_means_every_core() {
        let settings = Settings {
            jobs: 0,
            ..Settings::default()
        };
        assert_eq!(settings.jobs_limit(), None);
    }

    #[test]
    fn overrides_from_the_panel_reach_the_plan() {
        let dir = game_folder();
        let settings = Settings {
            game_dir: dir.path().display().to_string(),
            overrides: "VICTORY_SHADER_OPT=12".to_string(),
            ..Settings::default()
        };
        let plan = make_plan(&settings, Path::new("repo"), None, &profile()).expect("plan");
        let value = plan
            .env
            .iter()
            .find(|(k, _)| k == "VICTORY_SHADER_OPT")
            .map(|(_, v)| v.clone());
        assert_eq!(value.as_deref(), Some(std::ffi::OsStr::new("12")));
    }

    #[test]
    fn a_bad_override_refuses_the_plan() {
        let dir = game_folder();
        let settings = Settings {
            game_dir: dir.path().display().to_string(),
            overrides: "NOT_A_VICTORY_KEY=1".to_string(),
            ..Settings::default()
        };
        assert!(matches!(
            make_plan(&settings, Path::new("repo"), None, &profile()),
            Err(SessionError::Env(EnvError::Key(1, _)))
        ));
    }

    #[test]
    fn plan_with_prebuilt_victory_exe_computes_warm_state_without_repo() {
        let dir = game_folder();
        std::fs::write(dir.path().join("shaders.rpf"), b"rpf").expect("write");
        let prebuilt_dir = tempfile::tempdir().expect("tempdir");
        let exe = prebuilt_dir.path().join("victory.exe");
        std::fs::write(&exe, b"MZ").expect("write");
        let settings = Settings {
            game_dir: dir.path().display().to_string(),
            ..Settings::default()
        };
        let plan = make_plan(&settings, Path::new(""), Some(&exe), &profile()).expect("plan");
        assert_eq!(plan.victory_exe.as_deref(), Some(exe.as_path()));
        assert!(
            plan.warm.is_some(),
            "warm check should fingerprint the prebuilt victory.exe"
        );
    }

    #[test]
    fn guard_refuses_a_running_game_unless_skipped() {
        let running = Fake(Ok(vec!["victory.exe".to_string()]));
        assert!(guard(&Settings::default(), &running).is_err());
        let skip = Settings {
            skip_process_check: true,
            ..Settings::default()
        };
        assert!(guard(&skip, &running).is_ok());
    }

    #[test]
    fn guard_refuses_when_the_list_cannot_be_read() {
        let broken = Fake(Err(io::Error::other("no tasklist")));
        assert!(matches!(
            guard(&Settings::default(), &broken),
            Err(GuardError::Unknown(_))
        ));
    }
}
