//! TinyDictate: system-wide dictation for macOS on Telegram's TinyASR, fully on this Mac.
//!
//! Hold the Dictation key (the microphone on F5) and talk: the text is typed into the focused field as it is
//! recognized and corrected in place; on release the exact pass fixes what differs. A quick tap records hands-free
//! until the next tap; Esc erases the dictation.
//!
//! `tinydictate --file <audio> [rate]`: print the text of an audio file (decoded with ffmpeg; with `rate`, decoded
//! at that rate and resampled here, to check the microphone path).
//!
//! Environment: `TINYDICTATE_MODELS` (folder with en-ru-uk.tzf and `silero_vad.onnx`), `TINYDICTATE_LANGS` (default
//! `ru`). Names and terms to prefer: `~/.config/tinydictate/words.txt`, one per line.

mod audio;
mod engine;
mod gui;
mod hotkey;
mod typing;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Instant;

/// What the recognition thread is doing (for the menu bar icon).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum State {
    Idle = 0,
    Recording = 1,
    Recognizing = 2,
    /// The models did not load: nothing can be recognized.
    Broken = 3,
}
static STATE: AtomicU8 = AtomicU8::new(State::Idle as u8);

pub(crate) fn state() -> State {
    match STATE.load(Ordering::Relaxed) {
        1 => State::Recording,
        2 => State::Recognizing,
        3 => State::Broken,
        _ => State::Idle,
    }
}

pub(crate) fn set_state(s: State) {
    STATE.store(s as u8, Ordering::Relaxed);
}

/// Requests from the main thread (keyboard, window) to the recognition thread.
#[derive(Debug)]
pub(crate) enum Msg {
    Start,
    Stop,
    Cancel,
    /// Open the microphone briefly so macOS asks for access.
    AskMic,
}

pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
}

pub(crate) fn log_path() -> PathBuf {
    home().join("Library/Logs/tinydictate.log")
}

/// Writes one log line: to the terminal when run from one, else to the log file, however the app was started
/// (launchd, Finder, Spotlight).
pub(crate) fn log(msg: impl AsRef<str>) {
    static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    let line = format!("{} {}\n", timestamp(), msg.as_ref());
    if std::io::stderr().is_terminal() {
        eprint!("{line}");
        return;
    }
    let file = FILE.get_or_init(|| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path())
            .ok()
            .map(Mutex::new)
    });
    if let Some(f) = file {
        // a log line that cannot be written has nowhere else to go
        let _ = f.lock().unwrap().write_all(line.as_bytes());
    }
}

/// Local time as `YYYY-MM-DD HH:MM:SS`.
fn timestamp() -> String {
    // SAFETY: `time` with a null pointer only returns the time; `localtime_r` writes into `tm`, a plain C struct for
    // which all-zero bytes are a valid value.
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&raw const t, &raw mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn run_app() {
    hotkey::remap_dictation_key();
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("asr".into())
        .spawn(move || engine::worker(&rx));
    if let Err(e) = spawned {
        log(format!(
            "app.error cannot start the recognition thread: {e}"
        ));
        set_state(State::Broken);
    }
    gui::run(tx);
}

/// Decodes any audio file to mono f32 at `rate` with ffmpeg.
fn read_pcm(path: &str, rate: u32) -> Result<Vec<f32>, String> {
    let out = std::process::Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-i",
            path,
            "-f",
            "f32le",
            "-ac",
            "1",
            "-ar",
            &rate.to_string(),
            "-",
        ])
        .output()
        .map_err(|e| format!("cannot run ffmpeg: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(out
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect())
}

fn transcribe_file(path: &str, rate: u32) -> Result<(), String> {
    let pcm = audio::resample(&read_pcm(path, rate)?, rate);
    let m = engine::load_models()?;
    let t = Instant::now();
    let text = engine::transcribe(&m, &pcm);
    log(format!(
        "file.done audio_s={:.1} recognize_ms={}",
        audio::seconds(pcm.len()),
        t.elapsed().as_millis()
    ));
    println!("{text}");
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match (args.get(1).map(String::as_str), args.get(2)) {
        (Some("--file"), Some(path)) => {
            let rate = args
                .get(3)
                .and_then(|r| r.parse().ok())
                .unwrap_or(audio::SR);
            if let Err(e) = transcribe_file(path, rate) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        (Some("--snapshot"), Some(path)) => gui::snapshot(path),
        (Some("--unregister"), _) => gui::unregister_login_item(),
        (Some("--stream"), Some(path)) => {
            let report = read_pcm(path, audio::SR)
                .and_then(|pcm| engine::load_models().map(|m| engine::stream_report(&m, &pcm)));
            match report {
                Ok(r) => println!("{r}"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        (None, _) => run_app(),
        _ => {
            eprintln!(
                "usage: tinydictate                        run the app\n       \
                 tinydictate --file <audio> [rate]   print the text of an audio file"
            );
            std::process::exit(2);
        }
    }
}
