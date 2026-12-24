//! The Demo's Hosts Surface: a few machines in every connection state, none of them real.
//! Adding, removing and accepting change the rows; nothing is connected to.

use futures::future::{self, FutureExt};
use keitora_surfaces::hosts::{check_folder, host_key};
use keitora_surfaces::{
    BackendError, BackendFuture, CliKind, Event, HostLink, HostRow, Hosts, RemoteLane,
};

use crate::mock::Demo;
use crate::scenario::ProjectFixture;
use keitora_surfaces::SessionState;

/// The Demo's hosts with each one's lanes counted from its group in `projects`.
pub fn hosts_of(projects: &[crate::scenario::ProjectFixture]) -> Vec<HostRow> {
    let mut rows = demo_hosts();
    for row in &mut rows {
        let key = row.key();
        let group = projects.iter().find(|p| p.key == key);
        row.lanes = group.map_or(0, |p| p.worktrees.len() as u32);
    }
    rows
}

/// The Demo's hosts: this machine, one used host in each state, and one rex lists that the
/// home does not use yet.
pub fn demo_hosts() -> Vec<HostRow> {
    let row = |label: &str, id: &str, used: bool, link: Option<HostLink>, lanes: u32| HostRow {
        label: label.into(),
        host_id: Some(id.into()),
        endpoint: Some(format!("https://{label}.example.com")),
        used,
        local: false,
        listed: true,
        link,
        lanes,
    };
    vec![
        HostRow {
            label: "this-machine".into(),
            host_id: Some("00000000-0000-4000-8000-000000000001".into()),
            endpoint: None,
            used: true,
            local: true,
            listed: true,
            link: Some(HostLink::Connected),
            lanes: 0,
        },
        row(
            "host-a",
            "00000000-0000-4000-8000-00000000000a",
            true,
            Some(HostLink::Connected),
            1,
        ),
        row(
            "host-b",
            "00000000-0000-4000-8000-00000000000b",
            true,
            Some(HostLink::Unreachable),
            1,
        ),
        row(
            "host-c",
            "00000000-0000-4000-8000-00000000000c",
            true,
            Some(HostLink::IdentityChanged {
                found: Some("00000000-0000-4000-8000-0000000000cc".into()),
            }),
            0,
        ),
        row(
            "host-d",
            "00000000-0000-4000-8000-00000000000d",
            false,
            None,
            0,
        ),
    ]
}

fn answer<T: Send + 'static>(r: Result<T, BackendError>) -> BackendFuture<T> {
    future::ready(r).boxed()
}

fn unknown(host_id: &str) -> BackendError {
    BackendError::Invalid(format!("no such host is used: {host_id}"))
}

impl Hosts for Demo {
    fn hosts_list(&self) -> BackendFuture<Vec<HostRow>> {
        self.read(|st| st.hosts.clone())
    }

    fn host_add(&self, label: &str) -> BackendFuture<HostRow> {
        let label = label.to_owned();
        answer(self.inner.mutate(|st| {
            let row = (st.hosts.iter_mut())
                .find(|h| h.label == label && h.listed)
                .ok_or_else(|| BackendError::Invalid(format!("rex lists no host {label}")))?;
            if row.used {
                return Err(BackendError::Invalid(format!("{label} is already used")));
            }
            row.used = true;
            row.link = Some(HostLink::Connected);
            let row = row.clone();
            st.events.push(Event::HostsChanged);
            Ok(row)
        }))
    }

    fn host_remove(&self, host_id: &str) -> BackendFuture<()> {
        let host_id = host_id.to_owned();
        answer(self.inner.mutate(|st| {
            let row = (st.hosts.iter_mut())
                .find(|h| h.used && !h.local && h.host_id.as_deref() == Some(&host_id))
                .ok_or_else(|| unknown(&host_id))?;
            if row.lanes > 0 {
                return Err(BackendError::Invalid(format!(
                    "{} still has a lane; end it first",
                    row.label
                )));
            }
            row.used = false;
            row.link = None;
            st.events.push(Event::HostsChanged);
            Ok(())
        }))
    }

    fn host_accept_identity(&self, host_id: &str) -> BackendFuture<String> {
        let host_id = host_id.to_owned();
        answer(self.inner.mutate(|st| {
            let row = (st.hosts.iter_mut())
                .find(|h| h.used && h.host_id.as_deref() == Some(&host_id))
                .ok_or_else(|| unknown(&host_id))?;
            let Some(HostLink::IdentityChanged { found: Some(found) }) = row.link.clone() else {
                return Err(BackendError::Invalid(format!(
                    "{}'s identity has not changed",
                    row.label
                )));
            };
            row.host_id = Some(found.clone());
            row.link = Some(HostLink::Connected);
            st.events.push(Event::HostsChanged);
            Ok(found)
        }))
    }

    fn remote_lane_create(
        &self,
        host_id: &str,
        folder: &str,
        _cli: CliKind,
    ) -> BackendFuture<RemoteLane> {
        let folder = match check_folder(folder) {
            Ok(f) => f.to_owned(),
            Err(e) => return answer(Err(e)),
        };
        let host_id = host_id.to_owned();
        answer(self.inner.mutate(|st| {
            let row = (st.hosts.iter_mut())
                .find(|h| h.used && !h.local && h.host_id.as_deref() == Some(&host_id))
                .ok_or_else(|| unknown(&host_id))?;
            if row.link != Some(HostLink::Connected) {
                return Err(BackendError::Unavailable(format!(
                    "{} does not answer",
                    row.label
                )));
            }
            let leaf = (folder.rsplit(['/', '\\']).find(|p| !p.is_empty())).unwrap_or("lane");
            // The demo's hosts have every folder but one named `gone`, which they refuse
            // the way a real host refuses a folder it does not have.
            if leaf == "gone" {
                return Err(BackendError::Invalid(format!(
                    "{folder} does not exist on the host: nothing was started"
                )));
            }
            row.lanes += 1;
            let lane = RemoteLane {
                key: host_key(&row.label),
                name: format!("{leaf}-{:04x}", row.lanes),
            };
            // The lane shows in its host's group, which appears with the host's first lane.
            let label = row.label.clone();
            if !st.projects.iter().any(|p| p.key == lane.key) {
                (st.projects).push(ProjectFixture::host(&label));
            }
            if let Some(group) = st.projects.iter_mut().find(|p| p.key == lane.key) {
                group.add_lane(&lane.name, &folder, SessionState::Idle, true);
            }
            st.events.push(Event::ProjectsChanged);
            st.events.push(Event::HostsChanged);
            Ok(lane)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use keitora_surfaces::ManualTimer;
    use std::sync::Arc;

    fn demo() -> Demo {
        Demo::new(crate::Scenario::hosts(), Arc::new(ManualTimer::new()))
    }

    fn id(rows: &[HostRow], label: &str) -> String {
        let row = rows.iter().find(|h| h.label == label).unwrap();
        row.host_id.clone().unwrap()
    }

    #[test]
    fn the_demo_shows_a_host_in_every_state() {
        let rows = demo_hosts();
        let links: Vec<&str> = (rows.iter())
            .filter(|h| !h.local)
            .map(|h| h.link.as_ref().map_or("not used", HostLink::label))
            .collect();
        assert_eq!(
            links,
            ["connected", "unreachable", "identity changed", "not used"]
        );
    }

    #[test]
    fn adding_accepting_and_removing_change_the_rows() {
        let demo = demo();
        let rows = block_on(demo.hosts_list()).unwrap();
        let added = block_on(demo.host_add("host-d")).unwrap();
        assert!(added.used && added.link == Some(HostLink::Connected));
        assert!(block_on(demo.host_add("host-d")).is_err(), "already used");

        let old = id(&rows, "host-c");
        let found = block_on(demo.host_accept_identity(&old)).unwrap();
        assert_ne!(found, old);
        assert!(block_on(demo.host_accept_identity(&found)).is_err());

        assert!(
            block_on(demo.host_remove(&id(&rows, "host-a"))).is_err(),
            "a host with a lane stays"
        );
        block_on(demo.host_remove(&found)).unwrap();
        let rows = block_on(demo.hosts_list()).unwrap();
        assert!(!rows.iter().find(|h| h.label == "host-c").unwrap().used);
    }

    #[test]
    fn a_lane_opens_only_on_a_connected_host() {
        let demo = demo();
        let rows = block_on(demo.hosts_list()).unwrap();
        let lane = block_on(demo.remote_lane_create(
            &id(&rows, "host-a"),
            "/home/me/proj",
            CliKind::Claude,
        ));
        let lane = lane.unwrap();
        assert_eq!(lane.key, "@host-a");
        assert!(lane.name.starts_with("proj-"), "{}", lane.name);
        // It shows in the host's group, beside the lane that was there.
        use keitora_surfaces::Projects as _;
        let groups = block_on(demo.list_projects()).unwrap();
        let group = groups.iter().find(|p| p.name == "@host-a").unwrap();
        assert_eq!(group.host, Some(HostLink::Connected));
        assert_eq!(group.worktrees.len(), 2);
        assert!(group.worktrees.contains(&lane.name));
        let down = groups.iter().find(|p| p.name == "@host-b").unwrap();
        assert_eq!(down.host, Some(HostLink::Unreachable));
        let down = block_on(demo.remote_lane_create(
            &id(&rows, "host-b"),
            "/home/me/proj",
            CliKind::Claude,
        ));
        assert!(
            matches!(down, Err(BackendError::Unavailable(_))),
            "{down:?}"
        );
    }
}
