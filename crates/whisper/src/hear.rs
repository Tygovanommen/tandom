//! Turns a piece of speech into text, and catches what Whisper gets wrong by itself.

use std::ffi::CString;

use crate::cut::{louder, quietest};
use crate::ffi::Model;
use crate::RATE;

/// How much sound the encoder looks at: 30 seconds.
const WHOLE: i32 = 1500;
/// Half of that takes half the time. As good for what fits in it, and the least with which it does not make things up.
const HALF: i32 = 768;
/// What Whisper makes of noise, learned from subtitles.
const MADE_UP: [&str; 8] =
    ["thank you", "thanks for watching", "thank you for watching", "you", "bye", "bedankt voor het kijken", "ondertiteld door de amara.org gemeenschap", "ondertiteling door"];

pub struct Hearer {
    model: Model,
    languages: Vec<CString>,
    words: CString,
    /// The fullest first text of the piece that is being said.
    draft: String,
}

impl Hearer {
    pub fn new(model: Model) -> Self {
        Hearer { model, languages: vec![c"en".into()], words: CString::default(), draft: String::new() }
    }

    pub fn start(&mut self, languages: &[String], words: &str) {
        self.languages = languages.iter().filter_map(|code| CString::new(code.as_str()).ok()).collect();
        if self.languages.is_empty() {
            self.languages.push(c"en".into());
        }
        self.words = CString::new(words.replace('\0', "")).unwrap_or_default();
        self.draft.clear();
    }

    /// A first text, while the user still talks.
    pub fn draft(&mut self, sound: &[f32]) -> String {
        let text = self.model.hear(sound, window(sound), &self.languages, &self.words).unwrap_or_default();
        if !cut_short(&text, &self.draft) {
            self.draft = text;
        }
        self.draft.clone()
    }

    /// The text of a complete piece.
    pub fn text(&mut self, sound: &[f32]) -> String {
        let text = self.whole(sound, 0);
        let draft = std::mem::take(&mut self.draft);
        let text = if cut_short(&text, &draft) { draft } else { text };
        if made_up(&text, sound.len()) { String::new() } else { text }
    }

    /// Whisper now and then leaves out sentences, mostly where the language changes. The text is then too
    /// short for the time it took to say: both halves are heard again on their own.
    fn whole(&mut self, sound: &[f32], depth: u8) -> String {
        let text = self.model.hear(sound, window(sound), &self.languages, &self.words).unwrap_or_default();
        if depth == 2 || !too_short(&text, sound.len()) {
            return text;
        }
        let (first, second) = sound.split_at(quietest(sound));
        let halves = [self.whole(&louder(first), depth + 1), self.whole(&louder(second), depth + 1)].join(" ");
        if halves.trim().len() > text.len() { halves.trim().to_string() } else { text }
    }
}

/// The least that is enough for `sound`.
fn window(sound: &[f32]) -> i32 {
    if sound.len() < RATE * 14 { HALF } else { WHOLE }
}

/// People say 12 to 18 characters a second.
fn too_short(text: &str, samples: usize) -> bool {
    samples > 5 * RATE && text.chars().count() * RATE < 9 * samples
}

/// Whether `text` lost much of what an earlier look at the same piece heard.
fn cut_short(text: &str, draft: &str) -> bool {
    text.chars().count() * 10 < draft.chars().count() * 6
}

fn made_up(text: &str, samples: usize) -> bool {
    let bare = text.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    bare.is_empty() || samples < 2 * RATE && MADE_UP.contains(&bare.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_that_lost_a_sentence_is_noticed() {
        let lost = "Ik denk dat we een index in de database missen. Kun je dat uitzoeken zonder iets aan te passen?";
        assert!(too_short(lost, 156 * RATE / 10));
        assert!(!too_short(lost, 7 * RATE));
        assert!(!too_short("Ja.", 2 * RATE), "a short answer with a pause around it");
        assert!(cut_short("En 288", "Ik weet ook niet of ik nu Nederlands en Engels"));
        assert!(!cut_short("Ik weet het niet.", "Ik weet het niet meer."));
    }

    #[test]
    fn what_whisper_makes_of_noise_is_left_out() {
        assert!(made_up("Thank you.", RATE));
        assert!(made_up(" ... ", 8 * RATE));
        assert!(!made_up("Thank you.", 3 * RATE));
        assert!(!made_up("Open a pull request.", RATE));
    }
}
