//! `bundle-summary.json`: what a bundle published and which signing steps ran, for the
//! release job and for a human checking a local bundle. It names steps, never secrets.

use serde::Serialize;

use crate::plan::{Host, Signing, ARTIFACT_PREFIX, IDENTIFIER, PRODUCT_NAME};

/// One published file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct File {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Which signing steps ran.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Steps {
    /// `unsigned`, `certificate thumbprint` or `sign command`.
    pub authenticode: &'static str,
    pub macos_codesign: bool,
    pub notarized: bool,
    pub updater_signatures: bool,
}

/// The summary of one bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub product: &'static str,
    pub identifier: &'static str,
    pub version: String,
    pub platform: &'static str,
    pub files: Vec<File>,
    pub signing: Steps,
    /// The executables staged beside the app's own (the `keitora` CLI, the lock tool).
    pub binaries: Vec<&'static str>,
    /// What a release would expect but this bundle lacks, in words.
    pub notes: Vec<String>,
}

/// The summary for `files` published on `host` with `signing`, and the CLI when it was staged
/// and the lock tool when they were staged beside the app.
pub fn summary(
    host: Host,
    version: &str,
    signing: &Signing,
    files: Vec<File>,
    cli_staged: bool,
    tool_staged: bool,
) -> Summary {
    let mut notes = Vec::new();
    let on_windows = host == Host::Windows;
    let authenticode = if on_windows {
        signing.authenticode_step()
    } else {
        "unsigned"
    };
    if on_windows && signing.authenticode.is_none() {
        notes.push("the exe and installer are not Authenticode-signed".into());
    }
    if !on_windows && signing.mac_identity.is_none() {
        notes.push("the app is not codesigned".into());
    }
    if !on_windows && !signing.notarize {
        notes.push("the app and DMG are not notarized".into());
    }
    if signing.updater.is_none() {
        notes.push(match host {
            Host::Windows => "no updater signature: the installer has no .sig".into(),
            Host::MacOs => {
                format!("no updater payload: {ARTIFACT_PREFIX}.app.tar.gz needs the key")
            }
        });
    }
    Summary {
        product: PRODUCT_NAME,
        identifier: IDENTIFIER,
        version: version.into(),
        platform: match host {
            Host::Windows => "windows",
            Host::MacOs => "macos",
        },
        files,
        signing: Steps {
            authenticode,
            macos_codesign: !on_windows && signing.mac_identity.is_some(),
            notarized: !on_windows && signing.notarize,
            updater_signatures: signing.updater.is_some(),
        },
        binaries: cli_staged
            .then_some(crate::plan::CLI_BUNDLED)
            .into_iter()
            .chain(tool_staged.then_some(crate::plan::LOCK_TOOL))
            .collect(),
        notes,
    }
}

/// A file's SHA-256, as lowercase hex, read in chunks (a DMG can be large).
pub fn sha256_file(path: &std::path::Path) -> std::io::Result<String> {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut hasher)?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Authenticode, UpdaterKey};

    fn signed() -> Signing {
        Signing {
            authenticode: Some(Authenticode::Command("C:/SECRET/sign.cmd %1".into())),
            timestamp_url: "http://ts.example.com".into(),
            mac_identity: Some("SECRETIDENTITY".into()),
            notarize: true,
            mac_team: Some("ABCDE12345".into()),
            updater: Some(UpdaterKey {
                key: "SECRETKEY".into(),
                password: "SECRETPW".into(),
            }),
        }
    }

    #[test]
    fn an_unsigned_windows_bundle_says_what_it_lacks() {
        let s = summary(
            Host::Windows,
            "0.1.0",
            &Signing::default(),
            Vec::new(),
            false,
            false,
        );
        assert_eq!(s.signing.authenticode, "unsigned");
        assert!(!s.signing.updater_signatures);
        assert_eq!(s.notes.len(), 2);
        assert!(s.binaries.is_empty(), "none staged, none named");
        assert_eq!(s.identifier, "com.keitora.dispatch");
    }

    #[test]
    fn an_unsigned_mac_bundle_lacks_its_updater_payload() {
        let s = summary(
            Host::MacOs,
            "0.1.0",
            &Signing::default(),
            Vec::new(),
            false,
            false,
        );
        assert!(!s.signing.macos_codesign && !s.signing.notarized);
        assert!(s.notes.iter().any(|n| n.contains("app.tar.gz")));
    }

    #[test]
    fn a_bundle_names_keitora() {
        let s = summary(
            Host::MacOs,
            "0.6.0",
            &Signing::default(),
            Vec::new(),
            false,
            false,
        );
        assert_eq!(
            (s.product, s.identifier),
            ("Keitora", "com.keitora.dispatch")
        );
        assert!(s
            .notes
            .iter()
            .any(|n| n.contains(" Keitora.app.tar.gz needs the key")));
    }

    #[test]
    fn a_fully_signed_bundle_has_no_notes_and_names_no_secret() {
        for host in [Host::Windows, Host::MacOs] {
            let s = summary(host, "0.1.0", &signed(), Vec::new(), true, false);
            assert!(s.notes.is_empty(), "{host:?}: {:?}", s.notes);
            let json = serde_json::to_string(&s).unwrap();
            for secret in ["SECRET", "ts.example.com"] {
                assert!(!json.contains(secret), "{json}");
            }
        }
    }

    #[test]
    fn steps_follow_the_host() {
        let w = summary(Host::Windows, "0.1.0", &signed(), Vec::new(), true, false);
        assert_eq!(w.signing.authenticode, "sign command");
        assert!(!w.signing.macos_codesign && !w.signing.notarized);
        let m = summary(Host::MacOs, "0.1.0", &signed(), Vec::new(), true, false);
        assert_eq!(m.signing.authenticode, "unsigned");
        assert!(m.signing.macos_codesign && m.signing.notarized);
    }

    #[test]
    fn the_summary_names_the_staged_cli() {
        let s = summary(Host::Windows, "0.1.0", &signed(), Vec::new(), true, false);
        assert_eq!(s.binaries, ["keitora-cli"], "the staged CLI is named");
        let s = summary(Host::Windows, "0.1.0", &signed(), Vec::new(), true, true);
        assert_eq!(s.binaries, ["keitora-cli", "syslockrun"]);
        assert!(s.notes.is_empty(), "{:?}", s.notes);
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("herdr"), "{json}");
    }

    #[test]
    fn the_hash_is_sha256_hex() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("abc");
        std::fs::write(&f, b"abc").unwrap();
        assert_eq!(
            sha256_file(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
