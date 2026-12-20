//! Menu bar icon and the permissions window (native AppKit), on the main thread.

use crate::{Msg, State, home, hotkey, log, log_path, state};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSBackingStoreType,
    NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont, NSImage, NSStatusBar,
    NSStatusItem, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSTimer};
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use std::cell::{Cell, OnceCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Instant;

unsafe extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
    fn CGRequestPostEventAccess() -> bool;
    fn AXIsProcessTrusted() -> bool;
}
// Linked for AVCaptureDevice (microphone permission) and AXIsProcessTrusted.
#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {}

/// Opens a page of Privacy & Security in System Settings.
const PANE: &str = "x-apple.systempreferences:com.apple.preference.security?";
/// How often the icon and the permissions are refreshed.
const TICK_S: f64 = 0.4;
/// `NSVariableStatusItemLength`: the icon's own width.
const VARIABLE_LENGTH: f64 = -1.0;
/// `AVAuthorizationStatus` values.
const AV_NOT_DETERMINED: isize = 0;
const AV_AUTHORIZED: isize = 3;

/// Set by SIGUSR1: another launch of the app asks this instance to show its window.
static SHOW_REQUESTED: AtomicBool = AtomicBool::new(false);
/// `--snapshot`: fill the window although it is not on screen.
static SNAPSHOT: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Perm {
    Granted,
    Missing,
    /// Microphone only: never asked yet (the button asks instead of opening Settings).
    NotAsked,
}

fn mic_perm() -> Perm {
    let Some(cls) = AnyClass::get(c"AVCaptureDevice") else {
        return Perm::Missing;
    };
    let audio = NSString::from_str("soun"); // AVMediaTypeAudio
    // SAFETY: +[AVCaptureDevice authorizationStatusForMediaType:] takes an NSString and returns an NSInteger.
    let status: isize = unsafe { msg_send![cls, authorizationStatusForMediaType: &*audio] };
    match status {
        AV_AUTHORIZED => Perm::Granted,
        AV_NOT_DETERMINED => Perm::NotAsked,
        _ => Perm::Missing,
    }
}
fn listen_perm() -> Perm {
    // SAFETY: a CoreGraphics query without arguments or side effects.
    if unsafe { CGPreflightListenEventAccess() } {
        Perm::Granted
    } else {
        Perm::Missing
    }
}
fn access_perm() -> Perm {
    // SAFETY: an ApplicationServices query without arguments or side effects.
    if unsafe { AXIsProcessTrusted() } {
        Perm::Granted
    } else {
        Perm::Missing
    }
}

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
    icon: Cell<&'static str>,
}

struct Ivars {
    tx: mpsc::Sender<Msg>,
    ui: OnceCell<Ui>,
    last_perms: Cell<Option<[Perm; 3]>>,
    /// When Input Monitoring was first seen granted while the tap still failed (then offer a restart).
    listen_since: Cell<Option<Instant>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; Controller adds no Drop and is used on the main thread only.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TinyDictateController"]
    #[ivars = Ivars]
    struct Controller;

    // SAFETY: NSObjectProtocol has no requirements beyond being an NSObject.
    unsafe impl NSObjectProtocol for Controller {}

    // SAFETY: the method below has the signature the protocol declares.
    unsafe impl NSApplicationDelegate for Controller {
        /// The app was launched again (Spotlight, Finder, Launchpad) while running: show the window.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            log("window.open reason=reopen");
            self.show();
            true
        }
    }

    impl Controller {
        // SAFETY (all methods below): the selectors take one object argument and return void, as declared.
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            if SHOW_REQUESTED.swap(false, Ordering::Relaxed) {
                log("window.open reason=second-launch");
                self.show();
            }
            self.refresh();
        }

        #[unsafe(method(fixPermission:))]
        fn fix_permission(&self, sender: &NSButton) {
            match sender.tag() {
                0 if mic_perm() == Perm::NotAsked => {
                    let _ = self.ivars().tx.send(Msg::AskMic);
                }
                0 => open(&format!("{PANE}Privacy_Microphone")),
                1 => {
                    // SAFETY: shows the system prompt once and adds the app to the list; no arguments.
                    unsafe { CGRequestListenEventAccess() };
                    open(&format!("{PANE}Privacy_ListenEvent"));
                }
                _ => {
                    // SAFETY: as above, for Accessibility (posting events).
                    unsafe { CGRequestPostEventAccess() };
                    open(&format!("{PANE}Privacy_Accessibility"));
                }
            }
        }

        #[unsafe(method(showWindow:))]
        fn show_window(&self, _sender: Option<&AnyObject>) {
            log("window.open reason=icon");
            self.show();
        }

        #[unsafe(method(openWords:))]
        fn open_words(&self, _sender: Option<&AnyObject>) {
            let path = home().join(".config/tinydictate/words.txt");
            if !path.exists() {
                let made = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
                    std::fs::write(&path, "# Имена и термины, по одному в строке: распознавание будет их предпочитать.\n")
                });
                if let Err(e) = made {
                    log(format!("words.error {e}"));
                }
            }
            spawn("open", &["-t".as_ref(), path.as_os_str()]);
        }

        #[unsafe(method(openLog:))]
        fn open_log(&self, _sender: Option<&AnyObject>) {
            spawn("open", &["-a".as_ref(), "Console".as_ref(), log_path().as_os_str()]);
        }

        #[unsafe(method(restart:))]
        fn restart(&self, _sender: Option<&AnyObject>) {
            log("app.restart");
            // start again once this process is gone (else the new one hands over to it and quits)
            let again = format!("sleep 1; open {}", shell_quote(&relaunch_target()));
            spawn("/bin/sh", &["-c".as_ref(), again.as_ref()]);
            std::process::exit(0);
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            log("app.quit");
            std::process::exit(0);
        }

        #[unsafe(method(toggleLoginItem:))]
        fn toggle_login_item(&self, sender: &NSButton) {
            set_login_item(sender.state() == NSControlStateValueOn);
            sender.setState(if login_item_on() { NSControlStateValueOn } else { NSControlStateValueOff });
        }
    }
);

fn spawn(cmd: &str, args: &[&std::ffi::OsStr]) {
    if let Err(e) = std::process::Command::new(cmd).args(args).spawn() {
        log(format!("spawn.error cmd={cmd} error={e}"));
    }
}

fn open(url: &str) {
    spawn("open", &[url.as_ref()]);
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn label(text: &str, frame: NSRect, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    l.setFrame(frame);
    l
}

fn button(
    title: &str,
    target: &AnyObject,
    action: Sel,
    frame: NSRect,
    mtm: MainThreadMarker,
) -> Retained<NSButton> {
    // SAFETY: `target` outlives the button (the controller and the window live until the app quits) and responds
    // to `action`.
    let b = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(target),
            Some(action),
            mtm,
        )
    };
    b.setFrame(frame);
    b
}

/// The menu bar icon; a click opens the window.
fn status_item(target: &AnyObject, mtm: MainThreadMarker) -> Retained<NSStatusItem> {
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(VARIABLE_LENGTH);
    if let Some(btn) = item.button(mtm) {
        // SAFETY: the controller lives until the app quits and implements showWindow:.
        unsafe {
            btn.setTarget(Some(target));
            btn.setAction(Some(sel!(showWindow:)));
        };
        btn.setToolTip(Some(&NSString::from_str(
            "TinyDictate: настройки и разрешения",
        )));
    }
    item
}

/// One row per permission, from `top` down: status mark, name, why it is needed, and a button to fix it.
fn permission_rows(
    view: &NSView,
    target: &AnyObject,
    width: f64,
    top: f64,
    mtm: MainThreadMarker,
) -> Vec<Row> {
    let perms = [
        ("Микрофон", "Чтобы слышать ваш голос."),
        ("Мониторинг ввода", "Чтобы ловить клавишу с микрофоном."),
        (
            "Универсальный доступ",
            "Чтобы печатать текст в любом приложении.",
        ),
    ];
    let mut rows = Vec::new();
    let mut row_y = top;
    for (tag, (name, why)) in (0..).zip(perms) {
        let mark = label("", rect(24.0, row_y + 6.0, 30.0, 24.0), mtm);
        mark.setFont(Some(&NSFont::systemFontOfSize(18.0)));
        view.addSubview(&mark);
        let title = label(name, rect(58.0, row_y + 18.0, 300.0, 20.0), mtm);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
        view.addSubview(&title);
        let reason = label(why, rect(58.0, row_y, 330.0, 18.0), mtm);
        reason.setTextColor(Some(&NSColor::secondaryLabelColor()));
        view.addSubview(&reason);
        let fix = button(
            "Открыть настройки",
            target,
            sel!(fixPermission:),
            rect(width - 214.0, row_y + 4.0, 190.0, 32.0),
            mtm,
        );
        fix.setTag(tag);
        view.addSubview(&fix);
        rows.push(Row { mark, button: fix });
        row_y -= 62.0;
    }
    rows
}

/// "Start at login" checkbox; disabled outside an app bundle.
fn login_checkbox(target: &AnyObject, mtm: MainThreadMarker) -> Retained<NSButton> {
    // SAFETY: `target` lives until the app quits and implements toggleLoginItem:.
    let login = unsafe {
        NSButton::checkboxWithTitle_target_action(
            &NSString::from_str("Запускать при входе в систему"),
            Some(target),
            Some(sel!(toggleLoginItem:)),
            mtm,
        )
    };
    login.setFrame(rect(24.0, 108.0, 320.0, 22.0));
    login.setState(if login_item_on() {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    login.setEnabled(in_bundle());
    login
}

impl Controller {
    fn new(tx: mpsc::Sender<Msg>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            tx,
            ui: OnceCell::new(),
            last_perms: Cell::new(None),
            listen_since: Cell::new(None),
        });
        // SAFETY: -[NSObject init] on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }

    fn build(&self, mtm: MainThreadMarker) {
        let me: &AnyObject = self.as_ref();

        let item = status_item(me, mtm);

        let (width, height) = (580.0, 440.0);
        // SAFETY: a fresh titled window, kept alive by `Ui` and never released by AppKit (below).
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0.0, 0.0, width, height),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we own the window through `Retained`; AppKit must not release it again on close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("TinyDictate"));
        let view: Retained<NSView> = window
            .contentView()
            .expect("a new window has a content view");

        let title = label(
            "Голосовой ввод TinyASR",
            rect(24.0, height - 52.0, width - 48.0, 26.0),
            mtm,
        );
        title.setFont(Some(&NSFont::boldSystemFontOfSize(18.0)));
        view.addSubview(&title);
        let howto = label(
            "Зажмите клавишу с микрофоном (F5) и говорите: текст виден внизу экрана. Отпустите, и он появится \
             у курсора. Короткое нажатие: запись без удержания до следующего нажатия. Esc: отмена. \
             Всё распознаётся на этом Mac.",
            rect(24.0, height - 112.0, width - 48.0, 54.0),
            mtm,
        );
        howto.setTextColor(Some(&NSColor::secondaryLabelColor()));
        view.addSubview(&howto);

        let rows = permission_rows(&view, me, width, height - 172.0, mtm);

        view.addSubview(&login_checkbox(me, mtm));

        let summary = label("", rect(24.0, 62.0, width - 48.0, 36.0), mtm);
        view.addSubview(&summary);
        let restart = button(
            "Перезапустить",
            me,
            sel!(restart:),
            rect(width - 174.0, 64.0, 150.0, 32.0),
            mtm,
        );
        view.addSubview(&restart);

        view.addSubview(&button(
            "Словарь…",
            me,
            sel!(openWords:),
            rect(20.0, 16.0, 120.0, 32.0),
            mtm,
        ));
        view.addSubview(&button(
            "Журнал",
            me,
            sel!(openLog:),
            rect(144.0, 16.0, 110.0, 32.0),
            mtm,
        ));
        view.addSubview(&button(
            "Выйти",
            me,
            sel!(quit:),
            rect(width - 248.0, 16.0, 110.0, 32.0),
            mtm,
        ));
        let done = button(
            "Готово",
            window.as_ref(),
            sel!(performClose:),
            rect(width - 134.0, 16.0, 110.0, 32.0),
            mtm,
        );
        done.setKeyEquivalent(&NSString::from_str("\r"));
        view.addSubview(&done);
        window.center();

        let ui = Ui {
            item,
            window,
            rows,
            summary,
            restart,
            icon: Cell::new(""),
        };
        if self.ivars().ui.set(ui).is_err() {
            unreachable!("build runs once");
        }
        self.refresh();
    }

    fn show(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        self.refresh();
        #[expect(
            deprecated,
            reason = "the replacement, -activate, does not bring an accessory app forward"
        )]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        ui.window.makeKeyAndOrderFront(None);
    }

    fn refresh(&self) {
        let Some(ui) = self.ivars().ui.get() else {
            return;
        };
        let iv = self.ivars();
        let perms = [mic_perm(), listen_perm(), access_perm()];
        if iv.last_perms.get() != Some(perms) {
            let s = |p| match p {
                Perm::Granted => "yes",
                Perm::Missing => "no",
                Perm::NotAsked => "not-asked",
            };
            log(format!(
                "permissions microphone={} input_monitoring={} accessibility={}",
                s(perms[0]),
                s(perms[1]),
                s(perms[2])
            ));
            iv.last_perms.set(Some(perms));
        }
        let tapped = perms[1] == Perm::Granted && hotkey::ensure(&iv.tx);

        let icon = match state() {
            State::Broken => "exclamationmark.triangle",
            _ if !tapped || perms[0] == Perm::Missing => "mic.slash",
            State::Recording => "mic.fill",
            State::Recognizing => "ellipsis.circle",
            State::Idle => "mic",
        };
        if ui.icon.replace(icon) != icon
            && let Some(btn) = ui.item.button(self.mtm())
            && let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(icon),
                Some(&NSString::from_str("TinyDictate")),
            )
        {
            img.setTemplate(true);
            btn.setImage(Some(&img));
        }

        if !ui.window.isVisible() && !SNAPSHOT.load(Ordering::Relaxed) {
            return;
        }
        for (i, (row, p)) in ui.rows.iter().zip(perms).enumerate() {
            row.mark
                .setStringValue(&NSString::from_str(if p == Perm::Granted {
                    "✅"
                } else {
                    "⚠️"
                }));
            let title = match (i, p) {
                (_, Perm::Granted) => "Разрешено",
                (0, Perm::NotAsked) => "Разрешить",
                _ => "Открыть настройки",
            };
            row.button.setTitle(&NSString::from_str(title));
            row.button.setEnabled(p != Perm::Granted);
        }

        if perms[1] == Perm::Granted && !tapped {
            iv.listen_since
                .set(Some(iv.listen_since.get().unwrap_or_else(Instant::now)));
        } else {
            iv.listen_since.set(None);
        }
        let stuck = iv
            .listen_since
            .get()
            .is_some_and(|t| t.elapsed().as_secs() >= 2);
        let text = if state() == State::Broken {
            "Не загрузились модели распознавания. Запустите install.sh заново; подробности в журнале."
        } else if perms.iter().all(|&p| p == Perm::Granted) && tapped {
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

/// Whether this process runs from an app bundle (login items need one).
fn in_bundle() -> bool {
    std::env::current_exe().is_ok_and(|e| e.to_string_lossy().contains(".app/Contents/MacOS/"))
}

/// The app bundle when running from one, else the executable: what to start again on restart.
fn relaunch_target() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    let s = exe.to_string_lossy();
    s.find(".app/Contents/MacOS/")
        .map_or_else(|| s.to_string(), |i| s[..i + 4].to_string())
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn login_service() -> Retained<SMAppService> {
    // SAFETY: a class method without arguments; it returns the service for this app's bundle.
    unsafe { SMAppService::mainAppService() }
}

/// Whether the app starts at login (also when the user still has to approve it in System Settings).
fn login_item_on() -> bool {
    // SAFETY: a query without arguments.
    let status = unsafe { login_service().status() };
    status == SMAppServiceStatus::Enabled || status == SMAppServiceStatus::RequiresApproval
}

fn set_login_item(on: bool) {
    let service = login_service();
    // SAFETY: (un)registers this app's own bundle as a login item; errors come back as NSError.
    let result = unsafe {
        if on {
            service.registerAndReturnError()
        } else {
            service.unregisterAndReturnError()
        }
    };
    match result {
        Ok(()) => log(format!("login_item.set on={on}")),
        Err(e) => log(format!(
            "login_item.error on={on} error={}",
            e.localizedDescription()
        )),
    }
}

/// On the first start from a bundle, turn on start at login (the checkbox in the window turns it off).
fn first_run_login_item() {
    let marker = home().join("Library/Application Support/TinyDictate/login-item-default");
    if in_bundle() && !marker.exists() {
        set_login_item(true);
        if let Err(e) = std::fs::write(&marker, "") {
            log(format!("login_item.error cannot write the marker: {e}"));
        }
    }
}

/// `--unregister`: stop starting at login (used by the uninstaller).
pub(crate) fn unregister_login_item() {
    set_login_item(false);
}

extern "C" fn on_usr1(_: libc::c_int) {
    SHOW_REQUESTED.store(true, Ordering::Relaxed); // an atomic store is async-signal-safe
}

/// One instance only: a second launch (Spotlight, Finder) asks the running one to show its window and quits.
/// Returns false when this process should quit.
fn claim_instance() -> bool {
    let dir = home().join("Library/Application Support/TinyDictate");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log(format!("instance.error {e}"));
    }
    let pidfile = dir.join("pid");
    let me = std::process::id();
    if let Some(pid) = std::fs::read_to_string(&pidfile)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
    {
        let ours = pid != me
            && std::process::Command::new("ps")
                .args(["-o", "comm=", "-p", &pid.to_string()])
                .output()
                .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("tinydictate"));
        if let (true, Ok(pid)) = (ours, libc::pid_t::try_from(pid)) {
            // SAFETY: sends a signal to a process we checked is TinyDictate; no memory is involved.
            if unsafe { libc::kill(pid, libc::SIGUSR1) } == 0 {
                log(format!("instance.handoff pid={pid}"));
                return false;
            }
        }
    }
    if let Err(e) = std::fs::write(&pidfile, me.to_string()) {
        log(format!("instance.error {e}"));
    }
    let handler: extern "C" fn(libc::c_int) = on_usr1;
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    unsafe { libc::signal(libc::SIGUSR1, handler as libc::sighandler_t) };
    true
}

/// Runs the app on the main thread until quit.
pub(crate) fn run(tx: mpsc::Sender<Msg>) {
    if !claim_instance() {
        return;
    }
    first_run_login_item();
    let mtm = MainThreadMarker::new().expect("main() runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let ctl = Controller::new(tx, mtm);
    ctl.build(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*ctl)));
    let all_ok = mic_perm() == Perm::Granted
        && listen_perm() == Perm::Granted
        && access_perm() == Perm::Granted;
    if !all_ok || !hotkey::installed() {
        ctl.show();
    }
    // SAFETY: the controller lives until the app quits and implements tick:.
    let _timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
            TICK_S,
            &ctl,
            sel!(tick:),
            None,
            true,
        )
    };
    app.run();
}

/// Draws the permissions window into a PNG (for checking the layout without showing it).
pub(crate) fn snapshot(path: &str) {
    SNAPSHOT.store(true, Ordering::Relaxed);
    let mtm = MainThreadMarker::new().expect("main() runs on the main thread");
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctl = Controller::new(mpsc::channel().0, mtm);
    ctl.build(mtm);
    let ui = ctl.ivars().ui.get().expect("build sets the UI");
    if let Some(view) = ui.window.contentView() {
        save_png(&view, path);
    }
}

fn save_png(view: &NSView, path: &str) {
    use objc2_app_kit::NSBitmapImageFileType;
    let bounds = view.bounds();
    let Some(rep) = view.bitmapImageRepForCachingDisplayInRect(bounds) else {
        return;
    };
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    // SAFETY: an empty properties dictionary is valid for PNG.
    let png = unsafe {
        rep.representationUsingType_properties(
            NSBitmapImageFileType::PNG,
            &objc2_foundation::NSDictionary::new(),
        )
    };
    if let Some(png) = png {
        png.writeToFile_atomically(&NSString::from_str(path), true);
    }
}
