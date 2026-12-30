//! Going to what an external picker chose.

use std::{path::Path, time::Duration};

use gpui::{Context, Window};

use super::{Filer, Level};
use crate::core::{pane::is_hidden, pick::Pick};

const POLL: Duration = Duration::from_millis(50);

fn is_hidden_file(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.symlink_metadata()
        .is_ok_and(|metadata| is_hidden(&name, &metadata))
}

impl Filer {
    pub(super) fn pick(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        let side = self.active;
        let dir = self.sides[side].pane.dir.clone();
        let (pick, run) = match Pick::prepare(command, &self.config.terminal, &dir) {
            Ok(prepared) => prepared,
            Err(error) => return self.log(Level::Error, format!("{command}: {error}"), cx),
        };
        let Some(exited) = self.spawn(run, cx) else {
            return;
        };
        let command = command.to_string();
        // Replacing the task gives up on the picker before.
        self.picking = Some(cx.spawn_in(window, async move |this, cx| {
            let mut launcher = Some(exited);
            while !pick.is_done() {
                // Its terminal was closed.
                if pick.is_abandoned() {
                    return;
                }
                // A terminal that fails never runs the script, so nothing would say it's done.
                // One that succeeds may return before the script does.
                if let Some(status) = launcher.as_ref().and_then(|exited| exited.try_recv().ok()) {
                    launcher = None;
                    if pick.is_done() {
                        break;
                    }
                    if pick.ends_with_process {
                        return;
                    }
                    if !status.success() {
                        let error = format!("{command}: terminal failed: {status}");
                        this.update(cx, |this, cx| this.log(Level::Error, error, cx))
                            .ok();
                        return;
                    }
                }
                cx.background_executor().timer(POLL).await;
            }
            let chosen = cx
                .background_executor()
                .spawn(async move {
                    let path = pick.chosen(&dir)?;
                    Ok(path.map(|path| (path.is_dir(), is_hidden_file(&path), path)))
                })
                .await;
            let chosen: Result<_, String> = chosen;
            this.update_in(cx, |this, window, cx| {
                window.activate_window();
                match chosen {
                    Ok(None) => {}
                    Ok(Some((true, _, path))) => this.load(side, path, None, cx),
                    Ok(Some((false, hidden, path))) => {
                        if hidden && !this.options.hidden {
                            this.options.hidden = true;
                            this.reload_side(1 - side, cx);
                        }
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                        if let Some(dir) = path.parent() {
                            this.load(side, dir.to_path_buf(), name, cx);
                        }
                    }
                    Err(error) => this.log(Level::Error, format!("{command}: {error}"), cx),
                }
            })
            .ok();
        }));
    }
}
