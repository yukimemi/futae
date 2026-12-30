//! The preview that takes the place of the other pane.

use std::{rc::Rc, sync::Arc, time::Duration};

use gpui::{
    AnyElement, Context, Image, ImageFormat, ListAlignment, ListState, ObjectFit, Pixels,
    SharedString, Task, TextOverflow, div, img, list, prelude::*, px,
};

use super::{Filer, render::row_height, theme};
use crate::core::{
    pane::Entry,
    preview::{self, Body},
};

/// Holding `j` would otherwise read every file on the way.
const DELAY: Duration = Duration::from_millis(80);
const SCROLL_ROWS: f32 = 3.;
const MONOSPACE: &str = if cfg!(windows) {
    "Consolas"
} else if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "monospace"
};

enum Content {
    Lines(Rc<[SharedString]>),
    Image(Arc<Image>),
    Message(SharedString),
}

struct Shown {
    entry: Entry,
    note: String,
    content: Content,
}

pub struct Preview {
    /// The entry that is shown or being read.
    target: Option<Entry>,
    /// Stays until the next one is read, so moving the cursor doesn't flicker.
    shown: Option<Shown>,
    scroll: ListState,
    /// Replacing it drops a read that is no longer wanted.
    loading: Option<Task<()>>,
}

impl Preview {
    fn new() -> Self {
        Self {
            target: None,
            shown: None,
            scroll: ListState::new(0, ListAlignment::Top, px(200.)),
            loading: None,
        }
    }

    /// gpui keeps decoded images until told otherwise.
    fn clear(&mut self, cx: &mut Context<Filer>) {
        if let Some(Shown {
            content: Content::Image(image),
            ..
        }) = self.shown.take()
        {
            image.remove_asset(cx);
        }
    }

    #[cfg(test)]
    pub fn text(&self) -> Option<String> {
        match &self.shown.as_ref()?.content {
            Content::Lines(lines) => Some(lines.join("\n")),
            Content::Message(message) => Some(message.to_string()),
            Content::Image(_) => Some("(image)".into()),
        }
    }
}

fn is_unchanged(a: &Entry, b: &Entry) -> bool {
    a.path == b.path && a.modified == b.modified && a.size == b.size
}

impl Filer {
    pub(super) fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        if self.preview.is_some() {
            self.close_preview(cx);
        } else {
            self.only = false;
            self.preview = Some(Preview::new());
        }
    }

    pub(super) fn close_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(mut preview) = self.preview.take() {
            preview.clear(cx);
        }
    }

    pub(super) fn scroll_preview(&mut self, times: isize) {
        if let Some(preview) = &self.preview {
            let step = row_height(&self.config) * SCROLL_ROWS;
            preview.scroll.scroll_by(step * times as f32);
        }
    }

    /// Follows the cursor. Runs after every change of the window's state.
    pub(super) fn sync_preview(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        let current = self.sides[self.active].pane.current();
        match (current, &preview.target) {
            (None, None) => return,
            (Some(current), Some(target)) if is_unchanged(current, target) => return,
            _ => {}
        }
        preview.target = current.cloned();
        let Some(entry) = preview.target.clone() else {
            preview.loading = None;
            preview.clear(cx);
            cx.notify();
            return;
        };
        let delay = preview.shown.is_some().then_some(DELAY);
        let options = self.options;
        preview.loading = Some(cx.spawn(async move |this, cx| {
            if let Some(delay) = delay {
                cx.background_executor().timer(delay).await;
            }
            let (entry, loaded) = cx
                .background_executor()
                .spawn(async move {
                    let loaded = preview::load(&entry.path, options);
                    (entry, loaded)
                })
                .await;
            this.update(cx, |this, cx| this.previewed(entry, loaded, cx))
                .ok();
        }));
    }

    fn previewed(&mut self, entry: Entry, loaded: preview::Preview, cx: &mut Context<Self>) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        let same_file = preview
            .shown
            .as_ref()
            .is_some_and(|shown| shown.entry.path == entry.path);
        let position = preview.scroll.logical_scroll_top();
        preview.clear(cx);
        let image = |format, bytes| Content::Image(Arc::new(Image::from_bytes(format, bytes)));
        // The new names don't exist in the gpui release the crates.io build uses.
        #[allow(deprecated)]
        let content = match loaded.body {
            Body::Lines(lines) => Content::Lines(lines.into_iter().map(Into::into).collect()),
            Body::Png(bytes) => image(ImageFormat::Png, bytes),
            Body::Svg(bytes) => image(ImageFormat::Svg, bytes),
            Body::Message(message) => Content::Message(message.into()),
        };
        let rows = match &content {
            Content::Lines(lines) => lines.len(),
            _ => 0,
        };
        preview.scroll.reset(rows);
        // A log that is being written to stays where it was scrolled to.
        if same_file {
            preview.scroll.scroll_to(position);
        }
        preview.shown = Some(Shown {
            entry,
            note: loaded.note,
            content,
        });
        cx.notify();
    }

    pub(super) fn render_preview(&self, preview: &Preview, side: usize) -> AnyElement {
        let line = row_height(&self.config);
        let (name, note) = preview
            .shown
            .as_ref()
            .map_or_else(Default::default, |shown| {
                let slash = if shown.entry.is_dir { "/" } else { "" };
                (
                    SharedString::from(format!("{}{slash}", shown.entry.name)),
                    SharedString::from(shown.note.clone()),
                )
            });
        let message = |text: SharedString| {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .text_color(theme::muted())
                .child(text)
                .into_any_element()
        };
        let body = preview.shown.as_ref().map(|shown| match &shown.content {
            Content::Lines(lines) if lines.is_empty() => message("empty".into()),
            Content::Lines(lines) => self.render_lines(lines.clone(), preview, line),
            Content::Message(text) => message(text.clone()),
            Content::Image(image) => div()
                .size_full()
                .p_3()
                .child(
                    img(image.clone())
                        .size_full()
                        .object_fit(ObjectFit::ScaleDown)
                        .with_fallback(move || message("can't show this image".into())),
                )
                .into_any_element(),
        });
        div()
            .id("preview")
            .debug_selector(|| "preview".into())
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .when(side == 1, |el| {
                el.border_l_1().border_color(theme::surface())
            })
            .child(
                div()
                    .h(px(30.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(theme::surface())
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_overflow(TextOverflow::TruncateMiddle("…".into()))
                            .child(name),
                    )
                    .child(div().flex_none().text_color(theme::muted()).child(note)),
            )
            .child(div().flex_1().min_h_0().overflow_hidden().children(body))
            .into_any_element()
    }

    fn render_lines(
        &self,
        lines: Rc<[SharedString]>,
        preview: &Preview,
        line: Pixels,
    ) -> AnyElement {
        let family = self
            .config
            .preview_font_family
            .clone()
            .unwrap_or_else(|| MONOSPACE.into());
        div()
            .size_full()
            .py_1()
            .font_family(family)
            .line_height(line)
            .child(
                list(preview.scroll.clone(), move |ix, _, _| {
                    div()
                        .w_full()
                        .min_h(line)
                        .px_3()
                        .child(lines[ix].clone())
                        .into_any_element()
                })
                .size_full(),
            )
            .into_any_element()
    }
}
