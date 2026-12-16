//! IBus ↔ evdev expansion ownership: which of the two processes may match.
//!
//! IBus is the grantor and the default owner. The evdev daemon matches only
//! while it holds a lease IBus offered for one exact window, one configuration
//! and one login session, ending at an absolute `CLOCK_MONOTONIC` deadline.
//! When anything is missing, late or mismatched, neither side matches.
//!
//! This module holds the two state machines ([`Grantor`] for IBus, [`Holder`]
//! for the daemon) and their messages. They do no I/O: the clock, the peer's
//! identity, focus and output state are passed in. `ownership_model` explores
//! the same protocol exhaustively; keep the two in step.
//!
//! Nothing uses this yet. The handoff stays off until the session identity is
//! measured on every launch path and integration tests pass.

mod grantor;
mod holder;
mod message;
#[cfg(test)]
mod simulation;

pub use grantor::{BlockedReason, Grantor, GrantorState, OfferContext, SurroundingTextEvidence};
pub use holder::{Holder, HolderContext, NameCheck, Peer};
pub use message::{
    Challenge, FocusTarget, LeaseTerms, MessageError, Refusal, Reply, Request, SessionId,
    PROTOCOL_VERSION,
};

/// A point on the host's `CLOCK_MONOTONIC`, in nanoseconds.
pub type MonotonicNs = u64;

const MS: MonotonicNs = 1_000_000;
/// Lease length from an offer or renewal.
pub const TTL: MonotonicNs = 1500 * MS;
/// The daemon stops matching and starts no output step this long before the
/// deadline.
pub const GUARD: MonotonicNs = 150 * MS;
/// How often IBus renews a lease and repeats unanswered requests.
pub const RENEW: MonotonicNs = 500 * MS;
/// The daemon refuses a deadline further ahead than this.
pub const MAX_AHEAD: MonotonicNs = 2000 * MS;
/// Silence after which a daemon that has not exited counts as unresponsive.
pub const UNRESPONSIVE_AFTER: MonotonicNs = 5000 * MS;

/// Whether a lease ending at `deadline` still allows work at `now`.
fn inside(now: MonotonicNs, deadline: MonotonicNs) -> bool {
    now.saturating_add(GUARD) < deadline
}

/// A process, unambiguous within a boot: a pid can be reused, the pair with
/// its start time cannot. Identities are not ordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// Field 22 of `/proc/<pid>/stat`.
    pub start_time: u64,
}
