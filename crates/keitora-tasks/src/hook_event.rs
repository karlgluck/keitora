//! Recording one agent hook event: the worktree's session row. The `keitora session` CLI
//! and the Fake agents both record through [`LocalStore::record_hook_event`], so the two
//! cannot drift apart.

use crate::local_store::LocalStore;
use crate::{model, Error, Result};

/// What one agent hook reports about a worktree's session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookEvent<'a> {
    /// One of `SESSION_STATES`.
    pub state: &'a str,
    /// The agent session that sent the event, when its payload named one. `None` clears
    /// the stored id.
    pub session_id: Option<&'a str>,
}

impl LocalStore {
    /// Record `event` for `worktree` in its session row. An invalid state is rejected
    /// before anything is written.
    pub fn record_hook_event(&self, worktree: &str, event: &HookEvent<'_>) -> Result<()> {
        if !model::SESSION_STATES.contains(&event.state) {
            return Err(Error::Conflict(format!(
                "invalid session state: {}",
                event.state
            )));
        }
        // A failed lookup records the state without a task rather than dropping the event.
        let current = self.active_task_id(worktree).ok().flatten();
        self.session_upsert_with_id(worktree, event.state, current, None, event.session_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::TempDb;
    use crate::{SqliteBackend, TaskBackend};

    fn rows(ls: &LocalStore, table: &str) -> i64 {
        ls.conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn invalid_state_writes_nothing() {
        let db = TempDb::new();
        let ls = db.open();
        let event = HookEvent {
            state: "bogus",
            session_id: Some("s1"),
        };
        assert!(matches!(
            ls.record_hook_event("alpha", &event).unwrap_err(),
            Error::Conflict(m) if m == "invalid session state: bogus"
        ));
        assert_eq!(rows(&ls, "worktree_sessions"), 0);
    }

    #[tokio::test]
    async fn an_event_writes_the_state_the_session_and_the_active_task() {
        let db = TempDb::new();
        let ls = db.open();
        let b = SqliteBackend::open(&db.path).unwrap();
        let t = b
            .create("alpha", "work", "", "normal", &[], None)
            .await
            .unwrap();
        b.claim(t.id, "alpha").await.unwrap();

        let event = HookEvent {
            state: "busy",
            session_id: Some("s1"),
        };
        ls.record_hook_event("alpha", &event).unwrap();
        assert_eq!(ls.session_ids().unwrap()["alpha"], "s1");
        let row = ls
            .sessions_list()
            .unwrap()
            .into_iter()
            .find(|s| s.worktree == "alpha")
            .unwrap();
        assert_eq!(row.state, "busy");
        assert_eq!(row.current_task_id, Some(t.id));
        assert_eq!(row.pid, None);
    }

    #[test]
    fn no_session_id_clears_the_stored_id() {
        let db = TempDb::new();
        let ls = db.open();
        let busy = |sid| HookEvent {
            state: "busy",
            session_id: sid,
        };
        ls.record_hook_event("alpha", &busy(Some("s1"))).unwrap();
        assert_eq!(ls.session_ids().unwrap()["alpha"], "s1");
        ls.record_hook_event("alpha", &busy(None)).unwrap();
        assert!(ls.session_ids().unwrap().is_empty());
    }
}
