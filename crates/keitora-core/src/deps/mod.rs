//! The external tools Keitora shells out to, looked at and never installed: the small
//! [`Proc`] trait their probes run through (so tests never spawn), a `--version` read, and
//! the tool report in [`doctor`].

pub mod doctor;

use std::fmt;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// One child process to run. The environment is inherited, minus `env_remove`, plus
/// `env_set`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env_remove: Vec<String>,
    pub env_set: Vec<(String, String)>,
}

impl ProcSpec {
    /// The command [`RealProc`] spawns for this spec (its stdio not yet set).
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        for k in &self.env_remove {
            cmd.env_remove(k);
        }
        for (k, v) in &self.env_set {
            cmd.env(k, v);
        }
        crate::procs::hide_window(&mut cmd);
        cmd
    }

    pub fn new(program: impl Into<PathBuf>, args: &[&str]) -> Self {
        ProcSpec {
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            ..ProcSpec::default()
        }
    }
}

/// A finished child process.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcOutput {
    /// `None` when the process was ended by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl ProcOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcError {
    /// The program does not exist.
    NotFound,
    /// Any other spawn or wait failure (access denied, policy blocks, ...).
    Spawn(String),
    /// Still running at the deadline; it was killed.
    Timeout,
}

impl fmt::Display for ProcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcError::NotFound => f.write_str("program not found"),
            ProcError::Spawn(m) => write!(f, "could not run: {m}"),
            ProcError::Timeout => f.write_str("timed out"),
        }
    }
}

/// Run a child to completion under a deadline, behind a trait so tests never spawn.
pub trait Proc: Send + Sync {
    /// Run `spec`, calling `on_line` for every stdout/stderr line as it arrives, and
    /// return the exit code and full output. Killed at `timeout`.
    fn run(
        &self,
        spec: &ProcSpec,
        timeout: Duration,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<ProcOutput, ProcError>;
}

/// How long a `--version` probe may take.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(15);

/// Why a binary's `--version` could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionError {
    Run(ProcError),
    /// Ran but exited non-zero.
    Exit(Option<i32>),
    /// Ran but printed no recognisable version.
    Unparseable(String),
}

impl fmt::Display for VersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VersionError::Run(e) => write!(f, "--version failed: {e}"),
            VersionError::Exit(Some(c)) => write!(f, "--version exited with code {c}"),
            VersionError::Exit(None) => f.write_str("--version was terminated"),
            VersionError::Unparseable(out) => write!(f, "--version printed {out:?}"),
        }
    }
}

/// A version from either a bare `x.y.z` or a prefixed form such as `tool 0.9.3` (what a
/// `--version` prints). The first whitespace-separated token that parses as semver wins; a
/// leading `v` and trailing punctuation are tolerated. `None` when nothing parses.
pub fn parse_version(s: &str) -> Option<semver::Version> {
    s.split_whitespace().find_map(|tok| {
        let tok = tok.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')' | '"'));
        let tok = tok.strip_prefix('v').unwrap_or(tok);
        semver::Version::parse(tok).ok()
    })
}

/// Run `<exe> --version` and parse it. Returns the version and the trimmed output.
pub fn binary_version(
    proc_: &dyn Proc,
    exe: &Path,
) -> Result<(semver::Version, String), VersionError> {
    let out = proc_
        .run(
            &ProcSpec::new(exe, &["--version"]),
            VERSION_TIMEOUT,
            &mut |_| {},
        )
        .map_err(VersionError::Run)?;
    if !out.success() {
        return Err(VersionError::Exit(out.code));
    }
    let text = out.stdout.trim().to_string();
    match parse_version(&text) {
        Some(v) => Ok((v, text)),
        None => Err(VersionError::Unparseable(text)),
    }
}

/// The real [`Proc`]: `std::process` with the console window hidden on Windows.
pub struct RealProc;

/// Poll interval while waiting for output or exit.
const PROC_POLL: Duration = Duration::from_millis(50);
/// How long to keep draining pipes after the child exited (a grandchild may hold them).
const PROC_DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Read `pipe` line by line on its own thread, sending `(is_stdout, line)`.
fn pipe_lines(
    pipe: Option<impl Read + Send + 'static>,
    is_stdout: bool,
    tx: mpsc::Sender<(bool, String)>,
) {
    let Some(pipe) = pipe else { return };
    std::thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    let line = line.trim_end_matches(['\n', '\r']).to_string();
                    if tx.send((is_stdout, line)).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

/// Append one captured line to the right stream of `out`.
fn record_line(out: &mut ProcOutput, is_stdout: bool, line: &str) {
    let dst = if is_stdout {
        &mut out.stdout
    } else {
        &mut out.stderr
    };
    dst.push_str(line);
    dst.push('\n');
}

impl Proc for RealProc {
    fn run(
        &self,
        spec: &ProcSpec,
        timeout: Duration,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<ProcOutput, ProcError> {
        let mut cmd = spec.command();
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => ProcError::NotFound,
            _ => ProcError::Spawn(e.to_string()),
        })?;
        let (tx, rx) = mpsc::channel();
        pipe_lines(child.stdout.take(), true, tx.clone());
        pipe_lines(child.stderr.take(), false, tx);

        let mut out = ProcOutput::default();
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Ok((is_stdout, line)) = rx.recv_timeout(PROC_POLL) {
                on_line(&line);
                record_line(&mut out, is_stdout, &line);
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ProcError::Spawn(e.to_string()));
                }
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProcError::Timeout);
            }
        };
        let drain_until = Instant::now() + PROC_DRAIN_GRACE;
        while let Some(left) = drain_until.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok((is_stdout, line)) => {
                    on_line(&line);
                    record_line(&mut out, is_stdout, &line);
                }
                Err(_) => break,
            }
        }
        out.code = status.code();
        Ok(out)
    }
}

/// A test double for [`Proc`].
#[cfg(any(test, feature = "test-support"))]
pub mod fakes {
    use super::*;
    use std::sync::Mutex;

    type Responder = Box<dyn Fn(&ProcSpec) -> Result<ProcOutput, ProcError> + Send + Sync>;

    /// A [`Proc`] that answers from a closure and records every spec it was asked to
    /// run (with its timeout). Each stdout line is also streamed to `on_line`.
    pub struct FakeProc {
        respond: Responder,
        pub calls: Mutex<Vec<(ProcSpec, Duration)>>,
    }

    impl FakeProc {
        pub fn new(
            respond: impl Fn(&ProcSpec) -> Result<ProcOutput, ProcError> + Send + Sync + 'static,
        ) -> Self {
            FakeProc {
                respond: Box::new(respond),
                calls: Mutex::new(Vec::new()),
            }
        }

        /// Every program answers `--version` with `stdout` and exit 0.
        pub fn version(stdout: &str) -> Self {
            let stdout = stdout.to_string();
            FakeProc::new(move |_| Ok(ok(&stdout)))
        }

        pub fn calls(&self) -> Vec<(ProcSpec, Duration)> {
            self.calls.lock().unwrap().clone()
        }
    }

    /// Exit 0 with `stdout`.
    pub fn ok(stdout: &str) -> ProcOutput {
        ProcOutput {
            code: Some(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    impl Proc for FakeProc {
        fn run(
            &self,
            spec: &ProcSpec,
            timeout: Duration,
            on_line: &mut dyn FnMut(&str),
        ) -> Result<ProcOutput, ProcError> {
            self.calls.lock().unwrap().push((spec.clone(), timeout));
            let out = (self.respond)(spec)?;
            for line in out.stdout.lines() {
                on_line(line);
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::{ok, FakeProc};
    use super::*;

    #[test]
    fn binary_version_table() {
        let exe = Path::new("/opt/x/tool");
        let p = FakeProc::version("tool 0.9.3\n");
        assert_eq!(
            binary_version(&p, exe).unwrap(),
            (semver::Version::new(0, 9, 3), "tool 0.9.3".to_string())
        );
        let (spec, timeout) = p.calls()[0].clone();
        assert_eq!(spec.program, exe);
        assert_eq!(spec.args, ["--version"]);
        assert!(spec.env_remove.is_empty() && spec.env_set.is_empty());
        assert_eq!(timeout, VERSION_TIMEOUT);

        let p = FakeProc::new(|_| {
            Ok(ProcOutput {
                code: Some(1),
                ..ProcOutput::default()
            })
        });
        assert_eq!(binary_version(&p, exe), Err(VersionError::Exit(Some(1))));
        let p = FakeProc::new(|_| Err(ProcError::Spawn("access denied".into())));
        assert!(matches!(
            binary_version(&p, exe),
            Err(VersionError::Run(ProcError::Spawn(_)))
        ));
        let p = FakeProc::new(|_| Ok(ok("usage: tool [opts]")));
        assert!(matches!(
            binary_version(&p, exe),
            Err(VersionError::Unparseable(_))
        ));
    }

    #[test]
    fn a_version_is_read_bare_prefixed_or_decorated() {
        let v = |s: &str| parse_version(s).map(|v| v.to_string());
        assert_eq!(v("1.2.3").as_deref(), Some("1.2.3"));
        assert_eq!(v("tool 0.9.3").as_deref(), Some("0.9.3"));
        assert_eq!(v("tool v2.0.1 (build 7)").as_deref(), Some("2.0.1"));
        assert_eq!(v("\"1.0.0\",").as_deref(), Some("1.0.0"));
        assert_eq!(v("usage: tool"), None);
    }
}
