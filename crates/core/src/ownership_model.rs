//! Exhaustive model of the IBus ↔ evdev expansion ownership protocol
//! (`docs/IBUS_EVDEV_OWNERSHIP.md`, revision 8).
//!
//! The design requires this simulator before any production code: it
//! explores every interleaving, within small bounds, of
//!
//! - IBus engine processes (several slots; crash and restart, which reuses
//!   the pid with a new incarnation), binding and releasing the grantor name;
//! - the evdev daemon (crash, restart under a new instance, stall at any
//!   point, including between an output checkpoint and its write);
//! - a channel that loses, duplicates, delays and reorders every request and
//!   reply;
//! - time passing, key events and the daemon's queued, late key processing;
//!
//! and checks the design's safety invariants in every reachable state:
//!
//! - **G1:** no key is matched by two processes; no daemon write happens
//!   while an IBus engine owns; while an engine owns, the daemon holds no
//!   lease and has no output pending; at most one engine owns, and only the
//!   grantor-name holder;
//! - **recovery invariant:** every entry into Owner carries a release, an
//!   exit, or a `never-held` refusal naming the exact daemon instance,
//!   generation and epoch;
//! - **lease intervals:** no epoch is granted after it ended, was revoked or
//!   was refused never-held; no renewal applies to an ended epoch; matcher
//!   input comes only from inside the held interval;
//! - **offer replies:** a duplicate of a never-held offer is answered
//!   never-held again, and nothing is granted after `stale` or `closed`.
//!
//! `Variant` re-introduces bugs from earlier design revisions; the tests
//! assert the search finds each one, so a passing run is not vacuous.
//!
//! Out of scope here, and covered by the design's separate prerequisites:
//! session identity, uid/session squatting of the grantor name, and the
//! grantor socket's backlog (verification is modelled as the kernel fact it
//! reports when it succeeds).

use std::collections::{HashSet, VecDeque};

/// Lease length, in model ticks.
const TTL: u8 = 3;
/// The daemon stops matching and starts no output step at `deadline − GUARD`.
const GUARD: u8 = 1;
/// The daemon refuses a deadline more than this far ahead.
const MAX_AHEAD: u8 = 4;

/// A process identity: the pid slot and its incarnation. A restart in the
/// same slot reuses the pid; the incarnation stands for the start time that
/// makes the pair unique.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct Pid {
    slot: u8,
    incarnation: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum EngineState {
    /// Does not hold the grantor name; never matches.
    Passive,
    Quarantine,
    Owner,
    Offering(u8),
    Yielded(u8),
    Revoking(u8),
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Engine {
    pid: Pid,
    alive: bool,
    state: EngineState,
    /// The live challenge this engine was issued, if any.
    challenge: Option<u16>,
    /// The generation the daemon issued to this engine.
    generation: Option<u16>,
    /// Highest epoch this engine offered in its generation.
    last_epoch: u8,
    /// Latest deadline it sent for the current epoch.
    sent_deadline: u8,
    /// The daemon instance it talks to and holds a pidfd on.
    daemon: Option<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Lease {
    engine: Pid,
    generation: u16,
    epoch: u8,
    deadline: u8,
    /// Index of the first key event read after the grant: earlier events
    /// never reach the matcher. Kernel timestamps order events strictly; a
    /// model tick does not, so the floor is kept as a position in the
    /// event stream.
    floor: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Verdict {
    Granted,
    NeverHeld,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Daemon {
    instance: u8,
    alive: bool,
    stalled: bool,
    g_cur: u16,
    /// The process and challenge the current generation was issued for.
    generation_owner: Option<(Pid, u16)>,
    live_challenge: Option<(u16, Pid)>,
    next_challenge: u16,
    highest_seen: u8,
    highest_verdict: Option<Verdict>,
    closed_through: u8,
    lease: Option<Lease>,
    /// An output transaction that passed its checkpoint and has not written.
    worker: Option<(u16, u8)>,
    /// Next key event this daemon reads from its evdev queue.
    key_cursor: u8,
}

impl Daemon {
    fn new(instance: u8, key_cursor: u8) -> Self {
        Self {
            instance,
            alive: true,
            stalled: false,
            g_cur: 0,
            generation_owner: None,
            live_challenge: None,
            next_challenge: 1,
            highest_seen: 0,
            highest_verdict: None,
            closed_through: 0,
            lease: None,
            worker: None,
            key_cursor,
        }
    }

    fn running(&self) -> bool {
        self.alive && !self.stalled
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
enum Request {
    Challenge,
    Reset {
        challenge: u16,
    },
    Offer {
        generation: u16,
        epoch: u8,
        deadline: u8,
    },
    Renew {
        generation: u16,
        epoch: u8,
        deadline: u8,
    },
    Revoke {
        generation: u16,
        epoch: u8,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
enum Reply {
    Challenge {
        challenge: u16,
    },
    Superseded,
    ResetReleased {
        challenge: u16,
        generation: u16,
        idle: bool,
    },
    Granted {
        generation: u16,
        epoch: u8,
    },
    NeverHeld {
        generation: u16,
        epoch: u8,
    },
    Stale {
        generation: u16,
        epoch: u8,
    },
    Closed {
        generation: u16,
        epoch: u8,
    },
    Renewed {
        generation: u16,
        epoch: u8,
    },
    RenewRefused {
        generation: u16,
        epoch: u8,
    },
    Released {
        generation: u16,
        epoch: u8,
        idle: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
enum Message {
    /// To daemon instance `daemon`, from engine `from` (its `SO_PEERCRED`).
    Request {
        daemon: u8,
        from: Pid,
        request: Request,
    },
    /// From daemon instance `daemon` to engine `to`.
    Reply { daemon: u8, to: Pid, reply: Reply },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    stamp: u8,
    engine_matched: bool,
    daemon_matched: bool,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct State {
    now: u8,
    engines: Vec<Engine>,
    name_holder: Option<Pid>,
    daemon: Daemon,
    daemon_instances: u8,
    channel: Vec<Message>,
    duplicates: u8,
    keys: Vec<Key>,
    /// `(daemon instance, generation, epoch)` whose lease ended, was closed
    /// by a revoke, or was refused never-held: none may be granted again.
    finished: Vec<(u8, u16, u8)>,
    /// First reply to each offer, to check duplicates are answered alike.
    offer_answers: Vec<((u8, u16, u8), Reply)>,
}

/// Search bounds. Every scenario is explored exhaustively within them.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    pub engine_slots: u8,
    pub incarnations: u8,
    pub daemon_instances: u8,
    pub max_time: u8,
    pub max_keys: u8,
    pub max_epochs: u8,
    pub max_channel: u8,
    pub max_duplicates: u8,
    /// Challenges each daemon instance issues; bounds generations too.
    pub max_challenges: u16,
    pub allow_daemon_stall: bool,
    pub allow_engine_crash: bool,
    pub allow_name_release: bool,
}

/// Deliberate deviations from the design, each a bug an earlier revision
/// had or allowed. The search must find a violation for every one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Variant {
    Design,
    /// IBus leaves Revoking when its own deadline passed (revisions 1–2).
    OwnerOnDeadline,
    /// A revoke does not close its epoch, so a delayed offer can activate it
    /// (fixed in revision 5).
    RevokeDoesNotClose,
    /// The daemon matches events stamped before the lease began.
    NoEventFloor,
    /// The daemon reports idle while its output worker is still pending.
    ReleaseIgnoresWorker,
    /// IBus treats `stale` or `closed` like `never-held`. (`stale` alone is
    /// unreachable: every ended epoch is closed first, so a late duplicate
    /// gets `closed`.)
    NotHeldIsProof,
    /// Neither side binds a reset to its challenge, so a reset reply
    /// delayed across a re-acquisition of the grantor name is taken as
    /// proof (WE-1211-05). (Either side's check alone suffices in the
    /// model; the design keeps both.)
    ResetIgnoresChallenge,
}

#[derive(Debug)]
pub struct Violation {
    pub invariant: String,
    pub trace: Vec<String>,
}

pub struct Report {
    pub states: usize,
}

/// A hard cap on explored states, so a too-large bound fails the test
/// instead of exhausting memory.
const MAX_STATES: usize = 12_000_000;

struct Explorer {
    bounds: Bounds,
    variant: Variant,
}

pub fn explore(bounds: Bounds, variant: Variant) -> Result<Report, Box<Violation>> {
    let initial = State {
        now: 0,
        engines: (0..bounds.engine_slots)
            .map(|slot| Engine {
                pid: Pid {
                    slot,
                    incarnation: 0,
                },
                alive: true,
                state: EngineState::Passive,
                challenge: None,
                generation: None,
                last_epoch: 0,
                sent_deadline: 0,
                daemon: None,
            })
            .collect(),
        name_holder: None,
        daemon: Daemon::new(1, 0),
        daemon_instances: 1,
        channel: Vec::new(),
        duplicates: 0,
        keys: Vec::new(),
        finished: Vec::new(),
        offer_answers: Vec::new(),
    };
    let explorer = Explorer { bounds, variant };
    // Breadth-first, so a violation comes with a shortest trace. Visited
    // states are kept as 128-bit fingerprints (hash compaction: a collision,
    // vanishingly unlikely at these sizes, could only hide a state, never
    // invent a violation). Each state records its parent and which of the
    // parent's successors it was; the trace is rebuilt by replay only when a
    // violation is found. Memory grows by about 24 bytes per state plus the
    // frontier.
    let mut visited: HashSet<u128> = HashSet::new();
    let mut parents: Vec<(u32, u32)> = Vec::new();
    let mut queue = VecDeque::new();
    visited.insert(fingerprint(&initial));
    parents.push((0, 0));
    queue.push_back((initial.clone(), 0u32));
    while let Some((state, at)) = queue.pop_front() {
        if let Err(invariant) = check_state(&state) {
            let trace = explorer.replay(&initial, &parents, at, None);
            return Err(Box::new(Violation { invariant, trace }));
        }
        for (choice, (_, next)) in explorer.successors(&state).into_iter().enumerate() {
            match next {
                Ok(next) => {
                    if !visited.insert(fingerprint(&next)) {
                        continue;
                    }
                    if parents.len() >= MAX_STATES {
                        return Err(Box::new(Violation {
                            invariant: format!(
                                "state limit of {MAX_STATES} reached: shrink the bounds"
                            ),
                            trace: Vec::new(),
                        }));
                    }
                    let id = parents.len() as u32;
                    parents.push((at, choice as u32));
                    queue.push_back((next, id));
                }
                Err(invariant) => {
                    let trace = explorer.replay(&initial, &parents, at, Some(choice));
                    return Err(Box::new(Violation { invariant, trace }));
                }
            }
        }
    }
    Ok(Report {
        states: parents.len(),
    })
}

fn fingerprint(state: &State) -> u128 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut low = DefaultHasher::new();
    state.hash(&mut low);
    let mut high = DefaultHasher::new();
    0x9e37_79b9_u32.hash(&mut high);
    state.hash(&mut high);
    (u128::from(high.finish()) << 64) | u128::from(low.finish())
}

impl Explorer {
    /// Rebuild the labelled trace to state `at` (plus a final failing
    /// choice) by replaying the recorded successor choices.
    fn replay(
        &self,
        initial: &State,
        parents: &[(u32, u32)],
        mut at: u32,
        last: Option<usize>,
    ) -> Vec<String> {
        let mut choices = Vec::new();
        while at != 0 {
            let (parent, choice) = parents[at as usize];
            choices.push(choice as usize);
            at = parent;
        }
        choices.reverse();
        choices.extend(last);
        let mut state = initial.clone();
        let mut trace = Vec::new();
        for choice in choices {
            let (label, next) = self.successors(&state).swap_remove(choice);
            trace.push(label);
            match next {
                Ok(next) => state = next,
                Err(_) => break,
            }
        }
        trace
    }
}

/// Invariants that must hold in every state, not only at transitions.
fn check_state(state: &State) -> Result<(), String> {
    let owners: Vec<&Engine> = state
        .engines
        .iter()
        .filter(|engine| engine.alive && engine.state == EngineState::Owner)
        .collect();
    if owners.len() > 1 {
        return Err("two IBus engines own at once".into());
    }
    if let Some(owner) = owners.first() {
        if state.name_holder != Some(owner.pid) {
            return Err("an engine owns without holding the grantor name".into());
        }
        if state.daemon.alive && state.daemon.lease.is_some() {
            return Err("an engine owns while the daemon holds a lease".into());
        }
        if state.daemon.alive && state.daemon.worker.is_some() {
            return Err("an engine owns while the daemon has output pending".into());
        }
    }
    for engine in &state.engines {
        if engine.alive
            && engine.state != EngineState::Passive
            && state.name_holder != Some(engine.pid)
        {
            return Err("an engine acts as grantor without holding the name".into());
        }
    }
    Ok(())
}

type Next = Result<State, String>;

impl Explorer {
    fn successors(&self, state: &State) -> Vec<(String, Next)> {
        let mut out = Vec::new();
        let bounds = self.bounds;

        if state.now < bounds.max_time {
            let mut next = state.clone();
            next.now += 1;
            out.push(("tick".into(), Ok(next)));
        }
        if (state.keys.len() as u8) < bounds.max_keys {
            out.push(("type a key".into(), self.type_key(state)));
        }

        for index in 0..state.engines.len() {
            self.engine_actions(state, index, &mut out);
        }

        for (position, message) in state.channel.iter().enumerate() {
            out.push((
                format!("deliver {message:?}"),
                self.deliver(state, position, true),
            ));
            if matches!(
                message,
                Message::Request {
                    request: Request::Offer { .. },
                    ..
                }
            ) {
                out.push((
                    format!("deliver {message:?} (daemon focus differs)"),
                    self.deliver(state, position, false),
                ));
            }
            let mut lost = state.clone();
            lost.channel.remove(position);
            out.push((format!("lose {message:?}"), Ok(lost)));
            if state.duplicates < bounds.max_duplicates
                && (state.channel.len() as u8) < bounds.max_channel
            {
                let mut duplicated = state.clone();
                duplicated.channel.push(*message);
                duplicated.channel.sort();
                duplicated.duplicates += 1;
                out.push((format!("duplicate {message:?}"), Ok(duplicated)));
            }
        }

        self.daemon_actions(state, &mut out);
        out
    }

    fn type_key(&self, state: &State) -> Next {
        let mut next = state.clone();
        let mut matched = 0;
        for engine in &next.engines {
            if engine.alive
                && engine.state == EngineState::Owner
                && next.name_holder == Some(engine.pid)
            {
                matched += 1;
            }
        }
        if matched > 1 {
            return Err("two IBus engines matched one key".into());
        }
        next.keys.push(Key {
            stamp: next.now,
            engine_matched: matched == 1,
            daemon_matched: false,
        });
        Ok(next)
    }

    fn send(&self, state: &mut State, message: Message) -> bool {
        // Re-sending a message identical to one in flight adds no behaviour
        // the reordering, lossy channel and the bounded duplicate action do
        // not already cover, so it merges with the copy in flight.
        if state.channel.contains(&message) {
            return false;
        }
        if state.channel.len() as u8 >= self.bounds.max_channel {
            return false;
        }
        state.channel.push(message);
        state.channel.sort();
        true
    }

    fn engine_actions(&self, state: &State, index: usize, out: &mut Vec<(String, Next)>) {
        let engine = &state.engines[index];
        let bounds = self.bounds;
        let name = format!("engine {}.{}", engine.pid.slot, engine.pid.incarnation);

        if !engine.alive {
            if engine.pid.incarnation + 1 < bounds.incarnations {
                let mut next = state.clone();
                next.engines[index] = Engine {
                    pid: Pid {
                        slot: engine.pid.slot,
                        incarnation: engine.pid.incarnation + 1,
                    },
                    alive: true,
                    state: EngineState::Passive,
                    challenge: None,
                    generation: None,
                    last_epoch: 0,
                    sent_deadline: 0,
                    daemon: None,
                };
                out.push((format!("{name} restarts (pid reused)"), Ok(next)));
            }
            return;
        }

        if bounds.allow_engine_crash {
            let mut next = state.clone();
            // Only the identity of a dead process matters: clearing the
            // rest merges equivalent states. Replies to it can never be read.
            let target = &mut next.engines[index];
            target.alive = false;
            target.state = EngineState::Passive;
            target.challenge = None;
            target.generation = None;
            target.last_epoch = 0;
            target.sent_deadline = 0;
            target.daemon = None;
            if next.name_holder == Some(engine.pid) {
                next.name_holder = None;
            }
            next.channel.retain(
                |message| !matches!(message, Message::Reply { to, .. } if *to == engine.pid),
            );
            out.push((format!("{name} crashes"), Ok(next)));
        }

        // Learn the daemon from status (and take a pidfd on it).
        if matches!(
            engine.state,
            EngineState::Passive | EngineState::Quarantine | EngineState::Owner
        ) {
            let current = state.daemon.alive.then_some(state.daemon.instance);
            if engine.daemon != current {
                let mut next = state.clone();
                let target = &mut next.engines[index];
                if target.daemon.is_some() && target.daemon != current {
                    // A generation belongs to one daemon instance.
                    target.generation = None;
                    target.challenge = None;
                    target.last_epoch = 0;
                }
                target.daemon = current;
                out.push((format!("{name} reads daemon status"), Ok(next)));
            }
        }

        match engine.state {
            EngineState::Passive => {
                if state.name_holder.is_none() {
                    let mut next = state.clone();
                    next.name_holder = Some(engine.pid);
                    let target = &mut next.engines[index];
                    target.state = EngineState::Quarantine;
                    target.challenge = None;
                    target.generation = None;
                    target.last_epoch = 0;
                    out.push((format!("{name} binds the grantor name"), Ok(next)));
                }
            }
            EngineState::Quarantine => {
                if let Some(daemon) = engine.daemon {
                    let mut next = state.clone();
                    let request = match engine.challenge {
                        None => Request::Challenge,
                        Some(challenge) => Request::Reset { challenge },
                    };
                    if self.send(
                        &mut next,
                        Message::Request {
                            daemon,
                            from: engine.pid,
                            request,
                        },
                    ) {
                        out.push((format!("{name} sends {request:?}"), Ok(next)));
                    }
                }
                if let Some(proof) = self.exit_proof(state, engine) {
                    let mut next = state.clone();
                    next.engines[index].state = EngineState::Owner;
                    out.push((format!("{name} owns: {proof}"), Ok(next)));
                }
            }
            EngineState::Owner => {
                if let (Some(generation), Some(daemon)) = (engine.generation, engine.daemon) {
                    if engine.last_epoch < bounds.max_epochs {
                        let mut next = state.clone();
                        let epoch = engine.last_epoch + 1;
                        let deadline = state.now + TTL;
                        let target = &mut next.engines[index];
                        target.last_epoch = epoch;
                        target.sent_deadline = deadline;
                        target.state = EngineState::Offering(epoch);
                        if self.send(
                            &mut next,
                            Message::Request {
                                daemon,
                                from: engine.pid,
                                request: Request::Offer {
                                    generation,
                                    epoch,
                                    deadline,
                                },
                            },
                        ) {
                            out.push((format!("{name} offers epoch {epoch}"), Ok(next)));
                        }
                    }
                } else if engine.daemon.is_some() {
                    // A generation is needed before offering: go back to
                    // quarantine (stops matching first).
                    let mut next = state.clone();
                    next.engines[index].state = EngineState::Quarantine;
                    next.engines[index].challenge = None;
                    out.push((format!("{name} re-enters quarantine"), Ok(next)));
                }
            }
            EngineState::Offering(epoch) => {
                // Timeout or unreadable reply: whether the daemon holds the
                // epoch is open, so revoke it.
                let mut next = state.clone();
                next.engines[index].state = EngineState::Revoking(epoch);
                out.push((format!("{name} times out offering {epoch}"), Ok(next)));
            }
            EngineState::Yielded(epoch) => {
                let (Some(generation), Some(daemon)) = (engine.generation, engine.daemon) else {
                    return;
                };
                // Renew only while its own clock is before the latest
                // deadline it sent minus GUARD.
                if state.now + GUARD < engine.sent_deadline {
                    let mut next = state.clone();
                    let deadline = state.now + TTL;
                    next.engines[index].sent_deadline = deadline.max(engine.sent_deadline);
                    if self.send(
                        &mut next,
                        Message::Request {
                            daemon,
                            from: engine.pid,
                            request: Request::Renew {
                                generation,
                                epoch,
                                deadline,
                            },
                        },
                    ) {
                        out.push((format!("{name} renews {epoch}"), Ok(next)));
                    }
                }
                // Focus change, configuration change, deadline passed, …
                let mut next = state.clone();
                next.engines[index].state = EngineState::Revoking(epoch);
                self.send(
                    &mut next,
                    Message::Request {
                        daemon,
                        from: engine.pid,
                        request: Request::Revoke { generation, epoch },
                    },
                );
                out.push((format!("{name} revokes {epoch}"), Ok(next)));
            }
            EngineState::Revoking(epoch) => {
                if let (Some(generation), Some(daemon)) = (engine.generation, engine.daemon) {
                    let mut next = state.clone();
                    if self.send(
                        &mut next,
                        Message::Request {
                            daemon,
                            from: engine.pid,
                            request: Request::Revoke { generation, epoch },
                        },
                    ) {
                        out.push((format!("{name} re-sends revoke {epoch}"), Ok(next)));
                    }
                }
                if let Some(proof) = self.exit_proof(state, engine) {
                    let mut next = state.clone();
                    next.engines[index].state = EngineState::Owner;
                    out.push((format!("{name} owns: {proof}"), Ok(next)));
                }
                if self.variant == Variant::OwnerOnDeadline && state.now >= engine.sent_deadline {
                    let mut next = state.clone();
                    next.engines[index].state = EngineState::Owner;
                    out.push((format!("{name} owns: own deadline passed (bug)"), Ok(next)));
                }
            }
        }

        // Giving up the name: a grantor stops matching first.
        if bounds.allow_name_release
            && engine.state != EngineState::Passive
            && state.name_holder == Some(engine.pid)
        {
            let mut next = state.clone();
            next.name_holder = None;
            let target = &mut next.engines[index];
            target.state = EngineState::Passive;
            target.challenge = None;
            target.generation = None;
            out.push((format!("{name} releases the grantor name"), Ok(next)));
        }
    }

    /// The exit proof: the daemon process this engine holds a pidfd on has
    /// exited, or no daemon process exists and the engine knows of none.
    fn exit_proof(&self, state: &State, engine: &Engine) -> Option<&'static str> {
        match engine.daemon {
            Some(instance) if !(state.daemon.alive && state.daemon.instance == instance) => {
                Some("pidfd shows the daemon exited")
            }
            None if !state.daemon.alive => Some("no daemon process exists"),
            _ => None,
        }
    }

    fn deliver(&self, state: &State, position: usize, focus_ok: bool) -> Next {
        let mut next = state.clone();
        let message = next.channel.remove(position);
        match message {
            Message::Request {
                daemon,
                from,
                request,
            } => {
                if !(next.daemon.running() && next.daemon.instance == daemon) {
                    // A dead daemon's socket refuses; a stalled one is not
                    // reading: keep it queued only while stalled.
                    if next.daemon.alive && next.daemon.instance == daemon {
                        // Stalled: the request waits in its socket buffer.
                        return Ok(state.clone());
                    }
                    return Ok(next);
                }
                self.daemon_handle(&mut next, from, request, focus_ok)?;
                Ok(next)
            }
            Message::Reply { daemon, to, reply } => {
                if let Some(index) = next
                    .engines
                    .iter()
                    .position(|engine| engine.alive && engine.pid == to)
                {
                    self.engine_handle(&mut next, index, daemon, reply)?;
                }
                Ok(next)
            }
        }
    }

    fn reply(&self, state: &mut State, to: Pid, reply: Reply) {
        let daemon = state.daemon.instance;
        self.send(state, Message::Reply { daemon, to, reply });
    }

    fn end_lease(state: &mut State) {
        if let Some(lease) = state.daemon.lease.take() {
            let key = (state.daemon.instance, lease.generation, lease.epoch);
            if !state.finished.contains(&key) {
                state.finished.push(key);
                state.finished.sort();
            }
            state.daemon.closed_through = state.daemon.closed_through.max(lease.epoch);
        }
    }

    fn daemon_handle(
        &self,
        state: &mut State,
        from: Pid,
        request: Request,
        focus_ok: bool,
    ) -> Result<(), String> {
        let peer_live = state
            .engines
            .iter()
            .any(|engine| engine.alive && engine.pid == from);
        let holds_name = peer_live && state.name_holder == Some(from);
        let instance = state.daemon.instance;
        let is_current_grantor = |state: &State, generation: u16| {
            peer_live
                && generation == state.daemon.g_cur
                && state.daemon.generation_owner.map(|(pid, _)| pid) == Some(from)
        };
        match request {
            Request::Challenge => {
                if state.daemon.next_challenge > self.bounds.max_challenges {
                    // Search bound: beyond it the request behaves as lost.
                    return Ok(());
                }
                if holds_name {
                    let challenge = state.daemon.next_challenge;
                    state.daemon.next_challenge += 1;
                    state.daemon.live_challenge = Some((challenge, from));
                    self.reply(state, from, Reply::Challenge { challenge });
                } else {
                    self.reply(state, from, Reply::Superseded);
                }
            }
            Request::Reset { challenge } => {
                let challenge_ok = self.variant == Variant::ResetIgnoresChallenge
                    || state.daemon.live_challenge == Some((challenge, from));
                if !(holds_name && challenge_ok) {
                    self.reply(state, from, Reply::Superseded);
                    return Ok(());
                }
                if state.daemon.generation_owner != Some((from, challenge)) {
                    // A new generation: drop every lease of earlier ones and
                    // close their epochs.
                    Self::end_lease(state);
                    state.daemon.g_cur += 1;
                    state.daemon.generation_owner = Some((from, challenge));
                    state.daemon.highest_seen = 0;
                    state.daemon.highest_verdict = None;
                    state.daemon.closed_through = 0;
                }
                let idle =
                    state.daemon.worker.is_none() || self.variant == Variant::ReleaseIgnoresWorker;
                let generation = state.daemon.g_cur;
                self.reply(
                    state,
                    from,
                    Reply::ResetReleased {
                        challenge,
                        generation,
                        idle,
                    },
                );
            }
            Request::Offer {
                generation,
                epoch,
                deadline,
            } => {
                let reply = if !is_current_grantor(state, generation) {
                    Reply::Superseded
                } else if epoch == state.daemon.highest_seen
                    && state.daemon.highest_verdict == Some(Verdict::NeverHeld)
                {
                    // Checked before `closed`: refusing never-held closes
                    // the epoch, and a duplicate must get the same answer.
                    Reply::NeverHeld { generation, epoch }
                } else if epoch <= state.daemon.closed_through {
                    Reply::Closed { generation, epoch }
                } else if epoch == state.daemon.highest_seen {
                    match state.daemon.highest_verdict {
                        Some(Verdict::NeverHeld) => Reply::NeverHeld { generation, epoch },
                        _ if state.daemon.lease.is_some_and(|lease| lease.epoch == epoch) => {
                            Reply::Granted { generation, epoch }
                        }
                        _ => Reply::Stale { generation, epoch },
                    }
                } else if epoch < state.daemon.highest_seen {
                    Reply::Stale { generation, epoch }
                } else {
                    let now = state.now;
                    let valid = focus_ok
                        && now + GUARD < deadline
                        && deadline - now <= MAX_AHEAD
                        && state.daemon.worker.is_none()
                        && state.daemon.lease.is_none();
                    state.daemon.highest_seen = epoch;
                    if valid {
                        state.daemon.highest_verdict = Some(Verdict::Granted);
                        state.daemon.lease = Some(Lease {
                            engine: from,
                            generation,
                            epoch,
                            deadline,
                            floor: state.keys.len() as u8,
                        });
                        Reply::Granted { generation, epoch }
                    } else {
                        state.daemon.highest_verdict = Some(Verdict::NeverHeld);
                        state.daemon.closed_through = state.daemon.closed_through.max(epoch);
                        let key = (instance, generation, epoch);
                        if !state.finished.contains(&key) {
                            state.finished.push(key);
                            state.finished.sort();
                        }
                        Reply::NeverHeld { generation, epoch }
                    }
                };
                if let Reply::Granted { generation, epoch } = reply {
                    if state.finished.contains(&(instance, generation, epoch)) {
                        return Err(
                            "an epoch was granted after it ended, was revoked or refused".into(),
                        );
                    }
                }
                // Duplicate offers get the same answer; nothing is granted
                // after a stale or closed answer.
                if !matches!(reply, Reply::Superseded) {
                    let key = (instance, generation, epoch);
                    match state.offer_answers.iter().find(|(k, _)| *k == key) {
                        Some((_, first)) => {
                            // The daemon keeps only the highest epoch's
                            // verdict: once a later epoch is seen, an older
                            // duplicate is answered `closed`.
                            let superseded = epoch < state.daemon.highest_seen;
                            let consistent = match (first, reply) {
                                (Reply::NeverHeld { .. }, Reply::NeverHeld { .. }) => true,
                                (Reply::NeverHeld { .. }, Reply::Closed { .. }) => superseded,
                                (Reply::NeverHeld { .. }, _) => false,
                                (_, Reply::NeverHeld { .. }) => false,
                                (
                                    Reply::Stale { .. } | Reply::Closed { .. },
                                    Reply::Granted { .. },
                                ) => false,
                                _ => true,
                            };
                            if !consistent {
                                return Err(format!(
                                    "a duplicate offer was answered {reply:?} after {first:?}"
                                ));
                            }
                        }
                        None => {
                            state.offer_answers.push((key, reply));
                            state.offer_answers.sort();
                        }
                    }
                }
                self.reply(state, from, reply);
            }
            Request::Renew {
                generation,
                epoch,
                deadline,
            } => {
                let now = state.now;
                let reply = match state.daemon.lease {
                    Some(lease)
                        if is_current_grantor(state, generation)
                            && lease.epoch == epoch
                            && lease.generation == generation
                            && now + GUARD < lease.deadline
                            && deadline <= now + MAX_AHEAD =>
                    {
                        if state.finished.contains(&(instance, generation, epoch)) {
                            return Err("a renewal applied to an ended epoch".into());
                        }
                        state.daemon.lease = Some(Lease {
                            deadline: lease.deadline.max(deadline),
                            ..lease
                        });
                        Reply::Renewed { generation, epoch }
                    }
                    _ => Reply::RenewRefused { generation, epoch },
                };
                self.reply(state, from, reply);
            }
            Request::Revoke { generation, epoch } => {
                if !is_current_grantor(state, generation) {
                    self.reply(state, from, Reply::Superseded);
                    return Ok(());
                }
                if self.variant != Variant::RevokeDoesNotClose {
                    state.daemon.closed_through = state.daemon.closed_through.max(epoch);
                    if state.daemon.lease.is_some_and(|lease| lease.epoch <= epoch) {
                        Self::end_lease(state);
                    }
                    for closed in 1..=epoch {
                        let key = (instance, generation, closed);
                        if !state.finished.contains(&key) {
                            state.finished.push(key);
                        }
                    }
                    state.finished.sort();
                } else if state.daemon.lease.is_some_and(|lease| lease.epoch <= epoch) {
                    // The bug: the lease is dropped, the epoch stays open.
                    state.daemon.lease = None;
                }
                let idle =
                    state.daemon.worker.is_none() || self.variant == Variant::ReleaseIgnoresWorker;
                self.reply(
                    state,
                    from,
                    Reply::Released {
                        generation,
                        epoch,
                        idle,
                    },
                );
            }
        }
        Ok(())
    }

    fn engine_handle(
        &self,
        state: &mut State,
        index: usize,
        daemon: u8,
        reply: Reply,
    ) -> Result<(), String> {
        let engine = state.engines[index].clone();
        if engine.daemon != Some(daemon) {
            return Ok(());
        }
        let generation = engine.generation;
        let target = &mut state.engines[index];
        match (engine.state, reply) {
            (EngineState::Quarantine, Reply::Challenge { challenge }) => {
                target.challenge = Some(challenge);
            }
            (EngineState::Quarantine, Reply::Superseded) => {
                target.challenge = None;
            }
            (
                EngineState::Quarantine,
                Reply::ResetReleased {
                    challenge,
                    generation: issued,
                    idle,
                },
            ) if engine.challenge == Some(challenge)
                || self.variant == Variant::ResetIgnoresChallenge =>
            {
                if generation != Some(issued) {
                    target.last_epoch = 0;
                }
                target.generation = Some(issued);
                if idle {
                    target.state = EngineState::Owner;
                }
            }
            (
                EngineState::Offering(offered),
                Reply::Granted {
                    generation: g,
                    epoch,
                },
            ) if Some(g) == generation && epoch == offered => {
                target.state = EngineState::Yielded(offered);
            }
            (
                EngineState::Offering(offered),
                Reply::NeverHeld {
                    generation: g,
                    epoch,
                },
            ) if Some(g) == generation && epoch == offered => {
                target.state = EngineState::Owner;
            }
            (
                EngineState::Offering(offered),
                Reply::Stale {
                    generation: g,
                    epoch,
                },
            ) if Some(g) == generation && epoch == offered => {
                target.state = if self.variant == Variant::NotHeldIsProof {
                    EngineState::Owner
                } else {
                    EngineState::Revoking(offered)
                };
            }
            (
                EngineState::Offering(offered),
                Reply::Closed {
                    generation: g,
                    epoch,
                },
            ) if Some(g) == generation && epoch == offered => {
                target.state = if self.variant == Variant::NotHeldIsProof {
                    EngineState::Owner
                } else {
                    EngineState::Revoking(offered)
                };
            }
            (EngineState::Offering(offered), Reply::Superseded) => {
                target.state = EngineState::Revoking(offered);
            }
            (
                EngineState::Yielded(held),
                Reply::RenewRefused {
                    generation: g,
                    epoch,
                },
            ) if Some(g) == generation && epoch == held => {
                target.state = EngineState::Revoking(held);
            }
            (
                EngineState::Revoking(revoking),
                Reply::Released {
                    generation: g,
                    epoch,
                    idle: true,
                },
            ) if Some(g) == generation && epoch == revoking => {
                target.state = EngineState::Owner;
            }
            // Anything else names another request, generation or epoch, or
            // proves nothing: ignored.
            _ => {}
        }
        Ok(())
    }

    fn daemon_actions(&self, state: &State, out: &mut Vec<(String, Next)>) {
        let daemon = &state.daemon;
        let bounds = self.bounds;
        if !daemon.alive {
            if state.daemon_instances < bounds.daemon_instances {
                let mut next = state.clone();
                next.daemon_instances += 1;
                next.daemon = Daemon::new(next.daemon_instances, state.keys.len() as u8);
                out.push(("daemon restarts".into(), Ok(next)));
            }
            return;
        }
        if bounds.daemon_instances > 1 {
            let mut next = state.clone();
            // As for engines: keep the identity, clear the rest, and drop
            // requests that can never be read. Replies already sent stay
            // readable by their engines.
            let instance = daemon.instance;
            next.daemon = Daemon {
                alive: false,
                ..Daemon::new(instance, 0)
            };
            next.channel.retain(|message| {
                !matches!(message, Message::Request { daemon, .. } if *daemon == instance)
            });
            out.push(("daemon crashes".into(), Ok(next)));
        }
        if bounds.allow_daemon_stall {
            let mut next = state.clone();
            next.daemon.stalled = !daemon.stalled;
            out.push((
                if daemon.stalled {
                    "daemon resumes"
                } else {
                    "daemon stalls"
                }
                .into(),
                Ok(next),
            ));
        }
        if !daemon.running() {
            return;
        }
        // The deadline check, on the clock at the time of the check.
        if let Some(lease) = daemon.lease {
            if state.now + GUARD >= lease.deadline {
                let mut next = state.clone();
                Self::end_lease(&mut next);
                out.push(("daemon reaches deadline − GUARD".into(), Ok(next)));
            }
        }
        // Read the next queued key event, however late.
        if (daemon.key_cursor as usize) < state.keys.len() {
            let mut next = state.clone();
            let index = daemon.key_cursor as usize;
            next.daemon.key_cursor += 1;
            let key = next.keys[index];
            let eligible = daemon.lease.is_some_and(|lease| {
                (index as u8 >= lease.floor || self.variant == Variant::NoEventFloor)
                    && key.stamp + GUARD < lease.deadline
                    && state.now + GUARD < lease.deadline
            });
            if eligible {
                if key.engine_matched {
                    out.push((
                        "daemon matches a key".into(),
                        Err("a key was matched by both IBus and the daemon".into()),
                    ));
                    return;
                }
                next.keys[index].daemon_matched = true;
                if next.daemon.worker.is_none() {
                    let lease = daemon.lease.expect("eligible implies a lease");
                    next.daemon.worker = Some((lease.generation, lease.epoch));
                }
                out.push((
                    "daemon matches a key (output checkpoint passed)".into(),
                    Ok(next),
                ));
            } else {
                out.push(("daemon drops a key".into(), Ok(next)));
            }
        }
        // The output worker writes; it may have stalled since its checkpoint.
        if daemon.worker.is_some() {
            let mut next = state.clone();
            next.daemon.worker = None;
            let owner = state.engines.iter().any(|engine| {
                engine.alive
                    && engine.state == EngineState::Owner
                    && state.name_holder == Some(engine.pid)
            });
            out.push((
                "daemon output worker writes".into(),
                if owner {
                    Err("the daemon wrote output while an IBus engine owns".into())
                } else {
                    Ok(next)
                },
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The smallest model: one engine, one daemon, no faults. Scenarios add
    /// faults to it; each is explored exhaustively within its bounds.
    /// Faults multiply the state count, so they are combined in focused
    /// scenarios rather than all at once.
    const BASE: Bounds = Bounds {
        engine_slots: 1,
        incarnations: 1,
        daemon_instances: 1,
        max_time: 3,
        max_keys: 1,
        max_epochs: 1,
        max_channel: 1,
        max_duplicates: 0,
        max_challenges: 1,
        allow_daemon_stall: false,
        allow_engine_crash: false,
        allow_name_release: false,
    };

    /// `Quick` runs with every `cargo test`, in debug and release and in the
    /// concurrent stress lane, so it stays within a few seconds. `Exhaustive`
    /// is the full search (1.7 to 3.8 million states, about 1 GB, about a
    /// minute in release); its tests are ignored by default and run with
    /// `scripts/test-ownership-model.sh` when ownership code changes.
    #[derive(Clone, Copy)]
    enum Size {
        Quick,
        Exhaustive,
    }

    /// Lost, duplicated, delayed and reordered messages; daemon stalls;
    /// renewals across two epochs.
    fn lossy_channel(size: Size) -> Bounds {
        let quick = Bounds {
            max_channel: 2,
            max_duplicates: 1,
            max_time: 2,
            ..BASE
        };
        match size {
            Size::Quick => quick,
            Size::Exhaustive => Bounds {
                allow_daemon_stall: true,
                max_time: 4,
                max_epochs: 2,
                ..quick
            },
        }
    }

    /// A daemon that stalls, crashes and restarts while keys queue up.
    fn daemon_restart(size: Size) -> Bounds {
        let quick = Bounds {
            daemon_instances: 2,
            allow_daemon_stall: true,
            max_time: 2,
            ..BASE
        };
        match size {
            Size::Quick => quick,
            Size::Exhaustive => Bounds {
                max_keys: 2,
                max_time: 3,
                ..quick
            },
        }
    }

    /// Both sides crash and restart; the engine's pid is reused.
    fn both_restart(size: Size) -> Bounds {
        let quick = Bounds {
            daemon_instances: 2,
            allow_engine_crash: true,
            incarnations: 2,
            max_time: 2,
            max_keys: 0,
            ..BASE
        };
        match size {
            Size::Quick => quick,
            Size::Exhaustive => Bounds {
                allow_daemon_stall: true,
                max_time: 3,
                max_keys: 1,
                ..quick
            },
        }
    }

    /// Key events read late by a stalled daemon, across two epochs.
    fn late_key_events(size: Size) -> Bounds {
        let quick = Bounds {
            max_keys: 2,
            allow_daemon_stall: true,
            ..BASE
        };
        match size {
            Size::Quick => quick,
            Size::Exhaustive => Bounds {
                max_time: 5,
                max_epochs: 2,
                ..quick
            },
        }
    }

    /// Two engine processes taking and giving up the grantor name, with
    /// requests delayed across re-acquisition.
    fn competing_engines(size: Size) -> Bounds {
        let quick = Bounds {
            engine_slots: 2,
            allow_name_release: true,
            max_challenges: 2,
            max_time: 2,
            // Ownership states, not key matching, are this scenario's point;
            // check_state covers them without keys.
            max_keys: 0,
            ..BASE
        };
        match size {
            Size::Quick => quick,
            Size::Exhaustive => Bounds {
                allow_daemon_stall: true,
                max_time: 3,
                max_keys: 1,
                ..quick
            },
        }
    }

    /// Two engine slots whose processes crash and restart with reused pids.
    fn competing_crashes(size: Size) -> Bounds {
        let quick = Bounds {
            engine_slots: 2,
            allow_engine_crash: true,
            incarnations: 2,
            max_time: 2,
            max_keys: 0,
            ..BASE
        };
        match size {
            Size::Quick => quick,
            Size::Exhaustive => Bounds {
                max_challenges: 2,
                max_time: 3,
                max_keys: 1,
                ..quick
            },
        }
    }

    fn assert_safe(bounds: Bounds) {
        match explore(bounds, Variant::Design) {
            Ok(report) => assert!(report.states > 1000, "explored only {}", report.states),
            Err(violation) => panic!(
                "{}\n  {}",
                violation.invariant,
                violation.trace.join("\n  ")
            ),
        }
    }

    #[test]
    fn the_design_survives_a_lossy_channel() {
        assert_safe(lossy_channel(Size::Quick));
    }

    #[test]
    fn the_design_survives_daemon_restarts() {
        assert_safe(daemon_restart(Size::Quick));
    }

    #[test]
    fn the_design_survives_both_sides_restarting() {
        assert_safe(both_restart(Size::Quick));
    }

    #[test]
    fn the_design_never_matches_late_key_events() {
        assert_safe(late_key_events(Size::Quick));
    }

    #[test]
    fn the_design_survives_competing_engines() {
        assert_safe(competing_engines(Size::Quick));
    }

    #[test]
    fn the_design_survives_engine_crashes_with_pid_reuse() {
        assert_safe(competing_crashes(Size::Quick));
    }

    #[test]
    #[ignore = "exhaustive: run with scripts/test-ownership-model.sh"]
    fn exhaustive_lossy_channel() {
        assert_safe(lossy_channel(Size::Exhaustive));
    }

    #[test]
    #[ignore = "exhaustive: run with scripts/test-ownership-model.sh"]
    fn exhaustive_daemon_restarts() {
        assert_safe(daemon_restart(Size::Exhaustive));
    }

    #[test]
    #[ignore = "exhaustive: run with scripts/test-ownership-model.sh"]
    fn exhaustive_both_sides_restarting() {
        assert_safe(both_restart(Size::Exhaustive));
    }

    #[test]
    #[ignore = "exhaustive: run with scripts/test-ownership-model.sh"]
    fn exhaustive_late_key_events() {
        assert_safe(late_key_events(Size::Exhaustive));
    }

    #[test]
    #[ignore = "exhaustive: run with scripts/test-ownership-model.sh"]
    fn exhaustive_competing_engines() {
        assert_safe(competing_engines(Size::Exhaustive));
    }

    #[test]
    #[ignore = "exhaustive: run with scripts/test-ownership-model.sh"]
    fn exhaustive_engine_crashes_with_pid_reuse() {
        assert_safe(competing_crashes(Size::Exhaustive));
    }

    /// Each re-introduced bug is found, so a passing run is not vacuous.
    #[test]
    fn every_known_bug_is_caught() {
        for (variant, bounds) in [
            // The smallest bounds that reach each violation, so this stays
            // quick enough for every test run.
            (
                Variant::OwnerOnDeadline,
                Bounds {
                    max_time: 3,
                    ..lossy_channel(Size::Quick)
                },
            ),
            (Variant::RevokeDoesNotClose, lossy_channel(Size::Quick)),
            (Variant::NotHeldIsProof, lossy_channel(Size::Quick)),
            (Variant::NoEventFloor, late_key_events(Size::Quick)),
            (Variant::ReleaseIgnoresWorker, late_key_events(Size::Quick)),
            // Needs a stale reply in flight while the other engine talks.
            // Breadth-first search reaches the violation long before the
            // full space would be explored.
            (
                Variant::ResetIgnoresChallenge,
                Bounds {
                    max_channel: 2,
                    ..competing_engines(Size::Quick)
                },
            ),
        ] {
            match explore(bounds, variant) {
                Err(violation) => assert!(
                    !violation.invariant.starts_with("state limit"),
                    "{variant:?}: {}",
                    violation.invariant
                ),
                Ok(_) => panic!("{variant:?} was not caught"),
            }
        }
    }
}
