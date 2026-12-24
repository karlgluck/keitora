//! When to fetch the screen again after a Snapshot that may be wrong.
//!
//! The server's rendering of a screen does not say where in the output it was made, so output
//! that arrives while it is fetched may be in it already and is drawn twice. A program that
//! draws relative to its cursor is then off for good. A rendering fetched while nothing is
//! printed has no such doubt, so one is fetched once the output pauses.

use std::time::Duration;

use tokio::time::Instant;

/// How long a pause in the output counts as quiet. A program writes one redraw in pieces
/// milliseconds apart; a tenth of a second is well past that, while someone looking at a wrong
/// screen hardly notices it.
const QUIET: Duration = Duration::from_millis(100);
/// How long to wait for quiet before fetching anyway: a busy program may still leave a gap as
/// long as the fetch takes.
const WAIT_MAX: Duration = Duration::from_secs(1);
/// How many fetches one doubtful Snapshot may lead to, and how long after it the last may
/// start.
///
/// Every fetch makes the server render the whole scrollback, holds input back meanwhile and
/// starts the pane over, so a program that never stops printing must not cause them forever.
/// The price is that its screen can stay wrong after the last one, until it redraws or the
/// next Snapshot. Three make that unlikely, since each only has to hit one gap. The time limit
/// matters when each fetch itself is slow.
const TRIES: u32 = 3;
const GIVE_UP: Duration = Duration::from_secs(5);

/// The fetches owed. Every method takes the time, so nothing here waits.
#[derive(Debug, Default)]
pub(crate) struct Reseed {
    round: Option<Round>,
}

/// What one doubtful Snapshot started.
#[derive(Debug)]
struct Round {
    tries_left: u32,
    give_up: Instant,
    /// Set while a fetch is wanted and not started.
    waiting: Option<Waiting>,
}

#[derive(Debug)]
struct Waiting {
    latest: Instant,
    quiet_at: Instant,
}

impl Reseed {
    /// The screen shown is in doubt: a fetch is wanted, unless this round has used up its own.
    pub(crate) fn want(&mut self, now: Instant) {
        let round = self.round.get_or_insert(Round {
            tries_left: TRIES,
            give_up: now + GIVE_UP,
            waiting: None,
        });
        if round.tries_left == 0 || now >= round.give_up {
            self.round = None;
            return;
        }
        round.waiting.get_or_insert(Waiting {
            latest: (now + WAIT_MAX).min(round.give_up),
            quiet_at: now + QUIET,
        });
    }

    /// The program printed something.
    pub(crate) fn output(&mut self, now: Instant) {
        if let Some(waiting) = self.round.as_mut().and_then(|r| r.waiting.as_mut()) {
            waiting.quiet_at = now + QUIET;
        }
    }

    /// When to start the fetch that is wanted, if one is.
    pub(crate) fn due(&self) -> Option<Instant> {
        let waiting = self.round.as_ref()?.waiting.as_ref()?;
        Some(waiting.quiet_at.min(waiting.latest))
    }

    /// The fetch that was wanted starts now.
    pub(crate) fn started(&mut self) {
        if let Some(round) = &mut self.round {
            round.waiting = None;
            round.tries_left = round.tries_left.saturating_sub(1);
        }
    }

    /// Nothing is in doubt any more, or a fetch asked for by someone else makes up for it.
    pub(crate) fn settled(&mut self) {
        self.round = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: Duration = Duration::from_millis(10);

    /// Runs a program that prints every `STEP` until `quiet_after` (forever if `None`), with
    /// every fetch taking `fetch` and in doubt if the program printed during it. Returns when
    /// each fetch started, counted from the doubtful Snapshot.
    fn fetches(quiet_after: Option<Duration>, fetch: Duration) -> Vec<Duration> {
        let start = Instant::now();
        let mut now = start;
        let mut reseed = Reseed::default();
        let prints = |now: Instant| quiet_after.is_none_or(|q| now - start < q);
        let mut started = Vec::new();
        reseed.want(now);
        while now - start < Duration::from_secs(60) {
            if reseed.due().is_some_and(|due| due <= now) {
                reseed.started();
                started.push(now - start);
                let doubtful = prints(now);
                now += fetch;
                if doubtful {
                    reseed.want(now);
                } else {
                    reseed.settled();
                }
            }
            now += STEP;
            if prints(now) {
                reseed.output(now);
            }
        }
        started
    }

    #[test]
    fn a_pause_gets_one_fetch() {
        assert_eq!(fetches(Some(Duration::ZERO), STEP), [QUIET]);
        let busy = Duration::from_millis(500);
        assert_eq!(fetches(Some(busy), STEP), [busy - STEP + QUIET]);
    }

    // Without a pause the fetches come anyway, and stop.
    #[test]
    fn endless_output_gets_a_bounded_number() {
        let started = fetches(None, STEP);
        assert_eq!(started.len(), TRIES as usize);
        assert_eq!(started[0], WAIT_MAX);
        // Slow fetches run into the time limit first.
        let slow = fetches(None, Duration::from_secs(3));
        assert_eq!(slow.len(), 2);
        assert!(slow.iter().all(|at| *at <= GIVE_UP + STEP));
    }

    // A doubt after a finished round starts a new one, and one while a fetch is already
    // wanted does not put it off.
    #[test]
    fn rounds_do_not_share_their_tries() {
        let now = Instant::now();
        let mut reseed = Reseed::default();
        assert_eq!(reseed.due(), None);
        for _ in 0..2 * TRIES {
            reseed.want(now);
            reseed.want(now + STEP);
            assert_eq!(reseed.due(), Some(now + QUIET));
            reseed.started();
            assert_eq!(reseed.due(), None);
            reseed.output(now + STEP);
            assert_eq!(reseed.due(), None, "nothing wanted");
            reseed.settled();
        }
    }
}
