//! IBus's side: own by default, offer a lease, take ownership back only with
//! proof that the daemon can no longer write.

use super::{
    inside, Challenge, FocusTarget, LeaseTerms, MonotonicNs, Reply, Request, SessionId, RENEW, TTL,
    UNRESPONSIVE_AFTER,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantorState {
    /// Another engine holds the session's grantor name.
    Passive,
    /// Holds the name, but an earlier engine's lease may still be running.
    Quarantine,
    /// IBus matches. Every other state matches nothing.
    Owner,
    Offering,
    Yielded,
    Revoking,
}

/// What IBus has seen of the focused field's surrounding text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurroundingTextEvidence {
    Unknown,
    Available,
    /// The field was given the chance and provided none, or not enough.
    Insufficient,
}

/// The focused context an offer would be for.
#[derive(Clone, Debug)]
pub struct OfferContext {
    /// Only if IBus's tracker names the window exactly.
    pub focus: FocusTarget,
    pub config: String,
    /// The app is one of the user's explicitly selected terminals.
    pub in_scope: bool,
    pub surrounding_text: SurroundingTextEvidence,
    /// No commit, asynchronous expansion, command or form is open.
    pub idle: bool,
}

/// Why IBus is waiting, matching nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockedReason {
    /// The daemon answers, but its output worker has not returned.
    WaitingForRelease,
    /// The daemon is alive and has not answered for a while.
    BackendUnresponsive,
    /// The daemon could not check the grantor name.
    GrantorUnverifiable,
    /// Another engine of this session is the grantor.
    AnotherEngine,
}

impl BlockedReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::WaitingForRelease => "waiting-for-release",
            Self::BackendUnresponsive => "backend-unresponsive",
            Self::GrantorUnverifiable => "grantor-unverifiable",
            Self::AnotherEngine => "another-engine",
        }
    }
}

/// One IBus engine's view of who may match.
///
/// No transition into [`GrantorState::Owner`] is caused by time. Each carries
/// the daemon's release, its exit, or its word that it never held the epoch.
#[derive(Debug)]
pub struct Grantor {
    session: SessionId,
    state: GrantorState,
    /// The daemon instance it talks to and watches through a pidfd.
    daemon: Option<String>,
    challenge: Option<Challenge>,
    generation: Option<u64>,
    /// Highest epoch offered in this generation.
    epoch: u64,
    /// Latest deadline sent for the epoch, answered or not: an unanswered
    /// renewal may have been applied.
    sent_deadline: MonotonicNs,
    last_sent: Option<MonotonicNs>,
    /// A renewal was sent and not answered yet.
    renewal_open: bool,
    /// When the daemon last answered, or the current wait began.
    last_heard: Option<MonotonicNs>,
    waiting_on_worker: bool,
    unverifiable: bool,
    transition: bool,
}

impl Grantor {
    pub fn new(session: SessionId) -> Self {
        Self {
            session,
            state: GrantorState::Passive,
            daemon: None,
            challenge: None,
            generation: None,
            epoch: 0,
            sent_deadline: 0,
            last_sent: None,
            renewal_open: false,
            last_heard: None,
            waiting_on_worker: false,
            unverifiable: false,
            transition: false,
        }
    }

    pub fn state(&self) -> GrantorState {
        self.state
    }

    /// Whether this engine may match keys and commit replacements.
    pub fn may_match(&self) -> bool {
        self.state == GrantorState::Owner
    }

    /// Matching started or stopped since the last call. The caller must then
    /// clear the matcher buffer and surrounding-text model and cancel pending
    /// expansions.
    #[must_use]
    pub fn take_transition(&mut self) -> bool {
        std::mem::take(&mut self.transition)
    }

    fn enter(&mut self, state: GrantorState) {
        if (self.state == GrantorState::Owner) != (state == GrantorState::Owner) {
            self.transition = true;
        }
        self.state = state;
        self.last_sent = None;
        self.last_heard = None;
        self.renewal_open = false;
        self.waiting_on_worker = false;
        self.unverifiable = false;
    }

    fn forget_generation(&mut self) {
        self.challenge = None;
        self.generation = None;
        self.epoch = 0;
    }

    /// This engine has just bound the session's grantor name.
    pub fn name_acquired(&mut self) {
        if self.state == GrantorState::Passive {
            self.forget_generation();
            self.enter(GrantorState::Quarantine);
        }
    }

    /// Stop matching, before the caller closes the name. The caller must also
    /// wait for commits in progress to finish first.
    pub fn name_releasing(&mut self) {
        self.forget_generation();
        self.enter(GrantorState::Passive);
    }

    /// A live daemon process was identified. Ignored while a lease is
    /// unresolved: then only the exit of the daemon it was offered to, or its
    /// release, counts.
    pub fn daemon_found(&mut self, instance: &str) {
        let unresolved = matches!(
            self.state,
            GrantorState::Offering | GrantorState::Yielded | GrantorState::Revoking
        );
        if !unresolved && self.daemon.as_deref() != Some(instance) {
            self.daemon = Some(instance.to_owned());
            self.forget_generation();
        }
    }

    /// The pidfd held on daemon `instance` reports that the process exited.
    /// Nothing can write for it any more.
    pub fn daemon_exited(&mut self, instance: &str) {
        if self.daemon.as_deref() != Some(instance) {
            return;
        }
        self.daemon = None;
        self.forget_generation();
        if !matches!(self.state, GrantorState::Passive | GrantorState::Owner) {
            self.enter(GrantorState::Owner);
        }
    }

    /// No daemon process exists in this session. The caller must have
    /// positive evidence: a refused or missing socket *and* no process with
    /// the recorded identity. A daemon that is only silent does not count.
    pub fn no_daemon_exists(&mut self) {
        if self.state == GrantorState::Quarantine && self.daemon.is_none() {
            self.enter(GrantorState::Owner);
        }
    }

    /// Offer the focused context to the daemon, if the rules allow it. IBus
    /// has stopped matching by the time this returns the request.
    pub fn offer(&mut self, now: MonotonicNs, context: OfferContext) -> Option<Request> {
        if self.state != GrantorState::Owner
            || !context.in_scope
            || !context.idle
            || context.surrounding_text != SurroundingTextEvidence::Insufficient
        {
            return None;
        }
        let daemon = self.daemon.clone()?;
        let Some(generation) = self.generation else {
            // Offers need a generation, and only a reset issues one.
            self.enter(GrantorState::Quarantine);
            return self.poll(now);
        };
        let epoch = self.epoch.checked_add(1)?;
        self.enter(GrantorState::Offering);
        self.epoch = epoch;
        self.sent_deadline = now.saturating_add(TTL);
        self.last_sent = Some(now);
        Some(Request::Offer {
            daemon,
            generation,
            epoch,
            terms: LeaseTerms {
                session: self.session.clone(),
                focus: context.focus,
                config: context.config,
            },
            deadline_ns: self.sent_deadline,
        })
    }

    /// Take the lease back: focus or configuration changed, the context is
    /// gone, or IBus is shutting down.
    pub fn withdraw(&mut self, now: MonotonicNs) -> Option<Request> {
        if !matches!(self.state, GrantorState::Offering | GrantorState::Yielded) {
            return None;
        }
        self.enter(GrantorState::Revoking);
        self.poll(now)
    }

    /// The next request that is due, if any. Call at least every [`RENEW`].
    pub fn poll(&mut self, now: MonotonicNs) -> Option<Request> {
        if self
            .last_sent
            .is_some_and(|sent| now.saturating_sub(sent) < RENEW)
        {
            return None;
        }
        let daemon = self.daemon.clone();
        let epoch = self.epoch;
        let request = match self.state {
            GrantorState::Passive | GrantorState::Owner => return None,
            GrantorState::Quarantine => {
                let daemon = daemon?;
                match self.challenge {
                    None => Request::Challenge { daemon },
                    Some(challenge) => Request::Reset { daemon, challenge },
                }
            }
            // No usable answer: the daemon may hold the epoch.
            GrantorState::Offering => return self.withdraw(now),
            GrantorState::Yielded => {
                // After a stall, or when the last renewal went unanswered.
                if self.renewal_open || !inside(now, self.sent_deadline) {
                    return self.withdraw(now);
                }
                self.sent_deadline = self.sent_deadline.max(now.saturating_add(TTL));
                self.renewal_open = true;
                Request::Renew {
                    daemon: daemon?,
                    generation: self.generation?,
                    epoch,
                    deadline_ns: self.sent_deadline,
                }
            }
            GrantorState::Revoking => Request::Revoke {
                daemon: daemon?,
                generation: self.generation?,
                epoch,
            },
        };
        self.last_sent = Some(now);
        self.last_heard.get_or_insert(now);
        Some(request)
    }

    /// Handle a reply. One that does not name exactly what this engine is
    /// waiting for is ignored.
    pub fn reply(&mut self, now: MonotonicNs, reply: &Reply) {
        if self.daemon.as_deref() != Some(reply.daemon()) {
            return;
        }
        self.last_heard = Some(now);
        let current = |generation: &u64, epoch: &u64| {
            Some(*generation) == self.generation && *epoch == self.epoch
        };
        match (self.state, reply) {
            (GrantorState::Quarantine, Reply::Challenge { challenge, .. }) => {
                // Answers the request just sent; a later duplicate carries a
                // dead challenge, which the reset then finds out.
                self.challenge = Some(*challenge);
                self.unverifiable = false;
                self.last_sent = None;
            }
            (GrantorState::Quarantine, Reply::NotGrantor { unverifiable, .. }) => {
                if !unverifiable {
                    self.challenge = None;
                }
                self.unverifiable = *unverifiable;
            }
            (
                GrantorState::Quarantine,
                Reply::ResetReleased {
                    challenge,
                    generation,
                    idle,
                    ..
                },
            ) if self.challenge == Some(*challenge) => {
                if self.generation != Some(*generation) {
                    self.generation = Some(*generation);
                    self.epoch = 0;
                }
                if *idle {
                    self.enter(GrantorState::Owner);
                } else {
                    self.waiting_on_worker = true;
                }
            }
            (
                GrantorState::Offering,
                Reply::Granted {
                    generation, epoch, ..
                },
            ) if current(generation, epoch) => {
                let sent = self.last_sent;
                self.enter(GrantorState::Yielded);
                self.last_sent = sent;
            }
            (
                GrantorState::Offering,
                Reply::NeverHeld {
                    generation, epoch, ..
                },
            ) if current(generation, epoch) => self.enter(GrantorState::Owner),
            (
                GrantorState::Offering,
                Reply::Closed {
                    generation, epoch, ..
                }
                | Reply::Superseded {
                    generation, epoch, ..
                },
            )
            | (
                GrantorState::Yielded,
                Reply::RenewRefused {
                    generation, epoch, ..
                }
                | Reply::Superseded {
                    generation, epoch, ..
                },
            ) if current(generation, epoch) => self.enter(GrantorState::Revoking),
            (
                GrantorState::Yielded,
                Reply::Renewed {
                    generation, epoch, ..
                },
            ) if current(generation, epoch) => self.renewal_open = false,
            (
                GrantorState::Revoking,
                Reply::Released {
                    generation,
                    epoch,
                    idle,
                    ..
                },
            ) if current(generation, epoch) => {
                if *idle {
                    self.enter(GrantorState::Owner);
                } else {
                    self.waiting_on_worker = true;
                }
            }
            _ => {}
        }
    }

    /// Why nothing is matched here, for diagnostics. `None` while IBus owns,
    /// while the daemon does, and during an ordinary short exchange.
    pub fn blocked_reason(&self, now: MonotonicNs) -> Option<BlockedReason> {
        match self.state {
            GrantorState::Passive => Some(BlockedReason::AnotherEngine),
            GrantorState::Quarantine | GrantorState::Revoking => {
                if self
                    .last_heard
                    .is_some_and(|heard| now.saturating_sub(heard) >= UNRESPONSIVE_AFTER)
                {
                    Some(BlockedReason::BackendUnresponsive)
                } else if self.waiting_on_worker {
                    Some(BlockedReason::WaitingForRelease)
                } else if self.unverifiable {
                    Some(BlockedReason::GrantorUnverifiable)
                } else {
                    None
                }
            }
            GrantorState::Owner | GrantorState::Offering | GrantorState::Yielded => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Refusal, GUARD};
    use super::*;

    const NOW: MonotonicNs = 1_000_000_000_000;

    fn context() -> OfferContext {
        OfferContext {
            focus: FocusTarget {
                tracker: "kwin".into(),
                window: "1".into(),
                app_id: "org.kde.konsole".into(),
            },
            config: "cfg".into(),
            in_scope: true,
            surrounding_text: SurroundingTextEvidence::Insufficient,
            idle: true,
        }
    }

    fn daemon() -> String {
        "d".into()
    }

    /// An engine that owns, with generation 1 of daemon `d`.
    fn owner() -> Grantor {
        let mut grantor = Grantor::new(SessionId::new("2").unwrap());
        grantor.name_acquired();
        grantor.daemon_found("d");
        assert!(!grantor.may_match());
        assert!(matches!(grantor.poll(NOW), Some(Request::Challenge { .. })));
        grantor.reply(
            NOW,
            &Reply::Challenge {
                daemon: daemon(),
                challenge: Challenge(5),
            },
        );
        assert!(matches!(
            grantor.poll(NOW),
            Some(Request::Reset {
                challenge: Challenge(5),
                ..
            })
        ));
        grantor.reply(
            NOW,
            &Reply::ResetReleased {
                daemon: daemon(),
                challenge: Challenge(5),
                generation: 1,
                idle: true,
            },
        );
        assert!(grantor.may_match());
        assert!(grantor.take_transition());
        grantor
    }

    fn yielded() -> Grantor {
        let mut grantor = owner();
        assert!(grantor.offer(NOW, context()).is_some());
        assert!(!grantor.may_match(), "stops before the offer is sent");
        grantor.reply(
            NOW,
            &Reply::Granted {
                daemon: daemon(),
                generation: 1,
                epoch: 1,
                deadline_ns: NOW + TTL,
            },
        );
        assert_eq!(grantor.state(), GrantorState::Yielded);
        grantor
    }

    fn released(epoch: u64, idle: bool) -> Reply {
        Reply::Released {
            daemon: daemon(),
            generation: 1,
            epoch,
            idle,
        }
    }

    #[test]
    fn offers_only_a_selected_terminal_that_gave_no_usable_text() {
        for unsuitable in [
            OfferContext {
                in_scope: false,
                ..context()
            },
            OfferContext {
                idle: false,
                ..context()
            },
            OfferContext {
                surrounding_text: SurroundingTextEvidence::Unknown,
                ..context()
            },
            OfferContext {
                surrounding_text: SurroundingTextEvidence::Available,
                ..context()
            },
        ] {
            let mut grantor = owner();
            assert_eq!(grantor.offer(NOW, unsuitable), None);
            assert!(grantor.may_match());
        }
    }

    #[test]
    fn a_silent_daemon_never_returns_ownership_by_timing_out() {
        let mut grantor = yielded();
        let mut now = NOW;
        for _ in 0..600 {
            now += RENEW;
            grantor.poll(now);
            assert!(!grantor.may_match());
        }
        assert_eq!(grantor.state(), GrantorState::Revoking);
        assert_eq!(
            grantor.blocked_reason(now),
            Some(BlockedReason::BackendUnresponsive)
        );
        grantor.daemon_exited("another");
        assert!(!grantor.may_match());
        grantor.daemon_exited("d");
        assert!(grantor.may_match());
        assert!(grantor.take_transition());
    }

    #[test]
    fn only_an_idle_release_of_this_epoch_returns_ownership() {
        let mut grantor = yielded();
        assert!(matches!(
            grantor.withdraw(NOW),
            Some(Request::Revoke { epoch: 1, .. })
        ));
        for other in [
            released(2, true),
            Reply::Released {
                daemon: daemon(),
                generation: 2,
                epoch: 1,
                idle: true,
            },
            Reply::Released {
                daemon: "old".into(),
                generation: 1,
                epoch: 1,
                idle: true,
            },
            Reply::Closed {
                daemon: daemon(),
                generation: 1,
                epoch: 1,
            },
            Reply::NeverHeld {
                daemon: daemon(),
                generation: 1,
                epoch: 1,
                reason: Refusal::Busy,
            },
            released(1, false),
        ] {
            grantor.reply(NOW, &other);
            assert!(!grantor.may_match(), "{other:?}");
        }
        assert_eq!(
            grantor.blocked_reason(NOW),
            Some(BlockedReason::WaitingForRelease)
        );
        grantor.reply(NOW, &released(1, true));
        assert!(grantor.may_match());
        assert_eq!(grantor.blocked_reason(NOW), None);
    }

    #[test]
    fn an_offer_ends_in_owner_only_if_the_epoch_was_never_held() {
        let answer = |reply: Reply| {
            let mut grantor = owner();
            grantor.offer(NOW, context()).unwrap();
            grantor.reply(NOW, &reply);
            grantor.state()
        };
        let (generation, epoch) = (1, 1);
        assert_eq!(
            answer(Reply::NeverHeld {
                daemon: daemon(),
                generation,
                epoch,
                reason: Refusal::FocusMismatch
            }),
            GrantorState::Owner
        );
        for reply in [
            Reply::Closed {
                daemon: daemon(),
                generation,
                epoch,
            },
            Reply::Superseded {
                daemon: daemon(),
                generation,
                epoch,
            },
        ] {
            assert_eq!(answer(reply), GrantorState::Revoking);
        }
        // No answer at all.
        let mut grantor = owner();
        grantor.offer(NOW, context()).unwrap();
        assert!(matches!(
            grantor.poll(NOW + RENEW),
            Some(Request::Revoke { epoch: 1, .. })
        ));
    }

    #[test]
    fn renewals_stop_when_unanswered_or_after_a_stall() {
        let mut grantor = yielded();
        assert_eq!(grantor.poll(NOW + RENEW - 1), None);
        assert!(matches!(
            grantor.poll(NOW + RENEW),
            Some(Request::Renew { epoch: 1, .. })
        ));
        grantor.reply(
            NOW + RENEW,
            &Reply::Renewed {
                daemon: daemon(),
                generation: 1,
                epoch: 1,
            },
        );
        assert!(matches!(
            grantor.poll(NOW + 2 * RENEW),
            Some(Request::Renew { .. })
        ));
        assert!(matches!(
            grantor.poll(NOW + 3 * RENEW),
            Some(Request::Revoke { .. })
        ));

        let mut stalled = yielded();
        assert!(matches!(
            stalled.poll(NOW + TTL - GUARD),
            Some(Request::Revoke { .. })
        ));
    }

    #[test]
    fn a_restarted_engine_waits_for_the_old_leases_release() {
        let mut grantor = Grantor::new(SessionId::new("2").unwrap());
        assert_eq!(
            grantor.blocked_reason(NOW),
            Some(BlockedReason::AnotherEngine)
        );
        grantor.name_acquired();
        grantor.daemon_found("d");
        // A known daemon is not absent, however the socket behaves.
        grantor.no_daemon_exists();
        assert!(!grantor.may_match());
        grantor.poll(NOW);
        let challenge = Challenge(5);
        grantor.reply(
            NOW,
            &Reply::Challenge {
                daemon: daemon(),
                challenge,
            },
        );
        let answer = |challenge, idle| Reply::ResetReleased {
            daemon: daemon(),
            challenge,
            generation: 4,
            idle,
        };
        grantor.reply(NOW, &answer(Challenge(6), true));
        grantor.reply(NOW, &answer(challenge, false));
        assert!(!grantor.may_match());
        grantor.reply(NOW, &answer(challenge, true));
        assert!(grantor.may_match());
    }

    #[test]
    fn without_a_daemon_ibus_works_as_before() {
        let mut grantor = Grantor::new(SessionId::new("2").unwrap());
        grantor.name_acquired();
        grantor.no_daemon_exists();
        assert!(grantor.may_match());
        assert_eq!(grantor.offer(NOW, context()), None);
        assert!(grantor.may_match());
        // A daemon that starts later needs a generation before any offer.
        grantor.daemon_found("d");
        assert!(grantor.may_match());
        assert!(matches!(
            grantor.offer(NOW, context()),
            Some(Request::Challenge { .. })
        ));
        assert!(!grantor.may_match());
    }
}
