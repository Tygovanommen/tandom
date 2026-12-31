//! The videos made of a browser tab: where they are, and which one goes into a new pull request.
//! The app makes them (`page_recorder.rs`).
//!
//! Each worktree has a folder of its own in the user's Movies folder, outside every repo. The user's
//! recordings are named after their time; an agent has one, [`DEMO`], and a new one replaces it.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The agent's recording.
pub const DEMO: &str = "demo.mp4";
/// Written when a video went into a pull request: only newer ones are offered from then on.
const ADDED: &str = ".added";
/// An older video is most likely of something else.
const OFFERED_FOR: Duration = Duration::from_secs(7 * 24 * 3600);

fn all() -> Option<PathBuf> {
    Some(dirs::video_dir()?.join("Tandom"))
}

/// Whether `path` is a video made here.
pub fn is_recording(path: &Path) -> bool {
    all().is_some_and(|all| path.starts_with(all))
}

/// The folder for `worktree` of the workspace at `root`.
pub fn folder(root: &Path, worktree: &Path) -> Option<PathBuf> {
    Some(all()?.join(root.file_name()?).join(worktree.file_name()?))
}

/// *blocking*. The video a new pull request gets: the newest in `folder` that is not in one yet.
pub fn to_add(folder: &Path) -> Option<PathBuf> {
    let changed = |path: &Path| std::fs::metadata(path).and_then(|meta| meta.modified()).ok();
    let since = changed(&folder.join(ADDED)).max(SystemTime::now().checked_sub(OFFERED_FOR));
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "mp4"))
        .filter_map(|path| Some((changed(&path)?, path)))
        .filter(|(at, _)| Some(*at) > since)
        .max()
        .map(|(_, path)| path)
}

/// *blocking* (an upload). Puts the video at the end of the description of the pull request at `url`
/// (see [`crate::pulls::can_attach`]).
pub fn add(url: &str, video: &Path) -> Result<(), String> {
    crate::pulls::attach(url, video)?;
    if let Some(folder) = video.parent().filter(|_| is_recording(video)) {
        std::fs::write(folder.join(ADDED), "").ok();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_video_that_is_in_no_pull_request_is_offered() {
        let dir = std::env::temp_dir().join(format!("tandom-recordings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, minutes_ago: u64| {
            let file = std::fs::File::create(dir.join(name)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(minutes_ago * 60)).unwrap();
        };
        assert_eq!(to_add(&dir), None);
        write("old.mp4", 60 * 24 * 8);
        assert_eq!(to_add(&dir), None, "too old");
        write(DEMO, 30);
        write("a.mp4", 20);
        write("notes.txt", 1);
        assert_eq!(to_add(&dir), Some(dir.join("a.mp4")));
        write(ADDED, 10);
        assert_eq!(to_add(&dir), None);
        write(DEMO, 5);
        assert_eq!(to_add(&dir), Some(dir.join(DEMO)));
        std::fs::remove_dir_all(&dir).ok();
    }
}
