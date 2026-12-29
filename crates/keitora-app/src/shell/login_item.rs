//! Opening Keitora when the user signs in to the computer.
//!
//! The operating system's own entry is the only record: it is read when Settings draws
//! its switch and written when the switch is flipped, so the two cannot drift apart. On
//! Windows it is the user's `Run` value, which needs no administrator and which Windows
//! lists under Startup apps (where the user may also turn it off: that is honoured).
//!
//! Only the installed build on the user's own home offers it ([`for_app`]): an entry must
//! never point at a development build or open a home given on the command line. The app is
//! entered with no arguments, so a start at sign-in is a plain start.

// Only Windows has an entry so far; elsewhere the helpers are met by the tests alone.
#![cfg_attr(not(windows), allow(dead_code))]

use std::io;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::{App, Global};

/// The entry, as Settings reads and writes it.
pub trait Entry: Send + Sync {
    /// Whether signing in opens this app.
    fn is_on(&self) -> bool;
    /// Make signing in open this app, or stop it.
    fn set(&self, on: bool) -> io::Result<()>;
}

/// The app's entry, when this run may have one.
#[derive(Clone)]
pub struct LoginItem(Arc<dyn Entry>);

impl Global for LoginItem {}

impl LoginItem {
    pub fn new(entry: Arc<dyn Entry>) -> LoginItem {
        LoginItem(entry)
    }

    pub fn is_on(&self) -> bool {
        self.0.is_on()
    }

    pub fn set(&self, on: bool) -> io::Result<()> {
        self.0.set(on)
    }
}

/// Give the app its entry (Settings shows the switch only then).
pub fn init(item: LoginItem, cx: &mut App) {
    cx.set_global(item);
}

/// The app's entry; `None` when this run has none.
pub fn of(cx: &App) -> Option<LoginItem> {
    cx.try_global::<LoginItem>().cloned()
}

/// The command the entry runs: the exe alone, quoted, so a path with spaces is one word.
pub fn command_for(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// Whether `command`, an entry's, opens `exe`: the same path whatever its case or slashes,
/// quoted or not, with nothing after it.
pub fn opens(command: &str, exe: &Path) -> bool {
    let fold = |s: &str| s.trim().trim_matches('"').replace('/', "\\").to_lowercase();
    !command.trim().is_empty() && fold(command) == fold(&exe.display().to_string())
}

/// Whether Windows' record of the user's own choice under Startup apps leaves the entry
/// on. Its first byte is even while the entry is on; no record means on.
pub fn approved(record: Option<&[u8]>) -> bool {
    record
        .and_then(|bytes| bytes.first())
        .is_none_or(|first| first % 2 == 0)
}

/// The entry for this run: only for the installed build (`installed`) on the user's own
/// home (`own_home`), whose exe is `exe`. `None` anywhere else, and on a system this is not
/// built for.
pub fn for_app(installed: bool, own_home: bool, exe: Option<&Path>) -> Option<LoginItem> {
    let exe = exe.filter(|_| installed && own_home)?;
    system_entry(exe)
}

#[cfg(windows)]
fn system_entry(exe: &Path) -> Option<LoginItem> {
    Some(LoginItem::new(Arc::new(win::RunValue::for_user(exe))))
}

#[cfg(not(windows))]
fn system_entry(_exe: &Path) -> Option<LoginItem> {
    None
}

#[cfg(windows)]
pub(crate) mod win {
    use super::*;
    use std::path::PathBuf;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
        RRF_RT_REG_BINARY, RRF_RT_REG_SZ,
    };

    /// Where Windows keeps what a user's sign-in runs.
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Where it keeps the user's own on/off choice for each, made under Startup apps.
    const APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    /// The value's name in both.
    pub const NAME: &str = "Keitora";

    /// A value under the current user's registry that runs `exe` at sign-in.
    pub struct RunValue {
        run: String,
        approved: String,
        name: String,
        exe: PathBuf,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn failed(what: &str, code: u32) -> io::Error {
        io::Error::other(format!(
            "{what}: {}",
            io::Error::from_raw_os_error(code as i32)
        ))
    }

    /// A value's bytes, of the kind `flags` allows; `None` when it is absent, of another
    /// kind, or longer than any entry of ours.
    fn read(key: &str, name: &str, flags: u32) -> Option<Vec<u8>> {
        let mut data = vec![0u8; 4096];
        let mut len = data.len() as u32;
        // SAFETY: the strings are NUL-terminated, and `len` is the buffer's size on the way
        // in and the value's on the way out.
        let code = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                wide(key).as_ptr(),
                wide(name).as_ptr(),
                flags,
                std::ptr::null_mut(),
                data.as_mut_ptr().cast(),
                &mut len,
            )
        };
        (code == ERROR_SUCCESS).then(|| {
            data.truncate(len as usize);
            data
        })
    }

    fn delete(key: &str, name: &str) -> io::Result<()> {
        // SAFETY: the strings are NUL-terminated.
        let code = unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr())
        };
        match code {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
            code => Err(failed("removing the sign-in entry", code)),
        }
    }

    impl RunValue {
        /// The real entry for `exe`.
        pub fn for_user(exe: &Path) -> RunValue {
            RunValue::under(RUN, APPROVED, NAME, exe)
        }

        /// An entry under other keys (the tests' own).
        pub fn under(run: &str, approved: &str, name: &str, exe: &Path) -> RunValue {
            RunValue {
                run: run.into(),
                approved: approved.into(),
                name: name.into(),
                exe: exe.to_path_buf(),
            }
        }

        fn command(&self) -> Option<String> {
            let bytes = read(&self.run, &self.name, RRF_RT_REG_SZ)?;
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .take_while(|unit| *unit != 0)
                .collect();
            Some(String::from_utf16_lossy(&units))
        }
    }

    impl Entry for RunValue {
        fn is_on(&self) -> bool {
            self.command().is_some_and(|c| opens(&c, &self.exe))
                && approved(read(&self.approved, &self.name, RRF_RT_REG_BINARY).as_deref())
        }

        fn set(&self, on: bool) -> io::Result<()> {
            if !on {
                delete(&self.run, &self.name)?;
                return delete(&self.approved, &self.name);
            }
            let command = wide(&command_for(&self.exe));
            // SAFETY: the strings are NUL-terminated, and the data is `command`, whose size
            // in bytes is given.
            let code = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    wide(&self.run).as_ptr(),
                    wide(&self.name).as_ptr(),
                    REG_SZ,
                    command.as_ptr().cast(),
                    (command.len() * 2) as u32,
                )
            };
            if code != ERROR_SUCCESS {
                return Err(failed("writing the sign-in entry", code));
            }
            // Turned off under Startup apps earlier: asking for it here turns it on again.
            delete(&self.approved, &self.name)
        }
    }
}

/// An entry kept in memory, for tests and the demo.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    pub struct Memory {
        pub on: AtomicBool,
        /// The next write fails.
        pub refuse: AtomicBool,
    }

    impl Entry for Memory {
        fn is_on(&self) -> bool {
            self.on.load(Ordering::SeqCst)
        }

        fn set(&self, on: bool) -> io::Result<()> {
            if self.refuse.load(Ordering::SeqCst) {
                return Err(io::Error::other("refused"));
            }
            self.on.store(on, Ordering::SeqCst);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_is_the_quoted_exe_and_is_recognised_however_it_is_spelled() {
        let exe = Path::new(r"C:\Users\x\AppData\Local\Keitora\keitora-app.exe");
        let command = command_for(exe);
        assert_eq!(
            command,
            r#""C:\Users\x\AppData\Local\Keitora\keitora-app.exe""#
        );
        assert!(opens(&command, exe));
        assert!(opens(
            r"c:/users/x/appdata/local/keitora/KEITORA-APP.EXE",
            exe
        ));
        // Another program, the exe with arguments, or nothing, is not this app's entry.
        assert!(!opens(r#""C:\Users\x\other.exe""#, exe));
        assert!(!opens(&format!("{command} --home D:/scratch"), exe));
        assert!(!opens("", exe));
    }

    #[test]
    fn the_users_own_choice_under_startup_apps_is_honoured() {
        assert!(approved(None), "no record: on");
        assert!(approved(Some(&[2, 0, 0, 0])));
        assert!(approved(Some(&[6, 0, 0, 0])));
        assert!(!approved(Some(&[3, 0, 0, 0])), "turned off by the user");
        assert!(approved(Some(&[])));
    }

    #[test]
    fn only_the_installed_build_on_the_users_own_home_has_an_entry() {
        let exe = Path::new(r"C:\Users\x\AppData\Local\Keitora\keitora-app.exe");
        assert!(for_app(false, true, Some(exe)).is_none(), "a dev build");
        assert!(for_app(true, false, Some(exe)).is_none(), "a given home");
        assert!(for_app(true, true, None).is_none(), "no exe known");
        assert_eq!(for_app(true, true, Some(exe)).is_some(), cfg!(windows));
    }

    /// The registry calls, on keys of the test's own that it removes again: nothing a
    /// sign-in reads is touched.
    #[cfg(windows)]
    #[test]
    fn the_entry_is_written_read_and_removed_in_the_registry() {
        use windows_sys::Win32::System::Registry::{
            RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_BINARY,
        };
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
        let root = format!(r"Software\KeitoraTest\login-item-{}", std::process::id());
        let (run, approved_key) = (format!(r"{root}\Run"), format!(r"{root}\Approved"));
        let exe = Path::new(r"C:\Users\x\AppData\Local\Keitora\keitora-app.exe");
        let entry = win::RunValue::under(&run, &approved_key, win::NAME, exe);
        assert!(!entry.is_on());
        entry.set(false).unwrap();

        entry.set(true).unwrap();
        assert!(entry.is_on());
        // An entry for another exe is not this one's.
        let moved = win::RunValue::under(&run, &approved_key, win::NAME, Path::new(r"D:\k.exe"));
        assert!(!moved.is_on());

        // Turned off under Startup apps: off here too, until it is asked for again.
        let off = [3u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        // SAFETY: NUL-terminated strings and a buffer of the given size.
        let code = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                wide(&approved_key).as_ptr(),
                wide(win::NAME).as_ptr(),
                REG_BINARY,
                off.as_ptr().cast(),
                off.len() as u32,
            )
        };
        assert_eq!(code, 0);
        assert!(!entry.is_on());
        entry.set(true).unwrap();
        assert!(entry.is_on());

        entry.set(false).unwrap();
        assert!(!entry.is_on());
        // SAFETY: a NUL-terminated string naming the test's own key.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&root).as_ptr()) };
    }
}
