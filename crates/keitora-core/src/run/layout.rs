//! Where a run keeps its sessions' records under its data folder. The layout is frozen
//! (the folder names are an earlier version's): the sessions folder is stamped into resume
//! records, so moving any of these paths would orphan an install's sessions.

use std::path::{Path, PathBuf};

/// The sessions' folder under the data folder.
pub const SERVER_DIR: &str = "live-herdr";

/// The frozen paths under a run's data folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataLayout {
    /// `<data>/live-herdr`.
    pub root: PathBuf,
    /// The session flags' and resume records' folder, `<root>/herdr`.
    pub sessions_dir: PathBuf,
    /// The sessions' resume records, `<sessions_dir>/resume.db`.
    pub resume_db: PathBuf,
    /// A transfer's scratch folder, `<data>/transfer`.
    pub transfer: PathBuf,
}

impl DataLayout {
    /// The layout under the data folder `data_dir`.
    pub fn new(data_dir: &Path) -> DataLayout {
        let root = data_dir.join(SERVER_DIR);
        let sessions_dir = root.join("herdr");
        DataLayout {
            resume_db: sessions_dir.join("resume.db"),
            transfer: data_dir.join("transfer"),
            sessions_dir,
            root,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_data_layout_keeps_the_frozen_paths() {
        let data = Path::new("D:/scratch/data");
        let l = DataLayout::new(data);
        assert_eq!(l.root, data.join("live-herdr"));
        assert_eq!(l.sessions_dir, data.join("live-herdr").join("herdr"));
        assert_eq!(
            l.resume_db,
            data.join("live-herdr").join("herdr").join("resume.db")
        );
        assert_eq!(l.transfer, data.join("transfer"));
    }
}
