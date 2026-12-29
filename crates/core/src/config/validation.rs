use super::*;

#[cfg(test)]
thread_local! {
    static VALIDATION_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_validation_calls_for_test() {
    VALIDATION_CALLS.with(|calls| calls.set(0));
}

#[cfg(test)]
pub(super) fn validation_calls_for_test() -> usize {
    VALIDATION_CALLS.with(std::cell::Cell::get)
}

impl Config {
    /// Validate scalar settings that frontends can check without compiling or
    /// analyzing the complete snippet library.
    pub fn validate_setting_ranges(&self) -> Result<(), ConfigError> {
        if !(1..=4096).contains(&self.settings.max_buffer_chars) {
            return Err(ConfigError::InvalidBufferLimit);
        }
        if !(1..=crate::config::MAX_KEYSTROKE_MAX_CHARS)
            .contains(&self.settings.keystroke_max_chars)
        {
            return Err(ConfigError::InvalidKeystrokeLimit {
                maximum: crate::config::MAX_KEYSTROKE_MAX_CHARS,
            });
        }
        if !(1..=crate::config::MAX_IBUS_COMMIT_MAX_CHARS)
            .contains(&self.settings.ibus_commit_max_chars)
        {
            return Err(ConfigError::InvalidIbusCommitLimit {
                maximum: crate::config::MAX_IBUS_COMMIT_MAX_CHARS,
            });
        }
        Ok(())
    }

    /// Validate a configuration assembled through the public Rust API.
    /// Parsing is not the only way callers can construct `Config`, so engine
    /// construction and other consumers can enforce the same limits here.
    pub fn validate(&self) -> Result<(), ConfigError> {
        #[cfg(test)]
        VALIDATION_CALLS.with(|calls| calls.set(calls.get() + 1));
        self.validate_metadata_with_snippets(None).map(drop)
    }

    /// Validate once and retain an immutable snapshot with the derived data
    /// used by runtime consumers.
    pub fn validate_snapshot(&self) -> Result<crate::ValidatedConfig, ConfigError> {
        self.validate_snapshot_with_snippets(None)
    }

    /// As [`Self::validate_snapshot`], using an external static library for
    /// template includes.
    pub fn validate_snapshot_with_snippets(
        &self,
        snippets: Option<std::sync::Arc<crate::SnippetLibrary>>,
    ) -> Result<crate::ValidatedConfig, ConfigError> {
        let metadata = self.validate_metadata_with_snippets(snippets)?;
        let config = Arc::new(self.clone());
        // Matcher structure is immutable. Compile it into this generation so
        // separate input contexts can share the trie while retaining private
        // mutable input, composition, and pending-output state.
        let matcher = Arc::new(
            crate::Matcher::try_new(
                metadata
                    .effective_triggers
                    .iter()
                    .map(|(_, trigger)| trigger.as_str()),
            )
            .expect("validated effective-trigger limit fits matcher indices"),
        );
        let compiled_expansions = config
            .expansion
            .iter()
            .zip(metadata.template_dependencies.iter())
            .map(
                |(expansion, template_dependencies)| super::CompiledExpansionMetadata {
                    id: Arc::from(expansion.id.as_str()),
                    trigger: Arc::from(expansion.trigger.as_str()),
                    replacement: Arc::from(expansion.replacement.as_str()),
                    command: expansion.command.clone().map(Arc::new),
                    template_dependencies: template_dependencies.clone(),
                    html: expansion
                        .html
                        .clone()
                        .map(|html| Arc::new(zeroize::Zeroizing::new(html))),
                },
            )
            .collect();
        let (clipboard, others): (Vec<_>, Vec<_>) =
            metadata.effective_triggers.iter().partition(|(index, _)| {
                let expansion = &config.expansion[*index];
                expansion.command.is_none()
                    && metadata.template_dependencies[*index]
                        .clipboard_class
                        .uses_clipboard()
            });
        let clipboard_triggers = crate::engine::cache::ClipboardTriggers::new(
            clipboard
                .into_iter()
                .map(|(_, trigger)| trigger.clone())
                .collect(),
            others
                .into_iter()
                .map(|(_, trigger)| trigger.clone())
                .collect(),
        )
        .map(Arc::new);
        Ok(crate::ValidatedConfig {
            config,
            compiled_expansions,
            resolved_policy: self.organization.clone(),
            normalized_ids: self
                .expansion
                .iter()
                .map(|expansion| expansion.id.to_ascii_lowercase())
                .collect(),
            effective_triggers: metadata.effective_triggers,
            matcher,
            clipboard_triggers,
            app_filters: metadata.app_filters,
            form_fields: metadata.form_fields,
            template_variables: metadata.template_variables,
            compiled_templates: metadata.compiled_templates,
            snippets: metadata.snippets,
            undo_chord: metadata.undo_chord,
            hotkeys: metadata.hotkeys,
            regex_triggers: metadata.regex_triggers.map(Arc::new),
        })
    }

    fn validate_metadata_with_snippets(
        &self,
        snippets: Option<std::sync::Arc<crate::SnippetLibrary>>,
    ) -> Result<ValidatedMetadata, ConfigError> {
        if self.expansion.len() > MAX_EXPANSIONS {
            return Err(ConfigError::TooManyExpansions {
                count: self.expansion.len(),
                maximum: MAX_EXPANSIONS,
            });
        }
        self.validate_setting_ranges()?;
        // Terminal scoping must name a stable app ID or exact executable path;
        // an editable window title is too weak to decide where raw-input
        // expansion may type.
        for (index, raw) in self.settings.terminal_apps.iter().enumerate() {
            let parsed = crate::AppFilter::parse(raw);
            let valid = index < crate::config::MAX_TERMINAL_APPS
                && parsed.as_ref().is_some_and(|filter| {
                    matches!(
                        filter,
                        crate::AppFilter::AppIdExact(_)
                            | crate::AppFilter::AppIdGlob(_)
                            | crate::AppFilter::ProcessExecutableExact(_)
                            | crate::AppFilter::ProcessNameExact(_)
                    ) && weak_scope_filter_allowed(filter, &self.organization)
                });
            if !valid {
                return Err(ConfigError::InvalidTerminalApp {
                    index,
                    maximum: crate::config::MAX_TERMINAL_APPS,
                });
            }
        }
        // Evdev fallback ownership must be tied to a stable application ID
        // or exact executable path, never an editable title or a broad
        // heuristic.
        for (index, raw) in self.settings.raw_capture_apps.iter().enumerate() {
            let parsed = crate::AppFilter::parse(raw);
            let valid = index < crate::config::MAX_RAW_CAPTURE_APPS
                && parsed.as_ref().is_some_and(|filter| {
                    matches!(
                        filter,
                        crate::AppFilter::AppIdExact(_)
                            | crate::AppFilter::AppIdGlob(_)
                            | crate::AppFilter::ProcessExecutableExact(_)
                            | crate::AppFilter::ProcessNameExact(_)
                    ) && weak_scope_filter_allowed(filter, &self.organization)
                });
            if !valid {
                return Err(ConfigError::InvalidRawCaptureApp {
                    index,
                    maximum: crate::config::MAX_RAW_CAPTURE_APPS,
                });
            }
        }
        if self.settings.disabled_groups.len() > crate::limits::MAX_DISABLED_GROUPS
            || !self
                .settings
                .disabled_groups
                .iter()
                .all(|name| valid_group_name(name, false))
        {
            return Err(ConfigError::InvalidDisabledGroups);
        }
        let undo_chord = self
            .settings
            .undo_chord
            .as_deref()
            .map(KeyChord::parse)
            .transpose()
            .map_err(|error| ConfigError::InvalidUndoChord {
                reason: chord_error_reason(&error),
            })?;
        if self.hotkey.len() > MAX_HOTKEYS {
            return Err(ConfigError::TooManyHotkeys {
                count: self.hotkey.len(),
                maximum: MAX_HOTKEYS,
            });
        }
        let mut hotkeys = Vec::new();
        let mut parsed_hotkeys = HashMap::<KeyChord, usize>::new();
        for (index, binding) in self.hotkey.iter().enumerate() {
            let chord =
                KeyChord::parse(&binding.chord).map_err(|error| ConfigError::InvalidHotkey {
                    index,
                    reason: chord_error_reason(&error),
                })?;
            if binding.enabled && undo_chord.as_ref().is_some_and(|undo| undo == &chord) {
                return Err(ConfigError::UndoHotkeyCollision {
                    chord: chord.to_string(),
                    index,
                });
            }
            if binding.description.chars().count() > MAX_HOTKEY_DESCRIPTION_CHARS
                || binding.description.contains('\0')
            {
                return Err(ConfigError::InvalidHotkey {
                    index,
                    reason: "description is too long or contains NUL",
                });
            }
            if let Err(reason) = validate_command_config(&binding.command) {
                return Err(ConfigError::InvalidHotkey { index, reason });
            }
            if self.organization.safe_mode
                && self.organization.require_broker_actions
                && binding.command.action.is_none()
            {
                return Err(ConfigError::InvalidHotkey {
                    index,
                    reason:
                        "direct command execution is prohibited; configure a named broker action",
                });
            }
            if self
                .organization
                .command_path_is_blocked(&binding.command.program)
                && binding.command.action.is_none()
            {
                return Err(ConfigError::InvalidHotkey {
                    index,
                    reason: "command program must be an absolute path by organization policy",
                });
            }
            let mut argument_chars = 0usize;
            for argument in &binding.command.args {
                if argument.chars().count() > MAX_COMMAND_ARG_CHARS || argument.contains('\0') {
                    return Err(ConfigError::InvalidHotkey {
                        index,
                        reason: "command argument is too long or contains NUL",
                    });
                }
                argument_chars = argument_chars.saturating_add(argument.chars().count());
                if argument_chars > MAX_COMMAND_ARG_DATA_CHARS {
                    return Err(ConfigError::InvalidHotkey {
                        index,
                        reason: "command argument data is too large",
                    });
                }
            }
            if binding.enabled {
                hotkeys.push((index, chord.to_string()));
                parsed_hotkeys.insert(chord, index);
            }
        }
        hotkeys.sort_unstable_by(|left, right| {
            left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0))
        });
        for pair in hotkeys.windows(2) {
            if pair[0].1 == pair[1].1 {
                return Err(ConfigError::DuplicateHotkey {
                    chord: pair[0].1.clone(),
                    first: pair[0].0,
                    second: pair[1].0,
                });
            }
        }
        if self.settings.template_env.len() > MAX_TEMPLATE_ENV {
            return Err(ConfigError::InvalidTemplateEnv {
                reason: "too many template_env names (maximum 32)",
            });
        }
        for name in &self.settings.template_env {
            let mut characters = name.chars();
            let valid = name.len() <= 256
                && characters
                    .next()
                    .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
                && characters
                    .all(|character| character.is_ascii_alphanumeric() || character == '_');
            if !valid {
                return Err(ConfigError::InvalidTemplateEnv {
                    reason: "template_env names must be ASCII letters, digits, or _, not starting with a digit",
                });
            }
        }
        // An externally supplied library replaces the config's own, so only
        // build the latter when it is actually used.
        let snippets = snippets.unwrap_or_else(|| self.includable_snippets());
        let template_context = self.validation_template_context(Arc::clone(&snippets));
        let mut total_trigger_chars = 0usize;
        let mut expansion_ids = HashMap::with_capacity(self.expansion.len());
        let mut app_filters = Vec::with_capacity(self.expansion.len());
        let mut validated_form_fields = Vec::with_capacity(self.expansion.len());
        let mut template_variables = Vec::with_capacity(self.expansion.len());
        let mut compiled_templates = Vec::with_capacity(self.expansion.len());
        let mut regex_triggers = Vec::new();
        for (index, expansion) in self.expansion.iter().enumerate() {
            if expansion.delivery == crate::ExpansionDelivery::GenerateOnly
                && expansion.command.is_some()
            {
                return Err(ConfigError::InvalidDelivery { index });
            }
            if !is_uuid(&expansion.id) {
                return Err(ConfigError::InvalidExpansionId { index });
            }
            if let Some(first) = expansion_ids.insert(expansion.id.to_ascii_lowercase(), index) {
                return Err(ConfigError::DuplicateExpansionId {
                    first,
                    second: index,
                });
            }
            if expansion.trigger.is_empty() {
                return Err(ConfigError::EmptyTrigger { index });
            }
            if expansion.trigger.contains('\0') {
                return Err(ConfigError::NulCharacter {
                    index,
                    field: "trigger",
                });
            }
            if expansion.replacement.contains('\0') {
                return Err(ConfigError::NulCharacter {
                    index,
                    field: "replacement",
                });
            }
            let mut trigger_length = expansion.trigger.chars().count();
            if expansion.is_regex() {
                // The pattern has its own byte limit, checked when compiled.
                trigger_length = 0;
            } else if trigger_length > MAX_TRIGGER_CHARS {
                return Err(ConfigError::TriggerTooLong {
                    index,
                    length: trigger_length,
                    maximum: MAX_TRIGGER_CHARS,
                });
            }
            if expansion.aliases.len() > MAX_ALIASES {
                return Err(ConfigError::TooManyAliases {
                    index,
                    maximum: MAX_ALIASES,
                });
            }
            for alias in &expansion.aliases {
                if alias.is_empty() {
                    return Err(ConfigError::EmptyTrigger { index });
                }
                if alias.contains('\0') {
                    return Err(ConfigError::NulCharacter {
                        index,
                        field: "alias",
                    });
                }
                let length = alias.chars().count();
                if length > MAX_TRIGGER_CHARS {
                    return Err(ConfigError::TriggerTooLong {
                        index,
                        length,
                        maximum: MAX_TRIGGER_CHARS,
                    });
                }
                trigger_length = trigger_length.saturating_add(length);
            }
            if expansion.replacement.len() > MAX_REPLACEMENT_BYTES {
                return Err(ConfigError::ReplacementTooLarge {
                    index,
                    length: expansion.replacement.len(),
                    maximum: MAX_REPLACEMENT_BYTES,
                });
            }
            if let Some(html) = &expansion.html {
                validate_html_snippet(expansion, html)
                    .map_err(|reason| ConfigError::InvalidHtml { index, reason })?;
            }
            if expansion.description.chars().count() > MAX_DESCRIPTION_CHARS {
                return Err(ConfigError::DescriptionTooLong {
                    index,
                    maximum: MAX_DESCRIPTION_CHARS,
                });
            }
            if expansion.description.contains('\0') {
                return Err(ConfigError::NulCharacter {
                    index,
                    field: "description",
                });
            }
            if expansion.tags.len() > MAX_TAGS
                || expansion
                    .tags
                    .iter()
                    .any(|tag| tag.chars().count() > MAX_TAG_CHARS || tag.contains('\0'))
            {
                return Err(ConfigError::InvalidTags { index });
            }
            if expansion.app_filter.len() > MAX_APP_FILTERS
                || expansion.app_filter.iter().any(|filter| {
                    filter.trim().is_empty()
                        || filter.chars().count() > MAX_APP_FILTER_CHARS
                        || filter.contains('\0')
                })
            {
                return Err(ConfigError::InvalidAppFilter { index });
            }
            let parsed_filters: Vec<AppFilter> = expansion
                .app_filter
                .iter()
                .filter_map(|filter| AppFilter::parse(filter))
                .collect();
            if parsed_filters.len() != expansion.app_filter.len() {
                return Err(ConfigError::InvalidAppFilter { index });
            }
            if self.organization.safe_mode
                && !self.organization.allow_weak_app_filters
                && parsed_filters.iter().any(AppFilter::is_weak)
            {
                return Err(ConfigError::InvalidAppFilter { index });
            }
            app_filters.push(parsed_filters);
            if expansion.category.chars().count() > MAX_CATEGORY_CHARS
                || expansion.category.contains('\0')
            {
                return Err(ConfigError::InvalidCategory { index });
            }
            if !valid_group_name(&expansion.group, true) {
                return Err(ConfigError::InvalidGroup { index });
            }
            if let Some(output_file) = &expansion.output_file {
                validate_output_file(output_file, expansion.command.is_some())
                    .map_err(|reason| ConfigError::InvalidOutputFile { index, reason })?;
            }
            if let Some(command) = &expansion.command {
                if let Err(reason) = validate_command_config(command) {
                    return Err(ConfigError::InvalidCommand { index, reason });
                }
                if self.organization.safe_mode
                    && self.organization.require_broker_actions
                    && command.action.is_none()
                {
                    return Err(ConfigError::InvalidCommand {
                        index,
                        reason: "direct command execution is prohibited; configure a named broker action",
                    });
                }
                if command.action.is_none()
                    && self.organization.command_path_is_blocked(&command.program)
                {
                    return Err(ConfigError::InvalidCommand {
                        index,
                        reason: "program must be an absolute path by organization policy",
                    });
                }
            }
            compiled_templates.push(if expansion.command.is_some() {
                None
            } else {
                let compiled = crate::CompiledTemplate::compile(&expansion.replacement)
                    .map_err(|source| ConfigError::InvalidTemplate { index, source })?;
                compiled
                    .validate_with_cursor(&template_context)
                    .map_err(|source| ConfigError::InvalidTemplate { index, source })?;
                Some(Arc::new(compiled))
            });
            template_variables.push(
                crate::template_variables(&expansion.replacement)
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            );
            let parsed_form_fields = if let Some(command) = &expansion.command {
                match crate::form_fields(&expansion.replacement) {
                    Ok(fields) if !fields.is_empty() => {
                        if command.action.is_none() {
                            return Err(ConfigError::InvalidTemplate {
                                index,
                                source: TemplateError::InvalidField,
                            });
                        }
                        let mut parameter_names = std::collections::HashSet::new();
                        if fields.iter().any(|field| {
                            !field.required
                                || !form_action_parameter_name(&field.key).is_some_and(|name| {
                                    !name.is_empty()
                                        && name.len() <= 32
                                        && name.as_bytes()[0].is_ascii_lowercase()
                                        && name.bytes().all(|byte| {
                                            byte.is_ascii_lowercase()
                                                || byte.is_ascii_digit()
                                                || byte == b'_'
                                        })
                                        && parameter_names.insert(name)
                                })
                        }) {
                            return Err(ConfigError::InvalidTemplate {
                                index,
                                source: TemplateError::InvalidField,
                            });
                        }
                        Some(Arc::new(fields))
                    }
                    _ => None,
                }
            } else {
                let fields = crate::form_fields(&expansion.replacement)
                    .map_err(|source| ConfigError::InvalidTemplate { index, source })?;
                (!fields.is_empty()).then(|| Arc::new(fields))
            };
            let captures = crate::capture_variables(&expansion.replacement);
            if expansion.is_regex() {
                let invalid = |reason| ConfigError::InvalidRegexTrigger { index, reason };
                // A regex trigger types its replacement the moment it
                // matches, from text only it saw: keep it to static text.
                if !expansion.aliases.is_empty() {
                    return Err(invalid("regex triggers take no aliases"));
                }
                if expansion.propagate_case {
                    return Err(invalid("regex triggers do not support propagate_case"));
                }
                if expansion.command.is_some() {
                    return Err(invalid("regex triggers cannot run commands"));
                }
                if parsed_form_fields.is_some() {
                    return Err(invalid("regex triggers cannot open forms"));
                }
                let regex = crate::regex_trigger::compile(&expansion.trigger).map_err(invalid)?;
                let names: Vec<&str> = crate::regex_trigger::capture_names(&regex).collect();
                if let Some(name) = captures.iter().find(|name| !names.contains(name)) {
                    return Err(ConfigError::InvalidTemplate {
                        index,
                        source: TemplateError::UnknownCapture {
                            name: (*name).to_owned(),
                        },
                    });
                }
                if expansion.is_keyboard_matchable() {
                    if regex_triggers.len() >= crate::limits::MAX_REGEX_TRIGGERS {
                        return Err(ConfigError::TooManyRegexTriggers {
                            count: regex_triggers.len() + 1,
                            maximum: crate::limits::MAX_REGEX_TRIGGERS,
                        });
                    }
                    regex_triggers.push((index, regex));
                }
            } else if let Some(name) = captures.first() {
                return Err(ConfigError::InvalidTemplate {
                    index,
                    source: TemplateError::UnknownCapture {
                        name: (*name).to_owned(),
                    },
                });
            }
            validated_form_fields.push(parsed_form_fields);
            if expansion.is_keyboard_matchable() {
                total_trigger_chars = total_trigger_chars.saturating_add(trigger_length);
                if total_trigger_chars > MAX_TOTAL_TRIGGER_CHARS {
                    return Err(ConfigError::TriggerDataTooLarge {
                        length: total_trigger_chars,
                        maximum: MAX_TOTAL_TRIGGER_CHARS,
                    });
                }
            }
        }

        // Sorting makes duplicate validation O(n log n) instead of comparing
        // every enabled expansion with every other expansion. Prefixes are
        // intentionally allowed; the matcher selects the longest suffix.
        //
        // This checks *effective* triggers (literal trigger, plus any
        // propagate_case-generated variants), not just the literal
        // `trigger` field: the matcher is built from effective triggers
        // (see `ExpansionEngine::new`), so two expansions with distinct
        // configured triggers can still collide once case variants are
        // generated -- and without this, that collision would silently
        // make one expansion unreachable instead of failing validation.
        let mut enabled: Vec<(usize, String)> = self
            .expansion
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.is_keyboard_matchable() && !entry.is_regex())
            .flat_map(|(index, entry)| {
                entry
                    .effective_triggers()
                    .into_iter()
                    .map(move |trigger| (index, trigger))
            })
            .collect();
        let effective_scalars = enabled
            .iter()
            .map(|(_, trigger)| trigger.chars().count())
            .sum::<usize>();
        if effective_scalars > MAX_EFFECTIVE_TRIGGER_SCALARS
            || enabled.len() > MAX_EFFECTIVE_TRIGGERS
        {
            return Err(ConfigError::EffectiveTriggerDataTooLarge {
                scalars: effective_scalars,
                maximum_scalars: MAX_EFFECTIVE_TRIGGER_SCALARS,
                triggers: enabled.len(),
                maximum_triggers: MAX_EFFECTIVE_TRIGGERS,
            });
        }
        enabled.sort_unstable_by(|left, right| {
            left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0))
        });
        for pair in enabled.windows(2) {
            let (first_index, first) = &pair[0];
            let (second_index, second) = &pair[1];
            if first == second {
                return Err(ConfigError::DuplicateTrigger {
                    trigger: first.clone(),
                    first: *first_index,
                    second: *second_index,
                });
            }
        }

        // The rolling buffer evicts its oldest character once it holds
        // max_buffer_chars, so a snippet with no spelling that fits can never
        // match. Each configured spelling (trigger or alias) can be typed in
        // its composed form, the shortest; generated case variants and
        // decomposed forms are alternatives, not requirements. Checked for
        // every enabled snippet, as duplicates are, so switching a group on
        // cannot make the library invalid.
        for (index, expansion) in self.expansion.iter().enumerate() {
            if !expansion.is_keyboard_matchable() || expansion.is_regex() {
                continue;
            }
            let shortest = std::iter::once(&expansion.trigger)
                .chain(&expansion.aliases)
                .map(|spelling| {
                    use unicode_normalization::UnicodeNormalization;
                    spelling.nfc().count()
                })
                .min()
                .unwrap_or(0);
            if shortest > self.settings.max_buffer_chars {
                return Err(ConfigError::TriggerLongerThanBuffer {
                    index,
                    length: shortest,
                    maximum: self.settings.max_buffer_chars,
                });
            }
        }

        // Triggers stay unique across groups, checked above over every
        // enabled snippet, so switching a group on can never make the
        // library invalid. Only the matcher leaves switched-off groups out.
        enabled.retain(|(index, _)| self.group_enabled(&self.expansion[*index].group));
        // The combined regex program must fit with every group switched on,
        // for the same reason. The set used is then built without the
        // switched-off ones (a subset, which fits too).
        let all_regex_count = regex_triggers.len();
        let all_regex_set = crate::regex_trigger::RegexTriggers::new(regex_triggers.clone())
            .map_err(|_| ConfigError::RegexTriggersTooLarge {
                count: all_regex_count,
            })?;
        regex_triggers.retain(|(index, _)| self.group_enabled(&self.expansion[*index].group));
        let regex_triggers = if regex_triggers.len() == all_regex_count {
            all_regex_set
        } else {
            crate::regex_trigger::RegexTriggers::new(regex_triggers).map_err(|_| {
                ConfigError::RegexTriggersTooLarge {
                    count: all_regex_count,
                }
            })?
        };

        // Validate organization policies
        if self.organization.max_replacement_size > 0
            && self.organization.max_replacement_size < 256
        {
            return Err(ConfigError::InvalidPolicyConfig(
                "max_replacement_size must be 0 (unlimited) or at least 256 bytes".to_string(),
            ));
        }

        // Validate that safe_mode doesn't ban all backends
        if self.organization.safe_mode
            && !self.organization.allowed_backends.is_empty()
            && self
                .organization
                .allowed_backends
                .iter()
                .all(|b| b == "none")
        {
            return Err(ConfigError::InvalidPolicyConfig(
                "safe_mode with allowed_backends=['none'] would prevent all expansions".to_string(),
            ));
        }

        let mut dependency_index = crate::clipboard_policy::TemplateDependencyIndex::new(&snippets);
        // Analyze roots in stable identity order. A generation-wide operation
        // budget must produce the same accept/reject result if a user merely
        // reorders snippets in the source file.
        let mut analysis_order = (0..self.expansion.len()).collect::<Vec<_>>();
        analysis_order.sort_unstable_by(|left, right| {
            self.expansion[*left].id.cmp(&self.expansion[*right].id)
        });
        let mut template_dependencies = vec![None; self.expansion.len()];
        for index in analysis_order {
            let expansion = &self.expansion[index];
            template_dependencies[index] =
                Some(dependency_index.analyze(&expansion.replacement, expansion.command.is_some()));
        }
        if dependency_index.budget_exhausted() {
            return Err(ConfigError::TemplateAnalysisLimit);
        }
        let template_dependencies = template_dependencies
            .into_iter()
            .map(|metadata| metadata.expect("every expansion is analyzed once"))
            .collect();

        Ok(ValidatedMetadata {
            effective_triggers: enabled,
            app_filters,
            form_fields: validated_form_fields,
            template_variables,
            compiled_templates,
            snippets,
            template_dependencies,
            undo_chord,
            hotkeys: parsed_hotkeys,
            regex_triggers,
        })
    }

    /// Apply an active administrator-owned policy and validate the resulting
    /// configuration. User-embedded policy remains available when no external
    /// policy is active; an active external policy is authoritative.
    pub fn apply_administrator_policy(
        &mut self,
        policy: &OrganizationPolicy,
    ) -> Result<(), ConfigError> {
        if policy.governs_expansion() {
            // Validate the administrator input before projecting audit-only
            // values away. Invalid policy files must remain fatal even when
            // safe_mode is disabled.
            let mut candidate = self.clone();
            candidate.organization = policy.clone();
            candidate.validate()?;
            self.organization = policy.effective_enforcement_policy();
        } else {
            // A policy that only carries the control-socket fields must not
            // discard the user's own embedded policy. The stricter setting of
            // the two wins for each control-socket field.
            self.organization.require_verified_insert_target |=
                policy.require_verified_insert_target;
            self.organization.disable_control_socket_mutations |=
                policy.disable_control_socket_mutations;
        }
        self.validate()
    }
}

/// Weak identities in the global input-capture scopes obey the same
/// organization control as weak per-expansion app filters. In particular,
/// enabling safe mode must not let a process-name or glob allowlist silently
/// authorize raw keyboard capture.
fn weak_scope_filter_allowed(
    filter: &crate::AppFilter,
    organization: &crate::OrganizationPolicy,
) -> bool {
    !organization.safe_mode || organization.allow_weak_app_filters || !filter.is_weak()
}

fn form_action_parameter_name(key: &str) -> Option<&str> {
    let (kind, name) = key.split_once(':')?;
    matches!(kind, "field" | "date" | "choice").then_some(name)
}

/// `output_file` is where `wayexpand new` writes a snippet: a relative path
/// that stays below the current directory. It is not a template.
fn validate_output_file(output_file: &str, command_backed: bool) -> Result<(), &'static str> {
    if command_backed {
        return Err("command-backed snippets cannot be written to a file");
    }
    relative_output_path(output_file).map(|_| ())
}

/// `path` as a safe relative output path: literal (never a template), below
/// the current directory, without `..`, and with any `.` components
/// removed (`./site.yml` becomes `site.yml`). The one rule for configured
/// `output_file` values and for the files `wayexpand new --validate`
/// stages.
pub fn relative_output_path(output_file: &str) -> Result<std::path::PathBuf, &'static str> {
    use std::path::{Component, Path};
    if output_file.is_empty() || output_file.len() > MAX_OUTPUT_FILE_BYTES {
        return Err("it must be 1 to 255 bytes");
    }
    if output_file.chars().any(char::is_control) {
        return Err("it contains a control character");
    }
    if output_file.ends_with('/') {
        return Err("it names a directory");
    }
    let path = Path::new(output_file);
    if !path
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
        || path.file_name().is_none()
    {
        return Err("it must be a relative path without '..'");
    }
    Ok(path
        .components()
        .filter(|component| matches!(component, Component::Normal(_)))
        .collect())
}

/// Bytes in an `output_file` path.
const MAX_OUTPUT_FILE_BYTES: usize = 255;

/// A group name: at most `MAX_GROUP_CHARS` characters without control
/// characters, and with no surrounding whitespace. Only a snippet's own
/// `group` may be empty (no group).
fn valid_group_name(name: &str, allow_empty: bool) -> bool {
    if name.is_empty() {
        return allow_empty;
    }
    name.chars().count() <= crate::limits::MAX_GROUP_CHARS
        && !name.chars().any(char::is_control)
        && name.trim() == name
}

/// A formatted snippet is delivered as a fixed pair of representations, so
/// both must be static: nothing may change `replacement` (the plain-text
/// fallback) without changing `html` the same way.
fn validate_html_snippet(expansion: &ExpansionConfig, html: &str) -> Result<(), &'static str> {
    if html.trim().is_empty() {
        return Err("it is empty");
    }
    if html.len() > MAX_REPLACEMENT_BYTES {
        return Err("it is larger than a replacement may be");
    }
    if html.contains('\0') {
        return Err("it contains a NUL character");
    }
    if html.contains("{{") || expansion.replacement.contains("{{") {
        return Err("formatted snippets cannot use templates in html or replacement");
    }
    if expansion.command.is_some() {
        return Err("formatted snippets cannot run commands");
    }
    if expansion.propagate_case {
        return Err("formatted snippets do not support propagate_case");
    }
    if expansion.is_regex() {
        return Err("regex triggers cannot have html");
    }
    Ok(())
}

/// A fixed description of why a chord did not parse. It never repeats the
/// configured text, so it is safe in summaries; the `+` key keeps its hint
/// (WX-1229-07).
fn chord_error_reason(error: &crate::keys::KeyChordError) -> &'static str {
    match error {
        crate::keys::KeyChordError::LiteralPlus => "write the + key as plus, for example Ctrl+plus",
        _ => "chord is empty, ambiguous, or contains an unknown modifier",
    }
}
