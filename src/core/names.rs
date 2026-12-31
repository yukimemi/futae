//! Renaming by editing a list of names, one per line.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use super::ops::{check_name, exists};

/// A file and its new path.
pub type Rename = (PathBuf, PathBuf);

fn name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// The text to edit.
pub fn text(paths: &[PathBuf]) -> Result<String, String> {
    let names: Vec<_> = paths.iter().map(|path| name(path)).collect();
    if let Some(name) = names.iter().find(|name| name.contains(['\n', '\r'])) {
        return Err(format!("{name:?} has a line break and can't be edited"));
    }
    Ok(names.join("\n") + "\n")
}

/// Two names the file system takes for the same are the same here.
pub fn key(path: &Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(any(windows, target_os = "macos")) {
        path.to_lowercase()
    } else {
        path.into_owned()
    }
}

/// The renames the edited text asks for. Lines belong to files by their position, so none may be
/// added or removed.
pub fn plan(paths: &[PathBuf], edited: &str) -> Result<Vec<Rename>, String> {
    let mut lines: Vec<_> = edited.lines().collect();
    // Some editors put a byte order mark at the start of the file.
    if let (Some(line), Some(path)) = (lines.first_mut(), paths.first())
        && !name(path).starts_with('\u{feff}')
    {
        *line = line.strip_prefix('\u{feff}').unwrap_or(line);
    }
    while lines.len() > paths.len() && lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    plan_names(paths, &lines)
}

/// As `plan`, with the new names of the files in the same order. A directory and what is in it can
/// be renamed together; all new paths are still in the old directories then.
pub fn plan_names(paths: &[PathBuf], lines: &[impl AsRef<str>]) -> Result<Vec<Rename>, String> {
    if lines.len() != paths.len() {
        return Err(format!(
            "nothing renamed: {} lines for {} files; keep one line per file",
            lines.len(),
            paths.len()
        ));
    }
    let mut renames = Vec::new();
    let mut taken = HashSet::new();
    let mut listed = HashSet::new();
    for (path, line) in paths.iter().zip(lines) {
        let line = line.as_ref();
        // Different names that aren't Unicode can have the same key.
        let exact = path.to_str().is_none().then_some(path);
        if !listed.insert((key(path), exact)) {
            return Err(format!("nothing renamed: {:?} is listed twice", name(path)));
        }
        let to = if line == name(path) {
            path.clone()
        } else {
            check_name(line).map_err(|error| format!("nothing renamed: {line:?}: {error}"))?;
            path.with_file_name(line)
        };
        if !taken.insert(key(&to)) {
            return Err(format!("nothing renamed: {line:?} is there twice"));
        }
        if to != *path {
            renames.push((path.clone(), to));
        }
    }
    let leaving = leaving(&renames);
    let blocked = renames
        .iter()
        .find(|(_, to)| !leaving.contains(&key(to)) && exists(to));
    match blocked {
        Some((_, to)) => Err(format!("nothing renamed: {:?} already exists", name(to))),
        None => Ok(renames),
    }
}

/// The old names, for `waits_for_another`.
pub fn leaving(renames: &[Rename]) -> HashSet<String> {
    renames.iter().map(|(from, _)| key(from)).collect()
}

/// Whether the new name is still in use by a file that is renamed too, as when two names are
/// swapped. Changing only the case of a name is not that.
pub fn waits_for_another(leaving: &HashSet<String>, (from, to): &Rename) -> bool {
    let to = key(to);
    to != key(from) && leaving.contains(&to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mistakes_rename_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        for name in ["a", "b", "other"] {
            std::fs::write(path(name), "").unwrap();
        }
        let paths = [path("a"), path("b")];
        assert_eq!(text(&paths).unwrap(), "a\nb\n");
        assert_eq!(plan(&paths, "a\r\nb\r\n\r\n"), Ok(vec![]));
        assert_eq!(
            plan(&paths, "\u{feff}a\n議"),
            Ok(vec![(path("b"), path("議"))])
        );
        let marked = [path("\u{feff}a")];
        assert_eq!(plan(&marked, &text(&marked).unwrap()), Ok(vec![]));
        assert_eq!(plan(&paths, "b\na").unwrap().len(), 2, "a swap");
        assert!(plan(&[path("a"), path("a")], "x\ny").is_err());
        for edited in ["a", "a\nb\nc", "x\nx", "a\n", "a\n../b", "a\nother", "b\nb"] {
            assert!(plan(&paths, edited).is_err(), "{edited:?}");
        }
    }
}
