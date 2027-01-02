//! What Tandom and the dictation process say to each other: [`Ask`] on its stdin, [`Answer`] as lines of JSON on its stdout.

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

/// The argument Tandom's own program is started with to be the dictation process; the model files follow it.
pub const ARG: &str = "--dictation";

#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    /// A new recording.
    Start(Start),
    /// The next sound of it.
    Sound(Vec<f32>),
    /// The user stopped talking: [`Answer::Done`] follows after the last text.
    End,
    /// Forget the recording.
    Cancel,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Start {
    /// Comes back in the answers about it.
    pub id: u64,
    /// The languages the user speaks, as codes ("nl").
    pub languages: Vec<String>,
    /// Names and terms to expect.
    pub words: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Answer {
    /// The model is loaded.
    Ready,
    /// The text so far of what is being said; the next one replaces it.
    Draft { id: u64, text: String },
    /// The final text of a piece.
    Text { id: u64, text: String },
    Done { id: u64 },
    Failed { why: String },
}

impl Ask {
    /// One letter, the length in bytes, and the content.
    pub fn write(&self, to: &mut impl Write) -> io::Result<()> {
        let (kind, content) = match self {
            Ask::Start(start) => (b's', serde_json::to_vec(start)?),
            Ask::Sound(sound) => (b'a', sound.iter().flat_map(|x| x.to_le_bytes()).collect()),
            Ask::End => (b'e', Vec::new()),
            Ask::Cancel => (b'c', Vec::new()),
        };
        to.write_all(&[kind])?;
        to.write_all(&(content.len() as u32).to_le_bytes())?;
        to.write_all(&content)?;
        to.flush()
    }

    pub fn read(from: &mut impl Read) -> io::Result<Ask> {
        let mut head = [0u8; 5];
        from.read_exact(&mut head)?;
        let length = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if length > 64 << 20 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut content = vec![0u8; length];
        from.read_exact(&mut content)?;
        Ok(match head[0] {
            b's' => Ask::Start(serde_json::from_slice(&content)?),
            b'a' => Ask::Sound(content.as_chunks().0.iter().map(|x| f32::from_le_bytes(*x)).collect()),
            b'e' => Ask::End,
            b'c' => Ask::Cancel,
            _ => return Err(io::ErrorKind::InvalidData.into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_back() {
        let asks = [
            Ask::Start(Start { id: 3, languages: vec!["nl".into(), "en".into()], words: "Claude, Tandom".into() }),
            Ask::Sound(vec![0.5, -0.25, 0.]),
            Ask::End,
            Ask::Cancel,
        ];
        let mut bytes = Vec::new();
        asks.iter().for_each(|ask| ask.write(&mut bytes).unwrap());
        let mut from = bytes.as_slice();
        for ask in &asks {
            assert_eq!(&Ask::read(&mut from).unwrap(), ask);
        }
        assert!(Ask::read(&mut from).is_err(), "the end");
        assert!(Ask::read(&mut [b'x', 0, 0, 0, 0].as_slice()).is_err());
    }
}
