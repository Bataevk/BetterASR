//! tinydictate: system-wide dictation for macOS on Telegram's TinyASR (fully local).
//!
//! Hold the Dictation key (the microphone on F5): talk, release: the text is typed at the cursor.
//! Quick tap: hands-free recording until the next tap. Esc: cancel.
//! At start the daemon remaps the Dictation key to F18 with hidutil (so Apple Dictation no longer gets it), then
//! catches F18 in an event tap and swallows it.
//!
//! `tinydictate --file <audio>`: transcribe any audio file (via ffmpeg) and print the text.
//!
//! Env: TINYDICTATE_MODELS (dir with en-ru-uk.tzf, silero_vad.onnx), TINYDICTATE_LANGS (default "ru").
//! Hotwords: ~/.config/tinydictate/words.txt, one phrase per line (names, terms the model should prefer).

mod gui;

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tinyasr::{Models, Transcription, Word};

const SR: u32 = 16_000;
/// kVK_F18: what the Dictation key becomes after the hidutil remap.
pub(crate) const KEY_HOT: i64 = 79;
/// HID usages: consumer page 0x0C "Voice Command" (the Dictation key) -> keyboard page F18.
const REMAP: &str = r#"{"UserKeyMapping":[{"HIDKeyboardModifierMappingSrc":0xC000000CF,"HIDKeyboardModifierMappingDst":0x70000006D}]}"#;
pub(crate) const KEY_ESC: i64 = 53;
/// A press shorter than this is a tap (toggles hands-free mode).
pub(crate) const TAP_HOLD: Duration = Duration::from_millis(350);
/// What the worker is doing, for the menu bar icon: 0 idle, 1 recording, 2 recognizing.
pub(crate) static STATE: AtomicU8 = AtomicU8::new(0);

pub(crate) fn log(msg: impl AsRef<str>) {
    eprintln!("[tinydictate] {}", msg.as_ref());
}

pub(crate) fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

fn models_dir() -> PathBuf {
    std::env::var("TINYDICTATE_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local/share/tinyasr-dictate/models"))
}

fn langs() -> Vec<String> {
    std::env::var("TINYDICTATE_LANGS")
        .unwrap_or_else(|_| "ru".into())
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn hotwords() -> Vec<String> {
    std::fs::read_to_string(home().join(".config/tinydictate/words.txt"))
        .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect())
        .unwrap_or_default()
}

fn perf_cores() -> usize {
    let out = std::process::Command::new("sysctl").args(["-n", "hw.perflevel0.physicalcpu"]).output();
    out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok()).unwrap_or(4)
}

fn load_models() -> Models {
    let dir = models_dir();
    let t = Instant::now();
    let mut m = Models::load_file(dir.join("en-ru-uk.tzf"), dir.join("silero_vad.onnx"))
        .unwrap_or_else(|e| panic!("cannot load models from {}: {e}", dir.display()));
    m.set_threads(perf_cores());
    log(format!("models loaded in {:.0} ms, languages {:?}", t.elapsed().as_secs_f64() * 1e3, m.langs()));
    m
}

fn transcribe(m: &Models, pcm: &[f32]) -> String {
    let langs = langs();
    let langs: Vec<&str> = langs.iter().map(String::as_str).collect();
    let mut t = Transcription::new(m, &langs, tinyasr::DEFAULT_BEAM);
    let words = hotwords();
    if !words.is_empty() {
        let w: Vec<&str> = words.iter().map(String::as_str).collect();
        t.set_context_phrases(&w, 0.0);
    }
    // The VAD needs a lead-in: speech from the very first sample loses its first word. Pad both ends with silence.
    let pad = vec![0.0f32; SR as usize * 3 / 10];
    t.push(&pad);
    t.push(pcm);
    t.push(&pad);
    t.finish();
    let mut out = String::new();
    for piece in t {
        join_words(&mut out, &piece);
    }
    out.trim().to_string()
}

fn join_words(out: &mut String, words: &[Word]) {
    for w in words {
        if !w.join && !out.is_empty() && !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
}

/// Windowed-sinc resampling of a whole recording to 16 kHz (low-pass at 0.95 of the lower Nyquist).
fn resample(x: &[f32], sr: u32) -> Vec<f32> {
    if sr == SR || x.is_empty() {
        return x.to_vec();
    }
    let ratio = sr as f64 / SR as f64;
    let f = 0.5 * (1.0 / ratio).min(1.0) * 0.95; // cutoff, cycles per input sample
    let half = (16.0 * ratio.max(1.0)).ceil() as i64;
    let n_out = (x.len() as f64 / ratio) as usize;
    let mut y = Vec::with_capacity(n_out);
    for i in 0..n_out {
        let t = i as f64 * ratio;
        let c = t.floor() as i64;
        let (mut acc, mut norm) = (0.0f64, 0.0f64);
        for j in (c - half + 1)..=(c + half) {
            if j < 0 || j as usize >= x.len() {
                continue;
            }
            let d = t - j as f64;
            let a = std::f64::consts::PI * 2.0 * f * d;
            let s = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
            let w = 0.5 + 0.5 * (std::f64::consts::PI * d / half as f64).cos(); // Hann
            let k = s * w;
            acc += k * x[j as usize] as f64;
            norm += k;
        }
        y.push(if norm.abs() > 1e-9 { (acc / norm) as f32 } else { 0.0 });
    }
    y
}

/// Types text at the cursor as Unicode key events (the clipboard is not touched).
fn type_text(text: &str) {
    let Ok(src) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        log("cannot create event source");
        return;
    };
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let mut i = 0;
    while i < utf16.len() {
        let mut end = (i + 20).min(utf16.len());
        if end < utf16.len() && (0xD800..0xDC00).contains(&utf16[end - 1]) {
            end -= 1; // do not split a surrogate pair
        }
        let chunk = &utf16[i..end];
        for down in [true, false] {
            if let Ok(e) = CGEvent::new_keyboard_event(src.clone(), 0, down) {
                e.set_flags(CGEventFlags::CGEventFlagNull);
                e.set_string_from_utf16_unchecked(chunk);
                e.post(CGEventTapLocation::HID);
            }
        }
        std::thread::sleep(Duration::from_millis(3));
        i = end;
    }
}

fn sound(name: &str) {
    let _ = std::process::Command::new("afplay")
        .arg(format!("/System/Library/Sounds/{name}.aiff"))
        .spawn();
}

pub(crate) enum Msg {
    Start,
    Stop,
    Cancel,
    /// Open the microphone briefly so macOS asks for access.
    AskMic,
}

struct Recorder {
    stream: cpal::Stream,
    buf: Arc<Mutex<Vec<f32>>>,
    sr: u32,
}

fn start_recording() -> Result<Recorder, String> {
    let host = cpal::default_host();
    let dev = host.default_input_device().ok_or("no input device")?;
    let cfg = dev.default_input_config().map_err(|e| e.to_string())?;
    let (sr, ch, fmt) = (cfg.sample_rate(), cfg.channels() as usize, cfg.sample_format());
    let buf = Arc::new(Mutex::new(Vec::<f32>::with_capacity(sr as usize * 30)));
    let err = |e| log(format!("audio error: {e}"));
    let stream = match fmt {
        cpal::SampleFormat::F32 => {
            let b = buf.clone();
            dev.build_input_stream::<f32, _, _>(
                cfg.config(),
                move |d, _| {
                    let mut b = b.lock().unwrap();
                    b.extend(d.chunks(ch).map(|f| f.iter().sum::<f32>() / ch as f32));
                },
                err,
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            let b = buf.clone();
            dev.build_input_stream::<i16, _, _>(
                cfg.config(),
                move |d, _| {
                    let mut b = b.lock().unwrap();
                    b.extend(d.chunks(ch).map(|f| f.iter().map(|&s| s as f32 / 32768.0).sum::<f32>() / ch as f32));
                },
                err,
                None,
            )
        }
        other => return Err(format!("unsupported sample format {other:?}")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(Recorder { stream, buf, sr })
}

fn worker(rx: mpsc::Receiver<Msg>) {
    let models = load_models();
    let mut rec: Option<Recorder> = None;
    for msg in rx {
        match msg {
            Msg::Start => {
                if rec.is_some() {
                    continue;
                }
                match start_recording() {
                    Ok(r) => {
                        sound("Tink");
                        STATE.store(1, Ordering::Relaxed);
                        rec = Some(r);
                    }
                    Err(e) => {
                        log(format!("cannot record: {e}"));
                        sound("Basso");
                    }
                }
            }
            Msg::Cancel => {
                if rec.take().is_some() {
                    STATE.store(0, Ordering::Relaxed);
                    sound("Bottle");
                }
            }
            Msg::AskMic => {
                if rec.is_none() {
                    match start_recording() {
                        Ok(r) => {
                            std::thread::sleep(Duration::from_millis(300));
                            drop(r);
                        }
                        Err(e) => log(format!("microphone: {e}")),
                    }
                }
            }
            Msg::Stop => {
                let Some(r) = rec.take() else { continue };
                drop(r.stream);
                let raw = std::mem::take(&mut *r.buf.lock().unwrap());
                sound("Pop");
                STATE.store(2, Ordering::Relaxed);
                let t = Instant::now();
                let pcm = resample(&raw, r.sr);
                let text = transcribe(&models, &pcm);
                log(format!(
                    "{:.1} s audio -> {:.0} ms: {text}",
                    pcm.len() as f32 / SR as f32,
                    t.elapsed().as_secs_f64() * 1e3
                ));
                if !text.is_empty() {
                    type_text(&text);
                }
                STATE.store(0, Ordering::Relaxed);
            }
        }
    }
}

fn run_app() {
    match std::process::Command::new("hidutil").args(["property", "--set", REMAP]).output() {
        Ok(o) if o.status.success() => log("Dictation key remapped to F18"),
        r => log(format!("hidutil remap failed: {r:?}")),
    }
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name("asr".into()).spawn(move || worker(rx)).unwrap();
    gui::run(tx);
}

fn read_pcm(path: &str, rate: u32) -> Vec<f32> {
    let out = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-i", path, "-f", "f32le", "-ac", "1", "-ar", &rate.to_string(), "-"])
        .output()
        .expect("ffmpeg not found");
    if !out.status.success() {
        eprintln!("{}", String::from_utf8_lossy(&out.stderr));
        std::process::exit(1);
    }
    out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match (args.get(1).map(String::as_str), args.get(2)) {
        (Some("--file"), Some(path)) => {
            // optional 3rd arg: decode at that rate and resample here (checks the microphone path's resampler)
            let rate: u32 = args.get(3).and_then(|r| r.parse().ok()).unwrap_or(SR);
            let pcm = resample(&read_pcm(path, rate), rate);
            let m = load_models();
            let t = Instant::now();
            let text = transcribe(&m, &pcm);
            log(format!("{:.1} s audio in {:.0} ms", pcm.len() as f32 / SR as f32, t.elapsed().as_secs_f64() * 1e3));
            println!("{text}");
        }
        (Some("--snapshot"), Some(path)) => gui::snapshot(mpsc::channel().0, path),
        (None, _) => run_app(),
        _ => {
            eprintln!("usage: tinydictate                 run the dictation daemon\n       tinydictate --file <audio>  print the text of an audio file");
            std::process::exit(2);
        }
    }
}
