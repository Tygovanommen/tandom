//! What was typed for an agent but not sent when Tandom quit: the text and attachments in the
//! input of each session, and its queued prompts. Written on the way out, put back when the
//! worktree is opened again (`<config dir>/tandom/drafts.json`, readable only by the user:
//! prompts and pasted pictures can hold anything).
//!
//! Reading and writing are blocking. A file that can not be read gives no drafts, never an error.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::agent::Attachment;
use crate::state::AppState;

/// Something attached to a prompt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum DraftAttachment {
    File { name: String, path: PathBuf, is_dir: bool },
    /// `data` is base64.
    Image { name: String, media_type: String, data: String },
}

impl DraftAttachment {
    /// `name` is what its chip shows.
    pub fn new(name: &str, attachment: &Attachment, is_dir: bool) -> DraftAttachment {
        match attachment {
            Attachment::File(path) => DraftAttachment::File { name: name.into(), path: path.clone(), is_dir },
            Attachment::Image { media_type, data, .. } => DraftAttachment::Image {
                name: name.into(),
                media_type: media_type.clone(),
                data: base64::engine::general_purpose::STANDARD.encode(data),
            },
        }
    }

    /// The chip's name, the attachment and whether it is a folder; the name alone when it is
    /// gone (a deleted file) or broken.
    pub fn restore(self) -> Result<(String, Attachment, bool), String> {
        match self {
            DraftAttachment::File { name, path, is_dir } if path.exists() => Ok((name, Attachment::File(path), is_dir)),
            DraftAttachment::File { name, .. } => Err(name),
            DraftAttachment::Image { name, media_type, data } => match base64::engine::general_purpose::STANDARD.decode(data) {
                Ok(data) => Ok((name.clone(), Attachment::Image { media_type, data: Arc::from(data), name }, false)),
                Err(_) => Err(name),
            },
        }
    }
}

/// A prompt: its text and what is attached to it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DraftPrompt {
    pub text: String,
    pub attachments: Vec<DraftAttachment>,
}

impl DraftPrompt {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty()
    }
}

/// What one session had waiting.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionDraft {
    /// The session's place among the tabs of its worktree, and the CLI's id of it when it had one.
    pub tab: usize,
    pub id: Option<String>,
    /// What was in the input.
    pub input: DraftPrompt,
    /// First to be sent first.
    pub queue: Vec<DraftPrompt>,
}

impl SessionDraft {
    pub fn is_empty(&self) -> bool {
        self.input.is_empty() && self.queue.is_empty()
    }

    /// Which of the sessions with these ids (in the order of their tabs) it belongs to: the one
    /// with its id, else the one in its place, else the first.
    pub fn place(&self, ids: &[Option<&str>]) -> usize {
        self.id
            .as_deref()
            .and_then(|id| ids.iter().position(|other| *other == Some(id)))
            .unwrap_or(if self.tab < ids.len() { self.tab } else { 0 })
    }
}

/// Per worktree folder ([`AppState::key`]).
pub type Drafts = BTreeMap<String, Vec<SessionDraft>>;

pub fn file() -> PathBuf {
    AppState::file().with_file_name("drafts.json")
}

pub fn load() -> Drafts {
    std::fs::read_to_string(file()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

/// Writes the drafts; without any, the file goes.
pub fn save(drafts: &Drafts) -> Result<(), String> {
    let file = file();
    if drafts.is_empty() {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("Could not remove {}: {e}", file.display())),
            _ => Ok(()),
        };
    }
    let text = serde_json::to_string(drafts).map_err(|e| e.to_string())?;
    crate::files::write_private(&file, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_survive_the_file() {
        let image = Attachment::Image { media_type: "image/png".into(), data: Arc::from(vec![1u8, 2, 255]), name: "shot.png".into() };
        let here = Attachment::File(std::env::temp_dir());
        let draft = SessionDraft {
            tab: 1,
            id: Some("s1".into()),
            input: DraftPrompt { text: "half a \"thought\"\n".into(), attachments: vec![DraftAttachment::new("shot.png", &image, false)] },
            queue: vec![DraftPrompt { text: "then this".into(), attachments: vec![DraftAttachment::new("tmp", &here, true)] }],
        };
        let drafts = Drafts::from([("/w/LOGIN-42".to_string(), vec![draft])]);
        let back: Drafts = serde_json::from_str(&serde_json::to_string(&drafts).unwrap()).unwrap();
        assert_eq!(back, drafts);
        let session = back["/w/LOGIN-42"][0].clone();
        assert_eq!(session.input.attachments[0].clone().restore(), Ok(("shot.png".into(), image, false)));
        assert_eq!(session.queue[0].attachments[0].clone().restore(), Ok(("tmp".into(), here, true)));
    }

    #[test]
    fn an_attachment_that_is_gone_gives_its_name() {
        let gone = DraftAttachment::new("a.txt", &Attachment::File("/no/such/a.txt".into()), false);
        assert_eq!(gone.restore(), Err("a.txt".into()));
        let broken = DraftAttachment::Image { name: "b.png".into(), media_type: "image/png".into(), data: "%".into() };
        assert_eq!(broken.restore(), Err("b.png".into()));
    }

    #[test]
    fn a_draft_finds_its_session() {
        let draft = |tab, id: Option<&str>| SessionDraft { tab, id: id.map(String::from), ..Default::default() };
        let ids = [Some("a"), None, Some("c")];
        assert_eq!(draft(0, Some("c")).place(&ids), 2);
        assert_eq!(draft(1, None).place(&ids), 1);
        assert_eq!(draft(1, Some("gone")).place(&ids), 1);
        assert_eq!(draft(7, None).place(&ids), 0);
    }
}
