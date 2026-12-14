//! When the sink asks the source for an IDR frame (`wfd_idr_request`, M13). The
//! rules are ours. `Connection::request_idr` adds its own one-per-second limit
//! and refuses outside Playing, so this only decides whether to ask at all.
//! Time is passed in, so the rules are tested without a clock.

use std::time::{Duration, Instant};

/// Shortest gap between two requests, and between two loss checks.
const INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
pub struct IdrPolicy {
    last_request: Option<Instant>,
    /// When the packet-loss counter was last sampled, and its value then.
    loss_sample: Option<(Instant, u64)>,
    /// Loss grew at the last check and no request has gone out since.
    loss_pending: bool,
    /// Frames rendered when a Reconfigure arrived. Set until the count moves.
    waiting_since: Option<u64>,
}

impl IdrPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    /// A Reconfigure arrived: the new stream needs a keyframe, so keep asking
    /// until the rendered frame count moves away from `frames`.
    pub fn on_reconfigure(&mut self, frames: u64) {
        self.waiting_since = Some(frames);
    }

    /// True when an IDR request should be sent now. Asks only while Playing:
    /// before the first frame, after a Reconfigure until frames move, and when
    /// packet loss grew at the last check. At most one request per second.
    pub fn decide(&mut self, now: Instant, playing: bool, frames: u64, lost: u64) -> bool {
        if !playing {
            return false;
        }
        if self.waiting_since.is_some_and(|base| base != frames) {
            self.waiting_since = None;
        }
        self.check_loss(now, lost);
        let wanted = frames == 0 || self.waiting_since.is_some() || self.loss_pending;
        let throttled = self
            .last_request
            .is_some_and(|last| now.saturating_duration_since(last) < INTERVAL);
        if !wanted || throttled {
            return false;
        }
        self.last_request = Some(now);
        self.loss_pending = false;
        true
    }

    /// Compares the loss counter with the last sample, at most once a second.
    fn check_loss(&mut self, now: Instant, lost: u64) {
        match self.loss_sample {
            None => self.loss_sample = Some((now, lost)),
            Some((at, before)) if now.saturating_duration_since(at) >= INTERVAL => {
                if lost > before {
                    self.loss_pending = true;
                }
                self.loss_sample = Some((now, lost));
            }
            Some(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_asks_outside_playing() {
        let base = Instant::now();
        let mut policy = IdrPolicy::new();
        assert!(!policy.decide(base, false, 0, 0));
        policy.on_reconfigure(0);
        assert!(!policy.decide(base + Duration::from_secs(2), false, 0, 0));
    }

    #[test]
    fn asks_at_most_once_a_second_until_the_first_frame() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut policy = IdrPolicy::new();
        assert!(policy.decide(at(0), true, 0, 0));
        assert!(!policy.decide(at(500), true, 0, 0));
        assert!(!policy.decide(at(999), true, 0, 0));
        assert!(policy.decide(at(1_000), true, 0, 0));
        assert!(!policy.decide(at(1_500), true, 0, 0));
    }

    #[test]
    fn stops_asking_once_frames_render() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut policy = IdrPolicy::new();
        assert!(policy.decide(at(0), true, 0, 0));
        assert!(!policy.decide(at(5_000), true, 3, 0));
        assert!(!policy.decide(at(9_000), true, 90, 0));
    }

    #[test]
    fn asks_when_loss_grew_at_the_last_check() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut policy = IdrPolicy::new();
        // The first sample only sets the baseline.
        assert!(!policy.decide(at(0), true, 5, 0));
        assert!(!policy.decide(at(500), true, 5, 2), "not a check yet");
        assert!(policy.decide(at(1_000), true, 5, 2), "loss grew since 0 ms");
        // No growth since the last sample: nothing to ask for.
        assert!(!policy.decide(at(2_000), true, 5, 2));
    }

    #[test]
    fn pending_loss_waits_for_the_throttle_then_asks() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut policy = IdrPolicy::new();
        assert!(!policy.decide(at(0), true, 5, 0));
        assert!(!policy.decide(at(1_000), true, 5, 0));
        // A request goes out for another reason at 1.2 s.
        assert!(policy.decide(at(1_200), true, 0, 0));
        // Loss grows at 2 s, but the last request was 0.8 s ago.
        assert!(!policy.decide(at(2_000), true, 5, 4));
        assert!(policy.decide(at(2_200), true, 5, 4), "still pending at 1 s");
    }

    #[test]
    fn reconfigure_asks_until_the_frame_count_moves() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut policy = IdrPolicy::new();
        policy.on_reconfigure(7);
        assert!(policy.decide(at(0), true, 7, 0));
        assert!(!policy.decide(at(500), true, 7, 0));
        assert!(policy.decide(at(1_000), true, 7, 0));
        // A new frame arrives: the wait ends.
        assert!(!policy.decide(at(3_000), true, 8, 0));
    }

    #[test]
    fn reconfigure_wait_ends_when_a_rebuilt_count_restarts() {
        // A rebuilt pipeline counts from zero, so a count that differs from the
        // one at Reconfigure ends the wait. Frames at zero still ask on their own.
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut policy = IdrPolicy::new();
        policy.on_reconfigure(7);
        assert!(policy.decide(at(0), true, 0, 0));
        assert!(!policy.decide(at(3_000), true, 1, 0));
    }
}
