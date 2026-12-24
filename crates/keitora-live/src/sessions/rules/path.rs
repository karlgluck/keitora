//! Paths and environment names as Windows compares them, judged on their text so every
//! check is the same on every system.

use std::ffi::{OsStr, OsString};

/// Case-insensitive lookup over a captured environment, as Windows env names are: `name`'s
/// value when it is set and not empty.
pub fn lookup<'a, K: AsRef<OsStr>>(vars: &'a [(K, OsString)], name: &str) -> Option<&'a OsStr> {
    vars.iter()
        .find(|(k, v)| {
            k.as_ref()
                .to_str()
                .is_some_and(|k| k.eq_ignore_ascii_case(name))
                && !v.is_empty()
        })
        .map(|(_, v)| v.as_os_str())
}

/// A path folded for comparison: no `\\?\` prefix, `\` separators, no trailing
/// separator, lowercase (Windows paths are case-insensitive).
pub fn normalize_path(path: &str) -> String {
    let mut out = keitora_terminal::text::strip_verbatim(path)
        .replace('/', r"\")
        .to_lowercase();
    while out.len() > 1 && out.ends_with('\\') && !out.ends_with(r":\") {
        out.pop();
    }
    out
}

/// Whether `path` is `root` or lies under it (normalised, component-aligned).
pub fn is_under(path: &str, root: &str) -> bool {
    let path = normalize_path(path);
    let root = normalize_path(root);
    path == root
        || path
            .strip_prefix(&root)
            .is_some_and(|rest| rest.starts_with('\\') || root.ends_with('\\'))
}

/// The prefix of the private server's perf switches (`KEITORA_PERF_*`).
/// They are server-only: every herdr call strips any inherited one.
pub const PERF_VAR_PREFIX: &str = "KEITORA_PERF_";

/// Whether an inherited variable is stripped from every herdr call: any
/// `HERDR_*` or `KEITORA_PERF_*` (case-insensitive prefixes, as Windows names
/// are).
pub fn is_stripped_var(name: &str) -> bool {
    ["HERDR_", PERF_VAR_PREFIX].iter().any(|prefix| {
        name.get(..prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lookup_ignores_case_and_an_empty_value() {
        let vars = vec![
            (OsString::from("SystemRoot"), OsString::from(r"C:\Windows")),
            (OsString::from("EMPTY"), OsString::new()),
        ];
        assert_eq!(lookup(&vars, "SYSTEMROOT"), Some(OsStr::new(r"C:\Windows")));
        assert_eq!(lookup(&vars, "empty"), None);
        assert_eq!(lookup(&vars, "PATH"), None);
    }

    #[test]
    fn normalize_and_is_under() {
        assert_eq!(normalize_path(r"\\?\C:\A\b\"), r"c:\a\b");
        assert_eq!(normalize_path("C:/A/b"), r"c:\a\b");
        assert_eq!(normalize_path(r"C:\"), r"c:\");
        assert!(is_under(r"C:\Tmp\poc\run\1", "c:/tmp/poc"));
        assert!(is_under("c:/tmp/poc", r"C:\Tmp\Poc\"));
        assert!(!is_under(r"C:\Tmp\poc-other", r"C:\Tmp\poc"));
        assert!(is_under(r"C:\anything", r"C:\"));
    }

    #[test]
    fn only_the_two_prefixes_are_stripped_whatever_their_case() {
        for name in [
            "HERDR_SOCKET",
            "herdr_pane_id",
            "KEITORA_PERF_TRACE",
            "keitora_perf_timer",
        ] {
            assert!(is_stripped_var(name), "{name}");
        }
        for name in [
            "HERDRX",
            "MY_HERDR_THING",
            "KEITORA_PERFX",
            "KEITORA_PERF",
            "H\u{e9}RDR_X",
        ] {
            assert!(!is_stripped_var(name), "{name}");
        }
    }
}
