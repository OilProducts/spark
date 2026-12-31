//! TextView owns a drag until it spans messages or loses its mounted anchor.
use super::*;
use gpui::InputEvent as _;
use gpui::{
    Bounds, EntityId, HitboxBehavior, ListOffset, MouseButton, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, ScrollDelta, ScrollEvent, canvas, point,
};
use gpui_base::{
    AutoScroll, GlobalState, TextSelection, TextSelectionHandle, TextSelectionRegistration,
    text::{RangeHighlight, RenderedText},
};
use std::ops::Range;

#[derive(Clone, PartialEq)]
struct SelectionPoint {
    key: String,
    source_offset: usize,
}

struct MountedRow {
    ix: usize,
    key: String,
    state: Entity<TextViewState>,
    bounds: Bounds<Pixels>,
    visible: Bounds<Pixels>,
}

struct Span {
    anchor: SelectionPoint,
    cursor: SelectionPoint,
    pointer: Option<Point<Pixels>>,
    promoted: bool,
}

pub(super) struct Selection {
    handle: TextSelectionHandle,
    span: Option<Span>,
    viewport: Bounds<Pixels>,
    mounted: Vec<MountedRow>,
    scroll: AutoScroll,
    stall: (Option<ListOffset>, u8),
    pub(super) applied: HashMap<String, RangeHighlight>,
    pub(super) highlight_notified: HashSet<EntityId>,
}

pub(super) fn extends(old: &Row, new: &Row) -> bool {
    old == new
        || old
            .markdown_source()
            .zip(new.markdown_source())
            .is_some_and(|(a, b)| b.starts_with(&a))
}

impl Selection {
    pub(super) fn new(cx: &mut Context<Transcript>) -> Self {
        let handle = TextSelectionHandle::new("", cx);
        let view = cx.weak_entity();
        handle.copy_with(
            move |cx| {
                view.upgrade()
                    .map(|v| v.read(cx).copy_selection(cx))
                    .unwrap_or_default()
            },
            cx,
        );
        let view = cx.weak_entity();
        handle.clear_with(
            move |cx| {
                // Escape can run inside Transcript::shortcut. Defer cleanup to avoid
                // re-entering Transcript and let Shift+click reclaim the anchor in bubble.
                let view = view.clone();
                cx.defer(move |cx| {
                    _ = view.update(cx, |t, cx| {
                        if t.selection.span.as_ref().is_some_and(|s| s.promoted)
                            && !t.selection.handle.has_local_selection(cx)
                        {
                            t.clear_selection(cx);
                        }
                    });
                });
            },
            cx,
        );
        Self {
            handle,
            span: None,
            viewport: Default::default(),
            mounted: Vec::new(),
            scroll: AutoScroll::default(),
            stall: (None, 0),
            applied: HashMap::new(),
            highlight_notified: HashSet::new(),
        }
    }

    pub(super) fn endpoint(&self, key: &str) -> bool {
        self.span
            .as_ref()
            .is_some_and(|s| s.anchor.key == key || s.cursor.key == key)
    }

    pub(super) fn track(
        &self,
        ix: usize,
        key: String,
        state: Entity<TextViewState>,
        view: TextView,
        cx: &Context<Transcript>,
    ) -> impl IntoElement + use<> {
        let owner = cx.entity();
        div().child(view).on_prepaint(move |bounds, _, cx| {
            owner.update(cx, |t, _| {
                let visible = bounds.intersect(&t.selection.viewport);
                if visible.size.height >= px(1.) && visible.size.width >= px(1.) {
                    t.selection.mounted.push(MountedRow {
                        ix,
                        key,
                        state,
                        bounds,
                        visible,
                    });
                }
            });
        })
    }

    fn hit(&self, pos: Point<Pixels>, press: bool, cx: &App) -> Option<SelectionPoint> {
        let row = self
            .mounted
            .iter()
            .filter(|r| r.visible.top() <= pos.y)
            .max_by_key(|r| r.ix)
            .or_else(|| self.mounted.iter().min_by_key(|r| r.ix))?;
        let (b, v) = (row.bounds, row.visible);
        if press && !v.contains(&pos) {
            return None;
        }
        let state = row.state.read(cx);
        let source_offset = if pos.y < b.top() {
            0
        } else if pos.y > b.bottom() {
            state.rendered_text().source().len()
        } else {
            state
                .source_offset_for_point(point(
                    pos.x.clamp(v.left() + px(0.5), v.right() - px(0.5)),
                    pos.y.clamp(v.top(), v.bottom() - px(0.5)),
                ))?
                .offset()
        };
        Some(SelectionPoint {
            key: row.key.clone(),
            source_offset,
        })
    }

    fn ordered<'a>(&'a self, rows: &[Row]) -> Option<[(usize, &'a SelectionPoint); 2]> {
        let span = self.span.as_ref().filter(|s| s.promoted)?;
        let locate = |p: &SelectionPoint| rows.iter().position(|r| r.key == p.key);
        let mut ends = [
            (locate(&span.anchor)?, &span.anchor),
            (locate(&span.cursor)?, &span.cursor),
        ];
        ends.sort_by_key(|(ix, p)| (*ix, p.source_offset));
        Some(ends)
    }
}

fn range(
    [(first, a), (last, b)]: [(usize, &SelectionPoint); 2],
    ix: usize,
    text: &RenderedText,
) -> Option<Range<usize>> {
    if !(first..=last).contains(&ix) {
        return None;
    }
    if first < ix && ix < last {
        return Some(0..text.len());
    }
    let start = if ix == first { a.source_offset } else { 0 };
    let end = if ix == last {
        b.source_offset
    } else {
        text.source().len()
    };
    text.range_for_source(start..end)
}

impl Transcript {
    fn copy_selection(&self, cx: &App) -> String {
        let Some(ends) = self.selection.ordered(&self.rows) else {
            return String::new();
        };
        let [(first, _), (last, _)] = ends;
        let mut pieces = Vec::new();
        for ix in first..=last {
            let row = &self.rows[ix];
            if matches!(&row.kind, RowKind::Thinking{id,..} if self.collapsed_thinking.contains(id))
            {
                continue;
            }
            let mut piece = if let Some(cached) = self.texts.get(&row.key)
                && (ix == first || ix == last || !cached.state.read(cx).is_parsing())
            {
                let text = cached.state.read(cx).rendered_text();
                let Some(r) = range(ends, ix, &text) else {
                    continue;
                };
                text.as_str()[r].to_owned()
            } else if let RowKind::User { content, .. } = &row.kind {
                content.clone()
            } else if let Some(src) = row.markdown_source() {
                // ponytail: extract unseen interiors as plain text without starting background parsers.
                markdown::to_mdast(&src, &markdown::ParseOptions::gfm())
                    .map(|doc| {
                        doc.children()
                            .expect("Markdown root")
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or(src)
            } else {
                continue;
            };
            piece.truncate(piece.trim_end_matches('\n').len());
            if !piece.is_empty() {
                pieces.push(piece);
            }
        }
        pieces.join("\n\n")
    }

    pub(super) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.selection.span.take().is_none() {
            return;
        }
        self.selection.scroll.stop();
        self.selection.handle.set_local_selection(false, cx);
        self.highlights(cx);
        cx.notify();
    }

    fn highlights(&mut self, cx: &mut Context<Self>) {
        let mut next = HashMap::new();
        if let Some(ends) = self.selection.ordered(&self.rows) {
            for row in &self.selection.mounted {
                let text = row.state.read(cx).rendered_text();
                if let Some(r) = range(ends, row.ix, &text).filter(|r| !r.is_empty()) {
                    next.insert(
                        row.key.clone(),
                        RangeHighlight::new(r, cx.theme().selection),
                    );
                }
            }
        }
        let prev = std::mem::replace(&mut self.selection.applied, next);
        for key in prev.keys().chain(
            self.selection
                .applied
                .keys()
                .filter(|key| !prev.contains_key(*key)),
        ) {
            let new = self.selection.applied.get(key);
            if prev.get(key) == new {
                continue;
            }
            if let Some(cached) = self.texts.get(key) {
                self.selection
                    .highlight_notified
                    .insert(cached.state.entity_id());
                // An empty set also notifies if the old range covered only custom
                // objects. That consumes the guard before the next layout change.
                cached.state.update(cx, |s, cx| {
                    s.set_range_highlights(new.cloned(), cx)
                        .expect("range from current rendered text");
                });
                cx.notify();
            }
        }
    }

    fn auto_scroll(&mut self, pos: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let bounds = self.selection.viewport;
        if bounds.size.width < px(2.) || bounds.size.height < px(2.) {
            return;
        }
        let delta = AutoScroll::compute_delta(pos.y, bounds);
        let position = point(
            pos.x.clamp(bounds.left() + px(1.), bounds.right() - px(1.)),
            pos.y.clamp(bounds.top() + px(1.), bounds.bottom() - px(1.)),
        );
        let window = window.window_handle();
        self.selection.stall = (None, 0);
        self.selection.scroll.last_drag_position = Some(position);
        self.selection.scroll.set(delta, cx, move |delta, t, cx| {
            let top = t.scroller.read(cx).logical_scroll_top();
            let (last, ticks) = &mut t.selection.stall;
            if *last == Some(top) {
                *ticks += 1;
                if *ticks >= 3 {
                    t.selection.scroll.stop();
                    return;
                }
            } else {
                *last = Some(top);
                *ticks = 0;
            }
            let Some(position) = t.selection.scroll.last_drag_position else {
                return;
            };
            cx.defer(move |cx| {
                _ = window.update(cx, |_, window, cx| {
                    window.dispatch_event(
                        ScrollEvent {
                            position,
                            delta: ScrollDelta::Pixels(point(px(0.), -delta)),
                            ..Default::default()
                        }
                        .to_platform_input(),
                        cx,
                    );
                });
            });
        });
    }

    // The first canvas resets the frame before the scroller prepaints its rows.
    // The last registers in the current scope, then defers updates until paint is over.
    pub(super) fn selection_host<E: IntoElement>(
        &self,
        scroller: E,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<E> {
        let owner = cx.entity();
        let paint = owner.clone();
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .on_prepaint(move |bounds, _, cx| {
                owner.update(cx, |t, _| {
                    t.selection.viewport = bounds;
                    t.selection.mounted.clear();
                });
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|t, e: &gpui::MouseDownEvent, _, cx| {
                    if GlobalState::is_text_selection_suppressed(cx)
                        || GlobalState::is_touch_press(cx)
                    {
                        return;
                    }
                    let Some(cursor) = t.selection.hit(e.position, true, cx) else {
                        return;
                    };
                    let anchor = t
                        .selection
                        .span
                        .as_ref()
                        .filter(|s| s.promoted && e.modifiers.shift)
                        .map(|s| s.anchor.clone());
                    t.clear_selection(cx);
                    let promoted = anchor.is_some();
                    if promoted {
                        GlobalState::suppress_text_selection(cx);
                        t.selection.handle.set_local_selection(true, cx);
                        cx.notify();
                    }
                    t.selection.span = Some(Span {
                        anchor: anchor.unwrap_or_else(|| cursor.clone()),
                        cursor,
                        pointer: Some(e.position),
                        promoted,
                    });
                }),
            )
            .child(scroller)
            .child(
                canvas(
                    |_, w, _| {
                        // Copy and clear only. Keep this participant beyond every native
                        // row so it cannot win a hit or precede text on the next press.
                        w.insert_hitbox(
                            Bounds::new(point(px(1e7), px(1e7)), Default::default()),
                            HitboxBehavior::Normal,
                        )
                    },
                    move |_, hitbox, w, cx| {
                        let selection = &paint.read(cx).selection;
                        if let Some(span) = &selection.span {
                            if span.promoted {
                                let handle = selection.handle.clone();
                                let bounds = hitbox.bounds;
                                let reg = TextSelectionRegistration::new(hitbox, bounds)
                                    .with_rendered_element(&handle, w, cx);
                                handle.register(reg, w, cx);
                            }
                            let view = paint.clone();
                            w.defer(cx, move |w, cx| {
                                let t = view.read(cx);
                                if t.selection
                                    .mounted
                                    .iter()
                                    .any(|r| t.rows.get(r.ix).is_none_or(|row| row.key != r.key))
                                {
                                    return;
                                }
                                project(&view, None, w, cx);
                                view.update(cx, |t, cx| t.highlights(cx));
                            });
                        }
                        let view = paint.clone();
                        w.on_mouse_event(move |e: &MouseMoveEvent, phase, w, cx| {
                            if phase.capture()
                                && view
                                    .read(cx)
                                    .selection
                                    .span
                                    .as_ref()
                                    .is_some_and(|s| s.pointer.is_some())
                            {
                                if e.pressed_button == Some(MouseButton::Left) {
                                    project(&view, Some(e.position), w, cx);
                                } else {
                                    view.update(cx, |t, _| t.end_drag());
                                }
                            }
                        });
                        w.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                            if phase.capture()
                                && e.button == MouseButton::Left
                                && paint.update(cx, |t, _| t.end_drag())
                            {
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
    }

    fn end_drag(&mut self) -> bool {
        self.selection.scroll.stop();
        if let Some(span) = &mut self.selection.span
            && span.promoted
        {
            return span.pointer.take().is_some();
        }
        self.selection.span = None;
        false
    }
}

// Project again after paint, when hit testing describes the newly mounted rows.
fn project(
    view: &Entity<Transcript>,
    moved: Option<Point<Pixels>>,
    window: &mut Window,
    cx: &mut App,
) {
    let selection = &view.read(cx).selection;
    let Some(span) = &selection.span else {
        return;
    };
    let Some(last) = span.pointer else {
        return;
    };
    let pos = moved.unwrap_or(last);
    let cursor = selection
        .hit(pos, false, cx)
        .unwrap_or_else(|| span.cursor.clone());
    // A stretch of tool rows can fill the viewport before we meet more text.
    let leaving = AutoScroll::compute_delta(pos.y, selection.viewport).is_some_and(|delta| {
        selection.mounted.iter().any(|r| {
            r.key == span.anchor.key
                && ((delta > px(0.)
                    && pos.y > r.bounds.bottom()
                    && r.ix + 1 < view.read(cx).rows.len())
                    || (delta < px(0.) && pos.y < r.bounds.top() && r.ix > 0))
        })
    });
    let promote = !span.promoted
        && (leaving
            || cursor.key != span.anchor.key
            || !selection.mounted.iter().any(|r| r.key == span.anchor.key));
    if promote {
        TextSelection::clear(window, cx);
    }
    view.update(cx, |t, cx| {
        let Some(span) = &mut t.selection.span else {
            return;
        };
        span.pointer = Some(pos);
        span.promoted |= promote;
        if promote {
            t.selection.handle.set_local_selection(true, cx);
        }
        if promote || (span.promoted && cursor != span.cursor) {
            cx.notify();
        }
        span.cursor = cursor;
        if span.promoted && (promote || moved.is_some()) {
            t.auto_scroll(pos, window, cx);
        }
    });
}
