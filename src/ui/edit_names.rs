//! Renaming in the editor.
//!
//! What counts is that the file is saved, not that the editor exits: many hand the file to a
//! window that is already open and return at once.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, SystemTime},
};

use gpui::{Context, Task, Window};
use tempfile::TempDir;

use super::{Confirm, Filer, Level, Prompt};
use crate::core::{items, names, ops::Job, place::Known};

const POLL: Duration = Duration::from_millis(300);
const LIST: &str = "rename.txt";

pub struct NameEdit {
    pub dir: TempDir,
    known: Known,
    _watch: Task<()>,
}

/// A saved state of the list. The time tells when the same names were saved again.
pub(super) type Saved = (SystemTime, Vec<u8>);

fn write_list(text: &str) -> io::Result<(TempDir, PathBuf, Saved)> {
    let dir = tempfile::Builder::new().prefix("futae-").tempdir()?;
    let file = dir.path().join(LIST);
    fs::write(&file, text)?;
    let saved = read_list(&file)?;
    Ok((dir, file, saved))
}

fn read_list(file: &Path) -> io::Result<Saved> {
    Ok((fs::metadata(file)?.modified()?, fs::read(file)?))
}

impl Filer {
    pub(super) fn edit_names(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let list = names::text(&paths)
            .and_then(|text| write_list(&text).map_err(|error| error.to_string()));
        let directories = self.sides[self.active].pane.known(&paths);
        // Read before the editor starts, so that no save can be taken for the original.
        let (dir, file, initial) = match list {
            Ok(list) => list,
            Err(error) => return self.log(Level::Error, error, cx),
        };
        if !cx.is_test() {
            self.open_editor(&file, cx);
        }
        self.log(
            Level::Info,
            format!("editing {}: save the file to rename", items(paths.len())),
            cx,
        );
        let watch = cx.spawn_in(window, async move |this, cx| {
            let mut known = Arc::new(initial);
            let mut last = None;
            loop {
                cx.background_executor().timer(POLL).await;
                let path = file.clone();
                let read = cx
                    .background_executor()
                    .spawn(async move { read_list(&path).ok() });
                let read = read.await;
                // The same twice in a row: an editor may still be writing, or have moved the
                // file away to replace it.
                if read != last {
                    last = read;
                    continue;
                }
                let Some(saved) = last.take().filter(|saved| *saved != *known) else {
                    continue;
                };
                let saved = Arc::new(saved);
                known = saved.clone();
                let paths = paths.clone();
                let plan = cx.background_executor().spawn(async move {
                    let plan = names::plan(&paths, &String::from_utf8_lossy(&saved.1));
                    (plan, saved)
                });
                let (plan, saved) = plan.await;
                let updated = this.update_in(cx, |this, window, cx| {
                    this.names_saved(plan, saved, cx);
                    // Not for mistakes: with an editor that saves by itself, those are only
                    // names that aren't finished yet.
                    if let Some(Prompt::Confirm(Confirm::Rename { .. })) = this.prompt {
                        window.activate_window();
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
        });
        self.name_edit = Some(NameEdit {
            dir,
            known: directories,
            _watch: watch,
        });
    }

    fn names_saved(
        &mut self,
        plan: Result<Vec<names::Rename>, String>,
        saved: Arc<Saved>,
        cx: &mut Context<Self>,
    ) {
        // A question about an earlier save is out of date.
        if let Some(Prompt::Confirm(Confirm::Rename { .. })) = self.prompt {
            self.prompt = None;
        }
        match plan {
            Err(error) => self.log(Level::Error, error, cx),
            Ok(renames) if renames.is_empty() => self.log(Level::Info, "no name changed", cx),
            Ok(_) if self.prompt.is_some() => self.log(
                Level::Error,
                "nothing renamed: another question is open; answer it and save again",
                cx,
            ),
            Ok(renames) => self.prompt = Some(Prompt::Confirm(Confirm::Rename { renames, saved })),
        }
        cx.notify();
    }

    pub(super) fn confirm_names(&mut self, saved: Arc<Saved>, cx: &mut Context<Self>) {
        let edit = self
            .name_edit
            .as_ref()
            .expect("rename confirmation has an editor session");
        let file = edit.dir.path().join(LIST);
        let check = cx.background_executor().spawn(async move {
            let unchanged = read_list(&file).is_ok_and(|current| current == *saved);
            (unchanged, saved)
        });
        cx.spawn(async move |this, cx| {
            let (unchanged, checked) = check.await;
            this.update(cx, |this, cx| {
                // The watcher or a key press may have replaced or dismissed this prompt.
                if !matches!(&this.prompt, Some(Prompt::Confirm(Confirm::Rename { saved, .. }))
                    if Arc::ptr_eq(saved, &checked))
                {
                    return;
                }
                if let Some(Prompt::Confirm(Confirm::Rename { renames, .. })) = this.prompt.take() {
                    if unchanged {
                        let known = this.name_edit.take().map(|edit| edit.known);
                        this.jobs
                            .push(Job::RenameAll(renames, None, known.unwrap_or_default()));
                    } else {
                        this.log(
                            Level::Info,
                            "rename list changed; review the next confirmation",
                            cx,
                        );
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_editor(&mut self, file: &Path, cx: &mut Context<Self>) {
        let configured = self.config.editor.clone();
        let editor = if configured.is_empty() {
            ["VISUAL", "EDITOR"]
                .into_iter()
                .filter_map(|name| std::env::var(name).ok())
                .map(|value| value.split_whitespace().map(String::from).collect())
                .find(|command: &Vec<_>| !command.is_empty())
                .unwrap_or_default()
        } else {
            configured
        };
        let Some((program, arguments)) = editor.split_first() else {
            cx.open_with_system(file);
            return;
        };
        let mut command = Command::new(program);
        command.args(arguments).arg(file);
        self.spawn(command, cx);
    }
}
