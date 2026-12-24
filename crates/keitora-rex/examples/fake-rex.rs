//! `fake-rex`: the test rex server (`keitora_rex::fake::FakeRex`) as a process of its own, for
//! a run that needs a rex server beside it on a machine with none, such as a harness run on a
//! Test home. A dev tool, never bundled.
//!
//! ```text
//! cargo run -p keitora-rex --features test-support --example fake-rex -- [--endpoint ADDRESS] [--stay]
//! ```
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
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let address = match arg.as_str() {
            "--stay" => {
                stay = true;
                continue;
            }
            "--endpoint" => args.next(),
            _ => None,
        };
        let Some(address) = address else {
            eprintln!("usage: fake-rex [--endpoint ADDRESS] [--stay]");
            return ExitCode::from(2);
        };
        let Some(parsed) = Endpoint::parse(&address) else {
            eprintln!("fake-rex: {address} is no local address");
            return ExitCode::from(2);
        };
        endpoint = Some(parsed);
    }
    let server = match FakeRex::start_at(endpoint.unwrap_or_else(own_endpoint)) {
        Ok(server) => server,
        Err(e) => {
            eprintln!("fake-rex: cannot listen: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut out = std::io::stdout();
    // Whoever started this may have stopped reading: the line is all it was owed.
    let _ = writeln!(out, "endpoint: {}", server.address()).and_then(|()| out.flush());
    if stay {
        loop {
            std::thread::park();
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
