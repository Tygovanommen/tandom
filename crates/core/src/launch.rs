//! "Open in Zed / PhpStorm / Terminal".
//!
//! [`plan`] decides which command line to run and is pure, so it is tested for all three
//! systems; [`open_in`] runs it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::api::ExternalApp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Mac,
    Windows,
    Linux,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
    }
}

/// A command line to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Working folder for the new process, when it matters.
    pub cwd: Option<PathBuf>,
}

/// Terminal programs tried on Linux, in order. All of them start in the working folder.
const LINUX_TERMINALS: &[&str] = &["x-terminal-emulator", "gnome-terminal", "konsole", "xfce4-terminal", "xterm"];

/// The command line that opens `dir` in `app` on `os`. `find` gives the full path of a program
/// when it is installed (see [`crate::env::find`]). Errors with a message for the user when no
/// way to start the app is known.
pub fn plan(
    app: ExternalApp,
    os: Os,
    dir: &Path,
    find: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<Launch, String> {
    let with_dir = |program: PathBuf| Launch { program, args: vec![dir.into()], cwd: None };
    let mac_app =
        |name: &str| Launch { program: "open".into(), args: vec!["-a".into(), name.into(), dir.into()], cwd: None };
    let first = |names: &[&str]| names.iter().find_map(|n| find(n));
    match (app, os) {
        (ExternalApp::Zed, _) => match (find("zed"), os) {
            (Some(zed), _) => Ok(with_dir(zed)),
            (None, Os::Mac) => Ok(mac_app("Zed")),
            (None, _) => Err("Zed was not found. Install its command line tool (\"zed\") first.".into()),
        },
        (ExternalApp::PhpStorm, _) => {
            // env::find adds .exe/.cmd/.bat on Windows, so this covers phpstorm64.exe and phpstorm.cmd
            let names: &[&str] = if os == Os::Windows { &["phpstorm", "phpstorm64"] } else { &["phpstorm"] };
            match (first(names), os) {
                (Some(phpstorm), _) => Ok(with_dir(phpstorm)),
                (None, Os::Mac) => Ok(mac_app("PhpStorm")),
                (None, _) => Err("PhpStorm was not found. Add its \"phpstorm\" launcher to the PATH \
                                  (Tools > Create Command-line Launcher)."
                    .into()),
            }
        }
        (ExternalApp::Terminal, Os::Mac) => Ok(mac_app("Terminal")),
        (ExternalApp::Terminal, Os::Windows) => Ok(match find("wt") {
            Some(wt) => Launch { program: wt, args: vec!["-d".into(), dir.into()], cwd: None },
            None => Launch {
                program: "cmd".into(),
                args: ["/C", "start", "cmd", "/K", "cd", "/d"].iter().map(OsString::from).chain([dir.into()]).collect(),
                cwd: None,
            },
        }),
        (ExternalApp::Terminal, Os::Linux) => first(LINUX_TERMINALS)
            .map(|program| Launch { program, args: Vec::new(), cwd: Some(dir.to_path_buf()) })
            .ok_or_else(|| "No terminal program was found (tried x-terminal-emulator).".into()),
    }
}

/// Opens `dir` in another program. Returns once the program is started; it is not waited for.
pub fn open_in(app: ExternalApp, dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("{} does not exist", dir.display()));
    }
    let launch = plan(app, Os::current(), dir, &crate::env::find)?;
    let mut cmd = crate::env::command(&launch.program);
    cmd.args(&launch.args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(cwd) = &launch.cwd {
        cmd.current_dir(cwd);
    }
    #[cfg(unix)]
    {
        // own process group: the program survives when this app is stopped from a terminal
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start {}: {e}", launch.program.display()))?;
    // reap it when it ends, without making the caller wait
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ExternalApp::*;

    const DIR: &str = "/p/acme/main/back end";

    /// plan() with the given programs "installed" under /bin; the result as one line.
    fn line(app: ExternalApp, os: Os, installed: &[&str]) -> Result<String, String> {
        let find = |name: &str| installed.contains(&name).then(|| PathBuf::from("/bin").join(name));
        plan(app, os, Path::new(DIR), &find).map(|l| {
            let mut parts = vec![l.program.to_string_lossy().into_owned()];
            parts.extend(l.args.iter().map(|a| a.to_string_lossy().into_owned()));
            let cwd = l.cwd.map(|c| format!(" [cwd {}]", c.display())).unwrap_or_default();
            parts.join(" ") + &cwd
        })
    }

    #[test]
    fn zed() {
        for os in [Os::Mac, Os::Windows, Os::Linux] {
            assert_eq!(line(Zed, os, &["zed"]).unwrap(), format!("/bin/zed {DIR}"));
        }
        assert_eq!(line(Zed, Os::Mac, &[]).unwrap(), format!("open -a Zed {DIR}"));
        assert!(line(Zed, Os::Windows, &[]).unwrap_err().contains("Zed"));
        assert!(line(Zed, Os::Linux, &["phpstorm"]).unwrap_err().contains("Zed"));
    }

    #[test]
    fn phpstorm() {
        for os in [Os::Mac, Os::Windows, Os::Linux] {
            assert_eq!(line(PhpStorm, os, &["phpstorm", "phpstorm64"]).unwrap(), format!("/bin/phpstorm {DIR}"));
        }
        assert_eq!(line(PhpStorm, Os::Mac, &[]).unwrap(), format!("open -a PhpStorm {DIR}"));
        assert_eq!(line(PhpStorm, Os::Windows, &["phpstorm64"]).unwrap(), format!("/bin/phpstorm64 {DIR}"));
        assert!(line(PhpStorm, Os::Windows, &["zed"]).unwrap_err().contains("PhpStorm"));
        assert!(line(PhpStorm, Os::Linux, &["phpstorm64"]).unwrap_err().contains("PhpStorm"));
    }

    #[test]
    fn terminal() {
        // macOS always uses Terminal.app, whatever is installed
        assert_eq!(line(Terminal, Os::Mac, &["wt", "xterm"]).unwrap(), format!("open -a Terminal {DIR}"));
        assert_eq!(line(Terminal, Os::Windows, &["wt"]).unwrap(), format!("/bin/wt -d {DIR}"));
        assert_eq!(line(Terminal, Os::Windows, &[]).unwrap(), format!("cmd /C start cmd /K cd /d {DIR}"));
        assert_eq!(
            line(Terminal, Os::Linux, &["xterm", "x-terminal-emulator"]).unwrap(),
            format!("/bin/x-terminal-emulator [cwd {DIR}]")
        );
        assert_eq!(line(Terminal, Os::Linux, &["xterm"]).unwrap(), format!("/bin/xterm [cwd {DIR}]"));
        assert!(line(Terminal, Os::Linux, &["wt"]).unwrap_err().contains("terminal"));
    }

    #[test]
    fn the_folder_is_one_argument() {
        let l = plan(Terminal, Os::Windows, Path::new(DIR), &|_| None).unwrap();
        assert_eq!(l.args.last(), Some(&OsString::from(DIR)));
        assert_eq!(l.args.len(), 7);
    }

    #[test]
    fn open_in_refuses_a_missing_folder() {
        let dir = tempfile::tempdir().unwrap();
        let err = open_in(Zed, &dir.path().join("nope")).unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
    }
}
