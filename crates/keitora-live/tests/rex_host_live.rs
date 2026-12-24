//! The rex host against a rex server running on this machine:
//! `cargo test -p keitora-live --test rex_host_live -- --ignored --test-threads=1`.
//!
//! Every session these tests make carries a `ktest-` home tag and is ended again, also when a
//! test fails; no other session is touched, and the server is never started or stopped.
//!
//! What each test does is in `rex_flow`, which `rex_host_fake` runs on a server in its own
//! process. Started in a pane with no arguments, this binary runs its one test that isn't
//! ignored: the stand-in agent, which talks to the pane's terminal directly.

mod rex_flow;

use keitora_rex::Endpoint;
use rex_flow::{Server, Wiring};

fn server() -> Server {
    Server {
        endpoint: Endpoint::local().expect("a rex server runs on this machine"),
        wiring: Wiring::Terminal,
    }
}

#[test]
fn stand_in_agent() {
    rex_flow::stand_in_agent();
}

#[test]
#[ignore = "needs a rex server running on this machine"]
fn a_pane_runs_an_agent_that_is_read_typed_to_and_closed() {
    rex_flow::a_pane_runs_an_agent_that_is_read_typed_to_and_closed(&server());
}

#[test]
#[ignore = "needs a rex server running on this machine"]
fn a_pane_whose_agent_ends_leaves_the_list() {
    rex_flow::a_pane_whose_agent_ends_leaves_the_list(&server());
}

#[test]
#[ignore = "needs a rex server running on this machine"]
fn a_second_host_adopts_and_a_stop_ends_only_its_own_homes_sessions() {
    rex_flow::a_second_host_adopts_and_a_stop_ends_only_its_own_homes_sessions(&server());
}

#[test]
#[ignore = "needs a rex server running on this machine"]
fn a_report_shows_in_the_agent_list_without_waiting_for_a_look() {
    rex_flow::a_report_shows_in_the_agent_list_without_waiting_for_a_look(&server());
}
