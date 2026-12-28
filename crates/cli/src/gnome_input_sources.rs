//! Transactional management of GNOME's IBus input source.
//!
//! The deprecated `org.gnome.desktop.input-sources current` key is ignored by
//! GNOME. Registration is stored in the supported `sources` key, while the
//! live source is read and activated through the WayExpand Shell extension's
//! GNOME `InputSourceManager` bridge.
use anyhow::{bail, Context, Result};
use wayexpand_backend_ibus::gnome_input_sources as variant;
use wayexpand_backend_ibus::gnome_input_sources::InputSource;

const SCHEMA: &str = "org.gnome.desktop.input-sources";

#[derive(Debug, Clone)]
pub(crate) struct Snapshot {
    sources: Vec<InputSource>,
    active: InputSource,
    /// What setup itself changed after this snapshot was taken. A snapshot
    /// records earlier state, not who changed what since: rollback undoes
    /// only what this journal says setup did, or may have done.
    changes: SetupChanges,
}

/// Whether setup made one change: never tried, tried with an unknown
/// outcome (a failed or timed-out write may still have landed), or done.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Change {
    #[default]
    NotAttempted,
    Uncertain,
    Applied,
}

impl Change {
    fn attempted(self) -> bool {
        self != Change::NotAttempted
    }
}

/// The GNOME changes setup made, for rollback.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SetupChanges {
    /// Setup wrote a source list adding the WayExpand source.
    pub(crate) source_added: Change,
    /// Setup asked GNOME Shell to activate the WayExpand source.
    pub(crate) activation: Change,
}

/// The outcome of [`register_with`].
#[derive(Debug, PartialEq, Eq)]
enum Registration {
    /// The list as it stands after registration, with WayExpand in it.
    Registered(Vec<InputSource>),
    /// The list kept changing; nothing was written.
    KeptChanging,
}

/// Add the WayExpand source to the list read by `get`, writing with `set`
/// only if the list is unchanged since it was read: best-effort conflict
/// detection, not an atomic compare-and-set. GSettings has no atomic
/// read-modify-write, so a change made by someone else between the last
/// comparison and the write (two back-to-back `gsettings` calls) is still
/// overwritten. A change detected earlier is retried up to three times,
/// then nothing is written. `before_attempt` runs first in every attempt
/// (setup takes the rollback snapshot and revalidates GNOME Shell there).
/// `journal` records whether WayExpand wrote the source itself.
fn register_with(
    mut get: impl FnMut() -> Result<String>,
    mut set: impl FnMut(&str) -> Result<()>,
    mut before_attempt: impl FnMut() -> Result<()>,
    mut journal: impl FnMut(Change),
) -> Result<Registration> {
    for _ in 0..3 {
        before_attempt()?;
        let raw = get().context("could not reread GNOME input sources")?;
        let mut sources = variant::parse_sources(&raw)
            .map_err(anyhow::Error::msg)
            .context("GNOME sources is not a valid a(ss) tuple array")?;
        let read = sources.clone();
        variant::ensure_wayexpand_source(&mut sources);
        if sources == read {
            return Ok(Registration::Registered(sources));
        }
        if get().context("could not reread GNOME input sources")? != raw {
            continue;
        }
        journal(Change::Uncertain);
        set(&variant::format_sources(&sources))?;
        journal(Change::Applied);
        return variant::parse_sources(
            &get().context("could not verify GNOME input-source registration")?,
        )
        .map(Registration::Registered)
        .map_err(anyhow::Error::msg)
        .context("GNOME returned an invalid input-source list after registration");
    }
    Ok(Registration::KeptChanging)
}

impl Snapshot {
    pub(crate) fn capture() -> Result<Self> {
        let sources_raw = get("sources").context("could not read GNOME input sources")?;
        let sources = variant::parse_sources(&sources_raw)
            .map_err(anyhow::Error::msg)
            .context("GNOME sources is not a valid a(ss) tuple array")?;
        let active = active_source()
            .context("could not read the live GNOME Shell input source; enable or update the WayExpand GNOME Shell integration")?;
        if !sources.contains(&active) {
            bail!("GNOME Shell's active input source is missing from the configured source list");
        }
        Ok(Self {
            sources,
            active,
            changes: SetupChanges::default(),
        })
    }

    pub(crate) fn register_and_activate(rollback_snapshot: &mut Option<Snapshot>) -> Result<()> {
        // Bind the whole transaction to one verified Shell and extension
        // build. An extension that cannot switch sources safely is refused
        // before anything is written, with its remedy in the error.
        let context = wayexpand_backend_gnome_window::ActivationContext::verify()
            .context("WayExpand cannot switch GNOME input sources yet")?;
        // Read, modify and write the source list with no D-Bus round trip
        // in between, writing only if it is unchanged: see register_with
        // for what this does and does not guarantee.
        // The journal lives in the snapshot; both closures update it.
        let snapshot = std::cell::RefCell::new(rollback_snapshot.take());
        let registration = register_with(
            || get("sources"),
            |value| set("sources", value),
            || {
                // Each attempt starts a new journal from a fresh snapshot,
                // so rollback undoes only what this attempt changed.
                *snapshot.borrow_mut() = Some(
                    Self::capture()
                        .context("could not capture the live GNOME source before activation")?,
                );
                context.revalidate().context(
                    "GNOME Shell or its WayExpand extension changed during setup; nothing was changed",
                )?;
                Ok(())
            },
            |change| {
                if let Some(snapshot) = snapshot.borrow_mut().as_mut() {
                    snapshot.changes.source_added = change;
                }
            },
        );
        *rollback_snapshot = snapshot.into_inner();
        let registration = registration?;
        let Registration::Registered(sources) = registration else {
            bail!("GNOME's input-source list kept changing during setup, so nothing was changed; try again when you are not changing keyboard layouts");
        };
        if variant::wayexpand_index(&sources).is_none() {
            bail!("GNOME did not retain the WayExpand IBus input source");
        }

        // Immediately before activating, whether or not the list was
        // written: still the verified Shell, extension build and instance.
        context.revalidate().context(
            "GNOME Shell or its WayExpand extension changed during setup; WayExpand was not activated",
        )?;
        let mut journal_activation = |change| {
            if let Some(snapshot) = rollback_snapshot.as_mut() {
                snapshot.changes.activation = change;
            }
        };
        journal_activation(Change::Uncertain);
        let active = wayexpand_backend_gnome_window::activate_input_source_in(
            &context,
            "ibus",
            "wayexpand",
        )
        .context(
            "GNOME Shell could not activate WayExpand through its live input-source manager",
        )?;
        if active == ("ibus".to_owned(), "wayexpand".to_owned()) {
            journal_activation(Change::Applied);
        } else {
            bail!(
                "GNOME Shell did not report WayExpand as the active input source after activation"
            );
        }
        let confirmed = variant::parse_sources(
            &get("sources").context("could not verify GNOME input-source registration")?,
        )
        .map_err(anyhow::Error::msg)
        .context("GNOME returned an invalid input-source list")?;
        if variant::wayexpand_index(&confirmed).is_none() {
            bail!("GNOME removed the WayExpand source during activation");
        }
        Ok(())
    }

    /// How to finish a rollback by hand, in the same order as the automatic
    /// rollback: switch away first, then remove WayExpand. Sources are named
    /// as GNOME shows them, and the stable problem ID lets front ends offer
    /// to open the keyboard settings.
    fn manual_recovery(&self) -> String {
        let remove = if self.changes.source_added.attempted()
            && variant::wayexpand_index(&self.sources).is_none()
        {
            ", then remove WayExpand under Settings > Keyboard > Input Sources"
        } else {
            ""
        };
        format!(
            "[{}] to finish by hand, first switch to {} with Super+Space or the keyboard menu in the top bar{remove}, and run `wayexpand doctor`",
            wayexpand_core::GNOME_INPUT_SOURCE_MANUAL_RECOVERY_ID,
            display_name(&self.active)
        )
    }

    /// Undo what the journal says setup changed. `activate(target,
    /// expected_current)` must activate `target` only while
    /// `expected_current` is still active, through a freshly verified
    /// GNOME Shell context. The source list is written as in registration:
    /// re-read after the activation, the removal recalculated against the
    /// latest list, written only if unchanged just before the write (best
    /// effort, not compare-and-set), retried up to three times, and
    /// otherwise left alone with instructions to finish by hand.
    pub(crate) fn restore_with(
        &self,
        mut get_sources: impl FnMut() -> Result<String>,
        mut write: impl FnMut(&str, &str) -> bool,
        mut read_active: impl FnMut() -> Option<InputSource>,
        mut activate: impl FnMut(&InputSource, &InputSource) -> Result<()>,
    ) -> Result<()> {
        let parse = |raw: &str| {
            variant::parse_sources(raw)
                .map_err(anyhow::Error::msg)
                .context("GNOME sources changed to an invalid value before rollback")
        };
        let current_sources =
            parse(&get_sources().context("could not inspect GNOME sources before rollback")?)?;
        let current_active = read_active()
            .context("could not read GNOME Shell's live input source before rollback")?;
        let (_, target_active) = restore_plan(
            &self.sources,
            &self.active,
            self.changes,
            &current_sources,
            &current_active,
        )?;

        // Switch away before removing a source that may currently be active.
        if current_active != target_active {
            if let Err(error) = activate(&target_active, &current_active) {
                bail!(
                    "could not switch back to {}: {error:#}; if WayExpand said its GNOME extension is outdated, log out and back in first; {}",
                    display_name(&target_active),
                    self.manual_recovery()
                );
            }
        }

        // The list may have changed during the activation: plan the removal
        // against what is there now, never against the earlier read.
        let mut restored = None;
        for _ in 0..3 {
            let raw = get_sources().context("could not reread GNOME sources during rollback")?;
            let latest = parse(&raw)?;
            let active = read_active()
                .context("could not read GNOME Shell's live input source during rollback")?;
            let (plan, _) =
                restore_plan(&self.sources, &self.active, self.changes, &latest, &active)?;
            if plan == latest {
                restored = Some(plan);
                break;
            }
            if !plan.contains(&active) {
                bail!(
                    "the input source in use ({}) would be removed by rollback, so the source list was left alone; {}",
                    display_name(&active),
                    self.manual_recovery()
                );
            }
            // A switch back to the source being removed leaves the list
            // unchanged, so check the live source again. It is read before
            // the final list comparison, so only that local comparison stands
            // between the last list read and the write. GSettings has no
            // conditional write: a change in that last moment (to the list,
            // or a switch to the removed source) is not caught, and manual
            // recovery stays the fallback.
            let active_now = read_active().context(
                "could not read GNOME Shell's live input source before the rollback write",
            )?;
            if !plan.contains(&active_now) {
                bail!(
                    "the input source in use ({}) would be removed by rollback, so the source list was left alone; {}",
                    display_name(&active_now),
                    self.manual_recovery()
                );
            }
            if get_sources().context("could not reread GNOME sources during rollback")? != raw {
                continue;
            }
            if !write("sources", &variant::format_sources(&plan)) {
                bail!(
                    "could not restore GNOME input-source list; {}",
                    self.manual_recovery()
                );
            }
            restored = Some(plan);
            break;
        }
        let Some(restored) = restored else {
            bail!(
                "GNOME's input-source list kept changing during rollback, so it was left alone; {}",
                self.manual_recovery()
            );
        };

        let actual_sources =
            parse(&get_sources().context("could not verify restored GNOME input sources")?)?;
        let actual_active =
            read_active().context("could not verify GNOME Shell's restored active input source")?;
        if actual_sources != restored || !actual_sources.contains(&actual_active) {
            bail!(
                "GNOME input-source configuration or live active source did not return to the expected state; {}",
                self.manual_recovery()
            );
        }
        // WE-1211-50: a write whose outcome is unknown leaves ownership of
        // the WayExpand source unknown too. It is inactive now; leave it
        // installed rather than risk removing a source someone else added,
        // and ask for removal by hand.
        if self.changes.source_added == Change::Uncertain
            && variant::wayexpand_index(&self.sources).is_none()
            && variant::wayexpand_index(&actual_sources).is_some()
        {
            bail!(
                "setup could not confirm whether it added WayExpand to GNOME's input sources, so the inactive WayExpand source was left in place; {}",
                self.manual_recovery()
            );
        }
        Ok(())
    }
}

/// An input source as GNOME's keyboard menu names it: "WayExpand" for its
/// own engine, the xkeyboard-config description for a layout (such as
/// "German (no dead keys)"), and the plain identifier otherwise.
pub(crate) fn display_name(source: &InputSource) -> String {
    if source.kind == "ibus" && source.id == "wayexpand" {
        return "WayExpand".to_owned();
    }
    if source.kind == "xkb" {
        let description = [
            "/usr/share/X11/xkb/rules/evdev.xml",
            "/usr/share/X11/xkb/rules/base.xml",
        ]
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .and_then(|rules| xkb_description(&rules, &source.id));
        if let Some(description) = description {
            return description;
        }
    }
    format!("{} ({})", source.id, source.kind)
}

/// The description of an XKB layout ID (`de` or `de+nodeadkeys`) in an
/// xkeyboard-config rules registry.
fn xkb_description(rules: &str, id: &str) -> Option<String> {
    let (layout, variant) = match id.split_once('+') {
        Some((layout, variant)) => (layout, Some(variant)),
        None => (id, None),
    };
    let item = |block: &str| -> Option<(String, String)> {
        let config = block.split("</configItem>").next()?;
        let field = |tag: &str| {
            let start = config.find(&format!("<{tag}>"))? + tag.len() + 2;
            let end = config[start..].find(&format!("</{tag}>"))? + start;
            Some(config[start..end].trim().to_owned())
        };
        Some((field("name")?, field("description")?))
    };
    let unescape = |text: String| {
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    };
    for block in rules.split("<layout>").skip(1) {
        let block = block.split("</layout>").next().unwrap_or(block);
        let Some((name, description)) = item(block) else {
            continue;
        };
        if name != layout {
            continue;
        }
        let Some(variant) = variant else {
            return Some(unescape(description));
        };
        return block
            .split("<variant>")
            .skip(1)
            .filter_map(item)
            .find(|(name, _)| name == variant)
            .map(|(_, description)| unescape(description));
    }
    None
}

/// Build a rollback target without overriding a different source the user
/// selected while setup was running.
/// What rollback restores: only what `changes` says setup did, or for
/// activation may have done. The WayExpand source is removed only if setup
/// is known to have written it and it was absent before. GSettings has no
/// conditional write, so removing a source WayExpand may not own could undo
/// someone else's change: after a write with an unknown outcome the
/// (inactive) source is left installed and rollback asks for removal by
/// hand (see [`Snapshot::restore_with`]). The
/// previous active source is restored only if setup asked to activate
/// WayExpand. A source someone else registered or activated is left alone.
fn restore_plan(
    original_sources: &[InputSource],
    original_active: &InputSource,
    changes: SetupChanges,
    current_sources: &[InputSource],
    current_active: &InputSource,
) -> Result<(Vec<InputSource>, InputSource)> {
    let mut restored_sources = current_sources.to_vec();
    if changes.source_added == Change::Applied
        && variant::wayexpand_index(original_sources).is_none()
    {
        if let Some(index) = variant::wayexpand_index(&restored_sources) {
            restored_sources.remove(index);
        }
    }
    let current_is_wayexpand = current_active.kind == "ibus" && current_active.id == "wayexpand";
    let target_active = if !current_is_wayexpand || !changes.activation.attempted() {
        restored_sources
            .iter()
            .find(|source| *source == current_active)
            .cloned()
    } else {
        None
    }
    .or_else(|| {
        restored_sources
            .iter()
            .find(|source| *source == original_active)
            .cloned()
    })
    .or_else(|| restored_sources.first().cloned())
    .context("no GNOME input source remains available for rollback")?;
    Ok((restored_sources, target_active))
}

pub(crate) fn active_source() -> Result<InputSource> {
    let (kind, id) = wayexpand_backend_gnome_window::active_input_source()?;
    if kind.is_empty() || id.is_empty() {
        bail!("GNOME Shell returned an empty active input source");
    }
    Ok(InputSource { kind, id })
}

/// The raw `sources` value, for rollback.
pub(crate) fn sources_raw() -> Result<String> {
    get("sources")
}

/// Rollback's activation: through its own freshly verified GNOME Shell
/// context (Shell owner, extension build and loaded instance, enforced by
/// Shell in the request), and only while `expected_current` is still the
/// active source. The user-switch counter is read before that check and
/// Shell enforces it on the request, so a switch made at any moment after
/// the check is left as chosen. When the extension cannot vouch for user
/// switches, nothing is activated and the caller's manual recovery applies.
pub(crate) fn rollback_activate(
    target: &InputSource,
    expected_current: &InputSource,
) -> Result<()> {
    let context = wayexpand_backend_gnome_window::ActivationContext::verify()
        .context("WayExpand cannot verify GNOME Shell for rollback")?;
    let actual = wayexpand_backend_gnome_window::activate_input_source_in_if_current(
        &context,
        &target.kind,
        &target.id,
        (&expected_current.kind, &expected_current.id),
    )
    .context("rollback left the current input source as it is")?;
    if actual != (target.kind.clone(), target.id.clone()) {
        bail!("GNOME Shell activated a different input source");
    }
    Ok(())
}

fn get(key: &str) -> Result<String> {
    crate::setup_ibus::command_output("gsettings", &["get", SCHEMA, key])
        .map(|value| value.trim().to_owned())
        .ok_or_else(|| anyhow::anyhow!("gsettings get {key} failed or timed out"))
}

fn set(key: &str, value: &str) -> Result<()> {
    let status = crate::setup::run_setup_command("gsettings", &["set", SCHEMA, key, value])
        .with_context(|| format!("could not set GNOME input-source {key}"))?;
    if !status.success() {
        bail!("gsettings rejected GNOME input-source {key}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_APPLIED: SetupChanges = SetupChanges {
        source_added: Change::Applied,
        activation: Change::Applied,
    };

    fn source(kind: &str, id: &str) -> InputSource {
        InputSource {
            kind: kind.into(),
            id: id.into(),
        }
    }

    #[test]
    fn rollback_restores_shell_active_source_and_removes_only_its_registration() {
        let original_sources = vec![source("xkb", "us"), source("xkb", "de")];
        let original_active = source("xkb", "de");
        let current_sources = vec![
            source("xkb", "us"),
            source("xkb", "de"),
            source("ibus", "wayexpand"),
        ];
        let (restored, active) = restore_plan(
            &original_sources,
            &original_active,
            ALL_APPLIED,
            &current_sources,
            &source("ibus", "wayexpand"),
        )
        .unwrap();
        assert_eq!(restored, original_sources);
        assert_eq!(active, original_active);
    }

    #[test]
    fn rollback_preserves_an_unrelated_source_change_made_by_the_user() {
        let original_sources = vec![source("xkb", "us"), source("xkb", "de")];
        let original_active = source("xkb", "us");
        let mut current_sources = original_sources.clone();
        current_sources.extend([source("ibus", "wayexpand"), source("xkb", "fr")]);
        let (restored, active) = restore_plan(
            &original_sources,
            &original_active,
            ALL_APPLIED,
            &current_sources,
            &source("xkb", "fr"),
        )
        .unwrap();
        assert_eq!(
            restored,
            [
                source("xkb", "us"),
                source("xkb", "de"),
                source("xkb", "fr")
            ]
        );
        assert_eq!(active, source("xkb", "fr"));
    }

    #[test]
    fn rollback_does_not_remove_a_preexisting_wayexpand_source() {
        let original_sources = vec![source("xkb", "us"), source("ibus", "wayexpand")];
        let original_active = source("ibus", "wayexpand");
        let (restored, active) = restore_plan(
            &original_sources,
            &original_active,
            ALL_APPLIED,
            &original_sources,
            &original_active,
        )
        .unwrap();
        assert_eq!(restored, original_sources);
        assert_eq!(active, original_active);
    }

    // WE-1211-41: a snapshot is earlier state, not ownership. A WayExpand
    // source the user registered and activated meanwhile, with setup
    // writing nothing and requesting nothing, is left in place and active.
    #[test]
    fn rollback_leaves_a_source_setup_never_registered_or_activated() {
        let original_sources = vec![source("xkb", "us")];
        let original_active = source("xkb", "us");
        let current_sources = vec![source("xkb", "us"), source("ibus", "wayexpand")];
        let (restored, active) = restore_plan(
            &original_sources,
            &original_active,
            SetupChanges::default(),
            &current_sources,
            &source("ibus", "wayexpand"),
        )
        .unwrap();
        assert_eq!(restored, current_sources);
        assert_eq!(active, source("ibus", "wayexpand"));
    }

    // An uncertain write or activation (it failed, but may have landed) is
    // undone like a successful one; activation alone does not remove a
    // source setup did not write.
    #[test]
    fn rollback_undoes_uncertain_changes_and_only_those() {
        let original_sources = vec![source("xkb", "us")];
        let original_active = source("xkb", "us");
        let current_sources = vec![source("xkb", "us"), source("ibus", "wayexpand")];
        let uncertain = SetupChanges {
            source_added: Change::Uncertain,
            activation: Change::Uncertain,
        };
        let (restored, active) = restore_plan(
            &original_sources,
            &original_active,
            uncertain,
            &current_sources,
            &source("ibus", "wayexpand"),
        )
        .unwrap();
        // WE-1211-50: an activation that may have happened is undone; a
        // source whose write outcome is unknown is not removed.
        assert_eq!(restored, current_sources);
        assert_eq!(active, original_active);

        let activated_only = SetupChanges {
            source_added: Change::NotAttempted,
            activation: Change::Applied,
        };
        let (restored, active) = restore_plan(
            &original_sources,
            &original_active,
            activated_only,
            &current_sources,
            &source("ibus", "wayexpand"),
        )
        .unwrap();
        assert_eq!(restored, current_sources);
        assert_eq!(active, original_active);
    }

    /// A gsettings stand-in for register_with: `hook` runs on every `get`
    /// with the call number and may change the stored list, as a user
    /// changing layouts would.
    struct FakeSources {
        value: std::cell::RefCell<String>,
        gets: std::cell::Cell<usize>,
        sets: std::cell::Cell<usize>,
    }

    impl FakeSources {
        fn new(value: &str) -> Self {
            Self {
                value: std::cell::RefCell::new(value.into()),
                gets: std::cell::Cell::new(0),
                sets: std::cell::Cell::new(0),
            }
        }

        fn run(
            &self,
            mut on_get: impl FnMut(usize, &mut String),
            mut on_set: impl FnMut(&mut String),
            journal: &mut Vec<Change>,
        ) -> Registration {
            register_with(
                || {
                    let call = self.gets.get();
                    self.gets.set(call + 1);
                    on_get(call, &mut self.value.borrow_mut());
                    Ok(self.value.borrow().clone())
                },
                |value| {
                    self.sets.set(self.sets.get() + 1);
                    on_set(&mut self.value.borrow_mut());
                    *self.value.borrow_mut() = value.into();
                    Ok(())
                },
                || Ok(()),
                |change| journal.push(change),
            )
            .unwrap()
        }
    }

    const US: &str = "[('xkb', 'us')]";
    const US_DE: &str = "[('xkb', 'us'), ('xkb', 'de')]";

    fn has(sources: &[InputSource], kind: &str, id: &str) -> bool {
        sources.contains(&source(kind, id))
    }

    // WE-1211-40: a layout added between the first read and the check just
    // before the write is detected; the next attempt keeps it.
    #[test]
    fn registration_retries_a_change_seen_before_the_write_and_keeps_it() {
        let fake = FakeSources::new(US);
        let mut journal = Vec::new();
        let result = fake.run(
            |call, value| {
                if call == 1 {
                    *value = US_DE.into();
                }
            },
            |_| {},
            &mut journal,
        );
        let Registration::Registered(sources) = result else {
            panic!("expected registration, got {result:?}");
        };
        assert!(has(&sources, "xkb", "de"), "the user's layout is kept");
        assert!(has(&sources, "ibus", "wayexpand"));
        assert_eq!(fake.sets.get(), 1);
        assert_eq!(journal, [Change::Uncertain, Change::Applied]);
    }

    // A list that keeps changing is never written.
    #[test]
    fn registration_gives_up_without_writing_when_the_list_keeps_changing() {
        let fake = FakeSources::new(US);
        let mut journal = Vec::new();
        let result = fake.run(
            |call, value| *value = format!("[('xkb', 'us'), ('xkb', 'v{call}')]"),
            |_| {},
            &mut journal,
        );
        assert_eq!(result, Registration::KeptChanging);
        assert_eq!(fake.sets.get(), 0);
        assert!(journal.is_empty(), "nothing to roll back");
    }

    // Already registered: nothing written, nothing journaled.
    #[test]
    fn registration_writes_nothing_when_wayexpand_is_already_listed() {
        let fake = FakeSources::new("[('xkb', 'us'), ('ibus', 'wayexpand')]");
        let mut journal = Vec::new();
        let result = fake.run(|_, _| {}, |_| {}, &mut journal);
        assert!(matches!(result, Registration::Registered(_)));
        assert_eq!(fake.sets.get(), 0);
        assert!(journal.is_empty());
    }

    // The documented limit: GSettings has no compare-and-set, so a change
    // landing between the last comparison and the write is overwritten.
    // This pins that the guarantee is best-effort, not atomic.
    #[test]
    fn a_change_between_the_last_check_and_the_write_is_the_documented_limit() {
        let fake = FakeSources::new(US);
        let mut journal = Vec::new();
        let result = fake.run(|_, _| {}, |value| *value = US_DE.into(), &mut journal);
        let Registration::Registered(sources) = result else {
            panic!("expected registration, got {result:?}");
        };
        assert!(!has(&sources, "xkb", "de"), "overwritten: the known limit");
        assert_eq!(journal, [Change::Uncertain, Change::Applied]);
    }

    fn snapshot(sources: &[InputSource], active: InputSource, changes: SetupChanges) -> Snapshot {
        Snapshot {
            sources: sources.to_vec(),
            active,
            changes,
        }
    }

    /// A GNOME stand-in for restore_with: a source list and an active
    /// source; `on_activate` runs inside the activation, as a user changing
    /// layouts meanwhile would.
    fn run_restore(
        snapshot: &Snapshot,
        sources: &str,
        active: InputSource,
        mut on_activate: impl FnMut(&mut String),
    ) -> (Result<()>, String, InputSource, usize) {
        let value = std::cell::RefCell::new(sources.to_owned());
        let live = std::cell::RefCell::new(active);
        let writes = std::cell::Cell::new(0);
        let result = snapshot.restore_with(
            || Ok(value.borrow().clone()),
            |_, new| {
                writes.set(writes.get() + 1);
                *value.borrow_mut() = new.into();
                true
            },
            || Some(live.borrow().clone()),
            |target, expected| {
                assert_eq!(&*live.borrow(), expected);
                *live.borrow_mut() = target.clone();
                on_activate(&mut value.borrow_mut());
                Ok(())
            },
        );
        let final_value = value.borrow().clone();
        let final_active = live.borrow().clone();
        (result, final_value, final_active, writes.get())
    }

    // WE-1211-44: a layout the user adds while rollback is activating the
    // previous source survives; only WayExpand's source is removed.
    #[test]
    fn rollback_recalculates_against_a_list_changed_during_activation() {
        let snap = snapshot(&[source("xkb", "us")], source("xkb", "us"), ALL_APPLIED);
        let (result, value, active, writes) = run_restore(
            &snap,
            "[('xkb', 'us'), ('ibus', 'wayexpand')]",
            source("ibus", "wayexpand"),
            |value| *value = "[('xkb', 'us'), ('ibus', 'wayexpand'), ('xkb', 'fr')]".into(),
        );
        result.unwrap();
        let sources = variant::parse_sources(&value).unwrap();
        assert_eq!(sources, [source("xkb", "us"), source("xkb", "fr")]);
        assert_eq!(active, source("xkb", "us"));
        assert_eq!(writes, 1);
    }

    // A switch back to WayExpand that leaves the list unchanged, made just
    // before the final write, stops the removal: nothing is written.
    #[test]
    fn rollback_does_not_remove_a_source_switched_to_just_before_the_write() {
        let snap = snapshot(&[source("xkb", "us")], source("xkb", "us"), ALL_APPLIED);
        let reads = std::cell::Cell::new(0);
        let error = snap
            .restore_with(
                || Ok("[('xkb', 'us'), ('ibus', 'wayexpand')]".to_owned()),
                |_, _| panic!("nothing may be written"),
                || {
                    reads.set(reads.get() + 1);
                    // The initial read and the loop's read see the layout;
                    // the user switches to WayExpand just before the write.
                    Some(if reads.get() <= 2 {
                        source("xkb", "us")
                    } else {
                        source("ibus", "wayexpand")
                    })
                },
                |_, _| panic!("no activation is needed"),
            )
            .unwrap_err()
            .to_string();
        assert_eq!(reads.get(), 3, "{error}");
        assert!(error.contains("would be removed by rollback"), "{error}");
    }

    // A list change made while the live source is being read is still caught
    // by the final list comparison, which runs after that read: nothing is
    // written over it.
    #[test]
    fn rollback_rechecks_the_list_after_the_last_active_source_read() {
        let snap = snapshot(&[source("xkb", "us")], source("xkb", "us"), ALL_APPLIED);
        let list = std::cell::RefCell::new("[('xkb', 'us'), ('ibus', 'wayexpand')]".to_owned());
        let reads = std::cell::Cell::new(0);
        let writes = std::cell::RefCell::new(Vec::new());
        let _ = snap.restore_with(
            || Ok(list.borrow().clone()),
            |_, value| {
                writes.borrow_mut().push(value.to_owned());
                true
            },
            || {
                reads.set(reads.get() + 1);
                // GNOME Settings adds a layout during the pre-write read.
                if reads.get() == 3 {
                    *list.borrow_mut() =
                        "[('xkb', 'us'), ('ibus', 'wayexpand'), ('xkb', 'de')]".to_owned();
                }
                Some(source("xkb", "us"))
            },
            |_, _| panic!("no activation is needed"),
        );
        assert!(reads.get() >= 3);
        for value in writes.borrow().iter() {
            assert!(
                value.contains("'de'"),
                "a write dropped the user's new layout: {value}"
            );
        }
    }

    // A rollback whose activation fails names the previous source and how
    // to finish by hand, and writes nothing.
    #[test]
    fn rollback_activation_failure_writes_nothing_and_explains() {
        let snap = snapshot(&[source("xkb", "us")], source("xkb", "us"), ALL_APPLIED);
        let value = std::cell::RefCell::new("[('xkb', 'us'), ('ibus', 'wayexpand')]".to_owned());
        let error = snap
            .restore_with(
                || Ok(value.borrow().clone()),
                |_, _| panic!("nothing may be written"),
                || Some(source("ibus", "wayexpand")),
                |_, _| bail!("the extension was reloaded"),
            )
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&display_name(&source("xkb", "us"))),
            "{error}"
        );
        assert!(!error.contains("xkb:us"), "{error}");
        assert!(
            error.contains(wayexpand_core::GNOME_INPUT_SOURCE_MANUAL_RECOVERY_ID),
            "{error}"
        );
        // Same order as the automatic rollback: switch away, then remove.
        let switch = error.find("first switch to").expect("switch step");
        let remove = error.find("remove WayExpand").expect("remove step");
        assert!(switch < remove, "{error}");
    }

    #[test]
    fn layouts_are_named_as_gnome_shows_them() {
        let rules = "<xkbConfigRegistry><layoutList>\
            <layout><configItem><name>us</name><description>English (US)</description></configItem>\
              <variantList><variant><configItem><name>intl</name><description>English (US, intl., with dead keys)</description></configItem></variant></variantList></layout>\
            <layout><configItem><name>de</name><description>German</description></configItem>\
              <variantList><variant><configItem><name>nodeadkeys</name><description>German (no dead keys)</description></configItem></variant></variantList></layout>\
            <layout><configItem><name>ca</name><description>English &amp; French</description></configItem></layout>\
            </layoutList></xkbConfigRegistry>";
        assert_eq!(
            xkb_description(rules, "us").as_deref(),
            Some("English (US)")
        );
        assert_eq!(
            xkb_description(rules, "de+nodeadkeys").as_deref(),
            Some("German (no dead keys)")
        );
        assert_eq!(
            xkb_description(rules, "ca").as_deref(),
            Some("English & French")
        );
        assert_eq!(xkb_description(rules, "de+missing"), None);
        assert_eq!(xkb_description(rules, "fr"), None);
        assert_eq!(display_name(&source("ibus", "wayexpand")), "WayExpand");
        assert_eq!(display_name(&source("ibus", "anthy")), "anthy (ibus)");
    }

    // With nothing journaled, rollback changes nothing at all.
    #[test]
    fn rollback_with_an_empty_journal_changes_nothing() {
        let snap = snapshot(
            &[source("xkb", "us")],
            source("xkb", "us"),
            SetupChanges::default(),
        );
        let (result, _, active, writes) = run_restore(
            &snap,
            "[('xkb', 'us'), ('ibus', 'wayexpand')]",
            source("ibus", "wayexpand"),
            |_| panic!("nothing may be activated"),
        );
        result.unwrap();
        assert_eq!(active, source("ibus", "wayexpand"));
        assert_eq!(writes, 0);
    }

    // WE-1211-50: after a source write with an unknown outcome, rollback
    // switches away from WayExpand but leaves the inactive source
    // installed, writes nothing, and says how to remove it by hand.
    #[test]
    fn rollback_leaves_a_source_of_uncertain_ownership_and_explains() {
        let snap = snapshot(
            &[source("xkb", "us")],
            source("xkb", "us"),
            SetupChanges {
                source_added: Change::Uncertain,
                activation: Change::Applied,
            },
        );
        let (result, value, active, writes) = run_restore(
            &snap,
            "[('xkb', 'us'), ('ibus', 'wayexpand')]",
            source("ibus", "wayexpand"),
            |_| {},
        );
        let error = result.unwrap_err().to_string();
        assert!(error.contains("left in place"), "{error}");
        assert!(error.contains("Input Sources"), "{error}");
        assert_eq!(writes, 0);
        assert!(has(
            &variant::parse_sources(&value).unwrap(),
            "ibus",
            "wayexpand"
        ));
        assert_eq!(active, source("xkb", "us"));
    }
}
