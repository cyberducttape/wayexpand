//! Grapheme-cluster editing shared by the engine's hosts, so what a host
//! shows (a held preedit, for example) shrinks exactly as the engine's
//! buffer does on Backspace: one extended grapheme cluster at a time.

use unicode_segmentation::UnicodeSegmentation;
use zeroize::Zeroize;

/// Remove the final extended grapheme cluster of `text`, as Backspace does
/// in the engine. The removed bytes are wiped, not left in spare capacity.
/// Returns whether anything was removed.
pub fn remove_last_grapheme(text: &mut String) -> bool {
    let Some((start, _)) = text.grapheme_indices(true).next_back() else {
        return false;
    };
    let kept = text[..start].to_owned();
    let mut removed = std::mem::replace(text, kept);
    removed.zeroize();
    true
}

#[cfg(test)]
mod tests {
    use super::remove_last_grapheme;

    #[test]
    fn removes_one_whole_cluster_at_a_time() {
        let cases: &[(&str, &str)] = &[
            ("", ""),
            ("ab", "a"),
            // Decomposed umlaut and French accent.
            ("u\u{308}", ""),
            (":cafe\u{301}", ":caf"),
            // Skin-tone modifier and zero-width-joiner sequence.
            ("x\u{1f44d}\u{1f3fd}", "x"),
            ("x\u{1f469}\u{200d}\u{1f4bb}", "x"),
            // Two flags: only the last pair goes.
            ("\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}", "\u{1f1e9}\u{1f1ea}"),
            // Devanagari consonant with vowel sign.
            ("a\u{915}\u{93f}", "a"),
            ("\r\n", ""),
        ];
        for (before, after) in cases {
            let mut text = (*before).to_owned();
            assert_eq!(remove_last_grapheme(&mut text), !before.is_empty());
            assert_eq!(text, *after, "from {before:?}");
        }
    }
}
