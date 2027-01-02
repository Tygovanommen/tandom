//! Dictating: the microphone, the process that turns its sound into text (`tandom_whisper`), and the download of the model.
//! One for the whole app ([`Dictation::shared`]); the input it writes in is the agent panel's (`claude_panel/dictate.rs`).
//!
//! The process starts when the user begins to talk and ends [`KEEP`] after the last time, which gives its 800 MB back.
//! What is said while the model still loads is not lost: it waits in the pipe.
//!
//! Testing hook: with `TANDOM_DICTATION_SOUND` set to a file of raw `f32` at 16 kHz, that is played instead of the microphone.

use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use block2::RcBlock;
use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use gpui_kit::{App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Global, Task, WeakEntity};
use objc2::runtime::Bool;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_foundation::{NSBundle, NSLocale, NSString};
use tandom_core::dictation::{self, DictationSettings};
use tandom_whisper::protocol::{Answer, Ask, Start, ARG};
use tandom_whisper::RATE;

/// How long the model stays in memory after the last time.
const KEEP: Duration = Duration::from_secs(3 * 60);

/// Where the user turns the microphone on for an app that was refused it.
pub const PRIVACY_SETTINGS: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";

#[derive(Debug, Clone, PartialEq)]
pub enum Model {
    Missing,
    /// How far, from 0 to 1.
    Downloading(f32),
    Here,
    Failed(String),
}

/// What happens to recording `id`.
pub enum DictationEvent {
    /// The microphone with this name is on.
    Listening { id: u64, microphone: String },
    /// The text so far of what is being said; the next one replaces it.
    Draft { id: u64, text: String },
    /// A piece of the text that stays.
    Text { id: u64, text: String },
    /// All of it is written down.
    Done { id: u64 },
    /// `refused`: macOS does not let Tandom use the microphone.
    Failed { id: u64, why: String, refused: bool },
    /// The model can be used from now on.
    Installed,
}

pub struct Dictation {
    pub model: Model,
    /// The names of the microphones, and of the one the Mac uses.
    pub microphones: Vec<String>,
    pub usual: Option<String>,
    process: Option<Process>,
    /// Its model is loaded; that takes some seconds, in which what is said waits.
    pub ready: bool,
    microphone: Option<Microphone>,
    /// The recording that runs, until its text is complete.
    current: Option<u64>,
    last: u64,
    stop_download: Arc<AtomicBool>,
    /// Starting the microphone; dropped when the recording ends first.
    starting: Option<Task<()>>,
    /// Ends the process when it is not used.
    idle: Option<Task<()>>,
}

impl EventEmitter<DictationEvent> for Dictation {}

/// The keys that start it, for the tooltip of the button; `keys.rs` keeps it up to date.
pub struct Key(pub gpui_kit::SharedString);
impl Global for Key {}

struct Shared(Entity<Dictation>);
impl Global for Shared {}

impl Dictation {
    pub fn shared(cx: &mut App) -> Entity<Dictation> {
        if let Some(shared) = cx.try_global::<Shared>() {
            return shared.0.clone();
        }
        let dictation = cx.new(|_| Dictation {
            model: if dictation::models().is_some() { Model::Here } else { Model::Missing },
            microphones: Vec::new(),
            usual: None,
            process: None,
            ready: false,
            microphone: None,
            current: None,
            last: 0,
            stop_download: Arc::default(),
            starting: None,
            idle: None,
        });
        cx.set_global(Shared(dictation.clone()));
        dictation
    }

    // -- the model -----------------------------------------------------------------------------

    pub fn download(&mut self, cx: &mut Context<Self>) {
        if matches!(self.model, Model::Downloading(_) | Model::Here) {
            return;
        }
        self.model = Model::Downloading(0.);
        self.stop_download = Arc::default();
        let stop = self.stop_download.clone();
        let (say, progress) = async_channel::unbounded();
        let done = cx.background_spawn(async move {
            dictation::download(&stop, |part| {
                let _ = say.try_send(part);
            })
        });
        cx.spawn(async move |this, cx| {
            while let Ok(part) = progress.recv().await {
                this.update(cx, |this, cx| {
                    this.model = Model::Downloading(part);
                    cx.notify();
                })
                .ok();
            }
            let done = done.await;
            this.update(cx, |this, cx| {
                this.model = match done {
                    Ok(true) => Model::Here,
                    Ok(false) => Model::Missing,
                    Err(why) => Model::Failed(why),
                };
                if this.model == Model::Here {
                    cx.emit(DictationEvent::Installed);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn stop_download(&mut self) {
        self.stop_download.store(true, Ordering::Relaxed);
    }

    /// Deletes the model.
    pub fn remove(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.current {
            self.fail(id, "Dictation was removed.".into(), false, cx);
        }
        (self.process, self.idle) = (None, None);
        self.model = match dictation::remove() {
            Ok(()) => Model::Missing,
            Err(why) => Model::Failed(why),
        };
        cx.notify();
    }

    /// Looks which microphones there are; one may have been plugged in since.
    pub fn find_microphones(&mut self, cx: &mut Context<Self>) {
        let found = cx.background_spawn(async { microphones() });
        cx.spawn(async move |this, cx| {
            let (names, usual) = found.await;
            this.update(cx, |this, cx| {
                if (&this.microphones, &this.usual) != (&names, &usual) {
                    (this.microphones, this.usual) = (names, usual);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    // -- a recording ---------------------------------------------------------------------------

    /// Starts to listen; what comes of it is told in [`DictationEvent`]s with the number this gives.
    pub fn start(&mut self, settings: &DictationSettings, cx: &mut Context<Self>) -> u64 {
        if let Some(id) = self.current {
            self.stop(id);
            cx.emit(DictationEvent::Done { id });
        }
        self.last += 1;
        let id = self.last;
        self.current = Some(id);
        self.idle = None;
        self.find_microphones(cx);
        let start = Start { id, languages: settings.spoken(&system_languages()), words: settings.vocabulary() };
        let name = settings.microphone.clone();
        self.starting = Some(cx.spawn(async move |this, cx| {
            let allowed = allowed().await;
            this.update(cx, |this, cx| match allowed {
                Ok(()) => this.listen(start, name, cx),
                Err((why, refused)) => this.fail(id, why, refused, cx),
            })
            .ok();
        }));
        id
    }

    fn listen(&mut self, start: Start, microphone: Option<String>, cx: &mut Context<Self>) {
        let id = start.id;
        if self.process.is_none() {
            match Process::start(cx) {
                Ok(process) => (self.process, self.ready) = (Some(process), false),
                Err(why) => return self.fail(id, why, false, cx),
            }
        }
        if let Some(process) = &self.process {
            let _ = process.ask.send(Ask::Start(start));
        }
        self.open_microphone(id, microphone, cx);
    }

    fn open_microphone(&mut self, id: u64, name: Option<String>, cx: &mut Context<Self>) {
        // the old one first: some headsets are only one thing at a time
        self.microphone = None;
        let Some(ask) = self.process.as_ref().map(|process| process.ask.clone()) else { return };
        let (microphone, heard) = Microphone::open(name, move |sound| drop(ask.send(Ask::Sound(sound))));
        self.microphone = Some(microphone);
        self.starting = Some(cx.spawn(async move |this, cx| {
            while let Ok(news) = heard.recv().await {
                this.update(cx, |this, cx| match news {
                    _ if this.current != Some(id) => {}
                    Ok(microphone) => cx.emit(DictationEvent::Listening { id, microphone }),
                    Err(why) => this.fail(id, why, false, cx),
                })
                .ok();
            }
        }));
    }

    /// Goes on with another microphone.
    pub fn switch_microphone(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if let Some(id) = self.current.filter(|_| self.microphone.is_some()) {
            self.open_microphone(id, name, cx);
        }
    }

    /// The user is done talking: the last text comes, then [`DictationEvent::Done`].
    pub fn finish(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.current != Some(id) {
            return;
        }
        (self.microphone, self.starting) = (None, None);
        match &self.process {
            Some(process) => drop(process.ask.send(Ask::End)),
            // it was still waiting for permission
            None => self.done(id, cx),
        }
    }

    /// Forgets recording `id`.
    pub fn cancel(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.current == Some(id) {
            self.stop(id);
            self.rest(cx);
        }
    }

    fn stop(&mut self, id: u64) {
        if self.current == Some(id) {
            (self.microphone, self.starting, self.current) = (None, None, None);
            if let Some(process) = &self.process {
                let _ = process.ask.send(Ask::Cancel);
            }
        }
    }

    fn done(&mut self, id: u64, cx: &mut Context<Self>) {
        self.current = None;
        cx.emit(DictationEvent::Done { id });
        self.rest(cx);
    }

    fn fail(&mut self, id: u64, why: String, refused: bool, cx: &mut Context<Self>) {
        self.stop(id);
        tandom_core::log::warn(&format!("dictation: {why}"));
        cx.emit(DictationEvent::Failed { id, why, refused });
        self.rest(cx);
    }

    /// Nobody talks: the process may go in a while.
    fn rest(&mut self, cx: &mut Context<Self>) {
        self.idle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEEP).await;
            this.update(cx, |this, _| {
                if this.current.is_none() {
                    this.process = None;
                }
            })
            .ok();
        }));
    }

    /// How loud it is now, from 0 to 1.
    pub fn level(&self) -> f32 {
        self.microphone.as_ref().map_or(0., Microphone::level)
    }

    fn answered(&mut self, answer: Answer, cx: &mut Context<Self>) {
        match answer {
            Answer::Ready => {
                self.ready = true;
                cx.notify();
            }
            Answer::Draft { id, text } if self.current == Some(id) => cx.emit(DictationEvent::Draft { id, text }),
            Answer::Text { id, text } if self.current == Some(id) => cx.emit(DictationEvent::Text { id, text }),
            Answer::Done { id } if self.current == Some(id) => self.done(id, cx),
            Answer::Failed { why } => self.ended(why, cx),
            // of a recording that was cancelled
            Answer::Draft { .. } | Answer::Text { .. } | Answer::Done { .. } => {}
        }
    }

    /// The process is gone.
    fn ended(&mut self, why: String, cx: &mut Context<Self>) {
        self.process = None;
        if let Some(id) = self.current {
            self.fail(id, why, false, cx);
        }
    }
}

/// The dictation process. Dropping it closes its stdin, and with that it stops.
struct Process {
    ask: mpsc::Sender<Ask>,
    _answers: Task<()>,
}

impl Process {
    fn start(cx: &mut Context<Dictation>) -> Result<Process, String> {
        let models = dictation::models().ok_or("The speech model is not there any more. Download it again in Settings → Dictation.")?;
        let program = std::env::current_exe().map_err(|e| format!("Could not start dictation: {e}"))?;
        let mut child = Command::new(program)
            .arg(ARG)
            .args(models)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not start dictation: {e}"))?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("Could not start dictation.".into());
        };
        let (ask, asked) = mpsc::channel::<Ask>();
        let (answer, answers) = async_channel::unbounded();
        let thread = |name: &str| std::thread::Builder::new().name(name.into());
        let failed = |e| format!("Could not start dictation: {e}");
        thread("dictation-ask").spawn(move || while asked.recv().is_ok_and(|ask| ask.write(&mut stdin).is_ok()) {}).map_err(failed)?;
        thread("dictation-answers")
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Ok(said) = serde_json::from_str(&line) {
                        let _ = answer.send_blocking(said);
                    }
                }
                let _ = child.wait();
            })
            .map_err(failed)?;
        let answers = cx.spawn(async move |this: WeakEntity<Dictation>, cx: &mut AsyncApp| {
            while let Ok(answer) = answers.recv().await {
                this.update(cx, |this, cx| this.answered(answer, cx)).ok();
            }
            this.update(cx, |this, cx| this.ended("Dictation stopped unexpectedly. Try again.".into(), cx)).ok();
        });
        Ok(Process { ask, _answers: answers })
    }
}

/// The argument and files the program was started with to be the dictation process, or `None`.
pub fn as_process(mut args: impl Iterator<Item = OsString>) -> Option<i32> {
    args.next().filter(|arg| arg == ARG).map(|_| tandom_whisper::run(args))
}

// -- the microphone --------------------------------------------------------------------------------

/// A microphone that is on. It lives on a thread of its own: opening a wireless one can take seconds.
pub struct Microphone {
    /// Closed when this is dropped, which ends the thread.
    _on: mpsc::Sender<()>,
    level: Arc<AtomicU32>,
}

impl Microphone {
    /// Gives the sound to `sink` at 16 kHz. The channel tells the name of the microphone once it is on, and what goes wrong.
    pub fn open(name: Option<String>, mut sink: impl FnMut(Vec<f32>) + Send + 'static) -> (Microphone, async_channel::Receiver<Result<String, String>>) {
        let (on, off) = mpsc::channel::<()>();
        let (say, news) = async_channel::unbounded();
        let level = Arc::new(AtomicU32::new(0));
        let meter = level.clone();
        let sink = move |sound: Vec<f32>| {
            let power = sound.iter().map(|x| x * x).sum::<f32>() / sound.len().max(1) as f32;
            meter.store(loudness(power).to_bits(), Ordering::Relaxed);
            sink(sound);
        };
        let failed = say.clone();
        let thread = std::thread::Builder::new().name("dictation-microphone".into()).spawn(move || {
            if let Some(file) = std::env::var_os("TANDOM_DICTATION_SOUND") {
                return play(&file, sink, &say, &off);
            }
            match open_device(name.as_deref(), sink, say.clone()) {
                Ok((stream, name)) => {
                    let _ = say.send_blocking(Ok(name));
                    let _ = off.recv();
                    drop(stream);
                }
                Err(why) => drop(say.send_blocking(Err(why))),
            }
        });
        if let Err(e) = thread {
            let _ = failed.try_send(Err(format!("The microphone could not be used: {e}")));
        }
        (Microphone { _on: on, level }, news)
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }
}

/// The power of sound as the ear hears it, from 0 (a quiet room) to 1.
fn loudness(power: f32) -> f32 {
    ((10. * power.max(1e-10).log10() + 55.) / 40.).clamp(0., 1.)
}

type News = async_channel::Sender<Result<String, String>>;

fn open_device(name: Option<&str>, mut sink: impl FnMut(Vec<f32>) + Send + 'static, say: News) -> Result<(cpal::Stream, String), String> {
    let host = cpal::default_host();
    let called = |device: &cpal::Device| device.description().map(|about| about.name().to_string()).unwrap_or_default();
    // the chosen one may not be plugged in now
    let chosen = name.and_then(|name| host.input_devices().ok()?.find(|device| called(device) == name));
    let device = chosen.or_else(|| host.default_input_device()).ok_or("No microphone was found.")?;
    let wrong = |e: cpal::Error| format!("The microphone could not be used: {e}");
    let config = device.default_input_config().map_err(wrong)?;
    let channels = usize::from(config.channels().max(1));
    let mut resampler = Resampler::new(config.sample_rate() as usize);
    let lost = move |e: cpal::Error| {
        if matches!(e.kind(), cpal::ErrorKind::DeviceNotAvailable) {
            let _ = say.try_send(Err("The microphone was disconnected.".into()));
        }
    };
    // (on macOS every microphone gives `f32`, whatever it is inside)
    let stream = device
        .build_input_stream(
            config.into(),
            move |sound: &[f32], _: &_| {
                let one: Vec<f32> = sound.chunks_exact(channels).map(|frame| frame.iter().sum::<f32>() / channels as f32).collect();
                sink(resampler.feed(&one));
            },
            lost,
            None,
        )
        .map_err(wrong)?;
    stream.play().map_err(wrong)?;
    Ok((stream, called(&device)))
}

/// For tests: a file instead of a microphone, as fast as it was said.
fn play(file: &OsString, mut sink: impl FnMut(Vec<f32>), say: &News, off: &mpsc::Receiver<()>) {
    let sound: Vec<f32> = std::fs::read(file).unwrap_or_default().as_chunks().0.iter().map(|x| f32::from_le_bytes(*x)).collect();
    let _ = say.send_blocking(Ok("Test sound".into()));
    for part in sound.chunks(RATE / 20).map(<[f32]>::to_vec).chain(std::iter::repeat_with(|| vec![0.; RATE / 20])) {
        sink(part);
        if off.recv_timeout(Duration::from_millis(50)) != Err(mpsc::RecvTimeoutError::Timeout) {
            return;
        }
    }
}

/// The names of the microphones, and of the one the Mac uses.
fn microphones() -> (Vec<String>, Option<String>) {
    let host = cpal::default_host();
    let called = |device: cpal::Device| device.description().ok().map(|about| about.name().to_string());
    let mut names: Vec<String> = host.input_devices().map(|all| all.filter_map(called).collect()).unwrap_or_default();
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup();
    (names, host.default_input_device().and_then(called))
}

/// Brings sound down to 16 kHz. What is too high for that is filtered out first, or it would come back as noise.
struct Resampler {
    /// Samples of the microphone per sample of ours.
    step: f64,
    /// The filter reaches this many samples to both sides.
    reach: usize,
    sound: Vec<f32>,
    /// Where in `sound` the next sample is taken.
    at: f64,
}

impl Resampler {
    fn new(rate: usize) -> Self {
        let step = rate as f64 / RATE as f64;
        let reach = (12. * step.max(1.)).ceil() as usize;
        Resampler { step, reach, sound: vec![0.; reach], at: reach as f64 }
    }

    fn feed(&mut self, sound: &[f32]) -> Vec<f32> {
        if self.step == 1. {
            return sound.to_vec();
        }
        self.sound.extend_from_slice(sound);
        // the part of the microphone's range that is kept
        let keep = (1. / self.step).min(1.) * 0.94;
        let mut out = Vec::with_capacity((sound.len() as f64 / self.step) as usize + 1);
        while (self.at as usize) + self.reach + 1 < self.sound.len() {
            let middle = self.at as usize;
            let (mut sum, mut weights) = (0., 0.);
            for ix in middle - self.reach..=middle + self.reach {
                let off = ix as f64 - self.at;
                let x = std::f64::consts::PI * off * keep;
                let sinc = if x.abs() < 1e-9 { 1. } else { x.sin() / x };
                let window = 0.5 + 0.5 * (std::f64::consts::PI * off / (self.reach as f64 + 1.)).cos();
                sum += f64::from(self.sound[ix]) * sinc * window;
                weights += sinc * window;
            }
            out.push((sum / weights) as f32);
            self.at += self.step;
        }
        let past = (self.at as usize).saturating_sub(self.reach).min(self.sound.len());
        self.sound.drain(..past);
        self.at -= past as f64;
        out
    }
}

// -- macOS -----------------------------------------------------------------------------------------

/// Whether the microphone may be used; macOS asks the user the first time. Else why not, and whether the user refused it.
pub async fn allowed() -> Result<(), (String, bool)> {
    const REFUSED: &str = "macOS does not let Tandom use the microphone.";
    if std::env::var_os("TANDOM_DICTATION_SOUND").is_some() {
        return Ok(());
    }
    // macOS ends a program that asks without this text in its Info.plist
    let explained = NSBundle::mainBundle().objectForInfoDictionaryKey(&NSString::from_str("NSMicrophoneUsageDescription")).is_some();
    if !explained {
        return Err(("Dictation does not work with cargo run. Start Tandom with scripts/dev-macos.sh instead.".into(), false));
    }
    // SAFETY: a constant of the framework, and calls that may come from any thread.
    let Some(audio) = (unsafe { AVMediaTypeAudio }) else { return Err(("This Mac has no microphone support.".into(), false)) };
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) } {
        AVAuthorizationStatus::Authorized => return Ok(()),
        AVAuthorizationStatus::NotDetermined => {}
        _ => return Err((REFUSED.into(), true)),
    }
    let (say, answer) = async_channel::bounded(1);
    let answered = RcBlock::new(move |yes: Bool| {
        let _ = say.try_send(yes.as_bool());
    });
    // SAFETY: the block is copied by the framework, and only uses a channel.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &answered) };
    drop(answered);
    if answer.recv().await.unwrap_or(false) { Ok(()) } else { Err((REFUSED.into(), true)) }
}

/// The languages of the computer, the preferred one first: "nl-NL".
pub fn system_languages() -> Vec<String> {
    NSLocale::preferredLanguages().iter().map(|tag| tag.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hertz: f64, rate: usize, seconds: f64) -> Vec<f32> {
        (0..(rate as f64 * seconds) as usize).map(|ix| (ix as f64 / rate as f64 * hertz * std::f64::consts::TAU).sin() as f32 * 0.5).collect()
    }

    fn resample(sound: &[f32], rate: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(rate);
        sound.chunks(441).flat_map(|part| resampler.feed(part)).collect()
    }

    fn power(sound: &[f32]) -> f32 {
        sound.iter().map(|x| x * x).sum::<f32>() / sound.len() as f32
    }

    #[test]
    fn a_voice_keeps_its_pitch_and_length_at_every_rate() {
        for rate in [8_000, 16_000, 24_000, 44_100, 48_000, 96_000] {
            let out = resample(&tone(1000., rate, 1.), rate);
            assert!((out.len() as i64 - RATE as i64).abs() < 64, "{rate}: {}", out.len());
            let crossings = out.windows(2).filter(|pair| pair[0] < 0. && pair[1] >= 0.).count();
            assert!((985..=1002).contains(&crossings), "{rate}: {crossings}");
            assert!((power(&out[200..]) - 0.125).abs() < 0.01, "{rate}: {}", power(&out[200..]));
        }
    }

    #[test]
    fn what_is_too_high_does_not_come_back_as_noise() {
        let out = resample(&tone(12_000., 48_000, 0.5), 48_000);
        assert!(power(&out[200..]) < 1e-4, "{}", power(&out[200..]));
    }

    #[test]
    fn the_level_goes_from_a_quiet_room_to_a_loud_voice() {
        assert_eq!(loudness(0.), 0.);
        assert!(loudness(power(&vec![0.01; 100])) > 0.2);
        assert_eq!(loudness(0.2), 1.);
    }
}
