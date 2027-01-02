//! Cuts speech into pieces at pauses, so that text appears while the user still talks.

use crate::ffi::{Vad, VAD_STEP};
use crate::RATE;

/// A pause this long ends a piece. People who talk on hardly pause longer, and a piece can only be marked as one language.
const PAUSE: usize = RATE / 4;
/// A piece shorter than [`SHORT`] only ends at a longer pause. While a piece is written down no first text of the next one is made, so
/// with many short pieces the user would see nothing for seconds. It is also heard better with more words around it.
const LONG_PAUSE: usize = RATE * 4 / 5;
const SHORT: usize = RATE * 6;
/// A piece without a pause is cut when it is this long; Whisper hears at most 30 seconds at once.
const LONGEST: usize = RATE * 20;
/// The sound kept from before a voice is heard: the start of a word is softer than the rest.
const BEFORE: usize = RATE;
/// How often it looks for a voice.
const LOOK: usize = RATE / 5;
/// Less voice than this is a cough or a click, of which Whisper makes "Thank you".
const SHORTEST: usize = RATE / 5;

/// Finds a voice in sound; a trait for the tests.
pub trait Voice {
    fn voice(&mut self, sound: &[f32]) -> Vec<f32>;
}

impl Voice for Vad {
    fn voice(&mut self, sound: &[f32]) -> Vec<f32> {
        Vad::voice(self, sound)
    }
}

pub struct Cutter<V> {
    vad: V,
    sound: Vec<f32>,
    /// Samples since the last look.
    fresh: usize,
    talking: bool,
}

impl<V: Voice> Cutter<V> {
    pub fn new(vad: V) -> Self {
        Cutter { vad, sound: Vec::new(), fresh: 0, talking: false }
    }

    /// Takes the next sound; a piece when one is complete.
    pub fn feed(&mut self, sound: &[f32]) -> Option<Vec<f32>> {
        self.sound.extend_from_slice(sound);
        self.fresh += sound.len();
        if self.fresh < LOOK {
            return None;
        }
        self.fresh = 0;
        self.look()
    }

    /// Whether the last sound made it look for a voice; in between nothing worth telling changes.
    pub fn looked(&self) -> bool {
        self.fresh == 0
    }

    /// The piece that is being said, for a first text.
    pub fn current(&self) -> Option<Vec<f32>> {
        (self.talking && self.sound.len() > RATE * 4 / 5).then(|| louder(&self.sound))
    }

    /// The user stopped: what is left.
    pub fn end(&mut self) -> Option<Vec<f32>> {
        let voice = self.heard(3 * RATE);
        let talking = self.talking || voice.iter().any(|sure| *sure > 0.5);
        let rest = std::mem::take(&mut self.sound);
        (self.fresh, self.talking) = (0, false);
        if talking { self.piece(rest) } else { None }
    }

    fn heard(&mut self, last: usize) -> Vec<f32> {
        let from = self.sound.len().saturating_sub(last);
        self.vad.voice(&louder(&self.sound[from..]))
    }

    fn look(&mut self) -> Option<Vec<f32>> {
        let voice = self.heard(3 * RATE);
        let lately = |samples: usize| &voice[voice.len().saturating_sub(samples / VAD_STEP)..];
        if !self.talking {
            self.talking = lately(RATE * 3 / 10).iter().any(|sure| *sure > 0.5);
            if !self.talking && self.sound.len() > BEFORE {
                self.sound.drain(..self.sound.len() - BEFORE);
            }
            return None;
        }
        let pause = if self.sound.len() < SHORT { LONG_PAUSE } else { PAUSE };
        if !lately(pause).iter().any(|sure| *sure > 0.35) {
            self.talking = false;
            let piece = std::mem::take(&mut self.sound);
            return self.piece(piece);
        }
        if self.sound.len() > LONGEST {
            let from = self.sound.len() - 5 * RATE;
            let rest = self.sound.split_off(from + quietest(&self.sound[from..]));
            let piece = std::mem::replace(&mut self.sound, rest);
            return self.piece(piece);
        }
        None
    }

    fn piece(&mut self, sound: Vec<f32>) -> Option<Vec<f32>> {
        let sound = louder(&sound);
        let voiced = self.vad.voice(&sound).iter().filter(|sure| **sure > 0.5).count();
        (voiced * VAD_STEP >= SHORTEST).then_some(sound)
    }
}

/// `sound` at a normal volume: some microphones are very quiet.
pub fn louder(sound: &[f32]) -> Vec<f32> {
    let peak = sound.iter().fold(0f32, |peak, x| peak.max(x.abs()));
    let by = (0.7 / peak.max(0.001)).clamp(1., 60.);
    sound.iter().map(|x| x * by).collect()
}

/// The quietest moment in the middle half of `sound`, where a cut is least likely to go through a word.
pub fn quietest(sound: &[f32]) -> usize {
    let energy: Vec<f32> = sound.chunks(VAD_STEP).map(|step| step.iter().map(|x| x * x).sum()).collect();
    let around = |ix: usize| energy[ix.saturating_sub(2)..(ix + 3).min(energy.len())].iter().sum::<f32>();
    let middle = energy.len() / 4..energy.len() * 3 / 4;
    middle.min_by(|a, b| around(*a).total_cmp(&around(*b))).map_or(sound.len() / 2, |ix| ix * VAD_STEP)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes everything louder than a tenth of the peak for a voice.
    struct Loud;
    impl Voice for Loud {
        fn voice(&mut self, sound: &[f32]) -> Vec<f32> {
            sound.as_chunks::<VAD_STEP>().0.iter().map(|step| if step.iter().any(|x| x.abs() > 0.07) { 1. } else { 0. }).collect()
        }
    }

    fn sound(parts: &[(f32, f32)]) -> Vec<f32> {
        let tone = |volume: f32| move |i: usize| volume * (i as f32 * 0.3).sin();
        parts.iter().flat_map(|(seconds, volume)| (0..(seconds * RATE as f32) as usize).map(tone(*volume))).collect()
    }

    fn cut(sound: &[f32]) -> Vec<f32> {
        let mut cutter = Cutter::new(Loud);
        let mut pieces: Vec<Vec<f32>> = sound.chunks(1000).filter_map(|part| cutter.feed(part)).collect();
        pieces.extend(cutter.end());
        pieces.iter().map(|piece| (piece.len() as f32 / RATE as f32 * 10.).round() / 10.).collect()
    }

    #[test]
    fn a_pause_ends_a_piece_and_the_end_gives_the_rest() {
        let lengths = cut(&sound(&[(1., 0.), (2., 0.5), (1.1, 0.), (1.5, 0.5)]));
        assert_eq!(lengths.len(), 2, "{lengths:?}");
        assert!(lengths[0] >= 2.2, "with the sound before it: {lengths:?}");
    }

    #[test]
    fn a_short_pause_only_ends_a_piece_that_is_long_enough() {
        assert_eq!(cut(&sound(&[(1., 0.), (1.5, 0.5), (0.4, 0.), (1.5, 0.5), (0.4, 0.), (1., 0.5)])).len(), 1);
        assert_eq!(cut(&sound(&[(1., 0.), (6., 0.5), (0.5, 0.), (1.5, 0.5)])).len(), 2);
    }

    #[test]
    fn a_quiet_microphone_is_heard_as_well() {
        assert_eq!(cut(&sound(&[(0.5, 0.), (2., 0.01), (1.1, 0.), (1.5, 0.01)])).len(), 2);
    }

    #[test]
    fn silence_and_a_click_give_nothing() {
        assert!(cut(&sound(&[(5., 0.)])).is_empty());
        assert!(cut(&sound(&[(1., 0.), (0.05, 0.5), (2., 0.)])).is_empty());
    }

    #[test]
    fn long_speech_is_cut_at_its_quietest_moment_and_nothing_is_lost() {
        let all = sound(&[(17.5, 0.5), (0.15, 0.1), (8., 0.5)]);
        let lengths = cut(&all);
        assert_eq!(lengths.len(), 2, "{lengths:?}");
        assert!((17.4..17.8).contains(&lengths[0]), "{lengths:?}");
        assert!((lengths.iter().sum::<f32>() - all.len() as f32 / RATE as f32).abs() < 0.2);
    }
}
