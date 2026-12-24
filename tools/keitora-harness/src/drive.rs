//! Scripted runs of the focus view, for a `--features perf` build:
//!
//! - **`perf typing`**: the spike's typing workload in the shown pane, with the
//!   rail live next to it. Each key goes in through the pane's text path, released
//!   by the high-resolution injector thread (or GPUI timers), and is timed hop by hop
//!   to its paint. The results file has the spike's shape and is scrubbed.
//! - **`smoke`**: two lanes are opened, typed into, pasted into and scrolled, then
//!   the app closes its panes. The first lane also drag-selects, searches its history,
//!   checks which modes and OSC 8 links survive the byte stream, and hovers a link
//!   ([`select_search`]).
//!
//! Both run on the mock terminals: scripted content, no server.
//!
//! `--load-panes` keeps hidden panes redrawing like TUIs
//! ([`crate::mock_load`]), and `--screen dense|dense-stream` fills the typed pane under its
//! prompt (and keeps repainting its bottom rows), optionally with the pointer parked over
//! it (`--pointer-over-pane`), so the hover's link rescan runs on every frame.
//!
//! `--load-label` only names, in the report's `env.load_profile`, the load a runner keeps
//! beside the run.
//!
//! Every wait is woken by what it waits for ([`Wake`]: the shell's notifies and any
//! pane's changes, shown or hidden) and bounded by a timeout on the executor's clock;
//! the only fixed sleeps are where idling is the point (the pause after Ctrl+C, and
//! the GPUI injector's key spacing).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{AnyWindowHandle, App, AppContext, AsyncApp, Entity};
use keitora_probe::inject::{self, Injected};
use keitora_probe::round_ms;
use keitora_probe::scrub::{identity, write_public_json, Scrubber};
use keitora_probe::typing::{
    latency_result, pooled, typing_keys, Results, RunResult, TypingRun, DROP_TIMEOUT,
};
use keitora_probe::PERF_DIR;
use keitora_term::wheel::ScrollDirection;
use keitora_terminal::source::{gate_cmd, gate_marker};
use serde_json::{json, Value};

use crate::cli::{value_name, InjectorChoice, ScreenChoice};
use crate::mock_load::{dense_fill, Kind, MockLoad, PROMPT_ROWS};
use crate::perf::{reset_counters, Since};
use crate::stats::ms;
use keitora_app::boot::{Scenario, ScenarioCtx};
use keitora_app::harness::focus::pane::{PaneObserver, TerminalPane};
use keitora_app::harness::focus::probe::{
    at_prompt, has_row, open_load_panes, ready_pane, shows, typing_start, wait_for, TypingProbe,
    Wake, START_TIMEOUT,
};
use keitora_app::harness::focus::FocusShell;

mod select_search;

/// The spike's seed, so the keys typed are the same ones.
pub const SEED: u64 = 0x006b_6569_746f_7261;
/// A key every 50 ms with the GPUI injector.
const KEY_INTERVAL: Duration = Duration::from_millis(50);
/// Every echoed key must be painted within this, or the repeat is flagged.
const PAINT_TIMEOUT: Duration = Duration::from_secs(1);
/// How long a `cls` may take to bring the prompt back to the top row.
const GATE_TIMEOUT: Duration = Duration::from_secs(10);
/// The pause after Ctrl+C, before the screen is cleared.
const SETTLE: Duration = Duration::from_millis(300);
/// The ready gates between repeats use markers from here up (the source's own
/// creation gates count from 1).
const GATE_BASE: u32 = 9_000;
/// Set when a drive fails; the process exits non-zero.
static FAILED: AtomicBool = AtomicBool::new(false);

pub fn failed() -> bool {
    FAILED.load(Ordering::SeqCst)
}

/// How a drive runs.
#[derive(Clone, Debug)]
pub struct DriveOptions {
    pub keys: usize,
    pub runs: u32,
    pub injector: InjectorChoice,
    pub out: Option<PathBuf>,
    /// Extra panes printing while the typing run types.
    pub load_panes: usize,
    /// What the typed pane shows while keys are typed.
    pub screen: ScreenChoice,
    /// Park the pointer over the dense screen before the first key.
    pub pointer_over_pane: bool,
    /// The Demo world's scenario, for the report's `env`.
    pub scenario: String,
    /// The load a runner keeps beside the run, for the report's `env.load_profile`.
    pub load_label: Option<String>,
}

/// The terminals every drive runs on, as its reports name them.
const TERMINALS: &str = "mock";

/// A scripted run of the focus view as a [`Scenario`]: `perf typing` (`typing`) or the
/// smoke, on the mock terminals.
#[derive(Clone, Debug)]
pub struct DriveRun {
    pub typing: bool,
    pub opts: DriveOptions,
}

impl Scenario for DriveRun {
    fn unthrottled(&self) -> bool {
        true
    }

    fn init(&self, cx: &mut App) {
        crate::platform_frames::record(cx);
    }

    fn start(&self, ctx: ScenarioCtx, cx: &mut App) {
        let Some(shell) = ctx.shell else { return };
        if self.typing {
            start_typing(ctx.window, shell, self.opts.clone(), cx);
        } else {
            start_smoke(ctx.window, shell, self.opts.clone(), cx);
        }
    }

    fn exit_code(&self) -> i32 {
        i32::from(failed())
    }
}

async fn sleep(cx: &AsyncApp, d: Duration) {
    cx.background_executor().timer(d).await;
}

/// Why the typing run has no pane to type into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoPane {
    /// The stage is in its error state.
    StageError(String),
    /// Opening the load panes failed (and said why already).
    LoadFailed,
    /// The shown pane never reached a bare prompt in time.
    NoPrompt,
}

/// The note a missing pane adds to the run, if it has one of its own.
pub fn no_pane_note(why: &NoPane) -> Option<String> {
    match why {
        NoPane::StageError(e) => Some(format!("the stage is in its error state: {e}")),
        NoPane::LoadFailed => None,
        NoPane::NoPrompt => Some("the shown pane never reached a bare prompt".into()),
    }
}

/// The root a report's paths are scrubbed under: the perf runs' temp folder.
fn run_root() -> PathBuf {
    std::env::temp_dir().join(PERF_DIR)
}

/// Scrubs the run root, the username and the machine name.
fn report_scrubber() -> Scrubber {
    let (user, host) = identity();
    Scrubber::new(&run_root(), &user, &host)
}

/// Write a report: scrubbed of the run root, the username and the machine name.
/// Its `env` gets the GPUI platform's patches and vsync mode, and it gets the counters
/// (zeroed at `since`), the process metrics and the memory source.
fn write_report(opts: &DriveOptions, value: &Value, since: Since) {
    let value = &{
        let mut v = value.clone();
        crate::platform_frames::add_env(&mut v);
        crate::perf::add_probe_objects(&mut v, since, None);
        v
    };
    let path = opts.out.as_ref();
    let scrubber = report_scrubber();
    match keitora_probe::scrub::scrubbed_pretty(value, &scrubber) {
        Ok(text) => println!("{text}"),
        Err(e) => eprintln!("keitora-harness: could not render the report: {e}"),
    }
    if let Some(path) = path {
        if let Err(e) = write_public_json(path, value, &scrubber) {
            eprintln!("keitora-harness: could not write the report: {e}");
        }
    }
}

/// Close the panes (the source with them) and quit.
fn finish(shell: &Entity<FocusShell>, cx: &mut AsyncApp) {
    shell.update(cx, |s, cx| s.shutdown(cx));
    cx.update(|cx| cx.quit());
}

// ── The mock's load, dense screens and pointer ───────────────────────────────

/// How long the dense fill may take to reach the typed pane's model.
const FILL_TIMEOUT: Duration = Duration::from_secs(5);

/// A registry counter's value now (0 in a build without the registry).
fn counter(name: &str) -> u64 {
    keitora_app::harness::counters::snapshot()
        .counter(name)
        .unwrap_or(0)
}

/// Where `--pointer-over-pane` parks the pointer, as a `(col, row)` cell of a
/// `cols` x `rows` pane: the centre of the dense fill, or nowhere without the flag (then
/// no pointer is over the pane and the hover's link rescan never runs).
pub fn pointer_target(pointer_over_pane: bool, cols: u16, rows: u16) -> Option<(usize, usize)> {
    pointer_over_pane.then(|| {
        let top = usize::from(PROMPT_ROWS.min(rows));
        (usize::from(cols) / 2, (top + usize::from(rows)) / 2)
    })
}

/// What a typing run measured beside the keys, summed over its repeats, for the pooled
/// row's `values`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ExtraValues {
    /// Load panes opened, and the mock frames they were pushed.
    pub load_panes: usize,
    pub load_frames: u64,
    /// The typed pane's grid.
    pub grid: Option<(u16, u16)>,
    /// Keys typed, and the grid rows rebuilt meanwhile.
    pub keys: u64,
    pub rows_rebuilt: u64,
    /// Whether the pointer was parked over the pane, the link rows rescanned meanwhile and
    /// the seconds they were counted over.
    pub pointer_over_pane: bool,
    pub link_row_scans: u64,
    pub seconds: f64,
}

impl ExtraValues {
    /// The pooled row's values: `load_panes`, `load_frames`, `grid_cols`, `grid_rows`,
    /// `rows_rebuilt_per_key`, `link_row_scans_per_s` and `pointer_over_pane`.
    pub fn values(&self) -> BTreeMap<String, f64> {
        let mut v = BTreeMap::new();
        v.insert("load_panes".into(), self.load_panes as f64);
        v.insert("load_frames".into(), self.load_frames as f64);
        if let Some((cols, rows)) = self.grid {
            v.insert("grid_cols".into(), f64::from(cols));
            v.insert("grid_rows".into(), f64::from(rows));
        }
        if self.keys > 0 {
            let per_key = self.rows_rebuilt as f64 / self.keys as f64;
            v.insert("rows_rebuilt_per_key".into(), round_ms(per_key, 2));
        }
        let per_s = if self.seconds > 0.0 {
            self.link_row_scans as f64 / self.seconds
        } else {
            0.0
        };
        v.insert("link_row_scans_per_s".into(), round_ms(per_s, 2));
        v.insert(
            "pointer_over_pane".into(),
            if self.pointer_over_pane { 1.0 } else { 0.0 },
        );
        v
    }
}

/// Fill the typed pane under its prompt rows and wait for the fill to reach its model.
async fn fill_dense(
    mock: &keitora_terminal::source::mock::MockSource,
    pane: &Entity<TerminalPane>,
    wake: &Wake,
    cx: &mut AsyncApp,
) -> bool {
    let (lane, (cols, rows)) = pane.read_with(cx, |p, _| (p.lane().to_string(), p.model().size()));
    mock.push_bytes(&lane, &dense_fill(cols, rows));
    let last = usize::from(rows.saturating_sub(1));
    wait_for(cx, wake, FILL_TIMEOUT, |cx| {
        pane.read_with(cx, |p, _| p.model().row_text(last).starts_with('r')) && at_prompt(pane, cx)
    })
    .await
}

/// Park the pointer over the pane's cell `(col, row)`: one window mouse move, as a real
/// pointer resting there sends.
fn park_pointer(
    handle: AnyWindowHandle,
    pane: &Entity<TerminalPane>,
    (col, row): (usize, usize),
    cx: &mut AsyncApp,
) -> bool {
    let Some(at) = pane.read_with(cx, |p, _| p.cell_center(col, row)) else {
        return false;
    };
    cx.update_window(handle, |_, window, cx| {
        window.dispatch_event(crate::scripted::input_move(at, false), cx);
        window.refresh();
    })
    .is_ok()
}

/// The lanes and sizes of `panes`, for the mock's pushing tasks.
pub(crate) fn lane_sizes(
    panes: &[Entity<TerminalPane>],
    cx: &mut AsyncApp,
) -> Vec<(String, (u16, u16))> {
    panes
        .iter()
        .map(|p| p.read_with(cx, |p, _| (p.lane().to_string(), p.model().size())))
        .collect()
}

// ── The typing run ───────────────────────────────────────────────────────────

/// Start `perf typing` on the shown pane.
pub fn start_typing(
    handle: AnyWindowHandle,
    shell: Entity<FocusShell>,
    opts: DriveOptions,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let started = Instant::now();
        let mut runs = Vec::new();
        let mut repeats = Vec::new();
        let mut notes = Vec::new();
        let mut since = Since::ProcessStart;
        let keys = typing_keys(SEED, opts.keys);
        let mut grid = String::new();
        let mut extra = ExtraValues::default();
        let wake = Wake::new(&shell, cx);
        let stage_error = shell.read_with(cx, |s, _| s.stage_error().map(str::to_string));
        let load = match (&stage_error, opts.load_panes) {
            (None, n) if n > 0 => match open_load_panes(&shell, n, &wake, cx).await {
                Ok(panes) => Ok(panes),
                Err(e) => {
                    notes.push(e);
                    Err(NoPane::LoadFailed)
                }
            },
            _ => Ok(Vec::new()),
        };
        let pane = match (stage_error, load) {
            (Some(e), _) => Err(NoPane::StageError(e)),
            (None, Err(why)) => Err(why),
            (None, Ok(load)) => ready_pane(&shell, &wake, cx, START_TIMEOUT)
                .await
                .map(|pane| (pane, load))
                .ok_or(NoPane::NoPrompt),
        };
        match pane {
            Err(why) => {
                notes.extend(no_pane_note(&why));
                FAILED.store(true, Ordering::SeqCst);
            }
            Ok((pane, load)) => {
                let (cols, rows) = pane.read_with(cx, |p, _| p.model().size());
                grid = format!("{cols}x{rows}");
                extra.grid = Some((cols, rows));
                extra.load_panes = load.len();
                let mock = shell.read_with(cx, |s, _| s.mock().cloned());
                let mut parked = false;
                for r in 1..=opts.runs {
                    if let Err(screen) = gate(&pane, &wake, cx, GATE_BASE + r).await {
                        notes.push(format!(
                            "repeat {r}: the ready gate never passed; screen tail {screen}"
                        ));
                        repeats.push((true, BTreeMap::new()));
                        continue;
                    }
                    if opts.screen != ScreenChoice::Normal {
                        let filled = match &mock {
                            Some(m) => fill_dense(m, &pane, &wake, cx).await,
                            None => false,
                        };
                        if !filled {
                            notes.push(format!("repeat {r}: the dense fill never showed"));
                            repeats.push((true, BTreeMap::new()));
                            continue;
                        }
                    }
                    // The pointer is parked once, before the first key, and never moves.
                    if let (false, Some(cell)) =
                        (parked, pointer_target(opts.pointer_over_pane, cols, rows))
                    {
                        parked = park_pointer(handle, &pane, cell, cx);
                        extra.pointer_over_pane = parked;
                        if !parked {
                            notes.push("the pointer could not be parked over the pane".into());
                        }
                    }
                    // The load panes redraw like TUIs.
                    let mock_load = match (&mock, load.is_empty()) {
                        (Some(m), false) => {
                            Some(MockLoad::start(m, Kind::Tui, lane_sizes(&load, cx), cx))
                        }
                        _ => None,
                    };
                    let stream = match (&mock, opts.screen) {
                        (Some(m), ScreenChoice::DenseStream) => Some(MockLoad::start(
                            m,
                            Kind::Stream,
                            lane_sizes(std::slice::from_ref(&pane), cx),
                            cx,
                        )),
                        _ => None,
                    };
                    // The counters cover the typing: from just before the first key of the
                    // first repeat, the pane ready and the load panes up.
                    if since == Since::ProcessStart {
                        since = reset_counters();
                    }
                    let (rebuilt, scans, t0) = (
                        counter("rows_rebuilt"),
                        counter("link_row_scans"),
                        Instant::now(),
                    );
                    let (mut result, samples) =
                        typing_once(&pane, &wake, cx, &opts, r, &keys).await;
                    extra.seconds += t0.elapsed().as_secs_f64();
                    extra.keys += keys.len() as u64;
                    extra.rows_rebuilt += counter("rows_rebuilt").saturating_sub(rebuilt);
                    extra.link_row_scans += counter("link_row_scans").saturating_sub(scans);
                    if let Some(s) = stream {
                        s.stop();
                    }
                    if let Some(l) = mock_load {
                        let frames = l.stop();
                        extra.load_frames += frames;
                        result.values.insert("load_frames".into(), frames as f64);
                    }
                    result.values.insert("load_panes".into(), load.len() as f64);
                    repeats.push((result.flagged.is_some(), samples));
                    runs.push(result);
                }
                pane.update(cx, |p, cx| p.send_bytes(&[3], cx));
            }
        }
        runs.push(pooled("typing", &repeats));
        if let Some(r) = runs.last_mut() {
            r.notes.append(&mut notes);
            r.values.extend(extra.values());
        }
        let env = typing_env(handle, &opts, &grid, &shell, cx).await;
        shell.update(cx, |s, cx| s.shutdown(cx));
        let results = Results {
            app: "keitora-harness".into(),
            host: identity().1,
            run_root: run_root().to_string_lossy().into_owned(),
            processes: vec!["keitora-harness.exe".into()],
            env,
            runs,
        };
        eprintln!(
            "keitora-harness: typing done in {:.1} s",
            started.elapsed().as_secs_f64()
        );
        let mut report = serde_json::to_value(&results).unwrap_or_default();
        with_load_profile(&mut report, opts.load_label.as_deref());
        write_report(&opts, &report, since);
        finish(&shell, cx);
    })
    .detach();
}

/// Record the load a runner kept beside the run (`--load-label`) as the report's
/// `env.load_profile`: the label, or `null` without one.
fn with_load_profile(report: &mut Value, label: Option<&str>) {
    if let Some(env) = report.get_mut("env").and_then(Value::as_object_mut) {
        env.insert("load_profile".into(), json!(label));
    }
}

/// Between repeats, as the spike did: Ctrl+C (through the key path), a pause, then
/// `cls & echo RDY_^n` on a cleared screen, until the marker has printed and the
/// prompt is back. On failure, the screen's last rows and the cursor, for the notes.
async fn gate(
    pane: &Entity<TerminalPane>,
    wake: &Wake,
    cx: &mut AsyncApp,
    n: u32,
) -> Result<(), String> {
    pane.update(cx, |p, cx| p.send_bytes(&[3], cx));
    sleep(cx, SETTLE).await;
    let marker = gate_marker(n);
    pane.update(cx, |p, cx| {
        p.send_text(&format!("cls & {}", gate_cmd(n)), cx)
    });
    let passed = wait_for(cx, wake, GATE_TIMEOUT, |cx| {
        has_row(pane, cx, &marker) && at_prompt(pane, cx)
    })
    .await;
    if passed {
        return Ok(());
    }
    Err(pane.read_with(cx, |p, _| {
        let m = p.model();
        let rows: Vec<String> = (0..usize::from(m.size().1))
            .map(|r| m.row_text(r))
            .filter(|t| !t.trim().is_empty())
            .collect();
        let tail = &rows[rows.len().saturating_sub(4)..];
        format!("{tail:?}, cursor {:?}", m.cursor())
    }))
}

/// One repeat into `pane`: the spike's `typing_once`, on the focus view's pane.
async fn typing_once(
    pane: &Entity<TerminalPane>,
    wake: &Wake,
    cx: &mut AsyncApp,
    opts: &DriveOptions,
    repeat: u32,
    keys: &[char],
) -> (RunResult, BTreeMap<String, Vec<f64>>) {
    let Some(start) = pane.read_with(cx, |p, _| typing_start(p.model())) else {
        let r = latency_result(
            "typing",
            repeat,
            &BTreeMap::new(),
            Some("no bare prompt to type at".into()),
        );
        return (r, BTreeMap::new());
    };
    let probe = Rc::new(TypingProbe::default());
    probe.begin(TypingRun::new(keys, start, DROP_TIMEOUT));
    let hooked: Rc<dyn PaneObserver> = probe.clone();
    pane.update(cx, |p, _| p.observe(hooked.clone()));
    let timer_before = inject::timer_resolution();
    let t0 = Instant::now();
    let mut injector_error = None;
    let release = |cx: &mut AsyncApp, i: usize, k: Option<&Injected>| {
        // One key's pane update on the UI side, where the work for it starts.
        keitora_probe_counters::zone!("keitora.input_handoff");
        if let Some(&ch) = keys.get(i) {
            pane.update(cx, |p, cx| probe.type_key(p, i, ch, k, cx));
        }
    };
    match opts.injector {
        InjectorChoice::Gpui => {
            for i in 0..keys.len() {
                let due = t0 + KEY_INTERVAL * u32::try_from(i).unwrap_or(u32::MAX);
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    sleep(cx, wait).await;
                }
                release(cx, i, None);
            }
        }
        InjectorChoice::Hires => {
            // The thread stamps each key as it wakes; the key then takes the same
            // path into the pane as a GPUI-timer key.
            let due = inject::schedule(SEED.wrapping_add(u64::from(repeat)), keys.len());
            let (tx, rx) = async_channel::unbounded::<Injected>();
            match inject::spawn(due, move |k| tx.send_blocking(k).is_ok()) {
                Ok(handle) => {
                    while let Ok(k) = rx.recv().await {
                        if k.index >= keys.len() {
                            break;
                        }
                        release(cx, k.index, Some(&k));
                    }
                    match handle.join() {
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => injector_error = Some(e),
                        Err(_) => injector_error = Some("injector thread panicked".into()),
                    }
                }
                Err(e) => injector_error = Some(format!("injector thread: {e}")),
            }
        }
    }
    let typed = Instant::now();
    let done = wait_for(cx, wake, DROP_TIMEOUT + Duration::from_millis(500), |_| {
        probe.tick(Instant::now())
    })
    .await;
    // The last echoes still need their paint stamps.
    let painted = wait_for(cx, wake, PAINT_TIMEOUT, |_| probe.all_painted()).await;
    probe.tick(Instant::now());
    pane.update(cx, |p, _| p.unobserve(&hooked));
    let run = probe.take();
    let Some((run, trace)) = run else {
        let r = latency_result(
            "typing",
            repeat,
            &BTreeMap::new(),
            Some("typing state lost".into()),
        );
        return (r, BTreeMap::new());
    };
    let mut samples = run.hops();
    samples.extend(trace.hops(run.records()));
    let dropped = run.dropped();
    let flagged = if let Some(e) = injector_error {
        Some(format!("injector failed: {e}"))
    } else if dropped > 0 {
        Some(format!("{dropped} of {} keys dropped", keys.len()))
    } else if !done {
        Some("timed out waiting for echoes".into())
    } else if !painted {
        Some(format!(
            "echoes not all painted within {} ms",
            PAINT_TIMEOUT.as_millis()
        ))
    } else {
        None
    };
    let unpainted = run
        .records()
        .iter()
        .filter(|k| k.applied.is_some() && k.painted.is_none())
        .count();
    let mut r = latency_result("typing", repeat, &samples, flagged);
    r.values.insert("keys".into(), keys.len() as f64);
    r.values.insert("echoed".into(), run.echoed() as f64);
    r.values.insert("dropped".into(), dropped as f64);
    r.values
        .insert("echoed_not_painted".into(), unpainted as f64);
    r.values
        .insert("typing_ms".into(), ms(typed.saturating_duration_since(t0)));
    r.values.insert("wrap_keys".into(), run.wraps() as f64);
    for (name, res) in [
        ("timer_resolution_ms_before", timer_before),
        ("timer_resolution_ms_after", inject::timer_resolution()),
    ] {
        if let Some((current, _, _)) = res {
            r.values.insert(name.into(), current);
        }
    }
    eprintln!(
        "keitora-harness: typing repeat {repeat}: {} echoed, {dropped} dropped, t0_to_painted p50 {:.1} ms",
        run.echoed(),
        r.hops.get("t0_to_painted").map_or(0.0, |s| s.p50)
    );
    (r, samples)
}

/// The run's environment, as the spike recorded it.
async fn typing_env(
    handle: AnyWindowHandle,
    opts: &DriveOptions,
    grid: &str,
    shell: &Entity<FocusShell>,
    cx: &mut AsyncApp,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert(
        "present".into(),
        shell.read_with(cx, |s, _| s.present_name()).into(),
    );
    let gpu = cx
        .update_window(handle, |_, window, _| window.gpu_specs())
        .ok()
        .flatten();
    if let Some(g) = gpu {
        env.insert("gpu".into(), g.device_name);
        env.insert("gpu_driver".into(), g.driver_name);
        env.insert("gpu_software".into(), g.is_software_emulated.to_string());
    }
    env.insert("load_panes".into(), opts.load_panes.to_string());
    env.insert("scenario".into(), opts.scenario.clone());
    let rail = shell.read_with(cx, |s, _| s.rail().clone());
    let expanded = rail.read_with(cx, |r, cx| {
        r.model()
            .read(cx)
            .store()
            .props()
            .iter()
            .filter(|p| p.expanded)
            .count()
    });
    env.insert("expanded_groups".into(), expanded.to_string());
    env.insert("screen".into(), value_name(opts.screen));
    env.insert("terminals".into(), TERMINALS.into());
    env.insert("injector".into(), value_name(opts.injector));
    if let Some((current, finest, coarsest)) = inject::timer_resolution() {
        env.insert(
            "timer_resolution_ms".into(),
            format!("{current} (finest {finest}, coarsest {coarsest})"),
        );
    }
    env.insert("gpui_kit_version".into(), "0.11.0".into());
    env.insert("alacritty_terminal_version".into(), "0.26.0".into());
    env.insert(
        "profile".into(),
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
        .into(),
    );
    env.insert(
        "inactive_frame_throttle".into(),
        "off (unattended runs)".into(),
    );
    env.insert("view".into(), "focus (rail live, mock ticker)".into());
    let panes = shell.read_with(cx, |s, _| s.lanes().len());
    env.insert("panes".into(), panes.to_string());
    env.insert("keys_per_run".into(), opts.keys.to_string());
    if let Ok(c) = std::thread::available_parallelism() {
        env.insert("logical_cpus".into(), c.to_string());
    }
    env.insert("visible_grid".into(), grid.to_string());
    env
}

// ── The smoke ────────────────────────────────────────────────────────────────

/// One lane's steps: type, paste, print some history, page up (the pill shows),
/// then jump back to live; the first lane then runs [`select_search`].
async fn smoke_lane(
    handle: AnyWindowHandle,
    shell: &Entity<FocusShell>,
    n: usize,
    wake: &Wake,
    cx: &mut AsyncApp,
) -> Value {
    let mut report = smoke_steps(handle, shell, n, wake, cx).await;
    // The first lane also selects, searches, hovers a link and checks the modes.
    if n == 1 && report["ready"] == json!(true) {
        if let Some(pane) = ready_pane(shell, wake, cx, START_TIMEOUT).await {
            report["select_search"] = select_search::run(handle, &pane, wake, cx).await;
        } else {
            report["select_search"] = json!({ "ok": false, "why": "no prompt" });
        }
    }
    report
}

async fn smoke_steps(
    handle: AnyWindowHandle,
    shell: &Entity<FocusShell>,
    n: usize,
    wake: &Wake,
    cx: &mut AsyncApp,
) -> Value {
    let Some(pane) = ready_pane(shell, wake, cx, START_TIMEOUT).await else {
        return json!({ "lane": n, "ready": false });
    };
    let typed_line = format!("smoke typed {n}");
    pane.update(cx, |p, cx| p.send_text(&format!("echo {typed_line}\r"), cx));
    let typed = wait_for(cx, wake, Duration::from_secs(5), |cx| {
        shows(&pane, cx, &typed_line)
    })
    .await;
    let pasted_line = format!("smoke pasted {n}");
    pane.update(cx, |p, cx| {
        p.paste_text(&format!("echo {pasted_line}\nrem second line\n"), cx)
    });
    let pasted = wait_for(cx, wake, Duration::from_secs(5), |cx| {
        shows(&pane, cx, &pasted_line)
    })
    .await;
    // Enough history to page through.
    let mock = shell.read_with(cx, |s, _| s.mock().cloned());
    let lane = pane.read_with(cx, |p, _| p.lane().to_string());
    match &mock {
        Some(m) => {
            let rows: Vec<String> = (1..=80).map(|i| format!("row {i}")).collect();
            let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
            m.push_output(&lane, &refs);
        }
        None => {
            pane.update(cx, |p, cx| {
                p.send_text("for /l %i in (1,1,80) do @echo row %i\r", cx)
            });
        }
    }
    let history = wait_for(cx, wake, Duration::from_secs(10), |cx| {
        shows(&pane, cx, "row 80")
    })
    .await;
    pane.update(cx, |p, cx| p.page_scroll(ScrollDirection::Up, cx));
    let pill = wait_for(cx, wake, Duration::from_secs(3), |cx| {
        pane.read_with(cx, |p, _| p.live_pill())
    })
    .await;
    let _ = cx.update_window(handle, |_, window, cx| {
        pane.update(cx, |p, cx| p.jump_to_live(window, cx))
    });
    let back = wait_for(cx, wake, Duration::from_secs(3), |cx| {
        pane.read_with(cx, |p, _| !p.live_pill()) && shows(&pane, cx, "row 80")
    })
    .await;
    json!({
        "lane": n,
        "ready": true,
        "typed": typed,
        "pasted": pasted,
        "history": history,
        "scrolled_pill": pill,
        "back_to_live": back,
    })
}

/// Start `smoke`.
pub fn start_smoke(
    handle: AnyWindowHandle,
    shell: Entity<FocusShell>,
    opts: DriveOptions,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        if let Some(e) = shell.read_with(cx, |s, _| s.stage_error().map(str::to_string)) {
            eprintln!("keitora-harness: smoke: the stage is in its error state: {e}");
            FAILED.store(true, Ordering::SeqCst);
            write_report(
                &opts,
                &json!({ "terminals": TERMINALS, "stage_error": e, "clean": false }),
                Since::ProcessStart,
            );
            finish(&shell, cx);
            return;
        }
        let wake = Wake::new(&shell, cx);
        let mut lanes = Vec::new();
        for n in 1..=2 {
            if n > 1 {
                let rail = shell.read_with(cx, |s, _| s.rail().clone());
                rail.update(cx, |r, cx| r.select_by_number(n, cx));
            }
            lanes.push(smoke_lane(handle, &shell, n, &wake, cx).await);
        }
        let opened = shell.read_with(cx, |s, _| s.lanes().len());
        shell.update(cx, |s, cx| s.shutdown(cx));
        let extras_ok = lanes.iter().all(|l| {
            l.get("select_search")
                .is_none_or(|s| s["ok"] == json!(true))
        });
        let steps_ok = extras_ok
            && lanes.iter().all(|l| {
                [
                    "ready",
                    "typed",
                    "pasted",
                    "history",
                    "scrolled_pill",
                    "back_to_live",
                ]
                .iter()
                .all(|k| l[*k] == json!(true))
            });
        let mut report = json!({
            "terminals": TERMINALS,
            "lanes": lanes,
            "panes_opened": opened,
            "steps_ok": steps_ok,
        });
        let clean = steps_ok;
        report["clean"] = json!(clean);
        if !clean {
            FAILED.store(true, Ordering::SeqCst);
        }
        write_report(&opts, &report, Since::ProcessStart);
        cx.update(|cx| cx.quit());
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A report names the perf runs' temp folder as its root and scrubs paths under it.
    #[test]
    fn the_report_scrubs_paths_under_the_run_root() {
        let root = run_root();
        assert_eq!(root, std::env::temp_dir().join(keitora_probe::PERF_DIR));
        let pane = root.join("1700000000-42").join("scratch").join("1");
        let text = report_scrubber().scrub_str(&pane.to_string_lossy());
        assert!(
            text.starts_with(keitora_probe::scrub::ROOT_PLACEHOLDER),
            "{text}"
        );
    }

    #[test]
    fn only_a_prompt_timeout_says_the_pane_never_reached_a_prompt() {
        assert_eq!(no_pane_note(&NoPane::LoadFailed), None);
        assert_eq!(
            no_pane_note(&NoPane::NoPrompt).as_deref(),
            Some("the shown pane never reached a bare prompt")
        );
        let e = no_pane_note(&NoPane::StageError("gone".into())).unwrap();
        assert!(e.contains("error state: gone") && !e.contains("bare prompt"));
    }

    #[test]
    fn pointer_over_pane_flag_sets_values_without_a_window() {
        // Without the flag nothing is parked, so no pointer is over the pane.
        assert_eq!(pointer_target(false, 220, 70), None);
        // With it, the centre of the dense fill: below the prompt rows, mid-width.
        let (col, row) = pointer_target(true, 220, 70).unwrap();
        assert_eq!(col, 110);
        assert!(row >= usize::from(PROMPT_ROWS) && row < 70, "{row}");
        assert_eq!(row, (usize::from(PROMPT_ROWS) + 70) / 2);
        // The pooled values say whether it was parked, and the rescans per second.
        let quiet = ExtraValues {
            keys: 300,
            seconds: 20.0,
            ..ExtraValues::default()
        };
        let v = quiet.values();
        assert_eq!(v["pointer_over_pane"], 0.0);
        assert_eq!(v["link_row_scans_per_s"], 0.0);
        let hover = ExtraValues {
            pointer_over_pane: true,
            link_row_scans: 1_200,
            keys: 300,
            rows_rebuilt: 450,
            seconds: 20.0,
            grid: Some((220, 70)),
            load_panes: 3,
            load_frames: 1_800,
        };
        let v = hover.values();
        assert_eq!(v["pointer_over_pane"], 1.0);
        assert_eq!(v["link_row_scans_per_s"], 60.0);
        assert_eq!(v["rows_rebuilt_per_key"], 1.5);
        assert_eq!((v["grid_cols"], v["grid_rows"]), (220.0, 70.0));
        assert_eq!((v["load_panes"], v["load_frames"]), (3.0, 1_800.0));
        // No keys typed: no per-key number at all, rather than a division by zero.
        assert!(!ExtraValues::default()
            .values()
            .contains_key("rows_rebuilt_per_key"));
    }

    #[test]
    fn load_label_writes_env_load_profile_and_null_without() {
        let report = || json!({ "app": "keitora-harness", "env": { "load_panes": "0" } });
        let mut with = report();
        with_load_profile(&mut with, Some("cpu:16"));
        assert_eq!(with["env"]["load_profile"], json!("cpu:16"));
        assert_eq!(with["env"]["load_panes"], json!("0"));
        let mut without = report();
        with_load_profile(&mut without, None);
        let env = without["env"].as_object().unwrap();
        assert!(env.contains_key("load_profile"), "{without}");
        assert!(env["load_profile"].is_null(), "{without}");
    }
}
