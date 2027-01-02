//! "Matcher preview": an in-process preview of saved snippet matching.
//!
//! Each typed character is fed through the same core matcher the daemon uses,
//! with commands disabled. It does not exercise desktop capture, focus,
//! portals, keyboard layouts, pass-through, sensitive fields, or real client
//! insertion.

use unicode_segmentation::UnicodeSegmentation;
use wayexpand_core::{
    form_fields, Config, ExpansionEngine, ExpansionResult, Explanation, InputEvent, WindowContext,
};

/// What the field should become after an edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rewrite {
    pub text: String,
    /// Caret position in characters, when an expansion moved it.
    pub caret: Option<usize>,
}

#[derive(Default)]
pub(crate) struct Playground {
    pub text: String,
    /// The text as the engine last saw it; the next edit is diffed against
    /// this to recover the keystrokes.
    seen: String,
    engine: Option<ExpansionEngine>,
    pub expansions: usize,
    /// Characters the user did not have to type (replacement minus trigger).
    pub keystrokes_saved: usize,
    pub last_trigger: Option<String>,
    /// Application context in which `last_trigger` matched. The preview is
    /// local matcher evidence only and must not survive a config or app change.
    pub last_match_app: Option<String>,
    /// True when the current text ends with a form trigger. Forms need the
    /// deferred form overlay and cannot be simulated by this text-only field.
    pub form_detected: bool,
    /// Side-effect-free explanation of the current text and preview app.
    pub explanation: Option<Explanation>,
    /// A safe validation message for a draft that cannot be tested yet.
    pub config_error: Option<String>,
}

impl Playground {
    /// Forget the compiled library; it is rebuilt from the next saved config.
    pub fn invalidate(&mut self) {
        self.engine = None;
        self.last_trigger = None;
        self.last_match_app = None;
        // Keep the last observed document as the diff baseline. The next
        // edit may already include a fresh keystroke; clearing this would
        // mistake that character for old context and skip matching it.
        self.form_detected = false;
        self.explanation = None;
        self.config_error = None;
    }

    pub fn needs_engine(&self) -> bool {
        self.engine.is_none()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.seen.clear();
        self.last_trigger = None;
        self.last_match_app = None;
        self.form_detected = false;
        self.explanation = None;
        self.config_error = None;
        if let Some(engine) = self.engine.as_mut() {
            engine.process(InputEvent::Reset);
        }
    }

    /// Apply the field's new contents. `caret_at_end` is false when the user
    /// edited somewhere other than the end, which resets matching the same
    /// way cursor navigation does in a real application.
    pub fn edit(
        &mut self,
        config: &Config,
        app: &str,
        backend: &str,
        new_text: &str,
        caret_at_end: bool,
    ) -> Option<Rewrite> {
        if self.engine.is_none() {
            self.engine = build_engine(config);
            // The visible field survives config invalidation, but it may
            // contain text produced by earlier expansions. Replaying it as
            // keystrokes could complete a partial trigger in the replacement
            // and expand that text a second time. Treat its preceding context
            // as unknown until the user types a real boundary.
            if !self.seen.is_empty() {
                let engine = self.engine.as_mut()?;
                engine.reset_with_unknown_preceding_text();
            }
        }
        let engine = self.engine.as_mut()?;
        let window = (!app.trim().is_empty()).then(|| WindowContext {
            app_id: Some(app.trim().to_owned()),
            title: None,
            instance_id: None,
        });
        if engine.current_window() != window.as_ref() {
            engine.set_current_window(window);
        }

        let appended = new_text
            .strip_prefix(self.seen.as_str())
            .filter(|_| caret_at_end);
        let Some(appended) = appended else {
            let removed_at_end = caret_at_end && self.seen.starts_with(new_text);
            match removed_at_end.then(|| clusters_after(&self.seen, new_text.len())) {
                Some(Some(count)) => {
                    for _ in 0..count {
                        engine.process(InputEvent::Backspace);
                    }
                }
                // Part of a character is left (an accent was removed from its
                // letter). The matcher has no such step, and what is before
                // the caret is not a start of input.
                Some(None) => engine.reset_with_unknown_preceding_text(),
                None => {
                    engine.process(InputEvent::Reset);
                }
            }
            self.seen = new_text.to_owned();
            let explanation = engine.explain(new_text, backend);
            self.set_explanation(config, explanation);
            return None;
        };

        let mut text = self.seen.clone();
        let mut caret = None;
        let mut rewritten = false;
        let mut results = Vec::new();
        for character in appended.chars() {
            text.push(character);
            caret = None;
            engine.process_text_char_into(character, &mut results);
            for result in results.drain(..) {
                if let Some(moved) = apply(&mut text, &result) {
                    rewritten = true;
                    caret = moved;
                    self.expansions += 1;
                    self.keystrokes_saved += result
                        .insert
                        .chars()
                        .count()
                        .saturating_sub(result.matched_text.chars().count());
                    self.last_trigger = Some(result.trigger.to_string());
                    self.last_match_app = Some(app.trim().to_owned());
                    engine.commit_applied_expansion(&result);
                }
            }
        }
        self.seen = text.clone();
        let explained_text = if rewritten {
            self.last_trigger.as_deref().unwrap_or(&text)
        } else {
            &text
        };
        let explanation = engine.explain(explained_text, backend);
        self.set_explanation(config, explanation);
        rewritten.then_some(Rewrite { text, caret })
    }

    fn set_explanation(&mut self, config: &Config, explanation: Explanation) {
        self.form_detected = explanation.snippet.as_ref().is_some_and(|trigger| {
            !explanation.checks.iter().any(|check| {
                matches!(check.name, "enabled" | "app filter")
                    && check.status == wayexpand_core::CheckStatus::Fail
            }) && config.expansion.iter().any(|expansion| {
                expansion.trigger == *trigger
                    && form_fields(&expansion.replacement).is_ok_and(|fields| !fields.is_empty())
            })
        });
        self.explanation = Some(explanation);
    }
}

/// The library as the daemon would run it, minus anything with side
/// effects: command-backed snippets never run from a text field.
fn build_engine(config: &Config) -> Option<ExpansionEngine> {
    let mut engine = ExpansionEngine::new(config.clone()).ok()?;
    engine.set_commands_disabled(true);
    Some(engine)
}

/// How many Backspaces remove everything in `text` from byte `start` on: the
/// matcher deletes one grapheme cluster per Backspace. `None` if `start` is
/// inside a cluster.
fn clusters_after(text: &str, start: usize) -> Option<usize> {
    let mut clusters = text.grapheme_indices(true).map(|(index, _)| index);
    clusters
        .any(|index| index == start)
        .then(|| clusters.count() + 1)
}

/// Replace the matched suffix of `text` with the result, returning the new
/// caret position when the replacement placed one with `{{cursor}}`. The
/// suffix is checked first; a result that does not match the text is
/// ignored rather than erasing unrelated characters.
fn apply(text: &mut String, result: &ExpansionResult) -> Option<Option<usize>> {
    let mut erase = result.matched_text.clone();
    let mut insert = result.insert.clone();
    if let Some(character) = result.reinsert_after {
        erase.push(character);
        insert.push(character);
    }
    if !text.ends_with(erase.as_str()) {
        return None;
    }
    text.truncate(text.len() - erase.len());
    text.push_str(&insert);
    // Real output moves left one grapheme cluster per step, and over the
    // reinserted delimiter; the field's caret counts characters.
    let back = result.cursor_steps().filter(|back| *back > 0);
    Some(back.map(|back| {
        let after: usize = text
            .graphemes(true)
            .rev()
            .take(back)
            .map(|cluster| cluster.chars().count())
            .sum();
        text.chars().count() - after
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config::parse(
            r#"
            [[expansion]]
            trigger = ";sig"
            replacement = "Best regards"

            [[expansion]]
            trigger = "brb"
            replacement = "be right back"
            match_mode = "word-boundary"

            [[expansion]]
            trigger = ";tag"
            replacement = "v{{cursor}}!"

            [[expansion]]
            trigger = ";cmd"
            replacement = ""
            [expansion.command]
            program = "/bin/echo"
            args = ["side effect"]
            "#,
        )
        .unwrap()
    }

    /// Type `input` one keystroke at a time, as egui reports it.
    fn type_text(playground: &mut Playground, config: &Config, input: &str) -> Option<usize> {
        let mut caret = None;
        for character in input.chars() {
            let mut next = playground.text.clone();
            next.push(character);
            playground.text = next.clone();
            if let Some(rewrite) = playground.edit(config, "", "libei", &next, true) {
                playground.text = rewrite.text;
                caret = rewrite.caret;
            }
        }
        caret
    }

    #[test]
    fn a_trigger_expands_in_place_and_counts_saved_keystrokes() {
        let config = config();
        let mut playground = Playground::default();
        type_text(&mut playground, &config, "Thanks! ;sig");
        assert_eq!(playground.text, "Thanks! Best regards");
        assert_eq!(playground.expansions, 1);
        assert_eq!(
            playground.keystrokes_saved,
            "Best regards".len() - ";sig".len()
        );
        assert_eq!(playground.last_trigger.as_deref(), Some(";sig"));
    }

    #[test]
    fn word_boundary_triggers_keep_the_delimiter_that_completed_them() {
        let config = config();
        let mut playground = Playground::default();
        type_text(&mut playground, &config, "brbx brb ");
        assert_eq!(playground.text, "brbx be right back ");

        let mut fresh = Playground::default();
        type_text(&mut fresh, &config, "brb ");
        assert_eq!(fresh.text, "be right back ");
    }

    #[test]
    fn cursor_markers_place_the_caret() {
        let config = config();
        let mut playground = Playground::default();
        let caret = type_text(&mut playground, &config, ";tag");
        assert_eq!(playground.text, "v!");
        assert_eq!(caret, Some(1));
    }

    #[test]
    fn the_caret_lands_where_real_output_leaves_it() {
        let config = Config::parse(
            "[[expansion]]\ntrigger = ';dev'\nreplacement = 'a{{cursor}}\u{1F469}\u{200d}\u{1F4BB}b'\n\
             [[expansion]]\ntrigger = 'brb'\nreplacement = 'back{{cursor}}'\n\
             match_mode = 'word-boundary'\n",
        )
        .unwrap();
        let mut playground = Playground::default();
        // One step left crosses the whole emoji, which is three characters.
        assert_eq!(type_text(&mut playground, &config, ";dev"), Some(1));

        // The cursor goes before the delimiter typed after the trigger.
        let mut playground = Playground::default();
        assert_eq!(type_text(&mut playground, &config, "brb "), Some(4));
        assert_eq!(playground.text, "back ");
    }

    #[test]
    fn command_snippets_are_never_run() {
        let config = config();
        let mut playground = Playground::default();
        type_text(&mut playground, &config, ";cmd ");
        assert_eq!(playground.text, ";cmd ");
        assert_eq!(playground.expansions, 0);
    }

    #[test]
    fn filtered_form_does_not_claim_it_will_open_for_the_wrong_app() {
        let config = Config::parse(
            r#"
            [[expansion]]
            trigger = ";incident"
            replacement = "Host: {{field:host}}"
            app_filter = ["app_id_exact:org.allowed"]
            "#,
        )
        .unwrap();
        let mut playground = Playground::default();

        playground.edit(&config, "org.blocked", "libei", ";incident", true);

        assert!(!playground.form_detected);
        assert!(playground
            .explanation
            .as_ref()
            .unwrap()
            .checks
            .iter()
            .any(|check| check.name == "app filter"
                && check.status == wayexpand_core::CheckStatus::Fail));
    }

    #[test]
    fn allowed_form_still_explains_that_the_text_playground_cannot_open_it() {
        let config = Config::parse(
            r#"
            [[expansion]]
            trigger = ";incident"
            replacement = "Host: {{field:host}}"
            app_filter = ["app_id_exact:org.allowed"]
            "#,
        )
        .unwrap();
        let mut playground = Playground::default();

        playground.edit(&config, "org.allowed", "libei", ";incident", true);

        assert!(playground.form_detected);
    }

    #[test]
    fn backspace_and_mid_text_edits_keep_the_matcher_in_step() {
        let config = config();
        let mut playground = Playground::default();
        type_text(&mut playground, &config, ";six");
        // Backspace twice, then finish the trigger.
        playground.text = ";s".into();
        assert!(playground.edit(&config, "", "libei", ";s", true).is_none());
        type_text(&mut playground, &config, "ig");
        assert_eq!(playground.text, "Best regards");

        // An edit away from the end resets matching instead of expanding.
        playground.clear();
        type_text(&mut playground, &config, ";si");
        assert!(playground
            .edit(&config, "", "libei", "X;si", false)
            .is_none());
        playground.text = "X;si".into();
        type_text(&mut playground, &config, "g");
        assert_eq!(playground.text, "X;sig");
    }

    /// Apply `text` as one edit at the end of the field.
    fn edit_to(playground: &mut Playground, config: &Config, text: &str) {
        playground.text = text.to_owned();
        if let Some(rewrite) = playground.edit(config, "", "libei", text, true) {
            playground.text = rewrite.text;
            assert_eq!(rewrite.caret, None);
        }
    }

    #[test]
    fn deleting_a_cluster_of_several_characters_keeps_the_trigger_before_it() {
        let config =
            Config::parse("[[expansion]]\ntrigger = ';abc'\nreplacement = 'done'\n").unwrap();
        for cluster in [
            "\u{1F469}\u{200d}\u{1F4BB}",
            "e\u{301}",
            "\u{1F1E9}\u{1F1EA}",
            "x",
            "xy\u{301}z",
        ] {
            let mut playground = Playground::default();
            edit_to(&mut playground, &config, ";a");
            edit_to(&mut playground, &config, &format!(";a{cluster}"));
            edit_to(&mut playground, &config, ";a");
            edit_to(&mut playground, &config, ";ab");
            edit_to(&mut playground, &config, ";abc");
            assert_eq!(playground.text, "done", "{cluster:?}");
            assert_eq!(playground.expansions, 1, "{cluster:?}");
        }
    }

    /// Removing only part of a cluster is not a Backspace the matcher knows,
    /// so what is left before the caret is unknown text, never a boundary.
    #[test]
    fn deleting_part_of_a_cluster_is_not_a_word_boundary() {
        let config = config();
        for (before, after) in [
            ("e\u{301}", "e"),
            ("\u{1F469}\u{200d}\u{1F4BB}", "\u{1F469}"),
        ] {
            let mut playground = Playground::default();
            edit_to(&mut playground, &config, before);
            edit_to(&mut playground, &config, after);
            type_text(&mut playground, &config, "brb ");
            assert_eq!(playground.text, format!("{after}brb "));
            // That space is a boundary again.
            type_text(&mut playground, &config, "brb ");
            assert_eq!(playground.text, format!("{after}brb be right back "));
        }
    }

    #[test]
    fn rebuilding_after_invalidation_does_not_expand_trigger_text_in_existing_output() {
        let config = Config::parse(
            r#"
            [[expansion]]
            trigger = ";sig"
            replacement = "Regards ;inner"

            [[expansion]]
            trigger = ";inner"
            replacement = "Expanded twice"
            "#,
        )
        .unwrap();
        let mut playground = Playground::default();
        type_text(&mut playground, &config, ";sig");
        assert_eq!(playground.text, "Regards ;inner");

        playground.invalidate();
        let mut next = playground.text.clone();
        next.push('!');
        playground.text = next.clone();
        assert!(playground.edit(&config, "", "libei", &next, true).is_none());

        assert_eq!(playground.text, "Regards ;inner!");
        assert_eq!(playground.expansions, 1);
    }

    #[test]
    fn rebuild_does_not_complete_a_partial_trigger_inside_existing_output() {
        let config = Config::parse(
            r#"
            [[expansion]]
            trigger = ";signature"
            replacement = "Regards ;sig"
            "#,
        )
        .unwrap();
        let mut playground = Playground::default();
        type_text(&mut playground, &config, "x;signature");
        assert_eq!(playground.text, "xRegards ;sig");

        playground.invalidate();
        type_text(&mut playground, &config, "nature");

        assert_eq!(playground.text, "xRegards ;signature");
        assert_eq!(playground.expansions, 1);
    }
}
