//! A one-line text field with IME support, for the prompts.

use std::ops::Range;

use gpui::{
    App, Bounds, Context, ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter,
    FocusHandle, GlobalElementId, InspectorElementId, KeyDownEvent, LayoutId, PaintQuad, Pixels,
    Point, ShapedLine, SharedString, Style, TextAlign, TextRun, UTF16Selection, UnderlineStyle,
    Window, div, fill, point, prelude::*, px, relative, size,
};
use unicode_segmentation::UnicodeSegmentation;

use super::theme;

pub enum InputEvent {
    Changed,
    Submitted,
    Cancelled,
}

pub struct TextInput {
    pub focus: FocusHandle,
    text: SharedString,
    selection: Range<usize>,
    /// The part the IME is still composing.
    marked: Option<Range<usize>>,
    layout: Option<(ShapedLine, Bounds<Pixels>)>,
}

impl EventEmitter<InputEvent> for TextInput {}

impl TextInput {
    pub fn new(text: impl Into<SharedString>, cursor: usize, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            text: text.into(),
            selection: cursor..cursor,
            marked: None,
            layout: None,
        }
    }

    pub fn text(&self) -> SharedString {
        self.text.clone()
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // While the IME is composing, its keys are not ours.
        if self.marked.is_some() {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let command = modifiers.control || modifiers.platform;
        let cursor = self.selection.end;
        match event.keystroke.key.as_str() {
            "enter" => cx.emit(InputEvent::Submitted),
            "escape" => cx.emit(InputEvent::Cancelled),
            "c" | "[" if modifiers.control => cx.emit(InputEvent::Cancelled),
            "left" => self.move_to(self.previous(cursor), window, cx),
            "right" => self.move_to(self.next(cursor), window, cx),
            "home" => self.move_to(0, window, cx),
            "end" => self.move_to(self.text.len(), window, cx),
            "a" if modifiers.control => self.move_to(0, window, cx),
            "e" if modifiers.control => self.move_to(self.text.len(), window, cx),
            "backspace" => self.replace(self.previous(cursor)..cursor, "", window, cx),
            "h" if modifiers.control => self.replace(self.previous(cursor)..cursor, "", window, cx),
            "delete" => self.replace(cursor..self.next(cursor), "", window, cx),
            "u" if modifiers.control => self.replace(0..cursor, "", window, cx),
            "w" if modifiers.control => {
                self.replace(self.word_start(cursor)..cursor, "", window, cx)
            }
            "v" if command => {
                // The replacement doesn't exist in the gpui release the crates.io build uses.
                #[allow(deprecated)]
                let item = cx.read_from_clipboard();
                if let Some(text) = item.and_then(|item| item.text()) {
                    let line = text.lines().next().unwrap_or_default();
                    self.replace(cursor..cursor, line, window, cx);
                }
            }
            // Everything else comes back as text through the input handler.
            _ => return,
        }
        cx.stop_propagation();
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.selection = offset..offset;
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn replace(&mut self, range: Range<usize>, new: &str, window: &Window, cx: &mut Context<Self>) {
        self.text = [&self.text[..range.start], new, &self.text[range.end..]]
            .concat()
            .into();
        let cursor = range.start + new.len();
        self.selection = cursor..cursor;
        self.marked = None;
        window.notify_text_input_changed(&self.focus);
        cx.emit(InputEvent::Changed);
        cx.notify();
    }

    fn previous(&self, offset: usize) -> usize {
        self.text[..offset]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(ix, _)| ix)
    }

    fn next(&self, offset: usize) -> usize {
        self.text[offset..]
            .graphemes(true)
            .next()
            .map_or(offset, |grapheme| offset + grapheme.len())
    }

    fn word_start(&self, offset: usize) -> usize {
        self.text[..offset]
            .split_word_bound_indices()
            .rev()
            .find(|(_, word)| !word.trim().is_empty())
            .map_or(0, |(ix, _)| ix)
    }

    fn byte_offset(&self, offset: usize) -> usize {
        let mut units = 0;
        for (ix, c) in self.text.char_indices() {
            if units >= offset {
                return ix;
            }
            units += c.len_utf16();
        }
        self.text.len()
    }

    fn to_utf16(&self, offset: usize) -> usize {
        self.text[..offset].encode_utf16().count()
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.byte_offset(range.start)..self.byte_offset(range.end)
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.to_utf16(range.start)..self.to_utf16(range.end)
    }

    /// What the platform wants replaced: its own range, the composition, or the selection.
    fn target(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|range| self.range_from_utf16(&range))
            .or(self.marked.clone())
            .unwrap_or(self.selection.clone())
    }

    fn shape(&self, window: &Window) -> ShapedLine {
        let style = window.text_style();
        let run = |len: usize, marked: bool| TextRun {
            len,
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: marked.then_some(UnderlineStyle {
                color: Some(style.color),
                thickness: px(1.),
                wavy: false,
            }),
            strikethrough: None,
        };
        let marked = self.marked.clone().unwrap_or(0..0);
        let runs: Vec<_> = [
            run(marked.start, false),
            run(marked.len(), true),
            run(self.text.len() - marked.end, false),
        ]
        .into_iter()
        .filter(|run| run.len > 0)
        .collect();
        let font_size = style.font_size.to_pixels(window.rem_size());
        window
            .text_system()
            .shape_line(self.text.clone(), font_size, &runs, None)
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range);
        actual.replace(self.range_to_utf16(&range));
        Some(self.text[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selection),
            reversed: false,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selection = self.range_from_utf16(&range);
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.to_utf16(self.text.len()))
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        self.replace(self.target(range), &text, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.target(range);
        let start = range.start;
        self.replace(range, text, window, cx);
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        if let Some(selected) = selected {
            let base = self.to_utf16(start);
            let len = text.encode_utf16().count();
            self.selection = self
                .range_from_utf16(&(base + selected.start.min(len)..base + selected.end.min(len)));
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // An IME can ask after changing the text and before the next paint.
        let line = self.shape(window);
        let range = self.range_from_utf16(&range);
        Some(Bounds::from_corners(
            point(bounds.left() + line.x_for_index(range.start), bounds.top()),
            point(bounds.left() + line.x_for_index(range.end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (line, bounds) = self.layout.as_ref()?;
        let local = bounds.localize(&position)?;
        (line.text == self.text).then(|| self.to_utf16(line.closest_index_for_x(local.x)))
    }
}

struct InputElement(Entity<TextInput>);

impl gpui::Element for InputElement {
    type RequestLayoutState = ();
    type PrepaintState = (ShapedLine, PaintQuad);

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.0.read(cx);
        let line = input.shape(window);
        let x = bounds.left() + line.x_for_index(input.selection.end);
        let cursor = fill(
            Bounds::new(point(x, bounds.top()), size(px(2.), bounds.size.height)),
            theme::accent(),
        );
        (line, cursor)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        (line, cursor): &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.0.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        // Nothing sensible is left to do if a glyph can't be painted; the next frame tries again.
        line.paint(
            bounds.origin,
            window.line_height(),
            TextAlign::Left,
            None,
            window,
            cx,
        )
        .ok();
        if focus.is_focused(window) {
            window.paint_quad(cursor.clone());
        }
        let layout = (line.clone(), bounds);
        self.0.update(cx, |input, _| input.layout = Some(layout));
    }
}

impl Render for TextInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w_full()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .child(InputElement(cx.entity()))
    }
}
