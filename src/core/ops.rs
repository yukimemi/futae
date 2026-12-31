//! File operations and their undo.
//!
//! Rules everything here keeps:
//! - An existing file is never overwritten. Replacing one moves it to the trash first.
//! - A copy is written under a temporary name and only gets its real name once it is complete.
//! - Undoing a copy trashes it; nothing is deleted for good unless the job says so.
//! - Links are never followed when deleting.
//! - Nothing is renamed, moved or undone in a directory that took the place of the one meant.
//! - Moving to another file system removes only what was copied, and nothing if any of it changed.

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    time::SystemTime,
};

use anyhow::Context;
use serde::Deserialize;

use super::{
    items,
    names::{Rename, key, leaving, waits_for_another},
    place::{self, Known, Number},
    trash::{self, Trashed},
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Copy,
    Move,
}

/// What to do when the destination already has a file of that name.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Conflict {
    Skip,
    Replace,
    KeepBoth,
}

/// Renames are ordered and undone by which path is inside which, as spelled. That holds as long as
/// there is no link anywhere below the directory they have in common, which is returned with its
/// own links followed.
pub fn check_links(renames: &[Rename]) -> anyhow::Result<PathBuf> {
    let dirs: HashSet<&Path> = renames
        .iter()
        .filter_map(|(from, _)| from.parent())
        .collect();
    let mut common = dirs.iter().next().copied();
    while let Some(dir) = common
        && !dirs.iter().all(|other| other.starts_with(dir))
    {
        common = dir.parent();
    }
    let common = common.context("nothing renamed: the files have no directory in common")?;
    let real = |dir: &Path| {
        fs::canonicalize(dir).with_context(|| format!("nothing renamed: {}", dir.display()))
    };
    let real_common = real(common)?;
    for dir in dirs {
        let expected = real_common.join(dir.strip_prefix(common)?);
        let (found, expected) = (key(&real(dir)?), key(&expected));
        // As paths, since joining nothing leaves a separator at the end.
        if Path::new(&found) != Path::new(&expected) {
            anyhow::bail!(
                "nothing renamed: {} is reached through a link; rename what is in it separately",
                dir.display()
            );
        }
    }
    Ok(real_common)
}

#[derive(Debug)]
pub enum Job {
    Transfer {
        mode: Mode,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        conflict: Conflict,
        /// Only for moving.
        known: Known,
    },
    Trash(Vec<PathBuf>),
    /// For good.
    Delete(Vec<PathBuf>),
    Rename {
        from: PathBuf,
        to: PathBuf,
        known: Known,
    },
    /// With what `check_links` returned, if the job has to find the same directory when it runs.
    RenameAll(Vec<Rename>, Option<PathBuf>, Known),
    Create {
        path: PathBuf,
        dir: bool,
    },
    Undo(Undo),
}

#[derive(Debug)]
pub struct Undo {
    label: String,
    steps: Vec<(Step, Places)>,
}

#[derive(Debug)]
enum Step {
    Trash(PathBuf),
    MoveBack { from: PathBuf, to: PathBuf },
    Restore(Trashed),
    RemoveEmptyDir(PathBuf),
}

/// Where a step will find what it is about, as it was right after what it undoes.
#[derive(Debug)]
struct Places {
    parents: [Option<Number>; 2],
    item: Option<Number>,
}

impl Step {
    fn parents(&self) -> [Option<&Path>; 2] {
        match self {
            Step::MoveBack { from, to } => [from.parent(), to.parent()],
            Step::Trash(path) | Step::RemoveEmptyDir(path) => [path.parent(), None],
            Step::Restore(item) => [item.original.parent(), None],
        }
    }

    fn item(&self) -> Option<&Path> {
        match self {
            Step::MoveBack { from: path, .. } | Step::Trash(path) | Step::RemoveEmptyDir(path) => {
                Some(path)
            }
            Step::Restore(_) => None,
        }
    }

    /// Where it changes something, both ways.
    fn paths(&self) -> Vec<PathBuf> {
        match self {
            Step::MoveBack { from, to } => vec![from.clone(), to.clone()],
            Step::Trash(path) | Step::RemoveEmptyDir(path) => vec![path.clone()],
            Step::Restore(item) => vec![item.original.clone()],
        }
    }

    fn places(&self) -> Places {
        let [first, second] = self.parents();
        let number = first.and_then(place::of_dir);
        Places {
            parents: [
                number,
                if first == second {
                    number
                } else {
                    second.and_then(place::of_dir)
                },
            ],
            item: self.item().and_then(place::of_item),
        }
    }

    fn check(&self, places: &Places) -> io::Result<()> {
        let [first, second] = self.parents();
        if let Some(dir) = first {
            place::check_dir(dir, places.parents[0])?;
        }
        if let Some(dir) = second.filter(|_| first != second) {
            place::check_dir(dir, places.parents[1])?;
        }
        self.item()
            .map_or(Ok(()), |path| place::check_item(path, places.item))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub current: String,
}

#[derive(Debug, Default)]
pub struct Report {
    pub label: String,
    pub done: usize,
    pub total: usize,
    pub errors: Vec<String>,
    pub cancelled: bool,
    pub undo: Option<Undo>,
    /// Old and new paths in the order things were moved. Swapped names go through temporary ones,
    /// so only all of them together say where something is now.
    pub moved: Vec<Rename>,
    /// The file to put the cursor on.
    pub focus: Option<PathBuf>,
    /// Where something was moved, replaced, created or removed, with all that is below.
    pub touched: Vec<PathBuf>,
}

impl Job {
    pub fn label(&self) -> String {
        match self {
            Job::Transfer {
                mode,
                sources,
                dest,
                ..
            } => {
                let verb = if *mode == Mode::Copy { "copy" } else { "move" };
                format!("{verb} {} → {}", items(sources.len()), dest.display())
            }
            Job::Trash(paths) => format!("trash {}", items(paths.len())),
            Job::Delete(paths) => format!("delete {}", items(paths.len())),
            Job::Rename { from, to, .. } => {
                format!("rename {} → {}", file_name(from), file_name(to))
            }
            Job::RenameAll(renames, ..) => format!("rename {}", items(renames.len())),
            Job::Create { path, .. } => format!("create {}", file_name(path)),
            Job::Undo(undo) => format!("undo: {}", undo.label),
        }
    }

    pub fn run(self, cancel: &AtomicBool, emit: &mut dyn FnMut(&Progress)) -> Report {
        let mut run = Run {
            cancel,
            emit,
            progress: Progress::default(),
            originals: None,
            steps: Vec::new(),
            report: Report {
                label: self.label(),
                ..Default::default()
            },
        };
        match self {
            Job::Transfer {
                mode,
                sources,
                dest,
                conflict,
                known,
            } => {
                if mode == Mode::Copy {
                    run.progress.total =
                        sources.iter().map(|source| tree_size(source, cancel)).sum();
                }
                run.each(sources, |run, source| {
                    if mode == Mode::Move {
                        known.check(&dest)?;
                        source.parent().map_or(Ok(()), |dir| known.check(dir))?;
                    }
                    run.transfer(source, &dest, mode, conflict)
                });
            }
            Job::Trash(paths) => run.each(paths, |run, path| {
                let trashed = trash::delete(path)?;
                run.undoable(Step::Restore(trashed));
                Ok(())
            }),
            Job::Delete(paths) => run.each(paths, |run, path| {
                remove(path)?;
                run.report.touched.push(path.to_path_buf());
                Ok(())
            }),
            Job::Rename { from, to, known } => run.each(vec![from], |run, from| {
                known.check_all()?;
                rename_new(from, &to)?;
                run.report.focus = Some(to.clone());
                run.undoable(Step::MoveBack {
                    from: to.clone(),
                    to: from.to_path_buf(),
                });
                Ok(())
            }),
            Job::RenameAll(renames, dir, known) => run.rename_all(&renames, dir, &known),
            Job::Create { path, dir } => run.each(vec![path], |run, path| {
                if dir {
                    fs::create_dir(path)?;
                    run.undoable(Step::RemoveEmptyDir(path.to_path_buf()));
                } else {
                    fs::File::create_new(path)?;
                    run.undoable(Step::Trash(path.to_path_buf()));
                }
                run.report.focus = Some(path.to_path_buf());
                Ok(())
            }),
            Job::Undo(undo) => return run.undo(undo),
        }
        run.report.moved = run
            .steps
            .iter()
            .filter_map(|(step, _)| match step {
                Step::MoveBack { from, to } => Some((to.clone(), from.clone())),
                _ => None,
            })
            .collect();
        if !run.steps.is_empty() {
            run.report.undo = Some(Undo {
                label: run.report.label.clone(),
                steps: run.steps,
            });
        }
        run.report
    }
}

/// A file, directory or link as it was before it was copied. A directory comes before what is in
/// it.
struct Original {
    path: PathBuf,
    is_dir: bool,
    /// Size and time of a file. Not when anything about it changed: removing one of its hard links
    /// counts as that too.
    file: Option<(u64, Option<SystemTime>)>,
    /// Of files too: one put in its place may have the same size and time.
    number: Option<Number>,
}

impl Original {
    fn new(path: &Path, metadata: &fs::Metadata) -> Self {
        Self {
            path: path.to_path_buf(),
            is_dir: metadata.is_dir(),
            file: metadata
                .is_file()
                .then(|| (metadata.len(), metadata.modified().ok())),
            number: place::of_any(path),
        }
    }

    fn is_unchanged(&self) -> io::Result<bool> {
        let now = Self::new(&self.path, &fs::symlink_metadata(&self.path)?);
        Ok((self.is_dir, self.file, self.number) == (now.is_dir, now.file, now.number))
    }
}

/// Removes what was copied. Nothing at all if it is not what it was, or if there is more now:
/// that has no copy. `still` is asked about each, by its index, before any is removed and again
/// right before it is. Fails with whether some of it is gone already.
fn remove_originals(
    originals: &[Original],
    still: impl Fn(usize) -> io::Result<()>,
) -> Result<(), (io::Error, bool)> {
    let copied: HashSet<&Path> = originals.iter().map(|one| one.path.as_path()).collect();
    let changed = |path: &Path| {
        let path = path.display();
        io::Error::other(format!("{path} was changed while it was copied"))
    };
    let check = || -> io::Result<()> {
        for (index, original) in originals.iter().enumerate() {
            still(index)?;
            if !original.is_unchanged()? {
                return Err(changed(&original.path));
            }
            if original.is_dir {
                for entry in fs::read_dir(&original.path)? {
                    let path = entry?.path();
                    if !copied.contains(path.as_path()) {
                        return Err(changed(&path));
                    }
                }
            }
        }
        Ok(())
    };
    check().map_err(|error| (error, false))?;
    for (removed, (index, original)) in originals.iter().enumerate().rev().enumerate() {
        let path = &original.path;
        still(index).map_err(|error| (error, removed > 0))?;
        // Again right before, as it may have been replaced while others were removed.
        if !original
            .is_unchanged()
            .map_err(|error| (error, removed > 0))?
        {
            return Err((changed(path), removed > 0));
        }
        // As it was copied, never emptying what took its place just now.
        let result = if original.is_dir {
            fs::remove_dir(path)
        } else {
            match fs::remove_file(path) {
                // On Windows a link to a directory is removed as a directory.
                Err(_) if cfg!(windows) && original.file.is_none() => fs::remove_dir(path),
                other => other,
            }
        };
        result.map_err(|error| (error, removed > 0))?;
    }
    Ok(())
}

struct Run<'a> {
    cancel: &'a AtomicBool,
    emit: &'a mut dyn FnMut(&Progress),
    progress: Progress,
    /// What was copied, when that is to be removed afterwards.
    originals: Option<Vec<Original>>,
    steps: Vec<(Step, Places)>,
    report: Report,
}

impl Run<'_> {
    /// Right after the change that `step` undoes.
    fn undoable(&mut self, step: Step) {
        self.report.touched.extend(step.paths());
        let places = step.places();
        self.steps.push((step, places));
    }
    fn each(
        &mut self,
        paths: Vec<PathBuf>,
        mut action: impl FnMut(&mut Self, &Path) -> io::Result<()>,
    ) {
        self.report.total = paths.len();
        for path in paths {
            if self.cancel.load(Ordering::Relaxed) {
                self.report.cancelled = true;
                break;
            }
            self.progress.current = file_name(&path);
            (self.emit)(&self.progress);
            match action(self, &path) {
                Ok(()) => self.report.done += 1,
                Err(error) if is_cancelled(&error) => {
                    self.report.cancelled = true;
                    break;
                }
                Err(error) => self
                    .report
                    .errors
                    .push(format!("{}: {error}", path.display())),
            }
        }
    }

    fn rename_all(&mut self, renames: &[Rename], dir: Option<PathBuf>, known: &Known) {
        self.report.total = renames.len();
        if self.cancel.load(Ordering::Relaxed) {
            self.report.cancelled = true;
            return;
        }
        let error = match check_links(renames) {
            Ok(found) if dir.is_none_or(|dir| dir == found) => known
                .check_all()
                .err()
                .map(|error| format!("nothing renamed: {error}")),
            Ok(found) => Some(format!(
                "nothing renamed: the files are now in {}",
                found.display()
            )),
            Err(error) => Some(format!("{error:#}")),
        };
        if let Some(error) = error {
            self.report.errors.push(error);
            return;
        }
        // What is in a directory comes before the directory, whose old path is gone afterwards.
        let depth = |(from, _): &Rename| from.components().count();
        let mut renames = renames.to_vec();
        renames.sort_by_key(|rename| std::cmp::Reverse(depth(rename)));
        for level in renames.chunk_by(|a, b| depth(a) == depth(b)) {
            if self.cancel.load(Ordering::Relaxed) {
                self.report.cancelled = true;
                break;
            }
            // Only at the last level no directory above is still renamed.
            let below = self.report.focus.take();
            self.rename_level(level);
            if self.report.focus.is_none() {
                self.report.focus = below;
            }
        }
    }

    fn rename_level(&mut self, renames: &[Rename]) {
        let leaving = leaving(renames);
        let (waiting, free): (Vec<_>, Vec<_>) = renames
            .iter()
            .partition(|rename| waits_for_another(&leaving, rename));
        // Everything whose new name is still in use steps aside first. Then all names are free.
        let mut aside = Vec::new();
        for (from, to) in waiting {
            let partial = partial_path(from.parent().unwrap_or(from));
            match self.rename_step(from, &partial) {
                Ok(()) => aside.push((from, partial, to)),
                Err(error) => self.rename_failed(from, &error),
            }
        }
        for (from, to) in free {
            match self.rename_step(from, to) {
                Ok(()) => self.renamed(to),
                Err(error) => self.rename_failed(from, &error),
            }
        }
        for (from, partial, to) in aside {
            let Err(error) = self.rename_step(&partial, to) else {
                self.renamed(to);
                continue;
            };
            self.rename_failed(from, &error);
            match rename_new(&partial, from) {
                Ok(()) => self.steps.retain(
                    |(step, _)| !matches!(step, Step::MoveBack { from, .. } if *from == partial),
                ),
                Err(error) => self.report.errors.push(format!(
                    "{} is now called {}: {error}",
                    from.display(),
                    file_name(&partial)
                )),
            }
        }
    }

    fn rename_step(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        rename_new(from, to)?;
        self.undoable(Step::MoveBack {
            from: to.to_path_buf(),
            to: from.to_path_buf(),
        });
        Ok(())
    }

    fn renamed(&mut self, to: &Path) {
        self.report.done += 1;
        self.report.focus.get_or_insert_with(|| to.to_path_buf());
    }

    fn rename_failed(&mut self, from: &Path, error: &io::Error) {
        self.report
            .errors
            .push(format!("{}: {error}", from.display()));
    }

    /// Latest step first. Steps that fail stay undoable, and so does everything that was in a
    /// directory that didn't move back: its old path may now belong to something else.
    /// Spelled as the file system compares names, since the paths come from the user.
    fn undo(mut self, undo: Undo) -> Report {
        self.report.total = undo.steps.len();
        let mut left = Vec::new();
        let mut stuck: Vec<PathBuf> = Vec::new();
        for (step, places) in undo.steps.into_iter().rev() {
            if self.cancel.load(Ordering::Relaxed) {
                self.report.cancelled = true;
            }
            let in_stuck = |path: &Path| {
                stuck
                    .iter()
                    .any(|dir| Path::new(&key(path)).starts_with(dir))
            };
            let blocked = match &step {
                Step::MoveBack { from, to } => in_stuck(from) || in_stuck(to),
                Step::Trash(path) | Step::RemoveEmptyDir(path) => in_stuck(path),
                Step::Restore(item) => in_stuck(&item.original),
            };
            if self.report.cancelled || blocked {
                // What it would have brought back is not there either.
                if blocked && let Step::MoveBack { to, .. } = &step {
                    stuck.push(PathBuf::from(key(to)));
                }
                left.push((step, places));
                continue;
            }
            let same = step.check(&places);
            let (path, result) = match &step {
                Step::Trash(path) => (path, same.and_then(|()| trash::delete(path).map(drop))),
                Step::MoveBack { from, to } => (from, same.and_then(|()| self.move_new(from, to))),
                Step::Restore(item) => (&item.original, same.and_then(|()| trash::restore(item))),
                Step::RemoveEmptyDir(path) => (path, same.and_then(|()| fs::remove_dir(path))),
            };
            match result {
                Ok(()) => {
                    self.report.done += 1;
                    self.report.touched.extend(step.paths());
                    if let Step::MoveBack { from, to } = &step {
                        self.report.focus = Some(to.clone());
                        self.report.moved.push((from.clone(), to.clone()));
                    }
                }
                Err(error) => {
                    if is_cancelled(&error) {
                        self.report.cancelled = true;
                    } else {
                        self.report
                            .errors
                            .push(format!("{}: {error}", path.display()));
                    }
                    // Its old path is where whatever was in it would go back to.
                    if let Step::MoveBack { to, .. } = &step {
                        stuck.push(PathBuf::from(key(to)));
                    }
                    left.push((step, places));
                }
            }
        }
        left.reverse();
        if !left.is_empty() {
            self.report.undo = Some(Undo {
                label: undo.label,
                steps: left,
            });
        }
        self.report
    }

    fn transfer(
        &mut self,
        source: &Path,
        dest: &Path,
        mode: Mode,
        conflict: Conflict,
    ) -> io::Result<()> {
        let name = source
            .file_name()
            .ok_or_else(|| invalid("this can't be copied or moved"))?;
        let mut target = dest.join(name);
        let mut replace = false;
        if is_in(source, dest) {
            if mode == Mode::Move {
                return Err(invalid("already in this directory"));
            }
            target = free_name(&target);
        } else if exists(&target) {
            match conflict {
                Conflict::Skip => return Err(io::ErrorKind::AlreadyExists.into()),
                Conflict::KeepBoth => target = free_name(&target),
                Conflict::Replace => replace = true,
            }
        }
        if contains(source, dest) {
            return Err(invalid("the destination is inside the source"));
        }
        // A directory that holds the source can't be replaced by it.
        if replace && contains(&target, source) {
            return Err(invalid(
                "the source is inside the directory it would replace",
            ));
        }

        match mode {
            Mode::Copy => {
                let partial = self.copy_partial(source, dest)?;
                self.place(&partial, &target, replace)?;
                self.undoable(Step::Trash(target.clone()));
            }
            Mode::Move => {
                if replace {
                    // Off this file system the replaced file must stay until the copy is complete.
                    match self.set_aside(&target, |target| rename_new(source, target)) {
                        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                            self.move_by_copy(source, &target, true)?;
                        }
                        other => other?,
                    }
                } else {
                    self.move_new(source, &target)?;
                }
                self.undoable(Step::MoveBack {
                    from: target.clone(),
                    to: source.to_path_buf(),
                });
            }
        }
        self.report.focus = Some(target);
        Ok(())
    }

    fn move_new(&mut self, source: &Path, target: &Path) -> io::Result<()> {
        match rename_new(source, target) {
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                self.move_by_copy(source, target, false)
            }
            other => other,
        }
    }

    fn move_by_copy(&mut self, source: &Path, target: &Path, replace: bool) -> io::Result<()> {
        self.progress.total += tree_size(source, self.cancel);
        let dest = target
            .parent()
            .ok_or_else(|| invalid("no parent directory"))?;
        let parent = source.parent().map(|dir| (dir, place::of_dir(dir)));
        self.originals = Some(Vec::new());
        let partial = self.copy_partial(source, dest);
        let originals = self.originals.take().unwrap_or_default();
        self.place(&partial?, target, replace)?;
        // Where each original was copied to, and what is there now.
        let copies: Vec<(PathBuf, Option<Number>)> = originals
            .iter()
            .map(|original| {
                let inside = original.path.strip_prefix(source).unwrap_or(Path::new(""));
                // Joining nothing would add a separator, which follows a link.
                let copy = if inside.as_os_str().is_empty() {
                    target.to_path_buf()
                } else {
                    target.join(inside)
                };
                let number = place::of_any(&copy);
                (copy, number)
            })
            .collect();
        let copy_is_there = |(copy, number): &(PathBuf, Option<Number>)| {
            exists(copy) && place::of_any(copy) == *number
        };
        // Removing an original is safe only while it is where it was and its copy is still there.
        let still = |index: usize| -> io::Result<()> {
            if let Some((dir, number)) = parent {
                place::check_dir(dir, number)?;
            }
            let copy = &copies[index];
            if !copy_is_there(copy) {
                let copy = copy.0.display();
                return Err(io::Error::other(format!("{copy} is not the copy any more")));
            }
            Ok(())
        };
        place::left(originals.iter().filter_map(|original| {
            let inside = original.path.strip_prefix(source).ok()?;
            // Joining nothing would add a separator, which follows a link.
            let copy = if inside.as_os_str().is_empty() {
                place::of_item(target)
            } else {
                place::of_item(&target.join(inside))
            };
            Some((original.number?, copy?))
        }));
        remove_originals(&originals, still).map_err(|(error, partly)| {
            if partly {
                self.report.touched.push(source.to_path_buf());
            }
            if partly || !copies.first().is_some_and(copy_is_there) {
                self.report.touched.push(target.to_path_buf());
                // Trashing the copy would take what is gone from the original with it, or what is
                // in its place now.
                let what = if partly { "only part of " } else { "" };
                return io::Error::other(format!(
                    "copied, but {what}the original could not be removed: {error}"
                ));
            }
            self.undoable(Step::Trash(target.to_path_buf()));
            io::Error::other(format!(
                "copied, but the original could not be removed: {error}"
            ))
        })
    }

    /// Copies `source` to a temporary name in `dest`, or leaves nothing behind.
    fn copy_partial(&mut self, source: &Path, dest: &Path) -> io::Result<PathBuf> {
        let partial = partial_path(dest);
        // Without this check a failure would clean up a file that isn't ours.
        if exists(&partial) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} is in the way", partial.display()),
            ));
        }
        self.copy_tree(source, &partial)
            .map_err(|error| clean_up(&partial, error))?;
        Ok(partial)
    }

    fn place(&mut self, partial: &Path, target: &Path, replace: bool) -> io::Result<()> {
        let result = if replace {
            self.set_aside(target, |target| rename_new(partial, target))
        } else {
            rename_new(partial, target)
        };
        result.map_err(|error| clean_up(partial, error))
    }

    /// Trashes `target`, then runs `fill` to put something in its place. Brings it back on failure.
    fn set_aside(
        &mut self,
        target: &Path,
        fill: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let trashed = trash::delete(target).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("the existing file can't go to the trash: {error}"),
            )
        })?;
        if let Err(error) = fill(target) {
            return Err(match trash::restore(&trashed) {
                Ok(()) => error,
                Err(restore) => io::Error::other(format!(
                    "{error}; the replaced file is still in the trash: {restore}"
                )),
            });
        }
        self.undoable(Step::Restore(trashed));
        Ok(())
    }

    fn copy_tree(&mut self, source: &Path, target: &Path) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let metadata = fs::symlink_metadata(source)?;
        if let Some(originals) = &mut self.originals {
            originals.push(Original::new(source, &metadata));
        }
        if metadata.is_symlink() {
            return copy_link(source, target);
        }
        if metadata.is_dir() {
            fs::create_dir(target)?;
            for entry in fs::read_dir(source)? {
                let entry = entry?;
                self.copy_tree(&entry.path(), &target.join(entry.file_name()))?;
            }
            return Ok(());
        }
        self.progress.current = file_name(source);
        let start = self.progress.done;
        self.copy_file(source, target)?;
        self.progress.done = start + metadata.len();
        (self.emit)(&self.progress);
        Ok(())
    }

    /// `CopyFileExW` keeps timestamps, attributes and alternate streams.
    #[cfg(windows)]
    fn copy_file(&mut self, source: &Path, target: &Path) -> io::Result<()> {
        use windows::{
            Win32::{
                Foundation::HANDLE,
                Storage::FileSystem::{
                    COPY_FILE_FAIL_IF_EXISTS, COPYPROGRESSROUTINE_PROGRESS, CopyFileExW,
                    LPPROGRESS_ROUTINE_CALLBACK_REASON, PROGRESS_CANCEL, PROGRESS_CONTINUE,
                },
            },
            core::HSTRING,
        };

        struct State<'a, 'b> {
            run: &'a mut Run<'b>,
            start: u64,
        }

        unsafe extern "system" fn on_progress(
            _total: i64,
            transferred: i64,
            _stream_size: i64,
            _stream_transferred: i64,
            _stream: u32,
            _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
            _source: HANDLE,
            _target: HANDLE,
            data: *const core::ffi::c_void,
        ) -> COPYPROGRESSROUTINE_PROGRESS {
            // SAFETY: `data` is the `State` below, which outlives the `CopyFileExW` call and is
            // only reached through this pointer while it runs.
            let state = unsafe { &mut *(data as *mut State) };
            if state.run.cancel.load(Ordering::Relaxed) {
                return PROGRESS_CANCEL;
            }
            state.run.progress.done = state.start + transferred as u64;
            (state.run.emit)(&state.run.progress);
            PROGRESS_CONTINUE
        }

        let start = self.progress.done;
        let mut state = State { run: self, start };
        // SAFETY: the strings and `state` outlive the call.
        let result = unsafe {
            CopyFileExW(
                &HSTRING::from(extended(source).as_path()),
                &HSTRING::from(extended(target).as_path()),
                Some(on_progress),
                Some(&raw mut state as *const _),
                None,
                COPY_FILE_FAIL_IF_EXISTS,
            )
        };
        result.map_err(|error| {
            if self.cancel.load(Ordering::Relaxed) {
                cancelled()
            } else {
                // The low word of a Win32 HRESULT is the error code `io::Error` understands.
                io::Error::from_raw_os_error(error.code().0 & 0xFFFF)
            }
        })
    }

    /// Clones when the file system can, but reports progress once per file.
    #[cfg(target_os = "macos")]
    fn copy_file(&mut self, source: &Path, target: &Path) -> io::Result<()> {
        fs::copy(source, target).map(drop)
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn copy_file(&mut self, source: &Path, target: &Path) -> io::Result<()> {
        use std::io::{Read, Write};
        let mut reader = fs::File::open(source)?;
        let metadata = reader.metadata()?;
        if !metadata.is_file() {
            return Err(invalid("not a regular file"));
        }
        let mut writer = fs::File::create_new(target)?;
        let mut buffer = vec![0; 1 << 20];
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            writer.write_all(&buffer[..read])?;
            self.progress.done += read as u64;
            (self.emit)(&self.progress);
        }
        writer.set_permissions(metadata.permissions())?;
        writer.set_modified(metadata.modified()?)
    }
}

#[cfg(unix)]
fn copy_link(source: &Path, target: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(source)?, target)
}

#[cfg(windows)]
fn copy_link(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let link = fs::read_link(source)?;
    // Junctions come back as symbolic links. Both need Developer Mode or administrator rights.
    if source.is_dir() {
        symlink_dir(link, target)
    } else {
        symlink_file(link, target)
    }
}

/// A temporary name in `dir`.
fn partial_path(dir: &Path) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".futae-{}-{number}.partial", std::process::id()))
}

/// Renames without ever overwriting.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (extended(from), extended(to));
    match renamore::rename_exclusive(&from, &to) {
        // Some file systems have no atomic form of this.
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
            renamore::rename_exclusive_fallback(&from, &to).map(drop)
        }
        other => other,
    }
}

/// The form of a path that Windows calls accept beyond 260 characters.
#[cfg(windows)]
pub(super) fn extended(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut text = absolute.into_os_string();
    let shown = text.to_string_lossy();
    if shown.starts_with(r"\\?\") || shown.starts_with(r"\\.\") {
        return text.into();
    }
    if shown.starts_with(r"\\") {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let share: Vec<u16> = text.encode_wide().skip(2).collect();
        let mut path = std::ffi::OsString::from(r"\\?\UNC\");
        path.push(std::ffi::OsString::from_wide(&share));
        return path.into();
    }
    let mut path = std::ffi::OsString::from(r"\\?\");
    path.push(std::mem::take(&mut text));
    path.into()
}

#[cfg(not(windows))]
fn extended(path: &Path) -> PathBuf {
    path.to_path_buf()
}

fn remove(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        // Doesn't follow links inside.
        return fs::remove_dir_all(path);
    }
    match fs::remove_file(path) {
        // On Windows a link to a directory is removed as a directory.
        Err(_) if cfg!(windows) && metadata.is_symlink() => fs::remove_dir(path),
        other => other,
    }
}

fn clean_up(partial: &Path, error: io::Error) -> io::Error {
    if exists(partial)
        && let Err(left) = remove(partial)
    {
        return io::Error::other(format!(
            "{error}; {} is left over: {left}",
            partial.display()
        ));
    }
    error
}

pub fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Whether `source` sits directly in `dir`, however either is spelled.
fn is_in(source: &Path, dir: &Path) -> bool {
    match (source.parent().map(Path::canonicalize), dir.canonicalize()) {
        (Some(Ok(parent)), Ok(dir)) => parent == dir,
        _ => false,
    }
}

/// Whether `inner` is `outer` or somewhere below it. A link contains nothing: only the link itself
/// is copied, moved or trashed.
fn contains(outer: &Path, inner: &Path) -> bool {
    if fs::symlink_metadata(outer).is_ok_and(|metadata| metadata.is_symlink()) {
        return false;
    }
    match (outer.canonicalize(), inner.canonicalize()) {
        (Ok(outer), Ok(inner)) => inner.starts_with(outer),
        _ => false,
    }
}

/// `name (1).ext`, or the first number that is free.
fn free_name(path: &Path) -> PathBuf {
    let is_dir = path.is_dir();
    let stem = if is_dir {
        path.file_name()
    } else {
        path.file_stem()
    }
    .unwrap_or_default();
    let extension = if is_dir { None } else { path.extension() };
    (1u32..)
        .map(|number| {
            let mut name = stem.to_os_string();
            name.push(format!(" ({number})"));
            if let Some(extension) = extension {
                name.push(".");
                name.push(extension);
            }
            path.with_file_name(name)
        })
        .find(|path| !exists(path))
        .expect("some number is free")
}

/// Stops counting once cancelled, so that a cancelled job doesn't walk the sources first.
fn tree_size(path: &Path, cancel: &AtomicBool) -> u64 {
    if cancel.load(Ordering::Relaxed) {
        return 0;
    }
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return 0;
    };
    if metadata.is_dir() {
        fs::read_dir(path).map_or(0, |entries| {
            entries
                .flatten()
                .take_while(|_| !cancel.load(Ordering::Relaxed))
                .map(|entry| tree_size(&entry.path(), cancel))
                .sum()
        })
    } else if metadata.is_symlink() {
        0
    } else {
        metadata.len()
    }
}

/// The names in `dest` that `sources` would collide with. A file that is in there already isn't one.
pub fn taken(sources: &[PathBuf], dest: &Path) -> Vec<String> {
    sources
        .iter()
        .filter_map(|source| {
            let name = source.file_name()?;
            let taken = exists(&dest.join(name)) && !is_in(source, dest);
            taken.then(|| name.to_string_lossy().into_owned())
        })
        .collect()
}

/// Creates what the user typed: a file, or a directory if `dir` or with a trailing `/`.
pub fn create(parent: &Path, typed: &str, dir: bool) -> io::Result<Job> {
    let name = typed.trim_end_matches(['/', '\\']);
    check_name(name)?;
    Ok(Job::Create {
        path: parent.join(name),
        dir: dir || name != typed,
    })
}

/// `None` if the name stays the same.
pub fn rename(from: &Path, name: &str, known: Known) -> io::Result<Option<Job>> {
    check_name(name)?;
    let to = from.with_file_name(name);
    Ok((to != from).then(|| Job::Rename {
        from: from.to_path_buf(),
        to,
        known,
    }))
}

/// Checks a name typed by the user.
pub fn check_name(name: &str) -> io::Result<()> {
    // On Windows `a:b` would silently write a hidden stream of the file `a`.
    let forbidden: &[char] = if cfg!(windows) {
        &['/', '\\', ':']
    } else {
        &['/']
    };
    if name.is_empty() || name == "." || name == ".." || name.contains(forbidden) {
        return Err(invalid("not a valid name"));
    }
    Ok(())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

fn is_cancelled(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Interrupted
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _root: tempfile::TempDir,
        from: PathBuf,
        to: PathBuf,
    }

    fn fixture() -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let (from, to) = (root.path().join("from"), root.path().join("to"));
        fs::create_dir_all(from.join("sub")).unwrap();
        fs::create_dir(&to).unwrap();
        fs::write(from.join("議事録.txt"), "new").unwrap();
        fs::write(from.join("sub/x"), "x").unwrap();
        Fixture {
            _root: root,
            from,
            to,
        }
    }

    fn run(job: Job) -> Report {
        job.run(&AtomicBool::new(false), &mut |_| {})
    }

    fn transfer(mode: Mode, sources: &[PathBuf], dest: &Path, conflict: Conflict) -> Report {
        run(Job::Transfer {
            mode,
            sources: sources.to_vec(),
            dest: dest.to_path_buf(),
            conflict,
            known: Known::default(),
        })
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn copy_skips_existing_names_and_leaves_no_partial_files() {
        let f = fixture();
        fs::write(f.to.join("議事録.txt"), "old").unwrap();
        let report = transfer(
            Mode::Copy,
            &[f.from.join("議事録.txt"), f.from.join("sub")],
            &f.to,
            Conflict::Skip,
        );
        assert_eq!((report.done, report.errors.len()), (1, 1));
        assert_eq!(fs::read_to_string(f.to.join("議事録.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(f.to.join("sub/x")).unwrap(), "x");
        assert_eq!(names(&f.to), ["sub", "議事録.txt"]);
    }

    #[test]
    fn keeping_both_and_pasting_in_place_find_a_free_name() {
        let f = fixture();
        fs::write(f.to.join("議事録.txt"), "old").unwrap();
        transfer(
            Mode::Copy,
            &[f.from.join("議事録.txt")],
            &f.to,
            Conflict::KeepBoth,
        );
        assert_eq!(
            fs::read_to_string(f.to.join("議事録 (1).txt")).unwrap(),
            "new"
        );
        transfer(Mode::Copy, &[f.from.join("sub")], &f.from, Conflict::Skip);
        assert_eq!(fs::read_to_string(f.from.join("sub (1)/x")).unwrap(), "x");
    }

    #[test]
    fn a_directory_never_goes_into_itself() {
        let f = fixture();
        for mode in [Mode::Copy, Mode::Move] {
            let report = transfer(
                mode,
                std::slice::from_ref(&f.from),
                &f.from.join("sub"),
                Conflict::Skip,
            );
            assert_eq!(report.errors.len(), 1, "{mode:?}");
        }
        assert_eq!(names(&f.from.join("sub")), ["x"]);
    }

    #[test]
    fn move_and_rename_can_be_undone() {
        let f = fixture();
        let report = transfer(Mode::Move, &[f.from.join("sub")], &f.to, Conflict::Skip);
        assert!(f.to.join("sub/x").exists() && !f.from.join("sub").exists());
        let report = run(Job::Undo(report.undo.unwrap()));
        assert!(report.errors.is_empty() && report.undo.is_none());
        assert!(f.from.join("sub/x").exists() && !f.to.join("sub").exists());

        let (old, new) = (f.from.join("議事録.txt"), f.from.join("議事録2.txt"));
        let report = run(Job::Rename {
            from: old.clone(),
            to: new.clone(),
            known: Known::default(),
        });
        // Something new took the old name: undo must refuse, and stay available.
        fs::write(&old, "other").unwrap();
        let report = run(Job::Undo(report.undo.unwrap()));
        assert_eq!(report.errors.len(), 1);
        assert_eq!(fs::read_to_string(&old).unwrap(), "other");
        fs::remove_file(&old).unwrap();
        assert!(run(Job::Undo(report.undo.unwrap())).errors.is_empty());
        assert_eq!(fs::read_to_string(&old).unwrap(), "new");
    }

    #[test]
    fn swapped_and_shifted_names_rename_and_undo() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let contents = || -> Vec<(String, String)> {
            let read = |name: String| (name.clone(), fs::read_to_string(path(&name)).unwrap());
            names(dir.path()).into_iter().map(read).collect()
        };
        for name in ["a", "b", "c", "x", "y"] {
            fs::write(path(name), name).unwrap();
        }
        let before = contents();
        // a and b swap, x takes the place of y, and c only changes its case.
        let renames = [("a", "b"), ("b", "a"), ("x", "y"), ("y", "z"), ("c", "C")];
        let renames = renames.map(|(from, to)| (path(from), path(to))).to_vec();
        let report = run(Job::RenameAll(renames, None, Known::default()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.done, 5);
        let expected = [("C", "c"), ("a", "b"), ("b", "a"), ("y", "x"), ("z", "y")];
        assert_eq!(contents(), expected.map(|(n, c)| (n.into(), c.into())));
        assert!(run(Job::Undo(report.undo.unwrap())).errors.is_empty());
        assert_eq!(contents(), before);
    }

    #[test]
    fn a_directory_and_what_is_in_it_are_renamed_together() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        for name in ["a", "b"] {
            fs::create_dir(path(name)).unwrap();
            fs::write(path(name).join("x"), name).unwrap();
            fs::write(path(name).join("y"), "").unwrap();
        }
        let renames = [
            ("a", "b"),
            ("a/x", "a/y"),
            ("a/y", "a/x"),
            ("b", "a"),
            ("b/x", "b/z"),
        ];
        let renames = renames.map(|(from, to)| (path(from), path(to))).to_vec();
        let report = run(Job::RenameAll(renames, None, Known::default()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.done, 5);
        assert!(report.focus.unwrap().exists());
        assert_eq!(fs::read_to_string(path("b/y")).unwrap(), "a");
        assert_eq!(fs::read_to_string(path("a/z")).unwrap(), "b");
        // Following the moves leads from the old path to the new one, and back after an undo.
        let follow = |moved: &[Rename], mut path: PathBuf| {
            for (from, to) in moved {
                if let Ok(rest) = path.strip_prefix(from) {
                    path = to.join(rest);
                }
            }
            path
        };
        assert_eq!(
            follow(&report.moved, path("a").join("x")),
            path("b").join("y")
        );
        let report = run(Job::Undo(report.undo.unwrap()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(
            follow(&report.moved, path("b").join("y")),
            path("a").join("x")
        );
        assert_eq!(fs::read_to_string(path("a/x")).unwrap(), "a");
        assert_eq!(fs::read_to_string(path("b/x")).unwrap(), "b");
    }

    #[test]
    fn undo_leaves_what_was_in_a_directory_that_cant_move_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        fs::create_dir(path("a")).unwrap();
        fs::write(path("a/x"), "mine").unwrap();
        // Where names ignore case, `A` is the same directory.
        let a = if cfg!(any(windows, target_os = "macos")) {
            "A"
        } else {
            "a"
        };
        let (x, y) = (format!("{a}/x"), format!("{a}/y"));
        let renames = [("a", "b"), (x.as_str(), y.as_str())];
        let renames = renames.map(|(from, to)| (path(from), path(to))).to_vec();
        let report = run(Job::RenameAll(renames, None, Known::default()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        // Someone else makes a new `a` with a `y` in it.
        fs::create_dir(path("a")).unwrap();
        fs::write(path("a/y"), "theirs").unwrap();
        let report = run(Job::Undo(report.undo.unwrap()));
        assert_eq!((report.done, report.errors.len()), (0, 1));
        assert_eq!(fs::read_to_string(path("a/y")).unwrap(), "theirs");
        assert_eq!(fs::read_to_string(path("b/y")).unwrap(), "mine");
        // Once the way is clear, the whole undo still works.
        fs::remove_dir_all(path("a")).unwrap();
        let report = run(Job::Undo(report.undo.unwrap()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(fs::read_to_string(path("a/x")).unwrap(), "mine");
    }

    #[test]
    fn undo_leaves_what_was_in_a_swapped_directory_that_cant_move_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        fs::create_dir(path("a")).unwrap();
        fs::write(path("a/x"), "mine").unwrap();
        fs::create_dir(path("b")).unwrap();
        fs::write(path("b/y"), "b's").unwrap();
        let renames = [("a", "b"), ("b", "a"), ("a/x", "a/y")];
        let renames = renames.map(|(from, to)| (path(from), path(to))).to_vec();
        let report = run(Job::RenameAll(renames, None, Known::default()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        // Someone else takes the temporary names the swap went through.
        let partials: Vec<_> = report
            .moved
            .iter()
            .map(|(_, to)| to)
            .filter(|to| to.to_string_lossy().ends_with(".partial"))
            .collect();
        assert_eq!(partials.len(), 2);
        for partial in &partials {
            fs::write(partial, "theirs").unwrap();
        }
        let report = run(Job::Undo(report.undo.unwrap()));
        assert_eq!((report.done, report.errors.len()), (0, 2));
        assert_eq!(fs::read_to_string(path("a/y")).unwrap(), "b's");
        assert_eq!(fs::read_to_string(path("b/y")).unwrap(), "mine");
        // Once the way is clear, the whole undo still works.
        for partial in &partials {
            fs::remove_file(partial).unwrap();
        }
        let report = run(Job::Undo(report.undo.unwrap()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(fs::read_to_string(path("a/x")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(path("b/y")).unwrap(), "b's");
    }

    #[test]
    fn rename_all_refuses_a_directory_replaced_by_a_link_after_it_was_planned() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        fs::create_dir(path("a")).unwrap();
        fs::write(path("a/x"), "").unwrap();
        let renames = [("a", "b"), ("a/x", "a/y")];
        let renames: Vec<_> = renames.map(|(from, to)| (path(from), path(to))).to_vec();
        assert!(check_links(&renames).is_ok());
        let inside = vec![renames[1].clone()];
        let planned = check_links(&inside).unwrap();
        // Before the job runs, `a` makes way for a link to an unrelated directory.
        fs::rename(path("a"), path("kept")).unwrap();
        fs::create_dir(path("other")).unwrap();
        fs::write(path("other/x"), "unrelated").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("other", path("a")).unwrap();
        // A junction needs no privilege.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(path("a"))
                .arg(path("other"))
                .output()
                .unwrap()
                .status
                .success()
        );
        let report = run(Job::RenameAll(renames, None, Known::default()));
        assert_eq!((report.done, report.errors.len()), (0, 1));
        assert!(report.undo.is_none());
        assert_eq!(fs::read_to_string(path("other/x")).unwrap(), "unrelated");
        assert!(path("a").exists() && !path("b").exists());
        // Also if that is the directory they are all in.
        let report = run(Job::RenameAll(inside, Some(planned), Known::default()));
        assert_eq!((report.done, report.errors.len()), (0, 1));
        assert!(path("other/x").exists());
    }

    /// Puts a directory with other files in the place of `dir`, which moves to the returned path.
    fn replace(dir: &Path, files: &[&str]) -> PathBuf {
        let kept = dir.with_extension("kept");
        // Two directories created at the same tick of the clock can't always be told apart.
        std::thread::sleep(std::time::Duration::from_millis(30));
        fs::rename(dir, &kept).unwrap();
        fs::create_dir(dir).unwrap();
        for file in files {
            fs::write(dir.join(file), "unrelated").unwrap();
        }
        kept
    }

    #[test]
    fn undo_leaves_a_directory_that_took_the_place_of_another() {
        let f = fixture();
        let sub = f.from.join("sub");
        let renamed = run(rename(&sub.join("x"), "y", Known::default())
            .unwrap()
            .unwrap());
        let kept = replace(&sub, &["y"]);
        let report = run(Job::Undo(renamed.undo.unwrap()));
        assert_eq!((report.done, report.errors.len()), (0, 1));
        assert_eq!(names(&sub), ["y"]);
        // It can be undone once the directory is back.
        fs::remove_dir_all(&sub).unwrap();
        fs::rename(&kept, &sub).unwrap();
        let report = run(Job::Undo(report.undo.unwrap()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(names(&sub), ["x"]);

        // The same for a directory that was itself moved.
        let moved = transfer(Mode::Move, &[sub], &f.to, Conflict::Skip);
        replace(&f.to.join("sub"), &["z"]);
        let report = run(Job::Undo(moved.undo.unwrap()));
        assert_eq!((report.done, report.errors.len()), (0, 1));
        assert_eq!(names(&f.to.join("sub")), ["z"]);
    }

    #[test]
    fn undo_follows_files_that_were_saved_by_replacing_them() {
        let f = fixture();
        let sub = f.from.join("sub");
        let renamed = run(rename(&sub.join("x"), "y", Known::default())
            .unwrap()
            .unwrap());
        fs::write(sub.join("new"), "saved").unwrap();
        fs::rename(sub.join("new"), sub.join("y")).unwrap();
        let report = run(Job::Undo(renamed.undo.unwrap()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(fs::read_to_string(sub.join("x")).unwrap(), "saved");
    }

    #[test]
    fn undo_follows_a_directory_that_was_on_another_file_system_meanwhile() {
        let f = fixture();
        let (sub, away) = (f.from.join("sub"), f.to.join("sub"));
        let renamed = run(rename(&sub.join("x"), "y", Known::default())
            .unwrap()
            .unwrap());
        let cancel = AtomicBool::new(false);
        let mut there_and_back = Run {
            cancel: &cancel,
            emit: &mut |_| {},
            progress: Progress::default(),
            originals: None,
            steps: Vec::new(),
            report: Report::default(),
        };
        there_and_back.move_by_copy(&sub, &away, false).unwrap();
        there_and_back.move_by_copy(&away, &sub, false).unwrap();
        let report = run(Job::Undo(renamed.undo.unwrap()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(names(&sub), ["x"]);

        // What takes the place of the one that came back is still another directory.
        let renamed = run(rename(&sub.join("x"), "y", Known::default())
            .unwrap()
            .unwrap());
        there_and_back.move_by_copy(&sub, &away, false).unwrap();
        there_and_back.move_by_copy(&away, &sub, false).unwrap();
        replace(&sub, &["y"]);
        let report = run(Job::Undo(renamed.undo.unwrap()));
        assert_eq!((report.done, report.errors.len()), (0, 1));
        assert_eq!(names(&sub), ["y"]);
    }

    #[test]
    fn a_directory_replaced_since_it_was_listed_is_left_alone() {
        let f = fixture();
        let (sub, x) = (f.from.join("sub"), f.from.join("sub/x"));
        let listed = || {
            let mut known = Known::default();
            for dir in [&sub, &f.to] {
                let listing = crate::core::pane::list_shown(dir, Default::default());
                known.add(dir, listing.unwrap().0);
            }
            known
        };
        let known = listed();
        replace(&sub, &["x"]);
        let move_x = |known| Job::Transfer {
            mode: Mode::Move,
            sources: vec![x.clone()],
            dest: f.to.clone(),
            conflict: Conflict::Skip,
            known,
        };
        for job in [
            rename(&x, "y", known.clone()).unwrap().unwrap(),
            Job::RenameAll(vec![(x.clone(), sub.join("y"))], None, known.clone()),
            move_x(known),
        ] {
            let report = run(job);
            assert_eq!((report.done, report.errors.len()), (0, 1));
            assert!(report.undo.is_none());
        }
        assert_eq!((names(&sub).len(), names(&f.to).len()), (1, 0));
        // Listed again, it is the one the user means.
        let report = run(move_x(listed()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(names(&f.to), ["x"]);
    }

    #[test]
    fn a_cancelled_rename_all_changes_nothing() {
        let f = fixture();
        let before = names(&f.from);
        let cancel = AtomicBool::new(true);
        let report = Job::RenameAll(
            vec![(f.from.join("sub"), f.from.join("new"))],
            None,
            Known::default(),
        )
        .run(&cancel, &mut |_| {});
        assert!(report.cancelled && report.undo.is_none());
        assert_eq!(names(&f.from), before);
    }

    #[test]
    fn a_failed_rename_keeps_the_old_name() {
        let f = fixture();
        let (a, b) = (f.from.join("sub"), f.from.join("gone"));
        // `gone` doesn't exist, and `taken` appeared after the check.
        fs::write(f.from.join("taken"), "").unwrap();
        let before = names(&f.from);
        let renames = vec![(a, f.from.join("taken")), (b, f.from.join("new"))];
        let report = run(Job::RenameAll(renames, None, Known::default()));
        assert_eq!((report.done, report.errors.len()), (0, 2));
        assert_eq!(names(&f.from), before);
    }

    #[test]
    fn moving_across_file_systems_copies_then_removes_the_original() {
        let f = fixture();
        let cancel = AtomicBool::new(false);
        let mut run = Run {
            cancel: &cancel,
            emit: &mut |_| {},
            progress: Progress::default(),
            originals: None,
            steps: Vec::new(),
            report: Report::default(),
        };
        run.move_by_copy(&f.from.join("sub"), &f.to.join("sub"), false)
            .unwrap();
        assert_eq!(names(&f.to), ["sub"]);
        assert!(f.to.join("sub/x").exists() && !f.from.join("sub").exists());
    }

    #[test]
    fn moving_across_file_systems_removes_nothing_that_has_no_copy() {
        // What another program does as soon as the only file is copied.
        type Change = fn(&Path) -> io::Result<()>;
        let changes: [Change; 4] = [
            |sub| fs::write(sub.join("new"), "unrelated"),
            |sub| fs::write(sub.join("deep/x"), "edited"),
            // Of the same size and time.
            |sub| {
                let x = sub.join("deep/x");
                let time = fs::metadata(&x)?.modified()?;
                fs::rename(&x, sub.with_extension("kept"))?;
                let file = fs::File::create_new(&x)?;
                io::Write::write_all(&mut &file, b"y")?;
                file.set_modified(time)
            },
            |sub| {
                fs::rename(sub.join("deep"), sub.with_extension("kept"))?;
                fs::create_dir(sub.join("deep"))?;
                fs::write(sub.join("deep/x"), "unrelated")
            },
        ];
        for change in changes {
            let f = fixture();
            let sub = f.from.join("sub");
            fs::create_dir(sub.join("deep")).unwrap();
            fs::rename(sub.join("x"), sub.join("deep/x")).unwrap();
            let mut changed = false;
            // Not while the file is still open, which Windows doesn't allow.
            let mut change_once = |_: &Progress| changed = changed || change(&sub).is_ok();
            let cancel = AtomicBool::new(false);
            let mut run = Run {
                cancel: &cancel,
                emit: &mut change_once,
                progress: Progress::default(),
                originals: None,
                steps: Vec::new(),
                report: Report::default(),
            };
            let error = run
                .move_by_copy(&sub, &f.to.join("sub"), false)
                .unwrap_err();
            assert!(error.to_string().contains("changed"), "{error}");
            assert_eq!(run.steps.len(), 1, "the copy can be undone");
            assert!(sub.join("deep/x").exists());
            // Not always "x": a file can be edited before its copy is complete.
            assert!(f.to.join("sub/deep/x").exists());
        }
    }

    #[test]
    fn moving_across_file_systems_leaves_what_was_moved_into_another_directory() {
        let f = fixture();
        let (sub, kept) = (f.from.join("sub"), f.from.join("sub.kept"));
        let mut changed = false;
        // The same file, in a new directory by the old name. Not while the file is still open.
        let mut change_once = |_: &Progress| {
            changed = changed
                || fs::rename(&sub, &kept)
                    .and_then(|()| fs::create_dir(&sub))
                    .and_then(|()| fs::rename(kept.join("x"), sub.join("x")))
                    .is_ok();
        };
        let cancel = AtomicBool::new(false);
        let mut run = Run {
            cancel: &cancel,
            emit: &mut change_once,
            progress: Progress::default(),
            originals: None,
            steps: Vec::new(),
            report: Report::default(),
        };
        let error = run
            .move_by_copy(&sub.join("x"), &f.to.join("x"), false)
            .unwrap_err();
        assert!(error.to_string().contains("replaced"), "{error}");
        assert!(sub.join("x").exists());
        assert_eq!(fs::read_to_string(f.to.join("x")).unwrap(), "x");
    }

    /// As those of a git repository are.
    #[test]
    fn moving_across_file_systems_removes_read_only_files_and_hard_links() {
        let f = fixture();
        let sub = f.from.join("sub");
        fs::hard_link(sub.join("x"), sub.join("y")).unwrap();
        let mut permissions = fs::metadata(sub.join("x")).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(sub.join("x"), permissions).unwrap();
        let cancel = AtomicBool::new(false);
        let mut run = Run {
            cancel: &cancel,
            emit: &mut |_| {},
            progress: Progress::default(),
            originals: None,
            steps: Vec::new(),
            report: Report::default(),
        };
        run.move_by_copy(&sub, &f.to.join("sub"), false).unwrap();
        assert_eq!(names(&f.to.join("sub")), ["x", "y"]);
        assert!(!sub.exists());
    }

    #[test]
    fn cancelling_a_copy_removes_the_partial_file() {
        let f = fixture();
        let big = f.from.join("big");
        fs::write(&big, vec![7; 32 << 20]).unwrap();
        let cancel = AtomicBool::new(false);
        let report = Job::Transfer {
            mode: Mode::Copy,
            sources: vec![big.clone()],
            dest: f.to.clone(),
            conflict: Conflict::Skip,
            known: Known::default(),
        }
        .run(&cancel, &mut |_| cancel.store(true, Ordering::Relaxed));
        assert!(report.cancelled && report.undo.is_none());
        assert!(names(&f.to).is_empty());
        assert!(big.exists());
    }

    /// Goes through the real recycle bin, and takes everything out again.
    #[cfg(windows)]
    #[test]
    fn replaced_and_trashed_files_come_back() {
        let f = fixture();
        let target = f.to.join("議事録.txt");
        fs::write(&target, "old").unwrap();
        let report = transfer(
            Mode::Move,
            &[f.from.join("議事録.txt")],
            &f.to,
            Conflict::Replace,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        let report = run(Job::Undo(report.undo.unwrap()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(
            fs::read_to_string(f.from.join("議事録.txt")).unwrap(),
            "new"
        );

        let renamed = run(rename(&f.from.join("sub/x"), "y", Known::default())
            .unwrap()
            .unwrap());
        let report = run(Job::Trash(vec![f.from.join("sub")]));
        assert!(!f.from.join("sub").exists());
        let report = run(Job::Undo(report.undo.unwrap()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        // It is the same directory again.
        let report = run(Job::Undo(renamed.undo.unwrap()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(f.from.join("sub/x").exists());

        // The replaced file comes back even when the one that replaced it is gone.
        let report = transfer(
            Mode::Move,
            &[f.from.join("議事録.txt")],
            &f.to,
            Conflict::Replace,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        fs::remove_file(&target).unwrap();
        let report = run(Job::Undo(report.undo.unwrap()));
        assert_eq!((report.done, report.errors.len()), (1, 1));
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
    }

    #[test]
    fn typed_names_can_not_leave_the_directory() {
        for name in ["", ".", "..", "a/b"] {
            assert!(check_name(name).is_err(), "{name:?}");
        }
        #[cfg(windows)]
        assert!(check_name("a:b").is_err());
        assert!(check_name("議事録 (1).txt").is_ok());
    }
}
