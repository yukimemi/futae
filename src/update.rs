//! Updates from GitHub releases, through kaishin.

use std::{fs, path::Path, sync::mpsc, time::Duration};

use anyhow::{Context, Result};
use async_channel::Receiver;
use kaishin::{Checker, KaishinOptions, UpdateOptions};

/// How long the process stays around, without a window, for an update to finish.
const EXIT_WAIT: Duration = Duration::from_secs(60);

fn options() -> KaishinOptions {
    KaishinOptions::new("yukimemi", "futae", "futae", env!("CARGO_PKG_VERSION"))
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("creating the update runtime")
}

/// `--check-update` and `--self-update`. Asking for the update is the confirmation: a program
/// without a console of its own can't ask back.
pub fn run(check_only: bool) -> Result<()> {
    let options = options();
    runtime()?.block_on(async {
        if !check_only {
            let update = UpdateOptions::new().yes(true);
            return kaishin::run_self_update(&options, update).await;
        }
        // kaishin's own message names a subcommand futae doesn't have.
        let latest = kaishin::check_latest_release(&options).await?;
        let current = &options.current_version;
        if kaishin::is_update_available(current, &latest.tag_name)? {
            println!(
                "futae {} is available (installed: {current}). futae --self-update installs it.",
                latest.tag_name
            );
        } else {
            println!("futae {current} is up to date.");
        }
        Ok(())
    })
}

pub struct Background {
    done: mpsc::Receiver<()>,
}

impl Background {
    /// Looks for a newer release, at most once a day, and installs it for the next start.
    /// The receiver gets its version.
    pub fn start() -> (Self, Receiver<String>) {
        let (finished, done) = mpsc::channel();
        let (sender, installed) = async_channel::bounded(1);
        let thread = std::thread::Builder::new()
            .name("update".into())
            .spawn(move || {
                // Dropped at the end, also by a panic, which ends the wait in `finish`.
                let _finished = finished;
                match update() {
                    Ok(Some(version)) => drop(sender.send_blocking(version)),
                    Ok(None) => {}
                    Err(error) => eprintln!("automatic update: {error:#}"),
                }
            });
        if let Err(error) = thread {
            eprintln!("automatic update: {error}");
        }
        (Self { done }, installed)
    }

    /// Exiting while the executable is being replaced could leave none behind.
    pub fn finish(self) {
        self.done.recv_timeout(EXIT_WAIT).ok();
    }
}

fn update() -> Result<Option<String>> {
    let exe = std::env::current_exe().context("locating the running executable")?;
    if let Some(dir) = exe.parent() {
        remove_replaced(dir);
    }
    // Not next to the config, where kaishin would put it.
    let state = dirs::data_local_dir()
        .context("no data directory")?
        .join("futae")
        .join("update.json");
    let checker = Checker::new("futae", options()).state_path(state);
    let installed = runtime()?.block_on(checker.auto_update())?;
    Ok(installed.map(|release| release.tag_name))
}

/// Windows can't delete a running program, so an update moves it aside. kaishin tries to delete it
/// for a while, but futae can stay open for longer than that.
fn remove_replaced(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".futae.") && name.ends_with(".__relocated__.exe") {
            // Fails while another window still runs it.
            fs::remove_file(entry.path()).ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_replaced_executables_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let old = ".futae.12.34.__relocated__.exe";
        let others = ["futae.exe", ".other.12.34.__relocated__.exe"];
        for name in others.into_iter().chain([old]) {
            fs::write(dir.path().join(name), "").unwrap();
        }
        remove_replaced(dir.path());
        assert!(!dir.path().join(old).exists());
        for name in others {
            assert!(dir.path().join(name).exists(), "{name}");
        }
    }
}
