//! Keeps the Mac from going to sleep by itself while an agent works (Settings → AI agents). With
//! the screen locked the display soon turns off, and the system would sleep a minute later: the
//! agents stand still and their connections drop. The display may still turn off, and closing the
//! lid or choosing Sleep still puts the Mac to sleep.
//!
//! It also keeps macOS from slowing Tandom down (App Nap) while its window is not visible.

/// Holds the Mac awake while it is on; dropping it lets go.
#[derive(Default)]
pub struct KeepAwake {
    #[cfg(target_os = "macos")]
    activity: Option<objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>>,
}

#[cfg(target_os = "macos")]
impl KeepAwake {
    /// Nothing happens when it is `on` (or off) already.
    pub fn set(&mut self, on: bool) {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

        if on == self.activity.is_some() {
            return;
        }
        let process = NSProcessInfo::processInfo();
        match self.activity.take() {
            // SAFETY: it is what `beginActivityWithOptions` returned, and it is ended once.
            Some(activity) => unsafe { process.endActivity(&activity) },
            // the reason is what `pmset -g assertions` shows
            None => self.activity = Some(process.beginActivityWithOptions_reason(NSActivityOptions::UserInitiated, &NSString::from_str("An agent is working in Tandom"))),
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl KeepAwake {
    pub fn set(&mut self, _on: bool) {}
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.set(false);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// Whether this process keeps the system awake, as the system sees it.
    fn held() -> bool {
        let out = std::process::Command::new("pmset").args(["-g", "assertions"]).output().unwrap();
        let pid = format!("pid {}(", std::process::id());
        String::from_utf8_lossy(&out.stdout).lines().any(|line| line.contains(&pid) && line.contains("PreventUserIdleSystemSleep"))
    }

    #[test]
    fn the_system_stays_awake_until_it_is_let_go() {
        let mut awake = KeepAwake::default();
        assert!(!held());
        awake.set(true);
        awake.set(true);
        assert!(held());
        awake.set(false);
        assert!(!held());
        awake.set(true);
        drop(awake);
        assert!(!held());
    }
}
