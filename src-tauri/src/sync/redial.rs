//! Keeping sessions with a note's peers: who to dial again, and when.
//!
//! A dial can fail (the peer is offline, or not yet discoverable - measured:
//! dialling a sidecar seconds after it starts fails with "No addressing
//! information available" about half the time), and a live session can drop.
//! Either way nobody redialled, so the notes stopped syncing until someone
//! pasted the share code again. This decides when to try again, backing off so
//! a peer that is away for the weekend is not hammered.
//!
//! Pure: the caller supplies the clock and does the dialling.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::platform::transport::PeerId;

/// The first retry waits this long; each failure doubles it, up to [`MAX_DELAY`].
pub const FIRST_DELAY: Duration = Duration::from_secs(1);
pub const MAX_DELAY: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
pub struct Redial {
    connected: HashSet<PeerId>,
    /// For each peer we are trying to reach: when to try next, and how long
    /// to wait after that.
    pending: HashMap<PeerId, (Instant, Duration)>,
}

impl Redial {
    pub fn connected(&mut self, peer: &PeerId) {
        self.connected.insert(peer.clone());
        self.pending.remove(peer);
    }

    /// A session ended. The peer is tried again straight away, with a fresh
    /// backoff: it was reachable a moment ago.
    pub fn disconnected(&mut self, peer: &PeerId) {
        self.connected.remove(peer);
        self.pending.remove(peer);
    }

    /// The peers to dial now, out of `wanted` (everyone we share a note
    /// with). Each one returned is scheduled for its next try.
    pub fn due(&mut self, wanted: &[PeerId], now: Instant) -> Vec<PeerId> {
        self.pending.retain(|peer, _| wanted.contains(peer));

        let mut due = Vec::new();
        for peer in wanted.iter().filter(|p| !self.connected.contains(*p)) {
            let wait = match self.pending.get(peer) {
                None => FIRST_DELAY,
                Some(&(at, wait)) if now >= at => wait,
                Some(_) => continue,
            };
            self.pending.insert(peer.clone(), (now + wait, (wait * 2).min(MAX_DELAY)));
            due.push(peer.clone());
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(name: &str) -> PeerId {
        PeerId(name.into())
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_peer_with_no_session_is_dialled_straight_away() {
        let mut redial = Redial::default();
        let now = Instant::now();

        assert_eq!(redial.due(&[peer("B")], now), [peer("B")]);
    }

    #[test]
    fn a_connected_peer_is_left_alone() {
        let mut redial = Redial::default();
        redial.connected(&peer("B"));

        assert!(redial.due(&[peer("B")], Instant::now()).is_empty());
    }

    #[test]
    fn nobody_is_dialled_twice_before_the_delay_is_up() {
        let mut redial = Redial::default();
        let t0 = Instant::now();
        redial.due(&[peer("B")], t0);

        assert!(redial.due(&[peer("B")], t0 + FIRST_DELAY / 2).is_empty());
        assert_eq!(redial.due(&[peer("B")], t0 + FIRST_DELAY), [peer("B")]);
    }

    #[test]
    fn each_failed_try_doubles_the_wait() {
        let mut redial = Redial::default();
        let t0 = Instant::now();
        redial.due(&[peer("B")], t0); // try 1; next after 1s
        redial.due(&[peer("B")], t0 + secs(1)); // try 2; next after 2s more

        assert!(redial.due(&[peer("B")], t0 + secs(2)).is_empty());
        assert_eq!(redial.due(&[peer("B")], t0 + secs(3)), [peer("B")]);
    }

    #[test]
    fn the_wait_stops_growing_at_the_maximum() {
        let mut redial = Redial::default();
        let mut now = Instant::now();
        for _ in 0..20 {
            now += MAX_DELAY;
            redial.due(&[peer("B")], now);
        }

        assert_eq!(redial.due(&[peer("B")], now + MAX_DELAY), [peer("B")]);
    }

    #[test]
    fn a_dropped_session_is_dialled_again_straight_away() {
        let mut redial = Redial::default();
        let t0 = Instant::now();
        redial.due(&[peer("B")], t0);
        redial.connected(&peer("B"));

        redial.disconnected(&peer("B"));

        assert_eq!(redial.due(&[peer("B")], t0), [peer("B")]);
    }

    #[test]
    fn a_session_resets_the_backoff() {
        let mut redial = Redial::default();
        let mut now = Instant::now();
        for _ in 0..5 {
            now += MAX_DELAY;
            redial.due(&[peer("B")], now);
        }
        redial.connected(&peer("B"));
        redial.disconnected(&peer("B"));
        redial.due(&[peer("B")], now);

        assert_eq!(redial.due(&[peer("B")], now + FIRST_DELAY), [peer("B")]);
    }

    #[test]
    fn peers_are_handled_independently() {
        let mut redial = Redial::default();
        redial.connected(&peer("B"));

        assert_eq!(redial.due(&[peer("B"), peer("C")], Instant::now()), [peer("C")]);
    }

    #[test]
    fn a_peer_no_longer_wanted_is_dropped() {
        let mut redial = Redial::default();
        let t0 = Instant::now();
        redial.due(&[peer("B")], t0);

        assert!(redial.due(&[], t0 + MAX_DELAY).is_empty());
        // Wanted again later: a fresh start.
        assert_eq!(redial.due(&[peer("B")], t0 + MAX_DELAY), [peer("B")]);
    }
}
