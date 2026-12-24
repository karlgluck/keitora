//! Reading a hook's stdin without ever hanging on it.

use std::io::Read;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// Read `reader` to EOF on a helper thread, keeping at most `cap` bytes, and return
/// what arrived within `timeout` (partial data on timeout or error). A terminal is not
/// read at all, so a hook run by hand cannot hang.
pub fn read_bounded<R: Read + Send + 'static>(
    reader: R,
    cap: u64,
    timeout: Duration,
    is_terminal: bool,
) -> Vec<u8> {
    if is_terminal {
        return Vec::new();
    }
    let buf = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&buf);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut r = reader.take(cap);
        let mut chunk = [0u8; 8192];
        loop {
            match r.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => match sink.lock() {
                    Ok(mut b) => b.extend_from_slice(&chunk[..n]),
                    Err(_) => break,
                },
            }
        }
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(timeout);
    let out = match buf.lock() {
        Ok(b) => b.clone(),
        Err(_) => Vec::new(),
    };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NeverEnds {
        first: Option<Vec<u8>>,
        _hold: mpsc::Sender<()>,
        block: mpsc::Receiver<()>,
    }

    impl Read for NeverEnds {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if let Some(b) = self.first.take() {
                buf[..b.len()].copy_from_slice(&b);
                return Ok(b.len());
            }
            // Blocks forever: the sender is held by this same reader.
            let _ = self.block.recv();
            Ok(0)
        }
    }

    #[test]
    fn read_bounded_caps_and_reads_to_eof() {
        let data = vec![b'x'; 10_000];
        let got = read_bounded(
            std::io::Cursor::new(data.clone()),
            100,
            Duration::from_secs(5),
            false,
        );
        assert_eq!(got.len(), 100);
        let got = read_bounded(
            std::io::Cursor::new(data),
            1 << 20,
            Duration::from_secs(5),
            false,
        );
        assert_eq!(got.len(), 10_000);
    }

    #[test]
    fn read_bounded_returns_partial_data_when_the_reader_never_finishes() {
        let (tx, rx) = mpsc::channel();
        let reader = NeverEnds {
            first: Some(br#"{"a":1}"#.to_vec()),
            _hold: tx,
            block: rx,
        };
        let got = read_bounded(reader, 1 << 20, Duration::from_millis(100), false);
        assert_eq!(got, br#"{"a":1}"#);
    }

    #[test]
    fn read_bounded_skips_a_terminal() {
        let got = read_bounded(
            std::io::Cursor::new(b"abc".to_vec()),
            10,
            Duration::from_secs(1),
            true,
        );
        assert!(got.is_empty());
    }
}
