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
