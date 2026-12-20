//! Typing text at the cursor of whatever app has focus.

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use std::time::Duration;

/// UTF-16 units per key event: apps accept up to 20 in one event.
const CHUNK: usize = 20;
/// Pause between events so slow apps keep up.
const GAP: Duration = Duration::from_millis(3);

/// Types `text` as Unicode key events (the clipboard is not touched).
pub(crate) fn type_text(text: &str) {
    let Ok(src) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        crate::log("typing.error cannot create an event source");
        return;
    };
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let mut i = 0;
    while i < utf16.len() {
        let mut end = (i + CHUNK).min(utf16.len());
        if end < utf16.len() && (0xD800..0xDC00).contains(&utf16[end - 1]) {
            end -= 1; // keep a surrogate pair in one event
        }
        for down in [true, false] {
            if let Ok(e) = CGEvent::new_keyboard_event(src.clone(), 0, down) {
                e.set_flags(CGEventFlags::CGEventFlagNull); // no modifier still held may turn it into a shortcut
                e.set_string_from_utf16_unchecked(&utf16[i..end]);
                e.post(CGEventTapLocation::HID);
            }
        }
        std::thread::sleep(GAP);
        i = end;
    }
}
