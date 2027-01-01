//! The preview that takes the place of the other pane.

use std::{collections::VecDeque, sync::Arc, time::Duration};

use gpui::{
    AnyElement, Context, Image, ImageFormat, ListAlignment, ListState, ObjectFit, Pixels,
    RenderImage, SharedString, SvgRenderer, Task, TextOverflow, div, img, list, prelude::*, px,
};

use super::{Filer, render::row_height, theme};
use crate::core::{
    pane::{Entry, ListOptions},
    preview::{self, Body},
};

/// Holding `j` would otherwise read every file on the way.
const DELAY: Duration = Duration::from_millis(80);
const SCROLL_ROWS: f32 = 3.;
/// Budget for cached images; the current preview can be larger.
const KEPT_BYTES: usize = 128 * 1024 * 1024;
/// How far from the cursor to look for the images to read ahead.
const AHEAD_ROWS: usize = 16;
const MONOSPACE: &str = if cfg!(windows) {
    "Consolas"
} else if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "monospace"
};

#[derive(Clone)]
enum Content {
    Lines(Arc<[SharedString]>),
    Image(Arc<RenderImage>),
    Message(SharedString),
}

struct Shown {
    entry: Entry,
    note: String,
    content: Content,
}

impl Shown {
    /// Reads the file and decodes images, so that drawing has nothing left to do.
    fn read(entry: Entry, options: ListOptions, svg_renderer: SvgRenderer) -> Self {
        let loaded = preview::load(&entry.path, options);
        let image =
            |format, bytes| match Image::from_bytes(format, bytes).to_image_data(svg_renderer) {
                Ok(image) => Content::Image(image),
                Err(_) => Content::Message("can't show this image".into()),
            };
        // The new names don't exist in the gpui release the crates.io build uses.
        #[allow(deprecated)]
        let content = match loaded.body {
            Body::Lines(lines) => Content::Lines(lines.into_iter().map(Into::into).collect()),
            Body::Tiff(bytes) => image(ImageFormat::Tiff, bytes),
            Body::Svg(bytes) => image(ImageFormat::Svg, bytes),
            Body::Message(message) => Content::Message(message.into()),
        };
        Self {
            entry,
            note: loaded.note,
            content,
        }
    }

    fn bytes(&self) -> usize {
        match &self.content {
            Content::Image(image) => image.as_bytes(0).map_or(0, <[u8]>::len),
            // Rare here, as only images are kept. Not worth adding up.
            Content::Lines(_) | Content::Message(_) => 256 * 1024,
        }
    }
}

pub struct Preview {
    /// The entry that is shown or being read.
    target: Option<Entry>,
    /// Stays until the next one is read, so moving the cursor doesn't flicker.
    shown: Option<Arc<Shown>>,
    scroll: ListState,
    /// Replacing it drops a read that is no longer wanted.
    loading: Option<Task<()>>,
    /// Images seen or read ahead, the latest last.
    kept: VecDeque<Arc<Shown>>,
    /// The one image being read ahead. It is finished even if the cursor moves on.
    ahead: Option<(Entry, Task<()>)>,
    /// Completed read-ahead entries for this target, even if they didn't stay cached.
    attempted: Vec<Entry>,
    /// Where the cursor was, and whether it moved up to get there.
    cursor: usize,
    upwards: bool,
}

impl Preview {
    fn new() -> Self {
        Self {
            target: None,
            shown: None,
            scroll: ListState::new(0, ListAlignment::Top, px(200.)),
            loading: None,
            kept: VecDeque::new(),
            ahead: None,
            attempted: Vec::new(),
            cursor: 0,
            upwards: false,
        }
    }

    /// Frees the texture of the image shown; gpui keeps it until told otherwise.
    fn clear(&mut self, cx: &mut Context<Filer>) {
        if let Some(shown) = self.shown.take()
            && let Content::Image(image) = &shown.content
        {
            cx.drop_image(image.clone(), None);
        }
    }

    fn find(&self, entry: &Entry) -> Option<usize> {
        self.kept
            .iter()
            .position(|kept| is_unchanged(&kept.entry, entry))
    }

    fn keep(&mut self, shown: Arc<Shown>) {
        self.kept.retain(|kept| kept.entry.path != shown.entry.path);
        let bytes = shown.bytes();
        if bytes > KEPT_BYTES {
            return;
        }
        let mut bytes = bytes + self.kept.iter().map(|kept| kept.bytes()).sum::<usize>();
        self.kept.push_back(shown);
        while bytes > KEPT_BYTES
            && let Some(oldest) = self.kept.pop_front()
        {
            bytes -= oldest.bytes();
        }
    }

    #[cfg(test)]
    pub fn text(&self) -> Option<String> {
        let shown = self.shown.as_ref()?;
        match &shown.content {
            Content::Lines(lines) => Some(lines.join("\n")),
            Content::Message(message) => Some(message.to_string()),
            Content::Image(_) => Some(format!("(image {})", shown.entry.name)),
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
        let pane = &self.sides[self.active].pane;
        let current = pane.current();
        match (current, &preview.target) {
            (None, None) => return,
            (Some(current), Some(target)) if is_unchanged(current, target) => return,
            _ => {}
        }
        preview.upwards = pane.cursor < preview.cursor;
        preview.cursor = pane.cursor;
        preview.target = current.cloned();
        preview.attempted.clear();
        preview.loading = None;
        let Some(entry) = preview.target.clone() else {
            preview.clear(cx);
            cx.notify();
            return;
        };
        if let Some(ix) = preview.find(&entry)
            // Why a file can't be shown may have changed without the file changing.
            && matches!(preview.kept[ix].content, Content::Image(_))
        {
            let shown = preview.kept[ix].clone();
            self.show_preview(shown, cx);
            return;
        }
        if let Some((ahead, _)) = &preview.ahead
            && is_unchanged(ahead, &entry)
        {
            return;
        }
        let delay = preview.shown.is_some().then_some(DELAY);
        let read = self.read_preview(entry, cx);
        let task = cx.spawn(async move |this, cx| {
            if let Some(delay) = delay {
                cx.background_executor().timer(delay).await;
            }
            let shown = cx.background_executor().spawn(async move { read() }).await;
            this.update(cx, |this, cx| this.show_preview(Arc::new(shown), cx))
                .ok();
        });
        if let Some(preview) = &mut self.preview {
            preview.loading = Some(task);
        }
    }

    fn read_preview(
        &self,
        entry: Entry,
        cx: &Context<Self>,
    ) -> impl FnOnce() -> Shown + Send + 'static {
        let (options, svg_renderer) = (self.options, cx.svg_renderer());
        move || Shown::read(entry, options, svg_renderer)
    }

    fn show_preview(&mut self, shown: Arc<Shown>, cx: &mut Context<Self>) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        let same_file = preview
            .shown
            .as_ref()
            .is_some_and(|before| before.entry.path == shown.entry.path);
        let position = preview.scroll.logical_scroll_top();
        preview.clear(cx);
        let rows = match &shown.content {
            Content::Lines(lines) => lines.len(),
            _ => 0,
        };
        preview.scroll.reset(rows);
        // A log that is being written to stays where it was scrolled to.
        if same_file {
            preview.scroll.scroll_to(position);
        }
        if let Content::Image(_) = shown.content {
            preview.keep(shown.clone());
        }
        preview.shown = Some(shown);
        cx.notify();
        self.read_ahead(cx);
    }

    /// Reads the images next to the cursor, one at a time and only while it rests.
    fn read_ahead(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        let rests = match (&preview.shown, &preview.target) {
            (Some(shown), Some(target)) => is_unchanged(&shown.entry, target),
            _ => false,
        };
        if preview.ahead.is_some() || !rests {
            return;
        }
        let pane = &self.sides[self.active].pane;
        let (before, after) = pane.rows.split_at(pane.cursor.min(pane.rows.len()));
        let is_image = |entry: &&Entry| !entry.is_dir && preview::is_image_name(&entry.path);
        let before = before.iter().rev().take(AHEAD_ROWS);
        let after = after.iter().skip(1).take(AHEAD_ROWS);
        let before = before.map(|row| &row.entry).filter(is_image);
        let after = after.map(|row| &row.entry).filter(is_image);
        // Two where the cursor is going, one where it came from.
        let (up, down) = if preview.upwards { (2, 1) } else { (1, 2) };
        let (before, after) = (before.take(up), after.take(down));
        let wanted: Vec<_> = if preview.upwards {
            before.chain(after).collect()
        } else {
            after.chain(before).collect()
        };
        preview
            .attempted
            .retain(|entry| wanted.iter().any(|wanted| is_unchanged(wanted, entry)));
        let Some(entry) = wanted
            .into_iter()
            .find(|entry| {
                preview.find(entry).is_none()
                    && !preview
                        .attempted
                        .iter()
                        .any(|done| is_unchanged(done, entry))
            })
            .cloned()
        else {
            return;
        };
        let read = self.read_preview(entry.clone(), cx);
        let task = cx.spawn(async move |this, cx| {
            let shown = cx.background_executor().spawn(async move { read() }).await;
            this.update(cx, |this, cx| this.read_one_ahead(Arc::new(shown), cx))
                .ok();
        });
        if let Some(preview) = &mut self.preview {
            preview.ahead = Some((entry, task));
        }
    }

    fn read_one_ahead(&mut self, shown: Arc<Shown>, cx: &mut Context<Self>) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        if let Some((entry, task)) = preview.ahead.take() {
            // This runs within it.
            task.detach();
            preview.attempted.push(entry);
        }
        preview.keep(shown.clone());
        let awaited = preview.loading.is_none()
            && preview
                .target
                .as_ref()
                .is_some_and(|target| is_unchanged(target, &shown.entry))
            && preview
                .shown
                .as_ref()
                .is_none_or(|now| !is_unchanged(&now.entry, &shown.entry));
        if awaited {
            self.show_preview(shown, cx);
        } else {
            self.read_ahead(cx);
        }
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
                        .object_fit(ObjectFit::ScaleDown),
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
        lines: Arc<[SharedString]>,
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
