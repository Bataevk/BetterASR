//! Typing into whatever text field has focus, and editing what was typed while the recognizer refines it.

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation, CGKeyCode};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use std::time::Duration;

/// UTF-16 units per key event: apps accept up to 20 in one event.
const CHUNK: usize = 20;
/// Pause between events so slow apps keep up.
const GAP: Duration = Duration::from_millis(3);
/// `kVK_Delete`: Backspace.
const KEY_BACKSPACE: CGKeyCode = 51;
/// Backspaces sent between pauses.
const ERASE_BURST: usize = 8;

/// The text this app has typed into the field during one dictation.
#[derive(Debug, Default)]
pub(crate) struct Typed {
    text: String,
}

impl Typed {
    /// Makes the typed text read `target`: erases back to where the two agree and types the rest.
    pub(crate) fn show(&mut self, target: &str) {
        if target == self.text {
            return;
        }
        let (erase, insert) = edit(&self.text, target);
        let Ok(src) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
            crate::log("typing.error cannot create an event source");
            return;
        };
        backspace(&src, erase);
        type_text_with(&src, insert);
        target.clone_into(&mut self.text);
    }
}

/// What to change to turn `old` into `new` at the end of the text: characters to erase, then text to type.
pub(crate) fn edit<'a>(old: &str, new: &'a str) -> (usize, &'a str) {
    let common: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    (old[common..].chars().count(), &new[common..])
}

fn post_key(src: &CGEventSource, key: CGKeyCode, text: Option<&[u16]>) {
    for down in [true, false] {
        if let Ok(e) = CGEvent::new_keyboard_event(src.clone(), key, down) {
            e.set_flags(CGEventFlags::CGEventFlagNull); // no modifier still held may turn it into a shortcut
            if let Some(t) = text {
                e.set_string_from_utf16_unchecked(t);
            }
            e.post(CGEventTapLocation::HID);
        }
    }
}

fn backspace(src: &CGEventSource, n: usize) {
    for i in 0..n {
        post_key(src, KEY_BACKSPACE, None);
        if (i + 1) % ERASE_BURST == 0 {
            std::thread::sleep(GAP);
        }
    }
    if n > 0 {
        std::thread::sleep(GAP);
    }
}

fn type_text_with(src: &CGEventSource, text: &str) {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let mut i = 0;
    while i < utf16.len() {
        let mut end = (i + CHUNK).min(utf16.len());
        if end < utf16.len() && (0xD800..0xDC00).contains(&utf16[end - 1]) {
            end -= 1; // keep a surrogate pair in one event
        }
        post_key(src, 0, Some(&utf16[i..end]));
        std::thread::sleep(GAP);
        i = end;
    }
}

#[cfg(test)]
mod tests {
    use super::edit;

    #[test]
    fn edits_only_the_changed_end() {
        assert_eq!(edit("", "Привет"), (0, "Привет"));
        assert_eq!(edit("Привет, как", "Привет, как дела"), (0, " дела"));
        assert_eq!(edit("Привет, как дала", "Привет, как дела?"), (3, "ела?"));
        assert_eq!(edit("Привет", ""), (6, ""));
        assert_eq!(edit("same", "same"), (0, ""));
    }
}
