use super::*;
use std::{
    io::{Read, Write},
    os::fd::BorrowedFd,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

struct SignalActionGuard {
    signal: libc::c_int,
    previous: libc::sigaction,
}

impl Drop for SignalActionGuard {
    fn drop(&mut self) {
        // SAFETY: `previous` was returned by sigaction for this signal
        // before the test installed its temporary handler.
        unsafe {
            libc::sigaction(self.signal, &self.previous, std::ptr::null_mut());
        }
    }
}

struct TestKeyboard {
    path: PathBuf,
    reader: UnixStream,
    events: Arc<Mutex<Vec<evdev::InputEvent>>>,
}

impl device::KeyboardDeviceAccess for TestKeyboard {
    fn path(&self) -> &Path {
        &self.path
    }

    fn name(&self) -> Option<&str> {
        self.path.file_name()?.to_str()
    }

    fn as_fd(&self) -> BorrowedFd<'_> {
        self.reader.as_fd()
    }

    fn fetch_events(&mut self, output: &mut Vec<evdev::InputEvent>) -> std::io::Result<()> {
        let mut buffer = [0_u8; 64];
        let _ = self.reader.read(&mut buffer)?;
        output.clear();
        output.extend(std::mem::take(
            &mut *self
                .events
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        ));
        Ok(())
    }
}

struct TestLayoutProvider;

impl KeyboardLayoutProvider for TestLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        Some(KeyboardLayoutSnapshot {
            generation: 1,
            group: 0,
            rules: None,
            model: None,
            layout: None,
            variant: None,
            options: None,
            keymap: None,
            x11_caps_lock_mismatches: Vec::new(),
        })
    }
}

struct DeviceSpecificLayoutProvider;

impl KeyboardLayoutProvider for DeviceSpecificLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        None
    }

    fn has_device_specific_snapshots(&self) -> bool {
        true
    }

    fn snapshot_for_device(&mut self, device_name: &str) -> Option<KeyboardLayoutSnapshot> {
        let (generation, layout) = match device_name {
            "us-keyboard" => (1, "us"),
            "de-keyboard" => (2, "de"),
            _ => return None,
        };
        Some(KeyboardLayoutSnapshot {
            generation,
            group: 0,
            rules: None,
            model: None,
            layout: Some(layout.into()),
            variant: None,
            options: None,
            keymap: None,
            x11_caps_lock_mismatches: Vec::new(),
        })
    }
}

struct MutableLayoutProvider(Arc<Mutex<Option<KeyboardLayoutSnapshot>>>);

impl KeyboardLayoutProvider for MutableLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        self.0.lock().unwrap().clone()
    }
}

fn test_state() -> State {
    let keymap = Keymap::new_from_names(Context::new(0).unwrap(), None, 0).unwrap();
    State::new(keymap)
}

fn source_with_provider(provider: Box<dyn KeyboardLayoutProvider>) -> EvdevSource {
    EvdevSource {
        devices: Vec::new(),
        state: test_state(),
        layout_provider: provider,
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: None,
        layout_available: false,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: vec![HashSet::new()],
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    }
}

#[test]
fn device_specific_layouts_translate_each_captured_keyboard_independently() {
    let mut source = source_with_provider(Box::new(DeviceSpecificLayoutProvider));
    let (us_reader, _us_writer) = UnixStream::pair().unwrap();
    let (de_reader, _de_writer) = UnixStream::pair().unwrap();
    source.devices = vec![
        Box::new(TestKeyboard {
            path: PathBuf::from("/dev/input/us-keyboard"),
            reader: us_reader,
            events: Arc::new(Mutex::new(Vec::new())),
        }),
        Box::new(TestKeyboard {
            path: PathBuf::from("/dev/input/de-keyboard"),
            reader: de_reader,
            events: Arc::new(Mutex::new(Vec::new())),
        }),
    ];
    source.pressed = vec![HashSet::new(), HashSet::new()];
    source.device_layout_states = (0..2).map(|_| DeviceLayoutState::default()).collect();

    // Physical Y key is `y` on US and `z` on German QWERTZ.
    source.translate_for_device(0, evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 1));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('y')));
    source.translate_for_device(0, evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 0));
    source.take_pending_events();
    source.translate_for_device(1, evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 1));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('z')));
}

/// A keyboard whose events carry `CLOCK_BOOTTIME` stamps.
struct BoottimeKeyboard(PathBuf, UnixStream);

impl device::KeyboardDeviceAccess for BoottimeKeyboard {
    fn path(&self) -> &Path {
        &self.0
    }

    fn name(&self) -> Option<&str> {
        None
    }

    fn as_fd(&self) -> BorrowedFd<'_> {
        self.1.as_fd()
    }

    fn fetch_events(&mut self, output: &mut Vec<evdev::InputEvent>) -> std::io::Result<()> {
        output.clear();
        Ok(())
    }

    fn boottime_timestamps(&self) -> bool {
        true
    }
}

const TEST_NOW_NS: u64 = 5_000_000_000;

/// A key event stamped `age` before the test clock's now.
fn key_pressed_ago(code: u16, value: i32, age: Duration) -> evdev::InputEvent {
    let stamp = Duration::from_nanos(TEST_NOW_NS) - age;
    let raw = libc::input_event {
        time: libc::timeval {
            tv_sec: stamp.as_secs() as libc::time_t,
            tv_usec: libc::suseconds_t::from(stamp.subsec_micros() as i32),
        },
        type_: evdev::EventType::KEY.0,
        code,
        value,
    };
    evdev::InputEvent::from(raw)
}

fn stamped_source() -> EvdevSource {
    let mut source = source_with_provider(Box::new(TestLayoutProvider));
    let (reader, _writer) = UnixStream::pair().unwrap();
    source.devices = vec![Box::new(BoottimeKeyboard(
        PathBuf::from("/dev/input/event0"),
        reader,
    ))];
    source.boottime_now = || Some(TEST_NOW_NS);
    source
}

#[test]
fn a_key_read_long_after_it_was_pressed_is_not_matched() {
    let mut source = stamped_source();
    let fresh = Duration::from_millis(900);
    source.translate(key_pressed_ago(30, 1, fresh));
    source.translate(key_pressed_ago(30, 0, fresh));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('a')));

    // Read after a stall: the trigger typed so far ends, nothing is matched.
    let stale = Duration::from_millis(1100);
    source.translate(key_pressed_ago(30, 1, stale));
    assert!(source.keys_held(), "the key is still tracked as held");
    source.translate(key_pressed_ago(30, 2, stale));
    source.translate(key_pressed_ago(30, 0, stale));
    assert_eq!(
        source.take_pending_events(),
        vec![InputEvent::Reset, InputEvent::Reset]
    );
    assert!(!source.keys_held());
    assert_eq!(source.input_diagnostics().stale_key_events_total, 3);
}

#[test]
fn a_stale_repeat_of_a_fresh_press_ends_the_trigger() {
    let mut source = stamped_source();
    // `x` pressed just now, then repeats the daemon read only after a stall:
    // the application received them, so a trigger must not span them.
    source.translate(key_pressed_ago(45, 1, Duration::ZERO));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('x')));
    source.translate(key_pressed_ago(45, 2, Duration::from_millis(1100)));
    assert_eq!(source.take_pending_events(), vec![InputEvent::Reset]);
    source.translate(key_pressed_ago(45, 0, Duration::ZERO));
    assert!(!source.keys_held());
}

#[test]
fn a_stale_modifier_still_counts_for_the_next_fresh_key() {
    let mut source = stamped_source();
    // Shift was pressed before a stall and is still down.
    source.translate(key_pressed_ago(42, 1, Duration::from_secs(3)));
    source.translate(key_pressed_ago(30, 1, Duration::ZERO));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('A')));
}

#[test]
fn a_device_without_boottime_stamps_is_never_judged_stale() {
    let mut source = stamped_source();
    // A wall-clock stamp is far ahead of the boot-time clock.
    source.boottime_now = || Some(1_000);
    source.translate(key_pressed_ago(30, 1, Duration::ZERO));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('a')));
    // A device that did not accept the clock request.
    let mut source = source_with_provider(Box::new(TestLayoutProvider));
    source.boottime_now = || Some(TEST_NOW_NS);
    source.translate(key_pressed_ago(30, 1, Duration::from_secs(4)));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('a')));
    assert_eq!(source.input_diagnostics().stale_key_events_total, 0);
}

#[test]
fn unavailable_layout_provider_fails_closed_but_tracks_physical_keys() {
    let mut source = source_with_provider(Box::new(UnavailableLayoutProvider));
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1));
    assert_eq!(source.take_pending_events(), vec![InputEvent::Reset]);
    assert_eq!(
        source.input_diagnostics(),
        EvdevInputDiagnostics {
            raw_key_events_total: 1,
            layout_unavailable_key_events_total: 1,
            stale_key_events_total: 0,
        }
    );
    assert!(source.keys_held());
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 0));
    assert!(!source.keys_held());
    assert_eq!(source.input_diagnostics().raw_key_events_total, 2);
    assert_eq!(
        source
            .input_diagnostics()
            .layout_unavailable_key_events_total,
        2
    );
    assert!(source.take_pending_events().is_empty());
}

#[test]
fn available_layout_counts_raw_keys_without_exposing_key_values() {
    let mut source = source_with_provider(Box::new(TestLayoutProvider));
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1));

    assert_eq!(
        source.input_diagnostics(),
        EvdevInputDiagnostics {
            raw_key_events_total: 1,
            layout_unavailable_key_events_total: 0,
            stale_key_events_total: 0,
        }
    );
    assert!(source
        .take_pending_events()
        .iter()
        .any(|event| matches!(event, InputEvent::TextChar('a'))));
}

#[test]
fn layout_generation_change_resets_matcher_and_replays_held_modifiers() {
    let snapshot = Arc::new(Mutex::new(Some(KeyboardLayoutSnapshot {
        generation: 1,
        group: 0,
        rules: None,
        model: None,
        layout: Some("us,de".into()),
        variant: None,
        options: None,
        keymap: None,
        x11_caps_lock_mismatches: Vec::new(),
    })));
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(Arc::clone(&snapshot))));
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 42, 1));
    source.take_pending_events();
    *snapshot.lock().unwrap() = Some(KeyboardLayoutSnapshot {
        generation: 2,
        group: 1,
        rules: None,
        model: None,
        layout: Some("us,de".into()),
        variant: None,
        options: None,
        keymap: None,
        x11_caps_lock_mismatches: Vec::new(),
    });
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 1));
    let events = source.take_pending_events();
    assert_eq!(events.first(), Some(&InputEvent::Reset));
    assert!(
        events.contains(&InputEvent::TextChar('Z')),
        "events: {events:?}"
    );
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 42, 0));
}

#[test]
fn keyboard_disconnect_reloads_same_non_default_layout_before_matching() {
    let snapshot = Arc::new(Mutex::new(Some(KeyboardLayoutSnapshot {
        generation: 7,
        group: 0,
        rules: None,
        model: None,
        layout: Some("de".into()),
        variant: None,
        options: None,
        keymap: None,
        x11_caps_lock_mismatches: Vec::new(),
    })));
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(Arc::clone(&snapshot))));
    let (reader_a, _writer_a) = UnixStream::pair().unwrap();
    let (reader_b, _writer_b) = UnixStream::pair().unwrap();
    source.devices = vec![
        Box::new(TestKeyboard {
            path: PathBuf::from("/dev/input/test-a"),
            reader: reader_a,
            events: Arc::new(Mutex::new(Vec::new())),
        }),
        Box::new(TestKeyboard {
            path: PathBuf::from("/dev/input/test-b"),
            reader: reader_b,
            events: Arc::new(Mutex::new(Vec::new())),
        }),
    ];
    source.pressed = vec![HashSet::new(), HashSet::new()];

    // Evdev keycode 21 is the physical Y key; German QWERTZ emits `z`.
    source.translate_for_device(1, evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 1));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('z')));
    source.translate_for_device(1, evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 0));
    source.take_pending_events();

    source.reset_keyboard_state_for_devices(&[0]).unwrap();
    assert_eq!(source.layout_generation, Some(7));
    assert!(source.layout_available);

    source.translate_for_device(0, evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 1));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('z')));
}

#[test]
fn layout_change_preserves_locked_caps_state() {
    let snapshot = Arc::new(Mutex::new(Some(KeyboardLayoutSnapshot {
        generation: 1,
        group: 0,
        rules: None,
        model: Some("pc105".into()),
        layout: Some("us,de".into()),
        variant: Some(",".into()),
        options: None,
        keymap: None,
        x11_caps_lock_mismatches: Vec::new(),
    })));
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(Arc::clone(&snapshot))));
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 58, 1));
    source.take_pending_events();
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 58, 0));
    source.take_pending_events();

    *snapshot.lock().unwrap() = Some(KeyboardLayoutSnapshot {
        generation: 2,
        group: 1,
        rules: None,
        model: Some("pc105".into()),
        layout: Some("us,de".into()),
        variant: Some(",".into()),
        options: None,
        keymap: None,
        x11_caps_lock_mismatches: Vec::new(),
    });
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 1));
    let events = source.take_pending_events();
    assert!(
        events.contains(&InputEvent::TextChar('Z')),
        "events: {events:?}"
    );
}

#[test]
fn eventfd_wakes_the_evdev_poll_and_is_drained() {
    let wake = rustix::event::eventfd(
        0,
        rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
    )
    .unwrap();
    let mut fds = [rustix::event::PollFd::new(
        &wake,
        rustix::event::PollFlags::IN,
    )];
    rustix::io::write(&wake, &1_u64.to_ne_bytes()).unwrap();

    assert!(poll_with_wake(&mut fds, Duration::from_secs(1), Some(&wake)).unwrap());
    assert!(!poll_with_wake(&mut fds, Duration::ZERO, Some(&wake)).unwrap());
}

const SIGNAL_TEST_CHILD_ENV: &str = "WAYEXPAND_EVDEV_SIGNAL_TEST_CHILD";

#[test]
fn a_signal_interrupting_the_poll_is_not_a_device_failure() {
    // Signal dispositions are process-global. Run the actual sigaction
    // manipulation in a one-test child process so it cannot race with
    // unrelated tests in this libtest process.
    let executable = std::env::current_exe().expect("locate evdev unit-test executable");
    let output = std::process::Command::new(executable)
        .args([
            "--ignored",
            "--exact",
            "tests::signal_interrupting_poll_subprocess_worker",
            "--nocapture",
        ])
        .env(SIGNAL_TEST_CHILD_ENV, "1")
        .output()
        .expect("run signal test in an isolated process");
    assert!(
        output.status.success(),
        "isolated signal test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("tests::signal_interrupting_poll_subprocess_worker ... ok"),
        "isolated test worker did not run: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
#[ignore = "helper executed only by the isolated signal test"]
fn signal_interrupting_poll_subprocess_worker() {
    assert_eq!(
        std::env::var(SIGNAL_TEST_CHILD_ENV).as_deref(),
        Ok("1"),
        "run this helper only through the subprocess-isolated parent test"
    );

    extern "C" fn ignore(_: libc::c_int) {}
    // SAFETY: installs a handler that does nothing, without SA_RESTART,
    // so the signal interrupts poll exactly as the daemon's handler does.
    let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = ignore as extern "C" fn(libc::c_int) as usize;
        libc::sigemptyset(&mut action.sa_mask);
        assert_eq!(libc::sigaction(libc::SIGUSR1, &action, &mut previous), 0);
    }
    let previous_handler = previous.sa_sigaction;
    let previous_flags = previous.sa_flags;
    let signal_guard = SignalActionGuard {
        signal: libc::SIGUSR1,
        previous,
    };
    let wake = rustix::event::eventfd(
        0,
        rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
    )
    .unwrap();
    let mut fds = [rustix::event::PollFd::new(
        &wake,
        rustix::event::PollFlags::IN,
    )];
    // SAFETY: pthread_self has no preconditions.
    let target = unsafe { libc::pthread_self() };
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let signaller_done = Arc::clone(&done);
    // Signal until the poll returns, so a signal that lands before poll
    // starts cannot leave the test waiting for the full timeout.
    let signaller = std::thread::spawn(move || {
        while !signaller_done.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(50));
            // SAFETY: the test thread outlives this loop; it joins us.
            unsafe { libc::pthread_kill(target, libc::SIGUSR1) };
        }
    });
    let started = std::time::Instant::now();
    let woken = poll_with_wake(&mut fds, Duration::from_secs(10), Some(&wake));
    done.store(true, std::sync::atomic::Ordering::Release);
    signaller.join().unwrap();
    assert!(!woken.unwrap(), "an interrupted poll reports nothing ready");
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(signal_guard);

    // Confirm the process signal disposition was restored after the poll
    // test instead of leaking the temporary handler into later tests.
    let mut restored: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: a null new-action pointer queries the current disposition.
    assert_eq!(
        unsafe { libc::sigaction(libc::SIGUSR1, std::ptr::null(), &mut restored) },
        0
    );
    assert_eq!(restored.sa_sigaction, previous_handler);
    // Linux may add its private SA_RESTORER bit when returning the action.
    let public_flags = libc::SA_SIGINFO
        | libc::SA_RESTART
        | libc::SA_NODEFER
        | libc::SA_RESETHAND
        | libc::SA_ONSTACK
        | libc::SA_NOCLDSTOP
        | libc::SA_NOCLDWAIT;
    assert_eq!(
        restored.sa_flags & public_flags,
        previous_flags & public_flags
    );
}

#[test]
fn readable_fake_keyboard_events_are_processed_and_disconnect_resets_state() {
    let path = PathBuf::from("/dev/input/test-keyboard");
    let (reader, mut writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut source = EvdevSource {
        devices: vec![Box::new(TestKeyboard {
            path: path.clone(),
            reader,
            events: Arc::clone(&events),
        })],
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: vec![HashSet::new()],
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };

    events
        .lock()
        .unwrap()
        .push(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1));
    writer.write_all(b"event").unwrap();
    source.poll_once(Duration::from_secs(1), false).unwrap();
    assert!(source.keys_held());
    assert!(matches!(
        source.pending.pop_front(),
        Some(InputEvent::Key(_))
    ));
    assert_eq!(source.pending.pop_front(), Some(InputEvent::TextChar('a')));

    let warmed_capacities = POLL_BUFFERS.with(|buffers| {
        let buffers = buffers.borrow();
        (
            buffers.descriptors.capacity(),
            buffers.ready.capacity(),
            buffers.lost.capacity(),
        )
    });
    events
        .lock()
        .unwrap()
        .push(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 0));
    writer.write_all(b"event").unwrap();
    source.poll_once(Duration::from_secs(1), false).unwrap();
    let reused_capacities = POLL_BUFFERS.with(|buffers| {
        let buffers = buffers.borrow();
        (
            buffers.descriptors.capacity(),
            buffers.ready.capacity(),
            buffers.lost.capacity(),
        )
    });
    assert_eq!(reused_capacities, warmed_capacities);

    drop(writer);
    source.poll_once(Duration::from_secs(1), false).unwrap();
    assert!(source.devices.is_empty());
    assert!(!source.keys_held());
    assert_eq!(source.pending.pop_front(), Some(InputEvent::Reset));
}

#[test]
fn output_monitor_observes_physical_input_without_refreshing_devices() {
    let path = PathBuf::from("/dev/input/test-keyboard");
    let (reader, mut writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let events = Arc::new(Mutex::new(vec![evdev::InputEvent::new(
        evdev::EventType::KEY.0,
        30,
        1,
    )]));
    let mut source = EvdevSource {
        devices: vec![Box::new(TestKeyboard {
            path: path.clone(),
            reader,
            events,
        })],
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: vec![HashSet::new()],
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    writer.write_all(b"event").unwrap();

    assert!(source.next_event_during_output(Duration::ZERO).unwrap());
    assert_eq!(source.pending.pop_front(), Some(InputEvent::TextChar('a')));
}

#[test]
fn input_topology_watch_observes_device_node_creation() {
    let directory =
        std::env::temp_dir().join(format!("wayexpand-evdev-topology-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).unwrap();
    let watch = create_topology_watch(&directory).unwrap();

    std::fs::write(directory.join("event-test"), b"device").unwrap();
    let mut poll_fds = [rustix::event::PollFd::new(
        &watch,
        rustix::event::PollFlags::IN,
    )];
    let timeout = rustix::event::Timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    assert_eq!(
        rustix::event::poll(&mut poll_fds, Some(&timeout)).unwrap(),
        1
    );
    assert!(poll_fds[0].revents().contains(rustix::event::PollFlags::IN));
    assert!(drain_topology_events(watch.as_fd()).unwrap());
    assert!(!drain_topology_events(watch.as_fd()).unwrap());

    drop(watch);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn input_topology_watch_invalidation_is_an_error() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-evdev-watch-invalidation-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).unwrap();
    let watch = create_topology_watch(&directory).unwrap();
    std::fs::remove_dir(&directory).unwrap();

    let mut poll_fds = [rustix::event::PollFd::new(
        &watch,
        rustix::event::PollFlags::IN,
    )];
    let timeout = rustix::event::Timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    assert_eq!(
        rustix::event::poll(&mut poll_fds, Some(&timeout)).unwrap(),
        1
    );
    let error = drain_topology_events(watch.as_fd()).unwrap_err();
    assert!(matches!(error, EvdevError::HotplugMonitor(_)));

    drop(watch);
}

fn hotplug_test_source(directory: &std::path::Path) -> (EvdevSource, UnixStream) {
    let topology_watch = create_topology_watch(directory).unwrap();
    let (reader, writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let source = EvdevSource {
        devices: vec![Box::new(TestKeyboard {
            path: PathBuf::from("/dev/input/test-keyboard"),
            reader,
            events: Arc::new(Mutex::new(Vec::new())),
        })],
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: vec![HashSet::new()],
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: Some(topology_watch),
        topology_refresh_pending: false,
    };
    (source, writer)
}

#[test]
fn hotplug_of_a_non_keyboard_node_does_not_interrupt_output() {
    // Headphone jacks, HDMI audio, mice and permission updates churn
    // /dev/input all day. None of them can type, so a long paced
    // replacement must not be cut off partway by them.
    let directory =
        std::env::temp_dir().join(format!("wayexpand-evdev-nonkbd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).unwrap();
    let (mut source, _keyboard_writer) = hotplug_test_source(&directory);

    std::fs::write(directory.join("event-headphone-jack"), b"device").unwrap();
    assert!(!source.next_event_during_output(Duration::ZERO).unwrap());
    assert!(
        !source.topology_refresh_pending,
        "the change was rescanned during output"
    );
    assert_eq!(source.devices.len(), 1);

    drop(source);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn hotplug_that_adds_a_keyboard_interrupts_output() {
    // A newly attached keyboard may already have delivered keys this source
    // never saw, so output must stop.
    let directory =
        std::env::temp_dir().join(format!("wayexpand-evdev-newkbd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).unwrap();
    let (mut source, _keyboard_writer) = hotplug_test_source(&directory);
    let (reader, _new_keyboard_writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    poll::TEST_DISCOVERED_KEYBOARDS.with(|keyboards| {
        keyboards.borrow_mut().push(Box::new(TestKeyboard {
            path: PathBuf::from("/dev/input/test-new-keyboard"),
            reader,
            events: Arc::new(Mutex::new(Vec::new())),
        }))
    });

    std::fs::write(directory.join("event-new-keyboard"), b"device").unwrap();
    assert!(source.next_event_during_output(Duration::ZERO).unwrap());
    assert_eq!(source.devices.len(), 2, "the new keyboard is now monitored");
    assert_eq!(source.pressed.len(), 2);

    drop(source);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn topology_notification_interrupts_before_a_buffered_raw_event_slice() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-evdev-buffered-hotplug-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).unwrap();
    let topology_watch = create_topology_watch(&directory).unwrap();
    let (reader, _writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let mut source = EvdevSource {
        devices: vec![Box::new(TestKeyboard {
            path: PathBuf::from("/dev/input/test-keyboard"),
            reader,
            events: Arc::new(Mutex::new(Vec::new())),
        })],
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: (0..MAX_RAW_EVENTS_PER_SLICE * 4)
            .map(|_| evdev::InputEvent::new(evdev::EventType::SYNCHRONIZATION.0, 0, 0))
            .collect(),
        raw_event_cursor: 0,
        raw_event_device: Some(0),
        pending_lost_devices: Vec::new(),
        pressed: vec![HashSet::new()],
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: Some(topology_watch),
        topology_refresh_pending: false,
    };

    std::fs::write(directory.join("event-new-keyboard"), b"device").unwrap();
    assert!(source.next_event_during_output(Duration::ZERO).unwrap());
    assert!(source.topology_refresh_pending);
    assert_eq!(source.raw_event_cursor, 0, "hotplug wins over raw backlog");

    drop(source);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn buffered_key_activity_interrupts_before_raw_backlog_translation() {
    let (reader, _writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let mut raw_events = (0..MAX_RAW_EVENTS_PER_SLICE * 4)
        .map(|_| evdev::InputEvent::new(evdev::EventType::SYNCHRONIZATION.0, 0, 0))
        .collect::<Vec<_>>();
    raw_events.push(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1));
    let mut source = EvdevSource {
        devices: vec![Box::new(TestKeyboard {
            path: PathBuf::from("/dev/input/test-keyboard"),
            reader,
            events: Arc::new(Mutex::new(Vec::new())),
        })],
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events,
        raw_event_cursor: 0,
        raw_event_device: Some(0),
        pending_lost_devices: Vec::new(),
        pressed: vec![HashSet::new()],
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };

    assert!(source.next_event_during_output(Duration::ZERO).unwrap());
    assert_eq!(
        source.raw_event_cursor, 0,
        "interrupt detection must not translate the backlog"
    );
    assert_eq!(
        source.raw_key_events_total, 0,
        "interrupted key data is not matcher input"
    );
    assert!(source.pending.is_empty());
}

#[test]
fn output_monitor_detects_modifier_activity_without_matcher_input() {
    let path = PathBuf::from("/dev/input/test-keyboard");
    let (reader, mut writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let events = Arc::new(Mutex::new(vec![evdev::InputEvent::new(
        evdev::EventType::KEY.0,
        42, // KEY_LEFTSHIFT
        1,
    )]));
    let mut source = EvdevSource {
        devices: vec![Box::new(TestKeyboard {
            path: path.clone(),
            reader,
            events,
        })],
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: vec![HashSet::new()],
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    writer.write_all(b"event").unwrap();

    assert!(source.next_event_during_output(Duration::ZERO).unwrap());
    assert!(source.pending.is_empty());
    assert!(source.keys_held());
}

#[test]
fn oversized_device_batches_are_translated_in_bounded_slices_without_loss() {
    let path = PathBuf::from("/dev/input/test-keyboard");
    let (reader, mut writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let events = Arc::new(Mutex::new(
        (0..300)
            .map(|index| {
                evdev::InputEvent::new(
                    evdev::EventType::KEY.0,
                    30,
                    if index % 2 == 0 { 1 } else { 0 },
                )
            })
            .collect(),
    ));
    let mut source = EvdevSource {
        devices: vec![Box::new(TestKeyboard {
            path,
            reader,
            events,
        })],
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: vec![HashSet::new()],
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    writer.write_all(b"events").unwrap();

    source.poll_once(Duration::ZERO, false).unwrap();
    assert_eq!(source.raw_event_cursor, MAX_RAW_EVENTS_PER_SLICE);
    let capacity_after_read = source.raw_events.capacity();
    let mut translated = source.pending.drain(..).count();

    while source.has_buffered_raw_events() {
        source.poll_once(Duration::ZERO, false).unwrap();
        translated += source.pending.drain(..).count();
    }

    assert_eq!(translated, 300, "every raw event must be translated");
    assert_eq!(source.raw_events.capacity(), capacity_after_read);
}

#[test]
fn event_slice_budget_does_not_hide_input_waiting_on_another_device() {
    let (reader_a, mut writer_a) = UnixStream::pair().unwrap();
    let (reader_b, mut writer_b) = UnixStream::pair().unwrap();
    reader_a.set_nonblocking(true).unwrap();
    reader_b.set_nonblocking(true).unwrap();
    let noise = Arc::new(Mutex::new(
        (0..MAX_RAW_EVENTS_PER_SLICE)
            .map(|_| evdev::InputEvent::new(evdev::EventType::SYNCHRONIZATION.0, 0, 0))
            .collect(),
    ));
    let key = Arc::new(Mutex::new(vec![evdev::InputEvent::new(
        evdev::EventType::KEY.0,
        30,
        1,
    )]));
    let mut source = EvdevSource {
        devices: vec![
            Box::new(TestKeyboard {
                path: PathBuf::from("/dev/input/test-a"),
                reader: reader_a,
                events: noise,
            }),
            Box::new(TestKeyboard {
                path: PathBuf::from("/dev/input/test-b"),
                reader: reader_b,
                events: key,
            }),
        ],
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: vec![HashSet::new(), HashSet::new()],
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    writer_a.write_all(b"noise").unwrap();
    writer_b.write_all(b"key").unwrap();

    assert!(source.drain_ready(&[0, 1]).unwrap());
    assert!(!source
        .pending
        .iter()
        .any(|event| matches!(event, InputEvent::TextChar(_) | InputEvent::Text(_))));
    source.drain_ready(&[1]).unwrap();
    assert!(source.pending.contains(&InputEvent::TextChar('a')));
}

/// A press on a resolvable key always yields a candidate hotkey chord
/// first (mirroring `backend-input-method`; the engine ignores chords
/// that are not configured as a hotkey) followed by the ordinary
/// matcher action. Returns just the latter, which is what these tests
/// care about.
fn press(state: &mut State, code: u16) -> Option<InputEvent> {
    let event = evdev::InputEvent::new(evdev::EventType::KEY.0, code, 1);
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: std::mem::replace(state, test_state()),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: Vec::new(),
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    source.translate(event);
    *state = std::mem::replace(&mut source.state, test_state());
    assert!(
        matches!(source.pending.pop_front(), Some(InputEvent::Key(_))),
        "expected a candidate hotkey chord to be queued first"
    );
    source.pending.pop_front()
}

#[test]
fn printable_key_becomes_scalar_character_event() {
    let mut state = test_state();
    // KEY_A = 30 in linux/input-event-codes.h.
    assert_eq!(press(&mut state, 30), Some(InputEvent::TextChar('a')));
}

#[test]
fn backspace_key_becomes_backspace_event() {
    let mut state = test_state();
    // KEY_BACKSPACE = 14.
    assert_eq!(press(&mut state, 14), Some(InputEvent::Backspace));
}

/// Delete removes what is after the cursor. Read as typed text it would be
/// counted into a replacement waiting for the key release, which would then
/// erase one character too many.
#[test]
fn forward_delete_ends_the_trigger_instead_of_typing() {
    let mut state = test_state();
    // KEY_DELETE = 111.
    assert_eq!(press(&mut state, 111), Some(InputEvent::Reset));
}

#[test]
fn enter_key_preserves_delimiter_event() {
    let mut state = test_state();
    // KEY_ENTER = 28.
    assert_eq!(press(&mut state, 28), Some(InputEvent::Delimiter('\n')));
}

#[test]
fn auto_repeat_forwards_text_without_a_hotkey_event() {
    let mut state = test_state();
    let event = evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 2);
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: std::mem::replace(&mut state, test_state()),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: Vec::new(),
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    source.translate(event);
    assert_eq!(source.pending.pop_front(), Some(InputEvent::TextChar('a')));
    assert_eq!(source.pending.pop_front(), None);
}

#[test]
fn release_events_do_not_emit_text() {
    let mut state = test_state();
    let event = evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 0);
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: std::mem::replace(&mut state, test_state()),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: Vec::new(),
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    source.translate(event);
    assert_eq!(source.pending.pop_front(), None);
}

#[test]
fn held_keys_are_tracked_until_released() {
    let mut state = test_state();
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: std::mem::replace(&mut state, test_state()),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: Vec::new(),
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    assert!(!source.keys_held());

    // KEY_LEFTSHIFT = 42, KEY_A = 30, KEY_B = 48. Overlapping presses,
    // including a modifier held across ordinary key releases, must all
    // remain visible: injecting while any physical key is down can alter
    // or consume replacement keystrokes.
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 42, 1));
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1));
    assert!(source.keys_held());
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 48, 1));
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 0));
    assert!(source.keys_held(), "the second key is still down");
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 48, 0));
    assert!(source.keys_held(), "left shift is still physically held");
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 42, 0));
    assert!(!source.keys_held());
}

#[test]
fn identical_keycodes_remain_held_across_devices() {
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: Vec::new(),
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    let keyboard_a = 0;
    let keyboard_b = 1;
    let press_a = evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1);
    let press_b = evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1);
    let release_a = evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 0);

    source.translate_for_device(keyboard_a, press_a);
    source.translate_for_device(keyboard_b, press_b);
    source.translate_for_device(keyboard_a, release_a);

    assert!(source.keys_held(), "keyboard B still holds keycode 30");
    assert_eq!(source.pressed[keyboard_b], HashSet::from([30]));
    source
        .reset_keyboard_state_for_devices(&[keyboard_a])
        .unwrap();
    assert!(source.keys_held(), "disconnecting A must not clear B");
}

#[test]
fn surviving_keyboard_modifiers_are_replayed_after_disconnect() {
    let keyboard_a = 0;
    let keyboard_b = 1;
    // Linux evdev keycodes: Left Ctrl, Left Shift, Left Alt, Right Alt.
    let modifiers = [
        (29, Some(&["Control", "Ctrl"][..])),
        (42, Some(&["Shift"][..])),
        (56, Some(&["Mod1", "Alt"][..])),
        // Right Alt / AltGr is layout-dependent: it may be a real Alt
        // modifier or the virtual LevelThree modifier.
        (
            100,
            Some(&["Mod1", "Alt", "Mod5", "LevelThree", "AltGr"][..]),
        ),
    ];

    for (keycode, names) in modifiers {
        let mut source = EvdevSource {
            devices: Vec::new(),
            state: test_state(),
            layout_provider: Box::new(TestLayoutProvider),
            device_layout_states: Vec::new(),
            seeded_locks: Default::default(),
            layout_generation: Some(1),
            layout_available: true,
            raw_key_events_total: 0,
            layout_unavailable_key_events_total: 0,
            stale_key_events_total: 0,
            boottime_now: || None,
            pending: VecDeque::new(),
            raw_events: Vec::new(),
            raw_event_cursor: 0,
            raw_event_device: None,
            pending_lost_devices: Vec::new(),
            pressed: Vec::new(),
            last_device_refresh: Instant::now(),
            wake: None,
            topology_watch: None,
            topology_refresh_pending: false,
        };
        source.translate_for_device(
            keyboard_b,
            evdev::InputEvent::new(evdev::EventType::KEY.0, keycode, 1),
        );
        // A different keyboard has a key held when it disconnects. Its
        // removal must not affect the modifier held on keyboard B.
        source.translate_for_device(
            keyboard_a,
            evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1),
        );
        source.pending.clear();
        source
            .reset_keyboard_state_for_devices(&[keyboard_a])
            .unwrap();

        assert!(
            names.unwrap().iter().any(|name| {
                source
                    .state
                    .mod_name_is_active(
                        name,
                        xkbcommon_rs::xkb_state::StateComponent::MODS_EFFECTIVE,
                    )
                    .unwrap_or(false)
            }),
            "modifier keycode {keycode} was not restored"
        );

        source.translate_for_device(
            keyboard_b,
            evdev::InputEvent::new(evdev::EventType::KEY.0, keycode, 0),
        );
        assert!(
            names.unwrap().iter().all(|name| {
                !source
                    .state
                    .mod_name_is_active(
                        name,
                        xkbcommon_rs::xkb_state::StateComponent::MODS_EFFECTIVE,
                    )
                    .unwrap_or(false)
            }),
            "modifier keycode {keycode} remained active after release"
        );
        assert!(!source.pressed[keyboard_b].contains(&u32::from(keycode)));
    }
}

#[test]
fn quiet_period_rejects_already_queued_input() {
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::from([InputEvent::Text("a".into())]),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: Vec::new(),
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };

    assert!(!source
        .wait_for_input_quiet(Duration::from_millis(40))
        .unwrap());
}

#[test]
fn auto_repeat_does_not_clear_the_held_key() {
    let mut state = test_state();
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: std::mem::replace(&mut state, test_state()),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: Vec::new(),
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1));
    // Value 2 is kernel auto-repeat. It must not be mistaken for a release.
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 2));
    assert!(source.keys_held());
}

#[test]
fn disconnect_resets_held_keys_and_modifier_state() {
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: Vec::new(),
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 29, 1));
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1));
    assert!(source.keys_held());
    source.reset_keyboard_state().unwrap();
    assert!(!source.keys_held());
    assert_eq!(source.pending.pop_back(), Some(InputEvent::Reset));
    source.pending.clear();

    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 30, 1));
    assert!(matches!(
        source.pending.pop_front(),
        Some(InputEvent::Key(_))
    ));
    assert_eq!(source.pending.pop_front(), Some(InputEvent::TextChar('a')));
}

#[test]
fn held_key_at_release_deadline_is_rejected() {
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: vec![HashSet::from([30])],
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    let error = source.wait_for_key_release(Duration::ZERO).unwrap_err();
    assert!(error.message.contains("timed out"));
}

#[test]
fn empty_device_set_is_not_treated_as_a_successful_poll() {
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: Vec::new(),
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };
    assert!(matches!(
        source.poll_once(Duration::ZERO, false),
        Err(EvdevError::AllDevicesLost)
    ));
}

#[test]
fn pending_event_overflow_resets_the_queue_and_accepts_fresh_input() {
    let mut source = EvdevSource {
        devices: Vec::new(),
        state: test_state(),
        layout_provider: Box::new(TestLayoutProvider),
        device_layout_states: Vec::new(),
        seeded_locks: Default::default(),
        layout_generation: Some(1),
        layout_available: true,
        raw_key_events_total: 0,
        layout_unavailable_key_events_total: 0,
        stale_key_events_total: 0,
        boottime_now: || None,
        pending: VecDeque::new(),
        raw_events: Vec::new(),
        raw_event_cursor: 0,
        raw_event_device: None,
        pending_lost_devices: Vec::new(),
        pressed: Vec::new(),
        last_device_refresh: Instant::now(),
        wake: None,
        topology_watch: None,
        topology_refresh_pending: false,
    };

    for _ in 0..=MAX_PENDING_EVENTS {
        source.queue_event(InputEvent::Text("a".into()));
    }

    assert_eq!(source.pending.len(), 1);
    assert_eq!(source.pending.front(), Some(&InputEvent::Reset));

    // Overflow is a synchronization boundary, not a permanent failure:
    // newer input must follow the reset so the daemon can resume matching.
    source.queue_event(InputEvent::Text("recovered".into()));
    assert_eq!(
        source.pending,
        VecDeque::from([InputEvent::Reset, InputEvent::Text("recovered".into())])
    );
}

#[test]
fn compositor_keymap_text_is_used_with_its_active_group() {
    // Sway supplies a compiled keymap instead of RMLVO names. Group 1 of a
    // "us,de" keymap is German, where the physical Y key types `z`.
    let text = Keymap::new_from_names(
        Context::new(0).unwrap(),
        Some(xkbcommon_rs::xkb_keymap::RuleNames {
            rules: Some("evdev".into()),
            model: Some("pc105".into()),
            layout: Some("us,de".into()),
            variant: Some(",".into()),
            options: None,
        }),
        0,
    )
    .unwrap()
    .get_as_string(xkbcommon_rs::KeymapFormat::TextV1)
    .unwrap();
    let snapshot = Arc::new(Mutex::new(Some(KeyboardLayoutSnapshot {
        generation: 7,
        group: 1,
        rules: None,
        model: None,
        layout: None,
        variant: None,
        options: None,
        keymap: Some(Arc::from(text)),
        x11_caps_lock_mismatches: Vec::new(),
    })));
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(Arc::clone(&snapshot))));

    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 1));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('z')));
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 0));
    source.take_pending_events();

    // Switching to group 0 (a new generation) types `y` again.
    if let Some(current) = snapshot.lock().unwrap().as_mut() {
        current.generation = 8;
        current.group = 0;
    }
    source.translate(evdev::InputEvent::new(evdev::EventType::KEY.0, 21, 1));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('y')));
}

/// A keyboard that reports lock LEDs, as the compositor sets them. The LEDs
/// are shared so a test can change them, or fail the read, after startup.
struct LedKeyboard(PathBuf, UnixStream, Arc<Mutex<device::LockLeds>>);

impl LedKeyboard {
    fn boxed(name: &str, leds: device::LockLeds) -> Box<dyn device::KeyboardDeviceAccess> {
        Self::shared(name, Arc::new(Mutex::new(leds)))
    }

    fn shared(
        name: &str,
        leds: Arc<Mutex<device::LockLeds>>,
    ) -> Box<dyn device::KeyboardDeviceAccess> {
        let (reader, _writer) = UnixStream::pair().unwrap();
        Box::new(Self(
            PathBuf::from(format!("/dev/input/{name}")),
            reader,
            leds,
        ))
    }
}

impl device::KeyboardDeviceAccess for LedKeyboard {
    fn path(&self) -> &Path {
        &self.0
    }

    fn name(&self) -> Option<&str> {
        self.0.file_name()?.to_str()
    }

    fn as_fd(&self) -> BorrowedFd<'_> {
        self.1.as_fd()
    }

    fn fetch_events(&mut self, output: &mut Vec<evdev::InputEvent>) -> std::io::Result<()> {
        output.clear();
        Ok(())
    }

    fn lock_leds(&self) -> device::LockLeds {
        *self.2.lock().unwrap()
    }
}

/// A full keyboard with Caps Lock on and Num Lock off.
const CAPS_ON: device::LockLeds = device::LockLeds {
    caps: Some(true),
    num: Some(false),
};
/// No lock LEDs, or LEDs that could not be read.
const NO_LEDS: device::LockLeds = device::LockLeds {
    caps: None,
    num: None,
};
/// A numeric keypad: a Num Lock LED, lit, and no Caps Lock LED.
const KEYPAD_NUM_ON: device::LockLeds = device::LockLeds {
    caps: None,
    num: Some(true),
};
/// A laptop keyboard: a Caps Lock LED, unlit, and no Num Lock LED.
const LAPTOP_CAPS_OFF: device::LockLeds = device::LockLeds {
    caps: Some(false),
    num: None,
};
const KEY_A: u16 = 30;
const KEY_CAPSLOCK: u16 = 58;
const KEY_KP1: u16 = 79;

fn us_layout() -> Arc<Mutex<Option<KeyboardLayoutSnapshot>>> {
    Arc::new(Mutex::new(Some(KeyboardLayoutSnapshot {
        generation: 1,
        group: 0,
        rules: None,
        model: Some("pc105".into()),
        layout: Some("us".into()),
        variant: None,
        options: None,
        keymap: None,
        x11_caps_lock_mismatches: Vec::new(),
    })))
}

fn next_layout_generation(layout: &Arc<Mutex<Option<KeyboardLayoutSnapshot>>>) {
    let mut current = layout.lock().unwrap();
    let snapshot = current.as_mut().unwrap();
    snapshot.generation += 1;
}

fn tap(source: &mut EvdevSource, device: usize, keycode: u16) -> Vec<InputEvent> {
    source.translate_for_device(
        device,
        evdev::InputEvent::new(evdev::EventType::KEY.0, keycode, 1),
    );
    let events = source.take_pending_events();
    source.translate_for_device(
        device,
        evdev::InputEvent::new(evdev::EventType::KEY.0, keycode, 0),
    );
    source.take_pending_events();
    events
}

fn types(source: &mut EvdevSource, device: usize, keycode: u16, expected: char) -> bool {
    let events = tap(source, device, keycode);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, InputEvent::TextChar(_))),
        "no text from key {keycode}: {events:?}"
    );
    events.contains(&InputEvent::TextChar(expected))
}

/// A Caps Lock already on when capture starts produced no key event; the
/// keyboard LED tells. Without it every letter was read in the wrong case,
/// and each later toggle kept the two views inverted.
#[test]
fn caps_lock_on_at_startup_is_taken_from_the_keyboard_led() {
    let layout = us_layout();
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(Arc::clone(&layout))));
    source.devices = vec![LedKeyboard::boxed("kbd", CAPS_ON)];
    assert!(types(&mut source, 0, KEY_A, 'A'));
    // Turning Caps Lock off is tracked from the key, as before.
    tap(&mut source, 0, KEY_CAPSLOCK);
    assert!(types(&mut source, 0, KEY_A, 'a'));
    // A known lock is not read again: a later layout change keeps the
    // tracked state even though this fake LED still says "on".
    next_layout_generation(&layout);
    assert!(types(&mut source, 0, KEY_A, 'a'));
}

#[test]
fn a_keyboard_without_lock_leds_starts_unlocked_as_before() {
    let layout = us_layout();
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(layout)));
    source.devices = vec![LedKeyboard::boxed("kbd", NO_LEDS)];
    assert!(types(&mut source, 0, KEY_A, 'a'));
}

/// Num Lock on at startup: keypad digits are digits, not navigation keys.
#[test]
fn num_lock_on_at_startup_is_taken_from_the_keyboard_led() {
    let layout = us_layout();
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(layout)));
    source.devices = vec![LedKeyboard::boxed(
        "kbd",
        device::LockLeds {
            caps: Some(false),
            num: Some(true),
        },
    )];
    assert!(types(&mut source, 0, KEY_KP1, '1'));
}

/// A keypad exposes Num Lock but no Caps Lock LED. Requiring a Caps Lock
/// LED ignored it.
#[test]
fn a_keyboard_with_only_a_num_lock_led_seeds_num_lock() {
    let layout = us_layout();
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(layout)));
    source.devices = vec![LedKeyboard::boxed("keypad", KEYPAD_NUM_ON)];
    assert!(types(&mut source, 0, KEY_KP1, '1'));
    assert!(types(&mut source, 0, KEY_A, 'a'));
}

/// Each lock comes from a keyboard that has its LED: a laptop keyboard
/// without Num Lock listed first must not hide the keypad's Num Lock, nor
/// the keypad's missing Caps Lock LED the laptop's.
#[test]
fn a_laptop_keyboard_and_an_external_keypad_each_supply_their_own_lock() {
    for order in [[0, 1], [1, 0]] {
        let layout = us_layout();
        let mut source = source_with_provider(Box::new(MutableLayoutProvider(layout)));
        let keyboards = [("laptop", LAPTOP_CAPS_OFF), ("keypad", KEYPAD_NUM_ON)];
        source.devices = order
            .iter()
            .map(|&index| LedKeyboard::boxed(keyboards[index].0, keyboards[index].1))
            .collect();
        source.pressed = vec![HashSet::new(), HashSet::new()];
        assert!(types(&mut source, 0, KEY_KP1, '1'), "order {order:?}");
        assert!(types(&mut source, 0, KEY_A, 'a'), "order {order:?}");
    }
}

/// An LED read that failed at startup leaves that lock unknown, not off for
/// good: the next layout change reads it again.
#[test]
fn a_failed_led_read_is_retried_at_the_next_layout_change() {
    let layout = us_layout();
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(Arc::clone(&layout))));
    let leds = Arc::new(Mutex::new(NO_LEDS));
    source.devices = vec![LedKeyboard::shared("kbd", Arc::clone(&leds))];
    assert!(types(&mut source, 0, KEY_A, 'a'));
    *leds.lock().unwrap() = CAPS_ON;
    next_layout_generation(&layout);
    assert!(types(&mut source, 0, KEY_A, 'A'));
    // Read once: a later change follows the key, not a stale LED.
    tap(&mut source, 0, KEY_CAPSLOCK);
    next_layout_generation(&layout);
    assert!(types(&mut source, 0, KEY_A, 'a'));
}

/// The keyboards present at startup had no lock LEDs; one connected later
/// with Caps Lock lit supplies it. Its unlit LEDs would not count, since a
/// keyboard just connected may not have been synced yet.
#[test]
fn a_keyboard_connected_later_supplies_a_lock_the_first_could_not() {
    let layout = us_layout();
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(layout)));
    source.devices = vec![LedKeyboard::boxed("builtin", NO_LEDS)];
    source.pressed = vec![HashSet::new()];
    assert!(types(&mut source, 0, KEY_A, 'a'));

    poll::TEST_DISCOVERED_KEYBOARDS.with(|keyboards| {
        keyboards.borrow_mut().push(LedKeyboard::boxed(
            "unsynced",
            device::LockLeds {
                caps: Some(false),
                num: Some(false),
            },
        ))
    });
    assert_eq!(source.refresh_devices(), 1);
    assert!(types(&mut source, 0, KEY_A, 'a'));

    poll::TEST_DISCOVERED_KEYBOARDS.with(|keyboards| {
        keyboards
            .borrow_mut()
            .push(LedKeyboard::boxed("external", CAPS_ON))
    });
    assert_eq!(source.refresh_devices(), 1);
    assert!(types(&mut source, 0, KEY_A, 'A'));
    assert!(types(&mut source, 2, KEY_A, 'A'));
}

/// Once a lock is known, a keyboard connected later does not override the
/// state tracked from key events.
#[test]
fn a_keyboard_connected_after_a_lock_is_known_does_not_change_it() {
    let layout = us_layout();
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(layout)));
    source.devices = vec![LedKeyboard::boxed("builtin", LAPTOP_CAPS_OFF)];
    source.pressed = vec![HashSet::new()];
    assert!(types(&mut source, 0, KEY_A, 'a'));
    poll::TEST_DISCOVERED_KEYBOARDS.with(|keyboards| {
        keyboards
            .borrow_mut()
            .push(LedKeyboard::boxed("stale", CAPS_ON))
    });
    assert_eq!(source.refresh_devices(), 1);
    assert!(types(&mut source, 0, KEY_A, 'a'));
}

/// Keyboards disagree at startup: one has not been updated yet. A lit LED
/// is the compositor's doing, so it wins whichever keyboard is listed first.
#[test]
fn conflicting_lock_leds_resolve_to_the_lit_one() {
    for order in [[0, 1], [1, 0]] {
        let layout = us_layout();
        let mut source = source_with_provider(Box::new(MutableLayoutProvider(layout)));
        let keyboards = [
            ("lit", CAPS_ON),
            (
                "unlit",
                device::LockLeds {
                    caps: Some(false),
                    num: Some(false),
                },
            ),
        ];
        source.devices = order
            .iter()
            .map(|&index| LedKeyboard::boxed(keyboards[index].0, keyboards[index].1))
            .collect();
        source.pressed = vec![HashSet::new(), HashSet::new()];
        assert!(types(&mut source, 0, KEY_A, 'A'), "order {order:?}");
    }
}

/// With per-device layouts each keyboard's first state takes its own LEDs,
/// and for a lock it has no LED for, the other keyboards'.
#[test]
fn each_keyboards_first_state_takes_its_own_lock_leds() {
    let mut source = source_with_provider(Box::new(DeviceSpecificLayoutProvider));
    source.devices = vec![
        LedKeyboard::boxed("us-keyboard", CAPS_ON),
        LedKeyboard::boxed(
            "de-keyboard",
            device::LockLeds {
                caps: Some(false),
                num: None,
            },
        ),
    ];
    source.pressed = vec![HashSet::new(), HashSet::new()];
    source.device_layout_states = (0..2).map(|_| DeviceLayoutState::default()).collect();
    assert!(types(&mut source, 0, KEY_A, 'A'));
    assert!(types(&mut source, 1, KEY_A, 'a'));
    // The de keyboard has no Num Lock LED; the us keyboard's (off) applies.
    assert!(!tap(&mut source, 1, KEY_KP1).contains(&InputEvent::TextChar('1')));
}

thread_local! {
    static FAKE_NOW_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn fake_now() -> Option<u64> {
    Some(FAKE_NOW_NS.with(std::cell::Cell::get))
}

/// Advance this test thread's monotonic clock to `at`.
fn clock(at: Duration) {
    FAKE_NOW_NS.with(|now| now.set(at.as_nanos() as u64));
}

fn raw(type_: evdev::EventType, code: u16, value: i32) -> evdev::InputEvent {
    evdev::InputEvent::new(type_.0, code, value)
}

const LED_CAPSL: u16 = 1;
const LED_NUML: u16 = 0;

fn led_on(source: &mut EvdevSource, device: usize, code: u16, lit: bool) {
    source.translate_for_device(device, raw(evdev::EventType::LED, code, i32::from(lit)));
}

fn press_release(source: &mut EvdevSource, device: usize, code: u16) {
    source.translate_for_device(device, raw(evdev::EventType::KEY, code, 1));
    source.translate_for_device(device, raw(evdev::EventType::KEY, code, 0));
}

/// The text a press of `code` on `device` produces at time `at`.
fn typed_at(source: &mut EvdevSource, device: usize, code: u16, at: Duration) -> Vec<InputEvent> {
    clock(at);
    source.take_pending_events();
    press_release(source, device, code);
    source.take_pending_events()
}

fn clocked_source(layout: &str, options: Option<&str>) -> EvdevSource {
    let mut source = source_with_provider(Box::new(MutableLayoutProvider(Arc::new(Mutex::new(
        Some(KeyboardLayoutSnapshot {
            generation: 1,
            group: 0,
            rules: None,
            model: Some("pc105".into()),
            layout: Some(layout.into()),
            variant: None,
            options: options.map(Into::into),
            keymap: None,
            x11_caps_lock_mismatches: Vec::new(),
        }),
    )))));
    source.boottime_now = fake_now;
    clock(Duration::from_secs(100));
    source
}

const S: fn(u64) -> Duration = Duration::from_secs;
const MS: fn(u64) -> Duration = Duration::from_millis;

/// WX-1227-05: a Caps Lock toggle lost in a SYN_DROPPED gap (or set by the
/// compositor) leaves the tracked state wrong; the compositor's LED write
/// corrects it at the next press, as an absolute state, ending the trigger.
#[test]
fn a_lock_change_missed_by_key_events_is_taken_from_the_led() {
    let mut source = clocked_source("us", None);
    assert!(typed_at(&mut source, 0, 30, S(100)).contains(&InputEvent::TextChar('a')));
    led_on(&mut source, 0, LED_CAPSL, true);
    assert!(
        source.take_pending_events().is_empty(),
        "recorded, not applied yet"
    );
    let events = typed_at(&mut source, 0, 30, S(101));
    assert_eq!(events.first(), Some(&InputEvent::Reset), "{events:?}");
    assert!(events.contains(&InputEvent::TextChar('A')), "{events:?}");
    // Consistent again: nothing more is reset.
    let events = typed_at(&mut source, 0, 30, S(102));
    assert!(!events.contains(&InputEvent::Reset), "{events:?}");
    led_on(&mut source, 0, LED_CAPSL, false);
    let events = typed_at(&mut source, 0, 30, S(103));
    assert!(events.contains(&InputEvent::TextChar('a')), "{events:?}");
}

/// The LED writes for lock keys this source saw are not applied again: a
/// quick double press (net off) whose echoes are still settling leaves the
/// tracked state alone.
#[test]
fn the_led_echo_of_a_tracked_lock_key_is_not_applied_twice() {
    let mut source = clocked_source("us", None);
    clock(S(100));
    press_release(&mut source, 0, 58);
    led_on(&mut source, 0, LED_CAPSL, true);
    clock(S(100) + MS(40));
    press_release(&mut source, 0, 58);
    // Only the first echo has arrived when the next letter is typed.
    let events = typed_at(&mut source, 0, 30, S(100) + MS(60));
    assert!(events.contains(&InputEvent::TextChar('a')), "{events:?}");
    led_on(&mut source, 0, LED_CAPSL, false);
    let events = typed_at(&mut source, 0, 30, S(102));
    assert!(events.contains(&InputEvent::TextChar('a')), "{events:?}");
}

/// A change that arrives while the comparison is held back is applied once
/// the hold-back ends, not dropped.
#[test]
fn an_led_change_during_the_hold_back_is_applied_afterwards() {
    let mut source = clocked_source("us", None);
    clock(S(100));
    press_release(&mut source, 0, 58);
    led_on(&mut source, 0, LED_CAPSL, true);
    // Turned off elsewhere 100 ms later.
    led_on(&mut source, 0, LED_CAPSL, false);
    let events = typed_at(&mut source, 0, 30, S(100) + MS(200));
    assert!(
        events.contains(&InputEvent::TextChar('A')),
        "held back: {events:?}"
    );
    let events = typed_at(&mut source, 0, 30, S(100) + MS(700));
    assert!(events.contains(&InputEvent::TextChar('a')), "{events:?}");
}

/// Two keyboards read in index order: the second keyboard's LED echo is
/// read before the first keyboard's Caps Lock press. The press must still
/// count once.
#[test]
fn reading_order_across_keyboards_does_not_invert_a_lock() {
    let mut source = clocked_source("us", None);
    clock(S(100));
    led_on(&mut source, 1, LED_CAPSL, true);
    press_release(&mut source, 0, 58);
    led_on(&mut source, 0, LED_CAPSL, true);
    let events = typed_at(&mut source, 0, 30, S(101));
    assert!(events.contains(&InputEvent::TextChar('A')), "{events:?}");
}

/// With grp_led:caps the Caps Lock LED shows the layout group; it must not
/// be taken as Caps Lock.
#[test]
fn a_caps_led_that_shows_the_layout_group_is_not_taken_as_caps_lock() {
    let mut source = clocked_source("us,de", Some("grp_led:caps"));
    assert!(typed_at(&mut source, 0, 30, S(100)).contains(&InputEvent::TextChar('a')));
    led_on(&mut source, 0, LED_CAPSL, true);
    let events = typed_at(&mut source, 0, 30, S(101));
    assert!(events.contains(&InputEvent::TextChar('a')), "{events:?}");
    assert!(!events.contains(&InputEvent::Reset), "{events:?}");
}

#[test]
fn num_lock_from_the_led_drives_the_keypad() {
    let mut source = clocked_source("us", None);
    typed_at(&mut source, 0, 30, S(100));
    led_on(&mut source, 0, LED_NUML, false);
    let events = typed_at(&mut source, 0, 79, S(101));
    assert!(!events.contains(&InputEvent::TextChar('1')), "{events:?}");
    led_on(&mut source, 0, LED_NUML, true);
    let events = typed_at(&mut source, 0, 79, S(102));
    assert!(events.contains(&InputEvent::TextChar('1')), "{events:?}");
}

/// German layout: Caps Lock from the LED capitalizes umlauts, and Shift and
/// AltGr still apply on top of it.
#[test]
fn a_reconciled_caps_lock_applies_to_umlauts_shift_and_altgr() {
    let mut source = clocked_source("de", None);
    assert!(typed_at(&mut source, 0, 40, S(100)).contains(&InputEvent::TextChar('ä')));
    led_on(&mut source, 0, LED_CAPSL, true);
    let events = typed_at(&mut source, 0, 40, S(101));
    assert!(events.contains(&InputEvent::TextChar('Ä')), "{events:?}");
    clock(S(102));
    source.take_pending_events();
    source.translate(raw(evdev::EventType::KEY, 100, 1));
    press_release(&mut source, 0, 16);
    source.translate(raw(evdev::EventType::KEY, 100, 0));
    let events = source.take_pending_events();
    assert!(events.contains(&InputEvent::TextChar('@')), "{events:?}");
    source.translate(raw(evdev::EventType::KEY, 42, 1));
    press_release(&mut source, 0, 30);
    source.translate(raw(evdev::EventType::KEY, 42, 0));
    let events = source.take_pending_events();
    assert!(events.contains(&InputEvent::TextChar('a')), "{events:?}");
}

/// Without a monotonic clock nothing can be held back safely, so no LED is
/// applied.
#[test]
fn without_a_clock_no_led_is_applied() {
    let mut source = clocked_source("us", None);
    typed_at(&mut source, 0, 30, S(100));
    source.boottime_now = || None;
    led_on(&mut source, 0, LED_CAPSL, true);
    source.take_pending_events();
    press_release(&mut source, 0, 30);
    let events = source.take_pending_events();
    assert!(events.contains(&InputEvent::TextChar('a')), "{events:?}");
}

/// Device-specific states (Sway): Caps Lock pressed on one keyboard changes
/// only that keyboard's state. The LED the compositor writes to the other
/// keyboard is that keyboard's only news of the change, so the first
/// keyboard's hold-back must not suppress it.
#[test]
fn another_keyboards_lock_key_does_not_hold_back_this_keyboards_led() {
    let mut source = source_with_provider(Box::new(DeviceSpecificLayoutProvider));
    source.boottime_now = fake_now;
    let (us_reader, _us_writer) = UnixStream::pair().unwrap();
    let (de_reader, _de_writer) = UnixStream::pair().unwrap();
    source.devices = vec![
        Box::new(TestKeyboard {
            path: PathBuf::from("/dev/input/us-keyboard"),
            reader: us_reader,
            events: Arc::new(Mutex::new(Vec::new())),
        }),
        Box::new(TestKeyboard {
            path: PathBuf::from("/dev/input/de-keyboard"),
            reader: de_reader,
            events: Arc::new(Mutex::new(Vec::new())),
        }),
    ];
    source.pressed = vec![HashSet::new(), HashSet::new()];
    source.device_layout_states = (0..2).map(|_| DeviceLayoutState::default()).collect();
    assert!(typed_at(&mut source, 0, 30, S(100)).contains(&InputEvent::TextChar('a')));
    assert!(typed_at(&mut source, 1, 30, S(100)).contains(&InputEvent::TextChar('a')));

    clock(S(101));
    press_release(&mut source, 0, 58);
    led_on(&mut source, 0, LED_CAPSL, true);
    led_on(&mut source, 1, LED_CAPSL, true);
    let events = typed_at(&mut source, 1, 30, S(101) + MS(50));
    assert!(events.contains(&InputEvent::TextChar('A')), "{events:?}");
    let events = typed_at(&mut source, 0, 30, S(101) + MS(60));
    assert!(events.contains(&InputEvent::TextChar('A')), "{events:?}");
}

/// Missing LED echo: Caps Lock pressed twice, and only the first press's
/// LED write arrives. That write described a state the second press
/// changed, so it is discarded; the tracked state (off) stands.
#[test]
fn an_led_write_from_before_a_newer_lock_key_is_not_evidence() {
    let mut source = clocked_source("us", None);
    clock(S(100));
    press_release(&mut source, 0, 58);
    led_on(&mut source, 0, LED_CAPSL, true);
    clock(S(100) + MS(50));
    press_release(&mut source, 0, 58);
    // The second press's echo (off) never arrives.
    let events = typed_at(&mut source, 0, 30, S(102));
    assert!(events.contains(&InputEvent::TextChar('a')), "{events:?}");
    assert!(!events.contains(&InputEvent::Reset), "{events:?}");
}

/// Interleaved locks: a Caps Lock key does not hold back a Num Lock change
/// made elsewhere right after it.
#[test]
fn a_caps_lock_key_does_not_hold_back_num_lock() {
    let mut source = clocked_source("us", None);
    typed_at(&mut source, 0, 30, S(100));
    led_on(&mut source, 0, LED_NUML, false);
    typed_at(&mut source, 0, 30, S(101));
    clock(S(102));
    press_release(&mut source, 0, 58);
    led_on(&mut source, 0, LED_CAPSL, true);
    led_on(&mut source, 0, LED_NUML, true);
    let events = typed_at(&mut source, 0, 79, S(102) + MS(100));
    assert!(events.contains(&InputEvent::TextChar('1')), "{events:?}");
}

/// Key repeats produce text like presses and are translated under the
/// reconciled lock state.
#[test]
fn a_key_repeat_after_an_external_lock_change_uses_the_led() {
    let mut source = clocked_source("us", None);
    typed_at(&mut source, 0, 30, S(100));
    clock(S(101));
    source.take_pending_events();
    source.translate_for_device(0, raw(evdev::EventType::KEY, 30, 1));
    assert!(source
        .take_pending_events()
        .contains(&InputEvent::TextChar('a')));
    led_on(&mut source, 0, LED_CAPSL, true);
    clock(S(101) + MS(600));
    source.translate_for_device(0, raw(evdev::EventType::KEY, 30, 2));
    let events = source.take_pending_events();
    assert!(events.contains(&InputEvent::TextChar('A')), "{events:?}");
    source.translate_for_device(0, raw(evdev::EventType::KEY, 30, 0));
}
