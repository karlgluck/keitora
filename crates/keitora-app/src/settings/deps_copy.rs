//! The Settings "Dependencies" section's rows: what the doctor found for the rex server,
//! git and each agent CLI, as the section shows it. Keitora installs none of them, so a row
//! carries no action: a missing tool's row says so, with the command that gets or starts it
//! when the doctor has one.

use keitora_surfaces::types::{DoctorRow, DoctorStatus};

/// A settings row's detail tone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowTone {
    Ok,
    Warn,
    Error,
    Muted,
}

/// One row of the Dependencies section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsRow {
    pub tool: String,
    /// The version, or why there isn't one.
    pub detail: String,
    pub tone: RowTone,
    pub path: Option<String>,
    /// What to run about a missing tool: the install command of an agent CLI, or how to
    /// start the rex server.
    pub hint: Option<String>,
}

/// The Dependencies section's rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsModel {
    pub rows: Vec<SettingsRow>,
}

/// A missing tool's detail, and the rex server's when it does not answer. A row with
/// either shows its hint.
pub const NOT_FOUND: &str = "not found";
pub const NOT_RUNNING: &str = "not running";
/// The terminal server the sessions run on, as the views name it. Keitora connects to the
/// user's rex server and never installs, starts or stops it.
pub const TERMINAL_SERVER: &str = "rex";
/// The rex server's row.
pub const REX_TOOL: &str = TERMINAL_SERVER;

fn row_detail(row: &DoctorRow) -> (String, RowTone) {
    match row.status {
        DoctorStatus::Ok => (
            row.version.clone().unwrap_or_else(|| "found".to_string()),
            RowTone::Ok,
        ),
        // The user starts rex themselves, so its row says what is wrong, not "not found".
        DoctorStatus::Missing if row.tool == REX_TOOL => (NOT_RUNNING.to_string(), RowTone::Error),
        DoctorStatus::Missing => (NOT_FOUND.to_string(), RowTone::Muted),
        DoctorStatus::TooOld => (
            match (row.version.as_deref(), row.floor.as_deref()) {
                (v, Some(floor)) => format!("{}, needs {floor}+", v.unwrap_or("?")),
                (v, None) => format!("{}, too old", v.unwrap_or("?")),
            },
            RowTone::Warn,
        ),
        DoctorStatus::Unknown => ("version unknown".to_string(), RowTone::Muted),
    }
}

/// The Dependencies section's rows from the doctor's.
pub fn settings_model(rows: &[DoctorRow]) -> SettingsModel {
    let rows = rows
        .iter()
        .map(|row| {
            let (detail, tone) = row_detail(row);
            SettingsRow {
                tool: row.tool.clone(),
                detail,
                tone,
                path: row.path.clone(),
                hint: row.hint.clone(),
            }
        })
        .collect();
    SettingsModel { rows }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keitora_surfaces::types::DoctorAction;

    fn row(
        tool: &str,
        path: Option<&str>,
        version: Option<&str>,
        status: DoctorStatus,
    ) -> DoctorRow {
        DoctorRow {
            tool: tool.into(),
            path: path.map(Into::into),
            version: version.map(Into::into),
            floor: None,
            status,
            action: None,
            hint: None,
        }
    }

    #[test]
    fn settings_maps_doctor_rows_to_details_and_tones() {
        let rows = [
            row(
                "rex",
                Some("npipe:////./pipe/rex-x"),
                Some("API revision 31"),
                DoctorStatus::Ok,
            ),
            row("git", None, Some("2.43.0"), DoctorStatus::Ok),
            row("claude", None, None, DoctorStatus::Missing),
            row(
                "codex",
                Some("/Users/me/bin/codex"),
                None,
                DoctorStatus::Unknown,
            ),
            row("antigravity", None, None, DoctorStatus::Ok),
        ];
        let m = settings_model(&rows);
        let details: Vec<&str> = m.rows.iter().map(|r| r.detail.as_str()).collect();
        assert_eq!(
            details,
            [
                "API revision 31",
                "2.43.0",
                "not found",
                "version unknown",
                "found"
            ]
        );
        let tones: Vec<RowTone> = m.rows.iter().map(|r| r.tone).collect();
        assert_eq!(
            tones,
            [
                RowTone::Ok,
                RowTone::Ok,
                RowTone::Muted,
                RowTone::Muted,
                RowTone::Ok
            ]
        );
        assert_eq!(m.rows[0].path.as_deref(), Some("npipe:////./pipe/rex-x"));
        assert_eq!(m.rows[3].path.as_deref(), Some("/Users/me/bin/codex"));
    }

    /// The rex server's row: its API revision when it answers; when it does not, an error
    /// that says how to start it.
    #[test]
    fn the_rex_row_says_not_running_and_how_to_start_it() {
        let down = DoctorRow {
            hint: Some("start it with `rex server start`".into()),
            ..row("rex", None, None, DoctorStatus::Missing)
        };
        let m = settings_model(&[down]);
        assert_eq!(m.rows[0].detail, NOT_RUNNING);
        assert_eq!(m.rows[0].tone, RowTone::Error);
        assert_eq!(
            m.rows[0].hint.as_deref(),
            Some("start it with `rex server start`")
        );
        assert_eq!(REX_TOOL, "rex");
    }

    #[test]
    fn settings_carries_the_install_hint_on_a_missing_antigravity_row() {
        let hint = "curl -fsSL https://example.com/install.sh | bash";
        let rows = [DoctorRow {
            hint: Some(hint.into()),
            ..row("antigravity", None, None, DoctorStatus::Missing)
        }];
        let m = settings_model(&rows);
        assert_eq!(m.rows[0].detail, NOT_FOUND);
        assert_eq!(m.rows[0].hint.as_deref(), Some(hint));
    }

    /// A tool below a floor says both versions; an action the doctor names is not offered
    /// (Keitora installs nothing).
    #[test]
    fn a_tool_below_its_floor_says_so_and_offers_nothing() {
        let old = DoctorRow {
            floor: Some("2.40.0".into()),
            action: Some(DoctorAction::Upgrade),
            ..row("git", None, Some("2.30.0"), DoctorStatus::TooOld)
        };
        let no_floor = row("git", None, None, DoctorStatus::TooOld);
        let m = settings_model(&[old, no_floor]);
        assert_eq!(m.rows[0].detail, "2.30.0, needs 2.40.0+");
        assert_eq!(m.rows[0].tone, RowTone::Warn);
        assert_eq!(m.rows[1].detail, "?, too old");
    }
}
