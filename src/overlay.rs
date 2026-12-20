//! The live-text panel at the bottom of the screen while dictating: final words white, unsettled ones grey.

use crate::{PREVIEW, State, state};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSBox, NSBoxType, NSColor, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSScreen, NSTextField, NSTitlePosition, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSMutableAttributedString, NSPoint, NSRange, NSRect, NSSize, NSString};
use std::cell::Cell;

const WIDTH: f64 = 680.0;
const HEIGHT: f64 = 104.0;
/// Gap between the panel and the bottom of the usable screen (above the Dock).
const BOTTOM: f64 = 48.0;
/// `NSStatusWindowLevel`: above normal windows and full-screen apps.
const LEVEL: isize = 25;
/// Characters shown at most: the newest text, cut at a word.
const MAX_CHARS: usize = 220;

pub(crate) struct Overlay {
    window: Retained<NSWindow>,
    label: Retained<NSTextField>,
    shown: Cell<Option<u64>>,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

impl Overlay {
    pub(crate) fn new(mtm: MainThreadMarker) -> Self {
        // SAFETY: a fresh borderless window; it is kept alive by `Overlay` and never released by AppKit (below).
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0.0, 0.0, WIDTH, HEIGHT),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we own the window through `Retained`; AppKit must not release it again on close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(true);
        window.setIgnoresMouseEvents(true);
        window.setLevel(LEVEL);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        let root = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, WIDTH, HEIGHT));
        let back = NSBox::initWithFrame(NSBox::alloc(mtm), rect(0.0, 0.0, WIDTH, HEIGHT));
        back.setBoxType(NSBoxType::Custom);
        back.setTitlePosition(NSTitlePosition::NoTitle);
        back.setBorderWidth(0.0);
        back.setCornerRadius(18.0);
        back.setFillColor(&NSColor::windowBackgroundColor());
        root.addSubview(&back);
        let label = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
        label.setFrame(rect(22.0, 14.0, WIDTH - 44.0, HEIGHT - 28.0));
        root.addSubview(&label);
        window.setContentView(Some(&root));
        Overlay {
            window,
            label,
            shown: Cell::new(None),
        }
    }

    /// The panel's content, for `--snapshot`.
    pub(crate) fn content(&self) -> Retained<NSView> {
        self.window
            .contentView()
            .expect("the panel has a content view")
    }

    /// Shows the panel while recording or recognizing, with the newest preview text; hides it otherwise.
    pub(crate) fn update(&self, mtm: MainThreadMarker) {
        if !matches!(state(), State::Recording | State::Recognizing) {
            if self.shown.take().is_some() {
                self.window.orderOut(None);
            }
            return;
        }
        let p = PREVIEW.lock().unwrap().clone();
        if self.shown.get() == Some(p.version) {
            return;
        }
        if self.shown.get().is_none() {
            if let Some(screen) = NSScreen::mainScreen(mtm) {
                let f = screen.visibleFrame();
                self.window.setFrameOrigin(NSPoint::new(
                    f.origin.x + (f.size.width - WIDTH) / 2.0,
                    f.origin.y + BOTTOM,
                ));
            }
            self.window.orderFrontRegardless();
        }
        self.shown.set(Some(p.version));
        self.label
            .setAttributedStringValue(&styled(&p.committed, &p.partial));
    }
}

/// The text with the committed part in the label colour and the partial part grey.
fn styled(committed: &str, partial: &str) -> Retained<NSMutableAttributedString> {
    let (mut fixed, mut open) = (committed.trim().to_string(), partial.trim().to_string());
    if fixed.is_empty() && open.is_empty() {
        open = "Говорите…".into();
    } else if !fixed.is_empty() && !open.is_empty() {
        fixed.push(' ');
    }
    // keep the newest MAX_CHARS characters, cut at a word
    let total = fixed.chars().count() + open.chars().count();
    if total > MAX_CHARS {
        let mut drop = total - MAX_CHARS;
        let fixed_len = fixed.chars().count();
        if drop >= fixed_len {
            drop -= fixed_len;
            fixed.clear();
            open = cut_front(&open, drop);
        } else {
            fixed = cut_front(&fixed, drop);
        }
    }
    let text = NSString::from_str(&format!("{fixed}{open}"));
    let s = NSMutableAttributedString::initWithString(
        <NSMutableAttributedString as objc2::AnyThread>::alloc(),
        &text,
    );
    let all = NSRange::new(0, text.length());
    let split = fixed.encode_utf16().count();
    let font = NSFont::systemFontOfSize(17.0);
    let (white, grey) = (NSColor::labelColor(), NSColor::secondaryLabelColor());
    // SAFETY: the attribute keys are AppKit's immutable constants; each value has the type its key expects
    // (NSFont for the font key, NSColor for the colour key) and the ranges lie within the string.
    unsafe {
        s.addAttribute_value_range(NSFontAttributeName, as_object(&font), all);
        s.addAttribute_value_range(
            NSForegroundColorAttributeName,
            as_object(&white),
            NSRange::new(0, split),
        );
        s.addAttribute_value_range(
            NSForegroundColorAttributeName,
            as_object(&grey),
            NSRange::new(split, all.length - split),
        );
    };
    s
}

fn as_object(v: &impl AsRef<AnyObject>) -> &AnyObject {
    v.as_ref()
}

/// Drops the first `n` characters and then the rest of a cut word, marking the cut with "…".
fn cut_front(s: &str, n: usize) -> String {
    let rest: String = s.chars().skip(n).collect();
    let rest = rest.split_once(' ').map_or(rest.as_str(), |(_, r)| r);
    format!("…{rest}")
}

#[cfg(test)]
mod tests {
    use super::cut_front;

    #[test]
    fn cuts_at_a_word() {
        assert_eq!(cut_front("один два три", 2), "…два три");
        assert_eq!(cut_front("один два три", 0), "…два три");
    }
}
