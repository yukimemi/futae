// No console window when started from Explorer.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod core;
mod ui;

use std::path::PathBuf;

use clap::Parser;
use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};

use crate::{
    core::{
        config::{Config, State},
        expand_path,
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
}

fn main() {
    #[cfg(windows)]
    attach_console();
    let args = Args::parse();
    let (config, keymap, warning) = match Config::load(args.config.as_deref())
        .and_then(|config| config.keymap().map(|keymap| (config, keymap)))
    {
        Ok((config, keymap)) => (config, keymap, None),
        // There may be no console to print to, and no files are at risk with the defaults.
        Err(error) => {
            let config = Config::default();
            let keymap = config.keymap().expect("the default keys are valid");
            (
                config,
                keymap,
                Some(format!("using the default config: {error:#}")),
            )
        }
    };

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
            cx.new(|cx| Filer::new(dirs, config, keymap, warning, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

/// Lets `--help` and errors reach the terminal futae was started from.
#[cfg(windows)]
fn attach_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: no preconditions. Fails when there is no console, or one is attached already.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}
