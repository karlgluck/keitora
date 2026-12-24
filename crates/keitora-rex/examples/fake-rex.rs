//! `fake-rex`: the test rex server (`keitora_rex::fake::FakeRex`) as a process of its own, for
//! a run that needs a rex server beside it on a machine with none, such as a harness run on a
//! Test home. A dev tool, never bundled.
//!
//! ```text
//! cargo run -p keitora-rex --features test-support --example fake-rex -- [--endpoint ADDRESS] [--stay]
//!     [--tls PORT --cert-out FILE] [--host LABEL=ADDRESS]... [--command NAME=PATH]...
//!     [--missing-folder PATH]... [--again-file FILE]
//! ```
//!
//! `--tls PORT` listens on this machine's loopback over TLS instead (`https://localhost:PORT`,
//! `0` for a free port), standing for a server on another machine; `--cert-out` writes its
//! certificate (DER) for the client to trust. `--host` adds a host to what `hosts.list`
//! gives. `--command` makes the bare word `NAME`, typed at a terminal's shell, run `PATH`.
//! `--again-file FILE` has the server stop and start again on its saved sessions each time
//! `FILE` appears, as a real server that was restarted does; the file is removed when it has.
//!
//! It listens on `ADDRESS` (as `rex server status` prints one: `npipe:////./pipe/<name>` or
//! `unix://<path>`), else on an endpoint named after its own process, and refuses an address
//! something already listens on. Its first line of output is `endpoint: <address>`, the line
//! `rex server status` prints, which is what `KEITORA_REX_ENDPOINT` takes. It serves until its
//! standard input ends or says `stop`; with `--stay`, until it is killed. Either way the
//! programs its terminals started end with it.

use std::io::{BufRead as _, Write as _};
use std::process::ExitCode;

use keitora_rex::fake::FakeRex;
use keitora_rex::Endpoint;

fn own_endpoint() -> Endpoint {
    let name = format!("keitora-fake-rex-{}", std::process::id());
    if cfg!(windows) {
        Endpoint::Pipe(format!(r"\\.\pipe\{name}"))
    } else {
        Endpoint::Unix(std::env::temp_dir().join(format!("{name}.sock")))
    }
}

fn main() -> ExitCode {
    let mut endpoint = None;
    let mut stay = false;
    let mut tls: Option<u16> = None;
    let mut cert_out: Option<String> = None;
    let mut hosts = Vec::new();
    let mut commands = Vec::new();
    let mut missing = Vec::new();
    let mut again: Option<String> = None;
    let usage = || {
        eprintln!(
            "usage: fake-rex [--endpoint ADDRESS] [--stay] [--tls PORT --cert-out FILE] \
             [--host LABEL=ADDRESS]... [--command NAME=PATH]... [--missing-folder PATH]... \
             [--again-file FILE]"
        );
        ExitCode::from(2)
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--stay" {
            stay = true;
            continue;
        }
        let Some(value) = args.next() else {
            return usage();
        };
        match arg.as_str() {
            "--endpoint" => {
                let Some(parsed) = Endpoint::parse(&value) else {
                    eprintln!("fake-rex: {value} is no local address");
                    return ExitCode::from(2);
                };
                endpoint = Some(parsed);
            }
            "--tls" => match value.parse() {
                Ok(port) => tls = Some(port),
                Err(_) => return usage(),
            },
            "--cert-out" => cert_out = Some(value),
            "--missing-folder" => missing.push(value),
            "--again-file" => again = Some(value),
            "--host" | "--command" => {
                let Some((name, to)) = value.split_once('=') else {
                    return usage();
                };
                let pair = (name.to_owned(), to.to_owned());
                if arg == "--host" {
                    hosts.push(pair);
                } else {
                    commands.push(pair);
                }
            }
            _ => return usage(),
        }
    }
    let started = match tls {
        Some(port) => FakeRex::start_tls(port),
        None => FakeRex::start_at(endpoint.unwrap_or_else(own_endpoint)),
    };
    let server = match started {
        Ok(server) => server,
        Err(e) => {
            eprintln!("fake-rex: cannot listen: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(file) = cert_out {
        let cert = keitora_rex::fake::certificates().pop().unwrap_or_default();
        if let Err(e) = std::fs::write(&file, cert) {
            eprintln!("fake-rex: cannot write {file}: {e}");
            return ExitCode::FAILURE;
        }
    }
    if !hosts.is_empty() {
        server.set_hosts(
            hosts
                .iter()
                .enumerate()
                .map(|(i, (label, address))| {
                    serde_json::json!({
                        "id": format!("host-{i}"),
                        "label": label,
                        "endpoints": [address],
                    })
                })
                .collect(),
        );
    }
    for (name, path) in &commands {
        server.set_command(name, path, &[], &[]);
    }
    for folder in &missing {
        server.set_missing_folder(folder);
    }
    let mut out = std::io::stdout();
    // Whoever started this may have stopped reading: the line is all it was owed.
    let _ = writeln!(out, "endpoint: {}", server.address()).and_then(|()| out.flush());
    let again_due = |file: &str| {
        let due = std::path::Path::new(file).exists();
        if due {
            server.start_again();
            let _ = std::fs::remove_file(file);
        }
        due
    };
    if stay {
        loop {
            match &again {
                Some(file) => {
                    again_due(file);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                None => std::thread::park(),
            }
        }
    }
    for line in std::io::stdin().lock().lines() {
        match line {
            Ok(line) if line.trim() != "stop" => {}
            _ => break,
        }
    }
    drop(server);
    ExitCode::SUCCESS
}
