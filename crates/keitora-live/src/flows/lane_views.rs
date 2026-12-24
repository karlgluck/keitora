//! Lane views: each poll pass that holds the home's `status.db` lease reads the app
//! server's `agent list` once and derives every hosted lane's view.
//!
//! - Every home with a status file runs one; only the app that holds the home's lease
//!   derives.
//! - A lost lease, or a new one, forgets every lane's memory: the next owner starts from
//!   what it sees.
//! - The pass's views ([`LaneViews::published`]) are what a status publisher writes rows
//!   from, and its lane memory is what the health checks read.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Instant;

use keitora_core::locks::lock;
use keitora_core::session::SessionKey;
use keitora_core::status::derive::{derive, DeriveInput};
use keitora_core::status::model::{
    key_health_of, read_rows, AgentObs, KeyMemory, ProjectEvidence, View,
};

use crate::real::State;

/// The status file's lease, as the lane views need it.
pub(crate) trait ViewLease {
    /// This app holds the lease now.
    fn owned(&self) -> bool;
    /// Counts the leases taken: a change means the lease was lost (and maybe taken again).
    fn generation(&self) -> u64;
}

impl ViewLease for crate::status::StatusLink {
    fn owned(&self) -> bool {
        keitora_core::health::FindingSink::lease(self)
            == keitora_core::status::publisher::LeaseState::Owned
    }
    fn generation(&self) -> u64 {
        keitora_core::health::FindingSink::generation(self)
    }
}

#[derive(Default)]
struct Inner {
    /// The lease generation the memory below belongs to.
    lease: Option<u64>,
    memory: HashMap<SessionKey, KeyMemory>,
    at_ms: i64,
    /// How the last `agent list` read went: its wall ms, or why it failed.
    last_read: Option<Result<i64, String>>,
    /// Lanes whose project's evidence couldn't be read on the last pass: their views aren't
    /// judged, so the hooks are the ones to read.
    no_evidence: HashSet<SessionKey>,
}

impl Inner {
    /// Forget every lane (the lease was lost, or is a new one).
    fn forget(&mut self, lease: Option<u64>) {
        *self = Inner {
            lease,
            last_read: self.last_read.take(),
            ..Inner::default()
        };
    }
}

/// What the session views publisher and the health checks read of the last pass.
impl LaneViews {
    /// The last pass's view of every hosted lane (sorted by key), and its wall time.
    #[cfg(test)]
    pub(crate) fn views(&self) -> (Vec<(SessionKey, View)>, i64) {
        let inner = lock(&self.inner);
        let mut views: Vec<_> = inner
            .memory
            .iter()
            .map(|(k, m)| (k.clone(), m.view.clone()))
            .collect();
        views.sort_by(|a, b| (&a.0.project, &a.0.worktree).cmp(&(&b.0.project, &b.0.worktree)));
        (views, inner.at_ms)
    }

    /// The last pass as the status file publishes it, read under one lock: every hosted
    /// lane's view and whether it is unjudged, and how the `agent list` read went.
    pub(crate) fn published(&self) -> Published {
        let inner = lock(&self.inner);
        Published {
            views: inner
                .memory
                .iter()
                .map(|(k, m)| (k.clone(), (m.view.clone(), inner.no_evidence.contains(k))))
                .collect(),
            last_read: inner.last_read.clone(),
        }
    }

    /// Each hosted lane's health facts from its memory (when its agent came up, how long
    /// herdr has reported it unknown, its pane).
    pub(crate) fn key_health(&self) -> Vec<(SessionKey, keitora_core::health::KeyHealth)> {
        key_health_of(&lock(&self.inner).memory)
    }
}

/// What [`LaneViews::published`] reads of the last pass.
pub(crate) struct Published {
    /// Every hosted lane's view, and whether it is unjudged.
    pub views: std::collections::BTreeMap<SessionKey, (View, bool)>,
    /// How the last `agent list` read went: its wall ms, or why it failed.
    pub last_read: Option<Result<i64, String>>,
}

#[cfg(test)]
impl LaneViews {
    /// Set `key`'s lane memory as a pass would have left it (the health monitor's tests).
    pub(crate) fn remember_lane(&self, key: SessionKey, memory: KeyMemory) {
        lock(&self.inner).memory.insert(key, memory);
    }

    /// Set how the last `agent list` read went (the health monitor's tests).
    pub(crate) fn remember_read(&self, read: Result<i64, String>) {
        lock(&self.inner).last_read = Some(read);
    }

    /// Mark `key`'s project evidence unread on the last pass, so its view is unjudged (the
    /// health monitor's tests).
    pub(crate) fn remember_no_evidence(&self, key: SessionKey) {
        lock(&self.inner).no_evidence.insert(key);
    }
}

/// The app's lane views (see the module docs).
#[derive(Default)]
pub(crate) struct LaneViews {
    inner: Mutex<Inner>,
}

impl LaneViews {
    pub(crate) fn new() -> LaneViews {
        LaneViews::default()
    }

    /// One poll pass over `state` (see the module docs).
    pub(crate) fn pass(&self, state: &State, lease: &dyn ViewLease, now: Instant, now_ms: i64) {
        if !lease.owned() {
            lock(&self.inner).forget(None);
            return;
        }
        let Some(sessions) = state.sessions() else {
            return;
        };
        let lanes = sessions.map().all();
        let Ok(user) = state.load() else {
            return;
        };
        let configs: HashMap<String, keitora_tasks::ProjectConfig> =
            state.configs_by_key(&user).into_iter().collect();
        // Each hosted lane's project (by name) and its evidence, read once per project.
        let mut evidence: HashMap<String, ProjectEvidence> = HashMap::new();
        let mut keyed: Vec<(SessionKey, String)> = Vec::new();
        for ((reg, wt), b) in &lanes {
            let Some(pc) = configs.get(reg) else {
                continue;
            };
            // A name two registered projects share resolves to neither.
            let unique = crate::real::resolve_unique(&pc.project.name, configs.values(), |c| {
                c.project.name.as_str()
            });
            if unique.is_err() {
                continue;
            }
            let name = pc.project.name.clone();
            if !evidence.contains_key(&name) {
                let db = pc.tasks.db_path.clone();
                if let Ok(db_ev) = state.stores.with(&db, |rs| read_rows(&rs.store)) {
                    evidence.insert(
                        name.clone(),
                        ProjectEvidence {
                            db_path: db.to_string_lossy().into_owned(),
                            configured: Vec::new(),
                            rows: db_ev.rows,
                        },
                    );
                }
            }
            let key = SessionKey {
                project: name,
                worktree: wt.clone(),
            };
            keyed.push((key, b.pane().pane_id));
        }
        let agents: HashMap<String, AgentObs> = match sessions.host().agents() {
            Ok(list) => {
                lock(&self.inner).last_read = Some(Ok(now_ms));
                observed(&list)
            }
            // Nothing to judge against this pass: keep what we had.
            Err(e) => {
                lock(&self.inner).last_read = Some(Err(e.to_string()));
                return;
            }
        };
        let generation = sessions.generation();
        let mut inner = lock(&self.inner);
        if inner.lease != Some(lease.generation()) {
            inner.forget(Some(lease.generation()));
        }
        step(
            &mut inner, &keyed, &agents, &evidence, generation, now, now_ms,
        );
    }
}

/// The host's agent list as the derivation reads it, by pane.
fn observed(list: &[keitora_core::herdr_agents::AgentInfo]) -> HashMap<String, AgentObs> {
    list.iter()
        .map(|a| (a.pane_id.clone(), AgentObs::from_info(a)))
        .collect()
}

#[cfg(test)]
impl LaneViews {
    /// One pass's derivation over `lanes` (each with its pane) from a host's agent list and
    /// the projects' hook rows, as [`LaneViews::pass`] runs it once it has read them.
    pub(crate) fn derive_from(
        &self,
        lanes: &[(SessionKey, String)],
        list: &[keitora_core::herdr_agents::AgentInfo],
        evidence: &HashMap<String, ProjectEvidence>,
        now: Instant,
        now_ms: i64,
    ) {
        let generation = keitora_core::server::Generation::default();
        let mut inner = lock(&self.inner);
        step(
            &mut inner,
            lanes,
            &observed(list),
            evidence,
            generation,
            now,
            now_ms,
        );
    }
}

/// Derive every lane's view into `inner`.
fn step(
    inner: &mut Inner,
    lanes: &[(SessionKey, String)],
    agents: &HashMap<String, AgentObs>,
    evidence: &HashMap<String, ProjectEvidence>,
    generation: keitora_core::server::Generation,
    now: Instant,
    now_ms: i64,
) {
    inner.no_evidence.clear();
    let mut memory = std::mem::take(&mut inner.memory);
    for (key, pane) in lanes {
        let ev = evidence.get(&key.project);
        let derived = derive(&DeriveInput {
            obs: agents.get(pane),
            hook: ev.and_then(|e| e.rows.get(&key.worktree)),
            prev: memory.get(key),
            launch_noted: None,
            generation,
            now,
            now_ms,
        });
        memory.insert(key.clone(), derived.memory);
        if ev.is_none() {
            // No evidence this pass (an unreadable DB).
            inner.no_evidence.insert(key.clone());
        }
    }
    let hosted: HashSet<&SessionKey> = lanes.iter().map(|(k, _)| k).collect();
    memory.retain(|k, _| hosted.contains(k));
    inner.memory = memory;
    inner.at_ms = now_ms;
}
