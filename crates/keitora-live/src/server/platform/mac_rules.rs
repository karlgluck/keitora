//! The Mac rules of a home's server: Unix sockets, its config, its stop.

use std::path::{Path, PathBuf};
use std::time::Duration;

use keitora_core::run::login_env::is_plain_abs;

use super::{MacRules, OwnershipProof, ServerRules};
use crate::server::isolation::client_socket_for;

/// The longest socket path macOS takes, in bytes.
pub const SOCKET_MAX: usize = 103;

/// The path of the link the server keeps for SSH agents: the API socket's, with `.agent`.
fn agent_socket_for(api: &Path) -> PathBuf {
    let mut p = api.as_os_str().to_os_string();
    p.push(".agent");
    p.into()
}

impl ServerRules for MacRules {
    fn proof(&self) -> OwnershipProof {
        OwnershipProof::SocketPeers
    }

    fn endpoint(&self, socket: &Path) -> Result<String, String> {
        match socket.to_str() {
            Some(s) if !s.is_empty() && !s.contains('\0') => Ok(s.to_string()),
            _ => Err(format!("{} can't be a socket's path", socket.display())),
        }
    }

    fn same_endpoint(&self, a: &str, b: &str) -> bool {
        keitora_tasks::path_key::same_path(Path::new(a), Path::new(b))
    }

    fn check_endpoints(&self, api: &Path, client: &Path) -> Result<(), String> {
        self.endpoint(api)?;
        self.endpoint(client)?;
        if client != client_socket_for(api) {
            return Err(format!(
                "the client socket {} isn't the one the server makes beside {}",
                client.display(),
                api.display()
            ));
        }
        let longest = [api, client, &agent_socket_for(api)]
            .map(|p| p.as_os_str().len())
            .into_iter()
            .max()
            .unwrap_or_default();
        if longest > SOCKET_MAX {
            return Err(format!(
                "the terminal server's socket path is {longest} bytes; macOS allows \
                 {SOCKET_MAX}: use a shorter data folder"
            ));
        }
        Ok(())
    }

    fn default_api_socket(&self, home: &Path) -> PathBuf {
        home.join("k.sock")
    }

    fn is_home(&self, p: &Path) -> bool {
        p.to_str().is_some_and(is_plain_abs)
    }

    fn overlap_folds_case(&self) -> bool {
        true
    }

    fn server_config(&self, shell: &Path) -> String {
        format!(
            "onboarding = false\n\n[update]\nversion_check = false\nmanifest_check = false\n\n\
             [terminal]\ndefault_shell = '{}'\nshell_mode = \"login\"\n\n\
             [session]\nresume_agents_on_restore = false\n",
            shell.display()
        )
    }

    fn stop_deadline(&self) -> Duration {
        Duration::from_secs(16)
    }

    fn stop_wait(&self) -> Duration {
        Duration::from_secs(5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path of `len` bytes ending in `name`, its folder made of `fill`.
    fn path_of(len: usize, name: &str, fill: &str) -> PathBuf {
        let pad = len - name.len() - 2;
        let mut dir = fill.repeat(pad / fill.len());
        dir.push_str(&"a".repeat(pad - dir.len()));
        let p = format!("/{dir}/{name}");
        assert_eq!(p.len(), len);
        PathBuf::from(p)
    }

    #[test]
    fn the_config_runs_the_users_shell_as_a_login_shell() {
        assert_eq!(
            MacRules.server_config(Path::new("/bin/zsh")),
            "onboarding = false\n\n[update]\nversion_check = false\nmanifest_check = false\n\n\
             [terminal]\ndefault_shell = '/bin/zsh'\nshell_mode = \"login\"\n\n\
             [session]\nresume_agents_on_restore = false\n"
        );
    }

    #[test]
    fn a_socket_is_its_own_endpoint() {
        let r = MacRules;
        assert_eq!(r.proof(), OwnershipProof::SocketPeers);
        assert_eq!(r.endpoint(Path::new("/t/k.sock")).unwrap(), "/t/k.sock");
        assert!(r.endpoint(Path::new("/t/k\0.sock")).is_err());
        assert!(r.endpoint(Path::new("")).is_err());
        assert!(r.same_endpoint("/no-such/k.sock", "/no-such/k.sock"));
        assert!(!r.same_endpoint("/no-such/k.sock", "/no-such/j.sock"));
        assert_eq!(
            r.default_api_socket(Path::new("/t")),
            Path::new("/t").join("k.sock")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_path_that_is_not_utf_8_is_refused() {
        use crate::server::platform::PlatformRules as _;
        use keitora_core::run::login_env::is_shell_path;
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let p = Path::new(OsStr::from_bytes(b"/t/\xff.sock"));
        assert!(MacRules.endpoint(p).is_err());
        assert!(!MacRules.is_home(p));
        assert!(!MacRules.is_lane(p));
        assert!(!is_shell_path(p.as_os_str()));
    }

    #[cfg(unix)]
    #[test]
    fn one_socket_reached_through_a_link_is_the_same_endpoint() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(MacRules.same_endpoint(
            real.join("k.sock").to_str().unwrap(),
            link.join("k.sock").to_str().unwrap()
        ));
    }

    /// The longest of the three paths decides, in bytes. With the default name that is the
    /// client's; with a longer stem the agent link is never longer than it.
    #[test]
    fn every_socket_path_has_at_most_103_bytes() {
        for fill in ["a", "é"] {
            for (client_len, ok) in [(102, true), (103, true), (104, false)] {
                let client = path_of(client_len, "k-client.sock", fill);
                let api = client.with_file_name("k.sock");
                let r = MacRules.check_endpoints(&api, &client_socket_for(&api));
                assert_eq!(r.is_ok(), ok, "{fill} client {client_len}: {r:?}");
                if let Err(e) = r {
                    assert_eq!(
                        e,
                        "the terminal server's socket path is 104 bytes; macOS allows 103: \
                         use a shorter data folder"
                    );
                }
            }
            // With no `.sock` ending the agent link is the longest of the three: the API
            // path, then `.agent`, against `-client.sock` on a shorter stem.
            for (agent_len, ok) in [(102, true), (103, true), (104, false)] {
                let agent = path_of(agent_len, "a.longending.agent", fill);
                let api = agent.with_file_name("a.longending");
                assert_eq!(agent_socket_for(&api), agent);
                let client = client_socket_for(&api);
                assert!(client.as_os_str().len() < agent_len);
                let r = MacRules.check_endpoints(&api, &client);
                assert_eq!(r.is_ok(), ok, "{fill} agent {agent_len}: {r:?}");
            }
            // The API path: past the limit it is refused too (its link is longer still).
            for len in [102, 103, 104] {
                let api = path_of(len, "a.sock", fill);
                assert!(MacRules
                    .check_endpoints(&api, &client_socket_for(&api))
                    .is_err());
            }
        }
    }

    #[test]
    fn the_client_socket_keeps_the_name_the_server_derives() {
        let api = Path::new("/t").join("k.sock");
        assert!(MacRules
            .check_endpoints(&api, &Path::new("/t").join("k-client.sock"))
            .is_ok());
        for bad in ["/t/other.sock", "/u/k-client.sock", "/t/k.sock"] {
            assert!(
                MacRules.check_endpoints(&api, Path::new(bad)).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn an_overlap_check_folds_case() {
        assert!(MacRules.overlap_folds_case());
    }

    #[test]
    fn a_stop_outlasts_the_servers_own_wait() {
        assert_eq!(MacRules.stop_deadline(), Duration::from_secs(16));
        assert_eq!(MacRules.stop_wait(), Duration::from_secs(5));
    }

    #[test]
    fn a_home_is_a_plain_absolute_path() {
        let r = MacRules;
        for ok in [
            "/Users/x/proj",
            "/Users/x/My Project",
            "/Users/x/it's",
            r"/a\b",
            "/é",
        ] {
            assert!(r.is_home(Path::new(ok)), "{ok}");
        }
        for bad in [
            "", "relative", "~/proj", "/a/../b", "/a/./b", "/a\nb", "/a/..", r"D:\t",
        ] {
            assert!(!r.is_home(Path::new(bad)), "{bad:?}");
        }
    }
}
