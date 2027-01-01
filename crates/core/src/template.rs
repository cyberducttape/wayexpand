use crate::SensitiveText;
use std::{
    collections::{BTreeMap, HashMap},
    env,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use thiserror::Error;
use unicode_segmentation::UnicodeSegmentation;

/// How deeply `{{snippet:...}}` includes may nest.
use crate::limits::MAX_RENDERED_BYTES;

pub(crate) const MAX_INCLUDE_DEPTH: usize = 8;
const MAX_RENDER_INCLUDE_VISITS: usize = 4_096;
const MAX_RENDER_OPERATIONS: usize = 100_000;
const MAX_RENDER_DURATION: Duration = Duration::from_millis(100);
static SYSTEM_USERNAME: OnceLock<String> = OnceLock::new();

struct RenderBudget {
    remaining_include_visits: usize,
    remaining_operations: usize,
    deadline: Option<Instant>,
    included_cursor_cache: HashMap<String, bool>,
}

impl RenderBudget {
    fn new() -> Self {
        Self::with_deadline(Some(Instant::now() + MAX_RENDER_DURATION))
    }

    fn for_validation() -> Self {
        // Configuration validity must not depend on machine speed or load.
        // Validation still uses the same deterministic operation and include
        // limits as rendering, but only runtime/preview work has a deadline.
        Self::with_deadline(None)
    }

    fn with_deadline(deadline: Option<Instant>) -> Self {
        Self {
            remaining_include_visits: MAX_RENDER_INCLUDE_VISITS,
            remaining_operations: MAX_RENDER_OPERATIONS,
            deadline,
            included_cursor_cache: HashMap::new(),
        }
    }

    fn operation(&mut self) -> Result<(), TemplateError> {
        if self.remaining_operations == 0
            || self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(TemplateError::RenderBudgetExceeded);
        }
        self.remaining_operations -= 1;
        Ok(())
    }

    fn include_visit(&mut self) -> Result<(), TemplateError> {
        self.operation()?;
        if self.remaining_include_visits == 0 {
            return Err(TemplateError::RenderBudgetExceeded);
        }
        self.remaining_include_visits -= 1;
        Ok(())
    }
}

/// Reads the clipboard for `{{clipboard}}`. Called only while rendering a
/// snippet that uses the variable; `None` means it could not be read.
#[derive(Clone)]
pub struct ClipboardReader(pub Arc<dyn Fn() -> Option<String> + Send + Sync>);

impl std::fmt::Debug for ClipboardReader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ClipboardReader")
    }
}

/// Asks the host to start reading the clipboard ahead of time because the
/// typed text can only be completed into a `{{clipboard}}` snippet. The host
/// must keep the value only for that imminent render (see the daemon).
#[derive(Clone)]
pub struct ClipboardPrefetch(pub Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for ClipboardPrefetch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ClipboardPrefetch")
    }
}

/// Static snippet replacements for `{{snippet:TRIGGER}}`, keyed by trigger
/// and alias. All keys of one snippet share a single `Arc<str>`, so aliases
/// cost a pointer rather than another copy of a (possibly large) replacement.
pub type SnippetLibrary = HashMap<String, Arc<str>>;

/// Values a template may read. Variables have different trust levels: the
/// built-ins are always available, `{{env:NAME}}` only reads names the user
/// allowlisted, `{{snippet:...}}` only includes other static snippets, and
/// `{{clipboard}}` only works when the user enabled it and policy allows it.
#[derive(Clone, Default)]
pub struct TemplateContext {
    pub username: String,
    pub hostname: String,
    pub unix_timestamp: u64,
    /// Allowlisted environment variables and their values (empty if unset).
    pub env: Arc<BTreeMap<String, String>>,
    /// Static snippet replacements available to `{{snippet:TRIGGER}}`,
    /// keyed by trigger and alias.
    pub snippets: Arc<SnippetLibrary>,
    /// Present only when the clipboard variable is enabled.
    pub clipboard: Option<ClipboardReader>,
    /// Validation renders: the clipboard is never read and reports as empty.
    pub validating: bool,
    /// Values the user entered in a snippet form, keyed by field key (see
    /// [`FormField::key`]).
    pub fields: Arc<FormValues>,
    /// Context explicitly reported by an opted-in shell integration. Normal
    /// desktop expansion leaves this absent and fails closed for context
    /// variables; `wayexpand context render` supplies a fresh report.
    pub session_context: Option<crate::SessionContextReport>,
    /// Named groups of the regex trigger that matched, for
    /// `{{capture:NAME}}`. Empty outside a regex match (previews), where
    /// captures render as empty text.
    pub captures: Arc<FormValues>,
}

impl std::fmt::Debug for TemplateContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TemplateContext")
            .field("username", &"[redacted]")
            .field("hostname", &"[redacted]")
            .field("unix_timestamp", &self.unix_timestamp)
            .field("env_variable_count", &self.env.len())
            .field("snippet_count", &self.snippets.len())
            .field("clipboard_available", &self.clipboard.is_some())
            .field("validating", &self.validating)
            .field("fields", &self.fields)
            .field("captures", &self.captures)
            .field("session_context_available", &self.session_context.is_some())
            .finish()
    }
}

/// Values a user typed into a snippet form, keyed by field key. They are
/// wiped from memory when the last owner drops them, and `Debug` never
/// prints them.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct FormValues(HashMap<String, String>);

impl FormValues {
    /// Get a value for in-place editing, creating an empty value if absent.
    /// This avoids making unprotected copies of potentially sensitive form data.
    pub fn get_mut_or_default(&mut self, key: &str) -> &mut String {
        self.0.entry(key.to_owned()).or_default()
    }

    /// Wipe and remove every value while retaining no sensitive preview data.
    pub fn clear(&mut self) {
        for value in self.0.values_mut() {
            zeroize::Zeroize::zeroize(value);
        }
        self.0.clear();
    }

    /// Insert a value, wiping any value it replaces. Returns whether the key
    /// was already present.
    pub fn insert(&mut self, key: String, value: String) -> bool {
        match self.0.insert(key, value) {
            Some(mut previous) => {
                zeroize::Zeroize::zeroize(&mut previous);
                true
            }
            None => false,
        }
    }
}

impl std::ops::Deref for FormValues {
    type Target = HashMap<String, String>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<HashMap<String, String>> for FormValues {
    fn from(values: HashMap<String, String>) -> Self {
        Self(values)
    }
}

impl FromIterator<(String, String)> for FormValues {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(iter: I) -> Self {
        let mut values = Self::default();
        for (key, value) in iter {
            values.insert(key, value);
        }
        values
    }
}

impl<'de> serde::Deserialize<'de> for FormValues {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct FormValuesVisitor;

        impl<'de> serde::de::Visitor<'de> for FormValuesVisitor {
            type Value = FormValues;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a map of form field keys to values")
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: serde::de::MapAccess<'de>,
            {
                let mut values = FormValues::default();
                while let Some((key, value)) = map.next_entry::<String, String>()? {
                    values.insert(key, value);
                }
                Ok(values)
            }
        }

        deserializer.deserialize_map(FormValuesVisitor)
    }
}

impl std::fmt::Debug for FormValues {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_set()
            .entries(self.0.keys())
            .finish_non_exhaustive()
    }
}

impl Drop for FormValues {
    fn drop(&mut self) {
        for value in self.0.values_mut() {
            zeroize::Zeroize::zeroize(value);
        }
    }
}

/// A value the user fills in when a form snippet expands.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FormField {
    /// Identifies the value; repeated markers with the same key share it.
    pub key: String,
    /// Shown next to the input.
    pub label: String,
    pub kind: FormFieldKind,
    /// Reject empty or whitespace-only submissions.
    #[serde(default)]
    pub required: bool,
    /// Text fields may impose a character-count lower bound.
    #[serde(default)]
    pub min_chars: Option<usize>,
    /// Text fields may impose a character-count upper bound.
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Optional domain constraint shared by terminal prompts, GUI forms and
    /// template rendering.
    #[serde(default)]
    pub validation: Option<FormFieldValidation>,
    /// Explicitly documents that arbitrary text is intentional. Operational
    /// pack linting accepts this only when a field has no domain validator.
    #[serde(default)]
    pub free_text: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FormFieldValidation {
    DnsLabel,
    DnsSubdomain,
    Hostname,
    HostPort,
    Port,
    SystemdUnit,
    PositiveInteger,
    LinuxUser,
    AnsibleRoleName,
    AbsolutePath,
    SystemdExecutable,
    YamlString,
    AnsibleHostPattern,
    ComposeService,
    ContainerImage,
    KubernetesName,
    KubernetesDuration,
    SingleLine,
    ShellSingleQuoted,
    Duration,
    RelativeTime,
    GitRevision,
    SqlIdentifier,
    Url,
    ContainerName,
    UrlPath,
}

impl FormFieldValidation {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "dns-label" => Self::DnsLabel,
            "dns-subdomain" => Self::DnsSubdomain,
            "hostname" => Self::Hostname,
            "host-port" => Self::HostPort,
            "port" => Self::Port,
            "systemd-unit" => Self::SystemdUnit,
            "positive-integer" => Self::PositiveInteger,
            "linux-user" => Self::LinuxUser,
            "ansible-role-name" => Self::AnsibleRoleName,
            "absolute-path" => Self::AbsolutePath,
            "systemd-executable" => Self::SystemdExecutable,
            "yaml-string" => Self::YamlString,
            "ansible-host-pattern" => Self::AnsibleHostPattern,
            "compose-service" => Self::ComposeService,
            "container-image" => Self::ContainerImage,
            "kubernetes-name" => Self::KubernetesName,
            "kubernetes-duration" => Self::KubernetesDuration,
            "single-line" => Self::SingleLine,
            "shell-single-quoted" => Self::ShellSingleQuoted,
            "duration" => Self::Duration,
            "relative-time" => Self::RelativeTime,
            "git-revision" => Self::GitRevision,
            "sql-identifier" => Self::SqlIdentifier,
            "url" => Self::Url,
            "container-name" => Self::ContainerName,
            "url-path" => Self::UrlPath,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::DnsLabel => "DNS label",
            Self::DnsSubdomain => "DNS subdomain",
            Self::Hostname => "hostname or IP address",
            Self::HostPort => "hostname or IP address followed by a valid port",
            Self::Port => "port from 1 to 65535",
            Self::SystemdUnit => "systemd unit name",
            Self::PositiveInteger => "positive integer",
            Self::LinuxUser => "Linux user name",
            Self::AnsibleRoleName => "Ansible role name",
            Self::AbsolutePath => "absolute path without parent traversal",
            Self::SystemdExecutable => "absolute executable path without arguments",
            Self::YamlString => "single-line YAML string without quote or template syntax",
            Self::AnsibleHostPattern => "single-line Ansible host pattern",
            Self::ComposeService => "Docker Compose service name",
            Self::ContainerImage => "container image reference",
            Self::KubernetesName => "Kubernetes DNS subdomain name",
            Self::KubernetesDuration => "Kubernetes log duration up to 30 days",
            Self::SingleLine => "single-line value",
            Self::ShellSingleQuoted => "single-line value safe inside shell single quotes",
            Self::Duration => "duration such as 15m or 1h30m, up to 30 days",
            Self::RelativeTime => "relative time such as 1 hour ago",
            Self::GitRevision => "Git revision or ref without option or shell syntax",
            Self::SqlIdentifier => {
                "SQL identifier, schema-qualified identifier, or identifier list"
            }
            Self::Url => "HTTP or HTTPS URL with a valid host and no whitespace",
            Self::ContainerName => "Docker container name or hexadecimal ID",
            Self::UrlPath => "single-line absolute URL path",
        }
    }

    fn accepts(self, value: &str) -> bool {
        match self {
            Self::DnsLabel => valid_dns_label(value, false),
            Self::DnsSubdomain => valid_dns_subdomain(value),
            Self::Hostname => valid_host(value),
            Self::HostPort => valid_host_port(value),
            Self::Port => valid_port(value),
            Self::SystemdUnit => {
                !value.is_empty()
                    && value.len() <= 255
                    && value.as_bytes()[0].is_ascii_alphanumeric()
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.@:-".contains(&byte))
            }
            Self::PositiveInteger => value.parse::<u32>().is_ok_and(|number| number > 0),
            Self::LinuxUser => {
                !value.is_empty()
                    && value.len() <= 32
                    && (value.as_bytes()[0].is_ascii_alphabetic() || value.as_bytes()[0] == b'_')
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            }
            Self::AnsibleRoleName => {
                !value.is_empty()
                    && value.len() <= 128
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            }
            Self::AbsolutePath => {
                let path = std::path::Path::new(value);
                path.is_absolute()
                    && !value.chars().any(|character| {
                        character.is_control() || matches!(character, '"' | '\\' | '{' | '}')
                    })
                    && path
                        .components()
                        .all(|component| !matches!(component, std::path::Component::ParentDir))
            }
            Self::SystemdExecutable => {
                value.starts_with('/')
                    && !value.chars().any(char::is_whitespace)
                    && value.chars().all(|character| {
                        !character.is_control()
                            && !matches!(character, '%' | '\\' | '\'' | '"' | '{' | '}' | ';')
                    })
            }
            Self::YamlString => {
                !value.is_empty()
                    && value.chars().all(|character| {
                        !character.is_control() && !matches!(character, '"' | '\\' | '{' | '}')
                    })
            }
            Self::AnsibleHostPattern => {
                !value.is_empty()
                    && value.len() <= 512
                    && value.chars().all(|character| {
                        character.is_ascii_alphanumeric() || "._-:&!,[]*".contains(character)
                    })
            }
            Self::ComposeService => {
                !value.is_empty()
                    && value.len() <= 63
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            }
            Self::ContainerImage => {
                !value.is_empty()
                    && value.len() <= 512
                    && value.as_bytes()[0].is_ascii_alphanumeric()
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._/:@-".contains(&byte))
                    && !value.contains("..")
            }
            Self::KubernetesName => valid_dns_subdomain(value),
            Self::KubernetesDuration => valid_kubernetes_duration(value),
            Self::SingleLine => !value.chars().any(char::is_control),
            Self::ShellSingleQuoted => {
                !value.is_empty()
                    && !value
                        .chars()
                        .any(|character| character.is_control() || character == '\'')
            }
            Self::Duration => valid_kubernetes_duration(value),
            Self::RelativeTime => valid_relative_time(value),
            Self::GitRevision => valid_git_revision(value),
            Self::SqlIdentifier => valid_sql_identifier(value),
            Self::Url => valid_http_url(value),
            Self::ContainerName => {
                !value.starts_with('-')
                    && ((value.len() >= 12
                        && value.len() <= 64
                        && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
                        || (!value.is_empty()
                            && value.len() <= 128
                            && value.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || b"_.-".contains(&byte)
                            })))
            }
            Self::UrlPath => {
                value.starts_with('/')
                    && !value.chars().any(|character| {
                        character.is_control() || character.is_whitespace() || character == '\''
                    })
            }
        }
    }
}

/// A `journalctl --since`-style relative time such as `1 hour ago`.
fn valid_relative_time(value: &str) -> bool {
    let words = value.split(' ').collect::<Vec<_>>();
    matches!(words.as_slice(), [number, unit, "ago"]
        if !number.starts_with('+')
            && number.parse::<u32>().is_ok_and(|value| value > 0)
            && matches!(*unit, "second" | "seconds" | "minute" | "minutes" | "hour" | "hours" | "day" | "days" | "week" | "weeks"))
}

fn valid_git_revision(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.contains("..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._/-~^@{}".contains(&byte))
}

fn valid_sql_identifier(value: &str) -> bool {
    value == "*"
        || (!value.is_empty()
            && value.split(',').all(|item| {
                !item.is_empty()
                    && item.split('.').all(|part| {
                        let mut bytes = part.bytes();
                        bytes
                            .next()
                            .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
                            && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    })
            }))
}

fn valid_http_url(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    else {
        return false;
    };
    if rest.is_empty()
        || value.chars().any(|character| {
            character.is_control() || character.is_whitespace() || character == '\''
        })
    {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let host = if let Some(address) = authority.strip_prefix('[') {
        let Some((address, suffix)) = address.split_once(']') else {
            return false;
        };
        if address.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        if suffix.is_empty() {
            return true;
        }
        let Some(port) = suffix.strip_prefix(':') else {
            return false;
        };
        return valid_port(port);
    } else {
        authority
            .rsplit_once(':')
            .filter(|(_, port)| port.bytes().all(|byte| byte.is_ascii_digit()))
            .map_or(authority, |(host, _)| host)
    };
    valid_host(host)
        && authority
            .rsplit_once(':')
            .filter(|(_, port)| port.bytes().all(|byte| byte.is_ascii_digit()))
            .is_none_or(|(_, port)| valid_port(port))
}

fn valid_kubernetes_duration(value: &str) -> bool {
    const MAX_NANOS: u128 = 30 * 24 * 60 * 60 * 1_000_000_000;
    let mut remaining = value;
    let mut total = 0u128;
    while !remaining.is_empty() {
        let digit_count = remaining.bytes().take_while(u8::is_ascii_digit).count();
        if digit_count == 0 {
            return false;
        }
        let Ok(amount) = remaining[..digit_count].parse::<u128>() else {
            return false;
        };
        remaining = &remaining[digit_count..];
        let (unit, multiplier) = [
            ("ns", 1u128),
            ("us", 1_000),
            ("µs", 1_000),
            ("ms", 1_000_000),
            ("s", 1_000_000_000),
            ("m", 60 * 1_000_000_000),
            ("h", 60 * 60 * 1_000_000_000),
        ]
        .into_iter()
        .find(|(unit, _)| remaining.starts_with(unit))
        .unwrap_or(("", 0));
        if unit.is_empty() {
            return false;
        }
        let Some(nanos) = amount
            .checked_mul(multiplier)
            .and_then(|nanos| total.checked_add(nanos))
        else {
            return false;
        };
        if nanos > MAX_NANOS {
            return false;
        }
        total = nanos;
        remaining = &remaining[unit.len()..];
    }
    total > 0
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormFieldKind {
    Text {
        default: String,
    },
    Choice {
        options: Vec<String>,
        #[serde(default)]
        default: Option<String>,
    },
    /// An ISO 8601 calendar date (`YYYY-MM-DD`) chosen with a date picker.
    Date {
        default: String,
    },
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum FormValueError {
    #[error("a value is required")]
    Required,
    #[error("value is shorter than {minimum} characters")]
    TooShort { minimum: usize },
    #[error("value is longer than {maximum} characters")]
    TooLong { maximum: usize },
    #[error("value is not one of the available choices")]
    InvalidChoice,
    #[error("date must be a real calendar date in YYYY-MM-DD format")]
    InvalidDate,
    #[error("value contains a control character")]
    ControlCharacter,
    #[error("value exceeds the form size limit")]
    TooLarge,
    #[error("value must be a valid {0}")]
    InvalidFormat(&'static str),
}

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum DateError {
    #[error("the current instant cannot be represented as a local calendar date")]
    Unrepresentable,
}

/// Resolve the form marker's `today` default using the system-local date.
pub fn today_local_date() -> Result<String, DateError> {
    local_date_at(TemplateContext::system().unix_timestamp)
}

fn local_date_at(timestamp: u64) -> Result<String, DateError> {
    format_clock("local_date", timestamp).ok_or(DateError::Unrepresentable)
}

impl FormField {
    /// Apply the same value rules in the GUI, CLI, renderer, and daemon.
    pub fn validate_value(&self, value: &str) -> Result<(), FormValueError> {
        if value.len() > crate::limits::MAX_FORM_VALUE_BYTES {
            return Err(FormValueError::TooLarge);
        }
        if value
            .chars()
            .any(|character| character.is_control() && character != '\n' && character != '\t')
        {
            return Err(FormValueError::ControlCharacter);
        }
        if self.required && value.trim().is_empty() {
            return Err(FormValueError::Required);
        }
        match &self.kind {
            FormFieldKind::Text { .. } => {
                let count = value.chars().count();
                if self.min_chars.is_some_and(|minimum| count < minimum) {
                    return Err(FormValueError::TooShort {
                        minimum: self.min_chars.unwrap_or_default(),
                    });
                }
                if self.max_chars.is_some_and(|maximum| count > maximum) {
                    return Err(FormValueError::TooLong {
                        maximum: self.max_chars.unwrap_or_default(),
                    });
                }
                if let Some(validation) = self.validation {
                    if !validation.accepts(value) {
                        return Err(FormValueError::InvalidFormat(validation.label()));
                    }
                }
            }
            FormFieldKind::Choice { options, .. } => {
                if !options.iter().any(|option| option == value) {
                    return Err(FormValueError::InvalidChoice);
                }
            }
            FormFieldKind::Date { .. } => {
                if !valid_iso_date(value) {
                    return Err(FormValueError::InvalidDate);
                }
            }
        }
        Ok(())
    }
}

fn valid_iso_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes
            .iter()
            .enumerate()
            .any(|(index, byte)| index != 4 && index != 7 && !byte.is_ascii_digit())
    {
        return false;
    }
    let year = value[..4].parse::<u32>().ok();
    let month = value[5..7].parse::<u32>().ok();
    let day = value[8..10].parse::<u32>().ok();
    let (Some(year), Some(month), Some(day)) = (year, month, day) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

fn valid_dns_label(value: &str, allow_uppercase: bool) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase()
                || (allow_uppercase && byte.is_ascii_uppercase())
                || byte.is_ascii_digit()
                || byte == b'-'
        })
}

fn valid_dns_subdomain(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.split('.').all(|label| valid_dns_label(label, false))
}

fn valid_host(value: &str) -> bool {
    if value.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    let hostname = value.strip_suffix('.').unwrap_or(value);
    !hostname.is_empty()
        && hostname.len() <= 253
        && hostname
            .split('.')
            .all(|label| valid_dns_label(label, true))
}

fn valid_port(value: &str) -> bool {
    value.parse::<u16>().is_ok_and(|port| port > 0)
}

fn valid_host_port(value: &str) -> bool {
    if let Some(bracketed) = value.strip_prefix('[') {
        let Some((address, port)) = bracketed.split_once("]:") else {
            return false;
        };
        return address.parse::<std::net::Ipv6Addr>().is_ok() && valid_port(port);
    }
    value
        .rsplit_once(':')
        .is_some_and(|(host, port)| valid_host(host) && valid_port(port))
}

#[derive(Default)]
struct ParsedFormAttributes {
    required: bool,
    min_chars: Option<usize>,
    max_chars: Option<usize>,
    validation: Option<FormFieldValidation>,
    free_text: bool,
}

fn parse_form_attributes(
    attributes: &[&str],
    allow_length: bool,
) -> Result<ParsedFormAttributes, TemplateError> {
    let mut required = false;
    let mut min_chars = None;
    let mut max_chars = None;
    let mut validation = None;
    let mut free_text = false;
    for attribute in attributes {
        let attribute = attribute.trim();
        if attribute == "required" && !required {
            required = true;
        } else if let Some(value) = attribute.strip_prefix("min=") {
            if !allow_length || min_chars.is_some() {
                return Err(TemplateError::InvalidField);
            }
            min_chars = Some(parse_field_length(value)?);
        } else if let Some(value) = attribute.strip_prefix("max=") {
            if !allow_length || max_chars.is_some() {
                return Err(TemplateError::InvalidField);
            }
            max_chars = Some(parse_field_length(value)?);
        } else if let Some(value) = attribute.strip_prefix("validate=") {
            if !allow_length || validation.is_some() {
                return Err(TemplateError::InvalidField);
            }
            validation =
                Some(FormFieldValidation::parse(value).ok_or(TemplateError::InvalidField)?);
        } else if attribute == "free_text=true" && !free_text {
            free_text = true;
        } else {
            return Err(TemplateError::InvalidField);
        }
    }
    if (!allow_length && free_text)
        || min_chars.zip(max_chars).is_some_and(|(min, max)| min > max)
        || (free_text && validation.is_some())
    {
        return Err(TemplateError::InvalidField);
    }
    Ok(ParsedFormAttributes {
        required,
        min_chars,
        max_chars,
        validation,
        free_text,
    })
}

fn parse_choice_attributes(attributes: &[&str]) -> Result<(bool, Option<String>), TemplateError> {
    let mut required = false;
    let mut default = None;
    for attribute in attributes {
        let attribute = attribute.trim();
        if attribute == "required" && !required {
            required = true;
        } else if let Some(value) = attribute.strip_prefix("default=") {
            if default.is_some() || value.is_empty() {
                return Err(TemplateError::InvalidField);
            }
            default = Some(value.to_owned());
        } else {
            return Err(TemplateError::InvalidField);
        }
    }
    Ok((required, default))
}

fn parse_field_length(value: &str) -> Result<usize, TemplateError> {
    let parsed = value
        .parse::<usize>()
        .map_err(|_| TemplateError::InvalidField)?;
    if parsed == 0 || parsed > 65_536 {
        return Err(TemplateError::InvalidField);
    }
    Ok(parsed)
}

/// Parse a form marker. Returns `None` for other template variables.
/// A regex group name as the `regex` crate accepts it, limited to ASCII.
fn is_capture_name(name: &str) -> bool {
    let mut characters = name.chars();
    name.len() <= 64
        && characters
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// The group names a template reads through `{{capture:NAME}}`.
pub fn capture_variables(template: &str) -> Vec<&str> {
    template_variables(template)
        .into_iter()
        .filter_map(|name| name.trim().strip_prefix("capture:"))
        .collect()
}

fn parse_form_field(name: &str) -> Option<Result<FormField, TemplateError>> {
    if let Some(spec) = name
        .strip_prefix("field:")
        .or_else(|| name.strip_prefix("prompt:"))
    {
        let mut parts = spec.split('|');
        let definition = parts.next().unwrap_or_default();
        let attributes = parts.collect::<Vec<_>>();
        let (label, default) = definition.split_once('=').unwrap_or((definition, ""));
        let label = label.trim();
        if label.is_empty() || label.chars().count() > 64 {
            return Some(Err(TemplateError::InvalidField));
        }
        let validation = parse_form_attributes(&attributes, true);
        let ParsedFormAttributes {
            required,
            min_chars,
            max_chars,
            validation,
            free_text,
        } = match validation {
            Ok(validation) => validation,
            Err(error) => return Some(Err(error)),
        };
        return Some(Ok(FormField {
            key: format!("field:{label}"),
            label: label.to_owned(),
            kind: FormFieldKind::Text {
                default: default.to_owned(),
            },
            required,
            min_chars,
            max_chars,
            validation,
            free_text,
        }));
    }
    if let Some(spec) = name.strip_prefix("datefield:") {
        let mut parts = spec.split('|');
        let definition = parts.next().unwrap_or_default();
        let attributes = parts.collect::<Vec<_>>();
        let (label, default) = definition.split_once('=').unwrap_or((definition, "today"));
        let label = label.trim();
        if label.is_empty() || label.chars().count() > 64 {
            return Some(Err(TemplateError::InvalidField));
        }
        let ParsedFormAttributes {
            required,
            min_chars,
            max_chars,
            validation,
            free_text: _,
        } = match parse_form_attributes(&attributes, false) {
            Ok(validation) => validation,
            Err(error) => return Some(Err(error)),
        };
        if default != "today" && !valid_iso_date(default) {
            return Some(Err(TemplateError::InvalidField));
        }
        return Some(Ok(FormField {
            key: format!("date:{label}"),
            label: label.to_owned(),
            kind: FormFieldKind::Date {
                default: default.to_owned(),
            },
            required,
            min_chars,
            max_chars,
            validation,
            free_text: false,
        }));
    }
    let spec = name.strip_prefix("choice:")?;
    let (spec, attributes) = match spec.split_once(';') {
        Some((spec, modifiers)) => (spec, modifiers.split(';').collect::<Vec<_>>()),
        None => (spec, Vec::new()),
    };
    let (required, preferred_default) = match parse_choice_attributes(&attributes) {
        Ok(validation) => validation,
        Err(error) => return Some(Err(error)),
    };
    // `choice:label=A|B` names the drop-down; the `=` must come before the
    // first option separator.
    let (label, spec) = match spec.split_once('=') {
        Some((label, rest)) if !label.contains('|') => (Some(label.trim()), rest),
        _ => (None, spec),
    };
    let options: Vec<String> = spec
        .split('|')
        .map(|option| option.trim().to_owned())
        .collect();
    if options.len() < 2 || options.len() > 32 || options.iter().any(String::is_empty) {
        return Some(Err(TemplateError::InvalidField));
    }
    if preferred_default
        .as_ref()
        .is_some_and(|value| !options.contains(value))
    {
        return Some(Err(TemplateError::InvalidField));
    }
    let (key, label) = match label {
        Some(label) if label.is_empty() || label.chars().count() > 64 => {
            return Some(Err(TemplateError::InvalidField));
        }
        Some(label) => (format!("choice:{label}"), label.to_owned()),
        None => (format!("choice:{}", options.join("|")), "Choice".to_owned()),
    };
    Some(Ok(FormField {
        key,
        label,
        kind: FormFieldKind::Choice {
            options,
            default: preferred_default,
        },
        required,
        min_chars: None,
        max_chars: None,
        validation: None,
        free_text: false,
    }))
}

/// The form fields a template asks for, in order of first appearance and
/// without duplicates. An invalid marker is an error.
pub fn form_fields(template: &str) -> Result<Vec<FormField>, TemplateError> {
    let mut fields: Vec<FormField> = Vec::new();
    // Whether each field so far comes only from bare references.
    let mut bare_only: Vec<bool> = Vec::new();
    for name in template_variables(template) {
        if name
            .strip_prefix("shellq:")
            .is_some_and(|spec| spec.starts_with("context:") || spec.starts_with("env:"))
        {
            continue;
        }
        let shellq_field = name
            .strip_prefix("shellq:")
            .map(|spec| format!("field:{spec}"));
        let field_name = shellq_field.as_deref().unwrap_or(name);
        if let Some(field) = parse_form_field(field_name) {
            let field = field?;
            let bare = is_bare_form_field_reference(field_name);
            match fields.iter().position(|existing| existing.key == field.key) {
                None => {
                    fields.push(field);
                    bare_only.push(bare);
                }
                // A bare marker reuses the definition of a named field,
                // wherever that definition appears. Packs and templates
                // commonly declare a default once and interpolate the same
                // value elsewhere without repeating its rules.
                Some(_) if bare => {}
                Some(index) if bare_only[index] => {
                    fields[index] = field;
                    bare_only[index] = false;
                }
                // A repeated key is one input only when all of its rules and
                // explicit defaults agree; otherwise the prompt is ambiguous.
                Some(index) if fields[index] != field => {
                    return Err(TemplateError::InvalidField);
                }
                Some(_) => {}
            }
        }
    }
    if fields.len() > 32 {
        return Err(TemplateError::InvalidField);
    }
    Ok(fields)
}

fn is_bare_form_field_reference(name: &str) -> bool {
    let name = name.strip_prefix("shellq:").unwrap_or(name);
    ["field:", "prompt:", "datefield:"]
        .iter()
        .filter_map(|prefix| name.strip_prefix(prefix))
        .any(|definition| !definition.contains('=') && !definition.contains('|'))
}

impl TemplateContext {
    /// Build the deliberately small, deterministic set of built-in values.
    /// External commands are not executed while rendering a snippet.
    pub fn system() -> Self {
        let username = SYSTEM_USERNAME
            .get_or_init(|| env::var("USER").unwrap_or_default())
            .clone();
        let hostname = current_hostname();
        let unix_timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        Self {
            username,
            hostname,
            unix_timestamp,
            ..Self::default()
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TemplateError {
    #[error("template has an unclosed '{{{{' at byte {offset}")]
    Unclosed { offset: usize },
    #[error("template contains an empty variable at byte {offset}")]
    EmptyVariable { offset: usize },
    #[error("unknown template variable {name:?}")]
    UnknownVariable { name: String },
    #[error("rendered template exceeds {maximum} bytes")]
    RenderedTooLarge { maximum: usize },
    #[error("template rendering exceeded its resource budget")]
    RenderBudgetExceeded,
    #[error("date arithmetic overflow for template variable {name:?}")]
    DateArithmeticOverflow { name: String },
    #[error("template has a second {{{{cursor}}}} marker at byte {offset}; only one is supported")]
    MultipleCursors { offset: usize },
    #[error("environment variable {name:?} is not in settings.template_env")]
    EnvNotAllowed { name: String },
    #[error("terminal context value {field:?} is unavailable or expired")]
    SessionContextUnavailable { field: &'static str },
    #[error("{{{{snippet:...}}}} names no static snippet")]
    UnknownSnippet,
    #[error(
        "{{{{snippet:...}}}} includes form a cycle or nest more than {MAX_INCLUDE_DEPTH} deep"
    )]
    IncludeTooDeep,
    #[error("an included snippet cannot contain {{{{cursor}}}}")]
    CursorInInclude,
    #[error(
        "the clipboard variable is disabled (settings.allow_clipboard, settings.clipboard_mode, or organization policy)"
    )]
    ClipboardDisabled,
    #[error("the clipboard could not be read")]
    ClipboardUnavailable,
    #[error(
        "a form field is malformed (see docs/TEMPLATES.md for field, choice, and datefield syntax)"
    )]
    InvalidField,
    #[error("a form field has no value")]
    FieldValueMissing,
    #[error("{{{{capture:NAME}}}} needs an ASCII group name of at most 64 characters")]
    InvalidCapture,
    #[error("{{{{capture:{name}}}}} names no group of this snippet's regex trigger")]
    UnknownCapture { name: String },
    #[error("date format {format:?} is not supported (see docs/TEMPLATES.md)")]
    InvalidDateFormat { format: String },
    #[error("time zone {zone:?} is not in the system's time zone database (use an IANA name such as Europe/Berlin)")]
    UnknownTimeZone { zone: String },
    #[error(
        "{{{{random:{spec}}}}} is malformed (random:hex:16, random:alnum:24, or random:A|B|C)"
    )]
    InvalidRandom { spec: String },
    #[error("{{{{uuid:NAME}}}} needs a name of 1 to 64 characters")]
    InvalidUuidName,
    #[error("the system random number generator is unavailable")]
    RandomUnavailable,
}

impl TemplateError {
    /// Describe template failures without echoing user-provided variable
    /// names, formats, or random-choice values into diagnostics.
    pub fn safe_summary(&self) -> &'static str {
        match self {
            Self::UnknownVariable { .. } => "unknown template variable",
            Self::DateArithmeticOverflow { .. } => "date arithmetic overflow",
            Self::EnvNotAllowed { .. } => "environment variable is not allowlisted",
            Self::SessionContextUnavailable { .. } => "terminal context is unavailable or expired",
            Self::InvalidDateFormat { .. } => "unsupported date format",
            Self::InvalidCapture => "invalid capture variable",
            Self::UnknownCapture { .. } => "capture variable names no regex group",
            Self::UnknownTimeZone { .. } => "unknown time zone",
            Self::InvalidRandom { .. } => "malformed random variable",
            Self::Unclosed { .. } => "unclosed template variable",
            Self::EmptyVariable { .. } => "empty template variable",
            Self::RenderedTooLarge { .. } => "rendered template exceeds the size limit",
            Self::RenderBudgetExceeded => "template rendering exceeded its resource budget",
            Self::MultipleCursors { .. } => "template has more than one cursor marker",
            Self::UnknownSnippet => "included snippet does not exist",
            Self::IncludeTooDeep => "snippet includes are cyclic or too deeply nested",
            Self::CursorInInclude => "included snippets cannot contain a cursor marker",
            Self::ClipboardDisabled => "clipboard variable is disabled",
            Self::ClipboardUnavailable => "clipboard is unavailable",
            Self::InvalidField => "form field is malformed",
            Self::FieldValueMissing => "form field value is missing",
            Self::InvalidUuidName => "named UUID variable is malformed",
            Self::RandomUnavailable => "system random number generator is unavailable",
        }
    }
}

/// Render built-in variables without invoking a shell or external process.
/// Unknown variables are errors so a typo can never silently reach an editor.
pub fn render_template(template: &str, context: &TemplateContext) -> Result<String, TemplateError> {
    render(template, context, false, MAX_RENDERED_BYTES).map(|(rendered, _)| rendered.into_string())
}

/// Render a deliberately bounded preview. This is for interactive UIs only:
/// rendering stops at the first output newline or byte budget, including in
/// included snippets, so a preview cannot materialize a full replacement.
pub fn render_template_preview(
    template: &str,
    context: &TemplateContext,
    maximum_bytes: usize,
) -> Result<String, TemplateError> {
    render_nested(
        template,
        context,
        true,
        0,
        maximum_bytes,
        true,
        &mut RenderBudget::new(),
        &mut HashMap::new(),
    )
    .map(|(rendered, _, _)| rendered.into_string())
}

/// Every `{{...}}` variable name in a template, in order. Unclosed markers
/// end the scan; rendering reports them as errors. A doubled `{{{{` is a
/// literal `{{`, not a marker.
pub fn template_variables(template: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut cursor = 0;
    while let Some(start) = template[cursor..].find("{{") {
        if template[cursor + start..].starts_with(LITERAL_OPEN) {
            cursor += start + LITERAL_OPEN.len();
            continue;
        }
        let variable_start = cursor + start + 2;
        let Some(end) = template[variable_start..].find("}}") else {
            break;
        };
        names.push(template[variable_start..variable_start + end].trim());
        cursor = variable_start + end + 2;
    }
    names
}

/// Semantic identities derived from the renderer's variable parser. Keeping
/// this mapping beside [`parse_variable`] makes wrappers such as `shellq:`
/// retain their privacy and pack-capability requirements.
pub(crate) enum ParsedTemplateVariable {
    Clipboard,
    Environment,
    SessionContext,
    FormField,
    Snippet(String),
    Cursor,
    Other,
    Invalid,
}

/// Visit parsed variables without first allocating a vector proportional to
/// the number of markers. Returning false stops the scan immediately.
pub(crate) fn visit_parsed_template_variables(
    template: &str,
    mut visit: impl FnMut(ParsedTemplateVariable) -> bool,
) -> bool {
    let mut cursor = 0;
    while let Some(relative_start) = template[cursor..].find("{{") {
        let start = cursor + relative_start;
        if template[start..].starts_with(LITERAL_OPEN) {
            cursor = start + LITERAL_OPEN.len();
            continue;
        }
        let variable_start = start + 2;
        let Some(relative_end) = template[variable_start..].find("}}") else {
            break;
        };
        let end = variable_start + relative_end;
        let name = template[variable_start..end].trim();
        let parsed = match parse_variable(name) {
            Ok(Variable::Clipboard) => ParsedTemplateVariable::Clipboard,
            Ok(Variable::Env(_) | Variable::ShellQuotedEnv(_)) => {
                ParsedTemplateVariable::Environment
            }
            Ok(Variable::SessionContext(_) | Variable::ShellQuotedSessionContext(_)) => {
                ParsedTemplateVariable::SessionContext
            }
            Ok(Variable::Field(_) | Variable::ShellQuotedField(_)) => {
                ParsedTemplateVariable::FormField
            }
            Ok(Variable::Snippet(trigger)) => ParsedTemplateVariable::Snippet(trigger),
            Ok(Variable::Cursor) => ParsedTemplateVariable::Cursor,
            Ok(_) => ParsedTemplateVariable::Other,
            Err(_) => ParsedTemplateVariable::Invalid,
        };
        if !visit(parsed) {
            return false;
        }
        cursor = end + 2;
    }
    true
}

/// A doubled `{{{{` renders as a literal `{{`, and a doubled `}}}}` outside a
/// marker as a literal `}}`, so Jinja, Go and Helm templates (Ansible
/// playbooks, Compose files, charts) can be written as snippets.
const LITERAL_OPEN: &str = "{{{{";
const LITERAL_CLOSE: &str = "}}}}";

/// Literal template text with doubled closing braces collapsed.
fn literal_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains(LITERAL_CLOSE) {
        std::borrow::Cow::Owned(text.replace(LITERAL_CLOSE, "}}"))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// Shared renderer. With `allow_cursor`, a `{{cursor}}` variable renders to
/// nothing and its byte position in the output is returned; otherwise it is
/// an unknown variable like any other.
/// One-shot rendering streams over the source: compiling first would copy
/// every literal once more for a template that is rendered only once.
fn render(
    template: &str,
    context: &TemplateContext,
    allow_cursor: bool,
    maximum_bytes: usize,
) -> Result<(SensitiveText, Option<usize>), TemplateError> {
    render_nested(
        template,
        context,
        allow_cursor,
        0,
        maximum_bytes,
        false,
        &mut RenderBudget::new(),
        &mut HashMap::new(),
    )
    .map(|(rendered, cursor, _)| (rendered, cursor))
}

#[allow(clippy::too_many_arguments)] // Rendering carries independent output and execution budgets.
fn render_nested(
    template: &str,
    context: &TemplateContext,
    allow_cursor: bool,
    depth: usize,
    maximum_bytes: usize,
    preview: bool,
    budget: &mut RenderBudget,
    // `{{uuid:NAME}}` values, shared with included snippets so one name is
    // one value throughout a render.
    named: &mut HashMap<String, SensitiveText>,
) -> Result<(SensitiveText, Option<usize>, bool), TemplateError> {
    // Preview callers may pass an arbitrarily large valid template. Do not
    // reserve its full size before the output limit has a chance to reject it.
    let mut rendered = SensitiveText::new(String::with_capacity(template.len().min(maximum_bytes)));
    let mut cursor_position = None;
    let mut cursor = 0;
    while cursor < template.len() {
        budget.operation()?;
        if preview && rendered.len() >= maximum_bytes {
            return Ok((rendered, cursor_position, true));
        }
        let remaining_template = &template[cursor..];
        let remaining_output = maximum_bytes.saturating_sub(rendered.len());
        let mut inspect_len = if preview {
            remaining_template
                .len()
                .min(remaining_output.saturating_add(1))
        } else {
            remaining_template.len()
        };
        while !remaining_template.is_char_boundary(inspect_len) {
            inspect_len -= 1;
        }
        let inspected = &remaining_template[..inspect_len];
        let relative_start = inspected.find("{{");
        // Only a preview stops at a newline; a full render must not pay for
        // a second pass over the template.
        let relative_newline = preview.then(|| inspected.find('\n')).flatten();

        // A literal newline before any variable ends a preview immediately;
        // do not search or parse the potentially enormous tail that follows.
        if preview {
            if let Some(newline) = relative_newline
                .filter(|newline| relative_start.is_none_or(|variable| *newline < variable))
            {
                rendered.push_str(&literal_text(&remaining_template[..newline]));
                return Ok((rendered, cursor_position, true));
            }
        }

        let Some(relative_start) =
            relative_start.filter(|start| !preview || *start < remaining_output)
        else {
            let stopped = push_bounded(
                &mut rendered,
                &literal_text(remaining_template),
                maximum_bytes,
                preview,
            )?;
            if stopped {
                return Ok((rendered, cursor_position, true));
            }
            break;
        };
        let start = cursor + relative_start;
        let stopped = push_bounded(
            &mut rendered,
            &literal_text(&template[cursor..start]),
            maximum_bytes,
            preview,
        )?;
        if stopped {
            return Ok((rendered, cursor_position, true));
        }
        if template[start..].starts_with(LITERAL_OPEN) {
            if push_bounded(&mut rendered, "{{", maximum_bytes, preview)? {
                return Ok((rendered, cursor_position, true));
            }
            cursor = start + LITERAL_OPEN.len();
            continue;
        }
        let variable_start = start + 2;
        let Some(relative_end) = template[variable_start..].find("}}") else {
            return Err(TemplateError::Unclosed { offset: start });
        };
        let end = variable_start + relative_end;
        let name = template[variable_start..end].trim();
        if name.is_empty() {
            return Err(TemplateError::EmptyVariable { offset: start });
        }
        if allow_cursor && name == "cursor" {
            if cursor_position.is_some() {
                return Err(TemplateError::MultipleCursors { offset: start });
            }
            cursor_position = Some(rendered.len());
            cursor = end + 2;
            continue;
        }
        let mut included_stopped = false;
        let value = match parse_variable(name)? {
            Variable::Snippet(trigger) => {
                let include_budget = maximum_bytes.saturating_sub(rendered.len());
                let (rendered, stopped) = render_include(
                    &trigger,
                    context,
                    depth,
                    include_budget,
                    preview,
                    budget,
                    named,
                )?;
                included_stopped = stopped;
                RenderValue::Owned(rendered)
            }
            Variable::Clipboard if preview => return Err(TemplateError::ClipboardDisabled),
            variable => evaluate(&variable, name, context, named)?,
        };
        let stopped = push_bounded(&mut rendered, value.as_str(), maximum_bytes, preview)?;
        if stopped || included_stopped {
            return Ok((rendered, cursor_position, true));
        }
        cursor = end + 2;
    }
    Ok((rendered, cursor_position, false))
}

/// Render an included snippet one level below `depth`.
fn render_include(
    trigger: &str,
    context: &TemplateContext,
    depth: usize,
    budget: usize,
    preview: bool,
    render_budget: &mut RenderBudget,
    named: &mut HashMap<String, SensitiveText>,
) -> Result<(SensitiveText, bool), TemplateError> {
    render_budget.include_visit()?;
    let included = context
        .snippets
        .get(trigger)
        .ok_or(TemplateError::UnknownSnippet)?;
    if depth >= MAX_INCLUDE_DEPTH {
        return Err(TemplateError::IncludeTooDeep);
    }
    if !preview {
        let contains_cursor = if let Some(cached) = render_budget.included_cursor_cache.get(trigger)
        {
            *cached
        } else {
            let mut contains_cursor = false;
            let mut budget_exceeded = false;
            visit_parsed_template_variables(included, |variable| {
                if render_budget.operation().is_err() {
                    budget_exceeded = true;
                    return false;
                }
                if matches!(variable, ParsedTemplateVariable::Cursor) {
                    contains_cursor = true;
                    return false;
                }
                true
            });
            if budget_exceeded {
                return Err(TemplateError::RenderBudgetExceeded);
            }
            render_budget
                .included_cursor_cache
                .insert(trigger.to_owned(), contains_cursor);
            contains_cursor
        };
        if contains_cursor {
            return Err(TemplateError::CursorInInclude);
        }
    }
    let (rendered, _, stopped) = render_nested(
        included,
        context,
        false,
        depth + 1,
        budget,
        preview,
        render_budget,
        named,
    )?;
    Ok((rendered, stopped))
}

/// One `{{...}}` variable, parsed. Parsing checks everything that does not
/// depend on the render context, so a validated template never fails here.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Variable {
    Clock(String),
    ClockOffset {
        base: String,
        offset: ClockOffset,
    },
    FormattedClock {
        base: String,
        offset: ClockOffset,
        format: String,
    },
    /// `date@ZONE`, `datetime+1d@ZONE:FORMAT`: a UTC clock base shown in an
    /// IANA time zone from the system's tz database.
    ZonedClock {
        base: String,
        offset: ClockOffset,
        zone: jiff::tz::TimeZone,
        format: Option<String>,
    },
    Username,
    Hostname,
    UnixTimestamp,
    Newline,
    Tab,
    Clipboard,
    Cursor,
    Field(FormField),
    /// `{{capture:NAME}}`: a named group of the regex trigger that matched.
    Capture(String),
    ShellQuotedField(FormField),
    SessionContext(SessionContextField),
    ShellQuotedSessionContext(SessionContextField),
    Env(String),
    ShellQuotedEnv(String),
    Snippet(String),
    Uuid,
    NamedUuid(String),
    Random(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionContextField {
    Shell,
    RemoteHost,
    Environment,
    ProjectRoot,
    KubernetesContext,
    Container,
}

impl SessionContextField {
    fn parse(name: &str) -> Option<Self> {
        Some(match name.trim() {
            "shell" => Self::Shell,
            "remote_host" => Self::RemoteHost,
            "environment" => Self::Environment,
            "project_root" => Self::ProjectRoot,
            "kubernetes_context" => Self::KubernetesContext,
            "container" => Self::Container,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::RemoteHost => "remote_host",
            Self::Environment => "environment",
            Self::ProjectRoot => "project_root",
            Self::KubernetesContext => "kubernetes_context",
            Self::Container => "container",
        }
    }

    fn get(self, report: &crate::SessionContextReport) -> Option<&str> {
        match self {
            Self::Shell => report.shell.as_deref(),
            Self::RemoteHost => report.remote_host.as_deref(),
            Self::Environment => report.environment.as_deref(),
            Self::ProjectRoot => report.project_root.as_deref(),
            Self::KubernetesContext => report.kubernetes_context.as_deref(),
            Self::Container => report.container.as_deref(),
        }
    }
}

fn is_clock_base(name: &str) -> bool {
    matches!(
        name,
        "date" | "time" | "datetime" | "local_date" | "local_time" | "local_datetime"
    )
}

fn parse_variable(name: &str) -> Result<Variable, TemplateError> {
    Ok(match name {
        clock if is_clock_base(clock) => Variable::Clock(clock.to_owned()),
        "username" => Variable::Username,
        "hostname" => Variable::Hostname,
        "unix_timestamp" => Variable::UnixTimestamp,
        "newline" => Variable::Newline,
        "tab" => Variable::Tab,
        "clipboard" => Variable::Clipboard,
        "cursor" => Variable::Cursor,
        other if other.starts_with("capture:") => {
            let name = &other["capture:".len()..];
            if !is_capture_name(name) {
                return Err(TemplateError::InvalidCapture);
            }
            Variable::Capture(name.to_owned())
        }
        other
            if other.starts_with("field:")
                || other.starts_with("prompt:")
                || other.starts_with("choice:")
                || other.starts_with("datefield:") =>
        {
            Variable::Field(parse_form_field(other).expect("prefix checked")?)
        }
        other if other.starts_with("shellq:") => {
            let specification = &other["shellq:".len()..];
            if let Some(name) = specification.strip_prefix("env:") {
                Variable::ShellQuotedEnv(name.trim().to_owned())
            } else if let Some(name) = specification.strip_prefix("context:") {
                Variable::ShellQuotedSessionContext(SessionContextField::parse(name).ok_or_else(
                    || TemplateError::UnknownVariable {
                        name: other.to_owned(),
                    },
                )?)
            } else {
                let field = format!("field:{specification}");
                Variable::ShellQuotedField(
                    parse_form_field(&field).expect("the shellq field prefix is present")?,
                )
            }
        }
        other if other.starts_with("context:") => Variable::SessionContext(
            SessionContextField::parse(&other["context:".len()..]).ok_or_else(|| {
                TemplateError::UnknownVariable {
                    name: other.to_owned(),
                }
            })?,
        ),
        other if other.starts_with("env:") => {
            Variable::Env(other["env:".len()..].trim().to_owned())
        }
        other if other.starts_with("snippet:") => {
            Variable::Snippet(other["snippet:".len()..].trim().to_owned())
        }
        "uuid" => Variable::Uuid,
        other if other.starts_with("uuid:") => {
            let label = other["uuid:".len()..].trim();
            if label.is_empty() || label.chars().count() > 64 {
                return Err(TemplateError::InvalidUuidName);
            }
            Variable::NamedUuid(label.to_owned())
        }
        other if other.starts_with("random:") => {
            Variable::Random(other["random:".len()..].to_owned())
        }
        other if zoned_clock_spec(other).is_some() => {
            let (base, offset, zone, format) = zoned_clock_spec(other).expect("checked");
            if !matches!(base, "date" | "time" | "datetime") {
                // `local_` already names a zone: the system's.
                return Err(TemplateError::UnknownVariable {
                    name: other.to_owned(),
                });
            }
            Variable::ZonedClock {
                base: base.to_owned(),
                offset,
                zone: time_zone(zone)?,
                format: format.map(str::to_owned),
            }
        }
        other if formatted_clock_spec(other).is_some() => {
            let (base, offset, format) = formatted_clock_spec(other).expect("checked");
            Variable::FormattedClock {
                base: base.to_owned(),
                offset,
                format: format.to_owned(),
            }
        }
        other => match parse_offset_variable(other) {
            Some((base, offset)) if is_clock_base(base) => Variable::ClockOffset {
                base: base.to_owned(),
                offset,
            },
            _ => {
                return Err(TemplateError::UnknownVariable {
                    name: other.to_owned(),
                })
            }
        },
    })
}

/// Quote one form value as a single POSIX shell word. This only makes the
/// value safe to place in a command line; it does not authorize execution.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Quote a shell word for an explicitly reported terminal shell. Fish has
/// different single-quote escaping rules from POSIX shells.
fn shell_quote_for_context(value: &str, shell: &str) -> Option<String> {
    match shell {
        "bash" | "zsh" => Some(shell_quote(value)),
        "fish" => Some(format!(
            "'{}'",
            value.replace('\\', "\\\\").replace('\'', "\\'")
        )),
        _ => None,
    }
}

/// The value of one variable. `name` is its source text, for errors.
/// Includes and `{{cursor}}` depend on where they appear, so callers handle
/// them; reaching them here means they are not allowed in this position.
fn evaluate<'a>(
    variable: &Variable,
    name: &str,
    context: &'a TemplateContext,
    named: &mut HashMap<String, SensitiveText>,
) -> Result<RenderValue<'a>, TemplateError> {
    let overflow = || TemplateError::DateArithmeticOverflow {
        name: name.to_owned(),
    };
    Ok(match variable {
        Variable::Clock(base) => {
            RenderValue::owned(format_clock(base, context.unix_timestamp).ok_or_else(overflow)?)
        }
        Variable::ClockOffset { base, offset } => {
            let adjusted = offset
                .apply(context.unix_timestamp, &ClockZone::of(base))
                .ok_or_else(overflow)?;
            RenderValue::owned(format_clock(base, adjusted).ok_or_else(overflow)?)
        }
        Variable::FormattedClock {
            base,
            offset,
            format,
        } => {
            let timestamp = offset
                .apply(context.unix_timestamp, &ClockZone::of(base))
                .ok_or_else(overflow)?;
            let utc_offset = if base.starts_with("local_") {
                Some(local_utc_offset(timestamp).ok_or_else(overflow)?)
            } else {
                None
            };
            RenderValue::owned(crate::template_dynamic::format_date(
                format,
                i64::try_from(timestamp).map_err(|_| overflow())?,
                utc_offset,
            )?)
        }
        Variable::ZonedClock {
            base,
            offset,
            zone,
            format,
        } => {
            let zone = ClockZone::Named(zone);
            let timestamp = offset
                .apply(context.unix_timestamp, &zone)
                .ok_or_else(overflow)?;
            let signed = i64::try_from(timestamp).map_err(|_| overflow())?;
            let utc_offset = zone.utc_offset(timestamp).ok_or_else(overflow)?;
            RenderValue::owned(match format {
                Some(format) => {
                    crate::template_dynamic::format_date(format, signed, Some(utc_offset))?
                }
                None => format_clock_with_offset(base, timestamp, Some(utc_offset))
                    .ok_or_else(overflow)?,
            })
        }
        Variable::Username => RenderValue::Borrowed(context.username.as_str()),
        Variable::Hostname => RenderValue::Borrowed(context.hostname.as_str()),
        Variable::UnixTimestamp => RenderValue::owned(context.unix_timestamp.to_string()),
        Variable::Newline => RenderValue::Borrowed("\n"),
        Variable::Tab => RenderValue::Borrowed("\t"),
        Variable::Clipboard => match &context.clipboard {
            None => return Err(TemplateError::ClipboardDisabled),
            Some(_) if context.validating => RenderValue::Borrowed(""),
            Some(reader) => {
                RenderValue::owned((reader.0)().ok_or(TemplateError::ClipboardUnavailable)?)
            }
        },
        Variable::Capture(name) => {
            RenderValue::Borrowed(context.captures.get(name).map_or("", String::as_str))
        }
        Variable::Field(field) => match context.fields.get(&field.key) {
            Some(value) => {
                field
                    .validate_value(value)
                    .map_err(|_| TemplateError::InvalidField)?;
                RenderValue::Borrowed(value)
            }
            None if context.validating => RenderValue::Borrowed(""),
            None => return Err(TemplateError::FieldValueMissing),
        },
        Variable::ShellQuotedField(field) => match context.fields.get(&field.key) {
            Some(value) => {
                field
                    .validate_value(value)
                    .map_err(|_| TemplateError::InvalidField)?;
                // Any control character is refused: a carriage return typed
                // into a terminal acts as Enter and would run the command
                // before the operator has reviewed it.
                if value.chars().any(char::is_control) {
                    return Err(TemplateError::InvalidField);
                }
                RenderValue::owned(shell_quote(value))
            }
            None if context.validating => RenderValue::Borrowed("''"),
            None => return Err(TemplateError::FieldValueMissing),
        },
        Variable::SessionContext(field) => match context
            .session_context
            .as_ref()
            .and_then(|report| field.get(report))
        {
            Some(value) if !value.chars().any(char::is_control) => RenderValue::Borrowed(value),
            Some(_) => {
                return Err(TemplateError::SessionContextUnavailable {
                    field: field.name(),
                })
            }
            None if context.validating => RenderValue::Borrowed(""),
            None => {
                return Err(TemplateError::SessionContextUnavailable {
                    field: field.name(),
                })
            }
        },
        Variable::ShellQuotedSessionContext(field) => match context
            .session_context
            .as_ref()
            .and_then(|report| field.get(report))
        {
            Some(value) if !value.chars().any(char::is_control) => {
                let quoted = context
                    .session_context
                    .as_ref()
                    .and_then(|report| report.shell.as_deref())
                    .and_then(|shell| shell_quote_for_context(value, shell))
                    .ok_or(TemplateError::SessionContextUnavailable { field: "shell" })?;
                RenderValue::owned(quoted)
            }
            Some(_) => {
                return Err(TemplateError::SessionContextUnavailable {
                    field: field.name(),
                })
            }
            None if context.validating => RenderValue::Borrowed("''"),
            None => {
                return Err(TemplateError::SessionContextUnavailable {
                    field: field.name(),
                })
            }
        },
        Variable::Env(variable) => {
            RenderValue::Borrowed(context.env.get(variable).map(String::as_str).ok_or_else(
                || TemplateError::EnvNotAllowed {
                    name: variable.clone(),
                },
            )?)
        }
        Variable::ShellQuotedEnv(variable) => {
            let value = context
                .env
                .get(variable)
                .ok_or_else(|| TemplateError::EnvNotAllowed {
                    name: variable.clone(),
                })?;
            let shell = context
                .session_context
                .as_ref()
                .and_then(|report| report.shell.as_deref())
                .ok_or(TemplateError::SessionContextUnavailable { field: "shell" })?;
            RenderValue::owned(
                shell_quote_for_context(value, shell)
                    .ok_or(TemplateError::SessionContextUnavailable { field: "shell" })?,
            )
        }
        Variable::Uuid => RenderValue::owned(crate::template_dynamic::uuid_v4()?),
        Variable::NamedUuid(label) => match named.get(label) {
            Some(value) => RenderValue::Owned(value.clone()),
            None => {
                let value = SensitiveText::from(crate::template_dynamic::uuid_v4()?);
                named.insert(label.clone(), value.clone());
                RenderValue::Owned(value)
            }
        },
        Variable::Random(spec) => RenderValue::owned(crate::template_dynamic::random_value(spec)?),
        Variable::Cursor | Variable::Snippet(_) => {
            return Err(TemplateError::UnknownVariable {
                name: name.to_owned(),
            })
        }
    })
}

enum RenderValue<'a> {
    Borrowed(&'a str),
    Owned(SensitiveText),
}

impl<'a> RenderValue<'a> {
    fn owned(value: String) -> Self {
        Self::Owned(SensitiveText::from(value))
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(value) => value,
            Self::Owned(value) => value.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Literal(String),
    Variable {
        name: String,
        variable: Variable,
    },
    /// `{{cursor}}`, with its source offset for error reports.
    Cursor {
        offset: usize,
    },
}

/// A template parsed once into literal text and variables. Rendering it
/// gives exactly what [`render_template_with_cursor`] gives for the source
/// text, without scanning or parsing it again; validation compiles each
/// replacement and the engine renders the compiled form. Both share one
/// variable parser and evaluator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledTemplate {
    segments: Vec<Segment>,
    /// Total literal bytes, to size the output once.
    literal_bytes: usize,
}

impl CompiledTemplate {
    pub fn compile(template: &str) -> Result<Self, TemplateError> {
        let mut segments = Vec::new();
        let mut literal = String::new();
        let mut cursor = 0;
        while let Some(relative_start) = template[cursor..].find("{{") {
            let start = cursor + relative_start;
            literal.push_str(&literal_text(&template[cursor..start]));
            if template[start..].starts_with(LITERAL_OPEN) {
                literal.push_str("{{");
                cursor = start + LITERAL_OPEN.len();
                continue;
            }
            let variable_start = start + 2;
            let Some(relative_end) = template[variable_start..].find("}}") else {
                return Err(TemplateError::Unclosed { offset: start });
            };
            let end = variable_start + relative_end;
            let name = template[variable_start..end].trim();
            if name.is_empty() {
                return Err(TemplateError::EmptyVariable { offset: start });
            }
            if !literal.is_empty() {
                segments.push(Segment::Literal(std::mem::take(&mut literal)));
            }
            segments.push(match parse_variable(name)? {
                Variable::Cursor => Segment::Cursor { offset: start },
                variable => Segment::Variable {
                    name: name.to_owned(),
                    variable,
                },
            });
            cursor = end + 2;
        }
        literal.push_str(&literal_text(&template[cursor..]));
        if !literal.is_empty() {
            segments.push(Segment::Literal(literal));
        }
        let literal_bytes = segments
            .iter()
            .map(|segment| match segment {
                Segment::Literal(text) => text.len(),
                _ => 0,
            })
            .sum();
        Ok(Self {
            segments,
            literal_bytes,
        })
    }

    /// Render with `{{cursor}}` support; see [`render_template_with_cursor`].
    pub fn render_with_cursor(
        &self,
        context: &TemplateContext,
    ) -> Result<(String, Option<usize>), TemplateError> {
        self.render_sensitive_with_cursor(context)
            .map(|(rendered, position)| (rendered.into_string(), position))
    }

    pub(crate) fn render_sensitive_with_cursor(
        &self,
        context: &TemplateContext,
    ) -> Result<(SensitiveText, Option<usize>), TemplateError> {
        self.render_sensitive_with_cursor_and_budget(context, RenderBudget::new())
    }

    /// Evaluate a compiled template during configuration validation. This
    /// checks includes and runtime variable constraints with deterministic
    /// work limits, without making validity depend on a wall-clock deadline.
    pub(crate) fn validate_with_cursor(
        &self,
        context: &TemplateContext,
    ) -> Result<(), TemplateError> {
        self.render_sensitive_with_cursor_and_budget(context, RenderBudget::for_validation())
            .map(|_| ())
    }

    fn render_sensitive_with_cursor_and_budget(
        &self,
        context: &TemplateContext,
        mut budget: RenderBudget,
    ) -> Result<(SensitiveText, Option<usize>), TemplateError> {
        let (rendered, position) =
            self.render_with_budget(context, true, MAX_RENDERED_BYTES, &mut budget)?;
        let cursor_offset = position.map(|position| rendered[position..].graphemes(true).count());
        Ok((rendered, cursor_offset))
    }

    fn render_with_budget(
        &self,
        context: &TemplateContext,
        allow_cursor: bool,
        maximum_bytes: usize,
        budget: &mut RenderBudget,
    ) -> Result<(SensitiveText, Option<usize>), TemplateError> {
        let mut rendered =
            SensitiveText::new(String::with_capacity(self.literal_bytes.min(maximum_bytes)));
        let mut cursor_position = None;
        let mut named = HashMap::<String, SensitiveText>::new();
        for segment in &self.segments {
            budget.operation()?;
            let value = match segment {
                Segment::Literal(text) => RenderValue::Borrowed(text.as_str()),
                Segment::Cursor { offset } if allow_cursor => {
                    if cursor_position.is_some() {
                        return Err(TemplateError::MultipleCursors { offset: *offset });
                    }
                    cursor_position = Some(rendered.len());
                    continue;
                }
                Segment::Cursor { .. } => {
                    return Err(TemplateError::UnknownVariable {
                        name: "cursor".to_owned(),
                    })
                }
                Segment::Variable {
                    variable: Variable::Snippet(trigger),
                    ..
                } => {
                    let remaining = maximum_bytes.saturating_sub(rendered.len());
                    RenderValue::Owned(
                        render_include(trigger, context, 0, remaining, false, budget, &mut named)?
                            .0,
                    )
                }
                Segment::Variable { name, variable } => {
                    evaluate(variable, name, context, &mut named)?
                }
            };
            push_bounded(&mut rendered, value.as_str(), maximum_bytes, false)?;
        }
        Ok((rendered, cursor_position))
    }
}

/// A formatted clock variable, `date:FORMAT` or `local_date+1d:FORMAT`:
/// its base name, offset, and format. Every clock base accepts a
/// format; the base only chooses UTC or local time.
fn formatted_clock_spec(name: &str) -> Option<(&str, ClockOffset, &str)> {
    let (spec, format) = name.split_once(':')?;
    let spec = spec.trim();
    let (base, offset) = parse_offset_variable(spec).unwrap_or((spec, ClockOffset::default()));
    matches!(
        base,
        "date" | "time" | "datetime" | "local_date" | "local_time" | "local_datetime"
    )
    .then_some((base, offset, format))
}

/// A zoned clock variable, `date@ZONE`, `date+1d@ZONE` or `date@ZONE:FORMAT`:
/// its base name, offset, zone name, and format. The zone comes
/// after the offset because zone names contain `-` and `+` (`Etc/GMT-5`).
fn zoned_clock_spec(name: &str) -> Option<(&str, ClockOffset, &str, Option<&str>)> {
    let (spec, format) = match name.split_once(':') {
        Some((spec, format)) => (spec, Some(format)),
        None => (name, None),
    };
    let (clock, zone) = spec.split_once('@')?;
    let clock = clock.trim();
    let (base, offset) = parse_offset_variable(clock).unwrap_or((clock, ClockOffset::default()));
    is_clock_base(base).then_some((base, offset, zone.trim(), format))
}

/// An IANA time zone from the system's tz database (`/usr/share/zoneinfo`),
/// read when the template is validated, so a misspelled or missing zone is
/// an error before the snippet is ever typed.
fn time_zone(name: &str) -> Result<jiff::tz::TimeZone, TemplateError> {
    let unknown = || TemplateError::UnknownTimeZone {
        zone: name.to_owned(),
    };
    // `Etc/Unknown` is jiff's placeholder, not a zone; POSIX TZ strings and
    // fixed offsets are not IANA names either.
    if name.is_empty() || name.eq_ignore_ascii_case("Etc/Unknown") {
        return Err(unknown());
    }
    jiff::tz::db().get(name).map_err(|_| unknown())
}

/// The offset of a clock variable. Days and weeks are calendar days: the
/// same clock time on another date, whatever daylight saving time does in
/// between. As 24-hour steps, `{{local_date+1d}}` skipped a day late in the
/// evening before clocks went forward and stayed on the same one early on
/// the day they went back. Hours and minutes are elapsed time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ClockOffset {
    days: i64,
    seconds: i64,
}

impl ClockOffset {
    /// `timestamp` moved by this offset in `zone`. `None` if the result
    /// cannot be represented.
    fn apply(self, timestamp: u64, zone: &ClockZone<'_>) -> Option<u64> {
        if self.days == 0 {
            return timestamp.checked_add_signed(self.seconds);
        }
        // The target clock time, in seconds as if it were UTC.
        let clock = i64::try_from(timestamp)
            .ok()?
            .checked_add(zone.utc_offset(timestamp)?)?
            .checked_add(self.days.checked_mul(86_400)?)?;
        zone.instant(clock)
    }
}

/// The zone a clock variable is shown in.
enum ClockZone<'a> {
    Utc,
    /// The system's zone, from libc so that a change of it is followed.
    System,
    Named(&'a jiff::tz::TimeZone),
}

impl ClockZone<'_> {
    /// The zone of an unzoned clock variable.
    fn of(base: &str) -> Self {
        if base.starts_with("local_") {
            Self::System
        } else {
            Self::Utc
        }
    }

    /// Seconds east of UTC at an instant.
    fn utc_offset(&self, timestamp: u64) -> Option<i64> {
        match self {
            Self::Utc => Some(0),
            Self::System => local_utc_offset(timestamp),
            Self::Named(zone) => {
                let instant = jiff::Timestamp::from_second(i64::try_from(timestamp).ok()?).ok()?;
                Some(i64::from(zone.to_offset(instant).seconds()))
            }
        }
    }

    /// The instant a clock in this zone shows `clock` (seconds as if it were
    /// UTC). A time shown twice, as clocks go back, means the first; a time
    /// skipped as they go forward moves on by what was skipped. This is the
    /// rule of RFC 5545 calendars and jiff's "compatible"; it depends only
    /// on the time asked for, not on the offset of today.
    fn instant(&self, clock: i64) -> Option<u64> {
        match self {
            Self::Utc => u64::try_from(clock).ok(),
            Self::System => instant_from_offsets(clock, local_utc_offset),
            Self::Named(zone) => {
                let civil =
                    jiff::tz::TimeZone::UTC.to_datetime(jiff::Timestamp::from_second(clock).ok()?);
                let instant = zone.to_ambiguous_timestamp(civil).compatible().ok()?;
                u64::try_from(instant.as_second()).ok()
            }
        }
    }
}

/// [`ClockZone::instant`] for a zone known only by its offset at an instant.
/// UTC offsets are within 14 hours of zero, so one a day on either side of
/// the clock time is the offset before and after any change near it.
fn instant_from_offsets(clock: i64, utc_offset: impl Fn(u64) -> Option<i64>) -> Option<u64> {
    let offset_at = |instant: i64| utc_offset(u64::try_from(instant.max(0)).ok()?);
    let before = offset_at(clock.checked_sub(86_400)?)?;
    let after = offset_at(clock.checked_add(86_400)?)?;
    // The earlier instant first: a larger offset is further ahead of UTC.
    for offset in [before.max(after), before.min(after)] {
        let instant = clock.checked_sub(offset)?;
        if offset_at(instant)? == offset {
            return u64::try_from(instant).ok();
        }
    }
    u64::try_from(clock.checked_sub(before)?).ok()
}

/// Parses a variable name of the form `<base><sign><magnitude><unit>` (e.g.
/// `date+3d`, `datetime-90m`) into the base variable name and a signed
/// offset. Returns `None` for anything that doesn't match this
/// shape -- including on any arithmetic overflow -- so the caller falls
/// through to the same "unknown variable" error as any other typo, rather
/// than risking a panic on adversarial input (e.g. an imported Espanso
/// library is not a fully trusted source).
fn parse_offset_variable(name: &str) -> Option<(&str, ClockOffset)> {
    let sign_position = name.rfind(['+', '-'])?;
    let (base, rest) = name.split_at(sign_position);
    if base.is_empty() {
        return None;
    }
    let negative = rest.starts_with('-');
    let rest = &rest[1..];
    let unit = rest.chars().next_back()?;
    let magnitude_str = &rest[..rest.len() - unit.len_utf8()];
    if magnitude_str.is_empty() {
        return None;
    }
    let magnitude: i64 = magnitude_str.parse().ok()?;
    let magnitude = if negative { -magnitude } else { magnitude };
    let (mut days, mut seconds) = (0, 0);
    match unit {
        'd' => days = magnitude,
        'w' => days = magnitude.checked_mul(7)?,
        'h' => seconds = magnitude.checked_mul(3_600)?,
        'm' => seconds = magnitude.checked_mul(60)?,
        _ => return None,
    }
    // The same bound for every unit: what fits in seconds.
    days.checked_mul(86_400)?;
    Some((base, ClockOffset { days, seconds }))
}

/// Renders `template` like [`render_template`], additionally accepting one
/// `{{cursor}}` marker (whitespace inside the braces is allowed, as for every
/// other variable). The marker renders to nothing; the returned offset is how
/// many grapheme clusters follow it in the rendered text -- the offset callers
/// use to move the cursor back after typing the result. A second marker is an
/// error rather than silently ignored, since there is only one cursor.
///
/// `{{cursor}}` is deliberately not a variable accepted by `render_template`
/// itself: it only marks a position, which callers without cursor support
/// could not honor.
///
/// Used both by config validation (to accept `{{cursor}}` before
/// activation) and by the engine (to actually render it), so the two
/// agree on what is valid.
pub fn render_template_with_cursor(
    template: &str,
    context: &TemplateContext,
) -> Result<(String, Option<usize>), TemplateError> {
    render_template_with_cursor_sensitive(template, context)
        .map(|(rendered, offset)| (rendered.into_string(), offset))
}

pub(crate) fn render_template_with_cursor_sensitive(
    template: &str,
    context: &TemplateContext,
) -> Result<(SensitiveText, Option<usize>), TemplateError> {
    let (rendered, position) = render(template, context, true, MAX_RENDERED_BYTES)?;
    let cursor_offset = position.map(|position| rendered[position..].graphemes(true).count());
    Ok((rendered, cursor_offset))
}

fn push_bounded(
    output: &mut SensitiveText,
    value: &str,
    maximum_bytes: usize,
    preview: bool,
) -> Result<bool, TemplateError> {
    if preview {
        if output.len() >= maximum_bytes {
            return Ok(true);
        }
        let remaining = maximum_bytes.saturating_sub(output.len());
        // Scan only far enough to find a newline or prove the byte budget is
        // exhausted. This also keeps a huge first line from requiring a full
        // pass before it can be truncated.
        let inspect_len = value.len().min(remaining.saturating_add(1));
        let line_end = value.as_bytes()[..inspect_len]
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap_or(value.len());
        let mut byte_end = line_end.min(remaining);
        while !value.is_char_boundary(byte_end) {
            byte_end -= 1;
        }
        output.push_str(&value[..byte_end]);
        return Ok(byte_end < value.len() || output.len() >= maximum_bytes);
    }
    if output.len().saturating_add(value.len()) > maximum_bytes {
        return Err(TemplateError::RenderedTooLarge {
            maximum: maximum_bytes,
        });
    }
    output.push_str(value);
    Ok(false)
}

/// Render a clock variable. The plain names are UTC; the `local_` names use
/// the system time zone's offset at that instant, so DST is honored for date
/// offsets too. `None` if the instant cannot be represented.
fn format_clock(name: &str, timestamp: u64) -> Option<String> {
    match name {
        "date" | "time" | "datetime" => format_clock_with_offset(name, timestamp, None),
        "local_date" | "local_time" | "local_datetime" => format_clock_with_offset(
            &name["local_".len()..],
            timestamp,
            Some(local_utc_offset(timestamp)?),
        ),
        _ => None,
    }
}

/// `offset` is seconds east of UTC; `None` renders UTC with a `Z` suffix.
fn format_clock_with_offset(name: &str, timestamp: u64, offset: Option<i64>) -> Option<String> {
    // Signed: a local instant west of UTC may precede the Unix epoch.
    let shifted = i64::try_from(timestamp)
        .ok()?
        .checked_add(offset.unwrap_or(0))?;
    Some(match name {
        "date" => format_signed_date(shifted),
        "time" => format_signed_time(shifted),
        "datetime" => {
            let zone = match offset {
                None => "Z".to_owned(),
                Some(offset) => {
                    let sign = if offset < 0 { '-' } else { '+' };
                    let minutes = offset.unsigned_abs() / 60;
                    format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
                }
            };
            format!(
                "{}T{}{zone}",
                format_signed_date(shifted),
                format_signed_time(shifted)
            )
        }
        _ => return None,
    })
}

/// The kernel's current host name. Read on every render rather than cached:
/// a long-running daemon must follow `hostnamectl set-hostname`, and
/// `/etc/hostname` (read before) is only the static name, empty or missing
/// when the name comes from DHCP or a transient setting.
fn current_hostname() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .trim()
        .to_owned()
}

// POSIX; the `libc` crate does not bind it.
unsafe extern "C" {
    fn tzset();
}

/// Seconds east of UTC for the system time zone at `timestamp`.
fn local_utc_offset(timestamp: u64) -> Option<i64> {
    let time = libc::time_t::try_from(timestamp).ok()?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // glibc's localtime_r reads the time zone only once per process, so a
    // long-running daemon kept the zone it started with after the system
    // zone changed (travel, `timedatectl set-timezone`). tzset re-reads TZ
    // and /etc/localtime when they change; glibc serializes it internally.
    // SAFETY: tzset takes no arguments and only updates libc's zone state.
    unsafe { tzset() };
    // SAFETY: both pointers are valid for the call; localtime_r is the
    // reentrant variant and fully initializes `local` when it succeeds.
    let result = unsafe { libc::localtime_r(&time, local.as_mut_ptr()) };
    if result.is_null() {
        return None;
    }
    // SAFETY: localtime_r returned non-null, so `local` is initialized.
    let offset = unsafe { local.assume_init() }.tm_gmtoff;
    // `tm_gmtoff` is a C long: already i64 on 64-bit targets, i32 elsewhere.
    #[allow(clippy::useless_conversion)]
    Some(i64::from(offset))
}

fn format_signed_time(timestamp: i64) -> String {
    let seconds = timestamp.rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        (seconds % 3_600) / 60,
        seconds % 60
    )
}

pub(crate) fn format_date(timestamp: u64) -> String {
    format_signed_date(i64::try_from(timestamp).unwrap_or(i64::MAX))
}

fn format_signed_date(timestamp: i64) -> String {
    let (year, month, day) = civil_from_days(timestamp.div_euclid(86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

// Gregorian UTC conversion, adapted from the public-domain civil_from_days
// algorithm. Keeping this local avoids a runtime dependency or shell command.
pub(crate) fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendering_bounds_exponential_empty_include_graphs() {
        let mut snippets = HashMap::new();
        for level in 0..7 {
            let replacement = format!("{{{{snippet:t{}}}}}", level + 1).repeat(10);
            snippets.insert(format!("t{level}"), replacement.into());
        }
        snippets.insert("t7".into(), String::new().into());
        let context = TemplateContext {
            snippets: Arc::new(snippets),
            ..TemplateContext::default()
        };

        assert!(matches!(
            render_template("{{snippet:t0}}", &context),
            Err(TemplateError::RenderBudgetExceeded)
        ));
    }

    #[test]
    fn validation_budget_is_deterministic_and_has_no_wall_clock_deadline() {
        let mut budget = RenderBudget::for_validation();
        assert!(budget.deadline.is_none());
        for _ in 0..MAX_RENDER_OPERATIONS {
            budget.operation().unwrap();
        }
        assert_eq!(budget.operation(), Err(TemplateError::RenderBudgetExceeded));
    }

    #[test]
    fn duration_validators_accept_only_the_syntax_their_tools_understand() {
        let duration = FormFieldValidation::parse("duration").unwrap();
        assert!(duration.accepts("15m"));
        assert!(duration.accepts("1h30m"));
        assert!(!duration.accepts("1 hour ago"));
        assert!(!duration.accepts("0s"));
        let relative = FormFieldValidation::parse("relative-time").unwrap();
        assert!(relative.accepts("1 hour ago"));
        assert!(relative.accepts("30 minutes ago"));
        assert!(!relative.accepts("15m"));
        assert!(!relative.accepts("+1 hour ago"));
        assert!(!relative.accepts("1  hour ago"));
    }

    #[test]
    fn dns_subdomain_validator_accepts_valid_names_and_rejects_hostile_values() {
        let validator = FormFieldValidation::parse("dns-subdomain").unwrap();
        assert!(validator.accepts("api-v2.example.net"));
        assert!(validator.accepts("pod-1"));
        assert!(!validator.accepts("API.example.net"));
        assert!(!validator.accepts("api.example.net --help"));
        assert!(!validator.accepts("api..example.net"));
    }

    #[test]
    fn clipboard_variable_is_adopted_by_sensitive_storage_without_copying() {
        let original_pointer = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pointer_from_reader = Arc::clone(&original_pointer);
        let context = TemplateContext {
            clipboard: Some(ClipboardReader(Arc::new(move || {
                let value = String::from("synthetic clipboard secret");
                pointer_from_reader.store(
                    value.as_ptr() as usize,
                    std::sync::atomic::Ordering::Relaxed,
                );
                Some(value)
            }))),
            ..TemplateContext::default()
        };

        let value = evaluate(
            &Variable::Clipboard,
            "clipboard",
            &context,
            &mut HashMap::new(),
        )
        .unwrap();
        let RenderValue::Owned(value) = value else {
            panic!("clipboard values must have zeroizing ownership");
        };
        assert_eq!(value.as_str(), "synthetic clipboard secret");
        assert_eq!(
            value.as_ptr() as usize,
            original_pointer.load(std::sync::atomic::Ordering::Relaxed),
            "the clipboard String allocation should move into protected storage"
        );
        assert_eq!(format!("{value:?}"), "[REDACTED]");
    }

    #[test]
    fn partial_clipboard_render_failure_does_not_return_rendered_plaintext() {
        let template = "prefix {{clipboard}} {{field:needs_input}}";
        let context = TemplateContext {
            clipboard: Some(ClipboardReader(Arc::new(|| {
                Some("synthetic partial-render secret".to_owned())
            }))),
            ..TemplateContext::default()
        };
        let compiled = CompiledTemplate::compile(template).unwrap();
        for error in [
            render_template(template, &context).unwrap_err(),
            compiled.render_sensitive_with_cursor(&context).unwrap_err(),
        ] {
            assert!(!error
                .to_string()
                .contains("synthetic partial-render secret"));
            assert!(!format!("{error:?}").contains("synthetic partial-render secret"));
        }
    }

    #[test]
    fn local_today_reports_an_unrepresentable_timestamp() {
        assert_eq!(local_date_at(u64::MAX), Err(DateError::Unrepresentable));
        assert_ne!(local_date_at(u64::MAX).ok().as_deref(), Some("1970-01-01"));
    }

    #[test]
    fn preview_renderer_stops_at_its_output_budget_for_large_templates() {
        let context = TemplateContext::default();
        assert_eq!(
            render_template_preview(&"x".repeat(1024 * 1024), &context, 512).unwrap(),
            "x".repeat(512)
        );
        assert_eq!(
            render_template_preview(
                &format!("{}{{{{unknown}}}}", "y".repeat(512)),
                &context,
                512
            )
            .unwrap(),
            "y".repeat(512)
        );
        assert_eq!(
            render_template_preview("a🙂z", &context, 2).unwrap(),
            "a",
            "preview truncation must not split a UTF-8 scalar"
        );
        assert_eq!(
            render_template_preview("hello {{username}}", &context, 512).unwrap(),
            format!("hello {}", context.username)
        );
        assert_eq!(
            render_template_preview(
                &format!("first line\n{}{{{{unknown}}}}", "x".repeat(1024 * 1024)),
                &context,
                512
            )
            .unwrap(),
            "first line"
        );
        assert_eq!(
            render_template_preview(
                &format!("{{{{newline}}}}{}", "x".repeat(1024 * 1024)),
                &context,
                512
            )
            .unwrap(),
            ""
        );

        let mut snippets = HashMap::new();
        snippets.insert(
            "signature".into(),
            format!("included line\n{{{{cursor}}}}{}", "x".repeat(1024 * 1024)).into(),
        );
        let context = TemplateContext {
            snippets: Arc::new(snippets),
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template_preview("{{snippet:signature}}", &context, 512).unwrap(),
            "included line"
        );
        assert!(matches!(
            render_template("{{snippet:signature}}", &context),
            Err(TemplateError::CursorInInclude)
        ));
        assert_eq!(
            render_template("first line\nsecond line", &context).unwrap(),
            "first line\nsecond line"
        );
    }

    #[test]
    fn compiled_templates_render_what_the_streaming_renderer_renders() {
        // Includes and previews still go through the streaming renderer; both
        // share one variable parser and evaluator, and must agree.
        let mut snippets = HashMap::new();
        snippets.insert("sig".into(), "-- {{username}} @ {{hostname}}".into());
        snippets.insert("outer".into(), "[{{snippet:sig}}]".into());
        let mut env = BTreeMap::new();
        env.insert("TEAM".to_owned(), "platform".to_owned());
        let context = TemplateContext {
            username: "ada".into(),
            hostname: "workstation".into(),
            unix_timestamp: 86_400 * 365,
            env: Arc::new(env),
            snippets: Arc::new(snippets),
            ..TemplateContext::default()
        };
        for template in [
            "plain text",
            "",
            "{{username}}{{hostname}}{{unix_timestamp}}",
            "a{{tab}}b{{newline}}c",
            "{{date}} {{time}} {{datetime}} {{date+1d}} {{time-2h}}",
            "{{date:%Y/%m/%d}} {{datetime+1w:%H}}",
            "literal {{{{ braces }}}} kept",
            "}}}} alone and {{{{",
            "team={{env:TEAM}}",
            "{{snippet:outer}} after",
            "  {{  username  }}  ",
        ] {
            let compiled = CompiledTemplate::compile(template).unwrap();
            let rendered = compiled.render_with_cursor(&context).unwrap().0;
            if !rendered.contains('\n') {
                assert_eq!(
                    render_template_preview(template, &context, usize::MAX).unwrap(),
                    rendered,
                    "{template}"
                );
            }
            let streamed = render_nested(
                template,
                &context,
                false,
                0,
                MAX_RENDERED_BYTES,
                false,
                &mut RenderBudget::new(),
                &mut HashMap::new(),
            )
            .unwrap()
            .0;
            assert_eq!(
                compiled
                    .render_with_budget(
                        &context,
                        false,
                        MAX_RENDERED_BYTES,
                        &mut RenderBudget::new(),
                    )
                    .unwrap()
                    .0,
                streamed,
                "{template}"
            );
        }
    }

    #[test]
    fn compiled_templates_reject_static_errors_and_keep_runtime_ones_for_render() {
        for (template, expected) in [
            ("{{nope}}", "unknown"),
            ("{{", "unclosed"),
            ("{{ }}", "empty"),
            ("{{uuid:}}", "uuid"),
            ("{{shoe+1d}}", "unknown"),
        ] {
            let error = CompiledTemplate::compile(template).unwrap_err();
            let matched = match expected {
                "unknown" => matches!(error, TemplateError::UnknownVariable { .. }),
                "unclosed" => matches!(error, TemplateError::Unclosed { .. }),
                "empty" => matches!(error, TemplateError::EmptyVariable { .. }),
                _ => matches!(error, TemplateError::InvalidUuidName),
            };
            assert!(matched, "{template}: {error:?}");
        }
        // These depend on the render context, so they compile and fail at
        // render time exactly as before.
        let context = TemplateContext::default();
        for template in ["{{env:UNSET}}", "{{snippet:missing}}", "{{clipboard}}"] {
            let compiled = CompiledTemplate::compile(template).unwrap();
            assert!(compiled.render_with_cursor(&context).is_err(), "{template}");
        }
        let cursor = CompiledTemplate::compile("a{{cursor}}b{{cursor}}").unwrap();
        assert!(matches!(
            cursor.render_with_cursor(&context),
            Err(TemplateError::MultipleCursors { offset: 12 })
        ));
        assert!(matches!(
            render_template("a{{cursor}}b", &context),
            Err(TemplateError::UnknownVariable { .. })
        ));
        let one = CompiledTemplate::compile("<{{cursor}}>").unwrap();
        assert_eq!(
            one.render_with_cursor(&context).unwrap(),
            ("<>".to_owned(), Some(1))
        );
        // A named UUID is one value within a render and fresh across renders.
        let named = CompiledTemplate::compile("{{uuid:a}} {{uuid:a}}").unwrap();
        let first = named.render_with_cursor(&context).unwrap().0;
        let (left, right) = first.split_once(' ').unwrap();
        assert_eq!(left, right);
        assert_ne!(named.render_with_cursor(&context).unwrap().0, first);
    }

    #[test]
    fn renders_builtins_without_shelling_out() {
        let context = TemplateContext {
            username: "ada".into(),
            hostname: "workstation".into(),
            unix_timestamp: 0,
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template(
                "Hi {{username}} on {{hostname}} {{date}} {{time}}{{newline}}",
                &context
            )
            .unwrap(),
            "Hi ada on workstation 1970-01-01 00:00:00\n"
        );
    }

    #[test]
    fn local_clock_variables_apply_the_utc_offset() {
        // 2024-01-01T00:30:00Z
        let timestamp = 1_704_069_000;
        assert_eq!(
            format_clock_with_offset("datetime", timestamp, None).as_deref(),
            Some("2024-01-01T00:30:00Z")
        );
        // West of UTC the local calendar day is still the previous one.
        assert_eq!(
            format_clock_with_offset("date", timestamp, Some(-5 * 3_600)).as_deref(),
            Some("2023-12-31")
        );
        assert_eq!(
            format_clock_with_offset("datetime", timestamp, Some(-5 * 3_600)).as_deref(),
            Some("2023-12-31T19:30:00-05:00")
        );
        assert_eq!(
            format_clock_with_offset("datetime", timestamp, Some(5 * 3_600 + 45 * 60)).as_deref(),
            Some("2024-01-01T06:15:00+05:45")
        );
        // Validation renders at the epoch; a western zone must still format.
        assert_eq!(
            format_clock_with_offset("datetime", 0, Some(-8 * 3_600)).as_deref(),
            Some("1969-12-31T16:00:00-08:00")
        );
    }

    #[test]
    fn local_clock_variables_render_with_the_system_offset() {
        let context = TemplateContext {
            unix_timestamp: 1_704_069_000,
            ..TemplateContext::default()
        };
        let offset = local_utc_offset(context.unix_timestamp).unwrap();
        assert_eq!(
            render_template("{{local_datetime}}", &context).unwrap(),
            format_clock_with_offset("datetime", context.unix_timestamp, Some(offset)).unwrap()
        );
        let tomorrow = context.unix_timestamp + 86_400;
        assert_eq!(
            render_template("{{local_date+1d}}", &context).unwrap(),
            format_clock_with_offset("date", tomorrow, Some(local_utc_offset(tomorrow).unwrap()))
                .unwrap()
        );
        for template in ["{{local_date}}", "{{local_time}}", "{{local_datetime-1w}}"] {
            render_template(template, &context).unwrap();
        }
    }

    #[test]
    fn rejects_unknown_and_unclosed_variables() {
        let context = TemplateContext::default();
        assert!(matches!(
            render_template("{{secret}}", &context),
            Err(TemplateError::UnknownVariable { .. })
        ));
        assert!(matches!(
            render_template("{{date", &context),
            Err(TemplateError::Unclosed { .. })
        ));
    }

    #[test]
    fn cursor_marker_accepts_whitespace_and_rejects_a_second_marker() {
        let context = TemplateContext::default();
        assert_eq!(
            render_template_with_cursor("a {{ cursor }}bc", &context).unwrap(),
            ("a bc".to_owned(), Some(2))
        );
        assert_eq!(
            render_template_with_cursor("{{cursor}}{{newline}}x", &context).unwrap(),
            ("\nx".to_owned(), Some(2))
        );
        assert!(matches!(
            render_template_with_cursor("v{{cursor}} and v{{cursor}}", &context),
            Err(TemplateError::MultipleCursors { offset: 17 })
        ));
        // Plain rendering has no cursor to place, so the marker stays unknown.
        assert!(matches!(
            render_template("{{cursor}}", &context),
            Err(TemplateError::UnknownVariable { .. })
        ));
    }

    #[test]
    fn uses_long_year_safe_calendar_conversion() {
        let context = TemplateContext {
            unix_timestamp: 1_704_067_200, // 2024-01-01T00:00:00Z
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template("{{datetime}}", &context).unwrap(),
            "2024-01-01T00:00:00Z"
        );
    }

    #[test]
    fn zoned_clocks_use_the_zone_offset_at_that_instant() {
        // 2024-07-01T12:00:00Z: summer time in New York and Berlin.
        let summer = TemplateContext {
            unix_timestamp: 1_719_835_200,
            ..TemplateContext::default()
        };
        let render =
            |template: &str, context: &TemplateContext| render_template(template, context).unwrap();
        assert_eq!(
            render("{{datetime@America/New_York}}", &summer),
            "2024-07-01T08:00:00-04:00"
        );
        assert_eq!(render("{{time@Europe/Berlin}}", &summer), "14:00:00");
        assert_eq!(
            render("{{datetime@UTC}}", &summer),
            "2024-07-01T12:00:00+00:00"
        );
        // A zone with a half-hour offset, and a date that differs from UTC's.
        assert_eq!(
            render("{{datetime@Asia/Kolkata}}", &summer),
            "2024-07-01T17:30:00+05:30"
        );
        assert_eq!(
            render(
                "{{date@Pacific/Kiritimati}}",
                &TemplateContext {
                    unix_timestamp: 1_719_835_200 + 11 * 3_600,
                    ..TemplateContext::default()
                }
            ),
            "2024-07-02"
        );
        // A day offset across a DST change keeps the clock time; hours are
        // elapsed time.
        let winter = TemplateContext {
            unix_timestamp: 1_704_110_400, // 2024-01-01T12:00:00Z
            ..TemplateContext::default()
        };
        assert_eq!(render("{{time@America/New_York}}", &winter), "07:00:00");
        assert_eq!(
            render("{{datetime+182d@America/New_York}}", &winter),
            "2024-07-01T07:00:00-04:00"
        );
        assert_eq!(
            render("{{datetime+4368h@America/New_York}}", &winter),
            "2024-07-01T08:00:00-04:00"
        );
        // Zone names with `-` keep working, and so do formats.
        assert_eq!(
            render("{{time@America/Port-au-Prince}}", &winter),
            "07:00:00"
        );
        assert_eq!(render("{{date@Europe/Berlin:%H:%M}}", &summer), "14:00");
        assert_eq!(
            render("{{date+1d@Asia/Tokyo:%Y-%m-%d}}", &summer),
            "2024-07-02"
        );
    }

    #[test]
    fn day_offsets_are_calendar_days_across_clock_changes() {
        let render = |template: &str, unix_timestamp: u64| {
            render_template(
                template,
                &TemplateContext {
                    unix_timestamp,
                    ..TemplateContext::default()
                },
            )
            .unwrap()
        };
        // Berlin: clocks go forward on 2026-03-29 and back on 2026-10-25.
        let before_spring = 1_774_737_000; // 2026-03-28 23:30 +01:00
        assert_eq!(
            render("{{datetime@Europe/Berlin}}", before_spring),
            "2026-03-28T23:30:00+01:00"
        );
        assert_eq!(
            render("{{date+1d@Europe/Berlin}}", before_spring),
            "2026-03-29"
        );
        assert_eq!(
            render("{{date+1w@Europe/Berlin}}", before_spring),
            "2026-04-04"
        );
        let autumn = 1_792_881_000; // 2026-10-25 00:30 +02:00
        assert_eq!(
            render("{{datetime@Europe/Berlin}}", autumn),
            "2026-10-25T00:30:00+02:00"
        );
        assert_eq!(render("{{date+1d@Europe/Berlin}}", autumn), "2026-10-26");
        assert_eq!(
            render("{{date-1d@Europe/Berlin}}", autumn + 86_400),
            "2026-10-24"
        );
        // 02:30 happens twice on 2026-10-25. Both directions mean the first.
        let summer = 1_792_801_800; // 2026-10-24 02:30 +02:00
        let winter = summer + 49 * 3_600; // 2026-10-26 02:30 +01:00
        assert_eq!(
            render("{{datetime@Europe/Berlin}}", winter),
            "2026-10-26T02:30:00+01:00"
        );
        for (template, start) in [
            ("{{datetime+1d@Europe/Berlin}}", summer),
            ("{{datetime-1d@Europe/Berlin}}", winter),
        ] {
            assert_eq!(render(template, start), "2026-10-25T02:30:00+02:00");
        }
        // Lord Howe goes back half an hour on 2026-04-05: 01:45 is shown
        // twice, first at +11:00.
        let lord_howe = 1_775_227_500; // 2026-04-04 01:45 +11:00
        assert_eq!(
            render("{{datetime@Australia/Lord_Howe}}", lord_howe),
            "2026-04-04T01:45:00+11:00"
        );
        for (template, start) in [
            ("{{datetime+1d@Australia/Lord_Howe}}", lord_howe),
            (
                "{{datetime-1d@Australia/Lord_Howe}}",
                lord_howe + 2 * 86_400 + 1_800,
            ),
        ] {
            assert_eq!(render(template, start), "2026-04-05T01:45:00+11:00");
        }
        // 02:30 does not exist on 2026-03-29, so the clock shows 03:30.
        let skipped = before_spring - 21 * 3_600; // 2026-03-28 02:30 +01:00
        assert_eq!(
            render("{{datetime+1d@Europe/Berlin}}", skipped),
            "2026-03-29T03:30:00+02:00"
        );
    }

    /// The system zone is read through libc, named ones through jiff. Both
    /// must place every clock time at the same instant.
    #[test]
    fn system_and_named_zones_agree_on_every_clock_time() {
        for name in [
            "UTC",
            "Europe/Berlin",
            "America/New_York",
            "Australia/Lord_Howe", // changes by 30 minutes
            "Asia/Kathmandu",
            "America/Havana", // changes at midnight
            "Pacific/Apia",   // skipped 2011-12-30 altogether
        ] {
            let zone = jiff::tz::db().get(name).unwrap();
            let named = ClockZone::Named(&zone);
            for start in [1_324_900_000_i64, 1_767_225_600] {
                // Every quarter of an hour for a year and a bit.
                for step in 0..36_000 {
                    let clock = start + step * 900;
                    assert_eq!(
                        instant_from_offsets(clock, |instant| named.utc_offset(instant)),
                        named.instant(clock),
                        "{name} {clock}"
                    );
                }
            }
        }
    }

    #[test]
    fn day_offsets_fail_cleanly_outside_the_representable_range() {
        for template in [
            "{{date-30000d@Europe/Berlin}}",
            "{{local_date-30000d}}",
            "{{date+99999999999d@Europe/Berlin}}",
            "{{local_date+106751991167300d}}",
        ] {
            assert!(
                render_template(
                    template,
                    &TemplateContext {
                        unix_timestamp: 1_792_801_800,
                        ..TemplateContext::default()
                    }
                )
                .is_err(),
                "{template}"
            );
        }
    }

    #[test]
    fn unknown_or_misplaced_zones_are_errors() {
        let context = TemplateContext::default();
        for template in [
            "{{date@Mars/Olympus_Mons}}",
            "{{date@}}",
            "{{date@Etc/Unknown}}",
            "{{date@../../etc/passwd}}",
        ] {
            let error = render_template(template, &context).unwrap_err();
            assert!(
                matches!(error, TemplateError::UnknownTimeZone { .. }),
                "{template}: {error:?}"
            );
            assert_eq!(error.safe_summary(), "unknown time zone");
        }
        // `local_` already means the system zone.
        assert!(matches!(
            render_template("{{local_date@UTC}}", &context),
            Err(TemplateError::UnknownVariable { .. })
        ));
        // `@` inside a format is not a zone.
        assert_eq!(
            render_template(
                "{{date:%Y@x}}",
                &TemplateContext {
                    unix_timestamp: 0,
                    ..TemplateContext::default()
                }
            )
            .unwrap(),
            "1970@x"
        );
    }

    #[test]
    fn date_math_supports_day_and_week_offsets() {
        let context = TemplateContext {
            unix_timestamp: 1_704_067_200, // 2024-01-01T00:00:00Z (a Monday)
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template("{{date+3d}}", &context).unwrap(),
            "2024-01-04"
        );
        assert_eq!(
            render_template("{{date-1d}}", &context).unwrap(),
            "2023-12-31"
        );
        assert_eq!(
            render_template("{{date+1w}}", &context).unwrap(),
            "2024-01-08"
        );
    }

    #[test]
    fn date_math_supports_hour_and_minute_offsets_on_time_and_datetime() {
        let context = TemplateContext {
            unix_timestamp: 1_704_067_200, // 2024-01-01T00:00:00Z
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template("{{time+5h}}", &context).unwrap(),
            "05:00:00"
        );
        assert_eq!(
            render_template("{{datetime+90m}}", &context).unwrap(),
            "2024-01-01T01:30:00Z"
        );
    }

    #[test]
    fn date_math_offset_crossing_a_year_boundary_is_calendar_correct() {
        let context = TemplateContext {
            unix_timestamp: 1_704_067_200, // 2024-01-01T00:00:00Z
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template("{{date-1d}}", &context).unwrap(),
            "2023-12-31"
        );
    }

    #[test]
    fn date_math_rejects_malformed_or_overflowing_offsets_as_unknown_variables() {
        let context = TemplateContext::default();
        for template in [
            "{{date+3x}}",
            "{{date+}}",
            "{{date+99999999999999999999d}}",
            "{{date+999999999999999999w}}",
        ] {
            assert!(matches!(
                render_template(template, &context),
                Err(TemplateError::UnknownVariable { .. })
            ));
        }
    }

    #[test]
    fn cursor_offset_counts_combining_sequence_as_one_grapheme() {
        let (rendered, offset) =
            render_template_with_cursor("prefix{{cursor}}e\u{301}", &TemplateContext::default())
                .unwrap();

        assert_eq!(rendered, "prefixe\u{301}");
        assert_eq!(offset, Some(1));
    }

    #[test]
    fn cursor_offset_counts_zwj_emoji_as_one_grapheme() {
        let family = "👨‍👩‍👧‍👦";
        let (rendered, offset) = render_template_with_cursor(
            &format!("prefix{{{{cursor}}}}{family}"),
            &TemplateContext::default(),
        )
        .unwrap();

        assert_eq!(rendered, format!("prefix{family}"));
        assert_eq!(offset, Some(1));
    }

    #[test]
    fn cursor_offset_counts_emoji_modifier_as_one_grapheme() {
        let (rendered, offset) =
            render_template_with_cursor("prefix{{cursor}}👍🏽", &TemplateContext::default()).unwrap();

        assert_eq!(rendered, "prefix👍🏽");
        assert_eq!(offset, Some(1));
    }

    #[test]
    fn doubled_braces_render_literal_template_syntax() {
        let context = TemplateContext::default();
        let playbook = r#"name: "{{{{ item }}}}" on {{tab}}{{{{ansible_host}}}}"#;
        assert_eq!(
            render_template(playbook, &context).unwrap(),
            "name: \"{{ item }}\" on \t{{ansible_host}}"
        );
        // An escaped opener is not a marker, so nothing inside it is parsed.
        assert!(template_variables(r"{{{{ cursor }}}} {{tab}}") == vec!["tab"]);
        assert_eq!(
            render_template_with_cursor(r"{{{{ x }}}}{{cursor}}!", &context).unwrap(),
            ("{{ x }}!".to_owned(), Some(1))
        );
        // A lone `}}` in literal text is unchanged, as before.
        assert_eq!(render_template("a }} b", &context).unwrap(), "a }} b");
        assert_eq!(
            render_template_preview(r"{{{{ item }}}}", &context, 3).unwrap(),
            "{{ ",
            "previews stay within their budget"
        );
    }

    #[test]
    fn escaped_braces_mix_with_form_fields() {
        let template = r#"- hosts: {{field:hosts=all}}
  tasks:
    - ansible.builtin.package:
        name: "{{{{ item }}}}"
        state: {{choice:state=present|latest|absent}}
      loop: [{{field:package}}]"#;
        let fields = form_fields(template).unwrap();
        let labels: Vec<&str> = fields.iter().map(|field| field.label.as_str()).collect();
        assert_eq!(labels, ["hosts", "state", "package"]);
        let mut values = HashMap::new();
        values.insert("field:hosts".to_owned(), "web".to_owned());
        values.insert("choice:state".to_owned(), "latest".to_owned());
        values.insert("field:package".to_owned(), "nginx".to_owned());
        let context = TemplateContext {
            fields: Arc::new(values.into()),
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template(template, &context).unwrap(),
            r#"- hosts: web
  tasks:
    - ansible.builtin.package:
        name: "{{ item }}"
        state: latest
      loop: [nginx]"#
        );
    }

    #[test]
    fn shell_quoted_form_values_are_discovered_and_cannot_break_out_of_the_shell_word() {
        let template = "curl {{shellq:domain=example.net|required|max=253}} {{shellq:domain}}";
        let fields = form_fields(template).unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].key, "field:domain");
        assert!(fields[0].required);

        let values = [(
            "field:domain".to_owned(),
            "example.net'; touch /tmp/should-not-run; echo '".to_owned(),
        )]
        .into_iter()
        .collect();
        let context = TemplateContext {
            fields: Arc::new(values),
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template(template, &context).unwrap(),
            "curl 'example.net'\\''; touch /tmp/should-not-run; echo '\\''' 'example.net'\\''; touch /tmp/should-not-run; echo '\\'''"
        );

        for forbidden in ["\n", "\r", "\t", "\x1b", "\x07", "\x7f", "\u{0085}"] {
            let values = [("field:domain".to_owned(), format!("before{forbidden}after"))]
                .into_iter()
                .collect();
            let context = TemplateContext {
                fields: Arc::new(values),
                ..TemplateContext::default()
            };
            assert!(
                matches!(
                    render_template(template, &context),
                    Err(TemplateError::InvalidField)
                ),
                "control character U+{:04X} should be rejected",
                forbidden.chars().next().unwrap() as u32
            );
        }
    }

    #[test]
    fn session_context_templates_fail_closed_and_shell_quote_reported_values() {
        let report = crate::SessionContextReport {
            terminal_id: "tty-1-2".into(),
            session_id: "0123456789abcdef0123456789abcdef".into(),
            shell: Some("bash".into()),
            remote_host: Some("admin@db-prod".into()),
            environment: Some("production".into()),
            ..crate::SessionContextReport::default()
        };
        let context = TemplateContext {
            session_context: Some(report),
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template(
                "{{context:shell}} {{context:environment}} {{shellq:context:remote_host}}",
                &context
            )
            .unwrap(),
            "bash production 'admin@db-prod'"
        );

        let absent = TemplateContext::default();
        assert!(matches!(
            render_template("{{context:remote_host}}", &absent),
            Err(TemplateError::SessionContextUnavailable {
                field: "remote_host"
            })
        ));
        let validating = TemplateContext {
            validating: true,
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template("{{context:remote_host}}", &validating).unwrap(),
            ""
        );

        let hostile = crate::SessionContextReport {
            remote_host: Some("prod'; touch /tmp/owned; #".into()),
            ..context.session_context.unwrap()
        };
        let context = TemplateContext {
            session_context: Some(hostile),
            ..TemplateContext::default()
        };
        assert_eq!(
            render_template("ssh {{shellq:context:remote_host}}", &context).unwrap(),
            "ssh 'prod'\\''; touch /tmp/owned; #'"
        );
        let mut fish = context.clone();
        fish.session_context.as_mut().unwrap().shell = Some("fish".into());
        assert_eq!(
            render_template("ssh {{shellq:context:remote_host}}", &fish).unwrap(),
            "ssh 'prod\\'; touch /tmp/owned; #'"
        );
        let env: BTreeMap<String, String> =
            [("TARGET".into(), "prod'; touch /tmp/owned; #".into())]
                .into_iter()
                .collect();
        let env_context = TemplateContext {
            env: Arc::new(env),
            session_context: Some(crate::SessionContextReport {
                shell: Some("bash".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            render_template("ssh {{shellq:env:TARGET}}", &env_context).unwrap(),
            "ssh 'prod'\\''; touch /tmp/owned; #'"
        );
        assert!(matches!(
            render_template("ssh {{shellq:env:TARGET}}", &TemplateContext::default()),
            Err(TemplateError::EnvNotAllowed { .. })
        ));
        assert!(form_fields("{{shellq:context:remote_host}}")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn typed_infrastructure_fields_validate_names_ports_and_syntax_safe_values() {
        let fields = form_fields(
            "{{field:domain=example.com|required|validate=hostname}} {{field:service=api|required|validate=dns-label}} {{field:endpoint=127.0.0.1:8080|required|validate=host-port}} {{field:port=443|required|validate=port}} {{field:replicas=2|required|validate=positive-integer}} {{field:image=nginx:stable|required|validate=container-image}} {{field:description=API service|required|validate=single-line}} {{field:yaml=nginx|required|validate=yaml-string}} {{field:shell=nginx.service|required|validate=shell-single-quoted}} {{field:unit=api@blue.service|required|validate=systemd-unit}}",
        )
        .unwrap();
        let accepted = [
            "api.example.com",
            "api-1",
            "127.0.0.1:8080",
            "443",
            "2",
            "registry.example/team/api:v2",
            "API service",
            "nginx",
            "nginx.service",
            "api@blue.service",
        ];
        for (field, value) in fields.iter().zip(accepted) {
            assert!(
                field.validate_value(value).is_ok(),
                "{}: {value}",
                field.label
            );
        }

        for (field, value) in fields.iter().zip([
            "bad host",
            "UPPER_case",
            "127.0.0.1:99999",
            "0",
            "two",
            "nginx; touch /tmp/pwn",
            "two\nlines",
            "bad\"\nkey: value",
            "nginx.service'; reboot; #",
            "-oProxyCommand=touch /tmp/pwn",
        ]) {
            assert!(
                field.validate_value(value).is_err(),
                "{}: {value:?}",
                field.label
            );
        }
    }

    #[test]
    fn kubernetes_names_and_durations_reject_shell_and_type_confusion() {
        let fields = form_fields(
            "{{field:resource=api.v2|required|validate=kubernetes-name}} {{field:timeout=120s|required|validate=duration}}",
        )
        .unwrap();
        assert!(fields[0].validate_value("api.v2").is_ok());
        assert!(fields[1].validate_value("15m").is_ok());
        assert!(fields[0].validate_value("api; touch /tmp/pwn").is_err());
        assert!(fields[0].validate_value("api with spaces").is_err());
        assert!(fields[0].validate_value("поды").is_err());
        for invalid in ["120", "0s", "-1s", "1 s", "1e3s", "５s", "1m;id"] {
            assert!(
                fields[1].validate_value(invalid).is_err(),
                "unexpected duration acceptance: {invalid:?}"
            );
        }
    }

    #[test]
    fn named_choices_have_a_label_and_a_stable_key() {
        let fields =
            form_fields("{{choice:env=dev|prod}} {{choice:env=dev|prod}} {{choice:a|b}}").unwrap();
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].label, "env");
        assert_eq!(fields[0].key, "choice:env");
        assert_eq!(
            fields[0].kind,
            FormFieldKind::Choice {
                options: vec!["dev".to_owned(), "prod".to_owned()],
                default: None,
            }
        );
        assert_eq!(fields[1].label, "Choice");
        assert_eq!(fields[1].key, "choice:a|b");
        // `=` after the first option is part of an option, as before.
        assert_eq!(
            form_fields("{{choice:a|b=c}}").unwrap()[0].kind,
            FormFieldKind::Choice {
                options: vec!["a".to_owned(), "b=c".to_owned()],
                default: None,
            }
        );
        for invalid in [
            "{{choice:=a|b}}",
            "{{choice:env=a}}",
            "{{choice:env=dev|prod}} {{choice:env=dev|test}}",
        ] {
            assert_eq!(
                form_fields(invalid),
                Err(TemplateError::InvalidField),
                "{invalid}"
            );
        }
    }

    #[test]
    fn bare_references_reuse_the_first_named_form_field_definition() {
        let fields = form_fields(
            "{{field:host=example.net|required|min=3}} {{field:host}} {{prompt:host}} {{datefield:reported=2026-10-28|required}} {{datefield:reported}}",
        )
        .unwrap();

        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].key, "field:host");
        assert_eq!(
            fields[0].kind,
            FormFieldKind::Text {
                default: "example.net".into()
            }
        );
        assert!(fields[0].required);
        assert_eq!(fields[0].min_chars, Some(3));
        assert_eq!(fields[1].key, "date:reported");
        assert_eq!(
            fields[1].kind,
            FormFieldKind::Date {
                default: "2026-10-28".into()
            }
        );
        assert!(fields[1].required);
    }

    #[test]
    fn a_definition_after_bare_references_supplies_the_field_rules() {
        let fields =
            form_fields("Hi {{field:host}}, {{field:host=example.net|required}} {{field:host}}")
                .unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(
            fields[0].kind,
            FormFieldKind::Text {
                default: "example.net".into()
            }
        );
        assert!(fields[0].required);
        assert_eq!(
            form_fields("{{field:host}} {{field:host=a}} {{field:host=b}}"),
            Err(TemplateError::InvalidField)
        );
    }

    #[test]
    fn incident_form_parses_defaults_and_validates_values() {
        let template = "{{datefield:reported_at=today|required}} {{field:hostname|required|max=253}} {{choice:severity=Low|Medium|High|Critical;default=High;required}} {{field:summary|required|min=10|max=2000}} {{field:resolution|required|min=3|max=4000}}";
        let fields = form_fields(template).unwrap();
        assert_eq!(fields.len(), 5);
        assert!(
            matches!(fields[0].kind, FormFieldKind::Date { ref default } if default == "today")
        );
        assert_eq!(fields[2].key, "choice:severity");
        assert_eq!(
            fields[2].kind,
            FormFieldKind::Choice {
                options: vec![
                    "Low".into(),
                    "Medium".into(),
                    "High".into(),
                    "Critical".into()
                ],
                default: Some("High".into()),
            }
        );
        assert_eq!(fields[0].validate_value("2024-02-29"), Ok(()));
        assert_eq!(
            fields[0].validate_value("2025-02-29"),
            Err(FormValueError::InvalidDate)
        );
        assert_eq!(
            fields[1].validate_value("  "),
            Err(FormValueError::Required)
        );
        assert_eq!(
            fields[1].validate_value(&"h".repeat(254)),
            Err(FormValueError::TooLong { maximum: 253 })
        );
        assert_eq!(
            fields[3].validate_value("short"),
            Err(FormValueError::TooShort { minimum: 10 })
        );
        assert_eq!(
            fields[2].validate_value("Urgent"),
            Err(FormValueError::InvalidChoice)
        );
    }

    #[test]
    fn invalid_form_rules_and_choice_defaults_are_rejected() {
        for template in [
            "{{datefield:when=2025-02-29}}",
            "{{field:name|min=10|max=2}}",
            "{{choice:severity=Low|High;default=Medium}}",
        ] {
            assert_eq!(
                form_fields(template),
                Err(TemplateError::InvalidField),
                "{template}"
            );
        }
    }

    #[test]
    fn formatted_dates_apply_to_every_clock_variable_and_offset() {
        let context = TemplateContext {
            // 2026-10-09 14:05:07 UTC, a Friday.
            unix_timestamp: 1_791_554_707,
            ..TemplateContext::default()
        };
        let render = |template: &str| render_template(template, &context).unwrap();
        assert_eq!(render("{{date:%A %-d %B}}"), "Friday 9 October");
        assert_eq!(render("{{time:%H:%M}}"), "14:05");
        assert_eq!(render("{{date+1d:%a %F}}"), "Sat 2026-10-10");
        assert_eq!(render("{{datetime-90m:%H:%M %Z}}"), "12:35 UTC");
        assert_eq!(render("{{ date : %Y }}"), " 2026");
        // Local time: the format sees the system offset at that instant.
        let local = render("{{local_date:%F %H:%M %:z}}");
        assert_eq!(local.len(), "2026-10-09 08:05 -06:00".len(), "{local}");
        assert!(matches!(
            render_template("{{date:%Q}}", &context),
            Err(TemplateError::InvalidDateFormat { .. })
        ));
        // Not a clock: still an unknown variable.
        assert!(matches!(
            render_template("{{when:%F}}", &context),
            Err(TemplateError::UnknownVariable { .. })
        ));
    }

    #[test]
    fn uuid_and_random_render_fresh_values_and_named_uuids_repeat() {
        let context = TemplateContext::default();
        let rendered =
            render_template("{{uuid}} {{uuid}} {{uuid:id}} {{uuid:id}}", &context).unwrap();
        let parts: Vec<&str> = rendered.split(' ').collect();
        assert_ne!(parts[0], parts[1]);
        assert_eq!(parts[2], parts[3]);
        assert_ne!(parts[2], parts[0]);
        // A named UUID is shared with included snippets in the same render.
        let mut snippets = HashMap::new();
        snippets.insert(":inner".to_owned(), Arc::<str>::from("{{uuid:id}}"));
        let context = TemplateContext {
            snippets: Arc::new(snippets),
            ..TemplateContext::default()
        };
        let rendered = render_template("{{uuid:id}}={{snippet::inner}}", &context).unwrap();
        let (outer, inner) = rendered.split_once('=').unwrap();
        assert_eq!(outer, inner);
        // ...but each render gets new values.
        assert_ne!(
            rendered,
            render_template("{{uuid:id}}={{snippet::inner}}", &context).unwrap()
        );

        let token = render_template("{{random:hex:16}}", &context).unwrap();
        assert_eq!(token.len(), 16);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        let pick = render_template("{{random:a|b}}", &context).unwrap();
        assert!(pick == "a" || pick == "b");
        for invalid in ["{{random:hex}}", "{{random:x:1}}", "{{uuid:}}"] {
            assert!(render_template(invalid, &context).is_err(), "{invalid}");
        }
    }

    #[test]
    fn malformed_dynamic_markers_fail_configuration_validation() {
        for replacement in ["{{date:%Q}}", "{{random:hex:0}}", "{{uuid: }}"] {
            let text = format!("[[expansion]]\ntrigger = \":x\"\nreplacement = {replacement:?}\n");
            assert!(crate::Config::parse(&text).is_err(), "{replacement}");
        }
        let text = "[[expansion]]\ntrigger = \":x\"\nreplacement = \"{{local_date+1w:%A}} {{uuid}} {{random:password:20}}\"\n";
        assert!(crate::Config::parse(text).is_ok());
    }

    /// A long-running daemon must follow a change of the system time zone.
    /// Changing `TZ` is only safe without other threads, so the check runs
    /// in a child copy of this test binary limited to this one test.
    #[test]
    fn local_offset_follows_a_changed_time_zone() {
        const CHILD: &str = "WAYEXPAND_TZ_CHANGE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            // SAFETY: the parent runs this child with --test-threads=1 and
            // only this test, so no other thread reads the environment.
            unsafe { std::env::set_var("TZ", "AAA+03") };
            let before = super::local_utc_offset(1_800_000_000);
            unsafe { std::env::set_var("TZ", "BBB-05") };
            let after = super::local_utc_offset(1_800_000_000);
            assert_eq!(before, Some(-3 * 3_600));
            assert_eq!(after, Some(5 * 3_600));
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "template::tests::local_offset_follows_a_changed_time_zone",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        // The filter must have matched: a renamed test would pass vacuously.
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
}

#[cfg(test)]
mod form_values_tests {
    use super::{FormValues, TemplateContext};
    use std::sync::Arc;

    #[test]
    fn form_values_redact_debug_and_report_replaced_keys() {
        let mut values = FormValues::default();
        assert!(!values.insert("field:token".into(), "synthetic-form-secret".into()));
        assert!(values.insert("field:token".into(), "replacement".into()));
        assert_eq!(
            values.get("field:token").map(String::as_str),
            Some("replacement")
        );
        let debug = format!("{values:?}");
        assert!(debug.contains("field:token"));
        assert!(!debug.contains("replacement"));
        assert!(!debug.contains("synthetic-form-secret"));
    }

    #[test]
    fn form_values_deserialize_from_a_json_object() {
        let values: FormValues = serde_json::from_str(r#"{"field:name":"Ada"}"#).unwrap();
        assert_eq!(values.get("field:name").map(String::as_str), Some("Ada"));
    }

    #[test]
    fn duplicate_form_keys_keep_the_last_value_through_the_sensitive_insert_path() {
        let values: FormValues =
            serde_json::from_str(r#"{"field:token":"old","field:token":"new"}"#).unwrap();
        assert_eq!(values.get("field:token").map(String::as_str), Some("new"));

        let values: FormValues = [
            ("field:token".into(), "old".into()),
            ("field:token".into(), "new".into()),
        ]
        .into_iter()
        .collect();
        assert_eq!(values.get("field:token").map(String::as_str), Some("new"));
    }

    #[test]
    fn clearing_form_values_removes_them_from_the_sensitive_owner() {
        let mut values = FormValues::default();
        values.insert("field:token".into(), "synthetic-form-secret".into());

        values.clear();

        assert!(values.is_empty());
        assert!(!format!("{values:?}").contains("synthetic-form-secret"));
    }

    #[test]
    fn template_context_debug_redacts_value_bearing_fields() {
        let mut context = TemplateContext {
            username: "synthetic-context-username".into(),
            hostname: "synthetic-context-hostname".into(),
            ..TemplateContext::default()
        };
        Arc::make_mut(&mut context.env)
            .insert("TOKEN".into(), "synthetic-environment-secret".into());
        Arc::make_mut(&mut context.snippets)
            .insert(";private".into(), Arc::from("synthetic-snippet-secret"));
        Arc::make_mut(&mut context.fields)
            .get_mut_or_default("field:token")
            .push_str("synthetic-form-secret");

        let debug = format!("{context:?}");

        for secret in [
            "synthetic-context-username",
            "synthetic-context-hostname",
            "synthetic-environment-secret",
            "synthetic-snippet-secret",
            "synthetic-form-secret",
        ] {
            assert!(
                !debug.contains(secret),
                "template context debug output must redact sensitive values"
            );
        }
    }
}
