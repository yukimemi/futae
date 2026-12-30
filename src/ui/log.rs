//! The messages at the bottom of the window, and the view of all of them.

use std::time::SystemTime;

use gpui::{
    AnyElement, ClipboardItem, Context, ListAlignment, ListOffset, ListState, SharedString, div,
    list, prelude::*, px,
};

use super::{Filer, Level, render::row_height, theme};
use crate::core::{
    items,
    keymap::{Action, Bound},
};

pub struct Line {
    pub at: SystemTime,
    pub level: Level,
    pub text: SharedString,
}

impl Line {
    fn time(&self) -> String {
        jiff::Timestamp::try_from(self.at)
            .map(|time| {
                time.to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime("%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_default()
    }
}

#[derive(Default)]
pub struct Log {
    pub lines: Vec<Line>,
    /// The scroll position of the view while it is open.
    pub view: Option<ListState>,
}

impl Log {
    pub fn push(&mut self, level: Level, text: SharedString) {
        self.lines.push(Line {
            at: SystemTime::now(),
            level,
            text,
        });
        if let Some(view) = &self.view {
            let end = view.item_count();
            view.splice(end..end, 1);
        }
    }

    pub fn toggle(&mut self) {
        self.view = match self.view {
            Some(_) => None,
            // Aligned to the bottom, it opens at the end and follows new lines while there.
            None => Some(ListState::new(
                self.lines.len(),
                ListAlignment::Bottom,
                // More than half a page, so that scrolling knows how tall the lines are.
                px(2000.),
            )),
        };
    }

    fn to_text(&self) -> String {
        self.lines
            .iter()
            .map(|line| format!("{}  {}\n", line.time(), line.text))
            .collect()
    }
}

impl Level {
    pub fn color(self) -> gpui::Hsla {
        match self {
            Level::Info => theme::muted(),
            Level::Success => theme::success(),
            Level::Error => theme::error(),
        }
    }
}

impl Filer {
    /// While the log is open the keys that move the cursor scroll it, as they are configured.
    pub(super) fn log_key(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(view) = &self.log.view else { return };
        // As in a visual range, `y` is enough.
        let Some((Bound::Action(action), count)) = self.keymap.feed(key, true) else {
            return;
        };
        let line = row_height(&self.config);
        let page = view.viewport_bounds().size.height;
        let times = count.unwrap_or(1).min(self.log.lines.len()) as f32;
        match action {
            Action::Down => view.scroll_by(line * times),
            Action::Up => view.scroll_by(-line * times),
            Action::HalfPageDown => view.scroll_by(page / 2.),
            Action::HalfPageUp => view.scroll_by(-page / 2.),
            Action::PageDown => view.scroll_by(page - line),
            Action::PageUp => view.scroll_by(line - page),
            Action::Top => view.scroll_to(ListOffset::default()),
            Action::Bottom => view.reset(self.log.lines.len()),
            Action::Yank => {
                let copied = items(self.log.lines.len());
                // The new name doesn't exist in the gpui release the crates.io build uses.
                #[allow(deprecated)]
                cx.write_to_clipboard(ClipboardItem::new_string(self.log.to_text()));
                self.log(Level::Info, format!("copied the log: {copied}"), cx);
            }
            Action::Log | Action::Escape | Action::Quit => self.log.toggle(),
            _ => {}
        }
    }

    pub(super) fn render_log_view(
        &self,
        view: &ListState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let row = cx.processor(|this, ix: usize, _, _| -> AnyElement {
            let line = &this.log.lines[ix];
            div()
                .w_full()
                .px_3()
                .py(px(2.))
                .flex()
                .gap_3()
                .child(
                    div()
                        .flex_none()
                        .text_color(theme::muted())
                        .child(line.time()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(line.level.color())
                        .child(line.text.clone()),
                )
                .into_any_element()
        });
        div()
            .id("log-view")
            .debug_selector(|| "log-view".into())
            .absolute()
            .inset_0()
            .bg(theme::background())
            .occlude()
            .child(list(view.clone(), row).size_full())
    }
}
