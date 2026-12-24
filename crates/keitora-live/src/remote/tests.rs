use super::*;

// A remote pane's address names its host before the pane's own ids, and comes apart again.
#[test]
fn a_remote_panes_address_names_its_host() {
    let pane = HostPane {
        pane_id: "session:1 block:2".into(),
        terminal_id: "block:2".into(),
    };
    let far = addressed("host-a-id", &pane);
    assert_eq!(far.pane_id, "host-a-id|session:1 block:2");
    assert_eq!(far.terminal_id, "host-a-id|block:2");
    assert_eq!(
        split(&far.pane_id),
        Some(("host-a-id", "session:1 block:2"))
    );
    assert_eq!(split(&pane.pane_id), None);
}

// Each thing a remote lane cannot do says so in one line, with the reason.
#[test]
fn what_needs_the_hosts_disk_says_it_is_not_available() {
    for feature in Feature::ALL {
        let HostError::Refused(text) = unavailable(feature) else {
            panic!("not a refusal");
        };
        assert!(text.starts_with(feature.name()), "{text}");
        assert!(
            text.ends_with("is not available on a remote lane: it needs the host's disk"),
            "{text}"
        );
    }
    assert_eq!(Feature::ALL.len(), 7);
}

// A home with no file has no hosts and no lanes, and a host kept with an address this
// version does not read is shown unreachable, never dropped.
#[test]
fn a_home_reads_its_file_and_keeps_a_host_it_cannot_reach() {
    let dir = tempfile::tempdir().unwrap();
    let local = Endpoint::parse_host("http://127.0.0.1:9").unwrap();
    let hosts = RemoteHosts::open(dir.path(), local.clone()).unwrap();
    assert!(hosts.lanes().is_empty());
    drop(hosts);
    let stored = Stored {
        version: store::VERSION,
        hosts: vec![UsedHost {
            host_id: "host-a-id".into(),
            label: "host-a".into(),
            endpoint: "ssh://host-a".into(),
            server_run: None,
        }],
        lanes: vec![StoredLane {
            id: "lane-1".into(),
            host_id: "host-a-id".into(),
            folder: "/home/me/proj".into(),
            agent: CliKind::Claude,
            pane_id: Some("session:1 block:2".into()),
            terminal_id: Some("block:2".into()),
            last_status: Some("working".into()),
            last_seen: Some(1_800_000_000),
            ended: false,
            host_changed: false,
            server_restarted: false,
        }],
    };
    store::save(&dir.path().join(store::STORE_FILE), &stored).unwrap();
    let hosts = RemoteHosts::open(dir.path(), local).unwrap();
    hosts.refresh();
    let lanes = hosts.lanes();
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].host_state, HostState::Unreachable);
    assert_eq!(lanes[0].host_label, "host-a");
    assert_eq!(lanes[0].status.as_deref(), Some("working"));
    assert!(!lanes[0].ended);
    assert_eq!(lanes[0].unavailable, &Feature::ALL);
    // Its lane cannot be ended while the host is out of reach, and stays.
    assert!(matches!(
        hosts.close_lane("lane-1"),
        Err(HostError::Down(_))
    ));
    assert!(hosts.remove_host("host-a-id").is_err());
    assert_eq!(hosts.lanes().len(), 1);
}

// What a host that did not answer reads as. A refused connection has no server to wait for;
// a silence is given the time a dropped connection takes to come back, and no longer.
#[test]
fn a_host_that_does_not_answer_reads_by_why_and_for_how_long() {
    let grace = Duration::from_secs(70);
    let silent = ControlError::TimedOut;
    let closed = ControlError::Closed;
    let refused = ControlError::Refused("nothing listens".into());
    for early in [Duration::ZERO, Duration::from_secs(69)] {
        assert_eq!(down_state(&silent, early, grace), HostState::Reconnecting);
        assert_eq!(down_state(&closed, early, grace), HostState::Reconnecting);
        assert_eq!(down_state(&refused, early, grace), HostState::Unreachable);
    }
    for late in [grace, Duration::from_secs(600)] {
        assert_eq!(down_state(&silent, late, grace), HostState::Unreachable);
        assert_eq!(down_state(&closed, late, grace), HostState::Unreachable);
    }
    // Another machine answering is said as that whenever it is seen.
    let other = ControlError::WrongHost {
        expected: "host-a-id".into(),
        found: Some("host-b-id".into()),
    };
    assert_eq!(
        down_state(&other, Duration::from_secs(600), grace),
        HostState::IdentityChanged {
            found: Some("host-b-id".into())
        }
    );
}

// The bounds an interface shows a host's state within: a silent host is asked for seconds,
// and called unreachable only after the server's minute for a dropped client has passed.
#[test]
fn the_waits_of_a_host_are_seconds_and_past_the_servers_minute() {
    let tuning = RemoteTuning::default();
    assert_eq!(tuning.probe_wait, PROBE_WAIT);
    assert_eq!(tuning.reconnect_grace, RECONNECT_GRACE);
    assert!(PROBE_WAIT <= Duration::from_secs(5));
    assert!(RECONNECT_GRACE > Duration::from_secs(60));
    assert!(RECONNECT_GRACE <= Duration::from_secs(90));
}

// An ended lane says why in one line, and a lane that has not ended says nothing.
#[test]
fn an_ended_lane_says_why() {
    let lane = |ended, host_changed, server_restarted| StoredLane {
        id: "lane-1".into(),
        host_id: "host-a-id".into(),
        folder: "/home/me/proj".into(),
        agent: CliKind::Claude,
        pane_id: None,
        terminal_id: None,
        last_status: None,
        last_seen: None,
        ended,
        host_changed,
        server_restarted,
    };
    assert_eq!(ended_why(&lane(false, false, false)), None);
    assert_eq!(ended_why(&lane(false, true, false)), None);
    assert_eq!(ended_why(&lane(true, false, false)), Some(LANE_ENDED));
    assert_eq!(
        ended_why(&lane(true, true, false)),
        Some(LANE_ENDED_HOST_CHANGED)
    );
    // A restart is the nearer cause, whatever else happened to the host before.
    for host_changed in [false, true] {
        assert_eq!(
            ended_why(&lane(true, host_changed, true)),
            Some(LANE_ENDED_SERVER_RESTARTED)
        );
    }
    assert!(LANE_ENDED_SERVER_RESTARTED.contains("restarted"));
    assert!(LANE_ENDED_SERVER_RESTARTED.contains("no longer running"));
    assert!(LANE_ENDED_HOST_CHANGED.starts_with("The host's identity changed"));
}

// A file written before a host's server run and a lane's restart were kept still loads, and
// the new fields are left out of a file that has nothing to say in them.
#[test]
fn a_file_without_the_servers_run_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(store::STORE_FILE);
    let earlier = r#"{"version":1,
        "hosts":[{"host_id":"host-a-id","label":"host-a","endpoint":"https://host-a.example.com"}],
        "lanes":[{"id":"lane-1","host_id":"host-a-id","folder":"/home/me/proj","agent":"claude",
                  "pane_id":"session:1 block:2","terminal_id":"block:2"}]}"#;
    std::fs::write(&file, earlier).unwrap();
    let mut got = store::load(&file).unwrap();
    assert_eq!(got.hosts[0].server_run, None);
    assert!(!got.lanes[0].server_restarted);
    store::save(&file, &got).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("server_run"), "{text}");
    assert!(!text.contains("server_restarted"), "{text}");

    got.hosts[0].server_run = Some("run-1".into());
    got.lanes[0].ended = true;
    got.lanes[0].server_restarted = true;
    store::save(&file, &got).unwrap();
    assert_eq!(store::load(&file).unwrap(), got);
}
