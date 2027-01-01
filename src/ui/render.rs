use std::{ops::Range, sync::Arc, time::SystemTime};

use gpui::{
    AnyElement, Context, ExternalDragPayload, ExternalPaths, FileDragPaths, Image, MouseButton,
    MouseDownEvent, Pixels, Point, SharedString, TextOverflow, Window, div, img, prelude::*, px,
    relative, uniform_list,
};

use super::{Confirm, Filer, LOG_LINES, Level, MenuOf, Prompt, theme};
use crate::core::{
    config::Config, human_size, keymap::Action, names::Rename, ops::Mode, place::Known,
};

/// A row being dragged. The files are looked up when the drag needs them.
#[derive(Clone, Copy)]
struct RowDrag {
    side: usize,
    ix: usize,
}

struct DragLabel {
    text: SharedString,
    offset: Point<Pixels>,
}

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .pl(self.offset.x + px(12.))
            .pt(self.offset.y + px(12.))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::accent())
                    .text_color(theme::text())
                    .text_sm()
                    .child(self.text.clone()),
            )
    }
}

/// Columns make room for the name when a pane gets narrow, the date first.
#[derive(Clone, Copy)]
struct Columns {
    size: Option<Pixels>,
    date: Option<Pixels>,
}

impl Columns {
    fn new(pane: Pixels, font: Pixels) -> Self {
        Self {
            size: (pane >= font * 21.).then_some(font * 5.),
            date: (pane >= font * 31.).then_some(font * 9.2),
        }
    }
}

pub fn row_height(config: &Config) -> Pixels {
    (px(config.font_size) * 1.7).round()
}

/// 16 pixels, the size icons are drawn for, at the default font size.
pub fn icon_size(config: &Config) -> Pixels {
    (px(config.font_size) * 1.15).round()
}

impl Filer {
    fn render_row(
        &self,
        side: usize,
        ix: usize,
        icon: Option<Arc<Image>>,
        columns: Columns,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pane = &self.sides[side].pane;
        let row = &pane.rows[ix];
        let entry = &row.entry;
        let selected = pane.is_selected(ix);
        let cursor = pane.cursor == ix;
        let active = self.active == side;
        let cut = self.register.as_ref().is_some_and(|register| {
            register.mode == Mode::Move && register.paths.contains(&entry.path)
        });
        let color = if selected {
            theme::mark()
        } else if entry.is_dir {
            theme::accent()
        } else {
            theme::text()
        };
        let name: SharedString = if entry.is_dir {
            format!("{}/", entry.name).into()
        } else {
            entry.name.clone().into()
        };
        let filer = cx.entity();
        div()
            .id(ix)
            .h(row_height(&self.config))
            .w_full()
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .border_1()
            .border_color(gpui::transparent_black())
            .when(cursor, |row| row.bg(theme::surface()))
            .when(cursor && active, |row| row.border_color(theme::accent()))
            .when(cut, |row| row.opacity(0.5))
            .child(
                div()
                    .w(px(10.))
                    .flex_none()
                    .text_color(theme::mark())
                    .children(selected.then_some("*")),
            )
            .child(
                div()
                    .w(px(10.))
                    .ml(px(self.config.font_size * 1.3) * row.depth as f32)
                    .flex_none()
                    .text_color(theme::muted())
                    .when(entry.is_dir, |arrow| {
                        arrow.child(if row.open { "▾" } else { "▸" }).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if this.prompt.is_none() {
                                    this.select_row(side, ix, cx);
                                    this.run(Action::ToggleDirectory, None, window, cx);
                                }
                            }),
                        )
                    }),
            )
            .when(self.icons.is_some(), |row| {
                let size = icon_size(&self.config);
                let icon = icon.map(|icon| img(icon).size_full());
                row.child(div().size(size).flex_none().children(icon))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_overflow(TextOverflow::TruncateMiddle("…".into()))
                    .text_color(color)
                    .child(name),
            )
            .children(row.error.clone().map(|error| {
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_overflow(TextOverflow::Truncate("…".into()))
                    .text_color(Level::Error.color())
                    .child(error)
            }))
            .children(columns.size.map(|width| {
                let text = if entry.is_dir {
                    String::new()
                } else {
                    human_size(entry.size)
                };
                div().w(width).flex_none().text_right().child(text)
            }))
            .children(columns.date.map(|width| {
                div()
                    .w(width)
                    .flex_none()
                    .text_right()
                    .whitespace_nowrap()
                    .text_color(theme::muted())
                    .child(entry.modified.map(local_time).unwrap_or_default())
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if this.prompt.is_some() {
                        return;
                    }
                    this.select_row(side, ix, cx);
                    if event.click_count == 2 {
                        this.run(Action::Enter, None, window, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if this.prompt.is_some() {
                        return;
                    }
                    // Shift is the folder's menu, which the pane opens.
                    if !event.modifiers.shift {
                        cx.stop_propagation();
                        this.select_row(side, ix, cx);
                        this.context_menu(MenuOf::Files, true, event.modifiers.control, window, cx);
                    }
                }),
            )
            .on_drag(RowDrag { side, ix }, {
                let filer = filer.clone();
                move |drag, offset, _, cx| {
                    let targets = filer.read(cx).sides[drag.side].pane.targets_at(drag.ix);
                    let text = match targets.as_slice() {
                        [one] => SharedString::from(one.name.clone()),
                        many => crate::core::items(many.len()).into(),
                    };
                    cx.new(|_| DragLabel { text, offset })
                }
            })
            .external_drag_payload(move |drag: &RowDrag, _, cx| {
                let targets = filer.read(cx).sides[drag.side].pane.targets_at(drag.ix);
                (!targets.is_empty()).then(|| {
                    let files = targets
                        .into_iter()
                        .map(|entry| (entry.path.clone(), entry.is_dir));
                    ExternalDragPayload::Files(FileDragPaths::new(files))
                })
            })
            .into_any_element()
    }

    fn render_side(&self, side: usize, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let columns = Columns::new(width, px(self.config.font_size));
        let this = &self.sides[side];
        let highlight = theme::accent().opacity(0.12);
        div()
            .id(("side", side))
            .debug_selector(move || format!("side-{side}"))
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .when(side == 1 && !self.only, |el| {
                el.border_l_1().border_color(theme::surface())
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if this.prompt.is_some() {
                        return;
                    }
                    this.active = side;
                    cx.notify();
                    this.context_menu(MenuOf::Folder, true, event.modifiers.control, window, cx);
                }),
            )
            .drag_over::<RowDrag>(move |style, drag, _, _| {
                if drag.side == side {
                    style
                } else {
                    style.bg(highlight)
                }
            })
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(highlight))
            // Always a copy unless Shift is held: whether two directories share a drive is not
            // something to have to think about before letting go.
            .on_drop(cx.listener(move |this, drag: &RowDrag, window, cx| {
                if drag.side != side {
                    let mode = if window.modifiers().shift {
                        Mode::Move
                    } else {
                        Mode::Copy
                    };
                    let pane = &this.sides[side].pane;
                    if mode == Mode::Move && !pane.shows(&pane.dir) {
                        this.destination_not_ready(cx);
                        return;
                    }
                    let dest = pane.dir.clone();
                    let from = &mut this.sides[drag.side].pane;
                    let sources: Vec<_> = from
                        .targets_at(drag.ix)
                        .into_iter()
                        .map(|entry| entry.path.clone())
                        .collect();
                    from.clear_selection();
                    let known = from.known(&sources);
                    this.transfer(mode, sources, side, dest, known, cx);
                }
            }))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                this.active = side;
                this.transfer(
                    Mode::Copy,
                    paths.paths().to_vec(),
                    side,
                    this.sides[side].pane.dir.clone(),
                    Known::default(),
                    cx,
                );
            }))
            .child(
                div()
                    .h(px(30.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(theme::surface())
                    .text_color(if self.active == side {
                        theme::accent()
                    } else {
                        theme::muted()
                    })
                    .child(
                        div()
                            .w_full()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_overflow(TextOverflow::TruncateStart("…".into()))
                            .child(this.pane.dir.display().to_string()),
                    ),
            )
            .child(
                uniform_list(
                    ("rows", side),
                    this.pane.rows.len(),
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        range
                            .map(|ix| {
                                let entry = &this.sides[side].pane.rows[ix].entry;
                                let icon = this.icons.as_mut().and_then(|icons| icons.get(entry));
                                this.render_row(side, ix, icon, columns, cx)
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&this.scroll)
                .flex_1(),
            )
            .into_any_element()
    }

    fn render_log(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let line = px(20.);
        let running = self.jobs.waiting.front().map(|job| {
            let progress = &self.jobs.progress;
            let fraction = if progress.total == 0 {
                0.
            } else {
                (progress.done as f32 / progress.total as f32).min(1.)
            };
            let more = match self.jobs.waiting.len() - 1 {
                0 => String::new(),
                more => format!("  +{more} waiting"),
            };
            div()
                .h(line)
                .flex()
                .items_center()
                .gap_3()
                .whitespace_nowrap()
                .text_color(theme::text())
                .child(job.label.clone())
                .when(progress.total > 0, |row| {
                    row.child(
                        div()
                            .w(px(180.))
                            .h(px(6.))
                            .flex_none()
                            .rounded_full()
                            .bg(theme::surface())
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fraction))
                                    .rounded_full()
                                    .bg(theme::accent()),
                            ),
                    )
                    .child(format!(
                        "{:.0}%  {} / {}",
                        fraction * 100.,
                        human_size(progress.done),
                        human_size(progress.total)
                    ))
                })
                .child(
                    div()
                        .text_color(theme::muted())
                        .child(format!("{}{more}", progress.current)),
                )
        });
        let room = LOG_LINES - usize::from(running.is_some());
        let skip = self.log.lines.len().saturating_sub(room);
        div()
            .debug_selector(|| "log-strip".into())
            .flex_none()
            .h(line * LOG_LINES as f32 + px(9.))
            .px_3()
            .py_1()
            .border_t_1()
            .border_color(theme::surface())
            .overflow_hidden()
            .text_size(px(12.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.prompt.is_none() && !this.help {
                        this.log.toggle();
                        this.keymap.cancel();
                        cx.notify();
                    }
                }),
            )
            .children(self.log.lines.iter().skip(skip).map(|entry| {
                div()
                    .h(line)
                    .whitespace_nowrap()
                    .text_color(entry.level.color())
                    .child(entry.text.clone())
            }))
            .children(running)
    }

    fn render_status(&self) -> AnyElement {
        let bar = div()
            .flex_none()
            .h(px(28.))
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .bg(theme::surface());
        match &self.prompt {
            Some(Prompt::Text { kind, input, .. }) => bar
                .gap_0()
                .child(
                    div()
                        .flex_none()
                        .text_color(theme::accent())
                        .child(kind.label()),
                )
                .child(div().flex_1().min_w_0().child(input.clone()))
                .into_any_element(),
            Some(Prompt::Confirm(confirm)) => bar
                .text_color(theme::mark())
                .whitespace_nowrap()
                .child(confirm.message())
                .into_any_element(),
            Some(Prompt::Bookmark { set }) => bar
                .text_color(theme::mark())
                .whitespace_nowrap()
                .child(if *set {
                    "Bookmark this directory: type a letter  [Esc] cancel"
                } else {
                    "Go to a bookmark: type its letter  [Esc] cancel"
                })
                .into_any_element(),
            None => {
                let pane = &self.sides[self.active].pane;
                let mode = if self.log.view.is_some() {
                    "LOG"
                } else if pane.visual_anchor.is_some() {
                    "VISUAL"
                } else {
                    "NORMAL"
                };
                let selected = pane.selected();
                let size: u64 = selected
                    .iter()
                    .filter(|entry| !entry.is_dir)
                    .map(|entry| entry.size)
                    .sum();
                let row = (pane.cursor + 1).min(pane.rows.len());
                bar.child(div().text_color(theme::accent()).child(mode))
                    .when(!selected.is_empty(), |bar| {
                        bar.child(format!(
                            "{} selected · {}",
                            selected.len(),
                            human_size(size)
                        ))
                    })
                    .child(div().flex_1())
                    .child(self.keymap.pending())
                    .child(
                        div()
                            .text_color(theme::muted())
                            .child(format!("{row}/{}", pane.rows.len())),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_bookmarks(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let bookmarks = self.bookmarks.all();
        let is_empty = bookmarks.is_empty();
        let rows = bookmarks.into_iter().map(|(letter, path)| {
            div()
                .id(SharedString::from(letter.to_string()))
                .h(row_height(&self.config))
                .px_3()
                .flex()
                .items_center()
                .gap_3()
                .hover(|row| row.bg(theme::surface()))
                .child(
                    div()
                        .w(px(20.))
                        .flex_none()
                        .text_color(theme::accent())
                        .child(letter.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_overflow(TextOverflow::TruncateStart("…".into()))
                        .child(path.display().to_string()),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(Prompt::Bookmark { set: false }) = this.prompt {
                            this.prompt = None;
                            this.goto_bookmark(letter, cx);
                            cx.notify();
                        }
                    }),
                )
        });
        div()
            .id("bookmarks")
            .debug_selector(|| "bookmarks".into())
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .max_h_full()
            .overflow_y_scroll()
            .py_1()
            .bg(theme::background())
            .border_t_1()
            .border_color(theme::accent())
            .occlude()
            .children(rows)
            .when(is_empty, |el| {
                el.child(
                    div()
                        .px_3()
                        .text_color(theme::muted())
                        .child("no bookmarks yet"),
                )
            })
    }

    fn render_renames(&self, renames: &[Rename]) -> impl IntoElement + use<> {
        let name = |path: &std::path::Path| -> SharedString {
            let name = path.file_name().unwrap_or_default();
            name.to_string_lossy().into_owned().into()
        };
        let cell = || {
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_overflow(TextOverflow::TruncateMiddle("…".into()))
        };
        let rows = renames.iter().map(|(from, to)| {
            div()
                .px_3()
                .h(row_height(&self.config))
                .flex()
                .items_center()
                .gap_3()
                .child(cell().text_color(theme::muted()).child(name(from)))
                .child(div().flex_none().text_color(theme::accent()).child("→"))
                .child(cell().child(name(to)))
        });
        div()
            .id("renames")
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .max_h_full()
            .overflow_y_scroll()
            .py_1()
            .bg(theme::background())
            .border_t_1()
            .border_color(theme::accent())
            .occlude()
            .children(rows)
    }

    fn render_help(&self) -> impl IntoElement + use<> {
        div()
            .id("help")
            .absolute()
            .inset_0()
            .overflow_y_scroll()
            .p_6()
            .bg(theme::background())
            .text_size(px(13.))
            .occlude()
            .children(self.keymap.help().into_iter().map(|(keys, help)| {
                let help = help.to_string();
                div()
                    .flex()
                    .gap_4()
                    .py(px(1.))
                    .child(
                        div()
                            .w(px(260.))
                            .flex_none()
                            .text_right()
                            .text_color(theme::accent())
                            .child(keys),
                    )
                    .child(help)
            }))
            .child(
                div()
                    .pt_4()
                    .text_color(theme::muted())
                    .child(crate::core::ex::USAGE),
            )
    }
}

impl Render for Filer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = if self.only {
            self.active..self.active + 1
        } else {
            0..2
        };
        let width = window.viewport_size().width / shown.len() as f32;
        let sides: Vec<_> = shown
            .map(|side| match &self.preview {
                Some(preview) if side != self.active => self.render_preview(preview, side),
                _ => self.render_side(side, width, cx),
            })
            .collect();
        div()
            .id("filer")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::background())
            .text_color(theme::text())
            .text_size(px(self.config.font_size))
            .when_some(self.config.font_family.clone(), |el, family| {
                el.font_family(family)
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .children(sides)
                    .when(matches!(self.prompt, Some(Prompt::Bookmark { .. })), |el| {
                        el.child(self.render_bookmarks(cx))
                    })
                    .children(match &self.prompt {
                        Some(Prompt::Confirm(Confirm::Rename { renames, .. })) => {
                            Some(self.render_renames(renames))
                        }
                        _ => None,
                    })
                    .when_some(self.log.view.clone(), |el, view| {
                        el.child(self.render_log_view(&view, cx))
                    })
                    .when(self.help, |el| el.child(self.render_help())),
            )
            .child(self.render_log(cx))
            .child(self.render_status())
    }
}

fn local_time(time: SystemTime) -> String {
    jiff::Timestamp::try_from(time)
        .map(|time| {
            time.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}
