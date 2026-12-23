//! systemd service watchdog, fed by the daemon's main loop.
//!
//! The units run `Type=simple` with `NotifyAccess=main`, so systemd gives the
//! daemon a notification socket but no watchdog. The daemon turns the
//! watchdog on itself (`WATCHDOG_USEC=`) only when its main loop starts:
//! startup can legitimately wait a long time (a portal consent dialog, a
//! compositor that is not up yet), and arming it there would kill a daemon
//! that is merely waiting for the user. From then on every pass of the main
//! loop, which never sleeps longer than a short poll interval, sends
//! `WATCHDOG=1` at most every [`BEAT_INTERVAL`]. A loop stuck for
//! [`TIMEOUT`] stops the heartbeat; systemd then aborts the daemon and
//! `Restart=on-failure` starts a fresh one. Nothing is replayed: pending
//! replacements live only in the stopped process.
//!
//! The heartbeat comes only from the main loop's own progress, never from a
//! separate thread, so a hung loop cannot keep it alive. Time is measured
//! with the monotonic clock. Without `NOTIFY_SOCKET` (a daemon started by
//! hand or by a test harness) this does nothing.

use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::time::{Duration, Instant};

/// How long the main loop may make no progress before systemd restarts it.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(30);
/// How often a healthy loop reports progress; well inside [`TIMEOUT`].
pub(crate) const BEAT_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) struct Watchdog {
    socket: Option<(UnixDatagram, SocketAddr)>,
    /// When the last heartbeat was attempted, sent or not: a failing socket
    /// is retried at the heartbeat rate, not on every loop pass.
    last_beat: Option<Instant>,
    /// Whether systemd has received `WATCHDOG_USEC=`. Until it has, each
    /// heartbeat attempt sends it again.
    armed: bool,
}

fn notify_socket() -> Option<UnixDatagram> {
    let socket = UnixDatagram::unbound().ok()?;
    // A full or stalled socket must never block the main loop.
    socket.set_nonblocking(true).ok()?;
    Some(socket)
}

impl Watchdog {
    /// The watchdog for systemd's notification socket, if this process was
    /// given one and is the service's main process.
    pub(crate) fn from_env() -> Self {
        let socket = std::env::var_os("NOTIFY_SOCKET")
            .filter(|_| watchdog_pid_is_ours(std::env::var("WATCHDOG_PID").ok().as_deref()))
            .and_then(|path| notify_address(path.to_str()?))
            .and_then(|address| Some((notify_socket()?, address)));
        Self {
            socket,
            last_beat: None,
            armed: false,
        }
    }

    #[cfg(test)]
    fn to(address: SocketAddr) -> Self {
        Self {
            socket: Some((notify_socket().unwrap(), address)),
            last_beat: None,
            armed: false,
        }
    }

    /// Turn the watchdog on with [`TIMEOUT`] and send the first heartbeat.
    pub(crate) fn arm(&mut self, now: Instant) {
        self.last_beat = None;
        self.beat(now);
    }

    /// Report main-loop progress, at most every [`BEAT_INTERVAL`]. Until the
    /// watchdog is armed, each attempt arms it first.
    pub(crate) fn beat(&mut self, now: Instant) {
        if self.socket.is_none()
            || self
                .last_beat
                .is_some_and(|last| now.saturating_duration_since(last) < BEAT_INTERVAL)
        {
            return;
        }
        self.last_beat = Some(now);
        if !self.armed {
            self.armed = self.send(&format!("WATCHDOG_USEC={}", TIMEOUT.as_micros()));
            if !self.armed {
                return;
            }
            tracing::debug!(timeout_s = TIMEOUT.as_secs(), "systemd watchdog armed");
        }
        self.send("WATCHDOG=1");
    }

    fn send(&self, message: &str) -> bool {
        let Some((socket, address)) = &self.socket else {
            return false;
        };
        match socket.send_to_addr(message.as_bytes(), address) {
            Ok(_) => true,
            Err(error) => {
                tracing::debug!(%error, "systemd notification could not be sent");
                false
            }
        }
    }
}

/// `NOTIFY_SOCKET` is a filesystem path, or an abstract name after `@`.
fn notify_address(value: &str) -> Option<SocketAddr> {
    if let Some(name) = value.strip_prefix('@') {
        return SocketAddr::from_abstract_name(name.as_bytes()).ok();
    }
    value
        .starts_with('/')
        .then(|| SocketAddr::from_pathname(value).ok())
        .flatten()
}

/// systemd names the process the watchdog is meant for when it is not the
/// one it started; another process's watchdog is not ours to feed.
fn watchdog_pid_is_ours(watchdog_pid: Option<&str>) -> bool {
    watchdog_pid.is_none_or(|pid| pid.trim().parse::<u32>().ok() == Some(std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listener(tag: &str) -> (UnixDatagram, SocketAddr) {
        let name = format!("wayexpand-watchdog-test-{}-{tag}", std::process::id());
        let address = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let socket = UnixDatagram::bind_addr(&address).unwrap();
        socket.set_nonblocking(true).unwrap();
        (socket, address)
    }

    fn received(socket: &UnixDatagram) -> Vec<String> {
        let mut messages = Vec::new();
        let mut buffer = [0u8; 256];
        while let Ok(length) = socket.recv(&mut buffer) {
            messages.push(String::from_utf8_lossy(&buffer[..length]).into_owned());
        }
        messages
    }

    #[test]
    fn arming_enables_the_watchdog_and_beats_are_rate_limited() {
        let (socket, address) = listener("rate");
        let mut watchdog = Watchdog::to(address);
        let start = Instant::now();
        watchdog.arm(start);
        assert_eq!(
            received(&socket),
            [
                format!("WATCHDOG_USEC={}", TIMEOUT.as_micros()),
                "WATCHDOG=1".to_owned()
            ]
        );
        // A busy loop passes many times a second; systemd hears from it
        // only every BEAT_INTERVAL.
        for millis in [1, 250, 4_999] {
            watchdog.beat(start + Duration::from_millis(millis));
        }
        assert!(received(&socket).is_empty());
        watchdog.beat(start + BEAT_INTERVAL);
        assert_eq!(received(&socket), ["WATCHDOG=1"]);
        assert!(BEAT_INTERVAL * 3 < TIMEOUT);
    }

    #[test]
    fn notify_socket_addresses_and_watchdog_pid_are_parsed() {
        assert!(notify_address("/run/user/1000/systemd/notify").is_some());
        assert!(notify_address("@/org/freedesktop/systemd1/notify/1").is_some());
        assert!(notify_address("relative/path").is_none());
        assert!(notify_address("").is_none());
        let ours = std::process::id().to_string();
        assert!(watchdog_pid_is_ours(None));
        assert!(watchdog_pid_is_ours(Some(&ours)));
        assert!(!watchdog_pid_is_ours(Some("1")));
        assert!(!watchdog_pid_is_ours(Some("not a pid")));
    }

    #[test]
    fn without_a_socket_nothing_is_sent_and_nothing_fails() {
        let mut watchdog = Watchdog {
            socket: None,
            last_beat: None,
            armed: false,
        };
        watchdog.arm(Instant::now());
        watchdog.beat(Instant::now() + TIMEOUT);
        assert!(watchdog.last_beat.is_none());
    }

    #[test]
    fn a_failed_arming_is_retried_at_the_heartbeat_rate() {
        // Nobody listens yet: sends fail without blocking.
        let name = format!("wayexpand-watchdog-test-{}-late", std::process::id());
        let address = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let mut watchdog = Watchdog::to(address);
        let start = Instant::now();
        watchdog.arm(start);
        assert!(!watchdog.armed);
        // Failures are rate-limited like successes.
        watchdog.beat(start + Duration::from_millis(250));
        assert_eq!(watchdog.last_beat, Some(start));
        // Once systemd's socket answers, the next attempt arms and beats.
        let socket =
            UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes()).unwrap())
                .unwrap();
        socket.set_nonblocking(true).unwrap();
        watchdog.beat(start + BEAT_INTERVAL);
        assert!(watchdog.armed);
        assert_eq!(
            received(&socket),
            [
                format!("WATCHDOG_USEC={}", TIMEOUT.as_micros()),
                "WATCHDOG=1".to_owned()
            ]
        );
    }
}
