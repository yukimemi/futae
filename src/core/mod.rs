//! Everything that doesn't need a window. Nothing in here may depend on gpui.

pub mod bookmarks;
pub mod config;
pub mod ex;
pub mod jobs;
pub mod keymap;
pub mod names;
pub mod ops;
pub mod pane;
pub mod pick;
pub mod place;
pub mod preview;
pub mod search;
pub mod serve;
pub mod trash;
pub mod tree;

use std::path::{Path, PathBuf};

/// Expands `~`, makes the path absolute, and reads a bare `D:` as the root of the drive.
///
/// Not `canonicalize`: the `\\?\` paths it returns on Windows are rejected by the shell.
pub fn expand_path(text: &str, base: &Path) -> PathBuf {
    let text = text.trim();
    let path = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            let home = std::env::home_dir().unwrap_or_else(|| base.to_path_buf());
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ if cfg!(windows) && text.len() == 2 && text.ends_with(':') => format!("{text}\\").into(),
        _ => base.join(text),
    };
    std::path::absolute(&path).unwrap_or(path)
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["K", "M", "G", "T", "P"];
    if bytes < 1024 {
        return bytes.to_string();
    }
    let mut value = bytes as f64 / 1024.;
    let mut unit = 0;
    // 1023.5 would print as "1024".
    while value >= 1023.5 && unit + 1 < UNITS.len() {
        value /= 1024.;
        unit += 1;
    }
    if value < 9.95 {
        format!("{value:.1}{}", UNITS[unit])
    } else {
        format!("{value:.0}{}", UNITS[unit])
    }
}

/// `1 item`, `3 items`.
pub fn items(count: usize) -> String {
    format!("{count} item{}", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_never_round_up_to_four_digits() {
        assert_eq!(human_size(1023), "1023");
        assert_eq!(human_size(1024), "1.0K");
        assert_eq!(human_size(1024 * 1024 - 1), "1.0M");
    }

    #[test]
    fn paths_expand_from_home_and_base() {
        let home = std::env::home_dir().unwrap();
        let base = home.join("base");
        assert_eq!(expand_path("~", &base), home);
        assert_eq!(expand_path("~/x", &base), home.join("x"));
        assert_eq!(expand_path("~x", &base), base.join("~x"));
        assert_eq!(expand_path("sub", &base), base.join("sub"));
        #[cfg(windows)]
        assert_eq!(expand_path("C:", &base), PathBuf::from("C:\\"));
    }
}
