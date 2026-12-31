//! Directory listing, cursor and marks.

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use serde::Deserialize;

use super::place::{self, Known, Number};

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: Arc<str>,
    pub path: PathBuf,
    pub is_dir: bool,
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
            let target = metadata.is_symlink().then(|| fs::metadata(&path).ok());
            let metadata = target.flatten().unwrap_or(metadata);
            Some(Entry {
                name,
                path,
                is_dir: metadata.is_dir(),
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
    /// Of `dir` as it was when `entries` were read.
    pub number: Option<Number>,
    pub entries: Vec<Entry>,
    pub cursor: usize,
    pub marks: HashSet<usize>,
    pub visual_anchor: Option<usize>,
    /// Where the cursor was in directories visited before.
    visited: HashMap<PathBuf, Arc<str>>,
}

impl Pane {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            number: None,
            entries: Vec::new(),
            cursor: 0,
            marks: HashSet::new(),
            visual_anchor: None,
            visited: HashMap::new(),
        }
    }

    /// Replaces the listing. Within the same directory the cursor and marks follow their files.
    /// `focus` names the entry to land on, such as the directory just left.
    pub fn set_listing(&mut self, dir: PathBuf, entries: Vec<Entry>, focus: Option<&str>) {
        let same_dir = dir == self.dir;
        if let Some(name) = self.current().map(|entry| entry.name.clone()) {
            self.visited.insert(self.dir.clone(), name);
        }
        let marked: HashSet<Arc<str>> = if same_dir {
            self.marks
                .iter()
                .filter_map(|&ix| Some(self.entries.get(ix)?.name.clone()))
                .collect()
        } else {
            HashSet::new()
        };
        let position = |name: &str| entries.iter().position(|entry| &*entry.name == name);
        let fallback = if same_dir { self.cursor } else { 0 };
        self.cursor = focus
            .and_then(position)
            .or_else(|| self.visited.get(&dir).and_then(|name| position(name)))
            .unwrap_or(fallback)
            .min(entries.len().saturating_sub(1));
        self.marks = if marked.is_empty() {
            HashSet::new()
        } else {
            let named = entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| marked.contains(&entry.name));
            named.map(|(ix, _)| ix).collect()
        };
        self.visual_anchor = None;
        self.dir = dir;
        self.entries = entries;
    }

    /// The directory the entries are in, for an operation on them.
    pub fn known(&self) -> Known {
        let mut known = Known::default();
        known.add(&self.dir, self.number);
        known
    }

    pub fn current(&self) -> Option<&Entry> {
        self.entries.get(self.cursor)
    }

    pub fn move_by(&mut self, delta: isize) {
        self.move_to(self.cursor.saturating_add_signed(delta));
    }

    pub fn move_to(&mut self, ix: usize) {
        self.cursor = ix.min(self.entries.len().saturating_sub(1));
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
        } else if self.cursor < self.entries.len() {
            if !self.marks.remove(&self.cursor) {
                self.marks.insert(self.cursor);
            }
            self.move_by(1);
        }
    }

    pub fn mark_all(&mut self) {
        self.visual_anchor = None;
        self.marks = (0..self.entries.len()).collect();
    }

    pub fn toggle_visual(&mut self) {
        if self.visual_anchor.is_some() {
            self.commit_visual();
        } else if !self.entries.is_empty() {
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
            self.entries.get(ix).into_iter().collect()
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

    pub fn selected(&self) -> Vec<&Entry> {
        if self.marks.is_empty() && self.visual_anchor.is_none() {
            return Vec::new();
        }
        let selected = self
            .entries
            .iter()
            .enumerate()
            .filter(|(ix, _)| self.is_selected(*ix));
        selected.map(|(_, entry)| entry).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let read = || list(&dir, ListOptions::default()).unwrap();
        let mut pane = Pane::new(dir.clone());
        pane.set_listing(dir.clone(), read(), Some("b10"));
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
        pane.set_listing("/elsewhere".into(), Vec::new(), None);
        pane.set_listing(dir.clone(), read(), None);
        assert_eq!(&*pane.current().unwrap().name, "c");
        assert!(pane.marks.is_empty());
    }
}
