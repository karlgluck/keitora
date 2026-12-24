//! What the rex host's tests do on a server, whichever it is: the real one on this machine
//! (`rex_host_live`) or the one in this process (`rex_host_fake`).
//!
//! The agent a pane runs is [`stand_in_agent`]: the test binary, copied under an agent CLI's
//! name. Started in a pane it runs every test of its binary that isn't ignored; each of those
//! is [`stand_in_agent`] or returns at once ([`in_a_pane`]).
#![allow(clippy::disallowed_methods)] // the stand-in agent is a process of its own
#![allow(dead_code)] // each of the two test binaries uses its part

use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use keitora_live::rex_host::{RexHost, RexSpec};
use keitora_live::sessions::{
    AgentArgs, HostError, HostPane, HostStart, PaneIo, PaneKey, SessionHost,
};
use keitora_rex::Endpoint;

pub const PATIENCE: Duration = Duration::from_secs(60);
/// Set only in the panes these tests make, to the [`Wiring`]'s word: the test binary then
/// plays the agent.
const STAND_IN: &str = "KEITORA_TEST_STAND_IN_AGENT";

/// The variable (and its value) that makes this binary, started in a pane, the stand-in agent.
pub fn stand_in_var(wiring: Wiring) -> (String, String) {
    (STAND_IN.to_owned(), wiring.word().to_owned())
}

pub fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = ready() {
            return found;
        }
        assert!(start.elapsed() < PATIENCE, "never saw {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// How a server's panes reach the program in them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Wiring {
    /// A terminal of the pane's own, opened whatever the standard streams are.
    Terminal,
    /// The standard streams, which are pipes: the pane has no terminal.
    Pipes,
}

impl Wiring {
    fn word(self) -> &'static str {
        match self {
            Wiring::Terminal => "terminal",
            Wiring::Pipes => "pipes",
        }
    }
}

/// Whether this process is the stand-in agent of a test pane: every test but
/// [`stand_in_agent`] then does nothing.
pub fn in_a_pane() -> bool {
    std::env::var_os(STAND_IN).is_some()
}

/// Where the stand-in reads what is typed and writes what it shows.
fn streams() -> (Box<dyn std::io::Read>, Box<dyn std::io::Write>) {
    if std::env::var(STAND_IN).as_deref() == Ok(Wiring::Pipes.word()) {
        return (Box::new(std::io::stdin()), Box::new(std::io::stdout()));
    }
    let (input, output) = match cfg!(windows) {
        true => ("CONIN$", "CONOUT$"),
        false => ("/dev/tty", "/dev/tty"),
    };
    let open = |name: &str| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)
            .unwrap()
    };
    (Box::new(open(input)), Box::new(open(output)))
}

/// Now, in milliseconds of the machine's clock.
fn clock_ms() -> u128 {
    let now = std::time::SystemTime::now();
    now.duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

/// The agent a test pane runs: says it works, and after each line typed to it says what it
/// got, when, and that it waits (or, for the line `work`, that it works). `quit` ends it.
pub fn stand_in_agent() {
    if !in_a_pane() {
        return;
    }
    // The test runner prints its own lines first; each message here is one write, so nothing
    // of theirs lands inside it.
    std::thread::sleep(Duration::from_millis(500));
    let (input, mut out) = streams();
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    let say = |out: &mut Box<dyn std::io::Write>, text: String| {
        out.write_all(text.as_bytes()).unwrap();
        out.flush().unwrap();
    };
    let report = |state: &str| format!("\x1b]7501;state={state}:app=claude\x1b\\");
    let ready = format!(
        "\r\nstand-in ready pane={}\r\nrex={}\r\n",
        var("KEITORA_PANE"),
        var("REX_BLOCK")
    );
    say(&mut out, ready + &report("working"));
    for line in BufReader::new(input).lines() {
        let line = line.unwrap();
        let line = line.trim();
        if line == "quit" {
            return;
        }
        let state = match line {
            "work" => "working",
            _ => "idle",
        };
        let got = format!("got <{line}> at={}.\r\n", clock_ms());
        say(&mut out, got + &report(state));
    }
}

/// The server a test runs on.
pub struct Server {
    pub endpoint: Endpoint,
    pub wiring: Wiring,
}

/// A lane folder and the stand-in agent under an agent CLI's name.
pub struct World {
    _tmp: tempfile::TempDir,
    pub lane: PathBuf,
    pub agent: PathBuf,
}

pub fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
    let lane = root.join("alpha");
    let tools = root.join("tools");
    std::fs::create_dir_all(&lane).unwrap();
    std::fs::create_dir_all(&tools).unwrap();
    let agent = tools.join(if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    });
    std::fs::copy(std::env::current_exe().unwrap(), &agent).unwrap();
    World {
        _tmp: tmp,
        lane,
        agent,
    }
}

pub fn pane_vars() -> Vec<(String, OsString)> {
    vec![("KEITORA_PANE".to_owned(), OsString::from("1"))]
}

/// A host for the home tagged `ktest-<this process>-<name>`, which ends every session of that
/// home when dropped.
pub struct Home(pub Arc<RexHost>);

impl Home {
    pub fn new(server: &Server, w: &World, name: &str) -> Home {
        Home::noting(server, w, name, None)
    }

    /// [`Home::new`] for a home that notes the server's run in `mark`, as a real home does.
    pub fn noting(server: &Server, w: &World, name: &str, mark: Option<PathBuf>) -> Home {
        let vars: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let rules = keitora_live::sessions::rules::platform::current();
        let spec = RexSpec {
            rules,
            tag: format!("ktest-{}-{name}", std::process::id()),
            earlier_tags: Vec::new(),
            server_mark: mark,
            // A server in this process runs no shell: off Windows, where the panes' shell is
            // the user's own, any the rules take will do.
            shell: match (server.wiring, cfg!(windows)) {
                (Wiring::Pipes, false) => PathBuf::from("/bin/bash"),
                _ => rules.shell(&vars).unwrap(),
            },
            utf8: true,
            allowed: vec![w.lane.clone()],
            update_home: None,
            forbidden: Vec::new(),
            base_env: vec![(STAND_IN.to_owned(), server.wiring.word().to_owned())],
            pane_vars: pane_vars(),
            cli_dir: None,
        };
        Home(Arc::new(
            RexHost::new(server.endpoint.clone(), spec).unwrap(),
        ))
    }
}

impl std::ops::Deref for Home {
    type Target = Arc<RexHost>;
    fn deref(&self) -> &Arc<RexHost> {
        &self.0
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if let Err(e) = self.0.stop() {
            eprintln!("a test home's sessions were not ended: {e}");
        }
    }
}

pub fn screen_with(host: &RexHost, pane: &HostPane, text: &str) -> String {
    wait_for(&format!("`{text}` on the screen"), || {
        host.read(pane, 200).ok().filter(|s| s.contains(text))
    })
}

pub fn a_pane_runs_an_agent_that_is_read_typed_to_and_closed(server: &Server) {
    if in_a_pane() {
        return;
    }
    let w = world();
    let host = Home::new(server, &w, "run");
    let status = host.start().unwrap();
    assert!(status.running);
    assert_eq!(status.how, HostStart::Started);
    assert!(status.pid.is_some());
    assert!(status.version.unwrap().starts_with("rex"));

    let pane = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    assert_eq!(host.list().unwrap(), std::slice::from_ref(&pane));
    assert_eq!(host.agents().unwrap()[0].agent, None, "only a shell yet");
    host.run_agent(&pane, &w.agent, AgentArgs::none()).unwrap();

    // The pane's variables reached the program, and rex's own were left alone.
    let rex = format!("rex={}", pane.terminal_id);
    let screen = screen_with(&host, &pane, &rex);
    assert!(screen.contains("stand-in ready pane=1"), "{screen}");

    let procs = host.processes(&pane).unwrap();
    assert!(procs.shell_pid.is_some());
    let named_claude = procs.pids.iter().any(|&pid| {
        let image = host.image_of(pid).map(|i| i.image.to_lowercase());
        image.is_some_and(|i| i.contains("claude"))
    });
    assert!(named_claude, "{procs:?}");

    let working = wait_for("the agent at work", || {
        let all = host.agents().unwrap();
        (all[0].agent_status == "working").then(|| all[0].clone())
    });
    assert_eq!(working.agent.as_deref(), Some("claude"));
    assert_eq!(working.pane_id, pane.pane_id);
    assert_eq!(working.terminal_id, pane.terminal_id);
    assert!(!working.launch_pending);
    assert_eq!(working.completion_seq, None);

    host.send_text(&pane, "hello there").unwrap();
    host.send_keys(&pane, PaneKey::Enter).unwrap();
    screen_with(&host, &pane, "got <hello there>");
    let idle = wait_for("the agent waiting", || {
        let all = host.agents().unwrap();
        (all[0].agent_status == "idle").then(|| all[0].clone())
    });
    assert_eq!(idle.agent.as_deref(), Some("claude"));
    assert!(idle.state_change_seq > working.state_change_seq);
    assert!(idle.completion_seq.is_some());
    assert!(matches!(
        host.send_text(&pane, "-not typed"),
        Err(HostError::Refused(_))
    ));

    host.close(&pane).unwrap();
    assert_eq!(host.list().unwrap(), []);
    assert_eq!(host.agents().unwrap(), []);
    assert!(host.read(&pane, 5).is_err());
}

pub fn a_pane_whose_agent_ends_leaves_the_list(server: &Server) {
    if in_a_pane() {
        return;
    }
    let w = world();
    let host = Home::new(server, &w, "ends");
    host.start().unwrap();
    let pane = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    host.run_agent(&pane, &w.agent, AgentArgs::none()).unwrap();
    screen_with(&host, &pane, "stand-in ready");
    // The agent ends, and with it the shell its line was typed into.
    host.send_keys(&pane, PaneKey::CtrlC).unwrap();
    wait_for("the pane's end", || {
        host.list().unwrap().is_empty().then_some(())
    });
    assert_eq!(host.agents().unwrap(), []);
    assert_eq!(host.close(&pane), Ok(()));
}

pub fn a_second_host_adopts_and_a_stop_ends_only_its_own_homes_sessions(server: &Server) {
    if in_a_pane() {
        return;
    }
    let w = world();
    let first = Home::new(server, &w, "adopt");
    let other_home = Home::new(server, &w, "other");
    assert_eq!(first.start().unwrap().how, HostStart::Started);
    let a = first.create(&w.lane, &pane_vars(), None).unwrap();
    let b = first.create(&w.lane, &pane_vars(), None).unwrap();
    other_home.start().unwrap();
    let theirs = other_home.create(&w.lane, &pane_vars(), None).unwrap();
    first.close(&b).unwrap();

    // Another run of the app on the first home.
    let second = Home::new(server, &w, "adopt");
    assert_eq!(second.start().unwrap().how, HostStart::Adopted);
    let saved = [a.clone(), b.clone(), theirs.clone()];
    assert_eq!(second.adopt(&saved).unwrap(), std::slice::from_ref(&a));
    second.send_text(&a, "echo adopted").unwrap();
    second.send_keys(&a, PaneKey::Enter).unwrap();
    screen_with(&second, &a, "adopted");
    // Another home's pane is not this home's to type into or close.
    assert!(matches!(
        second.send_text(&theirs, "echo no"),
        Err(HostError::Refused(_))
    ));
    assert!(matches!(second.close(&theirs), Err(HostError::Refused(_))));

    second.stop().unwrap();
    assert_eq!(first.list().unwrap(), []);
    assert_eq!(other_home.list().unwrap(), [theirs]);
    assert_eq!(second.start().unwrap().how, HostStart::Started);
}

/// What the agent reports to rex is in the host's agent list as soon as rex tells of it: the
/// host says so through its change messages, and no look at the list is needed to find out.
/// Prints how long each report took to show.
pub fn a_report_shows_in_the_agent_list_without_waiting_for_a_look(server: &Server) {
    if in_a_pane() {
        return;
    }
    /// Far under the 2.5 s between two looks of the app's poll.
    const SOON_MS: u128 = 1000;
    let w = world();
    let host = Home::new(server, &w, "soon");
    host.start().unwrap();
    let woke = host.changes().expect("the rex host tells of changes");
    let pane = host.create(&w.lane, &pane_vars(), Some(&w.agent)).unwrap();
    host.run_agent(&pane, &w.agent, AgentArgs::none()).unwrap();
    // Each look is taken only when the host said something changed.
    let shows = |want: &str| -> u128 {
        loop {
            let all = host.agents().unwrap();
            if all.first().is_some_and(|a| a.agent_status == want) {
                return clock_ms();
            }
            woke.recv_timeout(PATIENCE)
                .unwrap_or_else(|_| panic!("the host never told of `{want}`"));
        }
    };
    shows("working");
    let mut took = Vec::new();
    for round in 0..5 {
        for (line, want) in [
            (format!("rest{round}"), "idle"),
            ("work".to_owned(), "working"),
        ] {
            // `work` is typed each round: only its answer from this round counts.
            let before = clock_ms();
            host.send_text(&pane, &line).unwrap();
            host.send_keys(&pane, PaneKey::Enter).unwrap();
            let seen = shows(want);
            let said = wait_for("the agent's own time", || {
                let screen = host.read(&pane, 200).ok()?;
                let mark = format!("got <{line}> at=");
                let times = screen.rmatch_indices(&mark).filter_map(|(at, _)| {
                    let rest = &screen[at + mark.len()..];
                    rest[..rest.find('.')?].parse::<u128>().ok()
                });
                times.into_iter().find(|&t| t >= before)
            });
            took.push(seen.saturating_sub(said));
        }
    }
    // A look with nothing new asks the server nothing: it costs no call.
    let quiet = Instant::now();
    for _ in 0..100 {
        host.agents().unwrap();
    }
    let quiet = quiet.elapsed() / 100;
    took.sort_unstable();
    eprintln!(
        "report to agent list, ms: {took:?} (median {}, worst {}); a quiet look takes {quiet:?}",
        took[took.len() / 2],
        took[took.len() - 1]
    );
    assert!(took[took.len() - 1] < SOON_MS, "{took:?}");
    assert!(quiet < Duration::from_millis(5), "{quiet:?}");
}
