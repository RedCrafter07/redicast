//! Single-connection approval, decided by the user. Fails closed: only an
//! explicit accept inside the deadline reaches `Active`, and every other path
//! ends in `Idle` (AGENTS.md: connection approval fails closed).
//!
//! The state machine reads no clock. Callers pass `now`, so the tests use
//! fixed instants and never sleep.

use std::time::{Duration, Instant};

use crate::connection::ConnectionId;

/// Answer to an incoming connection request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Ask the user. The request is now pending.
    Prompt,
    /// Refuse at once: another connection is pending or active, or the
    /// deadline cannot be represented.
    Reject,
}

/// The user's decision for a pending request, or a timeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Accept,
    Deny,
}

/// What the caller must do after [`Approval::resolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Complete the deferral and allow media for this connection.
    Accept,
    /// Disconnect this connection.
    Reject,
    /// Not the pending connection. Nothing changed.
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Pending { id: ConnectionId, deadline: Instant },
    Active { id: ConnectionId },
}

/// Tracks the one connection that may be prompted for or streaming.
#[derive(Debug)]
pub struct Approval {
    state: State,
    timeout: Duration,
}

impl Approval {
    /// How long the user has to answer a prompt (PLAN.md Phase 1 design).
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

    pub fn new(timeout: Duration) -> Self {
        Self {
            state: State::Idle,
            timeout,
        }
    }

    /// Asks for a new connection. Only one connection is allowed at a time,
    /// so any request while another is pending or active is rejected,
    /// including a repeat of the same id.
    pub fn request(&mut self, id: ConnectionId, now: Instant) -> Verdict {
        if self.state != State::Idle {
            return Verdict::Reject;
        }
        // An unrepresentable deadline could never expire, so refuse rather
        // than prompt with no timeout.
        let Some(deadline) = now.checked_add(self.timeout) else {
            return Verdict::Reject;
        };
        self.state = State::Pending { id, deadline };
        Verdict::Prompt
    }

    /// Applies the user's choice for `id`. A late accept is rejected: the
    /// user may have answered after the timeout, and that answer must not
    /// count.
    pub fn resolve(&mut self, id: ConnectionId, choice: Choice, now: Instant) -> Resolution {
        let State::Pending {
            id: pending,
            deadline,
        } = self.state
        else {
            return Resolution::Ignore;
        };
        if pending != id {
            return Resolution::Ignore;
        }
        match choice {
            Choice::Accept if now < deadline => {
                self.state = State::Active { id };
                Resolution::Accept
            }
            Choice::Accept | Choice::Deny => {
                self.state = State::Idle;
                Resolution::Reject
            }
        }
    }

    /// Times out a pending request. The deadline instant itself counts as
    /// expired. Returns the id so the caller can disconnect it.
    pub fn expire(&mut self, now: Instant) -> Option<ConnectionId> {
        match self.state {
            State::Pending { id, deadline } if now >= deadline => {
                self.state = State::Idle;
                Some(id)
            }
            _ => None,
        }
    }

    /// True only for the active connection. Media for any other id must be
    /// disconnected by the caller.
    pub fn media_allowed(&self, id: ConnectionId) -> bool {
        matches!(self.state, State::Active { id: active } if active == id)
    }

    /// The remote side went away. Frees the slot if it held this id.
    pub fn disconnected(&mut self, id: ConnectionId) {
        match self.state {
            State::Pending { id: held, .. } | State::Active { id: held } if held == id => {
                self.state = State::Idle;
            }
            _ => {}
        }
    }

    /// Back to `Idle`, for shutdown.
    pub fn reset(&mut self) {
        self.state = State::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: ConnectionId = ConnectionId(1);
    const B: ConnectionId = ConnectionId(2);

    fn approval() -> Approval {
        Approval::new(Approval::DEFAULT_TIMEOUT)
    }

    fn after(base: Instant, secs: u64) -> Instant {
        base + Duration::from_secs(secs)
    }

    #[test]
    fn default_timeout_is_30_seconds() {
        assert_eq!(Approval::DEFAULT_TIMEOUT, Duration::from_secs(30));
    }

    #[test]
    fn happy_path_accept_then_media_then_disconnect() {
        let base = Instant::now();
        let mut ap = approval();
        assert_eq!(ap.request(A, base), Verdict::Prompt);
        assert!(!ap.media_allowed(A), "media must wait for the user");
        assert_eq!(
            ap.resolve(A, Choice::Accept, after(base, 1)),
            Resolution::Accept
        );
        assert!(ap.media_allowed(A));
        // An active connection does not time out.
        assert_eq!(ap.expire(after(base, 3600)), None);
        assert!(ap.media_allowed(A));
        ap.disconnected(A);
        assert!(!ap.media_allowed(A));
        assert_eq!(ap.request(B, after(base, 3601)), Verdict::Prompt);
    }

    #[test]
    fn deny_rejects_and_frees_the_slot() {
        let base = Instant::now();
        let mut ap = approval();
        assert_eq!(ap.request(A, base), Verdict::Prompt);
        assert_eq!(
            ap.resolve(A, Choice::Deny, after(base, 1)),
            Resolution::Reject
        );
        assert!(!ap.media_allowed(A));
        assert_eq!(ap.request(B, after(base, 2)), Verdict::Prompt);
    }

    #[test]
    fn timeout_expires_only_at_or_after_the_deadline() {
        let base = Instant::now();
        let deadline = after(base, 30);
        let mut ap = approval();
        assert_eq!(ap.request(A, base), Verdict::Prompt);

        let just_before = deadline - Duration::from_nanos(1);
        assert_eq!(ap.expire(just_before), None, "still pending one ns early");
        assert_eq!(
            ap.expire(deadline),
            Some(A),
            "the deadline instant itself expires"
        );

        // Expired means Idle: a late answer is ignored and a new request is allowed.
        assert_eq!(ap.resolve(A, Choice::Accept, deadline), Resolution::Ignore);
        assert!(!ap.media_allowed(A));
        assert_eq!(ap.request(B, deadline), Verdict::Prompt);
    }

    #[test]
    fn accept_one_nanosecond_before_deadline_is_honoured() {
        let base = Instant::now();
        let deadline = after(base, 30);
        let mut ap = approval();
        ap.request(A, base);
        let just_before = deadline - Duration::from_nanos(1);
        assert_eq!(
            ap.resolve(A, Choice::Accept, just_before),
            Resolution::Accept
        );
        assert!(ap.media_allowed(A));
    }

    #[test]
    fn late_accept_at_deadline_is_rejected_and_returns_to_idle() {
        let base = Instant::now();
        let deadline = after(base, 30);
        let mut ap = approval();
        ap.request(A, base);
        assert_eq!(ap.resolve(A, Choice::Accept, deadline), Resolution::Reject);
        assert!(!ap.media_allowed(A), "a late accept must never open media");
        // Back in Idle: the slot is free and A is no longer pending.
        assert_eq!(ap.resolve(A, Choice::Accept, base), Resolution::Ignore);
        assert_eq!(ap.request(B, deadline), Verdict::Prompt);
    }

    #[test]
    fn late_accept_after_deadline_is_rejected() {
        let base = Instant::now();
        let mut ap = approval();
        ap.request(A, base);
        let late = after(base, 45);
        assert_eq!(ap.resolve(A, Choice::Accept, late), Resolution::Reject);
        assert!(!ap.media_allowed(A));
    }

    #[test]
    fn second_request_while_pending_is_rejected() {
        let base = Instant::now();
        let mut ap = approval();
        assert_eq!(ap.request(A, base), Verdict::Prompt);
        assert_eq!(ap.request(B, base), Verdict::Reject);
        // The first request is still the one being prompted.
        assert_eq!(ap.resolve(A, Choice::Accept, base), Resolution::Accept);
    }

    #[test]
    fn second_request_while_active_is_rejected() {
        let base = Instant::now();
        let mut ap = approval();
        ap.request(A, base);
        ap.resolve(A, Choice::Accept, base);
        assert_eq!(ap.request(B, base), Verdict::Reject);
        assert!(
            ap.media_allowed(A),
            "the active connection is not disturbed"
        );
        assert!(!ap.media_allowed(B));
    }

    #[test]
    fn duplicate_id_is_rejected_while_pending_and_while_active() {
        let base = Instant::now();
        let mut ap = approval();
        assert_eq!(ap.request(A, base), Verdict::Prompt);
        assert_eq!(
            ap.request(A, base),
            Verdict::Reject,
            "duplicate while pending"
        );
        ap.resolve(A, Choice::Accept, base);
        assert_eq!(
            ap.request(A, base),
            Verdict::Reject,
            "duplicate while active"
        );
        assert!(ap.media_allowed(A));
    }

    #[test]
    fn resolve_with_wrong_id_is_ignored_and_pending_stays() {
        let base = Instant::now();
        let mut ap = approval();
        ap.request(A, base);
        assert_eq!(ap.resolve(B, Choice::Accept, base), Resolution::Ignore);
        assert_eq!(ap.resolve(B, Choice::Deny, base), Resolution::Ignore);
        assert!(!ap.media_allowed(B));
        assert_eq!(ap.resolve(A, Choice::Accept, base), Resolution::Accept);
    }

    #[test]
    fn resolve_when_idle_or_active_is_ignored() {
        let base = Instant::now();
        let mut ap = approval();
        assert_eq!(ap.resolve(A, Choice::Accept, base), Resolution::Ignore);
        ap.request(A, base);
        ap.resolve(A, Choice::Accept, base);
        assert_eq!(ap.resolve(A, Choice::Deny, base), Resolution::Ignore);
        assert_eq!(ap.resolve(B, Choice::Accept, base), Resolution::Ignore);
        assert!(
            ap.media_allowed(A),
            "Deny on an active connection must not drop it"
        );
    }

    #[test]
    fn media_allowed_only_for_the_active_id() {
        let base = Instant::now();
        let mut ap = approval();
        assert!(!ap.media_allowed(A), "Idle");
        ap.request(A, base);
        assert!(!ap.media_allowed(A), "Pending");
        ap.resolve(A, Choice::Accept, base);
        assert!(ap.media_allowed(A), "Active, same id");
        assert!(!ap.media_allowed(B), "Active, other id");
    }

    #[test]
    fn expire_does_nothing_when_idle_or_active() {
        let base = Instant::now();
        let mut ap = approval();
        assert_eq!(ap.expire(after(base, 3600)), None, "Idle");
        ap.request(A, base);
        ap.resolve(A, Choice::Accept, base);
        assert_eq!(ap.expire(after(base, 3600)), None, "Active");
        assert!(ap.media_allowed(A));
    }

    #[test]
    fn disconnected_frees_the_slot_when_pending_or_active() {
        let base = Instant::now();
        let mut ap = approval();
        ap.request(A, base);
        ap.disconnected(A);
        assert_eq!(ap.request(B, base), Verdict::Prompt, "pending slot freed");

        let mut ap = approval();
        ap.request(A, base);
        ap.resolve(A, Choice::Accept, base);
        ap.disconnected(A);
        assert!(!ap.media_allowed(A));
        assert_eq!(ap.request(B, base), Verdict::Prompt, "active slot freed");
    }

    #[test]
    fn disconnected_with_other_id_is_ignored() {
        let base = Instant::now();
        let mut ap = approval();
        ap.request(A, base);
        ap.disconnected(B);
        assert_eq!(ap.resolve(A, Choice::Accept, base), Resolution::Accept);
        ap.disconnected(B);
        assert!(
            ap.media_allowed(A),
            "an unrelated disconnect must not drop the active one"
        );
    }

    #[test]
    fn reset_returns_to_idle_from_pending_and_active() {
        let base = Instant::now();
        let mut ap = approval();
        ap.request(A, base);
        ap.reset();
        assert_eq!(ap.resolve(A, Choice::Accept, base), Resolution::Ignore);
        assert_eq!(ap.request(B, base), Verdict::Prompt);

        ap.resolve(B, Choice::Accept, base);
        ap.reset();
        assert!(!ap.media_allowed(B));
        assert_eq!(ap.request(A, base), Verdict::Prompt);
    }

    #[test]
    fn unrepresentable_timeout_rejects_instead_of_prompting_forever() {
        let mut ap = Approval::new(Duration::MAX);
        assert_eq!(ap.request(A, Instant::now()), Verdict::Reject);
        assert_eq!(ap.request(A, Instant::now()), Verdict::Reject);
    }
}
