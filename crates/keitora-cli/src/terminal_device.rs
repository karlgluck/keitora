//! Writing to the terminal an agent runs in from one of its hooks, whose stdout and
//! stderr the agent captures: through the terminal's device, not through a stream.

use std::io;
use std::sync::mpsc;
use std::time::Duration;

/// How long a hook waits for the terminal to take a write. A console blocks its writers
/// while its output is paused, and a hook must not wait for that.
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);

/// Write `bytes` to the agent's terminal, giving up after [`WRITE_TIMEOUT`].
pub fn write(bytes: Vec<u8>) -> io::Result<()> {
    bounded(WRITE_TIMEOUT, move || device::write(&bytes))
}

/// Run `work` on a thread of its own and wait at most `timeout` for it. A thread still
/// at it then is left behind, to end with the process.
fn bounded(
    timeout: Duration,
    work: impl FnOnce() -> io::Result<()> + Send + 'static,
) -> io::Result<()> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let _ = tx.send(work());
    })?;
    rx.recv_timeout(timeout)
        .unwrap_or_else(|e| Err(io::Error::other(format!("the terminal took no write: {e}"))))
}

#[cfg(unix)]
mod device {
    use std::io::{self, Write as _};

    /// The controlling terminal; an agent that starts its hooks in a session of their
    /// own leaves them none, and the open fails.
    pub fn write(bytes: &[u8]) -> io::Result<()> {
        std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/tty")?
            .write_all(bytes)
    }
}

/// Claude Code and Codex start their hooks with `CREATE_NO_WINDOW`, which gives the hook's
/// shell, and this process in it, a new console nobody sees: `CONOUT$` opens there and a
/// write to it succeeds and is lost. The agent's own console is reached by attaching to the
/// agent, the nearest ancestor on another console.
#[cfg(windows)]
mod device {
    use std::collections::HashMap;
    use std::io::{self, Write as _};
    use std::os::windows::io::AsRawHandle as _;

    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        AttachConsole, FreeConsole, GetConsoleMode, GetConsoleProcessList, GetConsoleWindow,
        GetStdHandle, SetConsoleMode, SetStdHandle, ENABLE_PROCESSED_OUTPUT,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    pub fn write(bytes: &[u8]) -> io::Result<()> {
        if is_terminal() {
            return write_console(bytes);
        }
        let shared = console_processes();
        let me = std::process::id();
        let ancestors = ancestors(&parents()?, me, started_at);
        let _restore = Detached::new(shared.iter().copied().find(|&p| p != me));
        for pid in ancestors.into_iter().filter(|p| !shared.contains(p)) {
            // SAFETY: takes no pointer; fails for a process without a console.
            if unsafe { AttachConsole(pid) } == 0 {
                continue;
            }
            // An agent that is itself hidden, one another agent runs as a tool, has no
            // terminal to report to; the one further up shows the other agent.
            return if is_terminal() {
                write_console(bytes)
            } else {
                Ok(())
            };
        }
        Err(io::Error::other("no ancestor process has a console"))
    }

    /// Whether this process's console is a terminal's: a pseudoconsole has a (hidden)
    /// window, one made with `CREATE_NO_WINDOW` has none.
    fn is_terminal() -> bool {
        // SAFETY: takes no arguments; null without a console or a window.
        unsafe { !GetConsoleWindow().is_null() }
    }

    /// Write to the attached console's active screen, with escape sequences on for the
    /// write if the agent has them off (they would show as text otherwise).
    fn write_console(bytes: &[u8]) -> io::Result<()> {
        let mut out = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONOUT$")?;
        let handle = out.as_raw_handle();
        let vt = ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        let mut mode = 0;
        // SAFETY: `handle` is open for the calls and `mode` is a valid out pointer.
        unsafe {
            if GetConsoleMode(handle, &mut mode) == 0 {
                return Err(io::Error::last_os_error());
            }
            if mode & vt == vt {
                return out.write_all(bytes);
            }
            if SetConsoleMode(handle, mode | vt) == 0 {
                return Err(io::Error::last_os_error());
            }
            let written = out.write_all(bytes);
            SetConsoleMode(handle, mode);
            written
        }
    }

    /// Off this process's console until dropped, then back on it, if it still exists: a
    /// hook that goes on (the permission gate) must not stay on the agent's, whose Ctrl-C
    /// would end it. The standard handles are kept as they are.
    struct Detached {
        /// Another process on the console to go back to. Without one the console ended
        /// when this process left it.
        back: Option<u32>,
        std: [(u32, *mut core::ffi::c_void); 3],
    }

    impl Detached {
        fn new(back: Option<u32>) -> Self {
            // SAFETY: none takes a pointer; the handles are only kept and put back.
            unsafe {
                let std = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
                    .map(|which| (which, GetStdHandle(which)));
                FreeConsole();
                Detached { back, std }
            }
        }
    }

    impl Drop for Detached {
        fn drop(&mut self) {
            // SAFETY: as in `new`; the handles are the ones the process had.
            unsafe {
                FreeConsole();
                if let Some(pid) = self.back {
                    AttachConsole(pid);
                }
                for (which, handle) in self.std {
                    SetStdHandle(which, handle);
                }
            }
        }
    }

    /// The processes on this process's console; empty without one.
    fn console_processes() -> Vec<u32> {
        let mut pids = vec![0u32; 64];
        loop {
            // SAFETY: the buffer holds as many entries as the call is told.
            let n = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) };
            let fits = n as usize <= pids.len();
            pids.resize(n as usize, 0);
            if fits {
                return pids;
            }
        }
    }

    /// Every process's parent, by id. A parent may be long gone and its id reused.
    fn parents() -> io::Result<HashMap<u32, u32>> {
        let mut found = HashMap::new();
        // SAFETY: the snapshot is closed below, and `entry` says its own size.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry);
            while more != 0 {
                found.insert(entry.th32ProcessID, entry.th32ParentProcessID);
                more = Process32NextW(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
        }
        Ok(found)
    }

    /// When process `pid` started, in 100 ns ticks; `None` when it can't be asked.
    fn started_at(pid: u32) -> Option<u64> {
        const NEVER: FILETIME = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut other) = (NEVER, [NEVER; 3]);
        let [exit, kernel, user] = &mut other;
        // SAFETY: the handle is closed below and every out pointer is valid.
        let ok = unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let ok = GetProcessTimes(process, &mut created, exit, kernel, user);
            CloseHandle(process);
            ok
        };
        (ok != 0)
            .then(|| u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
    }

    /// `pid`'s ancestors, nearest first. The chain ends at a parent that started after
    /// its child: that is another process under a reused id.
    fn ancestors(
        parents: &HashMap<u32, u32>,
        pid: u32,
        started_at: impl Fn(u32) -> Option<u64>,
    ) -> Vec<u32> {
        let mut chain = Vec::new();
        let (mut child, mut child_start) = (pid, started_at(pid));
        while let Some(&parent) = parents.get(&child) {
            let start = started_at(parent);
            let older = matches!((start, child_start), (Some(p), Some(c)) if p <= c);
            if !older || parent == pid || chain.contains(&parent) {
                break;
            }
            chain.push(parent);
            (child, child_start) = (parent, start);
        }
        chain
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn ancestors_stop_at_a_reused_id_and_at_a_loop() {
            let parents = HashMap::from([(5, 4), (4, 3), (3, 2), (2, 1)]);
            let age = |pid: u32| Some(u64::from(pid));
            assert_eq!(ancestors(&parents, 5, age), [4, 3, 2, 1]);
            // 3 started after its supposed child 4.
            let reused = |pid| if pid == 3 { Some(9) } else { age(pid) };
            assert_eq!(ancestors(&parents, 5, reused), [4]);
            let gone = |pid| if pid == 2 { None } else { age(pid) };
            assert_eq!(ancestors(&parents, 5, gone), [4, 3]);
            let looped = HashMap::from([(5, 4), (4, 5)]);
            assert_eq!(ancestors(&looped, 5, |_| Some(1)), [4]);
        }

        #[test]
        fn this_process_has_a_parent_that_started_before_it() {
            let me = std::process::id();
            assert!(!ancestors(&parents().unwrap(), me, started_at).is_empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stuck_terminal_is_given_up_on() {
        let (release, held) = mpsc::channel::<()>();
        let stuck = bounded(Duration::from_millis(20), move || {
            let _ = held.recv();
            Ok(())
        });
        assert!(stuck
            .unwrap_err()
            .to_string()
            .starts_with("the terminal took no write"));
        drop(release);
        assert!(bounded(Duration::from_secs(30), || Ok(())).is_ok());
        let failed = bounded(Duration::from_secs(30), || Err(io::Error::other("gone")));
        assert_eq!(failed.unwrap_err().to_string(), "gone");
    }
}
