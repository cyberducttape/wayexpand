//! Small, allocation-free scoring primitives shared by the Quick Picker and
//! its Criterion benchmarks.

/// Rank an already-normalized query against lowercase trigger and description
/// fields. Trigger matches beat description matches; substring matches beat
/// fuzzy subsequences. `None` means the entry does not match.
pub(crate) fn score_normalized(query: &str, trigger: &str, description: &str) -> Option<i64> {
    if let Some(position) = find_char_position(trigger, query) {
        return Some(3_000 - position as i64 + i64::from(trigger == query) * 1_000);
    }
    if let Some(position) = find_char_position(description, query) {
        return Some(2_000 - position as i64);
    }
    let mut gaps = 0_i64;
    let mut last = None;
    let mut characters = trigger
        .chars()
        .chain(std::iter::once(' '))
        .chain(description.chars());
    let mut character_index = 0usize;
    for wanted in query.chars().filter(|character| !character.is_whitespace()) {
        let mut found = None;
        for character in characters.by_ref() {
            let index = character_index;
            character_index += 1;
            if character == wanted {
                found = Some(index);
                break;
            }
        }
        let index = found?;
        if let Some(previous) = last {
            gaps += (index - previous - 1) as i64;
        }
        last = Some(index);
    }
    Some(1_000 - gaps.min(999))
}

fn find_char_position(text: &str, query: &str) -> Option<usize> {
    text.find(query)
        .map(|byte_position| text[..byte_position].chars().count())
}
