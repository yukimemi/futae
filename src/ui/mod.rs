//! The window: state and what the keys do. Drawing is in `render`.

mod edit_names;
mod icons;
mod input;
mod log;
mod pick;
mod preview;
mod render;
#[cfg(windows)]
mod shell_menu;
#[cfg(test)]
mod tests;
mod theme;

use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::mpsc,
};

use async_channel::Receiver;
use gpui::{
    ClipboardItem, Context, Entity, FocusHandle, KeyDownEvent, ScrollStrategy, SharedString,
    Subscription, Task, UniformListScrollHandle, Window, prelude::*,
};

use crate::core::{
    bookmarks::Bookmarks,
    config::{Config, State},
    ex::{self, Ex},
    expand_path, items,
    jobs::{Event, Queue},
    keymap::{Action, Bound, Keymap, token},
    names,
    ops::{self, Conflict, Job, Mode, Report, Undo},
    pane::{ListOptions, Pane},
    place::Known,
    search::{self, Search},
    tree::{self, Listed, Row},
};
use edit_names::NameEdit;
use icons::Icons;
use input::{InputEvent, TextInput};
use preview::Preview;

const LOG_LINES: usize = 4;

struct Side {
    pane: Pane,
    scroll: UniformListScrollHandle,
    /// Replacing it drops a listing that is no longer wanted.
    loading: Option<Task<()>>,
    /// The directory changed while it was being read.
    stale: bool,
    /// A background refresh is due once the listing and visual selection are idle.
    refresh_pending: bool,
}

/// What `p` pastes.
struct Register {
    mode: Mode,
    paths: HashSet<PathBuf>,
    known: Known,
}

/// What the Explorer menu is about.
#[derive(Clone, Copy)]
enum MenuOf {
    Files,
    /// The directory the pane shows.
    Folder,
}

enum Prompt {
    Text {
        kind: TextPrompt,
        input: Entity<TextInput>,
        _events: Subscription,
    },
    Confirm(Confirm),
    /// Waits for the letter. The bookmarks are listed meanwhile.
    Bookmark {
        set: bool,
    },
}

enum TextPrompt {
    /// Where the cursor goes back to on Escape.
    Search {
        side: usize,
        origin: usize,
    },
    Command,
    Rename(PathBuf, Known),
    Create {
        dir: PathBuf,
        /// Opened in place, and so not the one at the top of the pane.
        nested: bool,
    },
}

impl TextPrompt {
    fn label(&self) -> Cow<'static, str> {
        match self {
            Self::Search { .. } => "/".into(),
            Self::Command => ":".into(),
            Self::Rename(..) => "rename: ".into(),
            Self::Create { nested: false, .. } => "create (end with / for a directory): ".into(),
            Self::Create { dir, .. } => {
                let name = dir.file_name().unwrap_or_default().to_string_lossy();
                format!("create in {name} (end with / for a directory): ").into()
            }
        }
    }
}

enum Confirm {
    Trash(Vec<PathBuf>),
    Delete(Vec<PathBuf>),
    Rename {
        renames: Vec<names::Rename>,
        saved: std::sync::Arc<edit_names::Saved>,
    },
    Conflict {
        mode: Mode,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        conflicts: Vec<String>,
        known: Known,
    },
}

impl Confirm {
    fn message(&self) -> String {
        match self {
            Self::Trash(paths) => {
                format!("Move {} to the trash?  [y] yes  [n] no", items(paths.len()))
            }
            Self::Delete(paths) => format!(
                "Delete {} for good? This can't be undone.  [y] yes  [n] no",
                items(paths.len())
            ),
            Self::Rename { renames, .. } => {
                format!("Rename {}?  [y] yes  [n] no", items(renames.len()))
            }
            Self::Conflict { conflicts, .. } => {
                let more = if conflicts.len() > 1 {
                    format!(" and {} more", conflicts.len() - 1)
                } else {
                    String::new()
                };
                format!(
                    "{}{more} already exist{}.  [s] skip  [r] replace (old to trash)  [b] keep both  [Esc] cancel",
                    conflicts[0],
                    if conflicts.len() == 1 { "s" } else { "" },
                )
            }
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Level {
    Info,
    Success,
    Error,
}

pub struct Filer {
    sides: [Side; 2],
    active: usize,
    only: bool,
    preview: Option<Preview>,
    bookmarks: Bookmarks,
    name_edit: Option<NameEdit>,
    picking: Option<Task<()>>,
    icons: Option<Icons>,
    options: ListOptions,
    config: Config,
    keymap: Keymap,
    register: Option<Register>,
    search: Option<Search>,
    prompt: Option<Prompt>,
    help: bool,
    log: log::Log,
    jobs: Queue,
    undo: Vec<Undo>,
    quitting: bool,
    focus: FocusHandle,
    #[cfg(windows)]
    shell_menu: Option<shell_menu::ShellMenu>,
}

impl Filer {
    pub fn new(
        dirs: [PathBuf; 2],
        config: Config,
        keymap: Keymap,
        warning: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // Other programs, and commands picked from the Explorer menu, change files while they
        // have the focus.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.request_refresh(cx);
            }
        })
        .detach();
        cx.observe_self(Self::flush_refreshes).detach();
        cx.observe_self(Self::sync_preview).detach();
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            this.update(cx, |this, cx| {
                this.quit(false, cx);
                false
            })
            .unwrap_or(true)
        });

        let (jobs, worker, events) = Queue::new();
        if cx.is_test() {
            cx.background_executor().spawn(worker.run()).detach();
        } else {
            // Its own thread: copying blocks for long, and the trash needs a COM apartment.
            std::thread::Builder::new()
                .name("jobs".into())
                .spawn(move || pollster::block_on(worker.run()))
                .expect("failed to start the worker thread");
        }
        Self::listen(events, cx);
        cx.background_executor()
            .spawn(async { search::preload() })
            .detach();

        let file = if cx.is_test() {
            None
        } else {
            Bookmarks::default_file()
        };
        let mut this = Self {
            bookmarks: Bookmarks::new(&config.bookmarks, file),
            icons: Self::start_icons(&config, window, cx),
            sides: dirs.map(|dir| Side {
                pane: Pane::new(dir),
                scroll: UniformListScrollHandle::new(),
                loading: None,
                stale: false,
                refresh_pending: false,
            }),
            active: 0,
            only: false,
            preview: None,
            name_edit: None,
            picking: None,
            options: ListOptions {
                hidden: config.show_hidden,
                sort: config.sort,
                reverse: false,
            },
            config,
            keymap,
            register: None,
            search: None,
            prompt: None,
            help: false,
            log: log::Log::default(),
            jobs,
            undo: Vec::new(),
            quitting: false,
            focus,
            #[cfg(windows)]
            shell_menu: Self::start_shell_menu(cx),
        };
        if let Some(warning) = warning {
            this.log(Level::Error, warning, cx);
        }
        this.reload(cx);
        this
    }

    fn listen(events: Receiver<Event>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let handled = this.update(cx, |this, cx| match event {
                    Event::Progress(progress) => {
                        this.jobs.progress = progress;
                        cx.notify();
                    }
                    Event::Finished(report) => this.job_finished(report, cx),
                });
                if handled.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Logs the version an update installed, once there is one.
    pub fn announce_update(installed: Receiver<String>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            if let Ok(version) = installed.recv().await {
                this.update(cx, |this, cx| {
                    let line = format!("futae {version} is installed and runs from the next start");
                    this.log(Level::Success, line, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    fn job_finished(&mut self, report: Report, cx: &mut Context<Self>) {
        self.jobs.finished();
        // The last lines are the ones that stay visible, so the summary goes last.
        for error in &report.errors {
            self.log(Level::Error, error.clone(), cx);
        }
        let level = if report.errors.is_empty() && !report.cancelled {
            Level::Success
        } else {
            Level::Error
        };
        let state = if report.cancelled { "cancelled, " } else { "" };
        self.log(
            level,
            format!(
                "{}  ({state}{}/{} done)",
                report.label, report.done, report.total
            ),
            cx,
        );
        self.undo.extend(report.undo);
        if self.quitting && self.jobs.waiting.is_empty() {
            cx.quit();
            return;
        }
        let pane = &self.sides[self.active].pane;
        let mut focus = report
            .focus
            .filter(|path| path.parent().is_some_and(|dir| pane.shows(dir)));
        for side in 0..2 {
            self.sides[side].pane.follow(&report.moved);
            match focus.take_if(|_| side == self.active) {
                // Not `load`, which would open directories closed since.
                Some(path) => {
                    let dir = self.sides[side].pane.dir.clone();
                    self.start_load(side, dir, Some(path), false, cx);
                }
                None => self.reload_side(side, cx),
            }
        }
    }

    fn log(&mut self, level: Level, line: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.log.push(level, line.into());
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        for side in 0..2 {
            self.reload_side(side, cx);
        }
    }

    fn reload_side(&mut self, side: usize, cx: &mut Context<Self>) {
        // A navigation already under way must not be replaced by a reload of the old place.
        if self.sides[side].loading.is_some() {
            self.sides[side].stale = true;
        } else {
            self.load(side, self.sides[side].pane.dir.clone(), None, cx);
        }
    }

    fn request_refresh(&mut self, cx: &mut Context<Self>) {
        for side in &mut self.sides {
            side.refresh_pending = true;
        }
        self.flush_refreshes(cx);
    }

    fn flush_refreshes(&mut self, cx: &mut Context<Self>) {
        for side in 0..self.sides.len() {
            let this = &mut self.sides[side];
            if this.refresh_pending && this.loading.is_none() && this.pane.visual_anchor.is_none() {
                this.refresh_pending = false;
                let dir = this.pane.dir.clone();
                self.start_load(side, dir, None, true, cx);
            }
        }
    }

    /// Shows `dir`, with the cursor on `focus`.
    fn load(&mut self, side: usize, dir: PathBuf, focus: Option<PathBuf>, cx: &mut Context<Self>) {
        if let Some(path) = &focus {
            self.sides[side].pane.open_to(&dir, path);
        }
        self.start_load(side, dir, focus, false, cx);
    }

    fn start_load(
        &mut self,
        side: usize,
        dir: PathBuf,
        focus: Option<PathBuf>,
        refresh: bool,
        cx: &mut Context<Self>,
    ) {
        let options = self.options;
        let listing = cx.background_executor().spawn({
            let (dir, open) = (dir.clone(), self.sides[side].pane.open.clone());
            async move { tree::rows(&dir, &open, None, options) }
        });
        self.sides[side].stale = false;
        self.sides[side].loading = Some(cx.spawn(async move |this, cx| {
            let result = listing.await;
            this.update(cx, |this, cx| {
                this.loaded(side, dir, focus, result, refresh, cx)
            })
            .ok();
        }));
    }

    fn loaded(
        &mut self,
        side: usize,
        dir: PathBuf,
        focus: Option<PathBuf>,
        result: io::Result<(Vec<Row>, Listed)>,
        refresh: bool,
        cx: &mut Context<Self>,
    ) {
        let this = &mut self.sides[side];
        this.loading = None;
        match result {
            // Visual mode may have started while the listing was being read. Replacing it now
            // would end the selection and change the set of files the next command acts on.
            _ if refresh && this.pane.visual_anchor.is_some() => {
                this.refresh_pending = true;
            }
            Ok(listing) => {
                let moved = dir != this.pane.dir;
                let cursor = this.pane.cursor;
                this.pane.set_listing(dir, listing, focus.as_deref());
                let reveal = moved || cursor != this.pane.cursor || focus.is_some();
                #[cfg(windows)]
                self.watch_shell_panes();
                if reveal {
                    self.reveal_cursor(side);
                }
            }
            Err(error) => {
                self.log(Level::Error, format!("{}: {error}", dir.display()), cx);
                // The directory shown is gone: fall back to what is left of the path.
                if error.kind() == io::ErrorKind::NotFound
                    && dir == self.sides[side].pane.dir
                    && let Some(parent) = dir.parent()
                {
                    self.load(side, parent.to_path_buf(), None, cx);
                    return;
                }
            }
        }
        if self.sides[side].stale {
            self.reload_side(side, cx);
        }
        cx.notify();
    }

    fn reveal_cursor(&self, side: usize) {
        let side = &self.sides[side];
        side.scroll
            .scroll_to_item(side.pane.cursor, ScrollStrategy::Nearest);
    }

    fn rows_per_page(&self) -> isize {
        let height = self.sides[self.active]
            .scroll
            .0
            .borrow()
            .base_handle
            .bounds()
            .size
            .height;
        ((height / render::row_height(&self.config)) as isize).max(1)
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A text prompt has the focus. Its keys only bubble through here.
        if let Some(Prompt::Text { .. }) = self.prompt {
            return;
        }
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if modifiers.platform {
            return;
        }
        let key = token(
            &keystroke.key,
            keystroke.key_char.as_deref(),
            modifiers.control,
            modifiers.alt,
            modifiers.shift,
        );
        let Some(key) = key else { return };
        cx.stop_propagation();
        cx.notify();

        match self.prompt {
            Some(Prompt::Confirm(_)) => return self.answer(&key, cx),
            Some(Prompt::Bookmark { set }) => {
                self.prompt = None;
                // Named keys such as <Esc> are longer.
                if let Ok(letter) = key.parse() {
                    if set {
                        self.set_bookmark(letter, cx);
                    } else {
                        self.goto_bookmark(letter, cx);
                    }
                }
                return;
            }
            _ => {}
        }
        if self.help {
            self.help = !matches!(&*key, "?" | "q" | "<Esc>");
            return;
        }
        if self.log.view.is_some() {
            return self.log_key(key, cx);
        }
        let visual = self.sides[self.active].pane.visual_anchor.is_some();
        match self.keymap.feed(key, visual) {
            Some((Bound::Action(action), count)) => self.run(action, count, window, cx),
            Some((Bound::Pick(ix), _)) => {
                let command = self.keymap.picks[ix].clone();
                self.pick(&command, window, cx);
            }
            None => {}
        }
    }

    fn run(
        &mut self,
        action: Action,
        count: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active;
        let page = self.rows_per_page();
        let times = isize::try_from(count.unwrap_or(1)).unwrap_or(isize::MAX);
        let pane = &mut self.sides[active].pane;
        match action {
            Action::Down => pane.move_by(times),
            Action::Up => pane.move_by(-times),
            Action::HalfPageDown => pane.move_by(times.saturating_mul((page / 2).max(1))),
            Action::HalfPageUp => pane.move_by(-times.saturating_mul((page / 2).max(1))),
            Action::PageDown => pane.move_by(times.saturating_mul(page)),
            Action::PageUp => pane.move_by(-times.saturating_mul(page)),
            Action::Top => pane.move_to(count.map_or(0, |row| row - 1)),
            Action::Bottom => pane.move_to(count.map_or(usize::MAX, |row| row - 1)),
            Action::Mark => pane.toggle_mark(),
            Action::MarkAll => pane.mark_all(),
            Action::Visual => pane.toggle_visual(),
            Action::Escape => pane.escape(),
            Action::Parent => {
                if pane.close_dir() {
                    self.reload_side(active, cx);
                } else if let Some(parent) = pane.dir.parent().map(Path::to_path_buf) {
                    let dir = pane.dir.clone();
                    self.load(active, parent, Some(dir), cx);
                }
            }
            Action::ToggleDirectory => {
                if pane.toggle_open() {
                    self.reload_side(active, cx);
                }
            }
            Action::CloseAll => {
                pane.close_all();
                self.reload_side(active, cx);
            }
            Action::Enter => {
                if let Some(entry) = pane.current() {
                    let path = entry.path.clone();
                    if entry.is_dir {
                        self.load(active, path, None, cx);
                    } else {
                        cx.open_with_system(&path);
                    }
                }
            }
            Action::SwitchPane => self.active = 1 - active,
            Action::SyncOther => {
                let (dir, current) = (
                    pane.dir.clone(),
                    pane.current().map(|entry| entry.path.clone()),
                );
                self.load(1 - active, dir, current, cx);
            }
            Action::SwapPanes => {
                // Listings under way know their side by index, so they have to start over.
                self.sides.swap(0, 1);
                for side in &mut self.sides {
                    side.loading = None;
                }
                self.reload(cx);
            }
            Action::Only => {
                self.only = true;
                self.close_preview(cx);
            }
            Action::Split => self.only = false,
            Action::GotoBookmark | Action::SetBookmark => {
                if let Err(error) = self.bookmarks.reload() {
                    self.log(Level::Error, format!("{error:#}"), cx);
                }
                let set = action == Action::SetBookmark;
                self.prompt = Some(Prompt::Bookmark { set });
            }
            Action::Preview => self.toggle_preview(cx),
            Action::PreviewDown => self.scroll_preview(times),
            Action::PreviewUp => self.scroll_preview(-times),
            Action::Yank => self.fill_register(Mode::Copy, cx),
            Action::Cut => self.fill_register(Mode::Move, cx),
            Action::CopyPath | Action::CopyName | Action::CopyDirectory => {
                self.copy_text(action, cx);
            }
            Action::Paste => self.paste(cx),
            Action::CopyToOther => self.send_to_other(Mode::Copy, cx),
            Action::MoveToOther => self.send_to_other(Mode::Move, cx),
            Action::Trash => {
                let paths = self.take_targets();
                if paths.is_empty() {
                } else if self.config.confirm_trash {
                    self.prompt = Some(Prompt::Confirm(Confirm::Trash(paths)));
                } else {
                    self.jobs.push(Job::Trash(paths));
                }
            }
            Action::Undo => match self.undo.pop() {
                Some(undo) => self.jobs.push(Job::Undo(undo)),
                None => self.log(Level::Info, "nothing to undo", cx),
            },
            Action::Rename if pane.marked().nth(1).is_some() => {
                let paths = self.take_marked();
                self.edit_names(paths, window, cx);
            }
            Action::RenameInEditor => {
                if pane.marked().next().is_none() {
                    pane.mark_all();
                }
                let paths = self.take_marked();
                self.edit_names(paths, window, cx);
            }
            Action::Rename => {
                if let Some(entry) = pane.current() {
                    let (path, name) = (entry.path.clone(), entry.name.to_string());
                    let cursor = if entry.is_dir {
                        None
                    } else {
                        name.rfind('.').filter(|&dot| dot > 0)
                    };
                    let cursor = cursor.unwrap_or(name.len());
                    let known = pane.known([&path]);
                    self.open_prompt(TextPrompt::Rename(path, known), name, cursor, window, cx);
                }
            }
            Action::Create => {
                let dir = pane.destination().to_path_buf();
                let nested = dir != pane.dir;
                let kind = TextPrompt::Create { dir, nested };
                self.open_prompt(kind, String::new(), 0, window, cx);
            }
            Action::Edit => self.edit(cx),
            Action::FileManager => match pane.current() {
                Some(entry) => cx.reveal_path(&entry.path),
                None => cx.open_with_system(&pane.dir),
            },
            Action::ContextMenu => self.context_menu(MenuOf::Files, false, false, window, cx),
            Action::FolderMenu => self.context_menu(MenuOf::Folder, false, false, window, cx),
            Action::Search => {
                let origin = pane.cursor;
                self.open_prompt(
                    TextPrompt::Search {
                        side: active,
                        origin,
                    },
                    String::new(),
                    0,
                    window,
                    cx,
                );
            }
            Action::SearchNext => self.search_from(1, false, cx),
            Action::SearchPrevious => self.search_from(1, true, cx),
            Action::CommandLine => {
                self.open_prompt(TextPrompt::Command, String::new(), 0, window, cx)
            }
            Action::ToggleHidden => {
                self.options.hidden = !self.options.hidden;
                self.reload(cx);
            }
            Action::Reload => self.reload(cx),
            Action::CancelJob => {
                if !self.jobs.cancel_current() {
                    self.log(Level::Info, "nothing to cancel", cx);
                }
            }
            Action::Log => self.log.toggle(),
            Action::Help => self.help = true,
            Action::Quit => self.quit(false, cx),
        }
        self.reveal_cursor(active);
    }

    /// The paths an operation acts on. Starting one ends the selection.
    fn take_targets(&mut self) -> Vec<PathBuf> {
        let pane = &mut self.sides[self.active].pane;
        let paths = pane
            .targets()
            .into_iter()
            .map(|entry| entry.path.clone())
            .collect();
        pane.clear_selection();
        paths
    }

    /// The same for renaming, where a directory and what is in it each have a name.
    fn take_marked(&mut self) -> Vec<PathBuf> {
        let pane = &mut self.sides[self.active].pane;
        let paths = pane.marked().map(|row| row.entry.path.clone()).collect();
        pane.clear_selection();
        paths
    }

    fn fill_register(&mut self, mode: Mode, cx: &mut Context<Self>) {
        let paths: HashSet<_> = self.take_targets().into_iter().collect();
        if paths.is_empty() {
            return;
        }
        let verb = if mode == Mode::Copy { "yanked" } else { "cut" };
        self.log(
            Level::Info,
            format!("{verb} {}; p pastes", items(paths.len())),
            cx,
        );
        let known = self.sides[self.active].pane.known(&paths);
        self.register = Some(Register { mode, paths, known });
    }

    /// Puts paths or names on the clipboard, one per line in the order shown, but the same
    /// directory only once. Unlike for an operation on files, what is marked inside a marked
    /// directory counts too.
    fn copy_text(&mut self, action: Action, cx: &mut Context<Self>) {
        let pane = &mut self.sides[self.active].pane;
        let mut entries: Vec<_> = pane.marked().map(|row| &row.entry).collect();
        if entries.is_empty() {
            entries.extend(pane.current());
        }
        let mut lines: Vec<String> = entries
            .into_iter()
            .map(|entry| match action {
                Action::CopyName => entry.name.to_string(),
                Action::CopyDirectory => {
                    let dir = entry.path.parent().unwrap_or(&pane.dir);
                    dir.display().to_string()
                }
                _ => entry.path.display().to_string(),
            })
            .collect();
        if action == Action::CopyDirectory {
            if lines.is_empty() {
                // An empty directory has a path too.
                lines.push(pane.dir.display().to_string());
            }
            let mut seen = HashSet::new();
            lines.retain(|line| seen.insert(line.clone()));
        }
        pane.clear_selection();
        let copied = match &*lines {
            [] => return,
            [line] => format!("copied {line}"),
            lines => format!("copied {} lines", lines.len()),
        };
        // The new name doesn't exist in the gpui release the crates.io build uses.
        #[allow(deprecated)]
        cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
        self.log(Level::Info, copied, cx);
    }

    fn transfer_destination(&self, side: usize, mode: Mode) -> Option<PathBuf> {
        let pane = &self.sides[side].pane;
        let dest = pane.destination();
        // Before the expanded rows arrive, we have no identity for the displayed destination.
        (mode != Mode::Move || pane.shows(dest)).then(|| dest.to_path_buf())
    }

    fn destination_not_ready(&mut self, cx: &mut Context<Self>) {
        self.log(
            Level::Error,
            "move not started: the destination is still being read, or can't be read",
            cx,
        );
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(register) = &self.register else {
            self.log(Level::Info, "nothing to paste; yy copies and dd cuts", cx);
            return;
        };
        let mode = register.mode;
        let Some(dest) = self.transfer_destination(self.active, mode) else {
            self.destination_not_ready(cx);
            return;
        };
        let known = register.known.clone();
        let mut sources: Vec<_> = register.paths.iter().cloned().collect();
        if mode == Mode::Move {
            // Keep name order, except that descendants selected through a link must move first.
            sources.sort_unstable_by(|a, b| match a.cmp(b) {
                Ordering::Less if b.starts_with(a) => Ordering::Greater,
                Ordering::Greater if a.starts_with(b) => Ordering::Less,
                order => order,
            });
            self.register = None;
        } else {
            sources.sort_unstable();
        }
        self.transfer(mode, sources, self.active, dest, known, cx);
    }

    fn send_to_other(&mut self, mode: Mode, cx: &mut Context<Self>) {
        let other = 1 - self.active;
        let Some(dest) = self.transfer_destination(other, mode) else {
            self.destination_not_ready(cx);
            return;
        };
        let sources = self.take_targets();
        let known = self.sides[self.active].pane.known(&sources);
        self.transfer(mode, sources, other, dest, known, cx);
    }

    /// Starts copying or moving into `dest`, which `side` shows, after asking about names that are
    /// taken.
    fn transfer(
        &mut self,
        mode: Mode,
        sources: Vec<PathBuf>,
        side: usize,
        dest: PathBuf,
        mut known: Known,
        cx: &mut Context<Self>,
    ) {
        if sources.is_empty() {
            return;
        }
        known.add(&dest, self.sides[side].pane.number(&dest));
        let check = cx.background_executor().spawn(async move {
            let conflicts = ops::taken(&sources, &dest);
            (sources, dest, conflicts)
        });
        cx.spawn(async move |this, cx| {
            let (sources, dest, conflicts) = check.await;
            this.update(cx, |this, cx| {
                if conflicts.is_empty() {
                    this.jobs.push(Job::Transfer {
                        mode,
                        sources,
                        dest,
                        conflict: Conflict::Skip,
                        known,
                    });
                } else if this.prompt.is_some() {
                    this.log(
                        Level::Error,
                        "not started: some names are taken and another question is open",
                        cx,
                    );
                } else {
                    this.prompt = Some(Prompt::Confirm(Confirm::Conflict {
                        mode,
                        sources,
                        dest,
                        conflicts,
                        known,
                    }));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn answer(&mut self, key: &str, cx: &mut Context<Self>) {
        if let ("y", Some(Prompt::Confirm(Confirm::Rename { saved, .. }))) = (key, &self.prompt) {
            self.confirm_names(saved.clone(), cx);
            return;
        }
        let Some(Prompt::Confirm(confirm)) = self.prompt.take() else {
            return;
        };
        let job = match (confirm, key) {
            (_, "<Esc>" | "n" | "<C-c>") => None,
            (Confirm::Trash(paths), "y") => Some(Job::Trash(paths)),
            (Confirm::Delete(paths), "y") => Some(Job::Delete(paths)),
            (
                Confirm::Conflict {
                    mode,
                    sources,
                    dest,
                    known,
                    ..
                },
                "s" | "r" | "b",
            ) => {
                let conflict = match key {
                    "s" => Conflict::Skip,
                    "r" => Conflict::Replace,
                    _ => Conflict::KeepBoth,
                };
                Some(Job::Transfer {
                    mode,
                    sources,
                    dest,
                    conflict,
                    known,
                })
            }
            (confirm, _) => {
                self.prompt = Some(Prompt::Confirm(confirm));
                return;
            }
        };
        match job {
            Some(job) => self.jobs.push(job),
            None => self.log(Level::Info, "cancelled", cx),
        }
    }

    fn open_prompt(
        &mut self,
        kind: TextPrompt,
        text: String,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| TextInput::new(text, cursor, cx));
        window.focus(&input.read(cx).focus.clone(), cx);
        let events = cx.subscribe_in(&input, window, |this, input, event, window, cx| {
            let text = input.read(cx).text();
            match event {
                InputEvent::Changed => this.prompt_changed(&text, cx),
                InputEvent::Submitted => this.prompt_closed(Some(&text), window, cx),
                InputEvent::Cancelled => this.prompt_closed(None, window, cx),
            }
        });
        self.prompt = Some(Prompt::Text {
            kind,
            input,
            _events: events,
        });
        cx.notify();
    }

    fn prompt_changed(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(Prompt::Text {
            kind: TextPrompt::Search { side, origin },
            ..
        }) = &self.prompt
        {
            let (side, origin) = (*side, *origin);
            self.search = Search::new(text);
            self.sides[side].pane.move_to(origin);
            self.search_from(0, false, cx);
            self.reveal_cursor(side);
        }
    }

    fn prompt_closed(&mut self, text: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Prompt::Text { kind, .. }) = self.prompt.take() else {
            return;
        };
        window.focus(&self.focus, cx);
        cx.notify();
        match (kind, text) {
            (TextPrompt::Search { side, origin }, None) => {
                self.search = None;
                self.sides[side].pane.move_to(origin);
                self.reveal_cursor(side);
            }
            (_, None) => {}
            (TextPrompt::Search { .. }, Some(_)) => {}
            (TextPrompt::Command, Some(line)) => self.command(line, cx),
            (TextPrompt::Rename(from, known), Some(name)) => {
                match ops::rename(&from, name, known) {
                    Ok(job) => job.into_iter().for_each(|job| self.jobs.push(job)),
                    Err(error) => self.log(Level::Error, format!("{name:?}: {error}"), cx),
                }
            }
            (TextPrompt::Create { dir, .. }, Some(typed)) => self.create(&dir, typed, false, cx),
        }
    }

    fn create(&mut self, parent: &Path, typed: &str, dir: bool, cx: &mut Context<Self>) {
        match ops::create(parent, typed, dir) {
            Ok(job) => self.jobs.push(job),
            Err(error) => self.log(Level::Error, format!("{typed:?}: {error}"), cx),
        }
    }

    fn command(&mut self, line: &str, cx: &mut Context<Self>) {
        if line.trim().is_empty() {
            return;
        }
        let pane = &self.sides[self.active].pane;
        match ex::parse(line) {
            Ok(Ex::Cd(path)) => {
                let dir = expand_path(&path, &pane.dir);
                self.load(self.active, dir, None, cx);
            }
            Ok(Ex::Mkdir(name)) => {
                let dir = pane.destination().to_path_buf();
                self.create(&dir, &name, true, cx);
            }
            Ok(Ex::Sort { key, reverse }) => {
                (self.options.sort, self.options.reverse) = (key, reverse);
                self.reload(cx);
            }
            Ok(Ex::Delete) => {
                let paths = self.take_targets();
                if !paths.is_empty() {
                    self.prompt = Some(Prompt::Confirm(Confirm::Delete(paths)));
                }
            }
            Ok(Ex::DeleteBookmarks(keys)) => {
                for key in keys {
                    match self.bookmarks.remove(key) {
                        Ok(()) => self.log(Level::Info, format!("removed bookmark {key}"), cx),
                        Err(error) => self.log(Level::Error, format!("{error:#}"), cx),
                    }
                }
            }
            Ok(Ex::Quit { force }) => self.quit(force, cx),
            Err(message) => self.log(Level::Error, message, cx),
        }
    }

    fn search_from(&mut self, offset: usize, reverse: bool, cx: &mut Context<Self>) {
        let Some(search) = &self.search else { return };
        let pane = &mut self.sides[self.active].pane;
        let len = pane.rows.len();
        if len == 0 {
            return;
        }
        let start = if reverse {
            pane.cursor + len - offset
        } else {
            pane.cursor + offset
        } % len;
        match search.find(|ix| &pane.rows[ix].entry.name, len, start, reverse) {
            Some(ix) => pane.move_to(ix),
            None if offset > 0 => self.log(Level::Info, "no match", cx),
            None => {}
        }
    }

    fn edit(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<_> = self.sides[self.active]
            .pane
            .targets()
            .into_iter()
            .map(|entry| entry.path.clone())
            .collect();
        let Some((program, arguments)) = self.config.editor.split_first() else {
            for path in &paths {
                cx.open_with_system(path);
            }
            return;
        };
        let mut command = Command::new(program);
        command
            .args(arguments)
            .args(&paths)
            .current_dir(&self.sides[self.active].pane.dir);
        self.spawn(command, cx);
    }

    /// How it exits, once it does. `None` if it didn't start, and the log says why.
    fn spawn(
        &mut self,
        mut command: Command,
        cx: &mut Context<Self>,
    ) -> Option<mpsc::Receiver<ExitStatus>> {
        match command.spawn() {
            // Waited for, or it would stay around as a zombie on Unix.
            Ok(mut child) => {
                let (sender, exited) = mpsc::channel();
                std::thread::spawn(move || {
                    if let Ok(status) = child.wait() {
                        sender.send(status).ok();
                    }
                });
                Some(exited)
            }
            Err(error) => {
                let program = command.get_program().to_string_lossy();
                self.log(Level::Error, format!("{program}: {error}"), cx);
                None
            }
        }
    }

    fn context_menu(
        &mut self,
        of: MenuOf,
        at_mouse: bool,
        extended: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(windows)]
        if let Some(menu) = &self.shell_menu
            && let Some(hwnd) = shell_menu::hwnd(window)
        {
            let side = &self.sides[self.active];
            let target = match of {
                MenuOf::Folder => Some(shell_menu::Target::Folder(side.pane.dir.clone())),
                MenuOf::Files => {
                    let targets = if at_mouse {
                        side.pane.targets_at(side.pane.cursor)
                    } else {
                        side.pane.targets()
                    };
                    let paths: Vec<_> = targets
                        .into_iter()
                        .map(|entry| entry.path.clone())
                        .collect();
                    (!paths.is_empty()).then_some(shell_menu::Target::Items(paths))
                }
            };
            if let Some(target) = target {
                let at = (!at_mouse).then(|| {
                    let state = side.scroll.0.borrow();
                    let bounds = state.base_handle.bounds();
                    let y = match of {
                        MenuOf::Folder => bounds.top(),
                        MenuOf::Files => {
                            let rows = (side.pane.cursor + 1) as f32;
                            bounds.top()
                                + state.base_handle.offset().y
                                + render::row_height(&self.config) * rows
                        }
                    };
                    shell_menu::to_screen(
                        hwnd,
                        bounds.left() + gpui::px(24.),
                        y,
                        window.scale_factor(),
                    )
                });
                menu.show(shell_menu::Request {
                    target,
                    at,
                    extended,
                    return_to: hwnd,
                });
            }
            return;
        }
        let _ = (of, at_mouse, extended, window);
        self.log(
            Level::Info,
            "the context menu is only available on Windows",
            cx,
        );
    }

    #[cfg(windows)]
    fn watch_shell_panes(&self) {
        if let Some(menu) = &self.shell_menu {
            let dirs = self.sides.iter().flat_map(|side| side.pane.dirs());
            menu.watch_panes(dirs.cloned().collect());
        }
    }

    #[cfg(windows)]
    fn start_shell_menu(cx: &mut Context<Self>) -> Option<shell_menu::ShellMenu> {
        if cx.is_test() {
            return None;
        }
        let (menu, changes) = shell_menu::ShellMenu::start()?;
        cx.spawn(async move |this, cx| {
            while changes.recv().await.is_ok() {
                // One command reports many changes.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                if this
                    .update(cx, |this, cx| this.request_refresh(cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Some(menu)
    }

    #[cfg(windows)]
    fn start_icons(config: &Config, window: &Window, cx: &mut Context<Self>) -> Option<Icons> {
        if !config.icons || cx.is_test() {
            return None;
        }
        let size = render::icon_size(config).to_f64() as f32 * window.scale_factor();
        let (icons, loaded) = Icons::start(size.round() as i32);
        cx.spawn(async move |this, cx| {
            while let Ok(first) = loaded.recv().await {
                let updated = this.update(cx, |this, cx| {
                    if let Some(icons) = &mut this.icons {
                        icons.loaded(first);
                        while let Ok(next) = loaded.try_recv() {
                            icons.loaded(next);
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
        Some(icons)
    }

    #[cfg(not(windows))]
    fn start_icons(config: &Config, _: &Window, _: &mut Context<Self>) -> Option<Icons> {
        config.icons.then(Icons::new)
    }

    fn set_bookmark(&mut self, letter: char, cx: &mut Context<Self>) {
        let dir = self.sides[self.active].pane.dir.clone();
        let message = format!("bookmark {letter}: {}", dir.display());
        match self.bookmarks.set(letter, dir) {
            Ok(()) => self.log(Level::Info, message, cx),
            Err(error) => self.log(Level::Error, format!("{error:#}"), cx),
        }
    }

    fn goto_bookmark(&mut self, letter: char, cx: &mut Context<Self>) {
        match self.bookmarks.get(letter).map(Path::to_path_buf) {
            Some(dir) => self.load(self.active, dir, None, cx),
            None => self.log(Level::Info, format!("no bookmark {letter}"), cx),
        }
    }

    fn select_row(&mut self, side: usize, ix: usize, cx: &mut Context<Self>) {
        self.active = side;
        self.sides[side].pane.move_to(ix);
        cx.notify();
    }

    fn quit(&mut self, force: bool, cx: &mut Context<Self>) {
        let state = State {
            left: Some(self.sides[0].pane.dir.clone()),
            right: Some(self.sides[1].pane.dir.clone()),
        };
        if !cx.is_test()
            && let Err(error) = state.save()
        {
            eprintln!("futae: {error:#}");
        }
        if self.jobs.waiting.is_empty() {
            cx.quit();
        } else if force {
            // Quits once the running job has cleaned up after itself.
            self.quitting = true;
            self.jobs.cancel_all();
            self.log(Level::Info, "cancelling, then quitting", cx);
        } else {
            self.log(
                Level::Error,
                "a file operation is running; :q! cancels it and quits",
                cx,
            );
        }
    }
}
