//! Where a rex server listens, and connecting to it.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::WebSocketStream;

/// The byte stream a connection runs over, whatever it is made of.
pub(crate) trait Wire: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Wire for T {}
pub(crate) type Socket = Box<dyn Wire>;

pub(crate) type WebSocket = WebSocketStream<Socket>;

/// The address of a rex server.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Endpoint {
    /// A Windows named pipe, by its full name (`\\.\pipe\…`).
    Pipe(String),
    /// A Unix socket.
    Unix(PathBuf),
    /// A server on another machine, reached over TLS (`https://host[:port]`). The server's
    /// certificate must be valid for `host`; nothing turns that check off.
    Tls { host: String, port: u16 },
    /// A plain connection to this machine's own loopback address (`http://127.0.0.1:port`):
    /// the local end of a forward the user set up. Never another machine.
    ///
    /// No supported use yet. Rex 1.0.1 refuses to start a plain TCP listener unless it is
    /// told to admit anonymous callers with full access (`--allow-anonymous`), because it
    /// cannot tell who such a caller is, and Keitora never suggests that. Until rex can
    /// identify a caller on such a listener, the form is kept for the tests' own servers.
    Loopback { host: String, port: u16 },
}

/// Why an address is not one a server on another machine can be reached at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressError {
    /// A plain `http://` address that is not this machine's loopback.
    PlainOffLoopback(String),
    /// Not a form this crate connects to.
    Unrecognized(String),
}

impl fmt::Display for AddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AddressError::PlainOffLoopback(address) => write!(
                f,
                "{address} is a plain http address of another machine: only https reaches \
                 another machine, and plain http only this machine's loopback"
            ),
            AddressError::Unrecognized(address) => {
                write!(f, "{address} is no address a rex server can be reached at")
            }
        }
    }
}

impl std::error::Error for AddressError {}

/// The port of an `https://` address that names none.
const HTTPS_PORT: u16 = 443;
/// The port of an `http://` address that names none.
const HTTP_PORT: u16 = 80;

/// Splits `host[:port]` (an IPv6 literal in brackets), with nothing after it but a `/`.
fn host_port(rest: &str, default_port: u16) -> Option<(String, u16)> {
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (host, port) = match rest.strip_prefix('[') {
        Some(v6) => {
            let (host, after) = v6.split_once(']')?;
            (host, after.strip_prefix(':'))
        }
        None => match rest.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (rest, None),
        },
    };
    let port = match port {
        Some(text) => text.parse().ok().filter(|p| *p != 0)?,
        None => default_port,
    };
    let ok = !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':' | '_'));
    ok.then(|| (host.to_ascii_lowercase(), port))
}

/// Whether `host` is this machine's loopback: `localhost` or a loopback IP literal.
fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// How a client keeps its connections to a server on another machine: a link that cannot
/// reach its server keeps trying to resume for most of the minute the server keeps it.
const NETWORK_RESUME_PATIENCE: std::time::Duration = std::time::Duration::from_secs(45);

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
    /// Parses an address a host is listed with: every local form [`Endpoint::parse`] takes,
    /// `https://host[:port]`, a bare `host[:port]` under `.ts.net` (rex lists a tailnet name
    /// without its scheme; it is served over https), and `http://` for this machine's loopback
    /// only (a form with no supported use yet: see [`Endpoint::Loopback`]).
    pub fn parse_host(address: &str) -> Result<Endpoint, AddressError> {
        let address = address.trim();
        if let Some(local) = Endpoint::parse(address) {
            return Ok(local);
        }
        let unrecognized = || AddressError::Unrecognized(address.to_owned());
        if let Some(rest) = address.strip_prefix("https://") {
            let (host, port) = host_port(rest, HTTPS_PORT).ok_or_else(unrecognized)?;
            return Ok(Endpoint::Tls { host, port });
        }
        if let Some(rest) = address.strip_prefix("http://") {
            let (host, port) = host_port(rest, HTTP_PORT).ok_or_else(unrecognized)?;
            return match is_loopback(&host) {
                true => Ok(Endpoint::Loopback { host, port }),
                false => Err(AddressError::PlainOffLoopback(address.to_owned())),
            };
        }
        if address.contains("://") {
            return Err(unrecognized());
        }
        match host_port(address, HTTPS_PORT) {
            Some((host, port)) if host.ends_with(".ts.net") => Ok(Endpoint::Tls { host, port }),
            _ => Err(unrecognized()),
        }
    }

    /// Whether the server is reached over a network or a forward, not this machine's own pipe
    /// or socket.
    pub fn is_network(&self) -> bool {
        matches!(self, Endpoint::Tls { .. } | Endpoint::Loopback { .. })
    }

    /// How connections to this endpoint are kept up: a network one keeps trying to resume
    /// while the server still holds its client, a local one tries once.
    pub fn policy(&self) -> crate::LinkPolicy {
        match self.is_network() {
            true => crate::LinkPolicy {
                resume_patience: NETWORK_RESUME_PATIENCE,
                ..crate::LinkPolicy::LOCAL
            },
            false => crate::LinkPolicy::LOCAL,
        }
    }

    /// The address as text [`Endpoint::parse_host`] reads back.
    pub fn address(&self) -> String {
        match self {
            Endpoint::Pipe(name) => format!("npipe://{}", name.replace('\\', "/")),
            Endpoint::Unix(path) => format!("unix://{}", path.display()),
            Endpoint::Tls { host, port } => format!("https://{}", authority(host, *port)),
            Endpoint::Loopback { host, port } => format!("http://{}", authority(host, *port)),
        }
    }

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

    /// The address in what `rex server status` says when no server answers at it: the one
    /// after `connecting to Rex server`.
    pub fn from_refusal(refusal: &str) -> Option<Endpoint> {
        const BEFORE: &str = "connecting to Rex server ";
        refusal.lines().find_map(|line| {
            let rest = &line[line.find(BEFORE)? + BEFORE.len()..];
            // The address ends at the first `: ` (a pipe's and a socket's own colons are
            // followed by a slash).
            Endpoint::parse(rest.split(": ").next()?)
        })
    }

    /// Where the local server listens, or would if it ran: [`Endpoint::local`], and with no
    /// server running the address `rex` says it looked at. Starts no server.
    pub fn local_or_expected() -> Result<Endpoint, EndpointError> {
        match Endpoint::local() {
            Err(EndpointError::Status(text)) => {
                Endpoint::from_refusal(&text).ok_or(EndpointError::Status(text))
            }
            other => other,
        }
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

    async fn connect(&self) -> io::Result<Socket> {
        match self {
            Endpoint::Pipe(_) | Endpoint::Unix(_) => self.connect_local().await,
            Endpoint::Loopback { host, port } => {
                // Checked again here: nothing built by hand reaches another machine in plain.
                if !is_loopback(host) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{host} is not this machine's loopback"),
                    ));
                }
                let tcp = tokio::net::TcpStream::connect((host.as_str(), *port)).await?;
                let _ = tcp.set_nodelay(true);
                Ok(Box::new(tcp))
            }
            Endpoint::Tls { host, port } => {
                let name = rustls::pki_types::ServerName::try_from(host.clone())
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
                let config = crate::tls::client_config()?;
                let tcp = tokio::net::TcpStream::connect((host.as_str(), *port)).await?;
                let _ = tcp.set_nodelay(true);
                let tls = tokio_rustls::TlsConnector::from(config)
                    .connect(name, tcp)
                    .await?;
                Ok(Box::new(tls))
            }
        }
    }

    #[cfg(windows)]
    async fn connect_local(&self) -> io::Result<Socket> {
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
                result => return result.map(|pipe| Box::new(pipe) as Socket),
            }
        }
    }

    #[cfg(unix)]
    async fn connect_local(&self) -> io::Result<Socket> {
        match self {
            Endpoint::Unix(path) => Ok(Box::new(tokio::net::UnixStream::connect(path).await?)),
            _ => Err(unsupported(self)),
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
        // The server takes any host name over a local endpoint; over a network it is told
        // the name it was reached by.
        let name = match self {
            Endpoint::Tls { host, port } | Endpoint::Loopback { host, port } => {
                authority(host, *port)
            }
            Endpoint::Pipe(_) | Endpoint::Unix(_) => "localhost".to_owned(),
        };
        let mut request = format!("ws://{name}{path}").into_client_request()?;
        request.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static(subprotocol),
        );
        let (ws, _) = tokio_tungstenite::client_async(request, socket).await?;
        Ok(ws)
    }
}

/// `host:port` as a URL carries it, an IPv6 literal in brackets.
fn authority(host: &str, port: u16) -> String {
    match host.contains(':') {
        true => format!("[{host}]:{port}"),
        false => format!("{host}:{port}"),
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

    // A host's address: https anywhere, a bare tailnet name as https, plain http only for
    // this machine's loopback, and the local forms as before.
    #[test]
    fn parses_the_addresses_a_host_is_listed_with() {
        let tls = |host: &str, port| Endpoint::Tls {
            host: host.into(),
            port,
        };
        let cases = [
            ("https://host-a.example.com", tls("host-a.example.com", 443)),
            (
                "https://Host-A.example.com:8443/",
                tls("host-a.example.com", 8443),
            ),
            ("host-a.tail0000.ts.net", tls("host-a.tail0000.ts.net", 443)),
            ("https://[::1]:9000", tls("::1", 9000)),
            (
                "http://127.0.0.1:7000",
                Endpoint::Loopback {
                    host: "127.0.0.1".into(),
                    port: 7000,
                },
            ),
            (
                "http://localhost:7000",
                Endpoint::Loopback {
                    host: "localhost".into(),
                    port: 7000,
                },
            ),
            (
                "unix:///tmp/proj/rex.sock",
                Endpoint::Unix("/tmp/proj/rex.sock".into()),
            ),
        ];
        for (address, want) in cases {
            let got = Endpoint::parse_host(address);
            assert_eq!(got.as_ref(), Ok(&want), "{address}");
            // What it prints is read back as itself.
            assert_eq!(Endpoint::parse_host(&want.address()), Ok(want), "{address}");
        }
        assert_eq!(
            Endpoint::parse_host("http://host-a.example.com:7000"),
            Err(AddressError::PlainOffLoopback(
                "http://host-a.example.com:7000".into()
            ))
        );
        for bad in [
            "",
            "https://",
            "https://host-a.example.com:0",
            "https://host a",
            "https://host-a.example.com/path",
            "ssh://host-a",
            "host-a.example.com",
            "host-a",
            "127.0.0.1:7000",
        ] {
            assert!(
                matches!(
                    Endpoint::parse_host(bad),
                    Err(AddressError::Unrecognized(_))
                ),
                "{bad:?}"
            );
        }
    }

    // Only a network endpoint keeps trying to resume; the local policy is as it was.
    #[test]
    fn a_network_endpoint_keeps_trying_to_resume() {
        let local = Endpoint::Pipe(r"\\.\pipe\rex-proj".into());
        assert!(!local.is_network());
        assert_eq!(local.policy(), crate::LinkPolicy::LOCAL);
        let far = Endpoint::Tls {
            host: "host-a.example.com".into(),
            port: 443,
        };
        assert!(far.is_network());
        assert_eq!(far.policy().resume_patience, NETWORK_RESUME_PATIENCE);
        assert_eq!(far.policy().ping_every, crate::LinkPolicy::LOCAL.ping_every);
    }

    // A plain connection built by hand for another machine is refused before any socket.
    #[test]
    fn a_plain_connection_to_another_machine_is_refused() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let far = Endpoint::Loopback {
            host: "host-a.example.com".into(),
            port: 7000,
        };
        let err = rt.block_on(far.connect()).err().expect("refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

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

    // With no server running, rex still says where it looked: the app connects there once
    // one starts.
    #[test]
    fn reads_the_address_out_of_a_refusal() {
        let pipe = "Error: rex server is not running\nconnecting to Rex server \
                    npipe:////./pipe/rex-x: connecting to API control: failed to WebSocket \
                    dial: open \\\\.\\pipe\\rex-x: The system cannot find the file specified.";
        assert_eq!(
            Endpoint::from_refusal(pipe),
            Some(Endpoint::Pipe(r"\\.\pipe\rex-x".into()))
        );
        let socket =
            "connecting to Rex server unix:///run/user/1/rex.sock: dial unix: no such file";
        assert_eq!(
            Endpoint::from_refusal(socket),
            Some(Endpoint::Unix("/run/user/1/rex.sock".into()))
        );
        assert_eq!(
            Endpoint::from_refusal("Error: rex server is not running"),
            None
        );
        assert_eq!(
            Endpoint::from_refusal("connecting to Rex server https://example.com: refused"),
            None
        );
    }
}
