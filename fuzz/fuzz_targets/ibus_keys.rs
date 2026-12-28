//! Arbitrary IBus key events, content types, and surrounding-text reports.
//! A simulated client applies the engine's actions; the engine must never ask
//! it to delete more text than exists before the cursor.
#![no_main]

use libfuzzer_sys::fuzz_target;
use wayexpand_backend_ibus::{IbusAction, IbusEngineAdapter, IBUS_CAP_SURROUNDING_TEXT};
use wayexpand_core::{Config, ExpansionEngine};

// The adapter admits a replacement only in tracked-focus mode (the
// default refuses it before matching output). Without this setting no
// input ever expanded, so the deletion invariant below was never tested.
const CONFIG: &str = r#"
[settings]
compatibility_mode = "tracked-focus"
[[expansion]]
trigger = ":sig"
replacement = "signature"

[[expansion]]
trigger = "btw"
replacement = "by the way"
match_mode = "word-boundary"

[[expansion]]
trigger = ";αβ"
replacement = "alpha beta"
"#;

/// One key through a simulated client, as a real IBus client behaves: it
/// reports the document as surrounding text, inserts a printable key the
/// engine did not handle (without that a trigger starting with an unhandled
/// key such as `:` never appears before the cursor, so nothing expands),
/// applies the engine's actions, and acknowledges handled output. Returns
/// whether the engine deleted text.
fn client_key(
    adapter: &mut IbusEngineAdapter,
    document: &mut Vec<char>,
    keyval: u32,
    state: u32,
) -> bool {
    let text: String = document.iter().collect();
    let cursor = document.len() as u32;
    adapter.set_surrounding_text(&text, cursor, cursor);
    let result = adapter.process_key_event(keyval, 0, state);
    if !result.handled && state == 0 {
        // Latin-1 keysyms are their code points; Unicode ones 0x0100_0000 + U.
        let code = match keyval {
            0..=0xff => Some(keyval),
            0x0100_0000.. => Some(keyval - 0x0100_0000),
            _ => None,
        };
        if let Some(character) = code.and_then(char::from_u32).filter(|c| !c.is_control()) {
            document.push(character);
        }
    }
    let mut deleted = false;
    for action in &result.actions {
        match action {
            IbusAction::DeleteSurroundingText { nchars } => {
                let count = *nchars as usize;
                assert!(count <= document.len(), "deleted {count} of {} chars", document.len());
                document.truncate(document.len() - count);
                deleted = true;
            }
            IbusAction::CommitText(text) => document.extend(text.chars()),
            // Preedit is shown, not part of the document.
            IbusAction::UpdatePreedit(_) => {}
        }
    }
    if result.handled {
        adapter.output_succeeded();
    }
    deleted
}

/// The deletion invariant is only tested if inputs can expand. Typing a
/// trigger through the simulated client must reach a replacement, or the
/// target silently fuzzes nothing (as it did before compatibility_mode was
/// set and before the client inserted the keys it was left to handle).
fn assert_expansion_reachable(adapter: &mut IbusEngineAdapter) {
    let mut document = Vec::new();
    let mut deleted = false;
    for character in ":sig".chars() {
        deleted |= client_key(adapter, &mut document, character as u32, 0);
    }
    assert!(deleted, "typing :sig never expanded; the fuzz target cannot reach a replacement");
    assert_eq!(document.iter().collect::<String>(), "signature");
}

// One adapter for all runs: building one starts command worker threads, and
// tearing them down per input made this target roughly 500 times slower.
// Each run starts from a reset, refocused field.
static ADAPTER: std::sync::OnceLock<std::sync::Mutex<IbusEngineAdapter>> =
    std::sync::OnceLock::new();

fuzz_target!(|data: &[u8]| {
    let mut adapter = ADAPTER
        .get_or_init(|| {
            let mut adapter = IbusEngineAdapter::new(
                ExpansionEngine::new(Config::parse(CONFIG).unwrap()).unwrap(),
            );
            adapter.focus_in();
            adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
            adapter.set_content_type(0, 0);
            assert_expansion_reachable(&mut adapter);
            std::sync::Mutex::new(adapter)
        })
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    adapter.focus_out();
    adapter.reset();
    adapter.focus_in();
    adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
    adapter.set_content_type(0, 0);
    let mut document: Vec<char> = Vec::new();
    for chunk in data.chunks(9) {
        if chunk.len() < 9 {
            break;
        }
        let keyval = u32::from_le_bytes([chunk[1], chunk[2], chunk[3], chunk[4]]);
        let state = u32::from_le_bytes([chunk[5], chunk[6], chunk[7], chunk[8]]);
        match chunk[0] % 8 {
            0 => adapter.set_content_type(keyval % 16, state),
            1 => adapter.focus_in(),
            2 => adapter.reset(),
            3 => {
                // A stale or wrong report: the engine must not trust it.
                let text: String = document.iter().rev().take(usize::from(chunk[1] % 8)).collect();
                adapter.set_surrounding_text(&text, keyval % 16, state % 16);
            }
            _ => {
                // Bias towards printable keys so triggers actually occur.
                let keyval = if chunk[0] % 2 == 0 {
                    u32::from(b":sigbtw ;"[usize::from(chunk[1]) % 9])
                } else {
                    keyval
                };
                let state = if chunk[0] % 4 == 0 { 0 } else { state };
                client_key(&mut adapter, &mut document, keyval, state);
            }
        }
    }
});
