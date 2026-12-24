//! What a command hands back to `main`: its printed result, or a failure that carries
//! the process exit code.

use serde_json::Value;

/// A failure with the exit code the process should end with. An empty `msg` prints
/// nothing on stderr (the command already printed its result on stdout).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitError {
    pub code: i32,
    pub msg: String,
}

impl ExitError {
    pub fn new(code: i32, msg: impl Into<String>) -> Self {
        ExitError {
            code,
            msg: msg.into(),
        }
    }
}

impl std::fmt::Display for ExitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for ExitError {}

/// A store `Conflict` is a rule rejection (exit 4); anything else is unexpected (1).
pub fn store_err(e: keitora_tasks::Error) -> ExitError {
    match e {
        keitora_tasks::Error::Conflict(m) => ExitError::new(4, m),
        other => ExitError::new(1, other.to_string()),
    }
}

impl From<keitora_tasks::Error> for ExitError {
    fn from(e: keitora_tasks::Error) -> Self {
        store_err(e)
    }
}

/// The exit code for a boxed error from `run()`.
pub fn exit_code(e: &(dyn std::error::Error + 'static)) -> i32 {
    e.downcast_ref::<ExitError>().map(|x| x.code).unwrap_or(1)
}

/// What a command prints, and how the process exits after printing it.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub value: Value,
    pub human: String,
    pub code: i32,
}

impl Output {
    /// The text to print for `--json` or not.
    pub fn render(&self, json: bool) -> String {
        if json {
            serde_json::to_string_pretty(&self.value).unwrap_or_default()
        } else {
            self.human.clone()
        }
    }
}
