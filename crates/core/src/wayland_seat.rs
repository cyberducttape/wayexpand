//! Seat selection shared by Wayland capture and injection backends.

use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaylandSeatCandidate<'a> {
    /// `wl_seat.name`, absent on old protocol versions or before the event
    /// has arrived.
    pub name: Option<&'a str>,
    /// Whether the compositor currently advertises keyboard capability.
    pub has_keyboard: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum WaylandSeatSelectionError {
    #[error("the compositor did not advertise a Wayland seat")]
    NoSeats,
    #[error("the configured Wayland seat is unavailable")]
    PreferredSeatUnavailable,
    #[error("multiple Wayland seats are eligible; configure WAYEXPAND_SEAT")]
    Ambiguous,
    #[error("the selected Wayland seat has no stable name for cross-backend pairing")]
    MissingName,
}

/// Choose one seat consistently for paired Wayland input and output backends.
/// A named preference always wins. With one compositor seat, select it
/// automatically. With several seats, select the Linux default `seat0` only
/// when it advertises a keyboard; otherwise require an explicit mapping so
/// capture cannot silently observe one seat while output targets another.
pub fn select_wayland_seat(
    candidates: &[WaylandSeatCandidate<'_>],
    preferred_name: Option<&str>,
) -> Result<usize, WaylandSeatSelectionError> {
    if candidates.is_empty() {
        return Err(WaylandSeatSelectionError::NoSeats);
    }

    if let Some(preferred_name) = preferred_name.filter(|name| !name.trim().is_empty()) {
        let mut matches = candidates
            .iter()
            .enumerate()
            .filter(|(_, candidate)| candidate.name == Some(preferred_name));
        let (index, _) = matches
            .next()
            .ok_or(WaylandSeatSelectionError::PreferredSeatUnavailable)?;
        if matches.next().is_some() {
            return Err(WaylandSeatSelectionError::Ambiguous);
        }
        return Ok(index);
    }

    if candidates.len() == 1 {
        return Ok(0);
    }

    let mut default_seats = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.name == Some("seat0") && candidate.has_keyboard);
    let (index, _) = default_seats
        .next()
        .ok_or(WaylandSeatSelectionError::Ambiguous)?;
    if default_seats.next().is_some() {
        return Err(WaylandSeatSelectionError::Ambiguous);
    }
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_seat_wins_even_when_advertised_second() {
        let seats = [
            WaylandSeatCandidate {
                name: Some("seat0"),
                has_keyboard: true,
            },
            WaylandSeatCandidate {
                name: Some("desk-seat"),
                has_keyboard: true,
            },
        ];
        assert_eq!(select_wayland_seat(&seats, Some("desk-seat")), Ok(1));
    }

    #[test]
    fn automatic_multi_seat_selection_uses_only_keyboard_capable_seat0() {
        let seats = [
            WaylandSeatCandidate {
                name: Some("seat0"),
                has_keyboard: true,
            },
            WaylandSeatCandidate {
                name: Some("seat1"),
                has_keyboard: true,
            },
        ];
        assert_eq!(select_wayland_seat(&seats, None), Ok(0));
    }

    #[test]
    fn non_default_unique_keyboard_seat_requires_explicit_mapping() {
        let seats = [
            WaylandSeatCandidate {
                name: Some("seat0"),
                has_keyboard: false,
            },
            WaylandSeatCandidate {
                name: Some("seat1"),
                has_keyboard: true,
            },
        ];
        assert_eq!(
            select_wayland_seat(&seats, None),
            Err(WaylandSeatSelectionError::Ambiguous)
        );
    }

    #[test]
    fn ambiguous_or_unavailable_seats_fail_closed() {
        let seats = [
            WaylandSeatCandidate {
                name: Some("seat0"),
                has_keyboard: true,
            },
            WaylandSeatCandidate {
                name: Some("seat1"),
                has_keyboard: true,
            },
        ];
        assert_eq!(select_wayland_seat(&seats, None), Ok(0));
        assert_eq!(
            select_wayland_seat(&seats, Some("seat2")),
            Err(WaylandSeatSelectionError::PreferredSeatUnavailable)
        );
        assert_eq!(
            select_wayland_seat(&[], None),
            Err(WaylandSeatSelectionError::NoSeats)
        );
    }
}
