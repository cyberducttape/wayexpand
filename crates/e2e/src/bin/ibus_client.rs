//! A scripted IBus client for `scripts/test-ibus-e2e.sh`.
//!
//! It talks to a real, private ibus-daemon exactly the way a toolkit does:
//! it creates an input context, reports capabilities, content type and
//! surrounding text, forwards key events, and applies the `CommitText` and
//! `DeleteSurroundingText` signals it receives to its own text model. Each
//! scenario checks the resulting text, so protocol mismatches between the
//! WayExpand engine and the real daemon fail here instead of on a desktop.
//!
//! Usage: wx-e2e-ibus <status-file> [--expect-active] [--single-expansion]
//!        [--layer-dir DIR]
//!
//! With `--layer-dir`, DIR is the user's `snippets.d`: it must already hold a
//! layer defining `;lyr`, and the client adds a second layer while the engine
//! runs to check that layer edits are picked up.
//!        (IBUS_ADDRESS must be set)
//! Prints one "pass|fail <scenario> <detail>" line per scenario and exits
//! non-zero if any scenario failed.

use anyhow::{bail, Context, Result};
use std::{
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use zbus::{
    blocking::{Connection, MessageIterator},
    message::Type as MessageType,
    zvariant::{OwnedObjectPath, OwnedValue, StructureBuilder, Value},
    MatchRule,
};

const IBUS: &str = "org.freedesktop.IBus";
const IBUS_PATH: &str = "/org/freedesktop/IBus";
const CONTEXT: &str = "org.freedesktop.IBus.InputContext";
const CAP_PREEDIT: u32 = 1 << 0;
const CAP_FOCUS: u32 = 1 << 3;
const CAP_SURROUNDING_TEXT: u32 = 1 << 5;
const PURPOSE_FREE_FORM: u32 = 0;
const PURPOSE_PASSWORD: u32 = 8;
const PURPOSE_TERMINAL: u32 = wayexpand_backend_ibus::IBUS_INPUT_PURPOSE_TERMINAL;
const RELEASE_MASK: u32 = 1 << 30;
const TRIGGER: &str = ";e2e";
const REPLACEMENT: &str = "expanded";

/// Verify that typed content is absent without matching generic test-workspace
/// labels that also appear in the diagnostic configuration path.
fn telemetry_omits_input_content(raw: &str) -> bool {
    !raw.contains(TRIGGER) && !raw.contains(REPLACEMENT)
}
const LAYER_TRIGGER: &str = ";lyr";
const LAYER_REPLACEMENT: &str = "layered";
const ADDED_LAYER_TRIGGER: &str = ";lyz";
const ADDED_LAYER_REPLACEMENT: &str = "added";

enum Event {
    Commit(String),
    Delete(i32, u32),
}

fn ibus_text(text: &str) -> Value<'static> {
    let empty: HashMap<String, Value<'static>> = HashMap::new();
    let attrs = StructureBuilder::new()
        .add_field("IBusAttrList")
        .add_field(empty.clone())
        .add_field(Vec::<Value<'static>>::new())
        .build()
        .expect("valid attribute list");
    Value::from(
        StructureBuilder::new()
            .add_field("IBusText")
            .add_field(empty)
            .add_field(text.to_owned())
            .add_field(Value::from(attrs))
            .build()
            .expect("valid IBusText"),
    )
}

fn text_of(value: &Value<'_>) -> Option<String> {
    match value {
        Value::Value(inner) => text_of(inner),
        Value::Structure(structure) => match structure.fields() {
            [Value::Str(name), _, Value::Str(text), ..] if name.as_str() == "IBusText" => {
                Some(text.to_string())
            }
            _ => None,
        },
        _ => None,
    }
}

/// One input context with its own document, like a text field.
struct Field<'a> {
    connection: &'a Connection,
    path: OwnedObjectPath,
    events: &'a mpsc::Receiver<(String, Event)>,
    text: Vec<char>,
    cursor: usize,
    reports_text: bool,
}

impl<'a> Field<'a> {
    fn call<B>(&self, method: &str, body: &B) -> Result<zbus::Message>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        self.connection
            .call_method(Some(IBUS), self.path.as_str(), Some(CONTEXT), method, body)
            .with_context(|| format!("InputContext.{method}"))
    }

    fn set_content_type(&self, purpose: u32) -> Result<()> {
        // Toolkits set the input context's ContentType property; ibus-daemon
        // forwards it to the engine only when it changes.
        self.connection
            .call_method(
                Some(IBUS),
                self.path.as_str(),
                Some("org.freedesktop.DBus.Properties"),
                "Set",
                &(CONTEXT, "ContentType", Value::from((purpose, 0_u32))),
            )
            .context("InputContext ContentType")?;
        Ok(())
    }

    fn report_text(&self) -> Result<()> {
        if self.reports_text {
            let text: String = self.text.iter().collect();
            let cursor = self.cursor as u32;
            self.call("SetSurroundingText", &(ibus_text(&text), cursor, cursor))?;
        }
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        self.text.clear();
        self.cursor = 0;
        self.report_text()
    }

    /// Apply signals for this context until none arrive for `quiet`.
    fn drain(&mut self, quiet: Duration) {
        while let Ok((path, event)) = self.events.recv_timeout(quiet) {
            if path != self.path.as_str() {
                continue;
            }
            match event {
                Event::Commit(text) => {
                    for character in text.chars() {
                        self.text.insert(self.cursor, character);
                        self.cursor += 1;
                    }
                }
                Event::Delete(offset, count) => {
                    let start = (self.cursor as i64 + offset as i64).max(0) as usize;
                    let end = (start + count as usize).min(self.text.len());
                    self.text.drain(start..end);
                    self.cursor = start;
                }
            }
            let _ = self.report_text();
        }
    }

    fn type_text(&mut self, text: &str) -> Result<()> {
        for character in text.chars() {
            let keyval = character as u32;
            let handled: bool = self
                .call("ProcessKeyEvent", &(keyval, 0_u32, 0_u32))?
                .body()
                .deserialize()?;
            self.call("ProcessKeyEvent", &(keyval, 0_u32, RELEASE_MASK))?;
            self.drain(Duration::from_millis(80));
            if !handled {
                // The toolkit applies keys the input method did not take.
                self.text.insert(self.cursor, character);
                self.cursor += 1;
                self.report_text()?;
            }
        }
        self.drain(Duration::from_millis(150));
        Ok(())
    }

    fn contents(&self) -> String {
        self.text.iter().collect()
    }
}

fn create_field<'a>(
    connection: &'a Connection,
    events: &'a mpsc::Receiver<(String, Event)>,
    name: &str,
    capabilities: u32,
    reports_text: bool,
) -> Result<Field<'a>> {
    let path: OwnedObjectPath = connection
        .call_method(
            Some(IBUS),
            IBUS_PATH,
            Some(IBUS),
            "CreateInputContext",
            &(name,),
        )
        .context("CreateInputContext")?
        .body()
        .deserialize()?;
    let field = Field {
        connection,
        path,
        events,
        text: Vec::new(),
        cursor: 0,
        reports_text,
    };
    field.call("SetCapabilities", &(capabilities,))?;
    Ok(field)
}

struct Results {
    failed: bool,
}

impl Results {
    fn check(&mut self, name: &str, passed: bool, detail: impl AsRef<str>) {
        println!(
            "{} {name} {}",
            if passed { "pass" } else { "fail" },
            detail.as_ref()
        );
        self.failed |= !passed;
    }
}

fn select_engine(connection: &Connection, field: &Field<'_>, expect_active: bool) -> Result<()> {
    field.call("FocusIn", &())?;
    if !expect_active {
        // A mismatched component name makes this call time out, because
        // ibus-daemon waits for the component's bus name before CreateEngine.
        connection
            .call_method(
                Some(IBUS),
                IBUS_PATH,
                Some(IBUS),
                "SetGlobalEngine",
                &("wayexpand",),
            )
            .context("SetGlobalEngine(wayexpand)")?;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let engine: OwnedValue = connection
            .call_method(Some(IBUS), IBUS_PATH, Some(IBUS), "GetGlobalEngine", &())?
            .body()
            .deserialize()?;
        // IBusEngineDesc serializes its name as the third field.
        let name = match &*engine {
            Value::Structure(structure) => match structure.fields().get(2) {
                Some(Value::Str(name)) => name.to_string(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        if name == "wayexpand" {
            if expect_active {
                // GNOME's Shell-selected global descriptor can precede the
                // per-context engine binding. Reapply that already-verified
                // selection after FocusIn so IBus attaches the selected
                // engine to this test context, as it does when a toolkit
                // context becomes active.
                connection
                    .call_method(
                        Some(IBUS),
                        IBUS_PATH,
                        Some(IBUS),
                        "SetGlobalEngine",
                        &(name.as_str(),),
                    )
                    .context("SetGlobalEngine(wayexpand) for active context")?;
            }
            return Ok(());
        }
        if Instant::now() > deadline {
            bail!("global engine is {name:?}, not wayexpand");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Wait for content-free engine telemetry to confirm that IBus has created
/// and focused the actual engine context. `GetGlobalEngine` can return the
/// selected descriptor before the first input context is fully attached.
fn wait_for_focused_engine(status_file: &Path, after_focus_sequence: u64) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(reading) = wayexpand_backend_ibus::telemetry::read_status_at(status_file) {
            let status = reading.status;
            if status.engines > 0
                && status.recent_fields.iter().any(|field| {
                    field.sequence > after_focus_sequence
                        && field.focused
                        && field.content_type
                            == wayexpand_backend_ibus::telemetry::IbusContentTypeState::Normal
                        && field.surrounding_capability
                })
            {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            bail!("IBus selected WayExpand but no focused, safe surrounding-text engine context became ready");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Wait until the live engine has observed a content-type transition before
/// sending more keys. The property write is synchronous to ibus-daemon, but
/// forwarding it to an engine instance may complete asynchronously.
fn wait_for_content_type(
    status_file: &Path,
    expected: wayexpand_backend_ibus::telemetry::IbusContentTypeState,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(reading) = wayexpand_backend_ibus::telemetry::read_status_at(status_file) {
            if reading
                .status
                .recent_fields
                .iter()
                .any(|field| field.focused && field.content_type == expected)
            {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            bail!("IBus engine did not observe the requested input-field content type");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

const USAGE: &str =
    "usage: wx-e2e-ibus <status-file> [--expect-active] [--single-expansion] [--layer-dir DIR] [--terminal-preedit [--engine-switch]]";

/// With `ibus_terminal_preedit`, a terminal field gets a partial trigger as
/// preedit, never as committed text. The engine forgets what it held at
/// FocusOut and Reset because ibus-daemon commits commit-mode preedit
/// itself; this checks that with a real ibus-daemon. The client here never
/// commits preedit on its own, so a daemon that dropped it would fail.
fn check_terminal_preedit(
    results: &mut Results,
    status_file: &Path,
    engine_switch: bool,
    connection: &Connection,
    events: &mpsc::Receiver<(String, Event)>,
) -> Result<()> {
    let partial: String = TRIGGER.chars().take(2).collect();
    // Focus a new terminal field and wait until the engine has seen its
    // content type; keys sent earlier pass through uncaptured.
    let field = |name| -> Result<Field<'_>> {
        let baseline = wayexpand_backend_ibus::telemetry::read_status_at(status_file)
            .and_then(|reading| {
                reading
                    .status
                    .recent_fields
                    .iter()
                    .map(|field| field.sequence)
                    .max()
            })
            .unwrap_or(0);
        let terminal = create_field(connection, events, name, CAP_PREEDIT | CAP_FOCUS, false)?;
        terminal.call("FocusIn", &())?;
        terminal.set_content_type(PURPOSE_TERMINAL)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let ready = wayexpand_backend_ibus::telemetry::read_status_at(status_file).is_some_and(
                |reading| {
                    reading.status.recent_fields.iter().any(|field| {
                        field.sequence > baseline
                            && field.focused
                            && field.content_type
                                == wayexpand_backend_ibus::telemetry::IbusContentTypeState::Normal
                    })
                },
            );
            if ready {
                return Ok(terminal);
            }
            if Instant::now() >= deadline {
                bail!("IBus engine did not observe the terminal field's content type");
            }
            thread::sleep(Duration::from_millis(20));
        }
    };

    let mut terminal = field("e2e-preedit-expand")?;
    terminal.type_text(TRIGGER)?;
    results.check(
        "terminal-preedit-expands",
        terminal.contents() == REPLACEMENT,
        format!(
            "terminal field after the trigger: {:?}",
            terminal.contents()
        ),
    );
    terminal.call("FocusOut", &())?;

    let mut terminal = field("e2e-preedit-focus-out")?;
    terminal.type_text(&partial)?;
    let held = terminal.contents().is_empty();
    terminal.call("FocusOut", &())?;
    terminal.drain(Duration::from_millis(300));
    results.check(
        "terminal-preedit-focus-out-commits",
        held && terminal.contents() == partial,
        format!(
            "held before FocusOut: {held}; text after FocusOut: {:?}",
            terminal.contents()
        ),
    );

    let mut terminal = field("e2e-preedit-reset")?;
    terminal.type_text(&partial)?;
    let held = terminal.contents().is_empty();
    terminal.call("Reset", &())?;
    terminal.drain(Duration::from_millis(300));
    let after_reset = terminal.contents();
    // Matching restarts after a reset: the rest of the trigger is plain text.
    let rest: String = TRIGGER.chars().skip(2).collect();
    terminal.type_text(&rest)?;
    results.check(
        "terminal-preedit-reset-commits",
        held && after_reset == partial && terminal.contents() == TRIGGER,
        format!(
            "held before Reset: {held}; after Reset: {after_reset:?}; after typing on: {:?}",
            terminal.contents()
        ),
    );
    terminal.call("FocusOut", &())?;

    if engine_switch {
        // Switching input sources mid-trigger: ibus-daemon disables this
        // engine, which forgets what it held; the daemon must commit it.
        let mut terminal = field("e2e-preedit-switch")?;
        terminal.type_text(&partial)?;
        let held = terminal.contents().is_empty();
        set_global_engine(connection, OTHER_ENGINE)?;
        terminal.drain(Duration::from_millis(300));
        let after_switch = terminal.contents();
        set_global_engine(connection, "wayexpand")?;
        results.check(
            "terminal-preedit-engine-switch-commits",
            held && after_switch == partial,
            format!("held before the switch: {held}; text after switching to {OTHER_ENGINE}: {after_switch:?}"),
        );
        terminal.call("FocusOut", &())?;
    }
    Ok(())
}

/// An engine from IBus's own `simple.xml` component, used to switch away.
const OTHER_ENGINE: &str = "xkb:us::eng";

fn global_engine_name(connection: &Connection) -> Result<String> {
    let engine: OwnedValue = connection
        .call_method(Some(IBUS), IBUS_PATH, Some(IBUS), "GetGlobalEngine", &())?
        .body()
        .deserialize()?;
    // IBusEngineDesc serializes its name as the third field.
    Ok(match &*engine {
        Value::Structure(structure) => match structure.fields().get(2) {
            Some(Value::Str(name)) => name.to_string(),
            _ => String::new(),
        },
        _ => String::new(),
    })
}

fn set_global_engine(connection: &Connection, name: &str) -> Result<()> {
    connection
        .call_method(
            Some(IBUS),
            IBUS_PATH,
            Some(IBUS),
            "SetGlobalEngine",
            &(name,),
        )
        .with_context(|| format!("SetGlobalEngine({name})"))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while global_engine_name(connection)? != name {
        if Instant::now() > deadline {
            bail!("the global engine did not become {name}");
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Snippets from `snippets.d` expand like primary ones, and a layer added
/// while the engine runs is served without a restart.
fn check_snippet_layers(
    results: &mut Results,
    editor: &mut Field<'_>,
    layer_dir: &Path,
) -> Result<()> {
    editor.clear()?;
    editor.type_text(LAYER_TRIGGER)?;
    results.check(
        "snippet-layer",
        editor.contents() == LAYER_REPLACEMENT,
        format!(
            "text after typing a snippets.d trigger: {:?}",
            editor.contents()
        ),
    );

    let added = layer_dir.join("added.toml");
    let staged = layer_dir.join(".added.toml.tmp");
    std::fs::write(
        &staged,
        format!("[[expansion]]\ntrigger = \"{ADDED_LAYER_TRIGGER}\"\nreplacement = \"{ADDED_LAYER_REPLACEMENT}\"\n"),
    )?;
    std::fs::set_permissions(&staged, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    std::fs::rename(&staged, &added)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut contents = String::new();
    while Instant::now() < deadline {
        editor.clear()?;
        editor.type_text(ADDED_LAYER_TRIGGER)?;
        contents = editor.contents();
        if contents == ADDED_LAYER_REPLACEMENT {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    results.check(
        "snippet-layer-added",
        contents == ADDED_LAYER_REPLACEMENT,
        format!("text after adding a layer while running: {contents:?}"),
    );
    Ok(())
}

/// Wait until the engine publishes that it applied `operation` everywhere:
/// that very pause or resume, not merely the same true or false.
fn wait_for_engine_pause(
    status_file: &std::path::Path,
    operation: &wayexpand_core::ExpansionPauseState,
) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if wayexpand_backend_ibus::telemetry::read_status_at(status_file).is_some_and(|reading| {
            reading.status.expansion_paused == Some(operation.paused)
                && reading.status.expansion_pause_operation.as_deref()
                    == Some(operation.token().as_str())
        }) {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    false
}

/// WX-1229D-01: the shared pause stops expansion in the real IBus engine,
/// which confirms it in its status; typing still reaches the field, and
/// resuming expands again.
fn pause_scenario(
    status_file: &std::path::Path,
    editor: &mut Field<'_>,
    results: &mut Results,
) -> Result<()> {
    let pause = wayexpand_core::record_expansion_pause(true).context("recording the pause")?;
    results.check(
        "pause-acknowledged",
        wait_for_engine_pause(status_file, &pause),
        "the engine published the pause it applies",
    );
    editor.clear()?;
    editor.type_text(TRIGGER)?;
    results.check(
        "pause-stops-expansion",
        editor.contents() == TRIGGER,
        format!(
            "text after typing the trigger while paused: {:?}",
            editor.contents()
        ),
    );
    let resume = wayexpand_core::record_expansion_pause(false).context("clearing the pause")?;
    results.check(
        "resume-acknowledged",
        wait_for_engine_pause(status_file, &resume),
        "the engine published the resume",
    );
    editor.clear()?;
    editor.type_text(TRIGGER)?;
    results.check(
        "resume-expands",
        editor.contents() == REPLACEMENT,
        format!(
            "text after typing the trigger after resuming: {:?}",
            editor.contents()
        ),
    );
    editor.clear()?;
    Ok(())
}

fn main() -> Result<()> {
    let mut arguments = env::args_os().skip(1);
    let status_file: PathBuf = arguments.next().map(PathBuf::from).context(USAGE)?;
    let mut expect_active = false;
    let mut single_expansion = false;
    let mut layer_dir: Option<PathBuf> = None;
    let mut terminal_preedit = false;
    let mut engine_switch = false;
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--terminal-preedit") if !terminal_preedit => terminal_preedit = true,
            Some("--engine-switch") if !engine_switch => engine_switch = true,
            Some("--expect-active") if !expect_active => expect_active = true,
            Some("--single-expansion") if !single_expansion => single_expansion = true,
            Some("--layer-dir") if layer_dir.is_none() => {
                layer_dir = Some(arguments.next().map(PathBuf::from).context(USAGE)?);
            }
            _ => bail!(USAGE),
        }
    }
    let address = env::var("IBUS_ADDRESS").context("IBUS_ADDRESS is not set")?;
    // A broken or wedged session IBus daemon must fail this acceptance probe
    // promptly. Without a method deadline, calls such as SetGlobalEngine can
    // block until the entire CI job is cancelled, hiding the failed stage.
    let connection = zbus::blocking::connection::Builder::address(address.as_str())?
        .method_timeout(Duration::from_secs(5))
        .build()?;
    let (sender, events) = mpsc::channel();
    // Subscribe only to D-Bus signals. IBus may rewrite the engine interface
    // while forwarding signals to an input context, so matching that interface
    // at the bus would drop valid CommitText messages. Reading every message on
    // the private bus also feeds unrelated method traffic through zbus's
    // header decoder; on Ubuntu 24.04 that reader panicked on unrelated bus
    // traffic and silently lost CommitText events. Keep the match rule to
    // fields supported by older D-Bus daemons; the event loop checks each
    // signal's exact engine path before applying it.
    let signal_rule = MatchRule::builder().msg_type(MessageType::Signal).build();
    let messages = MessageIterator::for_match_rule(signal_rule, &connection, Some(128))?;
    thread::spawn(move || {
        for message in messages {
            let Ok(message) = message else {
                continue;
            };
            let header = message.header();
            let (Some(member), Some(path)) = (header.member(), header.path()) else {
                continue;
            };
            let path = path.to_string();
            let event = match member.as_str() {
                "CommitText" => message
                    .body()
                    .deserialize::<(OwnedValue,)>()
                    .ok()
                    .and_then(|(value,)| text_of(&value))
                    .map(Event::Commit),
                "DeleteSurroundingText" => message
                    .body()
                    .deserialize::<(i32, u32)>()
                    .ok()
                    .map(|(offset, count)| Event::Delete(offset, count)),
                _ => None,
            };
            if let Some(event) = event {
                let _ = sender.send((path, event));
            }
        }
    });

    let focus_baseline = wayexpand_backend_ibus::telemetry::read_status_at(&status_file)
        .map(|reading| reading.status.totals.focus_ins)
        .unwrap_or(0);
    let mut results = Results { failed: false };
    let full_caps = CAP_PREEDIT | CAP_FOCUS | CAP_SURROUNDING_TEXT;
    let mut editor = create_field(&connection, &events, "e2e-editor", full_caps, true)?;
    editor.set_content_type(PURPOSE_FREE_FORM)?;
    match select_engine(&connection, &editor, expect_active) {
        Ok(()) if expect_active => results.check(
            "gnome-selected-engine",
            true,
            "the engine selected by GNOME was already active in IBus",
        ),
        Ok(()) => results.check("registered", true, "SetGlobalEngine selected wayexpand"),
        Err(error) => {
            results.check("registered", false, format!("{error:#}"));
            std::process::exit(1);
        }
    }
    // An IBus global engine descriptor can be selected before the new
    // per-context engine is attached, especially after GNOME Shell restarts.
    // Wait for WayExpand to publish a focused normal-text context before
    // sending even a harmless probe key: older IBus releases may report the
    // key handled while that attachment is still in flight.
    wait_for_focused_engine(&status_file, focus_baseline)?;
    if single_expansion {
        // Check that a non-trigger printable key still reaches the client
        // after the newly selected IBus context is ready.
        editor.type_text("x")?;
        results.check(
            "engine-start-probe",
            editor.contents() == "x",
            format!(
                "harmless probe text remained intact: {:?}",
                editor.contents()
            ),
        );
        if results.failed {
            std::process::exit(1);
        }
        editor.clear()?;
    }
    results.check(
        "engine-context-ready",
        true,
        "IBus reports a focused normal-text context with surrounding-text capability",
    );

    editor.clear()?;
    editor.type_text(TRIGGER)?;
    results.check(
        "expands",
        editor.contents() == REPLACEMENT,
        format!("text after typing the trigger: {:?}", editor.contents()),
    );

    if !single_expansion {
        pause_scenario(&status_file, &mut editor, &mut results)?;
    }

    if single_expansion {
        thread::sleep(Duration::from_millis(200));
        match wayexpand_backend_ibus::telemetry::read_status_at(&status_file) {
            Some(reading) => {
                let status = reading.status;
                let raw = std::fs::read_to_string(&status_file).unwrap_or_default();
                results.check(
                    "telemetry-counts",
                    status.totals.expansions >= 1,
                    format!("{} expansion(s) recorded", status.totals.expansions),
                );
                results.check(
                    "telemetry-content-free",
                    telemetry_omits_input_content(&raw),
                    "status file contains no typed text, trigger, or replacement",
                );
            }
            None => results.check(
                "telemetry-counts",
                false,
                format!("no status at {}", status_file.display()),
            ),
        }
        if results.failed {
            std::process::exit(1);
        }
        return Ok(());
    }

    // Same field type again: ibus-daemon does not set ContentType again.
    editor.call("FocusOut", &())?;
    editor.call("FocusIn", &())?;
    editor.clear()?;
    editor.type_text(TRIGGER)?;
    results.check(
        "refocus-same-type",
        editor.contents() == REPLACEMENT,
        format!("text after refocus: {:?}", editor.contents()),
    );

    editor.set_content_type(PURPOSE_PASSWORD)?;
    wait_for_content_type(
        &status_file,
        wayexpand_backend_ibus::telemetry::IbusContentTypeState::Sensitive,
    )?;
    editor.clear()?;
    editor.type_text(TRIGGER)?;
    results.check(
        "password-field",
        editor.contents() == TRIGGER,
        format!(
            "password field kept the typed text: {:?}",
            editor.contents()
        ),
    );

    editor.set_content_type(PURPOSE_FREE_FORM)?;
    wait_for_content_type(
        &status_file,
        wayexpand_backend_ibus::telemetry::IbusContentTypeState::Normal,
    )?;
    editor.clear()?;
    editor.type_text(TRIGGER)?;
    results.check(
        "back-to-text-field",
        editor.contents() == REPLACEMENT,
        format!(
            "text after leaving the password field: {:?}",
            editor.contents()
        ),
    );
    if let Some(layer_dir) = &layer_dir {
        check_snippet_layers(&mut results, &mut editor, layer_dir)?;
    }
    editor.call("FocusOut", &())?;

    // A terminal-like client: it never reports the text before the cursor.
    let mut terminal = create_field(
        &connection,
        &events,
        "e2e-terminal",
        CAP_PREEDIT | CAP_FOCUS,
        false,
    )?;
    terminal.call("FocusIn", &())?;
    terminal.set_content_type(PURPOSE_FREE_FORM)?;
    terminal.type_text(TRIGGER)?;
    results.check(
        "no-surrounding-text",
        terminal.contents() == TRIGGER,
        format!(
            "nothing deleted without surrounding text: {:?}",
            terminal.contents()
        ),
    );
    terminal.call("FocusOut", &())?;

    // Telemetry: the engine published its activity, passed terminal
    // input through without capturing it, and never recorded typed text.
    thread::sleep(Duration::from_millis(800));
    match wayexpand_backend_ibus::telemetry::read_status_at(&status_file) {
        Some(reading) => {
            let status = reading.status;
            let raw = std::fs::read_to_string(&status_file).unwrap_or_default();
            let field_summary = status
                .recent_fields
                .iter()
                .map(|field| {
                    format!(
                        "focused={} type={:?} surrounding={} keys={} uncaptured={} expansions={} refusals={:?}",
                        field.focused,
                        field.content_type,
                        field.surrounding_capability,
                        field.keys,
                        field.keys_without_capture,
                        field.expansions,
                        field.refusals
                    )
                })
                .collect::<Vec<_>>();
            results.check(
                "telemetry-counts",
                status.totals.expansions >= 3,
                format!(
                    "{} expansion(s) recorded; fields={field_summary:?}",
                    status.totals.expansions
                ),
            );
            let explained = status.recent_fields.iter().any(|field| {
                !field.surrounding_capability
                    && field.keys_without_capture >= TRIGGER.chars().count() as u64
                    && wayexpand_backend_ibus::IbusFieldVerdict::of(field)
                        == wayexpand_backend_ibus::IbusFieldVerdict::NoSurroundingText
            });
            results.check(
                "telemetry-explains-terminal",
                explained,
                "unsupported terminal-like field passed through without capture and reported as no-surrounding-text",
            );
            results.check(
                "telemetry-content-free",
                telemetry_omits_input_content(&raw),
                "status file contains no typed text, trigger, or replacement",
            );
        }
        None => results.check(
            "telemetry-counts",
            false,
            format!("no status at {}", status_file.display()),
        ),
    }

    // After the telemetry checks: these fields would push the ones they
    // read out of the engine's short list of recent fields.
    if terminal_preedit {
        check_terminal_preedit(
            &mut results,
            &status_file,
            engine_switch,
            &connection,
            &events,
        )?;
    }
    if results.failed {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod telemetry_privacy_tests {
    use super::telemetry_omits_input_content;

    #[test]
    fn workspace_path_is_not_mistaken_for_typed_telemetry() {
        let status = r#"{"config_active_path":"/tmp/wayexpand-ibus-e2e/config/expansions.toml","totals":{"expansions":1},"recent_fields":[]}"#;
        assert!(telemetry_omits_input_content(status));
    }

    #[test]
    fn actual_input_content_still_fails_the_telemetry_assertion() {
        let status = r#"{"config_active_path":"/tmp/wayexpand-ibus-e2e/config/expansions.toml","recent_fields":[{"last_refusal":";e2e"}]}"#;
        assert!(!telemetry_omits_input_content(status));
        let replacement = r#"{"recent_outputs":[{"replacement":"expanded"}]}"#;
        assert!(!telemetry_omits_input_content(replacement));
    }
}
