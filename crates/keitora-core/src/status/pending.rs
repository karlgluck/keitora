//! What a project's task DB holds pending, as an app's presence reports it.

use std::path::Path;

use crate::projects::stores::ReadStores;

/// How many dispatch requests a project's DB at `path` holds pending, read through one of
/// `stores`' shared read-only handles. A DB of any age works; a missing one has nothing
/// pending.
pub fn dispatch_pending_in(stores: &ReadStores, path: &Path) -> i64 {
    stores
        .with(path, |rs| rs.store.dispatch_requests_pending_count())
        .unwrap_or_default()
}
