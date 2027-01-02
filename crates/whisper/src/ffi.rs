//! The little Tandom needs of whisper.cpp, made safe. The functions come from the package `whisper-rs-sys`.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use std::ptr::{null_mut, NonNull};

use whisper_rs_sys::*;

const THREADS: c_int = 4;
/// Whisper wants a little over a second.
const LEAST: usize = 17_600;
/// How much more likely than the others English has to be: 19 times, e^2.94.
const SURELY: f32 = 2.94;

fn c_path(path: &Path) -> Option<CString> {
    CString::new(path.to_str()?).ok()
}

/// whisper.cpp tells a lot on stderr by itself.
unsafe extern "C" fn quiet(_: ggml_log_level, _: *const c_char, _: *mut c_void) {}

unsafe extern "C" fn stop(_: *mut whisper_context, _: *mut whisper_state, _: *mut c_void) -> bool {
    false
}

/// The speech model.
pub struct Model {
    ctx: NonNull<whisper_context>,
    /// How much sound the encoder looks at now; 1500 is 30 seconds.
    window: i32,
}

// SAFETY: it is used by one thread at a time (`&mut self`), and is not tied to the one that made it.
unsafe impl Send for Model {}

impl Model {
    pub fn load(path: &Path) -> Option<Model> {
        let path = c_path(path)?;
        // SAFETY: a valid C string; null is an error.
        let ctx = unsafe {
            whisper_log_set(Some(quiet), null_mut());
            let mut params = whisper_context_default_params();
            (params.use_gpu, params.flash_attn) = (true, true);
            whisper_init_from_file_with_params(path.as_ptr(), params)
        };
        NonNull::new(ctx).map(|ctx| Model { ctx, window: -1 })
    }

    /// The text of `sound`, in the likeliest of `languages` (codes Whisper knows, at least one). With more than one, English has to be
    /// almost certain: marked English, Whisper translates what is said in another language, but marked as the other language it leaves
    /// English as it is.
    pub fn hear(&mut self, sound: &[f32], window: i32, languages: &[CString], words: &CStr) -> Option<String> {
        let mut padded = sound.to_vec();
        padded.resize(sound.len().max(LEAST), 0.);
        self.set_window(window);
        let ctx = self.ctx.as_ptr();
        // SAFETY: `ctx` is valid as long as `self`, and the sound for the length given with it.
        unsafe {
            if whisper_pcm_to_mel(ctx, padded.as_ptr(), padded.len() as c_int, THREADS) != 0 || whisper_encode(ctx, 0, THREADS) != 0 {
                return None;
            }
        }
        let language = self.likeliest(languages)?;
        // SAFETY: as above; `words` and `language` are valid C strings.
        let (mut prompt, end, longest) = unsafe {
            let mut tokens = vec![0; 200];
            let count = if words.is_empty() { 0 } else { whisper_tokenize(ctx, words.as_ptr(), tokens.as_mut_ptr(), tokens.len() as c_int) };
            tokens.truncate(usize::try_from(count).unwrap_or(0));
            let mut prompt = Vec::new();
            if !tokens.is_empty() {
                prompt.push(whisper_token_prev(ctx));
                prompt.append(&mut tokens);
            }
            prompt.extend([whisper_token_sot(ctx), whisper_token_lang(ctx, whisper_lang_id(language.as_ptr())), whisper_token_transcribe(ctx), whisper_token_not(ctx)]);
            (prompt, whisper_token_eot(ctx), whisper_n_text_ctx(ctx))
        };

        let (mut said, mut text) = (Vec::new(), Vec::new());
        let mut past = 0;
        // nobody says more than ten tokens a second
        for _ in 0..sound.len() / 1600 + 16 {
            let logits = self.decode(&prompt, past)?;
            past += prompt.len() as c_int;
            // the tokens under `end` are text; the ones above it are marks
            let best = (0..=end).fold(0, |best, token| if logits[token as usize] > logits[best as usize] { token } else { best });
            if best == end || past >= longest {
                break;
            }
            said.push(best);
            if repeats(&said) {
                return self.careful(&padded, language);
            }
            // SAFETY: a token of this model; the text lives as long as the model.
            text.extend_from_slice(unsafe { CStr::from_ptr(whisper_token_to_str(ctx, best)) }.to_bytes());
            prompt = vec![best];
        }
        Some(String::from_utf8_lossy(&text).trim().to_string())
    }

    /// How likely every token is after `tokens`, which come after the first `past`.
    fn decode(&mut self, tokens: &[whisper_token], past: c_int) -> Option<&[f32]> {
        let ctx = self.ctx.as_ptr();
        // SAFETY: there is a row of a value per token of the vocabulary for each of `tokens`, until the next call, which needs `&mut self`.
        unsafe {
            if whisper_decode(ctx, tokens.as_ptr(), tokens.len() as c_int, past, THREADS) != 0 {
                return None;
            }
            let row = whisper_n_vocab(ctx) as usize;
            Some(std::slice::from_raw_parts(whisper_get_logits(ctx).add((tokens.len() - 1) * row), row))
        }
    }

    fn likeliest<'a>(&mut self, languages: &'a [CString]) -> Option<&'a CStr> {
        let first = languages.first()?;
        if languages.len() == 1 {
            return Some(first);
        }
        let ctx = self.ctx.as_ptr();
        // SAFETY: valid C strings and model. A language Whisper does not know is left out.
        let known: Vec<(&CStr, usize)> = unsafe {
            let id = |code: &CString| whisper_lang_id(code.as_ptr());
            languages.iter().filter(|code| id(code) >= 0).map(|code| (code.as_c_str(), whisper_token_lang(ctx, id(code)) as usize)).collect()
        };
        // SAFETY: a valid model.
        let start = unsafe { whisper_token_sot(ctx) };
        let logits = self.decode(&[start], 0)?;
        let (english, others): (Vec<_>, Vec<_>) = known.into_iter().map(|(code, token)| (code, logits[token])).partition(|(code, _)| *code == c"en");
        let best = others.into_iter().max_by(|a, b| a.1.total_cmp(&b.1));
        match (english.first(), best) {
            (Some(english), Some(best)) => Some(if english.1 - best.1 > SURELY { english.0 } else { best.0 }),
            (english, best) => english.copied().or(best).map(|(code, _)| code),
        }
    }

    /// Only `whisper_full` can set the window, so that is started, and stopped before it does any work.
    fn set_window(&mut self, window: i32) {
        if self.window == window {
            return;
        }
        self.window = window;
        let silence = vec![0f32; LEAST];
        // SAFETY: valid sound and model.
        unsafe {
            let mut params = whisper_full_default_params(whisper_sampling_strategy_WHISPER_SAMPLING_GREEDY);
            (params.audio_ctx, params.print_progress) = (window, false);
            params.encoder_begin_callback = Some(stop);
            whisper_full(self.ctx.as_ptr(), params, silence.as_ptr(), silence.len() as c_int);
        }
    }

    /// Whisper's own loop: it tries again less strictly when a text repeats itself.
    fn careful(&mut self, sound: &[f32], language: &CStr) -> Option<String> {
        self.window = -1;
        let ctx = self.ctx.as_ptr();
        // SAFETY: valid sound, model and language; the texts live until the next call.
        unsafe {
            let mut params = whisper_full_default_params(whisper_sampling_strategy_WHISPER_SAMPLING_GREEDY);
            (params.print_progress, params.print_realtime, params.print_timestamps) = (false, false, false);
            (params.no_timestamps, params.no_context, params.suppress_nst) = (true, true, true);
            (params.n_threads, params.language) = (THREADS, language.as_ptr());
            if whisper_full(ctx, params, sound.as_ptr(), sound.len() as c_int) != 0 {
                return None;
            }
            let text: Vec<u8> = (0..whisper_full_n_segments(ctx)).flat_map(|ix| CStr::from_ptr(whisper_full_get_segment_text(ctx, ix)).to_bytes()).copied().collect();
            Some(String::from_utf8_lossy(&text).trim().to_string())
        }
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        // SAFETY: freed once. Without this Metal's code aborts when the process ends.
        unsafe { whisper_free(self.ctx.as_ptr()) }
    }
}

/// Whether the last 1 to 8 tokens were said four times in a row.
fn repeats(said: &[whisper_token]) -> bool {
    (1..=8).any(|k| said.len() >= k * 4 && (said.len() - k * 3..said.len()).all(|ix| said[ix] == said[ix - k]))
}

/// The small model that tells a voice from other sound.
pub struct Vad(NonNull<whisper_vad_context>);

// SAFETY: as for `Model`.
unsafe impl Send for Vad {}

/// The samples per value of [`Vad::voice`]: 32 ms.
pub const VAD_STEP: usize = 512;

impl Vad {
    pub fn load(path: &Path) -> Option<Vad> {
        let path = c_path(path)?;
        // SAFETY: a valid C string; null is an error.
        let vad = unsafe {
            whisper_log_set(Some(quiet), null_mut());
            let mut params = whisper_vad_default_context_params();
            (params.n_threads, params.use_gpu) = (1, false);
            whisper_vad_init_from_file_with_params(path.as_ptr(), params)
        };
        NonNull::new(vad).map(Vad)
    }

    /// How sure it is of a voice, 0 to 1, for every [`VAD_STEP`] samples.
    pub fn voice(&mut self, sound: &[f32]) -> Vec<f32> {
        if sound.len() < VAD_STEP {
            return Vec::new();
        }
        // SAFETY: the sound is valid for the length given with it; the values live until the next call.
        unsafe {
            if !whisper_vad_detect_speech(self.0.as_ptr(), sound.as_ptr(), sound.len() as c_int) {
                return Vec::new();
            }
            let count = usize::try_from(whisper_vad_n_probs(self.0.as_ptr())).unwrap_or(0);
            if count == 0 { Vec::new() } else { std::slice::from_raw_parts(whisper_vad_probs(self.0.as_ptr()), count).to_vec() }
        }
    }
}

impl Drop for Vad {
    fn drop(&mut self) {
        // SAFETY: freed once.
        unsafe { whisper_vad_free(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::repeats;

    #[test]
    fn a_text_that_goes_round_in_circles_is_noticed() {
        assert!(repeats(&[9, 5, 5, 5, 5]));
        assert!(repeats(&[1, 2, 3, 1, 2, 3, 1, 2, 3, 1, 2, 3]));
        assert!(!repeats(&[5, 5, 5]));
        assert!(!repeats(&[1, 2, 3, 1, 2, 3, 1, 2, 3, 1, 2, 4]));
    }
}
