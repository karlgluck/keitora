//! The Hosts contract: what every world's host list and its actions hold to, whether it has
//! hosts or none. Nothing here opens a lane: that needs a host that answers.

use super::*;
use crate::HostRow;

fn rows(s: &Subject) -> Vec<HostRow> {
    block_on(s.keitora.hosts.hosts_list()).expect("the host list reads")
}

/// The list reads; at most one row is this machine, and every used host has an identity
/// and a connection state.
pub fn the_host_list_reads(make: Make) {
    let s = make(&World::standard());
    let rows = rows(&s);
    assert!(rows.iter().filter(|h| h.local).count() <= 1, "{rows:?}");
    for h in rows.iter().filter(|h| h.used) {
        assert!(h.host_id.is_some() && h.link.is_some(), "{h:?}");
    }
    for h in rows.iter().filter(|h| !h.used) {
        assert_eq!(h.link, None, "{h:?}");
        assert_eq!(h.lanes, 0, "{h:?}");
    }
}

/// A host rex does not list is never added.
pub fn an_unlisted_host_is_not_added(make: Make) {
    let s = make(&World::standard());
    let before = rows(&s);
    assert!(block_on(s.keitora.hosts.host_add("no-such-host")).is_err());
    assert_eq!(rows(&s), before);
}

/// Removing or accepting a host the home does not use is refused, and changes nothing.
pub fn an_unknown_host_is_neither_removed_nor_accepted(make: Make) {
    let s = make(&World::standard());
    let before = rows(&s);
    assert!(block_on(s.keitora.hosts.host_remove("no-such-id")).is_err());
    assert!(block_on(s.keitora.hosts.host_accept_identity("no-such-id")).is_err());
    assert_eq!(rows(&s), before);
}

/// A lane needs a folder: one line with something in it.
pub fn a_lane_needs_a_folder(make: Make) {
    let s = make(&World::standard());
    for folder in ["", "   ", "a\nb"] {
        let made = s
            .keitora
            .hosts
            .remote_lane_create("no-such-id", folder, CliKind::Claude);
        assert!(
            matches!(block_on(made), Err(BackendError::Invalid(_))),
            "{folder:?}"
        );
    }
}

/// A lane on a host the home does not use is refused.
pub fn a_lane_on_an_unknown_host_is_refused(make: Make) {
    let s = make(&World::standard());
    let made = s
        .keitora
        .hosts
        .remote_lane_create("no-such-id", "/home/me/proj", CliKind::Claude);
    assert!(block_on(made).is_err());
}

/// One `#[test]` per hosts contract, over the subjects `$make` (`fn(&World) -> Subject`)
/// builds.
#[macro_export]
macro_rules! hosts_contract {
    ($make:expr) => {
        mod hosts_contract {
            #[allow(unused_imports)]
            use super::*;
            use $crate::contract as c;

            fn make(world: &c::World) -> c::Subject {
                ($make)(world)
            }

            #[test]
            fn the_host_list_reads() {
                c::hosts::the_host_list_reads(&make);
            }
            #[test]
            fn an_unlisted_host_is_not_added() {
                c::hosts::an_unlisted_host_is_not_added(&make);
            }
            #[test]
            fn an_unknown_host_is_neither_removed_nor_accepted() {
                c::hosts::an_unknown_host_is_neither_removed_nor_accepted(&make);
            }
            #[test]
            fn a_lane_needs_a_folder() {
                c::hosts::a_lane_needs_a_folder(&make);
            }
            #[test]
            fn a_lane_on_an_unknown_host_is_refused() {
                c::hosts::a_lane_on_an_unknown_host_is_refused(&make);
            }
        }
    };
}
