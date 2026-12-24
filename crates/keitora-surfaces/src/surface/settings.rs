//! The Settings Surface: the settings drawer's forms, health and dependencies.

use crate::providers::ByCli;
use crate::settings::{ProjectSettingsSave, SettingsSnapshot, UserSettingsSave};
use crate::BackendFuture;
use crate::{CliKind, DepsStatus, DoctorRow, HealthFinding};

pub trait Settings: Send + Sync {
    /// The active project's and the user's settings in one read.
    fn get_settings(&self) -> BackendFuture<SettingsSnapshot>;
    /// Write the active project's editable settings, every provider included. Emits
    /// `Event::ProjectChanged`, and `Event::DiffBaseChanged` when the project's diff base
    /// changed.
    fn save_project_settings(&self, save: ProjectSettingsSave) -> BackendFuture<()>;
    /// Write every provider's user-level path and the default CLI. Emits
    /// `Event::ProjectChanged`.
    fn save_user_settings(&self, save: UserSettingsSave) -> BackendFuture<()>;
    /// Persist the user-level `[fork] dispatch_workflow` switch; it applies at once. Emits
    /// `Event::WorktreesChanged` and `Event::TasksChanged`, so the rail and the board show
    /// or hide the workflow's controls.
    fn set_dispatch_workflow(&self, enabled: bool) -> BackendFuture<()>;
    /// Persist `cli`'s user-level autonomy flag. Persist-only: the next session spawned
    /// reads it.
    fn set_skip_permissions(&self, cli: CliKind, enabled: bool) -> BackendFuture<()>;
    /// Write the active project's settings to a `keitora.toml` in its root. Emits
    /// `Event::ProjectChanged`.
    fn commit_settings_to_project(&self) -> BackendFuture<()>;
    /// Which provider CLIs are installed.
    fn available_providers(&self) -> BackendFuture<ByCli<bool>>;
    fn health_list(&self) -> BackendFuture<Vec<HealthFinding>>;
    fn deps_status(&self) -> BackendFuture<DepsStatus>;
    /// Read the dependencies again; also emits `Event::DepsStatus`.
    fn deps_recheck(&self) -> BackendFuture<DepsStatus>;
    /// The terminal server, git and one row per provider CLI.
    fn deps_doctor(&self) -> BackendFuture<Vec<DoctorRow>>;
    /// The plain-text "Copy details" report.
    fn deps_details(&self) -> BackendFuture<String>;
}
