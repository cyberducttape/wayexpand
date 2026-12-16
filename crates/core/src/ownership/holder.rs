//! The evdev daemon's side: hold a lease, match only inside it.

use super::{
    inside, Challenge, FocusTarget, LeaseTerms, MonotonicNs, ProcessIdentity, Refusal, Reply,
    Request, SessionId, MAX_AHEAD,
};

/// What a check of the session's grantor name showed about the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameCheck {
    /// The peer's process holds the name right now.
    Holder,
    NotHolder,
    /// The name could not be checked (backlog full, timeout).
    Unverifiable,
}

/// The process a request came from, as the kernel reports it. Never taken
/// from the message. The daemon resolves the peer's session itself and must
/// not pass on a request from another session or user.
#[derive(Clone, Copy, Debug)]
pub struct Peer {
    pub identity: ProcessIdentity,
    /// Checked while handling this request, not when it was sent.
    pub name: NameCheck,
}

/// The daemon's own current state, read for each call.
#[derive(Clone, Debug)]
pub struct HolderContext<'a> {
    pub now: MonotonicNs,
    /// The focused window, only if this daemon's tracker names it exactly.
    pub focus: Option<&'a FocusTarget>,
    /// The focused app is one the user listed for the evdev route.
    pub in_scope: bool,
    /// Fingerprint of the active configuration; `None` if it is not usable.
    pub config: Option<&'a str>,
    pub paused: bool,
    pub output_connected: bool,
    /// The output worker has returned from every step it was given.
    pub output_idle: bool,
}

impl HolderContext<'_> {
    /// Why `terms` cannot be served now, if so. An offer and a held lease are
    /// held to the same conditions.
    fn refusal(&self, terms: &LeaseTerms) -> Option<Refusal> {
        match self.focus {
            None => return Some(Refusal::FocusInexact),
            Some(focus) if *focus != terms.focus => return Some(Refusal::FocusMismatch),
            Some(_) => {}
        }
        if !self.in_scope {
            Some(Refusal::OutOfScope)
        } else if self.config != Some(terms.config.as_str()) {
            Some(Refusal::ConfigMismatch)
        } else if self.paused {
            Some(Refusal::Paused)
        } else if !self.output_connected {
            Some(Refusal::OutputDisconnected)
        } else {
            None
        }
    }
}

#[derive(Debug)]
struct Lease {
    epoch: u64,
    terms: LeaseTerms,
    deadline: MonotonicNs,
    /// When the grant was made. Key events up to and including this instant
    /// never reach the matcher: IBus may have matched them.
    floor: MonotonicNs,
}

/// The daemon's lease state. It starts, and after any doubt returns to,
/// holding nothing and matching nothing.
#[derive(Debug)]
pub struct Holder {
    instance: String,
    session: SessionId,
    generation: u64,
    /// The process and challenge the current generation was issued for.
    grantor: Option<(ProcessIdentity, Challenge)>,
    live_challenge: Option<(ProcessIdentity, Challenge)>,
    highest_seen: u64,
    /// Set while the highest epoch seen was refused before it was held.
    never_held: Option<Refusal>,
    closed_through: u64,
    lease: Option<Lease>,
    transition: bool,
    refusals: u64,
    last_refusal: Option<Refusal>,
}

impl Holder {
    /// `instance` must be unique to this daemon process.
    pub fn new(instance: String, session: SessionId) -> Self {
        Self {
            instance,
            session,
            generation: 0,
            grantor: None,
            live_challenge: None,
            highest_seen: 0,
            never_held: None,
            closed_through: 0,
            lease: None,
            transition: false,
            refusals: 0,
            last_refusal: None,
        }
    }

    /// The lease began or ended since the last call. The caller must then
    /// clear the matcher buffer and cancel pending expansions and forms, so
    /// no trigger or late result spans a handoff.
    #[must_use]
    pub fn take_transition(&mut self) -> bool {
        std::mem::take(&mut self.transition)
    }

    /// `(generation, epoch)` of the held lease.
    pub fn held(&self) -> Option<(u64, u64)> {
        self.lease
            .as_ref()
            .map(|lease| (self.generation, lease.epoch))
    }

    pub fn refusals(&self) -> (u64, Option<Refusal>) {
        (self.refusals, self.last_refusal)
    }

    /// Ending is final: the epoch is closed in the same step.
    fn end_lease(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.closed_through = self.closed_through.max(lease.epoch);
            self.transition = true;
        }
    }

    /// Drop the lease as soon as this daemon's own state no longer supports
    /// it, without waiting for a message. Call on every focus, configuration,
    /// pause and output change, and before anything that relies on the lease.
    pub fn observe(&mut self, context: &HolderContext) {
        if self.lease.as_ref().is_some_and(|lease| {
            !inside(context.now, lease.deadline) || context.refusal(&lease.terms).is_some()
        }) {
            self.end_lease();
        }
    }

    /// Whether a key event with this kernel timestamp may reach the matcher.
    /// Late reads do not matter: only when the key was pressed does.
    pub fn accepts_event(&mut self, stamp: MonotonicNs, context: &HolderContext) -> bool {
        self.observe(context);
        self.lease
            .as_ref()
            .is_some_and(|lease| stamp > lease.floor && inside(stamp, lease.deadline))
    }

    /// Whether the output worker may start its next step for `lease`, the
    /// `(generation, epoch)` whose keys produced it. This does not fence a
    /// step already started; [`Reply::Released`] waits for that.
    pub fn permits_output(&mut self, lease: (u64, u64), context: &HolderContext) -> bool {
        self.observe(context);
        self.held() == Some(lease)
    }

    /// Answer one request. `challenge` is a fresh random value, used only if
    /// this request is issued one. `None`: the request names another daemon
    /// instance, so nothing here can answer it.
    pub fn handle(
        &mut self,
        request: &Request,
        peer: Peer,
        challenge: Challenge,
        context: &HolderContext,
    ) -> Option<Reply> {
        self.observe(context);
        let daemon = match request {
            Request::Challenge { daemon }
            | Request::Reset { daemon, .. }
            | Request::Offer { daemon, .. }
            | Request::Renew { daemon, .. }
            | Request::Revoke { daemon, .. } => daemon,
        };
        if *daemon != self.instance {
            return None;
        }
        let daemon = self.instance.clone();
        Some(match request {
            Request::Challenge { .. } => {
                if peer.name != NameCheck::Holder {
                    return Some(self.not_grantor(peer));
                }
                // Every earlier challenge dies here, whoever it was issued to.
                self.live_challenge = Some((peer.identity, challenge));
                Reply::Challenge { daemon, challenge }
            }
            Request::Reset {
                challenge: presented,
                ..
            } => {
                let acquisition = (peer.identity, *presented);
                if peer.name != NameCheck::Holder || self.live_challenge != Some(acquisition) {
                    return Some(self.not_grantor(peer));
                }
                if self.grantor != Some(acquisition) {
                    self.end_lease();
                    self.generation += 1;
                    self.grantor = Some(acquisition);
                    self.highest_seen = 0;
                    self.never_held = None;
                    self.closed_through = 0;
                }
                Reply::ResetReleased {
                    daemon,
                    challenge: *presented,
                    generation: self.generation,
                    idle: context.output_idle,
                }
            }
            Request::Offer {
                generation,
                epoch,
                terms,
                deadline_ns,
                ..
            } => self.offer(peer, *generation, *epoch, terms, *deadline_ns, context),
            Request::Renew {
                generation,
                epoch,
                deadline_ns,
                ..
            } => {
                let (generation, epoch) = (*generation, *epoch);
                if !self.is_grantor(peer, generation) {
                    return Some(Reply::Superseded {
                        daemon,
                        generation,
                        epoch,
                    });
                }
                // `observe` above already ended a lease past its guard.
                match self.lease.as_mut() {
                    Some(lease)
                        if lease.epoch == epoch
                            && *deadline_ns <= context.now.saturating_add(MAX_AHEAD) =>
                    {
                        lease.deadline = lease.deadline.max(*deadline_ns);
                        Reply::Renewed {
                            daemon,
                            generation,
                            epoch,
                        }
                    }
                    _ => Reply::RenewRefused {
                        daemon,
                        generation,
                        epoch,
                    },
                }
            }
            Request::Revoke {
                generation, epoch, ..
            } => {
                let (generation, epoch) = (*generation, *epoch);
                if !self.is_grantor(peer, generation) {
                    return Some(Reply::Superseded {
                        daemon,
                        generation,
                        epoch,
                    });
                }
                if self
                    .lease
                    .as_ref()
                    .is_some_and(|lease| lease.epoch <= epoch)
                {
                    self.end_lease();
                }
                // Closed before answering, even if its offer has not arrived:
                // the answer promises the epoch can never become active.
                self.closed_through = self.closed_through.max(epoch);
                Reply::Released {
                    daemon,
                    generation,
                    epoch,
                    idle: context.output_idle,
                }
            }
        })
    }

    fn not_grantor(&self, peer: Peer) -> Reply {
        Reply::NotGrantor {
            daemon: self.instance.clone(),
            unverifiable: peer.name == NameCheck::Unverifiable,
        }
    }

    fn is_grantor(&self, peer: Peer, generation: u64) -> bool {
        generation == self.generation
            && self
                .grantor
                .is_some_and(|(identity, _)| identity == peer.identity)
    }

    fn offer(
        &mut self,
        peer: Peer,
        generation: u64,
        epoch: u64,
        terms: &LeaseTerms,
        deadline: MonotonicNs,
        context: &HolderContext,
    ) -> Reply {
        let daemon = self.instance.clone();
        if !self.is_grantor(peer, generation) {
            return Reply::Superseded {
                daemon,
                generation,
                epoch,
            };
        }
        if epoch <= self.highest_seen || epoch <= self.closed_through {
            // A repeat gets its first answer while the epoch is the highest
            // seen. Refusing never-held closed the epoch, so check that first.
            if let (true, Some(reason)) = (epoch == self.highest_seen, self.never_held) {
                return Reply::NeverHeld {
                    daemon,
                    generation,
                    epoch,
                    reason,
                };
            }
            return match &self.lease {
                Some(lease) if lease.epoch == epoch => Reply::Granted {
                    daemon,
                    generation,
                    epoch,
                    deadline_ns: lease.deadline,
                },
                _ => Reply::Closed {
                    daemon,
                    generation,
                    epoch,
                },
            };
        }
        self.highest_seen = epoch;
        let refusal = if terms.session != self.session {
            Some(Refusal::Session)
        } else if !inside(context.now, deadline) {
            Some(Refusal::Expired)
        } else if deadline - context.now > MAX_AHEAD {
            Some(Refusal::TooFarAhead)
        } else if self.lease.is_some() || !context.output_idle {
            Some(Refusal::Busy)
        } else {
            context.refusal(terms)
        };
        self.never_held = refusal;
        if let Some(reason) = refusal {
            self.closed_through = self.closed_through.max(epoch);
            self.refusals = self.refusals.saturating_add(1);
            self.last_refusal = Some(reason);
            return Reply::NeverHeld {
                daemon,
                generation,
                epoch,
                reason,
            };
        }
        self.lease = Some(Lease {
            epoch,
            terms: terms.clone(),
            deadline,
            floor: context.now,
        });
        self.transition = true;
        Reply::Granted {
            daemon,
            generation,
            epoch,
            deadline_ns: deadline,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{GUARD, TTL};
    use super::*;

    const ENGINE: ProcessIdentity = ProcessIdentity {
        pid: 10,
        start_time: 1,
    };
    const NOW: MonotonicNs = 1_000_000_000_000;

    fn terminal() -> FocusTarget {
        FocusTarget {
            tracker: "kwin".into(),
            window: "1".into(),
            app_id: "org.kde.konsole".into(),
        }
    }

    fn context(focus: &FocusTarget) -> HolderContext<'_> {
        HolderContext {
            now: NOW,
            focus: Some(focus),
            in_scope: true,
            config: Some("cfg"),
            paused: false,
            output_connected: true,
            output_idle: true,
        }
    }

    fn peer(identity: ProcessIdentity) -> Peer {
        Peer {
            identity,
            name: NameCheck::Holder,
        }
    }

    fn offer(epoch: u64, deadline_ns: u64) -> Request {
        Request::Offer {
            daemon: "d".into(),
            generation: 1,
            epoch,
            terms: LeaseTerms {
                session: SessionId::new("2").unwrap(),
                focus: terminal(),
                config: "cfg".into(),
            },
            deadline_ns,
        }
    }

    /// A holder that has issued generation 1 to `ENGINE`.
    fn ready() -> Holder {
        let mut holder = Holder::new("d".into(), SessionId::new("2").unwrap());
        let focus = terminal();
        let context = context(&focus);
        let secret = Challenge(7);
        holder.handle(
            &Request::Challenge { daemon: "d".into() },
            peer(ENGINE),
            secret,
            &context,
        );
        let reply = holder.handle(
            &Request::Reset {
                daemon: "d".into(),
                challenge: secret,
            },
            peer(ENGINE),
            Challenge(0),
            &context,
        );
        assert!(matches!(
            reply,
            Some(Reply::ResetReleased {
                generation: 1,
                idle: true,
                ..
            })
        ));
        holder
    }

    fn send(holder: &mut Holder, request: &Request, context: &HolderContext) -> Reply {
        holder
            .handle(request, peer(ENGINE), Challenge(99), context)
            .unwrap()
    }

    #[test]
    fn every_unmet_condition_refuses_with_its_own_reason_and_closes_the_epoch() {
        let focus = terminal();
        let other = FocusTarget {
            window: "2".into(),
            ..terminal()
        };
        let base = context(&focus);
        let deadline = NOW + TTL;
        let cases = [
            (
                HolderContext {
                    focus: None,
                    ..base.clone()
                },
                deadline,
                Refusal::FocusInexact,
            ),
            (
                HolderContext {
                    focus: Some(&other),
                    ..base.clone()
                },
                deadline,
                Refusal::FocusMismatch,
            ),
            (
                HolderContext {
                    in_scope: false,
                    ..base.clone()
                },
                deadline,
                Refusal::OutOfScope,
            ),
            (
                HolderContext {
                    config: Some("new"),
                    ..base.clone()
                },
                deadline,
                Refusal::ConfigMismatch,
            ),
            (
                HolderContext {
                    paused: true,
                    ..base.clone()
                },
                deadline,
                Refusal::Paused,
            ),
            (
                HolderContext {
                    output_connected: false,
                    ..base.clone()
                },
                deadline,
                Refusal::OutputDisconnected,
            ),
            (
                HolderContext {
                    output_idle: false,
                    ..base.clone()
                },
                deadline,
                Refusal::Busy,
            ),
            (base.clone(), NOW + GUARD, Refusal::Expired),
            (base.clone(), NOW + MAX_AHEAD + 1, Refusal::TooFarAhead),
        ];
        for (context, deadline, expected) in cases {
            let mut holder = ready();
            let refused = send(&mut holder, &offer(1, deadline), &context);
            assert!(
                matches!(refused, Reply::NeverHeld { reason, .. } if reason == expected),
                "{refused:?}"
            );
            // The same offer, now valid: same answer, never a grant.
            assert_eq!(send(&mut holder, &offer(1, NOW + TTL), &base), refused);
            assert_eq!(holder.held(), None);
            assert_eq!(holder.refusals(), (1, Some(expected)));
            // A later epoch is judged on its own; the older one is closed.
            assert!(matches!(
                send(&mut holder, &offer(2, NOW + TTL), &base),
                Reply::Granted { .. }
            ));
            assert!(matches!(
                send(&mut holder, &offer(1, NOW + TTL), &base),
                Reply::Closed { .. }
            ));
        }
    }

    #[test]
    fn another_session_is_refused() {
        let focus = terminal();
        let mut holder = ready();
        let mut request = offer(1, NOW + TTL);
        if let Request::Offer { terms, .. } = &mut request {
            terms.session = SessionId::new("3").unwrap();
        }
        assert!(matches!(
            send(&mut holder, &request, &context(&focus)),
            Reply::NeverHeld {
                reason: Refusal::Session,
                ..
            }
        ));
    }

    #[test]
    fn only_keys_pressed_inside_the_lease_reach_the_matcher() {
        let focus = terminal();
        let mut holder = ready();
        let mut context = context(&focus);
        send(&mut holder, &offer(1, NOW + TTL), &context);
        context.now = NOW + 10;
        assert!(!holder.accepts_event(NOW, &context), "IBus may have had it");
        assert!(holder.accepts_event(NOW + 1, &context));
        assert!(holder.accepts_event(NOW + TTL - GUARD - 1, &context));
        assert!(!holder.accepts_event(NOW + TTL - GUARD, &context));
        // Read after a stall past the deadline: the lease is over, whenever
        // the key was pressed, and a late renewal does not revive it.
        context.now = NOW + TTL - GUARD;
        assert!(holder.take_transition());
        assert!(!holder.accepts_event(NOW + 5, &context));
        assert!(holder.take_transition());
        assert!(!holder.take_transition());
        let renew = Request::Renew {
            daemon: "d".into(),
            generation: 1,
            epoch: 1,
            deadline_ns: context.now + TTL,
        };
        assert!(matches!(
            send(&mut holder, &renew, &context),
            Reply::RenewRefused { .. }
        ));
        assert!(matches!(
            send(&mut holder, &offer(1, context.now + TTL), &context),
            Reply::Closed { .. }
        ));
    }

    #[test]
    fn the_daemons_own_changes_end_the_lease_at_once() {
        let focus = terminal();
        let base = context(&focus);
        for change in [
            HolderContext {
                focus: None,
                ..base.clone()
            },
            HolderContext {
                config: None,
                ..base.clone()
            },
            HolderContext {
                paused: true,
                ..base.clone()
            },
            HolderContext {
                output_connected: false,
                ..base.clone()
            },
        ] {
            let mut holder = ready();
            send(&mut holder, &offer(1, NOW + TTL), &base);
            assert!(holder.permits_output((1, 1), &base));
            assert!(!holder.permits_output((1, 1), &change));
            // Back to normal a moment later: the lease stays over.
            assert!(!holder.permits_output((1, 1), &base));
            assert!(!holder.accepts_event(NOW + 1, &base));
        }
    }

    #[test]
    fn a_revoke_closes_an_offer_that_has_not_arrived() {
        let focus = terminal();
        let context = context(&focus);
        let mut holder = ready();
        let revoke = Request::Revoke {
            daemon: "d".into(),
            generation: 1,
            epoch: 1,
        };
        assert!(matches!(
            send(&mut holder, &revoke, &context),
            Reply::Released { idle: true, .. }
        ));
        assert!(matches!(
            send(&mut holder, &offer(1, NOW + TTL), &context),
            Reply::Closed { .. }
        ));
        assert_eq!(holder.held(), None);
    }

    #[test]
    fn a_release_is_idle_only_once_the_output_worker_returned() {
        let focus = terminal();
        let mut context = context(&focus);
        let mut holder = ready();
        send(&mut holder, &offer(1, NOW + TTL), &context);
        context.output_idle = false;
        // An expansion in progress does not end the lease it came from.
        assert!(holder.permits_output((1, 1), &context));
        let revoke = Request::Revoke {
            daemon: "d".into(),
            generation: 1,
            epoch: 1,
        };
        assert!(matches!(
            send(&mut holder, &revoke, &context),
            Reply::Released { idle: false, .. }
        ));
        assert!(!holder.permits_output((1, 1), &context));
        context.output_idle = true;
        assert!(matches!(
            send(&mut holder, &revoke, &context),
            Reply::Released { idle: true, .. }
        ));
    }

    #[test]
    fn a_retired_engine_changes_nothing() {
        let focus = terminal();
        let context = context(&focus);
        let newer = ProcessIdentity {
            pid: ENGINE.pid,
            start_time: 2,
        };
        let mut holder = ready();
        // The pid was reused: same number, another process.
        let secret = Challenge(8);
        holder.handle(
            &Request::Challenge { daemon: "d".into() },
            peer(newer),
            secret,
            &context,
        );
        // The old engine's reset is still in flight; its challenge is dead.
        let old_reset = Request::Reset {
            daemon: "d".into(),
            challenge: Challenge(7),
        };
        assert!(matches!(
            send(&mut holder, &old_reset, &context),
            Reply::NotGrantor { .. }
        ));
        holder.handle(
            &Request::Reset {
                daemon: "d".into(),
                challenge: secret,
            },
            peer(newer),
            Challenge(0),
            &context,
        );
        let mut granted = offer(1, NOW + TTL);
        if let Request::Offer { generation, .. } = &mut granted {
            *generation = 2;
        }
        holder.handle(&granted, peer(newer), Challenge(0), &context);
        assert_eq!(holder.held(), Some((2, 1)));
        for generation in [1, 2] {
            let revoke = Request::Revoke {
                daemon: "d".into(),
                generation,
                epoch: 1,
            };
            assert!(matches!(
                send(&mut holder, &revoke, &context),
                Reply::Superseded { .. }
            ));
        }
        assert!(matches!(
            send(&mut holder, &old_reset, &context),
            Reply::NotGrantor { .. }
        ));
        assert_eq!(holder.held(), Some((2, 1)));
    }

    #[test]
    fn a_process_without_the_name_gets_no_challenge() {
        let focus = terminal();
        let context = context(&focus);
        let mut holder = Holder::new("d".into(), SessionId::new("2").unwrap());
        for (name, expected) in [
            (NameCheck::NotHolder, false),
            (NameCheck::Unverifiable, true),
        ] {
            let peer = Peer {
                identity: ENGINE,
                name,
            };
            assert_eq!(
                holder.handle(
                    &Request::Challenge { daemon: "d".into() },
                    peer,
                    Challenge(1),
                    &context
                ),
                Some(Reply::NotGrantor {
                    daemon: "d".into(),
                    unverifiable: expected
                })
            );
        }
        // Another daemon's messages are not answered at all.
        assert_eq!(
            holder.handle(
                &Request::Challenge {
                    daemon: "old".into()
                },
                peer(ENGINE),
                Challenge(1),
                &context
            ),
            None
        );
    }
}
