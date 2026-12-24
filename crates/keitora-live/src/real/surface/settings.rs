//! The live Settings Surface.

use std::sync::Arc;

use keitora_surfaces::providers::ByCli;
use keitora_surfaces::settings::{ProjectSettingsSave, SettingsSnapshot, UserSettingsSave};
use keitora_surfaces::{BackendFuture, CliKind, DepsStatus, DoctorRow, HealthFinding};

use crate::drawer;
use crate::real::Exec;

impl keitora_surfaces::Settings for Exec {
    fn get_settings(&self) -> BackendFuture<SettingsSnapshot> {
        self.job(drawer::get)
    }

    fn save_project_settings(&self, save: ProjectSettingsSave) -> BackendFuture<()> {
        self.job(move |s| drawer::save_project(s, save))
    }

    fn save_user_settings(&self, save: UserSettingsSave) -> BackendFuture<()> {
        self.job(move |s| drawer::save_user(s, save))
    }

    /// A write: the poll pass after it pumps the lanes, so turned back on, a lane's pending
    /// card goes out at once instead of on the next tick.
    fn set_dispatch_workflow(&self, enabled: bool) -> BackendFuture<()> {
        self.write(move |s| drawer::dispatch_workflow(s, enabled))
    }

    fn set_skip_permissions(&self, cli: CliKind, enabled: bool) -> BackendFuture<()> {
        self.job(move |s| drawer::skip_permissions(s, cli, enabled))
    }

    fn commit_settings_to_project(&self) -> BackendFuture<()> {
        self.job(drawer::commit)
    }

    fn available_providers(&self) -> BackendFuture<ByCli<bool>> {
        self.settings.available_providers()
    }

    /// On the worker, so a read never overtakes the baseline tick's first evaluation.
    fn health_list(&self) -> BackendFuture<Vec<HealthFinding>> {
        let poller = Arc::clone(&self.poller);
        self.job(move |_| Ok(poller.health_list()))
    }

    /// The dependency snapshot; on the home only.
    fn deps_status(&self) -> BackendFuture<DepsStatus> {
        self.settings.deps_status()
    }

    fn deps_recheck(&self) -> BackendFuture<DepsStatus> {
        self.settings.deps_recheck()
    }

    fn deps_doctor(&self) -> BackendFuture<Vec<DoctorRow>> {
        self.settings.deps_doctor()
    }

    fn deps_details(&self) -> BackendFuture<String> {
        self.settings.deps_details()
    }
}
