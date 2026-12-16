//! Ownership messages and their one-line wire format.

use std::fmt;

/// Version of the lease contents and message format.
pub const PROTOCOL_VERSION: u32 = 1;
/// No legitimate message comes close; a longer line is refused unparsed.
const MAX_LINE: usize = 4096;
const PREFIX: &str = "ownership";

/// A validated login-session identity. It becomes a directory and socket
/// name, so nothing else is representable.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionId(String);

impl SessionId {
    pub fn new(id: &str) -> Option<Self> {
        let valid = (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
        valid.then(|| Self(id.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A random single-use value tying a reset to one acquisition of the grantor
/// name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Challenge(pub u128);

impl Challenge {
    pub fn random() -> Result<Self, getrandom::Error> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)?;
        Ok(Self(u128::from_ne_bytes(bytes)))
    }
}

/// The exact window a lease covers, as both trackers name it.
#[derive(Clone, PartialEq, Eq)]
pub struct FocusTarget {
    /// Which tracker produced the window ID; IDs of different trackers never
    /// compare equal.
    pub tracker: String,
    pub window: String,
    pub app_id: String,
}

impl fmt::Debug for FocusTarget {
    // What the user is using stays out of logs.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FocusTarget")
            .field("tracker", &self.tracker)
            .finish_non_exhaustive()
    }
}

/// What an offer asks the daemon to match for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseTerms {
    pub session: SessionId,
    pub focus: FocusTarget,
    /// The keyed configuration fingerprint.
    pub config: String,
}

/// Requests, always from IBus. Every one names the daemon instance it is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Challenge {
        daemon: String,
    },
    Reset {
        daemon: String,
        challenge: Challenge,
    },
    Offer {
        daemon: String,
        generation: u64,
        epoch: u64,
        terms: LeaseTerms,
        deadline_ns: u64,
    },
    Renew {
        daemon: String,
        generation: u64,
        epoch: u64,
        deadline_ns: u64,
    },
    Revoke {
        daemon: String,
        generation: u64,
        epoch: u64,
    },
}

/// Why the daemon refused. Stable, content-free codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Session,
    FocusMismatch,
    FocusInexact,
    OutOfScope,
    ConfigMismatch,
    Expired,
    TooFarAhead,
    Busy,
    Paused,
    OutputDisconnected,
}

impl Refusal {
    const ALL: [Self; 10] = [
        Self::Session,
        Self::FocusMismatch,
        Self::FocusInexact,
        Self::OutOfScope,
        Self::ConfigMismatch,
        Self::Expired,
        Self::TooFarAhead,
        Self::Busy,
        Self::Paused,
        Self::OutputDisconnected,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::FocusMismatch => "focus-mismatch",
            Self::FocusInexact => "focus-inexact",
            Self::OutOfScope => "out-of-scope",
            Self::ConfigMismatch => "config-mismatch",
            Self::Expired => "expired",
            Self::TooFarAhead => "too-far-ahead",
            Self::Busy => "busy",
            Self::Paused => "paused",
            Self::OutputDisconnected => "output-disconnected",
        }
    }

    fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|refusal| refusal.code() == code)
    }
}

/// Replies. Each echoes what it answers, so it matches one request exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Challenge {
        daemon: String,
        challenge: Challenge,
    },
    /// Answers a challenge or reset request that changed nothing.
    /// `unverifiable`: the grantor name could not be checked; retry.
    NotGrantor { daemon: String, unverifiable: bool },
    ResetReleased {
        daemon: String,
        challenge: Challenge,
        generation: u64,
        idle: bool,
    },
    /// The message's generation is not current; it changed nothing.
    Superseded {
        daemon: String,
        generation: u64,
        epoch: u64,
    },
    Granted {
        daemon: String,
        generation: u64,
        epoch: u64,
        deadline_ns: u64,
    },
    /// The epoch was never held and never will be.
    NeverHeld {
        daemon: String,
        generation: u64,
        epoch: u64,
        reason: Refusal,
    },
    /// The epoch may have been held earlier: proves nothing.
    Closed {
        daemon: String,
        generation: u64,
        epoch: u64,
    },
    Renewed {
        daemon: String,
        generation: u64,
        epoch: u64,
    },
    RenewRefused {
        daemon: String,
        generation: u64,
        epoch: u64,
    },
    Released {
        daemon: String,
        generation: u64,
        epoch: u64,
        idle: bool,
    },
}

/// A message that cannot be used. Carries no message content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MessageError {
    #[error("ownership message is malformed")]
    Malformed,
    #[error("ownership protocol version is not supported")]
    Version,
}

/// Percent-encode everything that could end a field or a line.
fn encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.:/@{}".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn decode(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.bytes();
    while let Some(byte) = rest.next() {
        bytes.push(if byte == b'%' {
            let digit = |byte: Option<u8>| char::from(byte?).to_digit(16);
            let (high, low) = (digit(rest.next())?, digit(rest.next())?);
            u8::try_from(high * 16 + low).ok()?
        } else {
            byte
        });
    }
    String::from_utf8(bytes).ok()
}

struct Line(String);

impl Line {
    fn new(verb: &str, daemon: &str) -> Self {
        Self(format!("{PREFIX} {verb} v={PROTOCOL_VERSION}")).field("daemon", daemon)
    }

    fn field(mut self, key: &str, value: impl ToString) -> Self {
        self.0.push(' ');
        self.0.push_str(key);
        self.0.push('=');
        self.0.push_str(&encode(&value.to_string()));
        self
    }

    fn epoch(self, generation: u64, epoch: u64) -> Self {
        self.field("generation", generation).field("epoch", epoch)
    }

    fn challenge(self, challenge: Challenge) -> Self {
        self.field("challenge", format!("{:032x}", challenge.0))
    }
}

/// The fields of one line. Every field must be read exactly once: unknown,
/// repeated and missing ones are all errors.
struct Fields<'a>(Vec<(&'a str, &'a str)>);

impl<'a> Fields<'a> {
    fn parse(line: &'a str) -> Result<(&'a str, Self), MessageError> {
        if line.len() > MAX_LINE {
            return Err(MessageError::Malformed);
        }
        let mut words = line.strip_suffix('\n').unwrap_or(line).split(' ');
        if words.next() != Some(PREFIX) {
            return Err(MessageError::Malformed);
        }
        let verb = words.next().ok_or(MessageError::Malformed)?;
        let mut fields = Self(
            words
                .map(|word| word.split_once('=').ok_or(MessageError::Malformed))
                .collect::<Result<_, _>>()?,
        );
        if fields.number::<u32>("v")? != PROTOCOL_VERSION {
            return Err(MessageError::Version);
        }
        Ok((verb, fields))
    }

    fn raw(&mut self, key: &str) -> Result<&'a str, MessageError> {
        let index = self
            .0
            .iter()
            .position(|(name, _)| *name == key)
            .ok_or(MessageError::Malformed)?;
        Ok(self.0.remove(index).1)
    }

    fn text(&mut self, key: &str) -> Result<String, MessageError> {
        decode(self.raw(key)?)
            .filter(|value| !value.is_empty())
            .ok_or(MessageError::Malformed)
    }

    fn number<T: std::str::FromStr>(&mut self, key: &str) -> Result<T, MessageError> {
        let digits = self.raw(key)?;
        if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(MessageError::Malformed);
        }
        digits.parse().map_err(|_| MessageError::Malformed)
    }

    fn flag(&mut self, key: &str) -> Result<bool, MessageError> {
        self.raw(key)?.parse().map_err(|_| MessageError::Malformed)
    }

    fn challenge(&mut self) -> Result<Challenge, MessageError> {
        let digits = self.raw("challenge")?;
        if digits.len() != 32 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(MessageError::Malformed);
        }
        u128::from_str_radix(digits, 16)
            .map(Challenge)
            .map_err(|_| MessageError::Malformed)
    }

    fn finish(self) -> Result<(), MessageError> {
        self.0
            .is_empty()
            .then_some(())
            .ok_or(MessageError::Malformed)
    }
}

impl Request {
    pub fn to_line(&self) -> String {
        match self {
            Self::Challenge { daemon } => Line::new("challenge", daemon),
            Self::Reset { daemon, challenge } => Line::new("reset", daemon).challenge(*challenge),
            Self::Offer {
                daemon,
                generation,
                epoch,
                terms,
                deadline_ns,
            } => Line::new("offer", daemon)
                .epoch(*generation, *epoch)
                .field("session", terms.session.as_str())
                .field("tracker", &terms.focus.tracker)
                .field("window", &terms.focus.window)
                .field("app", &terms.focus.app_id)
                .field("config", &terms.config)
                .field("deadline_ns", deadline_ns),
            Self::Renew {
                daemon,
                generation,
                epoch,
                deadline_ns,
            } => Line::new("renew", daemon)
                .epoch(*generation, *epoch)
                .field("deadline_ns", deadline_ns),
            Self::Revoke {
                daemon,
                generation,
                epoch,
            } => Line::new("revoke", daemon).epoch(*generation, *epoch),
        }
        .0
    }

    pub fn parse(line: &str) -> Result<Self, MessageError> {
        let (verb, mut fields) = Fields::parse(line)?;
        let daemon = fields.text("daemon")?;
        let request = match verb {
            "challenge" => Self::Challenge { daemon },
            "reset" => Self::Reset {
                daemon,
                challenge: fields.challenge()?,
            },
            "offer" => Self::Offer {
                daemon,
                generation: fields.number("generation")?,
                epoch: fields.number("epoch")?,
                terms: LeaseTerms {
                    session: SessionId::new(&fields.text("session")?)
                        .ok_or(MessageError::Malformed)?,
                    focus: FocusTarget {
                        tracker: fields.text("tracker")?,
                        window: fields.text("window")?,
                        app_id: fields.text("app")?,
                    },
                    config: fields.text("config")?,
                },
                deadline_ns: fields.number("deadline_ns")?,
            },
            "renew" => Self::Renew {
                daemon,
                generation: fields.number("generation")?,
                epoch: fields.number("epoch")?,
                deadline_ns: fields.number("deadline_ns")?,
            },
            "revoke" => Self::Revoke {
                daemon,
                generation: fields.number("generation")?,
                epoch: fields.number("epoch")?,
            },
            _ => return Err(MessageError::Malformed),
        };
        fields.finish()?;
        Ok(request)
    }
}

impl Reply {
    /// The daemon instance that answered.
    pub fn daemon(&self) -> &str {
        match self {
            Self::Challenge { daemon, .. }
            | Self::NotGrantor { daemon, .. }
            | Self::ResetReleased { daemon, .. }
            | Self::Superseded { daemon, .. }
            | Self::Granted { daemon, .. }
            | Self::NeverHeld { daemon, .. }
            | Self::Closed { daemon, .. }
            | Self::Renewed { daemon, .. }
            | Self::RenewRefused { daemon, .. }
            | Self::Released { daemon, .. } => daemon,
        }
    }

    pub fn to_line(&self) -> String {
        match self {
            Self::Challenge { daemon, challenge } => {
                Line::new("challenged", daemon).challenge(*challenge)
            }
            Self::NotGrantor {
                daemon,
                unverifiable,
            } => Line::new("not-grantor", daemon).field("unverifiable", unverifiable),
            Self::ResetReleased {
                daemon,
                challenge,
                generation,
                idle,
            } => Line::new("reset-released", daemon)
                .challenge(*challenge)
                .field("generation", generation)
                .field("idle", idle),
            Self::Superseded {
                daemon,
                generation,
                epoch,
            } => Line::new("superseded", daemon).epoch(*generation, *epoch),
            Self::Granted {
                daemon,
                generation,
                epoch,
                deadline_ns,
            } => Line::new("granted", daemon)
                .epoch(*generation, *epoch)
                .field("deadline_ns", deadline_ns),
            Self::NeverHeld {
                daemon,
                generation,
                epoch,
                reason,
            } => Line::new("never-held", daemon)
                .epoch(*generation, *epoch)
                .field("reason", reason.code()),
            Self::Closed {
                daemon,
                generation,
                epoch,
            } => Line::new("closed", daemon).epoch(*generation, *epoch),
            Self::Renewed {
                daemon,
                generation,
                epoch,
            } => Line::new("renewed", daemon).epoch(*generation, *epoch),
            Self::RenewRefused {
                daemon,
                generation,
                epoch,
            } => Line::new("renew-refused", daemon).epoch(*generation, *epoch),
            Self::Released {
                daemon,
                generation,
                epoch,
                idle,
            } => Line::new("released", daemon)
                .epoch(*generation, *epoch)
                .field("idle", idle),
        }
        .0
    }

    pub fn parse(line: &str) -> Result<Self, MessageError> {
        let (verb, mut fields) = Fields::parse(line)?;
        let daemon = fields.text("daemon")?;
        let reply = match verb {
            "challenged" => Self::Challenge {
                daemon,
                challenge: fields.challenge()?,
            },
            "not-grantor" => Self::NotGrantor {
                daemon,
                unverifiable: fields.flag("unverifiable")?,
            },
            "reset-released" => Self::ResetReleased {
                daemon,
                challenge: fields.challenge()?,
                generation: fields.number("generation")?,
                idle: fields.flag("idle")?,
            },
            _ => {
                let generation = fields.number("generation")?;
                let epoch = fields.number("epoch")?;
                match verb {
                    "superseded" => Self::Superseded {
                        daemon,
                        generation,
                        epoch,
                    },
                    "granted" => Self::Granted {
                        daemon,
                        generation,
                        epoch,
                        deadline_ns: fields.number("deadline_ns")?,
                    },
                    "never-held" => Self::NeverHeld {
                        daemon,
                        generation,
                        epoch,
                        reason: Refusal::parse(fields.raw("reason")?)
                            .ok_or(MessageError::Malformed)?,
                    },
                    "closed" => Self::Closed {
                        daemon,
                        generation,
                        epoch,
                    },
                    "renewed" => Self::Renewed {
                        daemon,
                        generation,
                        epoch,
                    },
                    "renew-refused" => Self::RenewRefused {
                        daemon,
                        generation,
                        epoch,
                    },
                    "released" => Self::Released {
                        daemon,
                        generation,
                        epoch,
                        idle: fields.flag("idle")?,
                    },
                    _ => return Err(MessageError::Malformed),
                }
            }
        };
        fields.finish()?;
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(app_id: &str) -> Request {
        Request::Offer {
            daemon: "42-17".into(),
            generation: 3,
            epoch: 9,
            terms: LeaseTerms {
                session: SessionId::new("c2").unwrap(),
                focus: FocusTarget {
                    tracker: "kwin".into(),
                    window: "{6f1e}".into(),
                    app_id: app_id.into(),
                },
                config: "abc123".into(),
            },
            deadline_ns: u64::MAX,
        }
    }

    #[test]
    fn requests_round_trip_whatever_an_application_calls_itself() {
        for app_id in ["org.kde.konsole", "my term=1\nownership revoke", "端末 %41"] {
            let line = offer(app_id).to_line();
            assert!(!line.contains('\n'));
            assert_eq!(Request::parse(&line), Ok(offer(app_id)));
        }
        for request in [
            Request::Challenge { daemon: "d".into() },
            Request::Reset {
                daemon: "d".into(),
                challenge: Challenge(1),
            },
            Request::Renew {
                daemon: "d".into(),
                generation: 1,
                epoch: 2,
                deadline_ns: 3,
            },
            Request::Revoke {
                daemon: "d".into(),
                generation: 1,
                epoch: 2,
            },
        ] {
            assert_eq!(Request::parse(&request.to_line()), Ok(request));
        }
    }

    #[test]
    fn replies_round_trip() {
        let daemon = || "d".to_owned();
        let (generation, epoch) = (4, 5);
        let mut replies = vec![
            Reply::Challenge {
                daemon: daemon(),
                challenge: Challenge(u128::MAX),
            },
            Reply::NotGrantor {
                daemon: daemon(),
                unverifiable: true,
            },
            Reply::ResetReleased {
                daemon: daemon(),
                challenge: Challenge(0),
                generation,
                idle: false,
            },
            Reply::Superseded {
                daemon: daemon(),
                generation,
                epoch,
            },
            Reply::Granted {
                daemon: daemon(),
                generation,
                epoch,
                deadline_ns: 7,
            },
            Reply::Closed {
                daemon: daemon(),
                generation,
                epoch,
            },
            Reply::Renewed {
                daemon: daemon(),
                generation,
                epoch,
            },
            Reply::RenewRefused {
                daemon: daemon(),
                generation,
                epoch,
            },
            Reply::Released {
                daemon: daemon(),
                generation,
                epoch,
                idle: true,
            },
        ];
        replies.extend(Refusal::ALL.map(|reason| Reply::NeverHeld {
            daemon: daemon(),
            generation,
            epoch,
            reason,
        }));
        for reply in replies {
            assert_eq!(Reply::parse(&reply.to_line()), Ok(reply));
        }
    }

    #[test]
    fn anything_but_the_exact_format_is_refused() {
        let good = "ownership revoke v=1 daemon=d generation=1 epoch=2";
        assert!(Request::parse(good).is_ok());
        for bad in [
            "",
            "ownership",
            "ownership revoke",
            "ownership grab v=1 daemon=d",
            "ownership revoke v=1 daemon=d generation=1",
            "ownership revoke v=1 daemon=d generation=1 epoch=2 extra=1",
            "ownership revoke v=1 daemon=d generation=1 epoch=2 epoch=3",
            "ownership revoke v=1 daemon=d generation=1 epoch=+2",
            "ownership revoke v=1 daemon=d generation=1 epoch=99999999999999999999",
            "ownership revoke v=1 daemon= generation=1 epoch=2",
            "ownership revoke v=1 daemon=%4 generation=1 epoch=2",
            "ownership revoke v=1 daemon=%FF generation=1 epoch=2",
            "ownership  revoke v=1 daemon=d generation=1 epoch=2",
            "ownership reset v=1 daemon=d challenge=12",
        ] {
            assert_eq!(Request::parse(bad), Err(MessageError::Malformed), "{bad}");
        }
        assert_eq!(
            Request::parse(&good.replace("v=1", "v=2")),
            Err(MessageError::Version)
        );
        assert!(Request::parse(&format!("{good}{}", " ".repeat(MAX_LINE))).is_err());
        let traversal = offer("a").to_line().replace("session=c2", "session=..");
        assert!(Request::parse(&traversal).is_err());
    }

    #[test]
    fn debug_output_does_not_name_the_application() {
        assert!(!format!("{:?}", offer("org.secret.App")).contains("secret"));
    }
}
