//! Randomized runs of the production [`Grantor`] and [`Holder`] against each
//! other. `ownership_model` proves the protocol on small bounds; this checks
//! that the code which ships follows it, through the real wire format.

use super::*;

/// xorshift64*: reproducible from the seed in a failure message.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) % bound
    }

    fn one_in(&mut self, bound: u64) -> bool {
        self.below(bound) == 0
    }
}

struct Engine {
    identity: ProcessIdentity,
    grantor: Grantor,
    stalled: bool,
}

struct Daemon {
    instance: String,
    holder: Holder,
    stalled: bool,
    /// An output step past its checkpoint that has not written yet.
    worker: bool,
    /// Key events waiting in the evdev queue: index into `World::keys`.
    queue: Vec<usize>,
}

enum Message {
    Request { from: ProcessIdentity, line: String },
    Reply { to: ProcessIdentity, line: String },
}

struct Key {
    stamp: MonotonicNs,
    matched_by_ibus: bool,
}

#[derive(Default, Debug)]
struct Coverage {
    grants: u32,
    renewals: u32,
    daemon_matches: u32,
    late_keys_dropped: u32,
    releases: u32,
    exits: u32,
    quarantine_exits: u32,
    name_changes: u32,
}

struct World {
    random: Random,
    now: MonotonicNs,
    focus: FocusTarget,
    config: String,
    engines: Vec<Engine>,
    name_holder: Option<ProcessIdentity>,
    daemon: Option<Daemon>,
    processes: u64,
    channel: Vec<Message>,
    keys: Vec<Key>,
    /// No faults: the liveness phase.
    calm: bool,
    /// The focused app is one IBus may offer.
    in_scope: bool,
    coverage: Coverage,
}

fn session() -> SessionId {
    SessionId::new("2").unwrap()
}

impl World {
    fn new(seed: u64) -> Self {
        let mut world = Self {
            random: Random(seed | 1),
            now: 1_000_000_000_000,
            focus: window(0),
            config: "0".into(),
            engines: Vec::new(),
            name_holder: None,
            daemon: None,
            processes: 0,
            channel: Vec::new(),
            keys: Vec::new(),
            calm: false,
            in_scope: true,
            coverage: Coverage::default(),
        };
        world.start_engine();
        world.start_daemon();
        world
    }

    /// Two pids only, so they are reused all the time.
    fn new_identity(&mut self) -> ProcessIdentity {
        self.processes += 1;
        ProcessIdentity {
            pid: (self.processes % 2) as u32,
            start_time: self.processes,
        }
    }

    fn start_engine(&mut self) {
        let identity = self.new_identity();
        self.engines.push(Engine {
            identity,
            grantor: Grantor::new(session()),
            stalled: false,
        });
    }

    fn start_daemon(&mut self) {
        self.processes += 1;
        let instance = format!("daemon-{}", self.processes);
        self.daemon = Some(Daemon {
            holder: Holder::new(instance.clone(), session()),
            instance,
            stalled: false,
            worker: false,
            queue: Vec::new(),
        });
    }

    fn stop_daemon(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            self.coverage.exits += 1;
            // Each engine's pidfd becomes readable, sooner or later; here at
            // once, as later only means a longer wait.
            for engine in &mut self.engines {
                engine.grantor.daemon_exited(&daemon.instance);
            }
        }
    }

    fn owner(&self) -> Option<usize> {
        self.engines
            .iter()
            .position(|engine| engine.grantor.may_match())
    }

    fn send(&mut self, from: ProcessIdentity, request: Option<Request>) {
        let Some(request) = request else { return };
        if !self.calm && self.random.one_in(8) {
            return; // lost
        }
        let line = request.to_line();
        if !self.calm && self.random.one_in(8) {
            self.channel.push(Message::Request {
                from,
                line: line.clone(),
            });
        }
        self.channel.push(Message::Request { from, line });
    }

    fn deliver(&mut self) {
        if self.channel.is_empty() {
            return;
        }
        let position = if self.calm {
            0
        } else {
            self.random.below(self.channel.len() as u64) as usize
        };
        match self.channel.remove(position) {
            Message::Request { from, line } => {
                let alive = self.engines.iter().any(|engine| engine.identity == from);
                let Some(daemon) = self.daemon.as_mut() else {
                    return;
                };
                if daemon.stalled {
                    self.channel.push(Message::Request { from, line });
                    return;
                }
                let peer = Peer {
                    identity: from,
                    name: if !self.calm && self.random.one_in(20) {
                        NameCheck::Unverifiable
                    } else if alive && self.name_holder == Some(from) {
                        NameCheck::Holder
                    } else {
                        NameCheck::NotHolder
                    },
                };
                let context = HolderContext {
                    now: self.now,
                    focus: Some(&self.focus),
                    in_scope: true,
                    config: Some(&self.config),
                    paused: false,
                    output_connected: true,
                    output_idle: !daemon.worker,
                };
                let challenge = Challenge(u128::from(self.random.below(u64::MAX)));
                let request = Request::parse(&line).expect("requests parse");
                let held = daemon.holder.held();
                let reply = daemon.holder.handle(&request, peer, challenge, &context);
                if daemon.holder.held().is_some() && daemon.holder.held() != held {
                    self.coverage.grants += 1;
                }
                if matches!(reply, Some(Reply::Renewed { .. })) {
                    self.coverage.renewals += 1;
                }
                if let Some(reply) = reply {
                    if self.calm || !self.random.one_in(8) {
                        self.channel.push(Message::Reply {
                            to: from,
                            line: reply.to_line(),
                        });
                    }
                }
            }
            Message::Reply { to, line } => {
                if !self.calm && self.random.one_in(8) {
                    self.channel.push(Message::Reply {
                        to,
                        line: line.clone(),
                    });
                }
                let reply = Reply::parse(&line).expect("replies parse");
                if let Some(engine) = self.engines.iter_mut().find(|e| e.identity == to) {
                    let before = engine.grantor.state();
                    engine.grantor.reply(self.now, &reply);
                    if engine.grantor.may_match() {
                        match before {
                            GrantorState::Revoking => self.coverage.releases += 1,
                            GrantorState::Quarantine => self.coverage.quarantine_exits += 1,
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    fn engine_step(&mut self, index: usize) {
        let now = self.now;
        let identity = self.engines[index].identity;
        let instance = self.daemon.as_ref().map(|daemon| daemon.instance.clone());
        let engine = &mut self.engines[index];
        if engine.stalled {
            return;
        }
        match &instance {
            Some(instance) => engine.grantor.daemon_found(instance),
            None => engine.grantor.no_daemon_exists(),
        }
        if self.name_holder.is_none() {
            self.name_holder = Some(identity);
            engine.grantor.name_acquired();
            self.coverage.name_changes += 1;
        }
        let context = OfferContext {
            focus: self.focus.clone(),
            config: self.config.clone(),
            in_scope: self.in_scope,
            surrounding_text: SurroundingTextEvidence::Insufficient,
            idle: true,
        };
        let request = if self.random.one_in(3) {
            engine.grantor.offer(now, context)
        } else if !self.in_scope || (!self.calm && self.random.one_in(10)) {
            // Withdraws if there is anything to withdraw.
            engine
                .grantor
                .withdraw(now)
                .or_else(|| engine.grantor.poll(now))
        } else {
            engine.grantor.poll(now)
        };
        self.send(identity, request);
    }

    fn press_key(&mut self) {
        let matched_by_ibus = self
            .owner()
            .is_some_and(|index| !self.engines[index].stalled);
        self.keys.push(Key {
            stamp: self.now,
            matched_by_ibus,
        });
        let index = self.keys.len() - 1;
        if let Some(daemon) = self.daemon.as_mut() {
            daemon.queue.push(index);
        }
    }

    fn daemon_step(&mut self, seed: u64) {
        let owned = self.owner().is_some();
        let Some(daemon) = self.daemon.as_mut() else {
            return;
        };
        if daemon.stalled {
            return;
        }
        if daemon.worker {
            assert!(!owned, "seed {seed}: the daemon wrote while IBus owned");
            daemon.worker = false;
        }
        let context = HolderContext {
            now: self.now,
            focus: Some(&self.focus),
            in_scope: true,
            config: Some(&self.config),
            paused: false,
            output_connected: true,
            output_idle: !daemon.worker,
        };
        daemon.holder.observe(&context);
        if !daemon.queue.is_empty() {
            let key = &self.keys[daemon.queue.remove(0)];
            if daemon.holder.accepts_event(key.stamp, &context) {
                assert!(
                    !key.matched_by_ibus,
                    "seed {seed}: one key reached both matchers"
                );
                self.coverage.daemon_matches += 1;
                let lease = daemon.holder.held().expect("a lease accepted the key");
                assert!(daemon.holder.permits_output(lease, &context));
                daemon.worker = true;
            } else if daemon.holder.held().is_some() {
                self.coverage.late_keys_dropped += 1;
            }
        }
    }

    fn fault(&mut self) {
        match self.random.below(9) {
            0 => {
                let index = self.random.below(self.engines.len() as u64) as usize;
                let engine = self.engines.remove(index);
                if self.name_holder == Some(engine.identity) {
                    self.name_holder = None;
                }
                self.start_engine();
            }
            1 if self.engines.len() < 2 => self.start_engine(),
            2 => {
                let holder = self.name_holder;
                if let Some(engine) = self
                    .engines
                    .iter_mut()
                    .find(|engine| Some(engine.identity) == holder && !engine.stalled)
                {
                    engine.grantor.name_releasing();
                    self.name_holder = None;
                }
            }
            3 => {
                self.stop_daemon();
                if self.random.one_in(2) {
                    self.start_daemon();
                }
            }
            4 if self.daemon.is_none() => self.start_daemon(),
            5 | 6 => {
                if let Some(daemon) = self.daemon.as_mut() {
                    daemon.stalled = !daemon.stalled;
                }
            }
            7 => {
                let index = self.random.below(self.engines.len() as u64) as usize;
                self.engines[index].stalled = !self.engines[index].stalled;
            }
            _ => {
                self.focus = window(self.random.below(2));
                if self.random.one_in(4) {
                    self.config = self.random.below(2).to_string();
                }
            }
        }
    }

    fn check(&self, seed: u64) {
        let owners = self
            .engines
            .iter()
            .filter(|engine| engine.grantor.may_match())
            .count();
        assert!(owners <= 1, "seed {seed}: two engines own");
        if let Some(index) = self.owner() {
            assert_eq!(
                self.name_holder,
                Some(self.engines[index].identity),
                "seed {seed}: an engine owns without the grantor name"
            );
            if let Some(daemon) = &self.daemon {
                assert_eq!(
                    daemon.holder.held(),
                    None,
                    "seed {seed}: a lease is held while IBus owns"
                );
                assert!(
                    !daemon.worker,
                    "seed {seed}: output is pending while IBus owns"
                );
            }
        }
    }

    fn step(&mut self, seed: u64) {
        match self.random.below(16) {
            0 | 1 => self.now += self.random.below(GUARD),
            2 if !self.calm => self.now += self.random.below(TTL),
            3 | 4 => self.press_key(),
            5..=7 => self.daemon_step(seed),
            8..=10 => {
                let index = self.random.below(self.engines.len() as u64) as usize;
                self.engine_step(index);
            }
            11 if !self.calm && self.random.one_in(3) => self.fault(),
            _ => self.deliver(),
        }
        self.check(seed);
    }
}

fn window(id: u64) -> FocusTarget {
    FocusTarget {
        tracker: "kwin".into(),
        window: id.to_string(),
        app_id: "org.kde.konsole".into(),
    }
}

#[test]
fn at_most_one_side_ever_matches_and_ownership_always_returns() {
    let mut total = Coverage::default();
    for seed in 1..=400 {
        let mut world = World::new(seed * 0x9E37_79B9);
        for _ in 0..2500 {
            world.step(seed);
        }
        // Faults stop: processes run, the window stays, messages arrive.
        world.calm = true;
        for engine in &mut world.engines {
            engine.stalled = false;
        }
        if let Some(daemon) = world.daemon.as_mut() {
            daemon.stalled = false;
        }
        let mut yielded = world.daemon.is_none();
        for _ in 0..3000 {
            world.step(seed);
            yielded |= world
                .engines
                .iter()
                .any(|engine| engine.grantor.state() == GrantorState::Yielded);
        }
        assert!(yielded, "seed {seed}: the daemon never got a lease again");
        // The user leaves the terminal: IBus takes over and keeps it.
        world.in_scope = false;
        for _ in 0..3000 {
            world.step(seed);
        }
        assert!(
            world.owner().is_some(),
            "seed {seed}: IBus never owned again"
        );
        let seen = world.coverage;
        total.grants += seen.grants;
        total.renewals += seen.renewals;
        total.daemon_matches += seen.daemon_matches;
        total.late_keys_dropped += seen.late_keys_dropped;
        total.releases += seen.releases;
        total.exits += seen.exits;
        total.quarantine_exits += seen.quarantine_exits;
        total.name_changes += seen.name_changes;
    }
    // A run that never reaches the interesting states proves nothing.
    for (count, what) in [
        (total.grants, "grants"),
        (total.renewals, "renewals"),
        (total.daemon_matches, "daemon matches"),
        (total.late_keys_dropped, "late keys dropped"),
        (total.releases, "releases"),
        (total.exits, "daemon exits"),
        (total.quarantine_exits, "quarantine exits"),
        (total.name_changes, "name changes"),
    ] {
        assert!(count > 400, "too few {what}: {total:?}");
    }
}

/// Known gap (WE-1217-05), recorded so it cannot be forgotten: IBus receives
/// keys over D-Bus and the daemon's release over the control socket, and
/// nothing orders the two. A key the daemon matched during the lease can
/// still be waiting for a stalled engine when the release arrives, and the
/// engine then matches it as owner. No event boundary closes this yet, so
/// the handoff must stay off. When one is added, this test must fail: turn
/// it into a check that the delayed key is refused.
#[test]
fn a_delayed_ibus_key_can_still_be_matched_twice() {
    let now = 1_000_000_000_000;
    let engine = ProcessIdentity {
        pid: 1,
        start_time: 1,
    };
    let peer = Peer {
        identity: engine,
        name: NameCheck::Holder,
    };
    let focus = window(0);
    let context = |now| HolderContext {
        now,
        focus: Some(&focus),
        in_scope: true,
        config: Some("0"),
        paused: false,
        output_connected: true,
        output_idle: true,
    };
    let mut grantor = Grantor::new(session());
    let mut holder = Holder::new("d".into(), session());
    let mut exchange = |grantor: &mut Grantor, holder: &mut Holder, request: Request, now| {
        let reply = holder
            .handle(&request, peer, Challenge(7), &context(now))
            .expect("addressed to this daemon");
        grantor.reply(now, &reply);
    };
    grantor.name_acquired();
    grantor.daemon_found("d");
    for _ in 0..2 {
        let request = grantor.poll(now).expect("challenge, then reset");
        exchange(&mut grantor, &mut holder, request, now);
    }
    assert!(grantor.may_match());
    let offer = grantor
        .offer(
            now,
            OfferContext {
                focus: focus.clone(),
                config: "0".into(),
                in_scope: true,
                surrounding_text: SurroundingTextEvidence::Insufficient,
                idle: true,
            },
        )
        .expect("an offer");
    exchange(&mut grantor, &mut holder, offer, now);
    assert_eq!(grantor.state(), GrantorState::Yielded);

    // The user types; the daemon matches the key. The IBus engine is
    // stalled, so the same key waits in its D-Bus queue.
    let stamp = now + 10;
    assert!(holder.accepts_event(stamp, &context(now + 20)));
    let ibus_queue = [stamp];

    let revoke = grantor.withdraw(now + 30).expect("a revoke");
    exchange(&mut grantor, &mut holder, revoke, now + 30);
    assert_eq!(holder.held(), None);

    // The engine resumes: the release was handled first, then the queue.
    for _key in ibus_queue {
        assert!(
            grantor.may_match(),
            "the gap is closed: update this test and WE-1217-05"
        );
    }
}
