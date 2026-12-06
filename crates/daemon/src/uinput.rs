//! Explicit, layout-aware Linux uinput output. This is output only; it does
//! not capture keys and therefore must be paired with an explicitly selected
//! input source (normally evdev on GNOME).

use std::{collections::HashMap, time::Duration};

use evdev::{uinput::VirtualDevice, AttributeSet, InputEvent, KeyCode};
use wayexpand_backend_evdev::KeyboardLayoutProvider;
use wayexpand_core::{InjectorCapabilities, InjectorError, OutputCheckpoint, TextInjector};
use xkbcommon_rs::{
    xkb_keymap::RuleNames, xkb_state::KeyDirection, Context, Keymap, KeymapFormat, State,
};

const NAME: &str = "uinput";
const MAX_TEXT_CHARS: usize = 512;
const XKB_OFFSET: u32 = 8;
const SHIFT: u32 = KeyCode::KEY_LEFTSHIFT.0 as u32;
const LEVEL3: u32 = KeyCode::KEY_RIGHTALT.0 as u32;
const LEFT: u32 = KeyCode::KEY_LEFT.0 as u32;
const BACKSPACE: u32 = KeyCode::KEY_BACKSPACE.0 as u32;

#[derive(Clone, Copy)]
struct Stroke {
    key: u32,
    modifiers: u8,
}

pub(crate) struct UinputInjector {
    device: VirtualDevice,
    layout: Box<dyn KeyboardLayoutProvider>,
    generation: Option<u64>,
    chars: HashMap<char, Stroke>,
    checkpoint: Option<OutputCheckpoint>,
    progress: usize,
}

impl UinputInjector {
    pub(crate) fn connect(layout: Box<dyn KeyboardLayoutProvider>) -> Result<Self, InjectorError> {
        let mut keys = AttributeSet::<KeyCode>::new();
        for code in 1..=0x2ff {
            keys.insert(KeyCode(code));
        }
        let device = VirtualDevice::builder()
            .map_err(|e| error(format!("opening /dev/uinput: {e}")))?
            .name("WayExpand virtual keyboard")
            .with_keys(&keys)
            .and_then(|builder| builder.build())
            .map_err(|e| error(format!("creating uinput keyboard: {e}")))?;
        let mut injector = Self {
            device,
            layout,
            generation: None,
            chars: HashMap::new(),
            checkpoint: None,
            progress: 0,
        };
        // Do not report the route connected until it has a real active
        // layout snapshot. This keeps route readiness aligned with the map
        // used for the first output transaction.
        injector.ensure_layout()?;
        Ok(injector)
    }

    fn ensure_layout(&mut self) -> Result<(), InjectorError> {
        let snapshot = self
            .layout
            .snapshot()
            .ok_or_else(|| error("active keyboard layout is unavailable"))?;
        if self.generation == Some(snapshot.generation) {
            return Ok(());
        }
        let keymap = if let Some(compiled) = snapshot.keymap.as_deref() {
            Keymap::new_from_string(
                Context::new(0).map_err(|e| error(e.to_string()))?,
                compiled,
                KeymapFormat::TextV1,
                0,
            )
        } else {
            let (Some(layout), Some(model), Some(variant)) =
                (snapshot.layout, snapshot.model, snapshot.variant)
            else {
                return Err(error("compositor did not provide a complete XKB layout"));
            };
            Keymap::new_from_names(
                Context::new(0).map_err(|e| error(e.to_string()))?,
                Some(RuleNames {
                    rules: snapshot.rules,
                    model: Some(model),
                    layout: Some(layout),
                    variant: Some(variant),
                    options: snapshot.options,
                }),
                0,
            )
        }
        .map_err(|_| error("could not compile the current XKB keymap"))?;
        if snapshot.group as usize >= keymap.num_layouts() {
            return Err(error("active XKB group is out of range"));
        }
        let mut map = HashMap::new();
        for mask in [0u8, 1, 2, 3] {
            let mut state = State::new(keymap.clone());
            state.update_mask(0, 0, 0, 0, 0, snapshot.group as usize);
            if mask & 1 != 0 {
                state.update_key(SHIFT + XKB_OFFSET, KeyDirection::Down);
            }
            if mask & 2 != 0 {
                state.update_key(LEVEL3 + XKB_OFFSET, KeyDirection::Down);
            }
            for &xkb_code in keymap.iter_keycodes() {
                let Some(key) = xkb_code.checked_sub(XKB_OFFSET) else {
                    continue;
                };
                if key == SHIFT || key == LEVEL3 || key == LEFT || key == BACKSPACE {
                    continue;
                }
                for sym in state.key_get_syms(xkb_code) {
                    if let Some(ch) = sym.key_char() {
                        map.entry(ch).or_insert(Stroke {
                            key,
                            modifiers: mask,
                        });
                    }
                }
            }
        }
        self.chars = map;
        self.generation = Some(snapshot.generation);
        Ok(())
    }

    fn key(&mut self, key: u32, value: i32) -> Result<(), InjectorError> {
        self.device
            .emit(&[InputEvent::new(evdev::EventType::KEY.0, key as u16, value)])
            .map_err(|e| error(format!("uinput key delivery failed: {e}")))
    }

    fn tap(&mut self, stroke: Stroke) -> Result<(), InjectorError> {
        let mut held = Vec::new();
        let mut first_error = None;
        for (bit, code) in [(1, SHIFT), (2, LEVEL3)] {
            if stroke.modifiers & bit != 0 {
                held.push(code);
                if let Err(error) = self.key(code, 1) {
                    first_error = Some(error);
                    break;
                }
            }
        }
        let result = if first_error.is_none() {
            self.key(stroke.key, 1)
                .and_then(|_| self.key(stroke.key, 0))
        } else {
            Err(first_error.take().expect("error was set"))
        };
        if result.is_err() {
            // A failed write may have reached the kernel despite a missing
            // acknowledgement. Best-effort release avoids a stuck key.
            let _ = self.key(stroke.key, 0);
        }
        for code in held.into_iter().rev() {
            let release = self.key(code, 0);
            if first_error.is_none() {
                if let Err(error) = release {
                    first_error = Some(error);
                }
            }
        }
        if let Err(error) = result {
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        std::thread::sleep(Duration::from_micros(800));
        self.progress = self.progress.saturating_add(1);
        if let Some(checkpoint) = &self.checkpoint {
            checkpoint.record_insertion(1);
        }
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<(), InjectorError> {
        self.ensure_layout()?;
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(error("text exceeds the uinput output limit"));
        }
        let transaction_layout = self.generation;
        for ch in text.chars() {
            let current_generation = self.layout.snapshot().map(|snapshot| snapshot.generation);
            if current_generation != transaction_layout {
                return Err(error(
                    "keyboard layout changed during output; remaining text was stopped",
                ));
            }
            if let Some(checkpoint) = &self.checkpoint {
                checkpoint
                    .check()
                    .map_err(|message| error(format!("output interrupted: {message}")))?;
            }
            if ch.is_control() {
                return Err(error(
                    "control characters are not supported by uinput typing",
                ));
            }
            let stroke =
                self.chars.get(&ch).copied().ok_or_else(|| {
                    error(format!("current layout cannot type U+{:04X}", ch as u32))
                })?;
            self.tap(stroke)?;
        }
        Ok(())
    }
}

fn error(message: impl Into<String>) -> InjectorError {
    InjectorError {
        backend: NAME,
        message: message.into(),
        retryable: false,
    }
}

impl TextInjector for UinputInjector {
    fn name(&self) -> &'static str {
        NAME
    }
    fn capabilities(&self) -> InjectorCapabilities {
        InjectorCapabilities {
            insertion_mode: "layout-aware-uinput-key-events",
            max_text_chars: MAX_TEXT_CHARS,
            expected_throughput_chars_per_sec: Some(800),
            layout_checked_text: true,
            ..Default::default()
        }
    }
    fn uses_paced_synthetic_output(&self) -> bool {
        true
    }
    fn replace_error_may_have_applied(&self) -> bool {
        true
    }
    fn preflight_text(&mut self, text: &str) -> Result<(), InjectorError> {
        self.ensure_layout()?;
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(error("text exceeds the uinput output limit"));
        }
        if text
            .chars()
            .any(|ch| ch.is_control() || !self.chars.contains_key(&ch))
        {
            return Err(error(
                "text contains a character unavailable on the active layout",
            ));
        }
        Ok(())
    }
    fn set_output_checkpoint(&mut self, checkpoint: OutputCheckpoint) {
        self.checkpoint = Some(checkpoint);
    }
    fn reset_output_progress(&mut self) {
        self.progress = 0;
    }
    fn output_progress(&self) -> wayexpand_core::OutputProgress {
        self.checkpoint.as_ref().map_or_else(
            wayexpand_core::OutputProgress::default,
            OutputCheckpoint::progress,
        )
    }
    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        let count = unicode_segmentation::UnicodeSegmentation::graphemes(trigger, true).count();
        for _ in 0..count {
            if let Some(checkpoint) = &self.checkpoint {
                checkpoint
                    .check()
                    .map_err(|message| error(format!("output interrupted: {message}")))?;
            }
            self.key(BACKSPACE, 1)?;
            self.key(BACKSPACE, 0)?;
            self.progress += 1;
            if let Some(c) = &self.checkpoint {
                c.record_erasure(1);
            }
        }
        Ok(())
    }
    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        self.type_text(text)
    }
    fn move_cursor_left(&mut self, count: usize) -> Result<(), InjectorError> {
        for _ in 0..count {
            self.key(LEFT, 1)?;
            self.key(LEFT, 0)?;
        }
        Ok(())
    }
}
