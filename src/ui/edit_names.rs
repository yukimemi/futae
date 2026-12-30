//! Renaming in the editor.
//!
//! What counts is that the file is saved, not that the editor exits: many hand the file to a
//! window that is already open and return at once.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime},
};

use gpui::{Context, Task, Window};
use tempfile::TempDir;

use super::{Confirm, Filer, Level, Prompt};
use crate::core::{items, names};

const POLL: Duration = Duration::from_millis(300);

pub struct NameEdit {
    #[cfg_attr(not(test), expect(dead_code, reason = "deletes the file when dropped"))]
    pub dir: TempDir,
    _watch: Task<()>,
}

/// A saved state of the list. The time tells when the same names were saved again.
type Saved = (SystemTime, Vec<u8>);

fn write_list(text: &str) -> io::Result<(TempDir, PathBuf, Saved)> {
    let dir = tempfile::Builder::new().prefix("futae-").tempdir()?;
    let file = dir.path().join("rename.txt");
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
        // Read before the editor starts, so that no save can be taken for the original.
        let (dir, file, mut known) = match list {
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
                let settled = read == last;
                last = read.clone();
                let Some(saved) = read.filter(|saved| settled && *saved != known) else {
                    continue;
                };
                let text = String::from_utf8_lossy(&saved.1).into_owned();
                known = saved;
                let paths = paths.clone();
                let plan = cx
                    .background_executor()
                    .spawn(async move { names::plan(&paths, &text) });
                let plan = plan.await;
                let updated = this.update_in(cx, |this, window, cx| {
                    this.names_saved(plan, cx);
                    window.activate_window();
                });
                if updated.is_err() {
                    return;
                }
            }
        });
        self.name_edit = Some(NameEdit { dir, _watch: watch });
    }

    fn names_saved(&mut self, plan: Result<Vec<names::Rename>, String>, cx: &mut Context<Self>) {
        // A question about an earlier save is out of date.
        if let Some(Prompt::Confirm(Confirm::Rename(_))) = self.prompt {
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
            Ok(renames) => self.prompt = Some(Prompt::Confirm(Confirm::Rename(renames))),
        }
        cx.notify();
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
