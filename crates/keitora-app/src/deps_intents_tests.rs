//! The deps intents without a window: what each answer asks of the controller, and that
//! each intent reaches the backend as the call it names.

use std::sync::Arc;

use futures::executor::block_on;
use keitora_demo::{Action, ActionKind, Demo};
use keitora_surfaces::ManualTimer;

use super::*;
use crate::toast::ToastKind;

fn boom() -> BackendError {
    BackendError::Failed("boom".into())
}

fn toasts(f: &DepsFolded) -> Vec<(ToastKind, String)> {
    f.notices
        .iter()
        .map(|n| {
            let t = n.toast();
            (t.kind, t.body)
        })
        .collect()
}

fn error(prefix: &str) -> Vec<(ToastKind, String)> {
    vec![(ToastKind::Error, format!("{prefix}: boom"))]
}

#[test]
fn a_recheck_writes_its_snapshot_back() {
    let s = DepsStatus {
        platform: Some("windows-x86_64".into()),
        ..DepsStatus::default()
    };
    let f = settle(
        &DepsIntent::Recheck,
        DepsDone::Status(Ok(Box::new(s.clone()))),
    );
    assert_eq!(f.write_back.as_ref(), Some(&s));
    assert!(f.notices.is_empty());
}

#[test]
fn each_failure_says_why_after_its_prefix() {
    let cases = [
        (
            DepsIntent::Recheck,
            DepsDone::Status(Err(boom())),
            RECHECK_FAILED,
        ),
        (
            DepsIntent::Details,
            DepsDone::Text(Err(boom())),
            DETAILS_FAILED,
        ),
    ];
    for (intent, done, prefix) in cases {
        let f = settle(&intent, done);
        assert_eq!(toasts(&f), error(prefix), "{intent:?}");
        assert!(
            f.write_back.is_none() && f.clipboard.is_none(),
            "{intent:?}"
        );
    }
}

#[test]
fn a_doctor_read_fails_silently() {
    let f = settle(&DepsIntent::Doctor, DepsDone::Rows(Err(boom())));
    assert_eq!(f, DepsFolded::default());
}

#[test]
fn details_go_to_the_clipboard_with_a_toast() {
    let f = settle(&DepsIntent::Details, DepsDone::Text(Ok("report".into())));
    assert_eq!(f.clipboard.as_deref(), Some("report"));
    assert_eq!(
        toasts(&f),
        [(ToastKind::Success, DETAILS_COPIED.to_string())]
    );
}

#[test]
fn each_intent_reaches_the_backend_as_the_call_it_names() {
    let mock = Demo::named("normal", Arc::new(ManualTimer::new())).expect("scenario");
    let settings = Arc::clone(&mock.keitora().settings);
    let rows = block_on(run(settings.as_ref(), &DepsIntent::Doctor));
    let f = settle(&DepsIntent::Doctor, rows);
    assert_eq!(
        f.rows.expect("the doctor's rows")[0].tool,
        crate::settings::deps_copy::REX_TOOL
    );
    mock.clear_log();
    let done = block_on(run(settings.as_ref(), &DepsIntent::Recheck));
    let last: Action = mock.action_log().pop().expect("recorded").action;
    assert_eq!(last.kind(), ActionKind::DepsRecheck);
    assert!(settle(&DepsIntent::Recheck, done).write_back.is_some());
    let text = block_on(run(settings.as_ref(), &DepsIntent::Details));
    assert!(settle(&DepsIntent::Details, text).clipboard.is_some());
}
