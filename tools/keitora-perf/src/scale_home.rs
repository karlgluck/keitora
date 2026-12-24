//! `--live scale-home`: the scale Test home, its sessions on a rex server.
//!
//! Every app run of a scale-home suite (and its churn child) starts in a cleared
//! environment: [`Command::env_clear`], then the Test home's own launch environment, then
//! `KEITORA_SERVER_LIFE=kill-on-close` and the rex server's address
//! (`KEITORA_REX_ENDPOINT`). Nothing of this process's passes, so no variable of the shell
//! the runner sits in can point the app at another server or the user's own config. The app
//! gets the suite's arguments, then `--home <root>` and (for the measured run)
//! `--perf-out <file>`.
//!
//! The rex server is the test one by default ([`FakeRex`]: `keitora-rex`'s `fake-rex`
//! example, started here in the Test home's environment and ended with the run), or the one
//! a person names with `--rex-endpoint` (the runner never starts, stops or configures that
//! one; the home's sessions on it carry the Test home's own label).
//!
//! Two refusals stand in front of it, both before any app run: the Test home's rails and a
//! registry of exactly the scale world's projects, and a rex server to run on.

use std::ffi::{OsStr, OsString};
use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use keitora_test_home::TestHome;

use crate::suites::{all_groups, SCALE};

/// What the app's end does to the sessions it started: on a scale-home run, they go too.
pub const SERVER_LIFE: (&str, &str) = ("KEITORA_SERVER_LIFE", "kill-on-close");

/// The variable that tells a run on a Test home where its rex server listens.
pub const REX_ENDPOINT_ENV: &str = "KEITORA_REX_ENDPOINT";

/// The address in the line `rex server status` (and the test server) prints it on,
/// `endpoint: <address>`; `None` for any other line.
pub fn endpoint_of(line: &str) -> Option<String> {
    let address = line.trim().strip_prefix("endpoint:")?.trim();
    (!address.is_empty()).then(|| address.to_string())
}

/// The test rex server a scale-home run starts when no server is named: `flag`
/// (`--fake-rex`), else `examples/fake-rex` beside `exe` (this runner's own executable),
/// where a build of `keitora-rex`'s example in the runner's profile puts it. The file must
/// be there; a miss names the path tried and how to get one.
pub fn fake_rex_program(
    flag: Option<&Path>,
    exe: &Path,
    is_file: impl Fn(&Path) -> bool,
) -> Result<PathBuf, String> {
    let p = match flag {
        Some(p) => p.to_path_buf(),
        None => exe
            .parent()
            .unwrap_or(Path::new(""))
            .join("examples")
            .join(format!("fake-rex{}", std::env::consts::EXE_SUFFIX)),
    };
    if is_file(&p) {
        Ok(p)
    } else {
        Err(format!(
            "--live scale-home: no test rex server at {} (scripts/perf.ps1 builds it: cargo \
             build --release -p keitora-rex --features test-support --example fake-rex), and \
             no --rex-endpoint names a running one",
            p.display()
        ))
    }
}

/// The test rex server, started for one runner and ended with it. Its terminals' programs
/// inherit its environment, so it is given the Test home's and nothing else.
pub struct FakeRex {
    child: Child,
    endpoint: String,
}

impl FakeRex {
    /// Start `program` in exactly `env` and read where it listens from its first line.
    pub fn start(program: &Path, env: &[(OsString, OsString)]) -> Result<FakeRex, String> {
        FakeRex::start_with(program, env, Stdio::inherit())
    }

    /// [`FakeRex::start`], with what the program writes to its error stream going to `errors`.
    fn start_with(
        program: &Path,
        env: &[(OsString, OsString)],
        errors: Stdio,
    ) -> Result<FakeRex, String> {
        let mut child = command(program, &["--stay".into()], env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(errors)
            .spawn()
            .map_err(|e| format!("can't start {}: {e}", program.display()))?;
        let mut line = String::new();
        let read = child
            .stdout
            .take()
            .map(std::io::BufReader::new)
            .map(|mut out| out.read_line(&mut line));
        match (read, endpoint_of(&line)) {
            (Some(Ok(_)), Some(endpoint)) => Ok(FakeRex { child, endpoint }),
            _ => {
                // Ours, and of no use: end it before saying so.
                let _ = child.kill();
                let _ = child.wait();
                Err(format!(
                    "the test rex server {} named no endpoint (it said {line:?})",
                    program.display()
                ))
            }
        }
    }

    /// Where it listens, as `KEITORA_REX_ENDPOINT` takes it.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

impl Drop for FakeRex {
    fn drop(&mut self) {
        // The process this runner started, by its own handle; its terminals end with it.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Refuse a registry that is not exactly the scale world's projects (`proj-01` on).
pub fn check_scale_registry(keys: &[String], root: &Path) -> Result<(), String> {
    let mut have: Vec<&str> = keys.iter().map(String::as_str).collect();
    have.sort_unstable();
    let want = all_groups(SCALE);
    if have == want.split(',').collect::<Vec<_>>() {
        Ok(())
    } else {
        Err(format!(
            "{} is not a scale Test home (its registry holds {}): build it with \
             `keitora-test-home create --world scale <DIR>`",
            root.display(),
            if keys.is_empty() {
                "no projects".to_string()
            } else {
                keys.join(", ")
            }
        ))
    }
}

/// Whether `key` may never reach a scale-home child from the launch environment: the XDG
/// base-directory variables (they could point the app at the user's own config), and the
/// two the runner sets itself.
fn withheld(key: &OsStr) -> bool {
    let k = key.to_string_lossy().to_ascii_uppercase();
    k.starts_with("XDG_") || k == REX_ENDPOINT_ENV || k == SERVER_LIFE.0
}

/// A scale-home child's whole environment from the Test home's launch environment:
/// without any `XDG_*`, plus [`SERVER_LIFE`] and, once there is a server, the address
/// `rex_endpoint` ([`REX_ENDPOINT_ENV`]).
pub fn child_env(
    launch_env: Vec<(OsString, OsString)>,
    rex_endpoint: Option<&str>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = launch_env
        .into_iter()
        .filter(|(k, _)| !withheld(k))
        .collect();
    env.push((SERVER_LIFE.0.into(), SERVER_LIFE.1.into()));
    if let Some(endpoint) = rex_endpoint {
        env.push((REX_ENDPOINT_ENV.into(), endpoint.into()));
    }
    env
}

/// A scale-home app run's arguments: the suite's, then `--home <root>`, and
/// `--perf-out <out>` for a measured run.
pub fn harness_args(suite_args: &[String], root: &Path, out: Option<&Path>) -> Vec<OsString> {
    let mut a: Vec<OsString> = suite_args.iter().map(OsString::from).collect();
    a.push("--home".into());
    a.push(root.as_os_str().to_owned());
    if let Some(out) = out {
        a.push("--perf-out".into());
        a.push(out.as_os_str().to_owned());
    }
    a
}

/// `program` with `args`, in exactly `env` and nothing else.
pub fn command(program: &Path, args: &[OsString], env: &[(OsString, OsString)]) -> Command {
    let mut c = Command::new(program);
    c.env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .args(args);
    c
}

/// The churn child's arguments: `churn --per-sec N --seconds S <root>`.
pub fn churn_args(per_sec: u32, seconds: u64, root: &Path) -> Vec<OsString> {
    vec![
        "churn".into(),
        "--per-sec".into(),
        per_sec.to_string().into(),
        "--seconds".into(),
        seconds.to_string().into(),
        root.as_os_str().to_owned(),
    ]
}

/// `keitora-test-home` beside `exe` (this runner's own executable): the churn's program.
pub fn churn_program(exe: &Path, is_file: impl Fn(&Path) -> bool) -> Result<PathBuf, String> {
    let p = exe
        .parent()
        .unwrap_or(Path::new(""))
        .join(format!("keitora-test-home{}", std::env::consts::EXE_SUFFIX));
    if is_file(&p) {
        Ok(p)
    } else {
        Err(format!(
            "--churn: no keitora-test-home at {} (scripts/perf.ps1 builds it when given --churn)",
            p.display()
        ))
    }
}

/// An opened scale home: the Test home (its rails passed, its registry the scale world's)
/// and, once [`ScaleHome::on`] names it, the rex server every run's sessions go to.
pub struct ScaleHome {
    home: TestHome,
    rex_endpoint: Option<String>,
}

impl ScaleHome {
    /// Open `dir` as a scale home, with no server yet.
    pub fn open(dir: &Path) -> Result<ScaleHome, String> {
        let home = TestHome::open(dir)?;
        check_scale_registry(&home.registry_keys()?, home.root())?;
        Ok(ScaleHome {
            home,
            rex_endpoint: None,
        })
    }

    /// This home with its runs' sessions on the rex server at `endpoint`.
    pub fn on(self, endpoint: &str) -> ScaleHome {
        ScaleHome {
            rex_endpoint: Some(endpoint.to_string()),
            ..self
        }
    }

    pub fn root(&self) -> &Path {
        self.home.root()
    }

    /// The child environment, rebuilt (and the home's rails rechecked) for each run.
    pub fn env(&self) -> Result<Vec<(OsString, OsString)>, String> {
        Ok(child_env(
            self.home.launch_env()?,
            self.rex_endpoint.as_deref(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suites::{live_suites, run_steps, Source, Step, SCALE_HOME_RESUME};
    use std::collections::HashSet;

    #[test]
    fn the_endpoint_is_read_from_the_status_line_alone() {
        assert_eq!(
            endpoint_of("endpoint: npipe:////./pipe/keitora-fake-rex-42\r\n").as_deref(),
            Some("npipe:////./pipe/keitora-fake-rex-42")
        );
        assert_eq!(
            endpoint_of("  endpoint:unix:///tmp/x.sock").as_deref(),
            Some("unix:///tmp/x.sock")
        );
        for other in [
            "",
            "endpoint:",
            "endpoint:   ",
            "state: running",
            "fake-rex: no",
        ] {
            assert_eq!(endpoint_of(other), None, "{other:?}");
        }
    }

    #[test]
    fn the_test_rex_server_is_the_flagged_one_or_the_example_beside_the_runner() {
        let exe = Path::new("D:/scratch/target/release/keitora-perf.exe");
        let all = |_: &Path| true;
        let default = fake_rex_program(None, exe, all).unwrap();
        assert_eq!(
            default,
            Path::new("D:/scratch/target/release/examples")
                .join(format!("fake-rex{}", std::env::consts::EXE_SUFFIX))
        );
        let flag = Path::new("D:/scratch/bin/fake-rex.exe");
        assert_eq!(fake_rex_program(Some(flag), exe, all).unwrap(), flag);
        // A miss is a broken run that names the path tried and both ways out.
        let none = |_: &Path| false;
        for flag in [None, Some(flag)] {
            let e = fake_rex_program(flag, exe, none).unwrap_err();
            let tried = flag.map_or(default.clone(), Path::to_path_buf);
            assert!(e.contains(&tried.display().to_string()), "{e}");
            assert!(
                e.contains("--example fake-rex") && e.contains("--rex-endpoint"),
                "{e}"
            );
        }
    }

    /// A program that names no endpoint is ended and refused, never left running.
    #[test]
    fn a_test_rex_server_that_names_no_endpoint_is_refused() {
        let me = std::env::current_exe().unwrap();
        // This test binary, given `--stay`, names no endpoint: it only complains about the
        // option, which is kept out of the test run's output.
        let e = FakeRex::start_with(&me, &[], Stdio::null())
            .err()
            .expect("no endpoint line");
        assert!(e.contains("named no endpoint"), "{e}");
        let gone = Path::new("D:/scratch/none/fake-rex.exe");
        assert!(FakeRex::start(gone, &[]).is_err());
    }

    #[test]
    fn scale_home_env_has_the_contract_and_no_xdg_or_other_server() {
        let th = TestHome::temp(&keitora_surfaces::world::World::standard());
        let mut launch = th.launch_env().unwrap();
        // What a careless launch environment could carry: none of it passes.
        for k in ["XDG_CONFIG_HOME", "Xdg_Data_Home", REX_ENDPOINT_ENV] {
            launch.push((k.into(), "D:/scratch/x".into()));
        }
        launch.push((SERVER_LIFE.0.into(), "detach".into()));
        let endpoint = "npipe:////./pipe/keitora-fake-rex-42";
        let env = child_env(launch.clone(), Some(endpoint));
        let keys: Vec<String> = env
            .iter()
            .map(|(k, _)| k.to_string_lossy().to_ascii_uppercase())
            .collect();
        assert!(keys.iter().all(|k| !k.starts_with("XDG_")), "{keys:?}");
        let values = |name: &str| -> Vec<OsString> {
            env.iter()
                .filter(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
                .collect()
        };
        assert_eq!(values(SERVER_LIFE.0), vec![OsString::from("kill-on-close")]);
        // Only the runner's own server is named, and none before there is one.
        assert_eq!(values(REX_ENDPOINT_ENV), vec![OsString::from(endpoint)]);
        assert!(child_env(launch.clone(), None)
            .iter()
            .all(|(k, _)| k != REX_ENDPOINT_ENV));
        // Everything else of the home's own environment is kept, as it was.
        for (k, v) in th
            .launch_env()
            .unwrap()
            .into_iter()
            .filter(|(k, _)| !withheld(k))
        {
            assert!(env.contains(&(k.clone(), v)), "{k:?}");
        }
        // And the command carries exactly that environment, with nothing inherited.
        let c = command(Path::new("D:/scratch/keitora-harness.exe"), &[], &env);
        let set: HashSet<_> = c.get_envs().map(|(k, _)| k.to_owned()).collect();
        assert_eq!(set.len(), env.len());
    }

    #[test]
    fn scale_home_args_order_is_suite_args_home_out() {
        let suite = vec![
            "perf".to_string(),
            "startup".into(),
            "--view".into(),
            "rail".into(),
        ];
        let root = Path::new("D:/scratch/scale");
        let out = Path::new("D:/scratch/out/run-1.json");
        let a = harness_args(&suite, root, Some(out));
        let want: Vec<OsString> = [
            "perf",
            "startup",
            "--view",
            "rail",
            "--home",
            "D:/scratch/scale",
            "--perf-out",
            "D:/scratch/out/run-1.json",
        ]
        .map(OsString::from)
        .to_vec();
        assert_eq!(a, want);
        // A prepare run has no report.
        assert_eq!(harness_args(&suite, root, None), want[..6].to_vec());
        assert_eq!(
            churn_args(4, 180, root),
            [
                "churn",
                "--per-sec",
                "4",
                "--seconds",
                "180",
                "D:/scratch/scale"
            ]
            .map(OsString::from)
            .to_vec()
        );
    }

    #[test]
    fn registry_must_hold_exactly_eleven_projects() {
        let root = Path::new("D:/scratch/scale");
        let keys = |n: usize| -> Vec<String> { (1..=n).map(|i| format!("proj-{i:02}")).collect() };
        assert!(check_scale_registry(&keys(11), root).is_ok());
        let mut shuffled = keys(11);
        shuffled.reverse();
        assert!(check_scale_registry(&shuffled, root).is_ok());
        for bad in [
            keys(10),
            keys(12),
            vec![],
            vec!["proj".to_string(), "other-proj".into()],
            {
                let mut k = keys(10);
                k.push("proj-1".into());
                k
            },
        ] {
            let e = check_scale_registry(&bad, root).unwrap_err();
            assert!(
                e.contains("keitora-test-home create --world scale <DIR>"),
                "{e}"
            );
        }
        // A real (non-scale) Test home is refused the same way.
        let th = TestHome::temp(&keitora_surfaces::world::World::standard());
        let e = ScaleHome::open(th.root())
            .err()
            .expect("a standard home is not a scale home");
        assert!(e.contains("--world scale"), "{e}");
    }

    #[test]
    fn prepare_runs_first_and_a_failing_prepare_is_a_broken_run() {
        let resume = live_suites(Source::ScaleHome)
            .into_iter()
            .find(|s| s.name == SCALE_HOME_RESUME)
            .unwrap();
        let mut seen: Vec<String> = Vec::new();
        let code = run_steps(&resume, |step| {
            seen.push(match step {
                Step::Prepare(a) => format!("prepare {}", a.join(" ")),
                Step::Measured => "measured".into(),
            });
            Ok(Some(0))
        })
        .unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(
            seen,
            vec![
                "prepare perf resume --phase seed --sessions 12".to_string(),
                "measured".into()
            ]
        );
        // A prepare that fails (or a signal ends) stops the run before the measured one.
        for bad in [Some(1), None] {
            let mut measured = false;
            let e = run_steps(&resume, |step| {
                Ok(match step {
                    Step::Prepare(_) => bad,
                    Step::Measured => {
                        measured = true;
                        Some(0)
                    }
                })
            })
            .unwrap_err();
            assert!(e.contains("broken") && e.contains("prepare"), "{e}");
            assert!(!measured);
        }
        // A suite with no prepare runs only the measured run, and gives its code.
        let plain = live_suites(Source::ScaleHome).remove(0);
        let mut steps = 0;
        assert_eq!(
            run_steps(&plain, |s| {
                steps += 1;
                assert_eq!(s, Step::Measured);
                Ok(Some(3))
            })
            .unwrap(),
            Some(3)
        );
        assert_eq!(steps, 1);
    }

    #[test]
    fn churn_program_sits_beside_the_runner() {
        let exe = Path::new("D:/scratch/target/release/keitora-perf.exe");
        let e = churn_program(exe, |_| false).unwrap_err();
        assert!(e.contains("keitora-test-home"), "{e}");
        let p = churn_program(exe, |_| true).unwrap();
        assert_eq!(p.parent(), exe.parent());
    }
}
