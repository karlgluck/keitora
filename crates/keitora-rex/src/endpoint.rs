//! Where a rex server listens, and connecting to it.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::WebSocketStream;

/// The byte stream a connection runs over.
#[cfg(windows)]
pub(crate) type Socket = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(unix)]
pub(crate) type Socket = tokio::net::UnixStream;

pub(crate) type WebSocket = WebSocketStream<Socket>;

/// The address of a local rex server.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Endpoint {
    /// A Windows named pipe, by its full name (`\\.\pipe\…`).
    Pipe(String),
    /// A Unix socket.
    Unix(PathBuf),
}

/// Why a local server's address could not be found.
#[derive(Debug)]
pub enum EndpointError {
    /// The `rex` command could not be started.
    Run(io::Error),
    /// `rex server status` failed (no server runs, for one), with what it printed.
    Status(String),
    /// Its output names no endpoint this crate can connect to.
    Unrecognized,
}

impl fmt::Display for EndpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EndpointError::Run(e) => write!(f, "could not run rex: {e}"),
            EndpointError::Status(text) => write!(f, "rex server status failed: {text}"),
            EndpointError::Unrecognized => {
                f.write_str("rex server status names no endpoint that can be connected to")
            }
        }
    }
}

impl std::error::Error for EndpointError {}

impl Endpoint {
    /// Parses an address as rex prints it: `npipe:////./pipe/<name>`, `unix://<path>` or a bare
    /// absolute socket path. Anything else (a network address) is `None`.
    pub fn parse(address: &str) -> Option<Endpoint> {
        let address = address.trim();
        if let Some(pipe) = address.strip_prefix("npipe://") {
            let name = pipe.strip_prefix("//./pipe/").filter(|n| !n.is_empty())?;
            return Some(Endpoint::Pipe(format!(r"\\.\pipe\{name}")));
        }
        let path = address.strip_prefix("unix://").unwrap_or(address);
        path.starts_with('/')
            .then(|| Endpoint::Unix(PathBuf::from(path)))
    }

    /// The endpoint in what `rex server status` prints: its `endpoint:` line.
    pub fn from_status(status: &str) -> Option<Endpoint> {
        status
            .lines()
            .find_map(|line| line.trim().strip_prefix("endpoint:"))
            .and_then(Endpoint::parse)
    }

    /// Asks `rex server status` where the local server listens. Starts no server: with none
    /// running this fails.
    pub fn local() -> Result<Endpoint, EndpointError> {
        let mut cmd = Command::new("rex");
        cmd.args(["--autostart=false", "server", "status"])
            .stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            /// `CREATE_NO_WINDOW`: no console flashes up when the caller has none.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let out = cmd.output().map_err(EndpointError::Run)?;
        if !out.status.success() {
            let text = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(EndpointError::Status(text));
        }
        Endpoint::from_status(&String::from_utf8_lossy(&out.stdout))
            .ok_or(EndpointError::Unrecognized)
    }

    #[cfg(windows)]
    async fn connect(&self) -> io::Result<Socket> {
        use tokio::net::windows::named_pipe::ClientOptions;
        /// `SECURITY_IDENTIFICATION`: the server may see who connects, and no more. Without it
        /// the server cannot tell who the caller is and refuses every request.
        const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
        /// `ERROR_PIPE_BUSY`: every instance of the pipe is taken, until the server makes
        /// another one a moment later.
        const ERROR_PIPE_BUSY: i32 = 231;
        let Endpoint::Pipe(name) = self else {
            return Err(unsupported(self));
        };
        loop {
            // tokio adds SECURITY_SQOS_PRESENT, which makes Windows honour the flag.
            match ClientOptions::new()
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(name)
            {
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    // The caller's timeout bounds this.
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                result => return result,
            }
        }
    }

    #[cfg(unix)]
    async fn connect(&self) -> io::Result<Socket> {
        match self {
            Endpoint::Unix(path) => Socket::connect(path).await,
            Endpoint::Pipe(_) => Err(unsupported(self)),
        }
    }

    /// Opens a WebSocket at `path` with `subprotocol`; the handshake fails if the server does
    /// not agree to that subprotocol.
    pub(crate) async fn websocket(
        &self,
        path: &str,
        subprotocol: &'static str,
    ) -> Result<WebSocket, WsError> {
        let socket = self.connect().await?;
        // The server takes any host name over a local endpoint.
        let mut request = format!("ws://localhost{path}").into_client_request()?;
        request.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static(subprotocol),
        );
        let (ws, _) = tokio_tungstenite::client_async(request, socket).await?;
        Ok(ws)
    }
}

fn unsupported(endpoint: &Endpoint) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{endpoint:?} cannot be reached on this system"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Both address forms become what the system's own connect call takes.
    #[test]
    fn parses_pipe_and_socket_addresses() {
        assert_eq!(
            Endpoint::parse("npipe:////./pipe/rex-proj"),
            Some(Endpoint::Pipe(r"\\.\pipe\rex-proj".into()))
        );
        for address in ["unix:///tmp/proj/rex.sock", "/tmp/proj/rex.sock"] {
            assert_eq!(
                Endpoint::parse(address),
                Some(Endpoint::Unix("/tmp/proj/rex.sock".into()))
            );
        }
        for bad in [
            "",
            "npipe://",
            "npipe:////./pipe/",
            "127.0.0.1:7000",
            "unix://",
        ] {
            assert_eq!(Endpoint::parse(bad), None, "{bad:?}");
        }
    }

    // The endpoint comes from its own line, not the listener line that repeats it.
    #[test]
    fn finds_the_endpoint_line_in_the_status() {
        let status = "you: x over named_pipe\r\nendpoint: npipe:////./pipe/rex-proj\r\n\
                      listener: npipe:////./pipe/rex-other (named_pipe)\r\nversion: 1.0.1\r\n";
        assert_eq!(
            Endpoint::from_status(status),
            Some(Endpoint::Pipe(r"\\.\pipe\rex-proj".into()))
        );
        assert_eq!(
            Endpoint::from_status("version: 1.0.1\nendpoint: /tmp/rex.sock\n"),
            Some(Endpoint::Unix("/tmp/rex.sock".into()))
        );
        assert_eq!(Endpoint::from_status("version: 1.0.1\n"), None);
    }
}
