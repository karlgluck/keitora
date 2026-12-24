//! What a home keeps of other machines: the hosts it uses and the lanes it has on them, in
//! one file in its data folder. Rex keeps the host list itself; this file holds only which of
//! them the home uses, the identity each had when it was added, and the lanes.

use std::path::Path;

use keitora_tasks::CliKind;
use serde::{Deserialize, Serialize};

/// The file's name in a home's data folder.
pub const STORE_FILE: &str = "remote-hosts.json";
/// The newest form of the file this version writes and reads.
pub const VERSION: u32 = 1;

/// A host the home uses.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UsedHost {
    /// What the host's server named itself when it was added (or when a change was
    /// accepted). Compared on every connection.
    pub host_id: String,
    /// The label rex listed it under, for display. Labels can be renamed; `host_id` decides.
    pub label: String,
    /// The address it is reached at, as [`keitora_rex::Endpoint::parse_host`] reads it.
    pub endpoint: String,
    /// The run of the host's server this home last saw (the `instance_id` of its
    /// `server.status`): another one means the server started again and its programs are gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_run: Option<String>,
}

/// A lane on a host: a terminal in a folder there, with an agent in it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StoredLane {
    pub id: String,
    pub host_id: String,
    /// The folder, in the host's own form. Only ever text here: it names nothing on this
    /// machine.
    pub folder: String,
    pub agent: CliKind,
    /// The lane's pane on the host, once made: the session and block ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
    /// What the agent last reported, and when it was last seen (seconds since 1970).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<u64>,
    /// The host answered and no longer has the lane's terminal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ended: bool,
    /// The user accepted another machine at the host's address while this lane ran. A lane
    /// that then ends did so because the machine it ran on is no longer the host.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_changed: bool,
    /// The lane ended because its host's server started again: the server brought the
    /// terminal back as an empty shell, which was closed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub server_restarted: bool,
}

/// The whole file.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Stored {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub hosts: Vec<UsedHost>,
    #[serde(default)]
    pub lanes: Vec<StoredLane>,
}

/// Reads the file at `path`. A missing one is an empty store; one a newer version wrote, or
/// one that does not parse, is an error, so it is never written over.
pub fn load(path: &Path) -> Result<Stored, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::default()),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    let stored: Stored =
        serde_json::from_str(&text).map_err(|e| format!("read {}: {e}", path.display()))?;
    if stored.version > VERSION {
        return Err(format!(
            "{} was written by a newer Keitora (version {} of the file)",
            path.display(),
            stored.version
        ));
    }
    Ok(stored)
}

/// Writes `stored` to `path`, whole or not at all: a file beside it is written first and then
/// takes its place.
pub fn save(path: &Path, stored: &Stored) -> Result<(), String> {
    let mut out = stored.clone();
    out.version = VERSION;
    let text = serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("make {}: {e}", dir.display()))?;
    }
    let beside = path.with_extension("json.new");
    std::fs::write(&beside, text).map_err(|e| format!("write {}: {e}", beside.display()))?;
    std::fs::rename(&beside, path).map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Stored {
        Stored {
            version: VERSION,
            hosts: vec![UsedHost {
                host_id: "host-a-id".into(),
                label: "host-a".into(),
                endpoint: "https://host-a.example.com".into(),
                server_run: None,
            }],
            lanes: vec![StoredLane {
                id: "lane-1".into(),
                host_id: "host-a-id".into(),
                folder: "/home/me/proj".into(),
                agent: CliKind::Codex,
                pane_id: Some("session:1 block:2".into()),
                terminal_id: Some("block:2".into()),
                last_status: Some("working".into()),
                last_seen: Some(1_800_000_000),
                ended: false,
                host_changed: false,
                server_restarted: false,
            }],
        }
    }

    // The file's form, key by key: a change here changes what other versions read.
    #[test]
    fn the_file_has_this_form() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        save(&path, &sample()).unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            written,
            serde_json::json!({
                "version": 1,
                "hosts": [{"host_id": "host-a-id", "label": "host-a",
                    "endpoint": "https://host-a.example.com"}],
                "lanes": [{"id": "lane-1", "host_id": "host-a-id",
                    "folder": "/home/me/proj", "agent": "codex",
                    "pane_id": "session:1 block:2", "terminal_id": "block:2",
                    "last_status": "working", "last_seen": 1_800_000_000u64}],
            })
        );
        assert_eq!(load(&path).unwrap(), sample());
        assert!(!path.with_extension("json.new").exists());
    }

    // A file with only what the first form had, and with keys this version does not know,
    // still loads; a missing file is an empty store.
    #[test]
    fn an_older_or_sparser_file_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        assert_eq!(load(&path).unwrap(), Stored::default());
        std::fs::write(
            &path,
            r#"{"hosts": [{"host_id": "host-a-id", "label": "host-a",
                "endpoint": "https://host-a.example.com", "icon": "x"}],
                "lanes": [{"id": "lane-1", "host_id": "host-a-id",
                "folder": "/home/me/proj", "agent": "claude"}], "extra": 1}"#,
        )
        .unwrap();
        let got = load(&path).unwrap();
        assert_eq!(got.version, 0);
        assert_eq!(got.hosts, sample().hosts);
        assert_eq!(got.lanes[0].pane_id, None);
        assert!(!got.lanes[0].ended);
    }

    // What cannot be read is not written over: the caller gets an error and the file stays.
    #[test]
    fn a_newer_or_spoiled_file_is_an_error_and_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        for text in [r#"{"version": 2, "hosts": []}"#, "not json"] {
            std::fs::write(&path, text).unwrap();
            assert!(load(&path).is_err(), "{text}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }
}
