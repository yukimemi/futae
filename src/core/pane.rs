//! Directory listing, cursor and marks. Directories can be opened in place, as a tree.

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use serde::Deserialize;

use super::{
    names::Rename,
    place::{self, Known, Number},
    tree::{Listed, Row},
};

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: Arc<str>,
    pub path: PathBuf,
    pub is_dir: bool,
    is_link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    #[default]
    Name,
    Ext,
    Size,
    Time,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ListOptions {
    pub hidden: bool,
    pub sort: SortKey,
    pub reverse: bool,
}

/// A listing that renames and moves will act on, with the number `dir` had before it was read.
pub fn list_shown(dir: &Path, options: ListOptions) -> io::Result<(Option<Number>, Vec<Entry>)> {
    let number = place::of_dir(dir);
    Ok((number, list(dir, options)?))
}

pub fn list(dir: &Path, options: ListOptions) -> io::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = fs::read_dir(dir)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            // On Windows this comes from the directory scan itself, with no extra I/O.
            let metadata = entry.metadata().ok()?;
            let name: Arc<str> = entry.file_name().to_string_lossy().into();
            if !options.hidden && is_hidden(&name, &metadata) {
                return None;
            }
            let path = entry.path();
            // A link to a directory is entered like one.
            // Its size and time are the target's too, or changes to that would go unnoticed.
            let is_link = metadata.is_symlink();
            let target = is_link.then(|| fs::metadata(&path).ok());
            let metadata = target.flatten().unwrap_or(metadata);
            Some(Entry {
                name,
                path,
                is_dir: metadata.is_dir(),
                is_link,
                size: metadata.len(),
                modified: metadata.modified().ok(),
            })
        })
        .collect();
    entries.sort_unstable_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            let order = compare(a, b, options.sort);
            if options.reverse {
                order.reverse()
            } else {
                order
            }
        })
    });
    Ok(entries)
}

/// Sizes and times put the largest and the newest first.
fn compare(a: &Entry, b: &Entry, sort: SortKey) -> Ordering {
    let extension = |entry: &Entry| entry.path.extension().map(|e| e.to_ascii_lowercase());
    match sort {
        SortKey::Name => Ordering::Equal,
        SortKey::Ext => extension(a).cmp(&extension(b)),
        SortKey::Size if a.is_dir => Ordering::Equal,
        SortKey::Size => b.size.cmp(&a.size),
        SortKey::Time => b.modified.cmp(&a.modified),
    }
    .then_with(|| natord::compare_ignore_case(&a.name, &b.name))
    .then_with(|| a.name.cmp(&b.name))
}

#[cfg(windows)]
pub fn is_hidden(name: &str, metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    name.starts_with('.') || metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(not(windows))]
pub fn is_hidden(name: &str, _: &fs::Metadata) -> bool {
    name.starts_with('.')
}

pub struct Pane {
    pub dir: PathBuf,
    pub rows: Vec<Row>,
    pub cursor: usize,
    pub marks: HashSet<usize>,
    pub visual_anchor: Option<usize>,
    /// What to show in place. The rows follow once they are read.
    pub open: HashSet<PathBuf>,
    /// The directories the rows are from, as they were when those were read.
    listed: HashMap<PathBuf, Option<Number>>,
    /// Where the cursor was in directories visited before.
    visited: HashMap<PathBuf, PathBuf>,
}

impl Pane {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            rows: Vec::new(),
            cursor: 0,
            marks: HashSet::new(),
            visual_anchor: None,
            open: HashSet::new(),
            listed: HashMap::new(),
            visited: HashMap::new(),
        }
    }

    /// Replaces the listing. Within the same directory the cursor and marks follow their files.
    /// `focus` is the entry to land on, such as the directory just left.
    pub fn set_listing(
        &mut self,
        dir: PathBuf,
        (rows, listed): (Vec<Row>, Listed),
        focus: Option<&Path>,
    ) {
        let same_dir = dir == self.dir;
        if let Some(path) = self.current().map(|entry| entry.path.clone()) {
            self.visited.insert(self.dir.clone(), path);
        }
        let marked: HashSet<PathBuf> = if same_dir {
            self.marks
                .iter()
                .filter_map(|&ix| Some(self.rows.get(ix)?.entry.path.clone()))
                .collect()
        } else {
            HashSet::new()
        };
        let position = |path: &Path| rows.iter().position(|row| row.entry.path == path);
        let fallback = if same_dir { self.cursor } else { 0 };
        self.cursor = focus
            .and_then(position)
            .or_else(|| self.visited.get(&dir).and_then(|path| position(path)))
            .unwrap_or(fallback)
            .min(rows.len().saturating_sub(1));
        self.marks = if marked.is_empty() {
            HashSet::new()
        } else {
            let still = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| marked.contains(&row.entry.path));
            still.map(|(ix, _)| ix).collect()
        };
        self.visual_anchor = None;
        self.dir = dir;
        self.rows = rows;
        self.listed = listed.into_iter().collect();
    }

    /// The directories the rows are from.
    #[cfg(windows)]
    pub fn dirs(&self) -> impl Iterator<Item = &PathBuf> {
        self.listed.keys()
    }

    pub fn shows(&self, dir: &Path) -> bool {
        self.listed.contains_key(dir)
    }

    /// Of one of `dirs`, as it was when it was read.
    pub fn number(&self, dir: &Path) -> Option<Number> {
        self.listed.get(dir).copied().flatten()
    }

    /// The directories `paths` are in, for an operation on them.
    pub fn known<'a>(&self, paths: impl IntoIterator<Item = &'a PathBuf>) -> Known {
        let mut known = Known::default();
        for dir in paths.into_iter().filter_map(|path| path.parent()) {
            known.add(dir, self.number(dir));
        }
        known
    }

    pub fn current(&self) -> Option<&Entry> {
        self.rows.get(self.cursor).map(|row| &row.entry)
    }

    /// Where new files go: next to the cursor, or into the directory it is on if that is open.
    /// Without open directories that is always `dir`.
    pub fn destination(&self) -> &Path {
        match self.rows.get(self.cursor) {
            Some(row) if self.is_open(&row.entry) => &row.entry.path,
            Some(row) => row.entry.path.parent().unwrap_or(&self.dir),
            None => &self.dir,
        }
    }

    /// Also before the rows say so. A file can have taken the place of an open directory.
    fn is_open(&self, entry: &Entry) -> bool {
        entry.is_dir && self.open.contains(&entry.path)
    }

    /// Opens or closes the directory under the cursor. Returns whether there is one.
    pub fn toggle_open(&mut self) -> bool {
        let Some(path) = self
            .current()
            .filter(|entry| entry.is_dir)
            .map(|entry| entry.path.clone())
        else {
            return false;
        };
        self.commit_visual();
        if !self.open.remove(&path) {
            self.open.insert(path);
        }
        true
    }

    /// Closes the directory under the cursor, or else the one it is in, which gets the cursor.
    /// Returns whether one was open.
    pub fn close_dir(&mut self) -> bool {
        let Some(row) = self.rows.get(self.cursor) else {
            return false;
        };
        let ix = if self.is_open(&row.entry) {
            self.cursor
        } else {
            let above = &self.rows[..self.cursor];
            match above.iter().rposition(|other| other.depth < row.depth) {
                Some(ix) => ix,
                None => return false,
            }
        };
        self.commit_visual();
        self.cursor = ix;
        self.open.remove(&self.rows[ix].entry.path);
        true
    }

    pub fn close_all(&mut self) {
        self.commit_visual();
        self.open.clear();
        let mut above = self.rows.iter().take(self.cursor + 1);
        self.cursor = above.rposition(|row| row.depth == 0).unwrap_or(0);
    }

    /// Opens what is between `dir` and `path`, so that `path` is shown.
    pub fn open_to(&mut self, dir: &Path, path: &Path) {
        let between = path
            .ancestors()
            .skip(1)
            .take_while(|above| *above != dir && above.starts_with(dir));
        self.open.extend(between.map(Path::to_path_buf));
    }

    /// Lets the open directories follow what was moved.
    pub fn follow(&mut self, moved: &[Rename]) {
        if moved.is_empty() {
            return;
        }
        let open = std::mem::take(&mut self.open);
        let followed = open.into_iter().map(|mut path| {
            for (from, to) in moved {
                if path == *from {
                    path = to.clone();
                } else if let Ok(below) = path.strip_prefix(from) {
                    path = to.join(below);
                }
            }
            path
        });
        self.open = followed.collect();
    }

    pub fn move_by(&mut self, delta: isize) {
        self.move_to(self.cursor.saturating_add_signed(delta));
    }

    pub fn move_to(&mut self, ix: usize) {
        self.cursor = ix.min(self.rows.len().saturating_sub(1));
    }

    pub fn is_selected(&self, ix: usize) -> bool {
        self.marks.contains(&ix)
            || self.visual_anchor.is_some_and(|anchor| {
                (anchor.min(self.cursor)..=anchor.max(self.cursor)).contains(&ix)
            })
    }

    pub fn toggle_mark(&mut self) {
        if self.visual_anchor.is_some() {
            self.commit_visual();
        } else if self.cursor < self.rows.len() {
            if !self.marks.remove(&self.cursor) {
                self.marks.insert(self.cursor);
            }
            self.move_by(1);
        }
    }

    /// Not what a link leads to: that is elsewhere, and doesn't go with the link.
    pub fn mark_all(&mut self) {
        self.visual_anchor = None;
        let mut link = None;
        let rows = self.rows.iter().enumerate().filter(|(_, row)| {
            if link.is_some_and(|depth| row.depth > depth) {
                return false;
            }
            link = row.entry.is_link.then_some(row.depth);
            true
        });
        self.marks = rows.map(|(ix, _)| ix).collect();
    }

    pub fn toggle_visual(&mut self) {
        if self.visual_anchor.is_some() {
            self.commit_visual();
        } else if !self.rows.is_empty() {
            self.visual_anchor = Some(self.cursor);
        }
    }

    fn commit_visual(&mut self) {
        if let Some(anchor) = self.visual_anchor.take() {
            self.marks
                .extend(anchor.min(self.cursor)..=anchor.max(self.cursor));
        }
    }

    /// Escape: leave visual mode first, then drop the marks.
    pub fn escape(&mut self) {
        if self.visual_anchor.take().is_none() {
            self.marks.clear();
        }
    }

    pub fn clear_selection(&mut self) {
        self.visual_anchor = None;
        self.marks.clear();
    }

    /// What an operation started from row `ix` acts on: the whole selection when the row is part
    /// of it, otherwise that row alone.
    pub fn targets_at(&self, ix: usize) -> Vec<&Entry> {
        if self.is_selected(ix) {
            self.selected()
        } else {
            self.rows
                .get(ix)
                .map(|row| &row.entry)
                .into_iter()
                .collect()
        }
    }

    /// What a keyboard operation acts on: the selection, or the cursor row without one.
    pub fn targets(&self) -> Vec<&Entry> {
        let selected = self.selected();
        if selected.is_empty() {
            self.current().into_iter().collect()
        } else {
            selected
        }
    }

    /// The marked entries and those in the range.
    pub fn marked(&self) -> impl Iterator<Item = &Row> {
        let rows = self.rows.iter().enumerate();
        rows.filter(|(ix, _)| self.is_selected(*ix))
            .map(|(_, row)| row)
    }

    /// Of those, the ones that do not already go with a marked directory.
    pub fn selected(&self) -> Vec<&Entry> {
        if self.marks.is_empty() && self.visual_anchor.is_none() {
            return Vec::new();
        }
        let mut selected = Vec::new();
        // (depth, whether descendants are already covered, entry to emit on leaving).
        let mut scopes: Vec<(usize, bool, Option<&Entry>)> = Vec::new();
        for (ix, row) in self.rows.iter().enumerate() {
            while let Some(&(depth, _, entry)) = scopes.last()
                && depth >= row.depth
            {
                selected.extend(entry);
                scopes.pop();
            }
            let covered = scopes.last().is_some_and(|&(_, covered, _)| covered);
            let entry = (!covered && self.is_selected(ix)).then_some(&row.entry);
            if row.open && (row.entry.is_link || entry.is_some()) {
                // Even an unmarked link breaks coverage. Move any separately selected
                // descendants first, while their paths through the directory still exist.
                scopes.push((row.depth, !row.entry.is_link, entry));
            } else {
                selected.extend(entry);
            }
        }
        selected.extend(scopes.into_iter().rev().filter_map(|(_, _, entry)| entry));
        selected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tree;

    fn names(dir: &Path, options: ListOptions) -> Vec<String> {
        list(dir, options)
            .unwrap()
            .iter()
            .map(|entry| entry.name.to_string())
            .collect()
    }

    #[test]
    fn listing_sorts_directories_first_and_hides_dotfiles() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("z")).unwrap();
        for (name, size) in [("b10.txt", 1), ("b2.txt", 3), ("a.zip", 2), (".hidden", 0)] {
            fs::write(root.path().join(name), vec![0; size]).unwrap();
        }
        let options = ListOptions::default();
        assert_eq!(
            names(root.path(), options),
            ["z", "a.zip", "b2.txt", "b10.txt"]
        );
        let by_size = ListOptions {
            sort: SortKey::Size,
            ..options
        };
        assert_eq!(
            names(root.path(), by_size),
            ["z", "b2.txt", "a.zip", "b10.txt"]
        );
        let reversed = ListOptions {
            hidden: true,
            reverse: true,
            ..options
        };
        assert_eq!(
            names(root.path(), reversed),
            ["z", "b10.txt", "b2.txt", "a.zip", ".hidden"]
        );
    }

    #[test]
    fn reload_keeps_cursor_and_marks_on_their_files() {
        let root = tempfile::tempdir().unwrap();
        for name in ["b2", "b10", "c"] {
            fs::write(root.path().join(name), "").unwrap();
        }
        let dir = root.path().to_path_buf();
        let read = || tree::rows(&dir, &HashSet::new(), None, ListOptions::default()).unwrap();
        let mut pane = Pane::new(dir.clone());
        pane.set_listing(dir.clone(), read(), Some(&dir.join("b10")));
        pane.toggle_mark();
        assert_eq!(&*pane.current().unwrap().name, "c");

        fs::write(dir.join("a"), "").unwrap();
        pane.set_listing(dir.clone(), read(), None);
        assert_eq!(&*pane.current().unwrap().name, "c");
        assert_eq!(
            pane.targets().iter().map(|e| &*e.name).collect::<Vec<_>>(),
            ["b10"]
        );

        // Coming back to a directory finds the cursor where it was.
        pane.set_listing("/elsewhere".into(), Default::default(), None);
        pane.set_listing(dir.clone(), read(), None);
        assert_eq!(&*pane.current().unwrap().name, "c");
        assert!(pane.marks.is_empty());
    }

    #[test]
    fn directories_open_and_close_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for dir in ["a/deep", "b"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["a/deep/x", "a/y", "z"] {
            fs::write(root.join(file), "").unwrap();
        }
        let mut pane = Pane::new(root.into());
        let read = |pane: &mut Pane| {
            let rows = tree::rows(root, &pane.open, None, ListOptions::default()).unwrap();
            pane.set_listing(root.into(), rows, None);
            let names = pane.rows.iter().map(|row| &*row.entry.name);
            names.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(read(&mut pane), "a b z");
        assert_eq!(pane.destination(), root);
        pane.open_to(root, &root.join("a/deep/x"));
        assert_eq!(read(&mut pane), "a deep x y b z");
        assert_eq!(pane.destination(), root.join("a"));
        pane.move_to(3);
        assert_eq!(pane.destination(), root.join("a"));
        pane.move_to(4);
        assert_eq!(pane.destination(), root);

        // What is in a marked directory goes with it.
        pane.mark_all();
        let names = |entries: Vec<&Entry>| {
            let names = entries.iter().map(|entry| &*entry.name);
            names.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(names(pane.selected()), "a b z");
        pane.escape();
        for ix in [1, 2, 3] {
            pane.marks.insert(ix);
        }
        assert_eq!(names(pane.selected()), "deep y");
        assert_eq!(pane.marked().count(), 3);

        // Out of `x` one directory at a time, also before the rows are read again.
        pane.move_to(2);
        assert!(pane.close_dir());
        assert_eq!(&*pane.current().unwrap().name, "deep");
        assert!(pane.close_dir());
        assert_eq!(&*pane.current().unwrap().name, "a");
        assert!(!pane.close_dir());
        assert_eq!(read(&mut pane), "a b z");

        // An open directory stays open when it is renamed.
        assert!(pane.toggle_open());
        fs::rename(root.join("a"), root.join("c")).unwrap();
        pane.follow(&[(root.join("a"), root.join("c"))]);
        assert_eq!(read(&mut pane), "b c deep y z");
        pane.move_to(3);
        pane.close_all();
        assert_eq!(&*pane.current().unwrap().name, "c");
        assert_eq!(read(&mut pane), "b c z");

        // A file in the place of an open directory is not one.
        assert!(pane.toggle_open());
        fs::remove_dir_all(root.join("c")).unwrap();
        fs::write(root.join("c"), "").unwrap();
        assert_eq!(read(&mut pane), "b c z");
        assert_eq!(pane.destination(), root);
        assert!(!pane.close_dir());
    }

    #[test]
    fn marking_everything_stops_at_links() {
        let row = |path: &str, is_dir: bool, is_link: bool| Row {
            entry: Entry {
                name: path.into(),
                path: path.into(),
                is_dir,
                is_link,
                size: 0,
                modified: None,
            },
            depth: path.matches('/').count(),
            open: is_dir,
            error: None,
        };
        let mut pane = Pane::new("".into());
        pane.rows = vec![
            row("dir", true, false),
            row("dir/link", true, true),
            row("dir/link/deep", true, false),
            row("dir/link/deep/x", false, false),
            row("dir/y", false, false),
            row("z", false, false),
        ];
        pane.mark_all();
        let marked: Vec<_> = pane.marked().map(|row| &*row.entry.name).collect();
        assert_eq!(marked, ["dir", "dir/link", "dir/y", "z"]);
        let selected: Vec<_> = pane.selected().iter().map(|entry| &*entry.name).collect();
        assert_eq!(selected, ["dir", "z"]);
    }
}
