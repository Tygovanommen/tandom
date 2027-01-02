//! Plays a sound file (raw `f32`, 16 kHz, one channel) to the dictation process at the speed it was said, and prints the texts.
//! `cargo run -p tandom_whisper --example dictate -- <model> <vad> <sound.f32> <languages> [words]`

#[cfg(target_os = "macos")]
fn main() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tandom_whisper::protocol::{Answer, Ask, Start, ARG};
    use tandom_whisper::RATE;

    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == ARG) {
        std::process::exit(tandom_whisper::run(args.into_iter().skip(1)));
    }
    let text = |ix: usize| args.get(ix).map(|arg| arg.to_string_lossy().into_owned()).unwrap_or_default();
    let sound: Vec<f32> = std::fs::read(&args[2]).unwrap().as_chunks().0.iter().map(|x| f32::from_le_bytes(*x)).collect();
    let started = Instant::now();
    let mut child = Command::new(std::env::current_exe().unwrap()).arg(ARG).args(&args[..2]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok);
    println!("{} after {:.1?}", lines.next().unwrap_or_default(), started.elapsed());
    let start = Instant::now();
    let printer = std::thread::spawn(move || {
        for line in lines {
            println!("{:5.1} {line}", start.elapsed().as_secs_f32());
            if let Ok(Answer::Done { .. }) = serde_json::from_str(&line) {
                return;
            }
        }
    });
    Ask::Start(Start { id: 1, languages: text(3).split(',').map(str::to_string).collect(), words: text(4) }).write(&mut stdin).unwrap();
    // as often as a microphone gives some: every 10 ms
    for (ix, part) in sound.chunks(RATE / 100).enumerate() {
        Ask::Sound(part.to_vec()).write(&mut stdin).unwrap();
        std::thread::sleep((start + Duration::from_millis(10 * (ix as u64 + 1))).saturating_duration_since(Instant::now()));
    }
    println!("{:5.1} stopped talking", start.elapsed().as_secs_f32());
    Ask::End.write(&mut stdin).unwrap();
    printer.join().unwrap();
    drop(stdin);
    println!("ended with {}", child.wait().unwrap());
}

#[cfg(not(target_os = "macos"))]
fn main() {}
