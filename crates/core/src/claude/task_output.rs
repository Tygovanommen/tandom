//! What a background command (a `Bash` call with `run_in_background`) prints. The CLI writes it to a
//! file while the command runs, and names that file in the result of the call. Checked against
//! the transcripts of v2.1.358 (2026-12-27): `Command running in background with ID: b1te21jpx.
//! Output is being written to: /private/tmp/claude-501/…/tasks/b1te21jpx.output. You will be …`.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

/// How much of the end of the file is read.
const KEEP: u64 = 16 * 1024;

/// The file the result of a background `Bash` call says the output goes to.
pub fn task_output_file(result: &str) -> Option<PathBuf> {
    const SAYS: &str = "Output is being written to: ";
    const ENDS: &str = ".output";
    let line = result[result.find(SAYS)? + SAYS.len()..].lines().next()?;
    let path = PathBuf::from(&line[..line.rfind(ENDS)? + ENDS.len()]);
    path.is_absolute().then_some(path)
}

/// *blocking*. The end of what the command printed so far, without colour codes; empty when it
/// printed nothing, `None` when the file cannot be read (it is gone, or is no plain file).
pub fn read_task_output(file: &Path) -> Option<String> {
    // looked at before it is opened: opening a pipe would wait for its other end
    if !std::fs::metadata(file).ok()?.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(file).ok()?;
    let cut = file.metadata().ok()?.len().saturating_sub(KEEP);
    file.seek(SeekFrom::Start(cut)).ok()?;
    let mut bytes = Vec::new();
    file.take(KEEP).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // from the start of a line
    let text = if cut > 0 { text.split_once('\n').map_or(&*text, |(_, rest)| rest) } else { &text };
    let text = crate::dev_server::strip_ansi(text);
    // a progress bar writes over its own line: only what it says last counts
    let lines = text.lines().map(|line| line.trim_end_matches('\r').rsplit('\r').next().unwrap_or_default());
    Some(lines.collect::<Vec<_>>().join("\n").trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_a_result_names() {
        let result = "Command running in background with ID: b1. Output is being written to: /private/tmp/my app/tasks/b1.output. You will be notified when it completes. To check interim output, use Read on that file path.";
        assert_eq!(task_output_file(result), Some(PathBuf::from("/private/tmp/my app/tasks/b1.output")));
        assert_eq!(task_output_file("Command running in background with ID: b1"), None);
        assert_eq!(task_output_file("Output is being written to: b1.output."), None);
        assert_eq!(task_output_file("Output is being written to: "), None);
    }

    #[test]
    fn reads_the_end_as_it_would_show() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("b1.output");
        assert_eq!(read_task_output(&file), None);
        assert_eq!(read_task_output(dir.path()), None);
        std::fs::write(&file, "").unwrap();
        assert_eq!(read_task_output(&file).as_deref(), Some(""));
        std::fs::write(&file, "\u{1b}[32mok\u{1b}[0m one\r\n10%\r50%\r100%\ndone\n\n").unwrap();
        assert_eq!(read_task_output(&file).as_deref(), Some("ok one\n100%\ndone"));

        // a long one is cut to whole lines at its end
        let long: String = (0..5000).map(|n| format!("line é {n}\n")).collect();
        std::fs::write(&file, long).unwrap();
        let text = read_task_output(&file).unwrap();
        assert!(text.len() as u64 <= KEEP && text.starts_with("line é ") && text.ends_with("line é 4999"), "{text}");
    }
}
