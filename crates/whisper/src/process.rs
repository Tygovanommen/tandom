//! The dictation process: one thread takes the sound and cuts it, one turns the pieces into text.

use std::ffi::OsString;
use std::io::{self, BufReader, Write};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::cut::Cutter;
use crate::ffi::{Model, Vad};
use crate::hear::Hearer;
use crate::protocol::{Answer, Ask, Start};

enum Work {
    Start(Start),
    Piece(Vec<f32>),
    End,
    Cancel,
}

/// The piece being said, with a number that changes when another begins.
type Current = Arc<Mutex<(u64, Option<Vec<f32>>)>>;

/// Runs until stdin closes, which it does when Tandom stops. `args`: the files of the speech model and of the one that finds a voice.
pub fn run(args: impl Iterator<Item = OsString>) -> i32 {
    let files: Vec<OsString> = args.collect();
    let [model, vad] = files.as_slice() else { return 2 };
    let Some(vad) = Vad::load(Path::new(vad)) else {
        say(&Answer::Failed { why: "The model that finds a voice could not be read.".into() });
        return 1;
    };
    let current: Current = Arc::default();
    let (work, todo) = mpsc::channel();
    let writer = std::thread::spawn({
        let (model, current) = (model.clone(), current.clone());
        move || write_down(Path::new(&model), &todo, &current)
    });
    take_sound(Cutter::new(vad), &work, &current);
    drop(work);
    // it frees the model on its way out
    writer.join().unwrap_or(1)
}

fn take_sound(mut cutter: Cutter<Vad>, work: &mpsc::Sender<Work>, current: &Current) {
    let mut from = BufReader::new(io::stdin().lock());
    while let Ok(ask) = Ask::read(&mut from) {
        let (piece, then) = match ask {
            Ask::Start(start) => {
                cutter.end();
                (None, Some(Work::Start(start)))
            }
            Ask::Sound(sound) => (cutter.feed(&sound), None),
            Ask::End => (cutter.end(), Some(Work::End)),
            Ask::Cancel => {
                cutter.end();
                (None, Some(Work::Cancel))
            }
        };
        if cutter.looked() || then.is_some() {
            let mut current = current.lock().unwrap();
            current.0 += u64::from(piece.is_some() || then.is_some());
            current.1 = cutter.current();
        }
        if piece.map(Work::Piece).into_iter().chain(then).any(|next| work.send(next).is_err()) {
            return;
        }
    }
}

fn write_down(model: &Path, todo: &mpsc::Receiver<Work>, current: &Current) -> i32 {
    let Some(model) = Model::load(model) else {
        say(&Answer::Failed { why: "The speech model could not be read.".into() });
        return 1;
    };
    let mut hearer = Hearer::new(model);
    say(&Answer::Ready);
    let mut id = None;
    // The length of the last piece a first text was made of: no second one of the same sound.
    let mut seen = (0, 0);
    loop {
        match todo.recv_timeout(Duration::from_millis(60)) {
            Ok(Work::Start(start)) => {
                hearer.start(&start.languages, &start.words);
                id = Some(start.id);
            }
            Ok(Work::Cancel) => id = None,
            Ok(Work::Piece(sound)) => {
                if let Some(id) = id {
                    say(&Answer::Text { id, text: hearer.text(&sound) });
                }
            }
            Ok(Work::End) => {
                if let Some(id) = id.take() {
                    say(&Answer::Done { id });
                }
            }
            Err(RecvTimeoutError::Disconnected) => return 0,
            Err(RecvTimeoutError::Timeout) => {
                let (number, sound) = current.lock().unwrap().clone();
                let (Some(id), Some(sound)) = (id, sound) else { continue };
                if (number, sound.len()) == seen {
                    continue;
                }
                seen = (number, sound.len());
                let text = hearer.draft(&sound);
                // the piece can be complete by now: its final text comes next
                if current.lock().unwrap().0 == number && !text.is_empty() {
                    say(&Answer::Draft { id, text });
                }
            }
        }
    }
}

fn say(answer: &Answer) {
    let mut line = serde_json::to_vec(answer).unwrap_or_default();
    line.push(b'\n');
    let mut out = io::stdout().lock();
    let _ = out.write_all(&line).and_then(|()| out.flush());
}
