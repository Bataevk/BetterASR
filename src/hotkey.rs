//! The dictation key: a keyboard event tap on the main run loop.
//!
//! The Dictation key (microphone on F5) reaches the system as a consumer-page HID usage that macOS hands to its own
//! dictation. `hidutil` (and Karabiner, if it owns the keyboard) turn it into F18, which nothing else uses; the tap
//! takes F18 and swallows it.

use crate::{Msg, log};
use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes};
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    CallbackResult, EventField,
};
use std::cell::RefCell;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

/// `kVK_F18`: the Dictation key after the remap.
const KEY_HOT: i64 = 79;
/// `kVK_Escape`: cancels a dictation.
const KEY_ESC: i64 = 53;
/// A press shorter than this is a tap: hands-free recording until the next tap.
const TAP_HOLD: Duration = Duration::from_millis(350);
/// HID usages: consumer page 0x0C "Voice Command" (the Dictation key) to keyboard page F18.
const REMAP: &str = r#"{"UserKeyMapping":[{"HIDKeyboardModifierMappingSrc":0xC000000CF,"HIDKeyboardModifierMappingDst":0x70000006D}]}"#;

/// Turns the Dictation key into F18 for every keyboard (until reboot; done at every start).
pub(crate) fn remap_dictation_key() {
    match std::process::Command::new("hidutil")
        .args(["property", "--set", REMAP])
        .output()
    {
        Ok(o) if o.status.success() => log("hotkey.remap ok"),
        Ok(o) => log(format!(
            "hotkey.remap.error {}",
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) => log(format!("hotkey.remap.error {e}")),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Idle,
    /// The key is down; recording since the press.
    Held(Instant),
    /// Hands-free recording after a tap.
    Locked,
    /// Pressed again while locked; stop on its release.
    Stopping,
}
static MODE: Mutex<Mode> = Mutex::new(Mode::Idle);

fn on_key(tx: &mpsc::Sender<Msg>, etype: CGEventType, event: &CGEvent) -> CallbackResult {
    let code = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
    let mut mode = MODE.lock().unwrap();
    let send = |m| {
        // the worker only stops when the app quits; then there is no one left to tell
        let _ = tx.send(m);
    };
    match etype {
        CGEventType::KeyDown | CGEventType::KeyUp if code == KEY_HOT => {
            let down = matches!(etype, CGEventType::KeyDown);
            if down && event.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) != 0 {
                return CallbackResult::Drop;
            }
            match (*mode, down) {
                (Mode::Idle, true) => {
                    *mode = Mode::Held(Instant::now());
                    send(Msg::Start);
                }
                (Mode::Held(t0), false) if t0.elapsed() < TAP_HOLD => *mode = Mode::Locked,
                (Mode::Held(_) | Mode::Stopping, false) => {
                    *mode = Mode::Idle;
                    send(Msg::Stop);
                }
                (Mode::Locked, true) => *mode = Mode::Stopping,
                _ => {}
            }
            CallbackResult::Drop
        }
        CGEventType::KeyDown | CGEventType::KeyUp if code == KEY_ESC && *mode != Mode::Idle => {
            // Esc ends the dictation and erases it; the app must not get it (it could close a window)
            if matches!(etype, CGEventType::KeyDown) {
                *mode = Mode::Idle;
                send(Msg::Cancel);
            }
            CallbackResult::Drop
        }
        _ => CallbackResult::Keep,
    }
}

thread_local! {
    static TAP: RefCell<Option<CGEventTap<'static>>> = const { RefCell::new(None) };
}

pub(crate) fn installed() -> bool {
    TAP.with(|t| t.borrow().is_some())
}

/// Installs the tap on the main run loop (call from the main thread); false while Input Monitoring is not granted.
/// Once installed, each call switches it back on in case macOS disabled it after a slow callback.
pub(crate) fn ensure(tx: &mpsc::Sender<Msg>) -> bool {
    if TAP
        .with(|t| t.borrow().as_ref().map(CGEventTap::enable))
        .is_some()
    {
        return true;
    }
    let tx = tx.clone();
    let Ok(tap) = CGEventTap::new(
        CGEventTapLocation::HID,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::Default,
        vec![CGEventType::KeyDown, CGEventType::KeyUp],
        move |_proxy, etype, event| on_key(&tx, etype, event),
    ) else {
        return false;
    };
    let Ok(src) = tap.mach_port().create_runloop_source(0) else {
        return false;
    };
    // SAFETY: `kCFRunLoopCommonModes` is an immutable CFString constant exported by CoreFoundation.
    let modes = unsafe { kCFRunLoopCommonModes };
    CFRunLoop::get_main().add_source(&src, modes);
    tap.enable();
    TAP.with(|t| *t.borrow_mut() = Some(tap));
    log("hotkey.tap installed");
    true
}
