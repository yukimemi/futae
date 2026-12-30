// No console window when started from Explorer.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod core;
mod ui;
mod update;

use std::path::{Path, PathBuf};

use clap::Parser;
use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};

use crate::{
    core::{
        config::{Config, State},
        expand_path,
        keymap::Keymap,
    },
    ui::Filer,
};

/// Keyboard-driven two-pane file manager with vim keys.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Directory of the left pane
    left: Option<String>,
    /// Directory of the right pane
    right: Option<String>,
    /// Config file to use instead of the default ones
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Say whether there is a newer release, and exit
    #[arg(long, exclusive = true)]
    check_update: bool,
    /// Install the newest release, and exit
    #[arg(long, exclusive = true)]
    self_update: bool,
    /// Serve an editor over standard input and output instead of opening a window
    #[arg(long, conflicts_with_all = ["left", "right"])]
    serve: bool,
}

fn main() -> anyhow::Result<()> {
    #[cfg(windows)]
    attach_console();
    let args = Args::parse();
    if args.check_update || args.self_update {
        return update::run(args.check_update);
    }
    if args.serve {
        let config = Config::load(args.config.as_deref())?;
        return core::serve::run(config, std::io::stdin().lock(), std::io::stdout());
    }
    let (config, keymap, warning) = startup_config(args.config.as_deref());

    let current = std::env::current_dir().unwrap_or_default();
    let home = std::env::home_dir().unwrap_or_else(|| current.clone());
    let state = State::load();
    let pick =
        |argument: Option<String>, configured: &Option<String>, remembered: Option<PathBuf>| {
            argument
                .map(|path| expand_path(&path, &current))
                .or_else(|| configured.as_ref().map(|path| expand_path(path, &home)))
                .or_else(|| remembered.filter(|path| path.is_dir()))
                .unwrap_or_else(|| home.clone())
        };
    let dirs = [
        pick(args.left, &config.left, state.left),
        pick(args.right, &config.right, state.right),
    ];

    let (updating, installed) = config.auto_update.then(update::Background::start).unzip();
    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1200.), px(760.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("futae".into()),
                ..Default::default()
            }),
            app_id: Some("futae".into()),
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            cx.new(|cx| {
                let filer = Filer::new(dirs, config, keymap, warning, window, cx);
                if let Some(installed) = installed {
                    Filer::announce_update(installed, cx);
                }
                filer
            })
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
    // Not reached on macOS, where quitting ends the process.
    if let Some(updating) = updating {
        updating.finish();
    }
    Ok(())
}

fn startup_config(path: Option<&Path>) -> (Config, Keymap, Option<String>) {
    match Config::load(path).and_then(|config| config.keymap().map(|keymap| (config, keymap))) {
        Ok((config, keymap)) => (config, keymap, None),
        Err(error) => {
            // UI defaults are safe, but a broken config must not authorize replacing the binary.
            let config = Config {
                auto_update: false,
                ..Config::default()
            };
            let keymap = config.keymap().expect("the default keys are valid");
            (
                config,
                keymap,
                Some(format!("using the default config: {error:#}")),
            )
        }
    }
}

/// Lets `--help` and errors reach the terminal futae was started from.
#[cfg(windows)]
fn attach_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: no preconditions. Fails when there is no console, or one is attached already.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_auto_update_respects_valid_and_invalid_configs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (text, auto_update, invalid) in [
            ("", true, false),
            ("auto_update = false", false, false),
            ("auto_update = false\nfont_size = 100", false, true),
            ("auto_update = false\nunknown_key = true", false, true),
            (
                "auto_update = false\nleft = '{{ missing_function() }}'",
                false,
                true,
            ),
        ] {
            std::fs::write(&path, text).unwrap();
            let (config, _, warning) = startup_config(Some(&path));
            assert_eq!(config.auto_update, auto_update, "{text}");
            assert_eq!(warning.is_some(), invalid, "{text}");
        }
    }
}
