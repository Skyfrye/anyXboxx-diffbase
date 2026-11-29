"""`anyxboxx run` (crates/anyxboxx): builds VIctory, then launches it on the user's own game folder.

It replaced main's tools/lancer_victory.ps1. Its tuned set is the one VIctory's own launcher,
third_party/victory/scripts/play.ps1, plays with (without -Safe, and without its DRED setting, which
stays opt-in): the tests below check that the Rust settings and the environment `anyxboxx run` gives
VIctory are that script's, then the --quality and --override behaviour. The launcher runs against a fake repository and game, with a fake cargo on
the PATH and a fake victory.exe already built; the fake tool logs every call and the VICTORY_*
variables it sees.
"""
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
BINARY = REPO / "target" / "release" / "anyxboxx.exe"
PLAY = REPO / "third_party" / "victory" / "scripts" / "play.ps1"
SETTINGS = REPO / "crates" / "anyxboxx" / "src" / "run" / "settings.rs"
CARGO_FAILURE, VICTORY_EXIT = 101, 7
GAME_DIR = "VICTORY_GAME_DIR=<root>\\game"
BUILD = r"cargo build --release -p victory --manifest-path <root>\depot\third_party\victory\Cargo.toml | "
BUILD_DIAG = (r"cargo build --profile diag -p victory --features diagnostics "
              r"--manifest-path <root>\depot\third_party\victory\Cargo.toml | ")
GAME = r"victory run <root>\game\game_scarlett_master.exe --execute | "
GAME_DIAG = r"victory run <root>\game\game_scarlett_master.exe --execute | "
GAME_ARCHIVES = r"<root>\game\A.rpf <root>\game\b.rpf"
WARM_ARCHIVES = (r"victory shaders <root>\game\A.rpf <root>\game\b.rpf | ")
WARM_PRECOMPILE = (r"victory shaders <root>\game\shaders.rpf <root>\game\game_scarlett_master.exe "
                   r"<root>\game\XboxBvhBuilder.dll <root>\game\amd_fidelityfx_upscaler_xbox.dll | ")


# ---- VIctory's play.ps1 and the Rust settings ----------------------------------------------

# play.ps1's own setting that `anyxboxx run` leaves to --dred (DRED is opt-in).
OPT_IN = ("VICTORY_D3D12_DRED",)


def play_settings():
    """play.ps1's settings without -Safe, in its order: the `$settings = @{...}` table, then the
    `else` branch of `if ($Safe)`."""
    text = PLAY.read_text(encoding="utf-8")
    table = text[text.index("$settings = @{"):]
    table = table[:table.index("\n}")]
    fast = text[text.index("} else {"):]
    fast = fast[:fast.index("\n}")]
    pairs = re.findall(r"(VICTORY_[A-Z0-9_]+)\s*=\s*'([^']*)'", table)
    pairs += re.findall(r"\$settings\.(VICTORY_[A-Z0-9_]+)\s*=\s*'([^']*)'", fast)
    return [(k, v) for k, v in pairs if k not in OPT_IN]


def rust_table(name):
    text = SETTINGS.read_text(encoding="utf-8")
    start = text.index(f"pub const {name}:")
    body = text[start:text.index("];", start)]
    return re.findall(r'\("((?:VICTORY|VKD3D)_[A-Z0-9_]+)", "([^"]*)"\)', body)


def test_the_rust_tuned_table_is_play_ps1s_set():
    assert rust_table("TUNED") == play_settings()
    assert len(play_settings()) == 16


def test_the_linux_table_is_the_tuned_set_then_the_linux_additions():
    extra = rust_table("LINUX_AMD_EXTRA")
    assert rust_table("LINUX_AMD") == play_settings() + extra
    assert dict(extra) == {"VICTORY_FETCH_CHECK": "1", "VICTORY_PIPELINE_WAIT_MS": "0",
                           "VICTORY_PORT_CONSTANTS": "1", "VKD3D_CONFIG": "descriptor_heap"}


def test_the_diffbase_table_is_the_tuned_set_without_card_awake_then_its_additions():
    extra = rust_table("DIFFBASE_EXTRA")
    tuned = [(k, v) for k, v in play_settings() if k not in ("VICTORY_CARD_AWAKE", "VICTORY_JOIN_PARTS")]
    assert rust_table("DIFFBASE") == tuned + extra
    assert dict(extra) == {
        "VICTORY_PLACED_ORDER": "1", "VICTORY_CARD_RESERVE_BUDGETS": "1", "VICTORY_CARD_BUFFERS_MB": "1536",
        "VICTORY_CARD_WINDOWS_MB": "1024", "VICTORY_CARD_BUFFERS_MIN_KB": "64", "VICTORY_RESIDENCY": "1",
        "VICTORY_BACKGROUND_CORES": "1", "VICTORY_LANE_CORE": "1", "VICTORY_HELPERS_ABOVE": "1",
        "VICTORY_PORT_JOURNAL": "1", "VICTORY_PLACED_SOURCE": "1", "VICTORY_SHARE_PRELUDE": "1", "VICTORY_FIRST_UPLOAD_FRONT": "1", "VICTORY_AMBIENT_SPECULAR": "1.5",
        "VICTORY_JOIN_PARTS": "1", "VICTORY_SLOT_WAIT": "1", "VICTORY_RT_SHADOW_TRACE": "0", "VICTORY_MOVIE_PLANES": "1", "VICTORY_TEXTURE_ROOM_PERCENT": "96", "VICTORY_WIDE_COPY": "1", "VICTORY_THIN_THREADS": "12", "VICTORY_UNDER_THREADS": "8", "VICTORY_LAND_THREADS": "6", "VICTORY_RAM_LINE": "0"}


def test_the_rt_cores_set_is_the_play_sets_ray_tracing():
    # The launcher's default lighting on DXR 1.1 cards, applied over DIFFBASE (2026-11-29 play set,
    # nb3/ports 4f4ceb88): real GI from the closest-hit traces, so no ambient stand-in.
    assert dict(rust_table("RT_CORES")) == {
        "VICTORY_RT_CORES": "1", "VICTORY_RT_CORES_TRACE": "1", "VICTORY_BVH_BUILDER": "0",
        "VICTORY_AMBIENT": "0", "VICTORY_BVH_MISS": "1", "VICTORY_MERGE_SETTLE": "4",
        "VICTORY_RT_CORES_HIT": "1",
        "VICTORY_RT_CORES_HIT_ONLY": "ScreenProbes_TraceRays,IrradianceCache_GatherVBuffer,GatherAlphaVBuffer,Primary_GatherVBuffer",
        "VICTORY_RT_TRACE_MASKS": "1"}
    # The sun shadow traces stay on with the RT cores: the set never turns them off.
    assert "VICTORY_RT_SHADOW_TRACE" not in dict(rust_table("RT_CORES"))


def test_the_quality_set_names_only_switches_of_this_base():
    assert [k for k, _ in rust_table("QUALITY")] == ["VICTORY_CARD_WINDOWS_MB", "VICTORY_CARD_BUFFERS_MB",
                                                      "VICTORY_TEXTURE_STAGE_MB"]


def default_env(extra=()):
    """The environment `anyxboxx run` gives VIctory by default, as the fake tool logs it (sorted)."""
    pairs = [GAME_DIR] + [f"{k}={v}" for k, v in play_settings()] + list(extra)
    return ";".join(sorted(pairs))


# ---- the fake tools ---------------------------------------------------------------------------

# Fake console tool (.NET Framework, compiled by Windows PowerShell), copied as cargo.exe and victory.exe. Its exit
# code comes from FAKE_TOOL_EXIT_<NAME>_<FIRST ARGUMENT>, else FAKE_TOOL_EXIT_<NAME>, else 0.
FAKE_TOOL = r"""
using System; using System.IO; using System.Linq; using System.Collections;
public static class FakeTool {
    public static int Main(string[] args) {
        string name = Path.GetFileNameWithoutExtension(System.Reflection.Assembly.GetEntryAssembly().Location);
        var env = Environment.GetEnvironmentVariables().Cast<DictionaryEntry>()
            .Select(e => (string)e.Key).Where(k => k.StartsWith("VICTORY_")).OrderBy(k => k, StringComparer.Ordinal)
            .Select(k => k + "=" + Environment.GetEnvironmentVariable(k));
        File.AppendAllText(Environment.GetEnvironmentVariable("FAKE_TOOL_LOG"),
                           name + " " + string.Join(" ", args) + " | " + string.Join(";", env) + Environment.NewLine);
        string key = "FAKE_TOOL_EXIT_" + name.ToUpperInvariant();
        string code = Environment.GetEnvironmentVariable(args.Length > 0 ? key + "_" + args[0].ToUpperInvariant() : key)
                      ?? Environment.GetEnvironmentVariable(key);
        return string.IsNullOrEmpty(code) ? 0 : int.Parse(code);
    }
}
"""


@pytest.fixture(scope="module")
def fake_tool(tmp_path_factory):
    if sys.platform != "win32" or not shutil.which("powershell"):
        pytest.skip("the fake tools are .NET programs compiled by Windows PowerShell")
    folder = tmp_path_factory.mktemp("fake-tool")
    source, exe = folder / "FakeTool.cs", folder / "FakeTool.exe"
    source.write_text(FAKE_TOOL, encoding="utf-8")
    subprocess.run(["powershell", "-NoProfile", "-Command",
                    f"Add-Type -Path '{source}' -OutputAssembly '{exe}' -OutputType ConsoleApplication"],
                   check=True, capture_output=True, timeout=120)
    return exe


@pytest.fixture(scope="module")
def binary():
    if not BINARY.is_file():
        if os.environ.get("ANYXBOXX_REQUIRE_RUNTIME") == "1":
            pytest.fail(f"{BINARY} absent: cargo build --release (root workspace).")
        pytest.skip("anyxboxx not built (cargo build --release at the root)")
    return BINARY


def launch(tmp_path, fake_tool, binary, options=(), *, cargo_exit=0, game_exe=True, precompile_inputs=False,
           archives=("A.rpf", "b.rpf")):
    """Runs `anyxboxx run` in a fake repository; returns (process, calls with <root> for tmp_path)."""
    manifest = tmp_path / "depot" / "third_party" / "victory" / "Cargo.toml"
    manifest.parent.mkdir(parents=True)
    manifest.write_text("", encoding="utf-8")
    game = tmp_path / "game"
    game.mkdir()
    if game_exe:
        (game / "game_scarlett_master.exe").write_bytes(b"")
    for name in archives:
        (game / name).write_bytes(b"")
    if precompile_inputs:
        for name in ("shaders.rpf", "XboxBvhBuilder.dll", "amd_fidelityfx_upscaler_xbox.dll"):
            (game / name).write_bytes(b"")
    for folder in ("target/release", "target/diag"):
        (tmp_path / folder).mkdir(parents=True)
        shutil.copy(fake_tool, tmp_path / folder / "victory.exe")
    (tmp_path / "tools").mkdir()
    shutil.copy(fake_tool, tmp_path / "tools" / "cargo.exe")
    (tmp_path / "xg_xs.dll").write_bytes(b"")
    (tmp_path / "prebuilt").mkdir()
    shutil.copy(fake_tool, tmp_path / "prebuilt" / "prebuilt.exe")
    log = tmp_path / "calls.log"
    env = {k: v for k, v in os.environ.items() if not k.startswith("VICTORY_")}
    env.update({"PATH": f"{tmp_path / 'tools'}{os.pathsep}{os.environ['PATH']}",
                "CARGO_TARGET_DIR": str(tmp_path / "target"), "FAKE_TOOL_LOG": str(log),
                "FAKE_TOOL_EXIT_CARGO": str(cargo_exit), "FAKE_TOOL_EXIT_VICTORY_RUN": str(VICTORY_EXIT),
                "FAKE_TOOL_EXIT_PREBUILT_RUN": str(VICTORY_EXIT)})
    options = [o.replace("{xg}", str(tmp_path / "xg_xs.dll")).replace("{prebuilt}", str(tmp_path / "prebuilt"))
               for o in options]
    command = [str(binary), "run", "--repo", str(tmp_path / "depot"), "--game-dir", str(game), *options]
    done = subprocess.run(command, env=env, capture_output=True, text=True, timeout=120)
    calls = log.read_text(encoding="utf-8").splitlines() if log.is_file() else []
    return done, [call.replace(str(tmp_path), "<root>") for call in calls]


# ---- launches ---------------------------------------------------------------------------------

def test_default_launch_is_the_release_build_then_the_game_with_the_golden_environment(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary)
    assert calls == [BUILD, GAME + default_env()], done.stderr
    assert done.returncode == VICTORY_EXIT


def test_the_default_environment_equals_the_scripts_default(tmp_path, fake_tool, binary):
    # The game folder, then play.ps1's set.
    done, calls = launch(tmp_path, fake_tool, binary)
    logged = calls[1].split(" | ", 1)[1].split(";")
    expected = ["VICTORY_GAME_DIR=<root>\\game"] + [f"{k}={v}" for k, v in play_settings()]
    assert sorted(logged) == sorted(expected), done.stderr


def test_quality_applies_the_quality_set_after_the_tuned_set(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--quality"])
    logged = calls[1].split(" | ", 1)[1].split(";")
    for k, v in rust_table("QUALITY"):
        assert f"{k}={v}" in logged, (k, done.stderr)
    # The tuned value of a key Quality does not replace is still there.
    assert "VICTORY_RELAY=2" in logged, done.stderr


def test_override_wins_over_quality_and_the_tuned_set(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--quality", "--override", "VICTORY_RELAY=0"])
    logged = calls[1].split(" | ", 1)[1].split(";")
    assert "VICTORY_RELAY=0" in logged and "VICTORY_RELAY=2" not in logged, done.stderr


def test_auto_a_is_a_key_script_when_asked(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--auto-a"])
    keys = next(v for v in calls[1].split(" | ", 1)[1].split(";") if v.startswith("VICTORY_KEYS="))
    assert keys.startswith("VICTORY_KEYS=4:Enter,8:Enter,") and keys.endswith(",148:Enter"), done.stderr


def test_opt_in_switches_and_no_tuned_settings(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary,
                         ["--no-tuned-settings", "--dred", "--batch-card-rehash", "--skip-pipelines", "5"])
    expected = (GAME_DIR, "VICTORY_CARD_REHASH_RUNS=1", "VICTORY_D3D12_DRED=1", "VICTORY_SKIP_PIPELINES=5")
    assert calls == [BUILD_DIAG, GAME + ";".join(sorted(expected))], done.stderr


def test_diag_builds_the_diagnostics_profile(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--diag", "--no-tuned-settings"])
    assert calls[0] == BUILD_DIAG, done.stderr


def test_the_xg_library_option_is_gone(tmp_path, fake_tool, binary):
    # Nothing in this VIctory base reads VICTORY_XG_DLL: the option is refused, nothing runs.
    done, calls = launch(tmp_path, fake_tool, binary, ["--xg-dll", "{xg}"])
    assert calls == [] and done.returncode != 0


def test_warm_runs_the_game_archives_only_before_the_game(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--warm"])
    assert calls == [BUILD, WARM_ARCHIVES + default_env(), GAME + default_env()], done.stderr


def test_warm_needs_an_archive(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--warm"], archives=())
    assert calls == [BUILD] and done.returncode == 1
    assert "no .rpf archive" in done.stderr


def test_precompile_warms_the_shader_archive_and_binaries_with_the_game_environment(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--no-tuned-settings", "--precompile"],
                         precompile_inputs=True)
    env = GAME_DIR
    assert calls == [BUILD, WARM_PRECOMPILE + env, GAME + env], done.stderr
    assert done.returncode == VICTORY_EXIT


def test_precompile_needs_the_shader_archive(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--precompile"])
    assert calls == [BUILD] and done.returncode == 1
    assert "shaders.rpf" in done.stderr


def test_a_failed_build_stops_the_launch(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, cargo_exit=CARGO_FAILURE)
    assert calls == [BUILD] and done.returncode == 1
    assert f"cargo build failed (exit code {CARGO_FAILURE})" in done.stderr


def test_a_missing_game_stops_before_building(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, game_exe=False)
    assert calls == [] and done.returncode == 1
    assert "game_scarlett_master.exe not found" in done.stderr


def test_powershell_option_names_still_work(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--NoTunedSettings", "--Dred"])
    expected = (GAME_DIR, "VICTORY_D3D12_DRED=1")
    assert calls == [BUILD_DIAG, GAME + ";".join(sorted(expected))], done.stderr


# Linux (Proton): there is no cargo inside Proton, so VIctory is cross-built on the Linux side and
# `--victory-exe` runs that build as is. The fake build is named prebuilt.exe, so its calls log as
# `prebuilt`, apart from the repository's victory.exe; `cargo.exe` stays on the PATH, so any build
# call would be logged too.
PREBUILT_GAME = GAME.replace("victory run", "prebuilt run", 1)


def test_a_prebuilt_victory_is_run_without_building(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--victory-exe", r"{prebuilt}\prebuilt.exe"])
    assert calls == [PREBUILT_GAME + default_env()], done.stderr
    assert done.returncode == VICTORY_EXIT


def test_a_missing_prebuilt_victory_stops_before_anything_runs(tmp_path, fake_tool, binary):
    done, calls = launch(tmp_path, fake_tool, binary, ["--victory-exe", r"{prebuilt}\missing.exe"])
    assert calls == [] and done.returncode == 1
    assert "victory.exe not found" in done.stderr
