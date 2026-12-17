//! Name rules shared by config, discovery and ticket operations.
//!
//! The data types (Workspace, Ticket, TicketRepo) live in [`crate::api`] for now; the core-model
//! agent fills in discovery here.

use std::sync::OnceLock;

use regex::Regex;

/// True if `name` is safe to use as a folder name for a repo or ticket:
/// `[A-Za-z0-9][A-Za-z0-9._-]*`, and never "." or "..".
pub fn is_valid_name(name: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").unwrap());
    name != "." && name != ".." && re.is_match(name)
}

#[cfg(test)]
mod tests {
    use super::is_valid_name;

    #[test]
    fn valid_names() {
        for ok in ["backend", "LOGIN-42", "a.b_c-1", "0"] {
            assert!(is_valid_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", "../evil", "a/b", ".hidden", "-x", "a b", "a\\b"] {
            assert!(!is_valid_name(bad), "{bad}");
        }
    }
}
