//! What a pane may be asked for and what it carries: the size limits of one typed text and one
//! screen read, the variable that marks an agent's pane, and the check of a pane's variables
//! against its home's.

use std::ffi::OsString;

/// The most text one typed send may carry, in bytes.
pub const SEND_TEXT_MAX: usize = 8 * 1024;
/// The most lines one screen read may ask for.
pub const READ_LINES_MAX: u32 = 2000;

/// The variable (and value) put on every pane made for an agent:
/// [`keitora_tasks::AGENT_ENV`], which the `keitora` CLI reads to refuse what only a human
/// may do.
pub const AGENT_MARKER: (&str, &str) = (keitora_tasks::AGENT_ENV, "1");

/// Check one pane env against a home's variables `fixed`: `env` holds exactly those, each
/// with its value. Anything a pane carries besides them (the agent marker) is the host's to
/// add, never the caller's. Gives the variables as text, or why the env is refused.
pub(crate) fn check_pane_env_against(
    fixed: &[(String, OsString)],
    env: &[(String, OsString)],
) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in env {
        let Some((key, want)) = fixed.iter().find(|(f, _)| f.eq_ignore_ascii_case(k)) else {
            return Err(format!("`{k}` is not a pane variable here"));
        };
        if out.iter().any(|(o, _)| o == key) {
            return Err(format!("`{key}` is set twice"));
        }
        if v != want {
            return Err(format!("`{key}` isn't this home's"));
        }
        let v = v
            .to_str()
            .ok_or_else(|| format!("`{key}` has an unusable value"))?;
        out.push((key.clone(), v.to_string()));
    }
    if out.len() != fixed.len() {
        return Err("a pane needs every one of its home's variables".to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> Vec<(String, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect()
    }

    #[test]
    fn a_pane_env_is_exactly_its_homes_variables() {
        let fixed = vars(&[("KEITORA_PANE", "1"), ("KEITORA_HOME", "D:/scratch/home")]);
        // In any order and any case of the name, spelled as the home spells it.
        let env = vars(&[("keitora_home", "D:/scratch/home"), ("KEITORA_PANE", "1")]);
        assert_eq!(
            check_pane_env_against(&fixed, &env).unwrap(),
            vec![
                ("KEITORA_HOME".to_string(), "D:/scratch/home".to_string()),
                ("KEITORA_PANE".to_string(), "1".to_string()),
            ]
        );
    }

    #[test]
    fn a_pane_env_with_another_missing_doubled_or_changed_variable_is_refused() {
        let fixed = vars(&[("KEITORA_PANE", "1"), ("KEITORA_HOME", "D:/scratch/home")]);
        let why = |env: &[(&str, &str)]| check_pane_env_against(&fixed, &vars(env)).unwrap_err();
        assert_eq!(
            why(&[("KEITORA_PANE", "1"), ("PATH", "x")]),
            "`PATH` is not a pane variable here"
        );
        assert_eq!(
            why(&[("KEITORA_PANE", "1"), ("keitora_pane", "1")]),
            "`KEITORA_PANE` is set twice"
        );
        assert_eq!(
            why(&[("KEITORA_PANE", "1"), ("KEITORA_HOME", "D:/scratch/other")]),
            "`KEITORA_HOME` isn't this home's"
        );
        assert_eq!(
            why(&[("KEITORA_PANE", "1")]),
            "a pane needs every one of its home's variables"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_value_that_is_not_utf_8_is_refused() {
        use std::os::unix::ffi::OsStringExt;
        let bad = OsString::from_vec(vec![0xff]);
        let fixed = vec![("KEITORA_HOME".to_string(), bad.clone())];
        assert_eq!(
            check_pane_env_against(&fixed, &fixed).unwrap_err(),
            "`KEITORA_HOME` has an unusable value"
        );
    }
}
