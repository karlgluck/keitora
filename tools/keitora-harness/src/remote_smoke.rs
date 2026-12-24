//! `remote-lane-smoke`: the scripted run of a lane on another machine in the real app
//! window, with no other machine. The home is a Test home; "this machine's" rex server and
//! the host's are both the test rex server (`keitora-rex`'s `fake-rex` example), the host's
//! on the loopback over TLS. Nothing here reaches a real rex server or any address but the
//! loopback.
//!
//! It takes two runs of the app, because the second proves what a restart keeps. The second is
//! `return` or, on another home that ran `open`, `restart`:
//!
//! - `--phase open`: waits for the home's sessions; opens Settings and reads the Hosts
//!   section; presses Add on the host and its confirm; waits for the host to connect;
//!   presses New lane and fills the dialog; finds the lane under its host in the rail;
//!   shows it and waits for the agent's banner in the pane; types into the pane and waits
//!   for the echo in the pane's terminal model; waits for the rail to show the agent idle;
//!   asks for the diff and drops a file on the pane, and reads each refusal; counts the
//!   host's sessions (one); quits, leaving the lane running on the host.
//! - `--phase return`: finds the same lane under its host, shows it with what the first
//!   run typed still on screen and types again; counts the host's sessions (still one);
//!   ends the host's server and waits for "unreachable" with the lane kept; starts another
//!   server at the same address and waits for "identity changed"; presses Accept and its
//!   confirm and waits for the host to connect; ends the server it started.
//! - `--phase restart`: finds the same lane, then has the host's server stop and start again
//!   on its saved sessions, as a real rex server does; waits for the lane to read as ended and
//!   for its pane to be told the host's server restarted; waits for the host to hold no
//!   session (the shell it restored is closed); opens a new lane there and types into it.
//!   Then launches a lane of the home's own, has this machine's server start again, and
//!   waits for that lane's agent in one session that is not the earlier one, which is still
//!   the only one a little later. Recovery waits out its memory check first, about a minute.
//!
//! The servers are the launcher's: it starts the host's (`fake-rex --tls PORT --cert-out
//! FILE --command claude=<fake agent>`), then this machine's with `--host LABEL=ADDRESS`,
//! and gives this run the host's certificate (`--remote-cert`). The second phase also takes
//! the host server's process id (`--remote-pid`, which it ends) and the `fake-rex` binary
//! (`--fake-rex`, which it starts again at the same port). The restart phase takes the file
//! each server watches (`fake-rex --again-file`) as `--remote-again` and `--local-again`.
//!
//! The report (`--perf-out`) holds every step; any failure exits non-zero.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{AnyWindowHandle, App, AsyncApp, Entity, ExternalPaths};
use keitora_app::boot::{Scenario, ScenarioCtx};
use keitora_app::harness::dialog::scripted;
use keitora_app::harness::focus::pane::TerminalPane;
use keitora_app::harness::focus::probe::{at_prompt, has_row, show_lane, shown, wait_for, Wake};
use keitora_app::harness::focus::FocusShell;
use keitora_app::harness::model::AppModel;
use keitora_app::harness::settings::{HostsSection, RowAction};
use keitora_app::harness::toast::{self, Region};
use keitora_core::run::RunSettings;
use keitora_live::ServerLanes;
use keitora_rex::{Endpoint, RexClient};
use keitora_surfaces::hosts::host_key;
use keitora_surfaces::{AgentPresence, CliKind, HostLink, HostRow, SessionState, SettingsSection};
use keitora_terminal::pane_status::Status;
use keitora_test_home::{TestHome, FAKE_AGENT_BANNER};
use serde_json::{json, Value};

use crate::cli::{RemotePhase as Phase, RemoteSmokeArgs};
use crate::session_smoke::{
    backend_error, choose_lane, poll_for, rail_row, run_parts, token, write_report, Lane,
    SessionSmokeRun, SmokePlace, STEP_TIMEOUT,
};
use crate::stats::ms;

/// How long a host may take to be seen connected, gone or changed: the poll of the used
/// hosts, a connection's silence limit and the grace before "unreachable".
const HOST_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a host whose server was ended may take to read as unreachable. Its machine
/// refuses the connection, so nothing waits out the grace a silent host is given: this is
/// the poll of the used hosts and the time the system takes to refuse.
const REFUSED_TIMEOUT: Duration = Duration::from_secs(20);
/// The folder the lane is opened in, in the host's own form. It is only ever sent to the
/// host.
const FOLDER: &str = "/home/me/proj";
/// The folder the launcher's host does not have (`fake-rex --missing-folder`).
pub const MISSING_FOLDER: &str = "/home/me/gone";
/// What the first run leaves for the second, in the Test home's root.
const STATE_FILE: &str = "remote-lane-smoke.json";

static FAILED: AtomicBool = AtomicBool::new(false);

pub fn failed() -> bool {
    FAILED.load(Ordering::SeqCst)
}

/// The run as a [`Scenario`] on the Test home at `root`.
pub struct RemoteLaneSmoke {
    root: PathBuf,
    args: RemoteSmokeArgs,
    out: Option<PathBuf>,
    place: std::cell::RefCell<Option<SmokePlace>>,
}

impl RemoteLaneSmoke {
    /// Trusts the host server's certificate before anything connects. A release build of
    /// the app has no such call: only this test tool, built with the test rex server, does.
    pub fn new(root: PathBuf, args: RemoteSmokeArgs, out: Option<PathBuf>) -> Self {
        match std::fs::read(&args.cert) {
            Ok(der) => keitora_rex::fake::trust_certificate(der),
            Err(e) => {
                eprintln!(
                    "keitora-harness: remote-lane-smoke: cannot read {}: {e}",
                    args.cert.display()
                );
                FAILED.store(true, Ordering::SeqCst);
            }
        }
        RemoteLaneSmoke {
            root,
            args,
            out,
            place: std::cell::RefCell::new(None),
        }
    }
}

impl Scenario for RemoteLaneSmoke {
    fn unthrottled(&self) -> bool {
        true
    }

    fn prepare(&self, lanes: Option<&ServerLanes>, _: &RunSettings) -> Result<(), String> {
        if failed() {
            return Err("remote-lane-smoke: the host's certificate could not be read".into());
        }
        if let Some(lanes) = lanes {
            let place =
                SmokePlace::on(&self.root, lanes).map_err(|e| format!("remote-lane-smoke: {e}"))?;
            *self.place.borrow_mut() = Some(place);
        }
        Ok(())
    }

    fn init(&self, cx: &mut App) {
        crate::platform_frames::record(cx);
    }

    fn start(&self, ctx: ScenarioCtx, cx: &mut App) {
        let place = self.place.borrow_mut().take();
        let model = ctx.model.clone();
        let args = self.args.clone();
        match run_parts(ctx, place, None, self.out.clone()) {
            Some((shell, run)) => {
                AppModel::when_loaded(&model, cx, move |cx| start(shell, run, args, cx));
            }
            None => {
                eprintln!(
                    "keitora-harness: remote-lane-smoke: the home's rex server is not set up"
                );
                FAILED.store(true, Ordering::SeqCst);
                cx.quit();
            }
        }
    }

    fn exit_code(&self) -> i32 {
        i32::from(failed())
    }
}

/// What the first run leaves for the second.
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq, Eq)]
struct Left {
    /// The lane's name under the host's group.
    lane: String,
    /// What the first run typed and saw echoed.
    typed: String,
}

fn state_path(home: &TestHome) -> PathBuf {
    home.root().join(STATE_FILE)
}

/// The run's steps and its first failure.
#[derive(Default)]
struct Steps {
    steps: Vec<Value>,
    failed: Option<String>,
}

impl Steps {
    fn record(&mut self, name: &str, at: Instant, outcome: Result<Option<String>, String>) {
        let mut step = json!({ "step": name, "ok": outcome.is_ok(), "ms": ms(at.elapsed()) });
        match outcome {
            Ok(Some(detail)) => step["detail"] = json!(detail),
            Ok(None) => {}
            Err(e) => {
                step["error"] = json!(e);
                self.failed.get_or_insert_with(|| name.to_owned());
            }
        }
        self.steps.push(step);
    }

    fn ok(&self) -> bool {
        self.failed.is_none()
    }

    fn report(self, phase: Phase, lane: Option<&str>) -> Value {
        let ok = self.ok();
        json!({
            "run": "remote-lane-smoke",
            "phase": format!("{phase:?}").to_lowercase(),
            "lane": lane,
            "steps": self.steps,
            "failed_step": self.failed,
            "ok": ok,
        })
    }
}

/// Runs `$body` as the step `$name` unless an earlier step failed.
macro_rules! step {
    ($steps:expr, $name:expr, $body:expr) => {
        if $steps.ok() {
            let at = Instant::now();
            let outcome: Result<Option<String>, String> = $body;
            $steps.record($name, at, outcome);
        }
    };
}

/// The run on the app.
struct Driver<'a> {
    cx: &'a mut AsyncApp,
    shell: Entity<FocusShell>,
    wake: Wake,
    run: &'a SessionSmokeRun,
    window: AnyWindowHandle,
    args: RemoteSmokeArgs,
    /// The host's group in the rail.
    group: String,
}

impl Driver<'_> {
    async fn ready(&mut self) -> Result<Option<String>, String> {
        self.run
            .live
            .wait_for_sessions()
            .await
            .map_err(backend_error)?;
        Ok(None)
    }

    /// The Hosts section of the open settings drawer (opened if it is not).
    fn hosts_section(&mut self) -> Result<Entity<HostsSection>, String> {
        let shell = self.shell.clone();
        self.window
            .update(self.cx, |_, window, cx| {
                shell.update(cx, |s, cx| {
                    if s.settings_drawer().is_none() {
                        s.open_settings(SettingsSection::General, window, cx);
                    }
                    s.settings_drawer().map(|d| d.read(cx).hosts().clone())
                })
            })
            .map_err(|e| format!("the window is gone: {e}"))?
            .ok_or_else(|| "the settings drawer did not open".to_string())
    }

    fn close_settings(&mut self) {
        let shell = self.shell.clone();
        let _ = self.window.update(self.cx, |_, window, cx| {
            shell.update(cx, |s, cx| s.close_settings(window, cx));
        });
    }

    /// The host's row as the section last read it.
    fn row(&mut self, section: &Entity<HostsSection>) -> Option<HostRow> {
        let label = self.args.host.clone();
        section.read_with(self.cx, |s, _| {
            (s.rows().into_iter().flatten())
                .find(|h| h.label == label)
                .cloned()
        })
    }

    /// Wait until the section's row of the host satisfies `want`; gives the row.
    async fn row_is(
        &mut self,
        what: &str,
        timeout: Duration,
        want: impl Fn(&HostRow) -> bool,
    ) -> Result<HostRow, String> {
        let section = self.hosts_section()?;
        let label = self.args.host.clone();
        let seen = poll_for(self.cx, timeout, |cx| {
            section.read_with(cx, |s, _| {
                (s.rows().into_iter().flatten()).any(|h| h.label == label && want(h))
            })
        })
        .await;
        let row = self.row(&section);
        if seen {
            row.ok_or_else(|| "the row went away".to_string())
        } else {
            let error = section.read_with(self.cx, |s, _| s.error().map(str::to_owned));
            Err(format!(
                "the Hosts section never showed {label} {what}; it shows {row:?} (error: {error:?})"
            ))
        }
    }

    /// Press `action` on the host's row, as its button does.
    fn press(&mut self, action: RowAction) -> Result<(), String> {
        let section = self.hosts_section()?;
        let label = self.args.host.clone();
        self.window
            .update(self.cx, |_, window, cx| {
                section.update(cx, |s, cx| s.press(&label, action, window, cx))
            })
            .map_err(|e| format!("the window is gone: {e}"))?
    }

    /// Wait for a confirm whose title holds `title`, and press its confirm button.
    async fn confirm(&mut self, title: &str) -> Result<String, String> {
        let open = poll_for(self.cx, STEP_TIMEOUT, |_| {
            scripted::open_title().is_some_and(|t| t.contains(title))
        })
        .await;
        if !open {
            return Err(format!(
                "no confirm with {title:?} opened (open: {:?})",
                scripted::open_title()
            ));
        }
        self.window
            .update(self.cx, |_, window, cx| scripted::press_confirm(window, cx))
            .map_err(|e| format!("the window is gone: {e}"))?
            .ok_or_else(|| "the confirm closed before it was pressed".to_string())
    }

    /// Fill the new-lane dialog and press Open; wait for it to close with the lane made.
    /// Asks for a lane in the folder the host does not have: the dialog says so and stays
    /// open, and the host keeps no terminal.
    async fn missing_folder_refused(&mut self) -> Result<String, String> {
        let open = poll_for(self.cx, STEP_TIMEOUT, |cx| {
            cx.update(|cx| scripted::is_open(cx))
        })
        .await;
        if !open {
            return Err("the new-lane dialog did not open".into());
        }
        self.window
            .update(self.cx, |_, window, cx| {
                scripted::open_lane(MISSING_FOLDER, CliKind::Claude, window, cx)
            })
            .map_err(|e| format!("the window is gone: {e}"))?;
        poll_for(self.cx, STEP_TIMEOUT, |cx| {
            cx.update(|cx| !scripted::is_open(cx) || scripted::lane_error(cx).is_some())
        })
        .await;
        let said = self.cx.update(|cx| scripted::lane_error(cx));
        let still_open = self.cx.update(|cx| scripted::is_open(cx));
        match said {
            Some(e) if !still_open => Err(format!("the dialog closed after saying: {e}")),
            Some(e) if e.contains(MISSING_FOLDER) && e.contains("does not exist") => {
                let row = self
                    .row_is("connected", STEP_TIMEOUT, |h| {
                        h.link == Some(HostLink::Connected)
                    })
                    .await?;
                match self.remote_sessions(&row)? {
                    0 => Ok(e),
                    n => Err(format!("{n} sessions were left on the host")),
                }
            }
            Some(e) => Err(format!("the dialog said something else: {e}")),
            None => Err("a folder the host does not have was not refused".into()),
        }
    }

    async fn fill_lane_dialog(&mut self) -> Result<(), String> {
        let open = poll_for(self.cx, STEP_TIMEOUT, |cx| {
            cx.update(|cx| scripted::is_open(cx))
        })
        .await;
        if !open {
            return Err("the new-lane dialog did not open".into());
        }
        let pressed = self
            .window
            .update(self.cx, |_, window, cx| {
                scripted::open_lane(FOLDER, CliKind::Claude, window, cx)
            })
            .map_err(|e| format!("the window is gone: {e}"))?;
        if !pressed {
            return Err("the new-lane dialog took no input".into());
        }
        let closed = poll_for(self.cx, STEP_TIMEOUT, |cx| {
            cx.update(|cx| !scripted::is_open(cx) || scripted::lane_error(cx).is_some())
        })
        .await;
        match self.cx.update(|cx| scripted::lane_error(cx)) {
            Some(e) => Err(format!("the dialog refused: {e}")),
            None if closed => Ok(()),
            None => Err("the new-lane dialog never closed".into()),
        }
    }

    /// The host's group's lanes, from the home's projects.
    async fn lanes(&mut self) -> Result<Vec<String>, String> {
        let projects = (self.run.keitora.projects.list_projects().await).map_err(backend_error)?;
        Ok((projects.into_iter())
            .find(|p| p.name == self.group)
            .map(|p| p.worktrees)
            .unwrap_or_default())
    }

    /// Wait until the host's group holds exactly one lane, in the projects and in the rail's
    /// own overview; gives its name.
    async fn lane_in_rail(&mut self, want: Option<&str>) -> Result<String, String> {
        let end = Instant::now() + STEP_TIMEOUT;
        loop {
            let lanes = self.lanes().await?;
            if let [lane] = lanes.as_slice() {
                if want.is_none_or(|w| w == lane)
                    && rail_row(&self.shell, self.cx, &self.group, lane).is_some()
                {
                    return Ok(lane.clone());
                }
            }
            if Instant::now() >= end {
                return Err(format!(
                    "the rail never showed one lane under {}: the projects list {lanes:?}",
                    self.group
                ));
            }
            self.cx
                .background_executor()
                .timer(Duration::from_millis(100))
                .await;
        }
    }

    /// Show the lane and wait for its pane to run with `marker` on screen at a prompt.
    async fn pane_shows(
        &mut self,
        lane: &str,
        marker: &str,
    ) -> Result<Entity<TerminalPane>, String> {
        let group = self.group.clone();
        if !show_lane(&self.shell, &self.wake, (&group, lane), self.cx).await {
            return Err(format!("{group}/{lane} did not show"));
        }
        let want = format!("{group}/{lane}");
        let shell = self.shell.clone();
        let done = wait_for(self.cx, &self.wake, STEP_TIMEOUT, |cx| {
            shown(&shell, cx).is_some_and(|p| {
                p.read_with(cx, |p, _| p.lane() == want && p.status() == Status::Running)
                    && has_row(&p, cx, marker)
                    && at_prompt(&p, cx)
            })
        })
        .await;
        let pane = shown(&self.shell, self.cx);
        match pane {
            Some(pane) if done => Ok(pane),
            Some(pane) => Err(format!(
                "the pane of {want} never showed {marker:?} at a prompt (it is {:?})",
                pane.read_with(self.cx, |p, _| p.status())
            )),
            None => Err(format!("no pane shows for {want}")),
        }
    }

    /// Type `echo <text>` into `pane` and wait for `text` in its terminal model.
    async fn echo(&mut self, pane: &Entity<TerminalPane>, text: &str) -> Result<Duration, String> {
        let at = Instant::now();
        if !pane.update(self.cx, |p, cx| p.send_text(&format!("echo {text}\r"), cx)) {
            return Err("the pane took no input".into());
        }
        let seen = wait_for(self.cx, &self.wake, Duration::from_secs(10), |cx| {
            has_row(pane, cx, text)
        })
        .await;
        if seen {
            Ok(at.elapsed())
        } else {
            Err(format!("{text} never showed in the pane"))
        }
    }

    /// Wait until the rail shows the lane's agent present and idle.
    async fn idle(&mut self, lane: &str) -> Result<(), String> {
        self.reads(lane, AgentPresence::Present, SessionState::Idle)
            .await
            .map(|_| ())
    }

    /// Wait until the rail shows the lane with its agent as `agent` and in `state`; gives
    /// how long that took.
    async fn reads(
        &mut self,
        lane: &str,
        agent: AgentPresence,
        state: SessionState,
    ) -> Result<Duration, String> {
        let at = Instant::now();
        let (shell, group) = (self.shell.clone(), self.group.clone());
        let seen = poll_for(self.cx, STEP_TIMEOUT, |cx| {
            rail_row(&shell, cx, &group, lane)
                .is_some_and(|r| r.agent == Some(agent) && r.state == state)
        })
        .await;
        if seen {
            Ok(at.elapsed())
        } else {
            Err(format!(
                "the rail never showed {group}/{lane} as {agent:?} and {state:?}; it shows {:?}",
                rail_row(&shell, self.cx, &group, lane).map(|r| (r.agent, r.state))
            ))
        }
    }

    /// Have the lane's agent report `state` to its terminal server, the way an agent does: a
    /// status report in its output. The stand-in agent writes one when asked to.
    fn report(&mut self, pane: &Entity<TerminalPane>, state: &str) -> Result<(), String> {
        let line = format!("report {state}\r");
        match pane.update(self.cx, |p, cx| p.send_text(&line, cx)) {
            true => Ok(()),
            false => Err("the pane took no input".into()),
        }
    }

    /// Wait for a notice toast that says `what` is not available on a remote lane.
    async fn refused(&mut self, what: &str) -> Result<String, String> {
        let seen = poll_for(self.cx, Duration::from_secs(5), |cx| {
            cx.update(|cx| {
                toast::shown(cx, Region::Notices)
                    .is_some_and(|t| t.body.contains(what) && t.body.contains("remote lane"))
            })
        })
        .await;
        let body = self
            .cx
            .update(|cx| toast::shown(cx, Region::Notices).map(|t| t.body));
        match body {
            Some(body) if seen => Ok(body),
            other => Err(format!(
                "no refusal naming {what:?} showed (toast: {other:?})"
            )),
        }
    }

    /// How many sessions the server at the host's address holds.
    fn remote_sessions(&mut self, section_row: &HostRow) -> Result<usize, String> {
        let address = (section_row.endpoint.clone()).ok_or("the host's row has no address")?;
        let endpoint = Endpoint::parse_host(&address).map_err(|e| format!("{address}: {e:?}"))?;
        let client = RexClient::new(endpoint);
        let listed = client
            .call("session.list", json!({}), Duration::from_secs(10))
            .map_err(|e| format!("the host's session list: {e:?}"))?;
        Ok(listed["sessions"].as_array().map_or(0, Vec::len))
    }
}

/// The port of an `https://localhost:<port>` address.
pub fn port_of(address: &str) -> Option<u16> {
    address
        .trim_end_matches('/')
        .rsplit(':')
        .next()?
        .parse()
        .ok()
}

/// End the process `pid`: the host's test server, which the launcher started for this run.
fn end_process(pid: u32) -> Result<(), String> {
    let pid = pid.to_string();
    let status = if cfg!(windows) {
        Command::new("taskkill")
            .args(["/PID", &pid, "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    } else {
        Command::new("kill").args(["-9", &pid]).status()
    };
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("ending process {pid} gave {s}")),
        Err(e) => Err(format!("ending process {pid}: {e}")),
    }
}

/// Start another test server at the host's port; gives it once its certificate is written
/// and trusted.
fn start_replacement(fake_rex: &Path, port: u16, dir: &Path) -> Result<Child, String> {
    let cert = dir.join("remote-lane-smoke-replacement.der");
    let _ = std::fs::remove_file(&cert);
    let child = Command::new(fake_rex)
        .args(["--stay", "--tls", &port.to_string(), "--cert-out"])
        .arg(&cert)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("starting {}: {e}", fake_rex.display()))?;
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(der) = std::fs::read(&cert) {
            if !der.is_empty() {
                keitora_rex::fake::trust_certificate(der);
                return Ok(child);
            }
        }
        if Instant::now() >= end {
            let mut child = child;
            let _ = child.kill();
            return Err("the replacement server never wrote its certificate".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

async fn open_phase(d: &mut Driver<'_>, steps: &mut Steps) -> Option<String> {
    let mut lane: Option<String> = None;
    let mut pane = None;
    let typed = token();
    step!(steps, "server_ready", d.ready().await);
    step!(
        steps,
        "host_listed",
        d.row_is("listed and not used", STEP_TIMEOUT, |h| !h.used && h.listed)
            .await
            .map(|h| h.endpoint)
    );
    step!(steps, "add_pressed", d.press(RowAction::Add).map(|()| None));
    step!(steps, "add_confirmed", d.confirm("Add ").await.map(Some));
    step!(
        steps,
        "host_connected",
        d.row_is("connected", HOST_TIMEOUT, |h| h.used
            && h.link == Some(HostLink::Connected))
            .await
            .map(|h| h.host_id)
    );
    step!(
        steps,
        "new_lane_pressed",
        d.press(RowAction::NewLane).map(|()| None)
    );
    step!(
        steps,
        "missing_folder_refused",
        d.missing_folder_refused().await.map(Some)
    );
    step!(
        steps,
        "lane_dialog_filled",
        d.fill_lane_dialog().await.map(|()| None)
    );
    step!(
        steps,
        "lane_in_rail",
        match d.lane_in_rail(None).await {
            Ok(name) => {
                lane = Some(name.clone());
                Ok(Some(name))
            }
            Err(e) => Err(e),
        }
    );
    d.close_settings();
    let name = lane.clone().unwrap_or_default();
    step!(
        steps,
        "pane_attached",
        match d.pane_shows(&name, FAKE_AGENT_BANNER).await {
            Ok(p) => {
                pane = Some(p);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    );
    if let Some(pane) = pane.clone() {
        step!(
            steps,
            "echo_in_pane",
            d.echo(&pane, &typed)
                .await
                .map(|t| Some(format!("{} ms", ms(t))))
        );
        step!(steps, "rail_shows_idle", d.idle(&name).await.map(|()| None));
        step!(steps, "rail_shows_working", {
            match d.report(&pane, "working") {
                Ok(()) => d
                    .reads(&name, AgentPresence::Present, SessionState::Busy)
                    .await
                    .map(|t| Some(format!("{} ms", ms(t)))),
                Err(e) => Err(e),
            }
        });
        step!(steps, "rail_shows_idle_again", {
            match d.report(&pane, "idle") {
                Ok(()) => d
                    .reads(&name, AgentPresence::Present, SessionState::Idle)
                    .await
                    .map(|t| Some(format!("{} ms", ms(t)))),
                Err(e) => Err(e),
            }
        });
        step!(steps, "diff_refused", {
            let (shell, group, lane) = (d.shell.clone(), d.group.clone(), name.clone());
            let asked = d.window.update(d.cx, |_, window, cx| {
                shell.update(cx, |s, cx| s.open_diff(&group, &lane, window, cx));
            });
            match asked {
                Ok(()) => d.refused("diff").await.map(Some),
                Err(e) => Err(format!("the window is gone: {e}")),
            }
        });
        step!(steps, "dropped_file_refused", {
            // A path that is only named: the refusal comes before anything is read.
            let paths = ExternalPaths(std::iter::once(PathBuf::from("D:/scratch/a.png")).collect());
            let dropped = d.window.update(d.cx, |_, window, cx| {
                pane.update(cx, |p, cx| p.drop_paths(&paths, window, cx));
            });
            match dropped {
                Ok(()) => d.refused("Pasting").await.map(Some),
                Err(e) => Err(format!("the window is gone: {e}")),
            }
        });
    }
    step!(steps, "one_session_on_the_host", {
        let row = d
            .row_is("connected", HOST_TIMEOUT, |h| {
                h.link == Some(HostLink::Connected)
            })
            .await;
        d.close_settings();
        match row.and_then(|row| d.remote_sessions(&row)) {
            Ok(1) => Ok(None),
            Ok(n) => Err(format!("the host holds {n} sessions")),
            Err(e) => Err(e),
        }
    });
    step!(steps, "state_left", {
        let left = Left {
            lane: name.clone(),
            typed: typed.clone(),
        };
        serde_json::to_vec(&left)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                std::fs::write(state_path(&d.run.place.home), bytes).map_err(|e| e.to_string())
            })
            .map(|()| None)
    });
    lane
}

async fn return_phase(d: &mut Driver<'_>, steps: &mut Steps) -> Option<String> {
    let left: Option<Left> = std::fs::read(state_path(&d.run.place.home))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let mut replacement: Option<Child> = None;
    let mut pane = None;
    let mut row: Option<HostRow> = None;
    step!(
        steps,
        "state_read",
        left.as_ref()
            .map(|_| None)
            .ok_or_else(|| "the first run left no state: run --phase open first".to_string())
    );
    let (lane, typed) = left.map(|l| (l.lane, l.typed)).unwrap_or_default();
    step!(steps, "server_ready", d.ready().await);
    step!(
        steps,
        "lane_taken_back",
        d.lane_in_rail(Some(&lane)).await.map(Some)
    );
    step!(
        steps,
        "pane_shows_the_first_run",
        match d.pane_shows(&lane, &typed).await {
            Ok(p) => {
                pane = Some(p);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    );
    if let Some(pane) = pane.clone() {
        let again = token();
        step!(
            steps,
            "echo_after_restart",
            d.echo(&pane, &again)
                .await
                .map(|t| Some(format!("{} ms", ms(t))))
        );
    }
    step!(
        steps,
        "host_connected",
        match d
            .row_is("connected", HOST_TIMEOUT, |h| h.link
                == Some(HostLink::Connected))
            .await
        {
            Ok(r) => {
                row = Some(r);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    );
    step!(
        steps,
        "still_one_session_on_the_host",
        match row.as_ref().map(|r| d.remote_sessions(r)) {
            Some(Ok(1)) => Ok(None),
            Some(Ok(n)) => Err(format!("the host holds {n} sessions after the restart")),
            Some(Err(e)) => Err(e),
            None => Err("no row".into()),
        }
    );
    step!(
        steps,
        "host_server_ended",
        (d.args
            .remote_pid
            .ok_or_else(|| "no --remote-pid".to_string()))
        .and_then(end_process)
        .map(|()| None)
    );
    step!(
        steps,
        "host_unreachable",
        d.row_is("unreachable", REFUSED_TIMEOUT, |h| h.link
            == Some(HostLink::Unreachable))
            .await
            .map(|h| Some(format!("{} lanes kept", h.lanes)))
    );
    step!(
        steps,
        "lane_kept_while_unreachable",
        match d.lanes().await {
            Ok(lanes) if lanes == [lane.clone()] => {
                match rail_row(&d.shell, d.cx, &d.group, &lane) {
                    Some(r) => Ok(Some(format!("{:?}", r.state))),
                    None => Err("the rail dropped the lane's row".into()),
                }
            }
            Ok(lanes) => Err(format!("the host's group lists {lanes:?}")),
            Err(e) => Err(e),
        }
    );
    step!(steps, "another_server_started", {
        let port = row
            .as_ref()
            .and_then(|r| r.endpoint.as_deref())
            .and_then(port_of);
        match (port, d.args.fake_rex.clone()) {
            (Some(port), Some(bin)) => {
                match start_replacement(&bin, port, d.run.place.home.root()) {
                    Ok(child) => {
                        replacement = Some(child);
                        Ok(Some(format!("port {port}")))
                    }
                    Err(e) => Err(e),
                }
            }
            _ => Err("no port or no --fake-rex".into()),
        }
    });
    step!(
        steps,
        "identity_changed",
        d.row_is("identity changed", HOST_TIMEOUT, |h| matches!(
            h.link,
            Some(HostLink::IdentityChanged { .. })
        ))
        .await
        .map(|h| Some(format!("{:?}", h.link)))
    );
    step!(
        steps,
        "accept_pressed",
        d.press(RowAction::Accept).map(|()| None)
    );
    step!(
        steps,
        "accept_confirmed",
        d.confirm("Another machine answers").await.map(Some)
    );
    step!(
        steps,
        "host_connected_again",
        d.row_is("connected", HOST_TIMEOUT, |h| h.link
            == Some(HostLink::Connected))
            .await
            .map(|h| Some(format!("{} lanes", h.lanes)))
    );
    // The lane ran on the machine that is no longer the host: it reads as ended, not as
    // running on a machine that never had it.
    step!(
        steps,
        "earlier_lane_reads_ended",
        d.reads(&lane, AgentPresence::Absent, SessionState::Offline)
            .await
            .map(|t| Some(format!("{} ms", ms(t))))
    );
    d.close_settings();
    // Whatever happened, the server this run started ends with it.
    if let Some(mut child) = replacement {
        let at = Instant::now();
        let ended = child.kill().and_then(|()| child.wait()).map(|_| None);
        steps.record("replacement_ended", at, ended.map_err(|e| e.to_string()));
    }
    Some(lane)
}

/// Make `file`, which a test server watches, and wait until the server has taken it: it has
/// then stopped and started again on its saved sessions.
async fn start_again(cx: &mut AsyncApp, file: Option<&Path>) -> Result<(), String> {
    let file = file.ok_or("no file to make")?;
    std::fs::write(file, b"again").map_err(|e| format!("{}: {e}", file.display()))?;
    let taken = poll_for(cx, Duration::from_secs(10), |_| !file.exists()).await;
    match taken {
        true => Ok(()),
        false => Err(format!("no server took {}", file.display())),
    }
}

/// The ids of the sessions the server at `endpoint` holds.
fn session_ids(endpoint: Endpoint) -> Result<Vec<String>, String> {
    let listed = RexClient::new(endpoint)
        .call("session.list", json!({}), Duration::from_secs(10))
        .map_err(|e| format!("the session list: {e:?}"))?;
    Ok((listed["sessions"].as_array().into_iter().flatten())
        .filter_map(|s| s["session_id"].as_str().map(str::to_owned))
        .collect())
}

/// This machine's rex server, as the run was told of it.
fn local_endpoint() -> Result<Endpoint, String> {
    let address = std::env::var(keitora_core::run::env_names::REX_ENDPOINT)
        .map_err(|_| "the run names no rex server".to_string())?;
    Endpoint::parse(&address).ok_or(format!("{address} is no local address"))
}

/// The second run when the servers start again under it. The host's first: its lane ends
/// and says why, the shell the server restored is closed, and a new lane opens there. Then
/// this machine's, with a lane of the home's own running: it is resumed once, in a session
/// of its own.
async fn restart_phase(d: &mut Driver<'_>, steps: &mut Steps) -> Option<String> {
    let left: Option<Left> = std::fs::read(state_path(&d.run.place.home))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let mut row: Option<HostRow> = None;
    step!(
        steps,
        "state_read",
        left.as_ref()
            .map(|_| None)
            .ok_or_else(|| "the first run left no state: run --phase open first".to_string())
    );
    let (lane, typed) = left.map(|l| (l.lane, l.typed)).unwrap_or_default();
    step!(steps, "server_ready", d.ready().await);
    step!(
        steps,
        "lane_taken_back",
        d.lane_in_rail(Some(&lane)).await.map(Some)
    );
    step!(
        steps,
        "pane_shows_the_first_run",
        d.pane_shows(&lane, &typed).await.map(|_| None)
    );
    step!(
        steps,
        "host_connected",
        match d
            .row_is("connected", HOST_TIMEOUT, |h| h.link
                == Some(HostLink::Connected))
            .await
        {
            Ok(r) => {
                row = Some(r);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    );
    d.close_settings();
    let host_ids = |row: &Option<HostRow>| -> Result<Vec<String>, String> {
        let address = (row.as_ref().and_then(|r| r.endpoint.clone())).ok_or("no host address")?;
        session_ids(Endpoint::parse_host(&address).map_err(|e| format!("{address}: {e:?}"))?)
    };
    let mut before: Vec<String> = Vec::new();
    step!(steps, "one_session_on_the_host", {
        match host_ids(&row) {
            Ok(ids) if ids.len() == 1 => {
                before = ids;
                Ok(None)
            }
            Ok(ids) => Err(format!("the host holds {} sessions", ids.len())),
            Err(e) => Err(e),
        }
    });
    step!(
        steps,
        "host_server_started_again",
        start_again(d.cx, d.args.remote_again.as_deref())
            .await
            .map(|()| None)
    );
    step!(
        steps,
        "lane_reads_ended",
        d.reads(&lane, AgentPresence::Absent, SessionState::Offline)
            .await
            .map(|t| Some(format!("{} ms", ms(t))))
    );
    step!(steps, "pane_stopped_with_the_reason", {
        // The pane no longer runs, and what the lane's pane is told is the restart.
        let shell = d.shell.clone();
        let want = format!("{}/{lane}", d.group);
        let stopped = poll_for(d.cx, STEP_TIMEOUT, |cx| {
            shown(&shell, cx).is_none_or(|p| {
                p.read_with(cx, |p, _| p.lane() != want || p.status() != Status::Running)
            })
        })
        .await;
        let why = d.run.source.failure(&want);
        match (stopped, why) {
            (true, Some(why)) if why.contains("restarted") => Ok(Some(why)),
            (true, why) => Err(format!("the lane's pane is told {why:?}")),
            (false, _) => Err("the lane's pane still runs".into()),
        }
    });
    step!(steps, "restored_shell_closed", {
        // The server brought the session back as an empty shell; the home closes it.
        let end = Instant::now() + STEP_TIMEOUT;
        loop {
            match host_ids(&row) {
                Ok(ids) if ids.is_empty() => break Ok(None),
                Ok(ids) if Instant::now() >= end => {
                    break Err(format!("the host still holds {ids:?} (before: {before:?})"))
                }
                Err(e) if Instant::now() >= end => break Err(e),
                _ => {}
            }
            d.cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
        }
    });
    step!(
        steps,
        "new_lane_pressed",
        match d
            .row_is("connected", HOST_TIMEOUT, |h| h.link
                == Some(HostLink::Connected))
            .await
        {
            Ok(_) => d.press(RowAction::NewLane).map(|()| None),
            Err(e) => Err(e),
        }
    );
    step!(
        steps,
        "lane_dialog_filled",
        d.fill_lane_dialog().await.map(|()| None)
    );
    d.close_settings();
    let mut fresh: Option<String> = None;
    step!(steps, "new_lane_in_rail", {
        let end = Instant::now() + STEP_TIMEOUT;
        loop {
            let lanes = d.lanes().await.unwrap_or_default();
            let new = lanes.iter().find(|l| **l != lane).cloned();
            match new {
                Some(new) if rail_row(&d.shell, d.cx, &d.group, &new).is_some() => {
                    fresh = Some(new.clone());
                    break Ok(Some(new));
                }
                _ if Instant::now() >= end => {
                    break Err(format!("no new lane showed: the group lists {lanes:?}"))
                }
                _ => {}
            }
            d.cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
        }
    });
    if let Some(fresh) = fresh.clone() {
        let again = token();
        step!(
            steps,
            "new_lane_echoes",
            match d.pane_shows(&fresh, FAKE_AGENT_BANNER).await {
                Ok(pane) => d
                    .echo(&pane, &again)
                    .await
                    .map(|t| Some(format!("{} ms", ms(t)))),
                Err(e) => Err(e),
            }
        );
        step!(steps, "one_new_session_on_the_host", {
            match host_ids(&row) {
                Ok(ids) if ids.len() == 1 && ids != before => Ok(None),
                Ok(ids) => Err(format!("the host holds {ids:?} (before: {before:?})")),
                Err(e) => Err(e),
            }
        });
    }

    // This machine's server, with a lane of the home's own running on it.
    let mut local: Option<Lane> = None;
    let mut local_before: Vec<String> = Vec::new();
    step!(steps, "local_lane_launched", {
        let picked = async {
            let projects = (d.run.keitora.projects.list_projects().await).map_err(backend_error)?;
            let worktrees = (d.run.keitora.projects.worktrees().await).map_err(backend_error)?;
            let projects: Vec<_> = (projects.into_iter())
                .filter(|p| !keitora_surfaces::hosts::is_host_key(&p.name))
                .collect();
            // The active group is the host's: the home's own first project is named.
            let want = (projects.first())
                .and_then(|p| Some((p.name.clone(), p.worktrees.first()?.clone())))
                .ok_or("the home has no project of its own")?;
            let lane = choose_lane(&projects, &worktrees.worktrees, Some(&want))?;
            (d.run.keitora.sessions)
                .session_launch(&lane.resolved, &lane.worktree, false)
                .await
                .map_err(backend_error)?;
            Ok::<Lane, String>(lane)
        }
        .await;
        match picked {
            Ok(lane) => {
                let name = format!("{}/{}", lane.resolved, lane.worktree);
                local = Some(lane);
                Ok(Some(name))
            }
            Err(e) => Err(e),
        }
    });
    let local_reads = |d: &mut Driver<'_>, lane: &Lane| {
        let (shell, group, worktree) = (d.shell.clone(), lane.key.clone(), lane.worktree.clone());
        move |cx: &mut AsyncApp| {
            rail_row(&shell, cx, &group, &worktree)
                .is_some_and(|r| r.agent == Some(AgentPresence::Present))
        }
    };
    if let Some(lane) = local.as_ref() {
        step!(steps, "local_lane_runs", {
            let reads = local_reads(d, lane);
            match poll_for(d.cx, STEP_TIMEOUT, |cx| reads(cx)).await {
                true => match local_endpoint().and_then(session_ids) {
                    Ok(ids) if ids.len() == 1 => {
                        local_before = ids;
                        Ok(None)
                    }
                    Ok(ids) => Err(format!("this machine's server holds {ids:?}")),
                    Err(e) => Err(e),
                },
                false => Err("the rail never showed the lane's agent".into()),
            }
        });
        step!(
            steps,
            "local_server_started_again",
            start_again(d.cx, d.args.local_again.as_deref())
                .await
                .map(|()| None)
        );
        step!(steps, "local_lane_resumed_once", {
            // The restored shell is gone and one new session runs the lane's agent.
            let at = Instant::now();
            let end = at + Duration::from_secs(90);
            let reads = local_reads(d, lane);
            loop {
                let ids = local_endpoint().and_then(session_ids);
                let resumed = matches!(&ids, Ok(ids) if ids.len() == 1 && *ids != local_before);
                if resumed && reads(d.cx) {
                    break Ok(Some(format!("{} ms", ms(at.elapsed()))));
                }
                if Instant::now() >= end {
                    break Err(format!(
                        "the lane was not resumed in a session of its own: the server holds \
                         {ids:?} (before: {local_before:?})"
                    ));
                }
                d.cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
            }
        });
        step!(steps, "still_one_local_session", {
            // A second resume would show as a second session a little later.
            d.cx.background_executor()
                .timer(Duration::from_secs(5))
                .await;
            match local_endpoint().and_then(session_ids) {
                Ok(ids) if ids.len() == 1 && ids != local_before => Ok(None),
                Ok(ids) => Err(format!("this machine's server holds {ids:?}")),
                Err(e) => Err(e),
            }
        });
    }
    fresh.or(Some(lane))
}

fn start(shell: Entity<FocusShell>, run: SessionSmokeRun, args: RemoteSmokeArgs, cx: &mut App) {
    cx.spawn(async move |cx| {
        let wake = Wake::new(&shell, cx);
        let phase = args.phase;
        let mut steps = Steps::default();
        let lane = {
            let mut d = Driver {
                group: host_key(&args.host),
                window: run.window,
                cx,
                shell: shell.clone(),
                wake,
                run: &run,
                args,
            };
            match phase {
                Phase::Open => open_phase(&mut d, &mut steps).await,
                Phase::Return => return_phase(&mut d, &mut steps).await,
                Phase::Restart => restart_phase(&mut d, &mut steps).await,
            }
        };
        let report = steps.report(phase, lane.as_deref());
        if report["ok"] != json!(true) {
            FAILED.store(true, Ordering::SeqCst);
        }
        write_report(&run, &report);
        // The lane stays on its host: nothing is stopped, the window just goes.
        cx.update(|cx| cx.quit());
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_port_is_read_from_the_hosts_address() {
        assert_eq!(port_of("https://localhost:50123"), Some(50123));
        assert_eq!(port_of("https://localhost:50123/"), Some(50123));
        assert_eq!(port_of("https://host-a.example.com"), None);
    }

    #[test]
    fn a_failed_step_is_the_runs_failure_and_later_steps_do_not_run() {
        let mut steps = Steps::default();
        let mut ran = 0;
        step!(steps, "one", Ok(None));
        step!(steps, "two", Err("no".to_string()));
        step!(steps, "three", {
            ran += 1;
            Ok(None)
        });
        assert_eq!(ran, 0);
        let report = steps.report(Phase::Open, Some("proj-0001"));
        assert_eq!(report["failed_step"], json!("two"));
        assert_eq!(report["ok"], json!(false));
        assert_eq!(report["steps"].as_array().unwrap().len(), 2);
        assert_eq!(report["phase"], json!("open"));
    }

    #[test]
    fn a_clean_run_reports_ok() {
        let mut steps = Steps::default();
        step!(steps, "one", Ok(Some("detail".to_string())));
        let report = steps.report(Phase::Return, None);
        assert_eq!(report["ok"], json!(true));
        assert_eq!(report["steps"][0]["detail"], json!("detail"));
    }

    #[test]
    fn what_the_first_run_leaves_reads_back() {
        let left = Left {
            lane: "proj-0001".into(),
            typed: "e2e-0123456789".into(),
        };
        let bytes = serde_json::to_vec(&left).unwrap();
        assert_eq!(serde_json::from_slice::<Left>(&bytes).unwrap(), left);
    }
}
