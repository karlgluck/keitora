//! The live Locks Surface: what the `syslockrun` tool says about the machine's locks.

use std::sync::Arc;
use std::time::Duration;

use futures::future::{self, FutureExt};
use keitora_core::deps::{Proc, ProcError, ProcSpec, RealProc};
use keitora_surfaces::machine_locks::{parse_status, Locks, MachineLocks};
use keitora_surfaces::BackendFuture;

use crate::real::on_thread;

/// The tool, found on the `PATH`.
const TOOL: &str = "syslockrun";
/// The tool only reads a few small files; one that takes longer is not answering.
const TIMEOUT: Duration = Duration::from_secs(5);

/// Asks the tool on a thread of its own, so a slow answer holds up nothing else.
pub struct LiveLocks {
    /// Off on a home that must not read the machine's state (a Test home).
    look: bool,
    proc: Arc<dyn Proc>,
}

impl LiveLocks {
    pub fn new(look: bool) -> LiveLocks {
        LiveLocks {
            look,
            proc: Arc::new(RealProc),
        }
    }
}

/// One line of why the tool's answer could not be used.
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("it gave no reason")
        .to_string()
}

/// Runs `syslockrun status --json` and reads its answer.
pub(crate) fn read(proc: &dyn Proc) -> MachineLocks {
    let spec = ProcSpec::new(TOOL, &["status", "--json"]);
    match proc.run(&spec, TIMEOUT, &mut |_| {}) {
        Err(ProcError::NotFound) => MachineLocks::NotInstalled,
        Err(e) => MachineLocks::Unreadable(e.to_string()),
        Ok(out) if !out.success() => MachineLocks::Unreadable(first_line(&out.stderr)),
        Ok(out) => match parse_status(&out.stdout) {
            Ok(resources) => MachineLocks::Known(resources),
            Err(e) => MachineLocks::Unreadable(e),
        },
    }
}

impl Locks for LiveLocks {
    fn machine_locks(&self) -> BackendFuture<MachineLocks> {
        if !self.look {
            return future::ready(Ok(MachineLocks::NotInstalled)).boxed();
        }
        let proc = Arc::clone(&self.proc);
        on_thread(move || Ok(read(proc.as_ref())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_core::deps::fakes::{ok, FakeProc};
    use keitora_core::deps::ProcOutput;

    #[test]
    fn the_tools_answer_becomes_the_known_locks() {
        let proc = FakeProc::new(|_| {
            Ok(ok(
                r#"{"resources":[{"name":"ubt","limit":null,"holders":[{"pid":7,"mode":"alone","command":"build.bat","cwd":"D:/repos/proj","since":100,"seconds":3}],"waiters":[]}]}"#,
            ))
        });
        let MachineLocks::Known(resources) = read(&proc) else {
            panic!("expected the locks to be known");
        };
        assert_eq!(resources[0].name, "ubt");
        assert_eq!(resources[0].holders[0].pid, 7);

        let (spec, timeout) = proc.calls()[0].clone();
        assert_eq!(spec.program.to_string_lossy(), "syslockrun");
        assert_eq!(spec.args, ["status", "--json"]);
        assert_eq!(timeout, TIMEOUT);
    }

    #[test]
    fn a_missing_tool_is_not_an_error() {
        let proc = FakeProc::new(|_| Err(ProcError::NotFound));
        assert_eq!(read(&proc), MachineLocks::NotInstalled);
    }

    #[test]
    fn an_answer_that_cannot_be_used_says_why() {
        let slow = FakeProc::new(|_| Err(ProcError::Timeout));
        assert_eq!(read(&slow), MachineLocks::Unreadable("timed out".into()));

        let refused = FakeProc::new(|_| {
            Ok(ProcOutput {
                code: Some(125),
                stdout: String::new(),
                stderr: "\nsyslockrun: status takes only --json\nTry 'syslockrun --help'.\n".into(),
            })
        });
        assert_eq!(
            read(&refused),
            MachineLocks::Unreadable("syslockrun: status takes only --json".into())
        );

        let garbled = FakeProc::new(|_| Ok(ok("not json")));
        assert!(matches!(read(&garbled), MachineLocks::Unreadable(_)));
    }

    #[test]
    fn a_home_that_must_not_look_never_runs_the_tool() {
        let proc = Arc::new(FakeProc::new(|_| Ok(ok(r#"{"resources":[]}"#))));
        let locks = LiveLocks {
            look: false,
            proc: proc.clone(),
        };
        let read = futures::executor::block_on(locks.machine_locks());
        assert_eq!(read, Ok(MachineLocks::NotInstalled));
        assert!(proc.calls().is_empty());

        let locks = LiveLocks { look: true, proc };
        let read = futures::executor::block_on(locks.machine_locks());
        assert_eq!(read, Ok(MachineLocks::Known(vec![])));
    }
}
