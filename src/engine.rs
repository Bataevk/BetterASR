//! Recognition: the models, a whole-recording pass, and live dictation (preview while talking, exact text at the end).

use crate::audio::{Recorder, Resampler, SR};
use crate::{Msg, PREVIEW, State, home, log, set_state};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tinyasr::{Event, Models, Options, Session, Transcription, Word};

/// Silence put before and after the audio: the VAD needs a lead-in, else the first word is lost.
const PAD: usize = SR as usize * 3 / 10;
static SILENCE: [f32; PAD] = [0.0; PAD];
/// How often a live dictation feeds new audio to the recognizer.
const PUMP_EVERY: Duration = Duration::from_millis(60);

fn models_dir() -> PathBuf {
    std::env::var("TINYDICTATE_MODELS").map_or_else(
        |_| home().join(".local/share/tinyasr-dictate/models"),
        PathBuf::from,
    )
}

/// Recognition languages: `TINYDICTATE_LANGS` (comma-separated), Russian by default.
fn langs() -> Vec<String> {
    std::env::var("TINYDICTATE_LANGS")
        .unwrap_or_else(|_| "ru".into())
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Names and terms the recognizer should prefer: `~/.config/tinydictate/words.txt`, one per line, `#` comments.
fn hotwords() -> Vec<String> {
    std::fs::read_to_string(home().join(".config/tinydictate/words.txt")).map_or_else(
        |_| Vec::new(),
        |s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(String::from)
                .collect()
        },
    )
}

/// The performance cores: the library's threads should run on one cluster.
fn perf_cores() -> usize {
    let mut n: libc::c_int = 0;
    let mut len = size_of::<libc::c_int>();
    // SAFETY: the name is a NUL-terminated string, `n` and `len` are valid for writes of the sizes passed.
    let rc = unsafe {
        libc::sysctlbyname(
            c"hw.perflevel0.physicalcpu".as_ptr(),
            (&raw mut n).cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        usize::try_from(n).unwrap_or(4).max(1)
    } else {
        4
    }
}

pub(crate) fn load_models() -> Result<Models, String> {
    let dir = models_dir();
    let t = Instant::now();
    let mut m = Models::load_file(dir.join("en-ru-uk.tzf"), dir.join("silero_vad.onnx"))
        .map_err(|e| format!("cannot load models from {}: {e}", dir.display()))?;
    m.set_threads(perf_cores());
    log(format!(
        "models.loaded ms={} langs={:?}",
        t.elapsed().as_millis(),
        m.langs()
    ));
    Ok(m)
}

fn join_words(out: &mut String, words: &[Word]) {
    for w in words {
        if !w.join && !out.is_empty() && !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
}

/// Recognizes a whole 16 kHz recording with the full-context pass (beam search): the most accurate text.
pub(crate) fn transcribe(m: &Models, pcm: &[f32]) -> String {
    let langs = langs();
    let langs: Vec<&str> = langs.iter().map(String::as_str).collect();
    let mut t = Transcription::new(m, &langs, tinyasr::DEFAULT_BEAM);
    let words = hotwords();
    if !words.is_empty() {
        let w: Vec<&str> = words.iter().map(String::as_str).collect();
        t.set_context_phrases(&w, 0.0);
    }
    t.push(&SILENCE);
    t.push(pcm);
    t.push(&SILENCE);
    t.finish();
    let mut out = String::new();
    for piece in t {
        join_words(&mut out, &piece);
    }
    out.trim().to_string()
}

/// A dictation in progress: records, shows the streaming text, keeps the audio for the final pass.
struct Live<'m> {
    rec: Recorder,
    resampler: Resampler,
    session: Session<'m>,
    /// All audio so far at 16 kHz.
    pcm: Vec<f32>,
    committed: String,
}

impl<'m> Live<'m> {
    fn start(m: &'m Models) -> Result<Self, String> {
        let rec = Recorder::start()?;
        let langs = langs();
        let langs: Vec<&str> = langs.iter().map(String::as_str).collect();
        let t0 = Instant::now();
        let opt = Options {
            clock: Some(Box::new(move || t0.elapsed().as_secs_f64())),
            ..Options::default()
        };
        let mut session = Session::new(m, &langs, opt);
        let words = hotwords();
        if !words.is_empty() {
            let w: Vec<&str> = words.iter().map(String::as_str).collect();
            session.set_context_phrases(&w, 0.0);
        }
        let _ = session.push(&SILENCE);
        let resampler = Resampler::new(rec.rate);
        let pcm = Vec::with_capacity(SR as usize * 60);
        publish(String::new(), String::new());
        Ok(Live {
            rec,
            resampler,
            session,
            pcm,
            committed: String::new(),
        })
    }

    /// Feeds the audio recorded since the last call to the streaming recognizer and updates the preview.
    fn pump(&mut self) {
        let raw = self.rec.take();
        let from = self.pcm.len();
        self.resampler.push(&raw, &mut self.pcm);
        let events = self.session.push(&self.pcm[from..]);
        let mut partial = None;
        for e in events {
            match e {
                Event::Commit(w) => {
                    join_words(&mut self.committed, &w);
                    partial = Some(String::new()); // its words are committed now
                }
                Event::Replace(w) => {
                    self.committed.clear();
                    join_words(&mut self.committed, &w);
                }
                Event::Partial { open, tail } => {
                    let mut p = String::new();
                    join_words(&mut p, &open);
                    join_words(&mut p, &tail);
                    partial = Some(p);
                }
                Event::Language(_) | Event::Eou { .. } => {}
            }
        }
        if let Some(p) = partial {
            publish(self.committed.clone(), p);
        }
    }

    /// Stops recording; returns all its audio at 16 kHz.
    fn stop(mut self) -> Vec<f32> {
        let raw = self.rec.take();
        self.resampler.push(&raw, &mut self.pcm);
        self.resampler.finish(&mut self.pcm);
        self.pcm
    }
}

/// Replaces the live text shown in the panel.
pub(crate) fn publish(committed: String, partial: String) {
    let mut p = PREVIEW.lock().unwrap();
    p.committed = committed;
    p.partial = partial;
    p.version += 1;
}

fn sound(name: &str) {
    if let Err(e) = std::process::Command::new("afplay")
        .arg(format!("/System/Library/Sounds/{name}.aiff"))
        .spawn()
    {
        log(format!("sound.error name={name} error={e}"));
    }
}

/// The recognition thread: owns the models and the dictation in progress.
pub(crate) fn worker(rx: &mpsc::Receiver<Msg>) {
    let models = match load_models() {
        Ok(m) => m,
        Err(e) => {
            log(format!("models.error {e}"));
            set_state(State::Broken);
            return;
        }
    };
    let mut live: Option<Live> = None;
    loop {
        let msg = if live.is_some() {
            match rx.recv_timeout(PUMP_EVERY) {
                Ok(m) => Some(m),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => return,
            }
        };
        match msg {
            None => {
                if let Some(l) = live.as_mut() {
                    l.pump();
                }
            }
            Some(Msg::Start) if live.is_none() => match Live::start(&models) {
                Ok(l) => {
                    sound("Tink");
                    set_state(State::Recording);
                    live = Some(l);
                }
                Err(e) => {
                    log(format!("record.error {e}"));
                    sound("Basso");
                }
            },
            Some(Msg::Cancel) => {
                if live.take().is_some() {
                    set_state(State::Idle);
                    sound("Bottle");
                }
            }
            Some(Msg::Stop) => {
                let Some(l) = live.take() else { continue };
                set_state(State::Recognizing);
                sound("Pop");
                let pcm = l.stop();
                let t = Instant::now();
                let text = transcribe(&models, &pcm);
                // the text itself is not logged: it is the user's speech
                log(format!(
                    "dictation.done audio_s={:.1} recognize_ms={} chars={}",
                    crate::audio::seconds(pcm.len()),
                    t.elapsed().as_millis(),
                    text.chars().count()
                ));
                if !text.is_empty() {
                    crate::typing::type_text(&text);
                }
                set_state(State::Idle);
            }
            Some(Msg::AskMic) if live.is_none() => match Recorder::start() {
                Ok(r) => {
                    std::thread::sleep(Duration::from_millis(300));
                    drop(r);
                }
                Err(e) => log(format!("microphone.error {e}")),
            },
            Some(Msg::Start | Msg::AskMic) => {} // already recording
        }
    }
}
