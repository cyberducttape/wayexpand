//! Whether the daemon's current output route can type each snippet, shown as
//! a badge in the snippet list and a note under the editor preview. Both use
//! core's `route_limit`, the check the daemon makes before typing, so the GUI
//! never promises more than the route will do.

use crate::theme::RouteBadge;
use crate::GuiApp;
use wayexpand_core::{route_limit, ExpansionEngine, InjectorCapabilities, RouteFit, RouteLimit};

impl GuiApp {
    /// One verdict per saved snippet for the route the daemon reports now, or
    /// `None` while that route is unknown. Recomputed only when the saved
    /// configuration or the route changes.
    pub(crate) fn route_fits(&mut self) -> Option<&[RouteFit]> {
        let capabilities = self.route_output_capabilities()?;
        let stale = !matches!(
            &self.route_fit_cache,
            Some((revision, cached, _)) if *revision == self.config_revision && *cached == capabilities
        );
        if stale {
            let engine = ExpansionEngine::new(self.config.clone()).ok()?;
            let fits = (0..self.config.expansion.len())
                .map(|index| engine.route_fit(index, &capabilities))
                .collect();
            self.route_fit_cache = Some((self.config_revision.clone(), capabilities, fits));
        }
        self.route_fit_cache
            .as_ref()
            .map(|(_, _, fits)| fits.as_slice())
    }

    /// The output capabilities snippets are judged against. The daemon
    /// reports its route for the window focused right now, so a scoped
    /// companion (terminals and `raw_capture_apps` only) would report the
    /// keystroke limit whenever any other app, such as this GUI, has focus.
    /// With terminal paste on, that companion pastes in every app it serves,
    /// so judge snippets by paste instead.
    pub(crate) fn route_output_capabilities(&self) -> Option<InjectorCapabilities> {
        if self.control_only_service() {
            return None;
        }
        let output = self.daemon_capabilities.as_ref()?.output_capabilities()?;
        Some(scoped_paste_capabilities(
            output,
            self.scoped_libei_companion(),
            self.config.settings.terminal_paste,
        ))
    }

    /// Whether the running service only types quick insert and hotkey output
    /// (`source=stdin`, the control service beside the IBus engine). Its
    /// output route never types automatic expansions, so its limits, such as
    /// the keystroke character cap, say nothing about whether a snippet fits.
    pub(crate) fn control_only_service(&self) -> bool {
        crate::runtime::status_field(&self.daemon_status, "source").as_deref() == Some("stdin")
    }

    /// Whether the daemon is the app-scoped libei companion and terminal
    /// paste is on, so it pastes in every app it serves.
    pub(crate) fn scoped_paste_route(&self) -> bool {
        self.scoped_libei_companion()
            && self.config.settings.terminal_paste != wayexpand_core::TerminalPaste::Off
    }

    fn scoped_libei_companion(&self) -> bool {
        self.daemon_capabilities
            .as_ref()
            .is_some_and(|capabilities| {
                capabilities.injection_mode == Some("libei keysym fallback")
            })
            && crate::runtime::status_field(&self.daemon_status, "terminal_apps_only").as_deref()
                == Some("true")
    }

    pub(crate) fn route_badge(&self, fit: RouteFit) -> Option<RouteBadge<'static>> {
        let (label, warning) = match fit {
            RouteFit::Types | RouteFit::CheckedWhenUsed => return None,
            RouteFit::DependsOnLayout => (self.strings.route_badge_layout(), false),
            RouteFit::Refused(RouteLimit::TooLong { .. }) => {
                (self.strings.route_badge_too_long(), true)
            }
            RouteFit::Refused(RouteLimit::Unicode { .. }) => {
                (self.strings.route_badge_cannot_type(), true)
            }
            RouteFit::Refused(RouteLimit::CursorMove) => (self.strings.route_badge_cursor(), true),
        };
        Some(RouteBadge { label, warning })
    }

    pub(crate) fn route_fit_hint(&self, fit: RouteFit) -> Option<String> {
        match fit {
            RouteFit::Types | RouteFit::CheckedWhenUsed => None,
            RouteFit::DependsOnLayout => Some(self.strings.route_fit_layout_hint().to_owned()),
            RouteFit::Refused(RouteLimit::TooLong { chars, max }) => {
                Some(self.strings.route_fit_too_long_hint(chars, max))
            }
            RouteFit::Refused(RouteLimit::Unicode { position, .. }) => {
                Some(self.strings.route_fit_cannot_type_hint(position))
            }
            RouteFit::Refused(RouteLimit::CursorMove) => {
                Some(self.strings.route_fit_cursor_hint().to_owned())
            }
        }
    }
}

/// Paste capabilities for a scoped libei companion with terminal paste on,
/// matching what the daemon's paste wrapper advertises while it is active.
fn scoped_paste_capabilities(
    mut output: InjectorCapabilities,
    scoped_libei: bool,
    terminal_paste: wayexpand_core::TerminalPaste,
) -> InjectorCapabilities {
    if scoped_libei && terminal_paste != wayexpand_core::TerminalPaste::Off {
        output.max_text_chars = 0;
        output.full_unicode = true;
        output.layout_checked_text = false;
        output.clipboard_assisted_replace = true;
    }
    output
}

/// The verdict for text already rendered by the editor preview, using the
/// same rule as [`ExpansionEngine::route_fit`].
pub(crate) fn rendered_route_fit(
    capabilities: &InjectorCapabilities,
    rendered: &str,
    reinsert_after: Option<char>,
    cursor_offset: Option<usize>,
) -> RouteFit {
    match route_limit(capabilities, rendered, reinsert_after, cursor_offset) {
        Some(limit) => RouteFit::Refused(limit),
        None if !capabilities.full_unicode
            && capabilities.layout_checked_text
            && !rendered.is_ascii() =>
        {
            RouteFit::DependsOnLayout
        }
        None => RouteFit::Types,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keysym(layout_checked_text: bool) -> InjectorCapabilities {
        InjectorCapabilities {
            max_text_chars: 8,
            layout_checked_text,
            ..InjectorCapabilities::default()
        }
    }

    #[test]
    fn scoped_paste_companion_is_not_judged_by_the_keystroke_limit() {
        use wayexpand_core::TerminalPaste;
        let typed = keysym(true);
        let pasted = scoped_paste_capabilities(typed, true, TerminalPaste::Multiline);
        assert_eq!(
            rendered_route_fit(&pasted, "Best regards, Ada Lovelace", None, None),
            RouteFit::Types
        );
        assert_eq!(
            rendered_route_fit(&pasted, "Grüße", None, None),
            RouteFit::Types
        );
        // Paste off, or a companion serving every app, keeps the limit.
        for (scoped, mode) in [(true, TerminalPaste::Off), (false, TerminalPaste::Always)] {
            let unchanged = scoped_paste_capabilities(typed, scoped, mode);
            assert!(matches!(
                rendered_route_fit(&unchanged, "Best regards, Ada", None, None),
                RouteFit::Refused(RouteLimit::TooLong { chars: 17, max: 8 })
            ));
        }
    }

    #[test]
    fn rendered_text_gets_the_daemons_verdict() {
        assert_eq!(
            rendered_route_fit(&keysym(false), "Thanks", None, None),
            RouteFit::Types
        );
        assert_eq!(
            rendered_route_fit(&keysym(true), "Grüße", None, None),
            RouteFit::DependsOnLayout
        );
        assert!(matches!(
            rendered_route_fit(&keysym(false), "Grüße", None, None),
            RouteFit::Refused(RouteLimit::Unicode { position: 3, .. })
        ));
        assert!(matches!(
            rendered_route_fit(&keysym(true), "Best regards, Ada", None, None),
            RouteFit::Refused(RouteLimit::TooLong { chars: 17, max: 8 })
        ));
        let full = InjectorCapabilities {
            full_unicode: true,
            ..InjectorCapabilities::default()
        };
        assert_eq!(
            rendered_route_fit(&full, "東京 café", None, None),
            RouteFit::Types
        );
    }
}
