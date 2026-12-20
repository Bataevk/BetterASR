//! Menu bar icon and the permissions window (native AppKit), plus the keyboard tap, all on the main thread.

use crate::{KEY_ESC, KEY_HOT, Msg, STATE, TAP_HOLD, home, log};
use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes};
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType, CallbackResult,
    EventField,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationDelegate, NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSColor, NSFont, NSImage, NSStatusBar, NSStatusItem, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSTimer};
use std::cell::{OnceCell, RefCell};
use std::sync::{Mutex, mpsc};
use std::time::Instant;

unsafe extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
    fn CGRequestPostEventAccess() -> bool;
    fn AXIsProcessTrusted() -> bool;
}
#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {}

const PANE: &str = "x-apple.systempreferences:com.apple.preference.security?";

#[derive(Clone, Copy, PartialEq)]
enum Perm {
    Granted,
    Missing,
    /// Microphone only: never asked yet (the button asks instead of opening Settings).
    NotAsked,
}

fn mic_perm() -> Perm {
    let Some(cls) = AnyClass::get(c"AVCaptureDevice") else { return Perm::Missing };
    let audio = NSString::from_str("soun"); // AVMediaTypeAudio
    let status: isize = unsafe { msg_send![cls, authorizationStatusForMediaType: &*audio] };
    match status {
        3 => Perm::Granted,
        0 => Perm::NotAsked,
        _ => Perm::Missing,
    }
}
fn listen_perm() -> Perm {
    if unsafe { CGPreflightListenEventAccess() } { Perm::Granted } else { Perm::Missing }
}
fn access_perm() -> Perm {
    if unsafe { AXIsProcessTrusted() } { Perm::Granted } else { Perm::Missing }
}

// ---- keyboard tap -------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Idle,
    /// The key is down; recording since the press.
    Held(Instant),
    /// Hands-free recording after a tap.
    Locked,
    /// Key pressed again while locked; stop on its release.
    Stopping,
}
static MODE: Mutex<Mode> = Mutex::new(Mode::Idle);
/// Set by SIGUSR1: another launch of the app asks this instance to show its window.
static SHOW_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SNAPSHOT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn on_key(tx: &mpsc::Sender<Msg>, etype: CGEventType, event: &CGEvent) -> CallbackResult {
    let code = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
    let mut mode = MODE.lock().unwrap();
    match etype {
        CGEventType::KeyDown | CGEventType::KeyUp if code == KEY_HOT => {
            let down = matches!(etype, CGEventType::KeyDown);
            if down && event.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) != 0 {
                return CallbackResult::Drop;
            }
            match (*mode, down) {
                (Mode::Idle, true) => {
                    *mode = Mode::Held(Instant::now());
                    let _ = tx.send(Msg::Start);
                }
                (Mode::Held(t0), false) => {
                    if t0.elapsed() < TAP_HOLD {
                        *mode = Mode::Locked;
                    } else {
                        *mode = Mode::Idle;
                        let _ = tx.send(Msg::Stop);
                    }
                }
                (Mode::Locked, true) => *mode = Mode::Stopping,
                (Mode::Stopping, false) => {
                    *mode = Mode::Idle;
                    let _ = tx.send(Msg::Stop);
                }
                _ => {}
            }
            CallbackResult::Drop
        }
        CGEventType::KeyDown if code == KEY_ESC && *mode != Mode::Idle => {
            *mode = Mode::Idle;
            let _ = tx.send(Msg::Cancel);
            CallbackResult::Keep
        }
        _ => CallbackResult::Keep,
    }
}

thread_local! {
    static TAP: RefCell<Option<CGEventTap<'static>>> = const { RefCell::new(None) };
}

fn tap_ready() -> bool {
    TAP.with(|t| t.borrow().is_some())
}

/// Installs the keyboard tap on the main run loop; false while Input Monitoring is not granted.
fn try_tap(tx: &mpsc::Sender<Msg>) -> bool {
    if tap_ready() {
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
    let Ok(src) = tap.mach_port().create_runloop_source(0) else { return false };
    CFRunLoop::get_main().add_source(&src, unsafe { kCFRunLoopCommonModes });
    tap.enable();
    TAP.with(|t| *t.borrow_mut() = Some(tap));
    log("keyboard tap installed: hold the Dictation key (F5, microphone) to dictate");
    true
}

// ---- UI -----------------------------------------------------------------------------------------------------------

struct Row {
    mark: Retained<NSTextField>,
    button: Retained<NSButton>,
}

struct Ui {
    item: Retained<NSStatusItem>,
    window: Retained<NSWindow>,
    rows: Vec<Row>,
    summary: Retained<NSTextField>,
    restart: Retained<NSButton>,
    icon: RefCell<&'static str>,
}

struct Ivars {
    tx: mpsc::Sender<Msg>,
    ui: OnceCell<Ui>,
    /// When Input Monitoring was first seen granted while the tap still failed (then offer a restart).
    listen_since: RefCell<Option<Instant>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TinyDictateController"]
    #[ivars = Ivars]
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSApplicationDelegate for Controller {
        /// The app was launched again (Spotlight, Finder, Launchpad) while running: show the window.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            log("window requested by reopening the app");
            self.show();
            true
        }
    }

    impl Controller {
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            if SHOW_REQUESTED.swap(false, std::sync::atomic::Ordering::Relaxed) {
                log("window requested by a second launch");
                self.show();
            }
            self.refresh();
        }

        #[unsafe(method(fixPermission:))]
        fn fix_permission(&self, sender: &NSButton) {
            match sender.tag() {
                0 => {
                    if mic_perm() == Perm::NotAsked {
                        let _ = self.ivars().tx.send(Msg::AskMic);
                    } else {
                        open(&format!("{PANE}Privacy_Microphone"));
                    }
                }
                1 => {
                    unsafe { CGRequestListenEventAccess() };
                    open(&format!("{PANE}Privacy_ListenEvent"));
                }
                _ => {
                    unsafe { CGRequestPostEventAccess() };
                    open(&format!("{PANE}Privacy_Accessibility"));
                }
            }
        }

        #[unsafe(method(showWindow:))]
        fn show_window(&self, _sender: Option<&AnyObject>) {
            log("window requested");
            self.show();
        }

        #[unsafe(method(openWords:))]
        fn open_words(&self, _sender: Option<&AnyObject>) {
            let _ = std::process::Command::new("open")
                .arg("-t")
                .arg(home().join(".config/tinydictate/words.txt"))
                .spawn();
        }

        #[unsafe(method(openLog:))]
        fn open_log(&self, _sender: Option<&AnyObject>) {
            let _ = std::process::Command::new("open")
                .args(["-a", "Console"])
                .arg(home().join("Library/Logs/tinydictate.log"))
                .spawn();
        }

        #[unsafe(method(restart:))]
        fn restart(&self, _sender: Option<&AnyObject>) {
            log("restart requested");
            std::process::exit(75); // launchd starts us again (KeepAlive on unsuccessful exit)
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            log("quit");
            std::process::exit(0); // launchd leaves us stopped until the next login
        }
    }
);

fn open(url: &str) {
    let _ = std::process::Command::new("open").arg(url).spawn();
}

fn label(text: &str, x: f64, y: f64, w: f64, h: f64, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    l.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)));
    l
}

fn button(title: &str, target: &Controller, action: Sel, mtm: MainThreadMarker) -> Retained<NSButton> {
    unsafe {
        NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(target as &AnyObject), Some(action), mtm)
    }
}

impl Controller {
    fn new(tx: mpsc::Sender<Msg>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars { tx, ui: OnceCell::new(), listen_since: RefCell::new(None) });
        unsafe { msg_send![super(this), init] }
    }

    fn build(&self, mtm: MainThreadMarker) {
        // menu bar icon: a click opens the window (no drop-down menu to get lost)
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(-1.0); // NSVariableStatusItemLength
        if let Some(btn) = item.button(mtm) {
            unsafe {
                btn.setTarget(Some(self as &AnyObject));
                btn.setAction(Some(sel!(showWindow:)));
            }
            btn.setToolTip(Some(&NSString::from_str("TinyDictate: настройки и разрешения")));
        }

        // permissions window
        let (w, h) = (580.0, 420.0);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h)),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("TinyDictate"));
        let view: Retained<NSView> = window.contentView().expect("content view");

        let title = label("Голосовой ввод TinyASR", 24.0, h - 52.0, w - 48.0, 26.0, mtm);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(18.0)));
        view.addSubview(&title);
        let howto = label(
            "Зажмите клавишу с микрофоном (F5) и говорите. Отпустите, и текст появится у курсора. \
             Короткое нажатие: запись без удержания до следующего нажатия. Esc: отмена. Всё распознаётся на этом Mac.",
            24.0,
            h - 112.0,
            w - 48.0,
            54.0,
            mtm,
        );
        howto.setTextColor(Some(&NSColor::secondaryLabelColor()));
        view.addSubview(&howto);

        let perms = [
            ("Микрофон", "Чтобы слышать ваш голос."),
            ("Мониторинг ввода", "Чтобы ловить клавишу с микрофоном."),
            ("Универсальный доступ", "Чтобы печатать текст в любом приложении."),
        ];
        let mut rows = Vec::new();
        for (i, (name, why)) in perms.iter().enumerate() {
            let y = h - 172.0 - i as f64 * 62.0;
            let mark = label("", 24.0, y + 6.0, 30.0, 24.0, mtm);
            mark.setFont(Some(&NSFont::systemFontOfSize(18.0)));
            view.addSubview(&mark);
            let n = label(name, 58.0, y + 18.0, 300.0, 20.0, mtm);
            n.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
            view.addSubview(&n);
            let d = label(why, 58.0, y, 330.0, 18.0, mtm);
            d.setTextColor(Some(&NSColor::secondaryLabelColor()));
            view.addSubview(&d);
            let b = button("Открыть настройки", self, sel!(fixPermission:), mtm);
            b.setTag(i as isize);
            b.setFrame(NSRect::new(NSPoint::new(w - 214.0, y + 4.0), NSSize::new(190.0, 32.0)));
            view.addSubview(&b);
            rows.push(Row { mark, button: b });
        }

        let summary = label("", 24.0, 62.0, w - 48.0, 36.0, mtm);
        view.addSubview(&summary);
        let restart = button("Перезапустить", self, sel!(restart:), mtm);
        restart.setFrame(NSRect::new(NSPoint::new(w - 174.0, 64.0), NSSize::new(150.0, 32.0)));
        view.addSubview(&restart);

        let words = button("Словарь…", self, sel!(openWords:), mtm);
        words.setFrame(NSRect::new(NSPoint::new(20.0, 16.0), NSSize::new(120.0, 32.0)));
        view.addSubview(&words);
        let logb = button("Журнал", self, sel!(openLog:), mtm);
        logb.setFrame(NSRect::new(NSPoint::new(144.0, 16.0), NSSize::new(110.0, 32.0)));
        view.addSubview(&logb);
        let quit = button("Выйти", self, sel!(quit:), mtm);
        quit.setFrame(NSRect::new(NSPoint::new(w - 248.0, 16.0), NSSize::new(110.0, 32.0)));
        view.addSubview(&quit);
        let done = button("Готово", self, sel!(performClose:), mtm);
        unsafe { done.setTarget(Some(&window)) };
        done.setKeyEquivalent(&NSString::from_str("\r"));
        done.setFrame(NSRect::new(NSPoint::new(w - 134.0, 16.0), NSSize::new(110.0, 32.0)));
        view.addSubview(&done);
        window.center();

        let _ = self.ivars().ui.set(Ui { item, window, rows, summary, restart, icon: RefCell::new("") });
        self.refresh();
    }

    fn show(&self) {
        let Some(ui) = self.ivars().ui.get() else { return };
        self.refresh();
        let mtm = self.mtm();
        #[allow(deprecated)]
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        ui.window.makeKeyAndOrderFront(None);
    }

    fn refresh(&self) {
        let Some(ui) = self.ivars().ui.get() else { return };
        let perms = [mic_perm(), listen_perm(), access_perm()];
        thread_local! { static LAST: RefCell<Option<[Perm; 3]>> = const { RefCell::new(None) }; }
        LAST.with(|l| {
            if *l.borrow() != Some(perms) {
                let s = |p: Perm| match p { Perm::Granted => "yes", Perm::Missing => "no", Perm::NotAsked => "not asked" };
                log(format!("permissions: microphone {}, input monitoring {}, accessibility {}", s(perms[0]), s(perms[1]), s(perms[2])));
                *l.borrow_mut() = Some(perms);
            }
        });
        let tapped = perms[1] == Perm::Granted && try_tap(&self.ivars().tx);
        if tapped {
            TAP.with(|t| {
                if let Some(t) = t.borrow().as_ref() {
                    t.enable(); // macOS disables a tap that was too slow once; switch it back on
                }
            });
        }

        // menu bar icon
        let name = match STATE.load(std::sync::atomic::Ordering::Relaxed) {
            _ if !tapped || perms[0] == Perm::Missing => "mic.slash",
            1 => "mic.fill",
            2 => "ellipsis.circle",
            _ => "mic",
        };
        if *ui.icon.borrow() != name {
            *ui.icon.borrow_mut() = name;
            if let Some(btn) = ui.item.button(self.mtm()) {
                if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &NSString::from_str(name),
                    Some(&NSString::from_str("TinyDictate")),
                ) {
                    img.setTemplate(true);
                    btn.setImage(Some(&img));
                }
            }
        }

        if !ui.window.isVisible() && !SNAPSHOT.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        for (i, (row, p)) in ui.rows.iter().zip(perms).enumerate() {
            row.mark.setStringValue(&NSString::from_str(if p == Perm::Granted { "✅" } else { "⚠️" }));
            let title = match (i, p) {
                (_, Perm::Granted) => "Разрешено",
                (0, Perm::NotAsked) => "Разрешить",
                _ => "Открыть настройки",
            };
            row.button.setTitle(&NSString::from_str(title));
            row.button.setEnabled(p != Perm::Granted);
        }

        let mut since = self.ivars().listen_since.borrow_mut();
        if perms[1] == Perm::Granted && !tapped {
            since.get_or_insert_with(Instant::now);
        } else {
            *since = None;
        }
        let stuck = since.is_some_and(|t| t.elapsed().as_secs() >= 2);
        let text = if perms.iter().all(|&p| p == Perm::Granted) && tapped {
            "Всё готово: зажмите клавишу с микрофоном и говорите."
        } else if stuck {
            "macOS применит «Мониторинг ввода» после перезапуска программы."
        } else if perms[0] == Perm::NotAsked {
            "Нажмите «Разрешить» у микрофона, затем включите TinyDictate в остальных разделах."
        } else {
            "Включите TinyDictate в разделах с ⚠️: кнопка откроет нужное место в Системных настройках."
        };
        ui.summary.setStringValue(&NSString::from_str(text));
        ui.restart.setHidden(!stuck);
    }
}

/// Runs the app on the main thread until quit.
extern "C" fn on_usr1(_: libc::c_int) {
    SHOW_REQUESTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// One instance only: a second launch (Spotlight, Finder) asks the running one to show its window and quits.
/// Returns false when this process should quit.
fn claim_instance() -> bool {
    let dir = home().join("Library/Application Support/TinyDictate");
    let _ = std::fs::create_dir_all(&dir);
    let pidfile = dir.join("pid");
    if let Some(pid) = std::fs::read_to_string(&pidfile).ok().and_then(|s| s.trim().parse::<i32>().ok()) {
        let ours = std::process::Command::new("ps")
            .args(["-o", "comm=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("tinydictate"));
        if pid != std::process::id() as i32 && ours && unsafe { libc::kill(pid, libc::SIGUSR1) } == 0 {
            log(format!("already running as pid {pid}: asked it to show its window"));
            return false;
        }
    }
    let _ = std::fs::write(&pidfile, std::process::id().to_string());
    unsafe { libc::signal(libc::SIGUSR1, on_usr1 as *const () as libc::sighandler_t) };
    true
}

pub fn run(tx: mpsc::Sender<Msg>) {
    if !claim_instance() {
        return;
    }
    let mtm = MainThreadMarker::new().expect("must run on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let ctl = Controller::new(tx.clone(), mtm);
    ctl.build(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*ctl)));
    let all_ok = mic_perm() == Perm::Granted && listen_perm() == Perm::Granted && access_perm() == Perm::Granted;
    if !all_ok || !tap_ready() {
        ctl.show();
    }
    let _timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(0.4, &ctl, sel!(tick:), None, true)
    };
    app.run();
}

/// Draws the permissions window into a PNG (for checking the layout without showing it).
pub fn snapshot(tx: mpsc::Sender<Msg>, path: &str) {
    use objc2_app_kit::NSBitmapImageFileType;
    SNAPSHOT.store(true, std::sync::atomic::Ordering::Relaxed);
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctl = Controller::new(tx, mtm);
    ctl.build(mtm);
    let ui = ctl.ivars().ui.get().unwrap();
    let view = ui.window.contentView().unwrap();
    let rect = view.bounds();
    let rep = view.bitmapImageRepForCachingDisplayInRect(rect).expect("bitmap");
    view.cacheDisplayInRect_toBitmapImageRep(rect, &rep);
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &objc2_foundation::NSDictionary::new()) }
        .expect("png");
    data.writeToFile_atomically(&NSString::from_str(path), true);
}
