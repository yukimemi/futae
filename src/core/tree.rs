//! A directory as a tree, flattened into the rows to show.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};

use super::{
    pane::{Entry, ListOptions, list_shown},
    place::Number,
};

pub struct Row {
    pub entry: Entry,
    /// 0 directly below the root.
    pub depth: usize,
    pub open: bool,
    /// Why an open directory shows nothing below it.
    pub error: Option<String>,
}

/// The directories that were listed for a tree.
pub type Listed = Vec<(PathBuf, Option<Number>)>;

/// The rows below `root`, with the directories in `open` expanded, and those on the way to
/// `reveal`.
pub fn rows(
    root: &Path,
    open: &HashSet<PathBuf>,
    reveal: Option<&Path>,
    options: ListOptions,
) -> io::Result<(Vec<Row>, Listed)> {
    let on_the_way: HashSet<&Path> = reveal
        .into_iter()
        .flat_map(|path| path.ancestors().skip(1))
        .collect();
    let is_open = |path: &Path| open.contains(path) || on_the_way.contains(path);
    let mut rows = Vec::new();
    let (number, entries) = list_shown(root, options)?;
    let mut listed = vec![(root.to_path_buf(), number)];
    // What is still to be shown, the next row last.
    let mut rest: Vec<(Entry, usize)> = entries.into_iter().rev().map(|entry| (entry, 0)).collect();
    while let Some((entry, depth)) = rest.pop() {
        let open = entry.is_dir && is_open(&entry.path);
        let mut error = None;
        if open {
            match list_shown(&entry.path, options) {
                Ok((number, entries)) => {
                    listed.push((entry.path.clone(), number));
                    rest.extend(entries.into_iter().rev().map(|entry| (entry, depth + 1)));
                }
                Err(e) => error = Some(e.to_string()),
            }
        }
        rows.push(Row {
            entry,
            depth,
            open,
            error,
        });
    }
    Ok((rows, listed))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn opens_what_is_asked_for_and_the_way_to_a_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for dir in ["a/deep", "b", "c"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["a/deep/x.txt", "a/y.txt", "b/z.txt", "top.txt"] {
            fs::write(root.join(file), "").unwrap();
        }
        let shown = |open: &[&str], reveal: Option<&str>| {
            let open = open.iter().map(|dir| root.join(dir)).collect();
            let reveal = reveal.map(|path| root.join(path));
            rows(root, &open, reveal.as_deref(), ListOptions::default())
                .unwrap()
                .0
                .iter()
                .map(|row| format!("{}{}", "-".repeat(row.depth), row.entry.name))
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(&[], None), ["a", "b", "c", "top.txt"]);
        // What is open below a closed directory stays out of sight.
        assert_eq!(
            shown(&["b", "a/deep"], None),
            ["a", "b", "-z.txt", "c", "top.txt"]
        );
        assert_eq!(
            shown(&[], Some("a/deep/x.txt")),
            ["a", "-deep", "--x.txt", "-y.txt", "b", "c", "top.txt"]
        );
    }
}
