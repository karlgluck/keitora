//! The deps intents without a window: what each answer asks of the controller, and that
//! each intent reaches the backend as the call it names.

use std::sync::Arc;

use futures::executor::block_on;
use keitora_demo::Demo;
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
fn a_recheck_shows_the_rows_it_read() {
    let f = settle(&DepsIntent::Recheck, DepsDone::Rows(Ok(Vec::new())));
    assert_eq!(f.rows, Some(Vec::new()));
    assert!(f.notices.is_empty());
}

#[test]
fn each_failure_says_why_after_its_prefix() {
    let cases = [
        (
            DepsIntent::Recheck,
            DepsDone::Rows(Err(boom())),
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
        assert!(f.rows.is_none() && f.clipboard.is_none(), "{intent:?}");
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
    let reads = mock.doctor_reads();
    let done = block_on(run(settings.as_ref(), &DepsIntent::Recheck));
    assert_eq!(mock.doctor_reads(), reads + 1);
    assert!(settle(&DepsIntent::Recheck, done).rows.is_some());
    let text = block_on(run(settings.as_ref(), &DepsIntent::Details));
    assert!(settle(&DepsIntent::Details, text).clipboard.is_some());
}
