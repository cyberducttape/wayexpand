//! Delivery-independent validation for text submitted to output backends.

use crate::limits::MAX_REPLACEMENT_BYTES;
use thiserror::Error;

/// A text safety failure that must be rejected before choosing a delivery
/// mechanism. Keyboard layout representability is checked separately by each
/// backend after this shared validation succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum OutputTextError {
    #[error("replacement is {length} bytes; maximum is {maximum}")]
    TooLarge { length: usize, maximum: usize },
    #[error("replacement contains disallowed control character U+{0:04X}")]
    ControlCharacter(u32),
}

/// Validate the byte bound and control-character contract shared by every
/// output path. Newlines, carriage returns, and tabs remain valid text; an
/// output route may still refuse to synthesize them as key events.
pub fn validate_output_text(text: &str) -> Result<(), OutputTextError> {
    if text.len() > MAX_REPLACEMENT_BYTES {
        return Err(OutputTextError::TooLarge {
            length: text.len(),
            maximum: MAX_REPLACEMENT_BYTES,
        });
    }
    if let Some(character) = text
        .chars()
        .find(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(OutputTextError::ControlCharacter(character as u32));
    }
    Ok(())
}
