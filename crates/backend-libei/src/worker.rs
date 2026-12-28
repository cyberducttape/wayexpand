//! Thread-affine owner for the libei session.
//!
//! `reis::event::EiEventConverter` is intentionally `!Send`. Construct it,
//! process it, and destroy it on one worker thread; callers receive only this
//! request/reply handle, whose messages are naturally `Send`.

use super::{ConnectCancellation, LibeiError, LibeiOptions, LibeiSession, BACKEND_NAME};
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// Fixed allowance for one worker request: EIS round trips, keymap and
/// device checks, and scheduling.
const WORKER_BASE_DEADLINE: Duration = Duration::from_secs(10);

/// How long a request may take before the worker is presumed stuck. Paced
/// output takes `KEY_EVENT_INTERVAL` a key; four times that covers modifier
/// presses and releases around each character.
fn worker_deadline(keys: usize) -> Duration {
    let keys = u32::try_from(keys).unwrap_or(u32::MAX);
    WORKER_BASE_DEADLINE.saturating_add(
        super::KEY_EVENT_INTERVAL
            .saturating_mul(4)
            .saturating_mul(keys),
    )
}
use wayexpand_core::{
    InjectorCapabilities, InjectorError, KeyEventState, Modifiers, OutputCheckpoint,
    PreflightFailure, TextInjector,
};

type Reply = SyncSender<Result<(), InjectorError>>;
type PreflightReply = SyncSender<Result<(), PreflightFailure>>;

enum SessionCommand {
    Checkpoint(OutputCheckpoint),
    Preflight(String, PreflightReply),
    Erase(String, Reply),
    Insert(String, Reply),
    Replace(String, String, Reply),
    MoveCursor(usize, Reply),
    InjectKey(u32, Reply),
    InjectKeyWithModifiers(u32, Modifiers, Reply),
    InjectKeyEvent(u32, Modifiers, KeyEventState, Reply),
    Shutdown,
}

/// `Send` handle for a libei session that remains owned by its EIS thread.
pub struct LibeiInjector {
    sender: Option<SyncSender<SessionCommand>>,
    worker: Option<JoinHandle<()>>,
    capabilities: InjectorCapabilities,
    status_detail: &'static str,
    output_checkpoint: OutputCheckpoint,
    /// Set when a request times out. Every checkpoint the worker uses also
    /// checks it, so a worker that was slow rather than stuck stops at its
    /// next key instead of finishing an abandoned expansion, possibly into
    /// whatever a replacement session is typing.
    retired: Arc<AtomicBool>,
}

/// The checkpoint the worker actually uses: the caller's, then the
/// retirement flag. The caller's comes first so it keeps owning progress.
fn retirable(checkpoint: OutputCheckpoint, retired: &Arc<AtomicBool>) -> OutputCheckpoint {
    let retired = Arc::clone(retired);
    checkpoint.and(OutputCheckpoint::new(move || {
        if retired.load(Ordering::Acquire) {
            Err("the libei session timed out and was retired".into())
        } else {
            Ok(())
        }
    }))
}

impl LibeiInjector {
    /// Start an EIS-owning thread, negotiate the session there, then return
    /// once its runtime capabilities are known. The thread remains the sole
    /// owner of the non-`Send` event converter until shutdown.
    pub fn connect(options: LibeiOptions) -> Result<Self, LibeiError> {
        Self::connect_with_cancellation(options, ConnectCancellation::default())
    }

    pub fn connect_with_cancellation(
        options: LibeiOptions,
        cancellation: ConnectCancellation,
    ) -> Result<Self, LibeiError> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let retired = Arc::new(AtomicBool::new(false));
        let worker_retired = Arc::clone(&retired);
        let worker = thread::Builder::new()
            .name("wayexpand-libei-session".into())
            .spawn(
                move || match LibeiSession::connect_with_cancellation(options, cancellation) {
                    Ok(mut session) => {
                        let ready = (session.capabilities(), session.status_detail());
                        if ready_sender.send(Ok(ready)).is_err() {
                            session.shutdown();
                            return;
                        }
                        session_loop(&mut session, receiver, &worker_retired);
                        session.shutdown();
                    }
                    Err(error) => {
                        let _ = ready_sender.send(Err(error));
                    }
                },
            )
            .map_err(LibeiError::Connect)?;

        let ((capabilities, status_detail), worker) = await_session_ready(ready_receiver, worker)?;
        Ok(Self {
            sender: Some(sender),
            worker: Some(worker),
            capabilities,
            status_detail,
            output_checkpoint: OutputCheckpoint::default(),
            retired,
        })
    }

    fn call(
        &mut self,
        keys: usize,
        request: impl FnOnce(Reply) -> SessionCommand,
    ) -> Result<(), InjectorError> {
        self.call_with_deadline(worker_deadline(keys), request)
    }

    /// Send one request and wait at most `deadline` for its answer. A worker
    /// that is alive but stuck must not block the daemon: the request then
    /// fails as a transport failure with an uncertain outcome (the caller
    /// discards the expansion and never replays it), and this handle stops
    /// using the worker.
    fn call_with_deadline<E: From<InjectorError>>(
        &mut self,
        deadline: Duration,
        request: impl FnOnce(SyncSender<Result<(), E>>) -> SessionCommand,
    ) -> Result<(), E> {
        let (reply, response) = mpsc::sync_channel(1);
        let Some(sender) = self.sender.as_ref() else {
            return Err(worker_unavailable().into());
        };
        sender
            .send(request(reply))
            .map_err(|_| E::from(worker_unavailable()))?;
        match response.recv_timeout(deadline) {
            Ok(result) => result,
            Err(RecvTimeoutError::Disconnected) => Err(worker_unavailable().into()),
            Err(RecvTimeoutError::Timeout) => {
                // Retiring stops a worker that is still typing at its next
                // key. Closing the channel lets it exit once it is free;
                // later requests fail at once instead of queueing behind it.
                self.retired.store(true, Ordering::Release);
                self.sender = None;
                self.worker = None;
                Err(InjectorError {
                    backend: BACKEND_NAME,
                    message: format!(
                        "the libei session did not answer within {} s; output may be partial",
                        deadline.as_secs()
                    ),
                    retryable: true,
                }
                .into())
            }
        }
    }
}

fn await_session_ready<T>(
    ready_receiver: Receiver<Result<T, LibeiError>>,
    worker: JoinHandle<()>,
) -> Result<(T, JoinHandle<()>), LibeiError> {
    match ready_receiver.recv() {
        Ok(Ok(ready)) => Ok((ready, worker)),
        Ok(Err(error)) => {
            let _ = worker.join();
            Err(error)
        }
        Err(_) => {
            let _ = worker.join();
            Err(LibeiError::Connect(io::Error::other(
                "libei session thread ended before reporting readiness",
            )))
        }
    }
}

impl TextInjector for LibeiInjector {
    fn shutdown(mut self: Box<Self>) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(SessionCommand::Shutdown);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    fn name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn capabilities(&self) -> InjectorCapabilities {
        self.capabilities
    }

    fn status_detail(&self) -> &'static str {
        self.status_detail
    }

    fn preflight_text(&mut self, text: &str) -> Result<(), InjectorError> {
        self.preflight_route(text).map_err(InjectorError::from)
    }

    fn preflight_route(&mut self, text: &str) -> Result<(), PreflightFailure> {
        self.call_with_deadline(worker_deadline(0), |reply| {
            SessionCommand::Preflight(text.to_owned(), reply)
        })
    }

    fn set_output_checkpoint(&mut self, checkpoint: OutputCheckpoint) {
        if let Some(sender) = self.sender.as_ref() {
            let _ = sender.send(SessionCommand::Checkpoint(checkpoint.clone()));
        }
        self.output_checkpoint = checkpoint;
    }

    fn reset_output_progress(&mut self) {
        self.output_checkpoint.reset_progress();
    }

    fn output_progress(&self) -> wayexpand_core::OutputProgress {
        self.output_checkpoint.progress()
    }

    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        let keys = trigger.chars().count();
        self.call(keys, |reply| {
            SessionCommand::Erase(trigger.to_owned(), reply)
        })
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        let keys = text.chars().count();
        self.call(keys, |reply| SessionCommand::Insert(text.to_owned(), reply))
    }

    fn replace(&mut self, trigger: &str, text: &str) -> Result<(), InjectorError> {
        let keys = trigger.chars().count() + text.chars().count();
        self.call(keys, |reply| {
            SessionCommand::Replace(trigger.to_owned(), text.to_owned(), reply)
        })
    }

    fn move_cursor_left(&mut self, count: usize) -> Result<(), InjectorError> {
        self.call(count, |reply| SessionCommand::MoveCursor(count, reply))
    }

    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError> {
        self.call(1, |reply| SessionCommand::InjectKey(keycode, reply))
    }

    fn inject_key_with_modifiers(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
    ) -> Result<(), InjectorError> {
        self.call(1, |reply| {
            SessionCommand::InjectKeyWithModifiers(keycode, modifiers, reply)
        })
    }

    fn inject_key_event(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
        state: KeyEventState,
    ) -> Result<(), InjectorError> {
        self.call(1, |reply| {
            SessionCommand::InjectKeyEvent(keycode, modifiers, state, reply)
        })
    }
}

impl Drop for LibeiInjector {
    fn drop(&mut self) {
        // Closing the command channel asks a healthy worker to close its
        // portal and EIS objects. Do not join in Drop: daemon shutdown wraps
        // explicit shutdown in its own deadline and may have to retire a
        // stalled worker.
        self.sender.take();
    }
}

trait SessionOperations {
    fn set_output_checkpoint(&mut self, checkpoint: OutputCheckpoint);
    fn preflight_route(&mut self, text: &str) -> Result<(), PreflightFailure>;
    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError>;
    fn insert(&mut self, text: &str) -> Result<(), InjectorError>;
    fn replace(&mut self, trigger: &str, text: &str) -> Result<(), InjectorError>;
    fn move_cursor_left(&mut self, count: usize) -> Result<(), InjectorError>;
    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError>;
    fn inject_key_with_modifiers(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
    ) -> Result<(), InjectorError>;
    fn inject_key_event(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
        state: KeyEventState,
    ) -> Result<(), InjectorError>;
}

impl SessionOperations for LibeiSession {
    fn set_output_checkpoint(&mut self, checkpoint: OutputCheckpoint) {
        LibeiSession::set_output_checkpoint(self, checkpoint);
    }

    fn preflight_route(&mut self, text: &str) -> Result<(), PreflightFailure> {
        LibeiSession::preflight_route(self, text)
    }

    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        LibeiSession::erase(self, trigger)
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        LibeiSession::insert(self, text)
    }

    fn replace(&mut self, trigger: &str, text: &str) -> Result<(), InjectorError> {
        LibeiSession::replace(self, trigger, text)
    }

    fn move_cursor_left(&mut self, count: usize) -> Result<(), InjectorError> {
        LibeiSession::move_cursor_left(self, count)
    }

    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError> {
        LibeiSession::inject_key(self, keycode)
    }

    fn inject_key_with_modifiers(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
    ) -> Result<(), InjectorError> {
        LibeiSession::inject_key_with_modifiers(self, keycode, modifiers)
    }

    fn inject_key_event(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
        state: KeyEventState,
    ) -> Result<(), InjectorError> {
        LibeiSession::inject_key_event(self, keycode, modifiers, state)
    }
}

fn session_loop(
    session: &mut impl SessionOperations,
    receiver: Receiver<SessionCommand>,
    retired: &Arc<AtomicBool>,
) {
    session.set_output_checkpoint(retirable(OutputCheckpoint::default(), retired));
    // Pass-through keys this session pressed and has not released. Their
    // releases arrive as separate commands; if the handle times out or is
    // dropped in between, no release can reach this worker, so it releases
    // them itself before the session closes.
    let mut held: Vec<u32> = Vec::new();
    while let Ok(command) = receiver.recv() {
        let (reply, result) = match command {
            SessionCommand::Checkpoint(checkpoint) => {
                session.set_output_checkpoint(retirable(checkpoint, retired));
                continue;
            }
            SessionCommand::Preflight(text, reply) => {
                // A closed reply means the caller gave up waiting.
                let _ = reply.send(session.preflight_route(&text));
                continue;
            }
            SessionCommand::Erase(trigger, reply) => (reply, session.erase(&trigger)),
            SessionCommand::Insert(text, reply) => (reply, session.insert(&text)),
            SessionCommand::Replace(trigger, text, reply) => {
                (reply, session.replace(&trigger, &text))
            }
            SessionCommand::MoveCursor(count, reply) => (reply, session.move_cursor_left(count)),
            SessionCommand::InjectKey(keycode, reply) => (reply, session.inject_key(keycode)),
            SessionCommand::InjectKeyWithModifiers(keycode, modifiers, reply) => {
                (reply, session.inject_key_with_modifiers(keycode, modifiers))
            }
            SessionCommand::InjectKeyEvent(keycode, modifiers, state, reply) => {
                let result = session.inject_key_event(keycode, modifiers, state);
                match state {
                    // A failed press may still have reached the compositor.
                    KeyEventState::Pressed => {
                        if !held.contains(&keycode) {
                            held.push(keycode);
                        }
                    }
                    KeyEventState::Released if result.is_ok() => {
                        held.retain(|key| *key != keycode);
                    }
                    KeyEventState::Released => {}
                }
                (reply, result)
            }
            SessionCommand::Shutdown => break,
        };
        let _ = reply.send(result);
    }
    for keycode in held.into_iter().rev() {
        let _ = session.inject_key_event(keycode, Modifiers::default(), KeyEventState::Released);
    }
}

fn worker_unavailable() -> InjectorError {
    InjectorError {
        backend: BACKEND_NAME,
        message: "the thread-affine libei session is unavailable".into(),
        retryable: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::{
        ffi::OsString,
        os::unix::net::UnixListener,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn a_stuck_worker_times_out_without_blocking_later_calls() {
        let (sender, receiver) = mpsc::sync_channel::<SessionCommand>(1);
        // Alive but stuck: takes the request and never answers.
        let stuck = thread::spawn(move || {
            let held = receiver.recv();
            thread::sleep(Duration::from_millis(500));
            drop(held);
        });
        let mut injector = LibeiInjector {
            sender: Some(sender),
            worker: None,
            capabilities: InjectorCapabilities::default(),
            status_detail: "test",
            output_checkpoint: OutputCheckpoint::default(),
            retired: Arc::new(AtomicBool::new(false)),
        };

        let started = Instant::now();
        let error = injector
            .call_with_deadline(Duration::from_millis(50), |reply| {
                SessionCommand::Insert("x".into(), reply)
            })
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_millis(400));
        assert!(error.retryable);
        assert!(error.message.contains("output may be partial"));

        let started = Instant::now();
        let error = injector
            .call_with_deadline(Duration::from_secs(5), |reply| {
                SessionCommand::Insert("y".into(), reply)
            })
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(error.retryable);
        stuck.join().unwrap();
    }

    /// Types one key per character, checking its checkpoint before each
    /// like the real session.
    struct PacedSession {
        checkpoint: OutputCheckpoint,
        typed: Arc<AtomicUsize>,
    }

    impl SessionOperations for PacedSession {
        fn set_output_checkpoint(&mut self, checkpoint: OutputCheckpoint) {
            self.checkpoint = checkpoint;
        }

        fn preflight_route(&mut self, _: &str) -> Result<(), PreflightFailure> {
            Ok(())
        }

        fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
            for _ in text.chars() {
                self.checkpoint.check().map_err(|message| InjectorError {
                    backend: BACKEND_NAME,
                    message,
                    retryable: false,
                })?;
                self.typed.fetch_add(1, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        }

        fn replace(&mut self, _: &str, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn move_cursor_left(&mut self, _: usize) -> Result<(), InjectorError> {
            Ok(())
        }

        fn inject_key(&mut self, _: u32) -> Result<(), InjectorError> {
            Ok(())
        }

        fn inject_key_with_modifiers(&mut self, _: u32, _: Modifiers) -> Result<(), InjectorError> {
            Ok(())
        }

        fn inject_key_event(
            &mut self,
            _: u32,
            _: Modifiers,
            _: KeyEventState,
        ) -> Result<(), InjectorError> {
            Ok(())
        }
    }

    #[test]
    fn a_timed_out_worker_stops_typing_at_its_next_key_and_exits() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let retired = Arc::new(AtomicBool::new(false));
        let typed = Arc::new(AtomicUsize::new(0));
        let mut session = PacedSession {
            checkpoint: OutputCheckpoint::default(),
            typed: Arc::clone(&typed),
        };
        let worker_retired = Arc::clone(&retired);
        let (exited_sender, exited) = mpsc::channel();
        let worker = thread::spawn(move || {
            session_loop(&mut session, receiver, &worker_retired);
            let _ = exited_sender.send(());
        });
        let mut injector = LibeiInjector {
            sender: Some(sender),
            worker: None,
            capabilities: InjectorCapabilities::default(),
            status_detail: "test",
            output_checkpoint: OutputCheckpoint::default(),
            retired,
        };
        // A caller checkpoint that always passes: only retirement stops it.
        injector.set_output_checkpoint(OutputCheckpoint::new(|| Ok(())));

        // 200 keys at 10 ms take 2 s; the deadline is 50 ms.
        let error = injector
            .call_with_deadline(Duration::from_millis(50), |reply| {
                SessionCommand::Insert("x".repeat(200), reply)
            })
            .unwrap_err();
        assert!(error.message.contains("output may be partial"));
        exited
            .recv_timeout(Duration::from_secs(1))
            .expect("the retired worker should stop typing and exit");
        let stopped_at = typed.load(Ordering::SeqCst);
        assert!(
            stopped_at < 50,
            "kept typing {stopped_at} keys after the timeout"
        );
        worker.join().unwrap();
    }

    /// Records pass-through key events.
    #[derive(Default)]
    struct KeyLog(Arc<std::sync::Mutex<Vec<(u32, KeyEventState)>>>);

    impl SessionOperations for KeyLog {
        fn set_output_checkpoint(&mut self, _: OutputCheckpoint) {}
        fn preflight_route(&mut self, _: &str) -> Result<(), PreflightFailure> {
            Ok(())
        }
        fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }
        fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }
        fn replace(&mut self, _: &str, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }
        fn move_cursor_left(&mut self, _: usize) -> Result<(), InjectorError> {
            Ok(())
        }
        fn inject_key(&mut self, _: u32) -> Result<(), InjectorError> {
            Ok(())
        }
        fn inject_key_with_modifiers(&mut self, _: u32, _: Modifiers) -> Result<(), InjectorError> {
            Ok(())
        }
        fn inject_key_event(
            &mut self,
            keycode: u32,
            _: Modifiers,
            state: KeyEventState,
        ) -> Result<(), InjectorError> {
            self.0.lock().unwrap().push((keycode, state));
            Ok(())
        }
    }

    #[test]
    fn a_closing_worker_releases_pass_through_keys_it_still_holds() {
        const SHIFT: u32 = 42;
        const CTRL: u32 = 29;
        const A: u32 = 30;
        let log = KeyLog::default();
        let events = Arc::clone(&log.0);
        let (sender, receiver) = mpsc::sync_channel(4);
        let worker = thread::spawn(move || {
            let mut session = log;
            session_loop(&mut session, receiver, &Arc::new(AtomicBool::new(false)));
        });
        let send = |keycode, state| {
            let (reply, response) = mpsc::sync_channel(1);
            sender
                .send(SessionCommand::InjectKeyEvent(
                    keycode,
                    Modifiers::default(),
                    state,
                    reply,
                ))
                .unwrap();
            response.recv().unwrap().unwrap();
        };
        send(SHIFT, KeyEventState::Pressed);
        send(CTRL, KeyEventState::Pressed);
        send(A, KeyEventState::Pressed);
        send(A, KeyEventState::Released);
        // The handle goes away between Ctrl's and Shift's press and release.
        drop(sender);
        worker.join().unwrap();
        let events = events.lock().unwrap();
        assert_eq!(
            events[4..],
            [
                (CTRL, KeyEventState::Released),
                (SHIFT, KeyEventState::Released)
            ]
        );
    }

    #[test]
    fn deadlines_cover_the_longest_paced_output() {
        assert_eq!(worker_deadline(0), WORKER_BASE_DEADLINE);
        // 5000 characters at the 12 ms pace take 60 s; the deadline allows
        // four key events per character on top of the base.
        assert!(worker_deadline(5_000) >= Duration::from_secs(60) * 4);
    }

    struct EnvVarGuard {
        name: &'static str,
        previous: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(name: &'static str, value: &std::ffi::OsStr) -> Self {
            let previous = std::env::var_os(name);
            std::env::set_var(name, value);
            Self { name, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(value) = self.previous.take() {
                std::env::set_var(self.name, value);
            } else {
                std::env::remove_var(self.name);
            }
        }
    }

    #[test]
    fn owner_thread_failure_during_startup_is_returned_and_joined() {
        let (ready_sender, ready_receiver) =
            mpsc::sync_channel::<Result<(InjectorCapabilities, &'static str), LibeiError>>(1);
        let worker = thread::spawn(move || {
            let _ = ready_sender.send(Err(LibeiError::Cancelled));
        });
        let error = await_session_ready(ready_receiver, worker).unwrap_err();
        assert!(matches!(error, LibeiError::Cancelled));

        // A panic or early return drops the readiness sender. The caller must
        // get a startup error and reap the already-ended owner thread.
        let (ready_sender, ready_receiver) = mpsc::sync_channel::<Result<(), LibeiError>>(1);
        let worker = thread::spawn(move || drop(ready_sender));
        let error = await_session_ready(ready_receiver, worker).unwrap_err();
        assert!(error
            .to_string()
            .contains("ended before reporting readiness"));
    }

    #[test]
    fn direct_socket_handshake_cancellation_returns_and_joins_the_owner_thread() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = wayexpand_core::short_temp_dir().join(format!(
            "wayexpand-eis-owner-cancel-{}-{nonce}.sock",
            std::process::id()
        ));
        let listener = UnixListener::bind(&path).unwrap();
        let _socket_path = EnvVarGuard::set("LIBEI_SOCKET", path.as_os_str());
        let (accepted_sender, accepted_receiver) = mpsc::sync_channel(1);
        let (release_sender, release_receiver) = mpsc::channel();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            accepted_sender.send(()).unwrap();
            let _ = release_receiver.recv_timeout(Duration::from_secs(2));
            drop(stream);
        });

        let cancellation = ConnectCancellation::default();
        let worker_cancellation = cancellation.clone();
        let canceller = thread::spawn(move || {
            accepted_receiver
                .recv_timeout(Duration::from_secs(1))
                .expect("the owner thread should connect to the test EIS socket");
            worker_cancellation.cancel();
        });
        let started = Instant::now();
        let result =
            LibeiInjector::connect_with_cancellation(LibeiOptions::default(), cancellation);
        let elapsed = started.elapsed();

        assert!(matches!(result, Err(LibeiError::Cancelled)));
        assert!(
            elapsed < Duration::from_secs(1),
            "owner thread startup cancellation took {elapsed:?}"
        );
        canceller.join().unwrap();
        release_sender.send(()).unwrap();
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    struct FailingSession {
        fail_next_insert: bool,
        insert_calls: Arc<AtomicUsize>,
    }

    impl SessionOperations for FailingSession {
        fn set_output_checkpoint(&mut self, _: OutputCheckpoint) {}

        fn preflight_route(&mut self, _: &str) -> Result<(), PreflightFailure> {
            Ok(())
        }

        fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
            self.insert_calls.fetch_add(1, Ordering::Relaxed);
            if std::mem::take(&mut self.fail_next_insert) {
                Err(InjectorError {
                    backend: BACKEND_NAME,
                    message: "injected EIS operation failure".into(),
                    retryable: true,
                })
            } else {
                Ok(())
            }
        }

        fn replace(&mut self, _: &str, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn move_cursor_left(&mut self, _: usize) -> Result<(), InjectorError> {
            Ok(())
        }

        fn inject_key(&mut self, _: u32) -> Result<(), InjectorError> {
            Ok(())
        }

        fn inject_key_with_modifiers(&mut self, _: u32, _: Modifiers) -> Result<(), InjectorError> {
            Ok(())
        }

        fn inject_key_event(
            &mut self,
            _: u32,
            _: Modifiers,
            _: KeyEventState,
        ) -> Result<(), InjectorError> {
            Ok(())
        }
    }

    #[test]
    fn failed_session_operation_is_replied_and_does_not_kill_the_owner_loop() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let insert_calls = Arc::new(AtomicUsize::new(0));
        let mut session = FailingSession {
            fail_next_insert: true,
            insert_calls: Arc::clone(&insert_calls),
        };
        let retired = Arc::new(AtomicBool::new(false));
        let worker = thread::spawn(move || session_loop(&mut session, receiver, &retired));

        let (reply, result) = mpsc::sync_channel(1);
        sender
            .send(SessionCommand::Insert("first".into(), reply))
            .unwrap();
        let error = result
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap_err();
        assert_eq!(error.message, "injected EIS operation failure");

        let (reply, result) = mpsc::sync_channel(1);
        sender
            .send(SessionCommand::Insert("second".into(), reply))
            .unwrap();
        result
            .recv_timeout(Duration::from_secs(1))
            .expect("owner loop should reply after a prior operation failed")
            .unwrap();
        assert_eq!(insert_calls.load(Ordering::Relaxed), 2);

        sender.send(SessionCommand::Shutdown).unwrap();
        worker.join().expect("owner loop should shut down cleanly");
    }
}
