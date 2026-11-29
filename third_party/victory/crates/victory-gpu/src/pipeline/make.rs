//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and
//! the title's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! The default budget is half a second per title frame. A pass the title
//! runs only once and whose pipeline takes longer is lost. Passes over the
//! screen (no vertex input, no depth) have workers and a longer budget of
//! their own ([`screen_budget`]): the title fills its lighting tables with
//! such draws once, at the world's first frame, and behind a world's worth of
//! pipelines they were dropped; that run had no lamps and no diffuse light to
//! its end (run textures-d2, the first after a new translation; Belobug
//! 18e57db8 found the same).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    /// Taken by a worker from [`Queue::slow`].
    was_slow: AtomicBool,
    /// Taken by a worker while a draw had asked for it (a draw waits for it).
    was_asked: AtomicBool,
    /// A first use waited its whole budget and the pipeline was still not made: later frames do
    /// not wait for it again (`VICTORY_WAIT_ONCE`, on by default; not for passes over the screen).
    missed_wait: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw or dispatch has requested it yet.
    key: String,
    used: AtomicBool,
    /// A pass over the screen ([`GraphicsState::screen_pass`]) or a confirmed
    /// opening-scene / bake producer that must never sit behind cold RT shaders.
    screen: bool,
    /// Confirmed first-scene / bake producer prepared early even on a cold cache.
    scene_input: bool,
    /// Why this pipeline is intentionally skipped (e.g. RT resolve without BVH).
    left_out: Option<&'static str>,
    /// Bound as any other and its writes declared, but its dispatches run no
    /// groups ([`idle`]).
    idle: bool,
}

fn named(shaders: &[Arc<Shader>], name: &[u8]) -> bool {
    shaders
        .iter()
        .any(|s| s.stage == "compute" && s.container.windows(name.len()).any(|w| w == name))
}

/// A pipeline that is never made, and why: the ray-tracing resolve programs
/// without the builder (`VICTORY_RT_RESOLVE=0`: some 1,000 of them shade no
/// hits then and fill a cold queue) and the ray activation program
/// (`VICTORY_ACTIVATE_RAYS=0`). From codec-d/cool_fox, where both are left
/// out by default; here only when asked.
fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    static SKIP_RT_RESOLVE: OnceLock<bool> = OnceLock::new();
    let skip_rt = *SKIP_RT_RESOLVE.get_or_init(|| {
        std::env::var_os("VICTORY_BVH_BUILDER").is_none_or(|v| v != "1")
            && std::env::var_os("VICTORY_RT_RESOLVE").is_some_and(|v| v == "0")
    });
    if skip_rt && named(shaders, b"CS_RaytracingResolve") {
        return Some("shades ray-tracing hits without BVH, left out");
    }
    static SKIP_ACTIVATE_RAYS: OnceLock<bool> = OnceLock::new();
    let skip_activate =
        *SKIP_ACTIVATE_RAYS.get_or_init(|| std::env::var_os("VICTORY_ACTIVATE_RAYS").is_some_and(|v| v == "0"));
    if skip_activate && named(shaders, b"CS_ScreenProbes_ActivateRays") {
        return Some("ray activation shader without BVH, left out");
    }
    // The title's ray-traced sun shadows trace tiles of the picture: the mixed
    // tiles along shadow edges (`CS_RaytraceShadows_Mixed`), distant shadows
    // (`CS_RTDistantShadowTrace*`) and far tiles (`CS_RTShadowTrace*`). Without
    // the builder the rays find nothing and every traced tile comes out lit
    // (blocks of light along shadow edges, run f2). `VICTORY_RT_SHADOW_TRACE=0`:
    // left out then, so the shadow maps' mask stands.
    // In the open world the tiles are traced by `CS_TraceShadowRays_Checkerboard`
    // (the checkerboard form of the same pass), which the three names above do
    // not match: with the switch at 0 a shaded railing still had a lit patch
    // with a stair-step edge of whole tiles, standing still and worse while the
    // camera turns (run ta1, frame recorded at 72 s; ta0 at 80.5 s); the same
    // boxes on a shirt in the first scene's diner.
    // It is left out only with `VICTORY_SHADOW_CHECKERBOARD=0` as well: left
    // out, the open world stutters while walking. Walks of 2026-11-28 with it
    // left out: frames of 150 ms or more 116, 82, 92, 65, 29, 40 (runs ig1w,
    // ig1n, ig2w, bs1, bs3, ml1; the longest 0.6-1.1 s, in the walk's first
    // 40 s); with it run: 0 and 0 (bs2, ml2), as the line before it (0-18).
    // The title's own mapping calls (`XMemMapPhysicalPages`) are as many
    // either way but take longer and hold title memory's mapping lock longer
    // with it left out; why is not known yet. By default it is idle instead
    // ([`idle`]).
    if skip_shadow()
        && (named(shaders, b"CS_RTShadowTrace")
            || named(shaders, b"CS_RaytraceShadows_")
            || checkerboard() == Checkerboard::Out && named(shaders, b"CS_TraceShadowRays")
            || named(shaders, b"CS_RTDistantShadowTrace"))
    {
        return Some("ray-traced sun shadow trace without BVH, left out");
    }
    None
}

/// `VICTORY_RT_SHADOW_TRACE=0` without the structure builder and without the
/// RT cores tracing: the sun shadow traces find nothing to hit
/// ([`left_out`]). With the RT cores they find what they hit, so they run
/// whatever the switch says (settings made before kept it at 0, and the
/// title's ray-traced sun shadows were left out with working rays).
fn skip_shadow() -> bool {
    static SKIP: OnceLock<bool> = OnceLock::new();
    *SKIP.get_or_init(|| {
        std::env::var_os("VICTORY_BVH_BUILDER").is_none_or(|v| v != "1")
            && std::env::var_os("VICTORY_RT_SHADOW_TRACE").is_some_and(|v| v == "0" || v == "off")
    }) && (!victory_shader::emit::ray_query_switches()
        || std::env::var_os("VICTORY_RT_SHADOW_TRACE").is_some_and(|v| v == "off"))
}

/// What becomes of `CS_TraceShadowRays_Checkerboard` with [`skip_shadow`]
/// (`VICTORY_SHADOW_CHECKERBOARD`): `0` left out, `1` run (its rays find
/// nothing and its tiles come out lit), anything else idle.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Checkerboard {
    Out,
    Run,
    Idle,
}

fn checkerboard() -> Checkerboard {
    static MODE: OnceLock<Checkerboard> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_SHADOW_CHECKERBOARD").as_deref() {
        Ok("0") => Checkerboard::Out,
        Ok("1") => Checkerboard::Run,
        _ => Checkerboard::Idle,
    })
}

/// A pipeline made, bound and declared as any other, whose dispatches run no
/// groups: the checkerboard sun shadow trace without the structure builder
/// (`VICTORY_SHADOW_CHECKERBOARD` unset). Its program writes what its rays
/// found over the shadow mask the shadow maps made; without a structure they
/// find nothing, and those tiles came out lit (whole-tile steps along shadow
/// edges: a shirt in the first scene's diner, a railing on the docks). Not
/// run, the mask stands as the shadow maps made it. Left out instead (`0`),
/// the dispatch and all that goes with it was dropped: what it writes was not
/// declared, nor brought back to title memory, and the open world stuttered
/// ([`left_out`]).
///
/// Also the title's denoisers of its ray-traced light, for DLSS ray
/// reconstruction to see the frame without them
/// (`VICTORY_DLSS_RR_SKIP_DENOISE`, off by default:
/// `crate::dlss::rr::skips_denoiser`).
fn idle(shaders: &[Arc<Shader>]) -> bool {
    skip_shadow() && checkerboard() == Checkerboard::Idle && named(shaders, b"CS_TraceShadowRays")
        || shaders
            .iter()
            .any(|s| s.stage == "compute" && crate::dlss::rr::skips_denoiser(&s.container))
}

/// Whether `p`'s dispatches run no groups ([`idle`]).
pub(crate) fn is_idle(p: &Pending) -> bool {
    p.idle
}

/// Whether the first scene's known producers ([`scene_input`]) are made at
/// once at creation, ahead of the queue, and passes over the screen with a
/// mesh stage are not taken first (`VICTORY_SCENE_INPUTS=1`, from
/// codec-d/cool_fox; off by default).
fn scene_inputs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SCENE_INPUTS").is_some_and(|v| v == "1"))
}

/// Confirmed first-scene producers. Prepare these at creation even on a cold
/// launch so cutscene lighting, tiling, and bakes never miss their first frame.
fn scene_input(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|s| {
        matches!(
            s.hash.as_str(),
            "970c4fbb3b017c0e"
                | "068c90badc86f1fd"
                | "e4a7e088c7780ce8"
                | "ebe4e53f031f5249"
                | "2cc4c197ee29e291"
                | "369cbe906ea72764"
        ) || crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str())
    })
}

/// Compute programs the title dispatches once (when a character is made, say)
/// whose results passes read every frame after: dropped while their pipeline
/// is being made, that result is never made. They are made at the title's
/// creation of the pipeline, and their dispatches wait for them like passes
/// over the screen ([`screen_budget`]).
///
/// - `61e54e90adccaf6a` `ped_standard_head_cs:CS_ComputeBlendshapeMappings`:
///   fills a head's blendshape mapping table (one entry per vertex), which
///   the title clears to all ones; `CS_BlendshapeTranslationsHSSGraphOutputExtract`
///   and `CS_ReconstructBlendshapeNormals` read it every frame. A run with
///   `VICTORY_PIPELINE_WAIT_MS=0` (run.sh's default) had its first dispatch
///   dropped, the table stayed all ones to the end and the faces were
///   deformed (dispatch dump face-dispatch2: the mapping table read at
///   0xf15521920 all ones, the first mapping dispatch that ran 5 s after the
///   first extract, for another head).
const ONE_SHOT: &[&str] = &["61e54e90adccaf6a"];

fn one_shot(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|s| s.stage == "compute" && ONE_SHOT.contains(&s.hash.as_str()))
}

/// Whether `p` is one of the [`ONE_SHOT`] programs.
pub(crate) fn is_one_shot(p: &Pending) -> bool {
    one_shot(&p.shaders)
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
            // Translated in another form than the cache's ([`crate::shader_cache::forced_paired`]).
            if crate::shader_cache::paired_by_hash(&s.hash) {
                key.update(b"+paired");
            }
        }
        key.update(graphics.as_ref().map(|g| g.describe()).unwrap_or_default().as_bytes());
        let scene_input = scene_inputs() && scene_input(&shaders) || one_shot(&shaders);
        let screen = if scene_inputs() {
            (graphics.as_ref().is_some_and(|g| g.screen_pass()) && shaders.iter().all(|s| s.stage != "mesh"))
                || scene_input
        } else {
            graphics.as_ref().is_some_and(|g| g.screen_pass()) || scene_input
        };
        let left_out = left_out(&shaders);
        let idle = left_out.is_none() && idle(&shaders);
        Pending {
            screen,
            scene_input,
            left_out,
            idle,
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            was_asked: AtomicBool::new(false),
            missed_wait: AtomicBool::new(false),
            made: OnceLock::new(),
            key: key.finalize().to_hex()[..32].to_owned(),
            used: AtomicBool::new(false),
        }
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    fn make(&self) {
        self.made.get_or_init(|| {
            let _building = crate::timeline::span("pipeline: build a host pipeline");
            let began = Instant::now();
            let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
            super::library::note_time(&self.key, began.elapsed().as_millis() as u64);
            made
        });
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// The hashes of the shaders `p` is made of.
pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
fn wait_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(500);
        tracing::info!(millis, "host pipeline wait budget per frame");
        Duration::from_millis(millis)
    })
}

/// As [`wait_budget`], for passes over the screen (`VICTORY_SCREEN_WAIT_MS`,
/// 10 s; 0: like the others). Below the title's 30 s watchdog.
fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

/// Whether passes over the screen go before the others.
fn screens_first() -> bool {
    !screen_budget().is_zero()
}

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.left_out.is_some() {
        return None;
    }
    // A still-pending pipeline was requested by the title too. Prewarm it
    // on the next launch, even if this run never got to use it.
    if !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
        super::library::note_used(&p.key);
    }
    if p.made.get().is_none() {
        start(p, REQUESTED);
        wait(p, crate::frame::current());
    }
    p.made.get()?.as_ref()
}

/// Makes `p` on this thread if it is not made yet (waiting for a worker
/// that is making it); whether it has a host pipeline.
pub(crate) fn now(p: &Arc<Pending>) -> bool {
    if p.left_out.is_some() {
        return false;
    }
    p.make();
    p.made.get().is_some_and(|made| made.is_some())
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it),
/// or if it is a confirmed opening-scene / bake producer.
pub(crate) fn early(p: &Arc<Pending>) {
    if p.left_out.is_some() {
        return;
    }
    if !p.shaders.is_empty() && (p.scene_input || super::library::wanted_early(&p.key)) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, if p.scene_input { REQUESTED } else { EARLY });
    }
}

/// Whether the frame's budget is one for all threads together: a thread
/// that waits takes what is left of it and gives back what it did not
/// use. Counted only when a wait had ended, the budget was one per thread:
/// each of the title's five recording threads began its first wait of a
/// frame with nothing counted yet and waited the whole half second, 2.5 s
/// of waiting in every frame in which pipelines were being made (runs
/// 34-49: "2504 ms waiting for pipelines" in each such frame).
/// On by default; `VICTORY_PIPELINE_WAIT_SHARED=0` counts as before.
fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

/// Waits for `p` while frame `frame` has budget left.
/// A pipeline that missed one wait is not waited for again (`VICTORY_WAIT_ONCE=0`: every frame
/// waits, as before). A slow pipeline then costs one frame's budget, not every frame's until done.
fn wait_once() -> bool {
    static ONCE: OnceLock<bool> = OnceLock::new();
    *ONCE.get_or_init(|| std::env::var("VICTORY_WAIT_ONCE").map_or(true, |v| v.trim() != "0"))
}

fn wait(p: &Pending, frame: u64) {
    let screen = p.screen && screens_first();
    if !screen && wait_once() && p.missed_wait.load(Ordering::Relaxed) {
        return;
    }
    let budget = if screen { screen_budget() } else { wait_budget() };
    if budget.is_zero() {
        return;
    }
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now); of the passes over the screen too.
    static SPENT: [Mutex<(u64, Duration)>; 2] = [const { Mutex::new((u64::MAX, Duration::ZERO)) }; 2];
    let spent_of = &SPENT[usize::from(screen)];
    let shared = shared_budget();
    let left = {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        if shared {
            spent.1 += left;
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let waiting = crate::timeline::span("pipeline: first use waits for a host pipeline");
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(held);
    // Only after a real chance (half a frame's budget or more): one that got the end of a budget
    // others spent waits again next frame.
    if !screen && p.made.get().is_none() && left >= budget / 2 {
        p.missed_wait.store(true, Ordering::Relaxed);
    }
    let waited = started.elapsed().min(left);
    waiting.end();
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a pass over the screen was waited for (VICTORY_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            if shared {
                spent.1 = spent.1.saturating_sub(left - waited);
            } else {
                spent.1 += waited;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How many workers may make pipelines at once that are known to take long
/// and that no draw has asked for: a quarter of them. On a fresh cache (a
/// change of the translator or the driver) the early list begins with
/// programs that take tens of seconds each: all 16 workers were in them
/// through the whole of the title's loading, 97 pipelines made in 20 s, and
/// the first minute and a half of the world ran at 0.5 to 1.6 s a frame,
/// dropping up to 2,900 draws a frame (run shaders-1).
/// `VICTORY_PIPELINE_SLOW=0`: in the order the title creates them, as before.
fn slow_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if std::env::var_os("VICTORY_PIPELINE_SLOW").is_some_and(|v| v == "0") {
            usize::MAX
        } else {
            (worker_count() / 4).max(1)
        }
    })
}

struct Queue {
    /// Requested passes over the screen: before all others, and the only ones
    /// [`SCREEN_WORKERS`] take.
    screen: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    /// Those of the early ones known to take long, and how many of them are
    /// being made ([`slow_limit`]).
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    requested: VecDeque<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            screen: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            requested: VecDeque::new(),
        }
    }

    /// Queues an unrequested pipeline or promotes one queued at creation.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_as(p, priority, slow_limit() != usize::MAX && super::library::slow(&p.key))
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED && p.screen && screens_first() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if slow {
            self.slow.push_back(p.clone());
        } else {
            self.early.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self, screens_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        // An early entry can have been promoted and claimed already.
        let unclaimed = |list: &mut VecDeque<Arc<Pending>>| {
            std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == EARLY)
        };
        let mut p = self.screen.pop_front();
        if p.is_none() && !screens_only {
            p = self.requested.pop_front().or_else(|| unclaimed(&mut self.early));
            if p.is_none() && self.slow_now < slow_limit {
                p = unclaimed(&mut self.slow);
                if let Some(p) = &p {
                    p.was_slow.store(true, Ordering::Relaxed);
                    self.slow_now += 1;
                }
            }
        }
        let p = p?;
        let was = p.queue_state.swap(MAKING, Ordering::Relaxed);
        p.was_asked.store(was == REQUESTED, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Start or promote work for a draw without waiting behind the entire early
/// list. Queue changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        // (One woken could be a worker that takes passes over the screen
        // alone: it would leave the pipeline to nobody.)
        AVAILABLE.notify_all();
    }
}

/// Workers that make passes over the screen alone, besides the others.
const SCREEN_WORKERS: usize = 2;

fn next(screens_only: bool) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop(screens_only, slow_limit()) {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: `asked` (`VICTORY_PIPELINE_WORKERS`, 1 to
/// 64), else a background pool for `physical` cores (`bands::pool_for`; at
/// most 8 where the host's memory is short). A cold cache queues hundreds at
/// once.
fn worker_count_for(asked: Option<usize>, physical: usize, limited_ram: bool) -> usize {
    match asked {
        Some(n) => n.clamp(1, 64),
        None if limited_ram => crate::bands::pool_for(physical).min(8),
        None => crate::bands::pool_for(physical),
    }
}

/// [`worker_count_for`] this host.
fn worker_count() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        worker_count_for(
            std::env::var("VICTORY_PIPELINE_WORKERS").ok().and_then(|v| v.trim().parse().ok()),
            crate::bands::physical_cores(),
            crate::residency::limited_host_ram(),
        )
    })
}

/// A worker's priority: the background band, below every thread of the
/// title, the streaming pager's among them; those of passes over the screen,
/// which a draw waits for up to [`screen_budget`], below normal.
fn worker_priority(screens_only: bool) -> i32 {
    if screens_only { ASKED_PRIORITY } else { crate::bands::BACKGROUND }
}

/// The priority a pipeline a draw waits for is made at: below normal, as
/// the workers of passes over the screen run.
const ASKED_PRIORITY: i32 = windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL;

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count();
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        // (workers at idle priority, below the title's threads; those of
        // passes over the screen below normal)
        tracing::info!(
            workers,
            screens,
            cores = crate::bands::physical_cores(),
            frame_critical = crate::bands::FRAME_CRITICAL,
            priority = worker_priority(false),
            "pipeline workers"
        );
        for i in 0..workers + screens {
            let screens_only = i >= workers;
            let spawned = std::thread::Builder::new()
                .name(format!("victory-pipelines-{i}"))
                .spawn(move || {
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
                        SetThreadPriority(GetCurrentThread(), worker_priority(screens_only));
                    }
                    loop {
                        let p = next(screens_only);
                        {
                            // One a draw asked for is waited for (up to
                            // the budget, by the thread holding the
                            // recording): made at the screen workers'
                            // priority, not below the title's threads.
                            let _asked = p
                                .was_asked
                                .load(Ordering::Relaxed)
                                .then(|| crate::bands::Raised::to(ASKED_PRIORITY));
                            p.make();
                        }
                        if p.was_slow.load(Ordering::Relaxed) {
                            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                            queue.slow_now -= 1;
                            AVAILABLE.notify_all();
                        }
                        // (Saves stay off the workers of passes over the
                        // screen: a draw waits for those.)
                        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                            drained(!screens_only);
                        } else if !screens_only {
                            super::library::save_while_busy();
                        }
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "no pipeline worker");
            } else {
                running = true;
            }
        }
        running
    })
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s) if `save`.
fn drained(save: bool) {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipelines all made"
        );
    }
    if save {
        super::library::save(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The blendshape mapping program is made at creation and waited for
    /// like a pass over the screen, whatever the switches.
    #[test]
    fn one_shot_producers_are_made_at_creation_and_waited_for() {
        let shader = |hash: &str| {
            Arc::new(Shader {
                stage: "compute",
                hash: hash.to_owned(),
                container: Vec::new(),
                #[cfg(windows)]
                ambient: None,
                #[cfg(windows)]
                probe: None,
                #[cfg(windows)]
                gbuffer: false,
                #[cfg(all(windows, feature = "diagnostics"))]
                dump: None,
                #[cfg(windows)]
                translated: OnceLock::new(),
            })
        };
        let mappings = Pending::new(vec![shader("61e54e90adccaf6a")], None);
        assert!(mappings.scene_input && mappings.screen);
        let other = Pending::new(vec![shader("0123456789abcdef")], None);
        assert!(!other.screen);
        let mut mappings = mappings;
        mappings.key = "one-shot-producer-test".to_owned();
        let mappings = Arc::new(mappings);
        early(&mappings);
        assert_ne!(mappings.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
    }

    /// By the physical cores a frame leaves (`bands::pool_for`): on this
    /// machine's 8 cores, 16 logical processors, 5 workers, where two thirds
    /// of the logical processors made 10.
    #[test]
    fn worker_count_follows_the_cores_and_the_switch() {
        assert_eq!(worker_count_for(None, 8, false), 5);
        assert_eq!(worker_count_for(None, 1, false), 2);
        assert_eq!(worker_count_for(None, 12, false), 9);
        assert_eq!(worker_count_for(None, 16, false), 13);
        assert_eq!(worker_count_for(None, 64, false), 16);
        assert_eq!(worker_count_for(Some(0), 24, false), 1);
        assert_eq!(worker_count_for(Some(20), 24, false), 20);
        assert_eq!(worker_count_for(None, 8, true), 5);
        assert_eq!(worker_count_for(None, 16, true), 8);
        assert_eq!(worker_count_for(Some(12), 8, true), 12);
        if std::env::var_os("VICTORY_PIPELINE_WORKERS").is_none() && !crate::residency::limited_host_ram() {
            assert_eq!(worker_count(), crate::bands::pool_for(crate::cores::physical_cores().unwrap()));
        }
    }

    /// The workers run below every thread of the title, but those of passes
    /// over the screen, which a draw waits for.
    #[test]
    fn workers_run_below_the_titles_threads() {
        use windows_sys::Win32::System::Threading::{GetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_IDLE};
        assert!(workers());
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        let want = [(crate::bands::BACKGROUND, worker_count()), (THREAD_PRIORITY_BELOW_NORMAL, screens)];
        let started = Instant::now();
        loop {
            let mut seen = Vec::new();
            // SAFETY (in the closure): an open handle with query rights.
            crate::background::tests::each_thread_named("victory-pipelines-", |_, h| {
                seen.push(unsafe { GetThreadPriority(h) })
            });
            let of = |priority| seen.iter().filter(|&&p| p == priority).count();
            if want.iter().all(|&(priority, n)| of(priority) == n) && seen.len() == worker_count() + screens {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "worker priorities: {seen:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        // The title's idle threads among them.
        assert!(crate::bands::BACKGROUND < crate::bands::title(THREAD_PRIORITY_IDLE));
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pending-pipeline-test".to_owned();
        // Simulate a worker that has taken the job but cannot finish it yet.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        assert!(ready(&p).is_none());
        assert!(p.made.get().is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &earlier));
        assert!(queue.pop(false, 1).is_none());
        // The two a draw asked for are made raised (`Raised`), the early one
        // in the background band.
        let asked = |p: &Pending| p.was_asked.load(Ordering::Relaxed);
        assert_eq!((asked(&requested), asked(&promoted), asked(&earlier)), (true, true, false));
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        // The quick one first, then one long one at a time; one a draw asks
        // for waits for nobody.
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &long));
        assert!(queue.pop(false, 1).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &longer));
        assert!(queue.pop(false, 1).is_none());
    }

    /// Passes over the screen go before all others, and workers of their own
    /// take nothing else.
    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &screen));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &world));
    }
}
