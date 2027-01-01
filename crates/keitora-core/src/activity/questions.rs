//! Open question batches of the staged agent workflow, read from disk. A coordinator writes
//! `questions/<batch-id>.md` beside its ledger; whoever answers writes
//! `<batch-id>.answers.md` next to it. A batch is open while it has no answers file. The
//! concierge keeps its own batches in `state/questions/`. **Strictly read-only**: Keitora
//! never writes, renames or deletes any of these files.
//!
//! Only a batch's header lines are read (`Coordinator:`, `Waits:`, `Deadline:`, `Status:`).
//! A `Status:` that says the batch was withdrawn, superseded, answered or closed takes it out
//! of the open ones without an answers file. Anything else malformed still counts as an
//! open, non-blocking batch: a question Keitora can't parse is still a question.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::Serialize;

/// The suffix of an answers file.
const ANSWERS_SUFFIX: &str = ".answers.md";
/// How much of a batch file is read for its header.
const HEADER_BYTES: u64 = 8 * 1024;
/// How many lines of a batch file can hold its header.
const HEADER_LINES: usize = 40;
/// A directory listing is re-read at least this often even when the folder's mtime looks
/// unchanged, for file systems whose mtime is coarse.
const LIST_MAX_AGE: Duration = Duration::from_secs(30);

/// One open question batch.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct QuestionBatch {
    /// The file stem: `<coordinator>-<yyyymmdd>-<hhmm>`.
    pub id: String,
    /// The `Coordinator:` header, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinator: Option<String>,
    /// `Waits: blocking…`: something stops until the answer.
    pub blocking: bool,
    /// What waits, from `Waits: blocking: <what>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits: Option<String>,
    /// The `Deadline:` header as written, unless `none`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    /// The deadline's leading `yyyy-mm-dd hh:mm`, which sorts as text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<String>,
}

/// The header fields of a batch, from its text.
pub fn parse_batch(id: &str, text: &str) -> QuestionBatch {
    let mut batch = QuestionBatch {
        id: id.to_string(),
        coordinator: None,
        blocking: false,
        waits: None,
        deadline: None,
        deadline_at: None,
    };
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    for line in text.lines().take(HEADER_LINES) {
        let line = line.trim();
        if line.starts_with("## ") {
            break; // the first question: the header is over
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "coordinator" if !value.is_empty() => batch.coordinator = Some(value.to_string()),
            "waits" => {
                let lower = value.to_ascii_lowercase();
                if lower.starts_with("blocking") {
                    batch.blocking = true;
                    let what = value["blocking".len()..]
                        .trim_start_matches([':', ' ', '-'])
                        .trim();
                    batch.waits = (!what.is_empty()).then(|| what.to_string());
                }
            }
            "deadline" if !value.is_empty() && !value.eq_ignore_ascii_case("none") => {
                batch.deadline = Some(value.to_string());
                batch.deadline_at = deadline_at(value);
            }
            _ => {}
        }
    }
    batch
}

/// The `Status:` words that close a batch that has no answers file.
const CLOSED_STATUSES: [&str; 4] = ["withdrawn", "superseded", "answered", "closed"];

/// Whether a batch's header has a `Status:` line that closes it (`Status: withdrawn …`).
pub fn closed_by_status(text: &str) -> bool {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    for line in text.lines().take(HEADER_LINES) {
        let line = line.trim();
        if line.starts_with("## ") {
            return false; // the first question: the header is over
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("status") {
            let value = value.trim().to_ascii_lowercase();
            return CLOSED_STATUSES.iter().any(|w| value.starts_with(w));
        }
    }
    false
}

/// The leading `yyyy-mm-dd hh:mm` of a deadline, if it starts with one.
fn deadline_at(value: &str) -> Option<String> {
    let head: String = value.chars().take(16).collect();
    let b = head.as_bytes();
    let digits = |r: std::ops::Range<usize>| r.into_iter().all(|i| b[i].is_ascii_digit());
    let ok = b.len() == 16
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && (b[10] == b' ' || b[10] == b'T')
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16);
    ok.then(|| format!("{} {}", &head[..10], &head[11..]))
}

/// File mtime as epoch ms.
fn mtime_ms(path: &Path) -> Option<i64> {
    let t = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(t.duration_since(UNIX_EPOCH).ok()?.as_millis() as i64)
}

/// The start of a file, lossily as text.
fn read_head(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(HEADER_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// The open batch files of one folder: `*.md` that are not answers files and have no
/// answers file beside them, sorted by name.
fn list_open(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names = HashSet::new();
    for e in entries.flatten() {
        if e.file_type().is_ok_and(|t| t.is_file()) {
            names.insert(e.file_name().to_string_lossy().into_owned());
        }
    }
    let mut open: Vec<(String, PathBuf)> = names
        .iter()
        .filter(|n| n.ends_with(".md") && !n.ends_with(ANSWERS_SUFFIX))
        .filter_map(|n| {
            let stem = &n[..n.len() - ".md".len()];
            let answered = names.contains(&format!("{stem}{ANSWERS_SUFFIX}"));
            (!stem.is_empty() && !answered).then(|| (stem.to_string(), dir.join(n)))
        })
        .collect();
    open.sort();
    open
}

/// One folder's cached listing and parsed headers.
struct DirCache {
    mtime: Option<i64>,
    listed: Instant,
    /// Batches with no answers file: path, the file's mtime when parsed, the parse (`None`
    /// when its `Status:` closed it).
    open: Vec<(PathBuf, Option<i64>, Option<QuestionBatch>)>,
}

/// Cached reads of question folders, keyed by folder. A folder is listed again when its
/// mtime changes (a file came, went or was renamed) or the listing is old; a batch's header
/// is parsed again when the file's mtime changes.
#[derive(Default)]
pub struct QuestionsCache {
    dirs: HashMap<PathBuf, DirCache>,
    /// Test-only: how many headers were parsed.
    #[cfg(test)]
    parses: usize,
    /// Test-only: how many folders were listed.
    #[cfg(test)]
    listings: usize,
}

impl QuestionsCache {
    /// The open batches across `dirs` (missing folders give none), each id once, in
    /// folder then name order.
    pub fn open_in(&mut self, dirs: &[PathBuf]) -> Vec<QuestionBatch> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for dir in dirs {
            for b in self.open_in_dir(dir) {
                if seen.insert(b.id.clone()) {
                    out.push(b);
                }
            }
        }
        out
    }

    /// Forget every folder not in `keep`, so the cache follows the worktrees there are.
    pub fn retain(&mut self, keep: &HashSet<PathBuf>) {
        self.dirs.retain(|d, _| keep.contains(d));
    }

    fn open_in_dir(&mut self, dir: &Path) -> Vec<QuestionBatch> {
        let Some(mtime) = mtime_ms(dir).filter(|_| dir.is_dir()) else {
            self.dirs.remove(dir);
            return Vec::new();
        };
        let fresh = self
            .dirs
            .get(dir)
            .is_some_and(|c| c.mtime == Some(mtime) && c.listed.elapsed() < LIST_MAX_AGE);
        if !fresh {
            #[cfg(test)]
            {
                self.listings += 1;
            }
            let old: HashMap<PathBuf, (Option<i64>, Option<QuestionBatch>)> = self
                .dirs
                .remove(dir)
                .map(|c| c.open.into_iter().map(|(p, m, b)| (p, (m, b))).collect())
                .unwrap_or_default();
            let open = list_open(dir)
                .into_iter()
                .map(|(id, path)| {
                    let m = mtime_ms(&path);
                    match old.get(&path) {
                        Some((om, b)) if *om == m && m.is_some() => (path, m, b.clone()),
                        _ => {
                            let b = self.parse(&id, &path);
                            (path, m, b)
                        }
                    }
                })
                .collect();
            self.dirs.insert(
                dir.to_path_buf(),
                DirCache {
                    mtime: Some(mtime),
                    listed: Instant::now(),
                    open,
                },
            );
        } else {
            // The listing stands; re-parse only a header whose file changed.
            let mut open = std::mem::take(&mut self.dirs.get_mut(dir).expect("fresh").open);
            for (path, m, b) in &mut open {
                let now = mtime_ms(path);
                if now != *m {
                    *m = now;
                    *b = self.parse(&batch_id(path), path);
                }
            }
            self.dirs.get_mut(dir).expect("fresh").open = open;
        }
        self.dirs[dir]
            .open
            .iter()
            .filter_map(|(_, _, b)| b.clone())
            .collect()
    }

    /// The batch's header, or `None` when its `Status:` closed it.
    fn parse(&mut self, id: &str, path: &Path) -> Option<QuestionBatch> {
        #[cfg(test)]
        {
            self.parses += 1;
        }
        let text = read_head(path).unwrap_or_default();
        (!closed_by_status(&text)).then(|| parse_batch(id, &text))
    }
}

/// A batch file's id: its name without `.md`.
fn batch_id(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The question folders for a coordinator: `questions/` beside its ledger, and under the
/// ledger's `task_workspace` (relative to the worktree) when that names another folder.
pub fn coordinator_dirs(
    worktree: &Path,
    ledger: Option<&Path>,
    task_workspace: Option<&str>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = ledger.and_then(Path::parent) {
        dirs.push(dir.join("questions"));
    }
    if let Some(ws) = task_workspace.and_then(relative_inside) {
        let d = worktree.join(ws).join("questions");
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs
}

/// The concierge's own question folder.
pub fn concierge_dir(worktree: &Path) -> PathBuf {
    worktree.join("state").join("questions")
}

/// `p` as a path inside the worktree: relative, with no `..`. A tracked ledger names its
/// workspace relative to the repository.
fn relative_inside(p: &str) -> Option<PathBuf> {
    use std::path::Component;
    let path = PathBuf::from(p.trim().trim_end_matches(['/', '\\']));
    let ok = !path.as_os_str().is_empty()
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    ok.then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BATCH: &str = "Batch: atlas-20261230-0900\n\
        Coordinator: atlas\n\
        Task: map-editor\n\
        Written: 2026-12-30 09:00\n\
        Waits: blocking: the core lane's next dispatch\n\
        Deadline: 2026-12-30 18:00 before the playtest\n\
        \n\
        ## UI-1: Grid size\n\
        Waits: not blocking\n";

    #[test]
    fn a_batch_header_is_parsed() {
        let b = parse_batch("atlas-20261230-0900", BATCH);
        assert_eq!(b.coordinator.as_deref(), Some("atlas"));
        assert!(b.blocking);
        assert_eq!(b.waits.as_deref(), Some("the core lane's next dispatch"));
        assert_eq!(
            b.deadline.as_deref(),
            Some("2026-12-30 18:00 before the playtest")
        );
        assert_eq!(b.deadline_at.as_deref(), Some("2026-12-30 18:00"));
    }

    #[test]
    fn not_blocking_and_no_deadline() {
        let b = parse_batch("x", "Waits: not blocking\nDeadline: none\n");
        assert!(!b.blocking);
        assert_eq!((b.waits, b.deadline, b.deadline_at), (None, None, None));
        let bare = parse_batch("x", "Waits: blocking\nDeadline: soon, before lunch\n");
        assert!(bare.blocking && bare.waits.is_none());
        assert_eq!(bare.deadline.as_deref(), Some("soon, before lunch"));
        assert_eq!(bare.deadline_at, None, "no leading date and time");
    }

    #[test]
    fn junk_is_an_open_non_blocking_batch() {
        for text in [
            "",
            "\u{FEFF}",
            "garbage\n:::\n",
            "\u{1F600}: \u{1F600}",
            "Waits",
        ] {
            let b = parse_batch("j", text);
            assert_eq!(b.id, "j");
            assert!(!b.blocking, "{text:?}");
        }
        // A header line after the first question is not the batch's.
        let late = parse_batch("j", "Batch: j\n## Q-1: t\nWaits: blocking: x\n");
        assert!(!late.blocking);
    }

    #[test]
    fn deadline_at_needs_a_full_date_and_time() {
        assert_eq!(
            deadline_at("2026-12-30T18:00Z").as_deref(),
            Some("2026-12-30 18:00")
        );
        assert_eq!(deadline_at("2026-12-30"), None);
        assert_eq!(deadline_at("2026-1-30 18:00 x"), None);
        assert_eq!(deadline_at("\u{1F600}\u{1F600}\u{1F600}\u{1F600}"), None);
    }

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
    }

    #[test]
    fn a_batch_with_an_answers_file_is_not_open() {
        let tmp = tempfile::tempdir().unwrap();
        let q = tmp.path().join("questions");
        write(&q, "atlas-20261230-0900.md", BATCH);
        write(&q, "atlas-20261229-1000.md", "Waits: not blocking\n");
        write(&q, "atlas-20261229-1000.answers.md", "End of answers.\n");
        // An answers file still being written does not answer the batch.
        write(&q, "atlas-20261230-0900.answers.md.tmp", "half");
        write(&q, "notes.txt", "not a batch");
        std::fs::create_dir_all(q.join("sub.md")).unwrap();
        let open = QuestionsCache::default().open_in(std::slice::from_ref(&q));
        let ids: Vec<&str> = open.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["atlas-20261230-0900"]);
        assert!(open[0].blocking);
    }

    #[test]
    fn missing_folders_give_nothing_and_ids_are_kept_once() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        write(&a, "x-1.md", "");
        write(&b, "x-1.md", "Waits: blocking\n");
        write(&b, "x-2.md", "");
        let mut cache = QuestionsCache::default();
        let open = cache.open_in(&[tmp.path().join("gone"), a.clone(), b.clone()]);
        let ids: Vec<&str> = open.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids, ["x-1", "x-2"]);
        assert!(!open[0].blocking, "the first folder's copy wins");
    }

    #[test]
    fn an_unchanged_folder_is_not_listed_or_parsed_again() {
        let tmp = tempfile::tempdir().unwrap();
        let q = tmp.path().join("questions");
        write(&q, "a-1.md", "Waits: not blocking\n");
        write(&q, "a-2.md", "");
        let mut cache = QuestionsCache::default();
        let dirs = [q.clone()];
        assert_eq!(cache.open_in(&dirs).len(), 2);
        assert_eq!((cache.listings, cache.parses), (1, 2));
        assert_eq!(cache.open_in(&dirs).len(), 2);
        assert_eq!((cache.listings, cache.parses), (1, 2), "all cached");

        // A header rewritten in place: only that file is parsed again.
        std::thread::sleep(Duration::from_millis(20));
        write(&q, "a-1.md", "Waits: blocking: the gate\n");
        bump(&q.join("a-1.md"));
        let open = cache.open_in(&dirs);
        assert!(open.iter().find(|b| b.id == "a-1").unwrap().blocking);
        assert_eq!(cache.parses, 3);

        // An answers file arrives: the folder changes and the batch closes.
        std::thread::sleep(Duration::from_millis(20));
        write(&q, "a-2.answers.md", "End of answers.\n");
        bump_dir(&q);
        let open = cache.open_in(&dirs);
        assert_eq!(open.len(), 1);
        assert_eq!(cache.listings, 2);
        assert_eq!(cache.parses, 3, "the kept batch reuses its parse");
    }

    #[test]
    fn a_closing_status_closes_a_batch() {
        for status in [
            "withdrawn 2026-12-30; UI-2 replaced UI-1",
            "Superseded by atlas-20261230-1000",
            "answered in atlas-20261230-1000 (UI-1 = 1)",
            "CLOSED",
        ] {
            let text = format!("Batch: a-1\nStatus: {status}\n\n## Q-1: t\n");
            assert!(closed_by_status(&text), "{status:?}");
        }
        for text in [
            "Batch: a-1\nStatus: open\n",
            "Batch: a-1\nStatus: waiting on the playtest\n",
            "Batch: a-1\nWaits: blocking\n",
            // A status after the first question is that question's, not the batch's.
            "Batch: a-1\n## Q-1: t\nStatus: answered\n",
            "",
        ] {
            assert!(!closed_by_status(text), "{text:?}");
        }
    }

    #[test]
    fn a_batch_whose_status_closes_it_is_not_open_and_comes_back_when_it_reopens() {
        let tmp = tempfile::tempdir().unwrap();
        let q = tmp.path().join("questions");
        write(&q, "a-1.md", "Batch: a-1\nStatus: withdrawn\n");
        write(&q, "a-2.md", "Batch: a-2\n");
        let mut cache = QuestionsCache::default();
        let ids = |c: &mut QuestionsCache| -> Vec<String> {
            c.open_in(std::slice::from_ref(&q))
                .into_iter()
                .map(|b| b.id)
                .collect()
        };
        assert_eq!(ids(&mut cache), ["a-2"]);
        // The closed batch is re-read when its file changes, without a new listing.
        write(&q, "a-1.md", "Batch: a-1\nStatus: open again\n");
        bump(&q.join("a-1.md"));
        assert_eq!(ids(&mut cache), ["a-1", "a-2"]);
        write(&q, "a-2.md", "Batch: a-2\nStatus: superseded by a-3\n");
        bump(&q.join("a-2.md"));
        assert_eq!(ids(&mut cache), ["a-1"]);
    }

    #[test]
    fn a_vanished_folder_is_forgotten_and_retain_prunes() {
        let tmp = tempfile::tempdir().unwrap();
        let q = tmp.path().join("questions");
        write(&q, "a-1.md", "");
        let mut cache = QuestionsCache::default();
        assert_eq!(cache.open_in(std::slice::from_ref(&q)).len(), 1);
        std::fs::remove_dir_all(&q).unwrap();
        assert!(cache.open_in(std::slice::from_ref(&q)).is_empty());
        assert!(cache.dirs.is_empty());
        write(&q, "a-1.md", "");
        cache.open_in(std::slice::from_ref(&q));
        cache.retain(&HashSet::new());
        assert!(cache.dirs.is_empty());
    }

    #[test]
    fn coordinator_folders_come_from_the_ledger_and_its_workspace() {
        let wt = Path::new("/r/wt");
        let ledger = wt.join("docs/work/t/WORKFLOW_STATE.json");
        assert_eq!(
            coordinator_dirs(wt, Some(&ledger), Some("docs/work/t/")),
            vec![wt.join("docs/work/t").join("questions")]
        );
        assert_eq!(
            coordinator_dirs(wt, Some(&ledger), Some("docs/work/other")),
            vec![
                wt.join("docs/work/t").join("questions"),
                wt.join("docs/work/other").join("questions")
            ]
        );
        // A workspace outside the worktree is not followed.
        assert!(coordinator_dirs(wt, None, Some("../elsewhere")).is_empty());
        assert!(coordinator_dirs(wt, None, Some("")).is_empty());
        assert_eq!(concierge_dir(wt), wt.join("state").join("questions"));
    }

    /// Rewrite a file so its mtime moves on coarse clocks too.
    fn bump(path: &Path) {
        let t = std::time::SystemTime::now() + Duration::from_secs(2);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    /// Move a folder's mtime forward, as a file arriving would on a fine clock.
    fn bump_dir(dir: &Path) {
        let marker = dir.join(".bump");
        std::fs::write(&marker, "").unwrap();
        std::fs::remove_file(&marker).unwrap();
    }
}
