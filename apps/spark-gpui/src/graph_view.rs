//! Shared native and Wasm Agent graph detail view: deterministic layered
//! diagram painted with GPUI paths plus an equivalent keyboard-usable list view,
//! focus switching, open-requests filtering, and exact-target navigation down
//! to 386×420 (650×420 window).

use std::collections::{BTreeSet, HashMap};

use crate::board_view::{project_display, readable_utc};
use crate::graph::{Connection, Message, Request};
use crate::overview_view::chat_preview;
use crate::ui::{Colors, colored_note as note};
use gpui::{AnyElement, Hsla, PathBuilder, Point, SharedString, canvas, point};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};

use super::*;

const NODE_W: f32 = 216.0;
const NODE_H: f32 = 116.0;
const GAP_X: f32 = 52.0;
const GAP_Y: f32 = 58.0;
const PAD: f32 = 20.0;
const MAX_PER_ROW: usize = 4;
const PORT_STEP: f32 = 28.0;
const ARROW_LEN: f32 = 9.0;
const ARROW_HALF_W: f32 = 4.5;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
struct NodeBox {
    id: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    row: usize,
    col: usize,
}

#[derive(Clone, Debug, PartialEq)]
struct RoutedEdge {
    source: String,
    target: String,
    directed: bool,
    points: Vec<(f32, f32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct GraphLayout {
    width: f32,
    height: f32,
    nodes: Vec<NodeBox>,
    edges: Vec<RoutedEdge>,
}

fn line(color: Hsla, text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .w_full()
        .min_w_0()
        .truncate()
        .text_xs()
        .text_color(color)
        .child(text.into())
}

fn section_heading(title: String, color: Hsla) -> impl IntoElement {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(title)
}

pub(super) fn state_color(colors: &Colors, state: &str) -> Hsla {
    match state {
        "Needs you" | "Waiting for reply" => colors.warning,
        "Working" => colors.accent,
        _ => colors.muted,
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

pub(super) fn chat_name<'a>(chat: &'a Chat, id: &'a str) -> &'a str {
    let title = chat.title.trim();
    if !title.is_empty() {
        title
    } else if !chat.handle.trim().is_empty() {
        chat.handle.trim()
    } else {
        id
    }
}

pub(super) fn chat_meta(chat: &Chat, id: &str, projects: &[Project]) -> String {
    let mut parts = Vec::new();
    if !chat.handle.trim().is_empty() {
        parts.push(format!("@{}", chat.handle.trim()));
    }
    if !chat.project_path.is_empty() {
        parts.push(if api::valid_segment(id) {
            project_display(&chat.project_path, projects)
        } else {
            chat.project_path.clone()
        });
    }
    if parts.is_empty() {
        id.to_owned()
    } else {
        parts.join(" · ")
    }
}

pub(super) fn chat_full(id: &str, chats: &HashMap<String, Chat>, projects: &[Project]) -> String {
    description(id, &chats[id], projects)
}

fn description(id: &str, chat: &Chat, projects: &[Project]) -> String {
    let (name, meta) = (chat_name(chat, id), chat_meta(chat, id, projects));
    if meta == name {
        format!("{name} ({id})")
    } else {
        format!("{name} · {meta}")
    }
}

// Use the same compact, unique endpoint on arrows and their Open buttons.
// Full titles and paths stay in the focus picker, list and accessible names.
fn endpoint(id: &str, chat: &Chat) -> String {
    let handle = chat.handle.trim();
    if handle.is_empty() {
        id.to_owned()
    } else {
        format!("@{handle}")
    }
}

fn card_details(colors: &Colors, chat: &Chat, due: usize) -> (Option<(Hsla, String)>, String) {
    let summary = if due > 0 {
        Some((
            colors.warning,
            format!("{} to handle", plural(due, "request", "requests")),
        ))
    } else {
        chat_preview(chat).map(|p| (colors.muted, p))
    };
    let mut parts = Vec::new();
    if chat.metadata.inbox_paused {
        parts.push("Inbox paused".to_owned());
    }
    let ts = readable_utc(&chat.updated_at);
    if !ts.is_empty() {
        parts.push(ts);
    }
    (summary, parts.join(" · "))
}

fn edge_sides(su: &NodeBox, sv: &NodeBox, u: usize, v: usize, has_rev: bool) -> (Side, Side) {
    if su.row == sv.row {
        if su.col.abs_diff(sv.col) == 1 {
            if su.col < sv.col {
                (Side::Right, Side::Left)
            } else {
                (Side::Left, Side::Right)
            }
        } else if has_rev && u > v {
            (Side::Bottom, Side::Bottom)
        } else {
            (Side::Top, Side::Top)
        }
    } else if su.row < sv.row {
        (Side::Bottom, Side::Top)
    } else {
        (Side::Top, Side::Bottom)
    }
}

fn compute_layout(members: &[&str], connections: &[Connection<'_>]) -> GraphLayout {
    if members.is_empty() {
        return GraphLayout::default();
    }
    let n = members.len();
    let index: HashMap<&str, usize> = members.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    let directed: BTreeSet<(usize, usize)> = connections
        .iter()
        .filter(|c| c.directed)
        .filter_map(|c| {
            let (u, v) = (*index.get(c.source)?, *index.get(c.target)?);
            (u != v).then_some((u, v))
        })
        .collect();

    // Break directed cycles deterministically; keep reciprocal pairs side-by-side.
    let (mut adj, mut indeg) = (vec![Vec::new(); n], vec![0usize; n]);
    for &(u, v) in &directed {
        if !directed.contains(&(v, u)) {
            adj[u].push(v);
            indeg[v] += 1;
        }
    }
    // Layer the acyclic part in one pass. A cycle stays together on the
    // last layer it reached and still draws every directed edge.
    let mut depth = vec![0usize; n];
    let mut ready: Vec<_> = (0..n).filter(|&i| indeg[i] == 0).collect();
    while let Some(u) = ready.pop() {
        for &v in &adj[u] {
            depth[v] = depth[v].max(depth[u] + 1);
            indeg[v] -= 1;
            if indeg[v] == 0 {
                ready.push(v);
            }
        }
    }
    let mut layers = vec![Vec::new(); depth.iter().max().unwrap() + 1];
    for (i, d) in depth.into_iter().enumerate() {
        layers[d].push(i);
    }
    let rows: Vec<_> = layers
        .iter()
        .flat_map(|row| row.chunks(MAX_PER_ROW))
        .collect();

    let max_cols = rows.iter().map(|r| r.len()).max().unwrap_or(1);
    let full_w = max_cols as f32 * NODE_W + max_cols.saturating_sub(1) as f32 * GAP_X;
    let mut placed: Vec<Option<NodeBox>> = vec![None; n];
    for (row_ix, row) in rows.iter().enumerate() {
        let row_w = row.len() as f32 * NODE_W + row.len().saturating_sub(1) as f32 * GAP_X;
        let (x0, y) = ((full_w - row_w) * 0.5, row_ix as f32 * (NODE_H + GAP_Y));
        for (col_ix, &m) in row.iter().enumerate() {
            placed[m] = Some(NodeBox {
                id: members[m].to_owned(),
                x: x0 + col_ix as f32 * (NODE_W + GAP_X),
                y,
                w: NODE_W,
                h: NODE_H,
                row: row_ix,
                col: col_ix,
            });
        }
    }
    let mut nodes: Vec<NodeBox> = placed.into_iter().flatten().collect();

    // Collect valid edges and assign distinct ports per (node, side) so multiple
    // edges arriving at the same border never merge visually.
    let mut valid = Vec::new();
    let mut side_ports: HashMap<_, Vec<_>> = HashMap::new();
    for c in connections {
        let (u, v) = (index[c.source], index[c.target]);
        let has_rev = c.directed && directed.contains(&(v, u));
        let (us, vs) = edge_sides(&nodes[u], &nodes[v], u, v, has_rev);
        let ix = valid.len();
        valid.push((u, v, c.directed, has_rev));
        for (end, (node, side, other)) in [(u, us, v), (v, vs, u)].into_iter().enumerate() {
            let pos = match side {
                Side::Top | Side::Bottom => nodes[other].x,
                Side::Left | Side::Right => nodes[other].y,
            };
            side_ports
                .entry((node, side))
                .or_default()
                .push((pos as i32, v < u, ix, end));
        }
    }
    let mut offsets = vec![[0.0; 2]; valid.len()];
    for ((_, side), mut group) in side_ports {
        group.sort_unstable();
        let count = group.len();
        let span = match side {
            Side::Top | Side::Bottom => NODE_W,
            Side::Left | Side::Right => NODE_H,
        };
        let step = PORT_STEP.min((span - 36.0) / (count.saturating_sub(1).max(1) as f32));
        for (slot, (_, _, edge, end)) in group.into_iter().enumerate() {
            offsets[edge][end] = (slot as f32 - (count - 1) as f32 * 0.5) * step;
        }
    }

    let mut lanes = [0usize; 3]; // [arch, right_gutter, left_gutter]
    let mut edges = Vec::with_capacity(valid.len());
    for (ix, &(u, v, is_dir, has_rev)) in valid.iter().enumerate() {
        let points = route_edge(
            &nodes[u],
            &nodes[v],
            u > v,
            has_rev,
            offsets[ix],
            full_w,
            &mut lanes,
        );
        edges.push(RoutedEdge {
            source: nodes[u].id.clone(),
            target: nodes[v].id.clone(),
            directed: is_dir,
            points,
        });
    }

    let pts = nodes
        .iter()
        .flat_map(|n| [(n.x, n.y), (n.x + n.w, n.y + n.h)])
        .chain(edges.iter().flat_map(|e| e.points.iter().copied()));
    let (min_x, min_y, max_x, max_y) = pts.fold(
        (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ),
        |(lx, ly, hx, hy), (x, y)| (lx.min(x), ly.min(y), hx.max(x), hy.max(y)),
    );
    let (dx, dy) = (PAD - min_x, PAD - min_y);
    for n in &mut nodes {
        n.x += dx;
        n.y += dy;
    }
    for p in edges.iter_mut().flat_map(|e| &mut e.points) {
        p.0 += dx;
        p.1 += dy;
    }

    GraphLayout {
        width: (max_x - min_x + PAD * 2.0).max(NODE_W + PAD * 2.0),
        height: (max_y - min_y + PAD * 2.0).max(NODE_H + PAD * 2.0),
        nodes,
        edges,
    }
}

fn route_edge(
    su: &NodeBox,
    sv: &NodeBox,
    reverse: bool,
    has_rev: bool,
    [u_off, v_off]: [f32; 2],
    full_w: f32,
    lanes: &mut [usize; 3],
) -> Vec<(f32, f32)> {
    let (ucx, ucy, vcx, vcy) = (
        su.x + su.w * 0.5,
        su.y + su.h * 0.5,
        sv.x + sv.w * 0.5,
        sv.y + sv.h * 0.5,
    );
    let row_diff = su.row.abs_diff(sv.row);

    if row_diff == 0 {
        if su.col.abs_diff(sv.col) == 1 {
            let (sx, ex) = if su.col < sv.col {
                (su.x + su.w, sv.x)
            } else {
                (su.x, sv.x + sv.w)
            };
            let (sy, ey) = (ucy + u_off, vcy + v_off);
            if (sy - ey).abs() < 0.5 {
                return vec![(sx, sy), (ex, ey)];
            }
            let mx = (sx + ex) * 0.5;
            return vec![(sx, sy), (mx, sy), (mx, ey), (ex, ey)];
        }
        let dist = 16.0 + (lanes[0] % 3) as f32 * 8.0;
        lanes[0] += 1;
        let (ay, cy) = if has_rev && reverse {
            (su.y + su.h, su.y + su.h + dist)
        } else {
            (su.y, su.y - dist)
        };
        return vec![
            (ucx + u_off, ay),
            (ucx + u_off, cy),
            (vcx + v_off, cy),
            (vcx + v_off, ay),
        ];
    }

    let down = su.row < sv.row;
    let (sx, ex) = (ucx + u_off, vcx + v_off);
    let (sy, ey) = if down {
        (su.y + su.h, sv.y)
    } else {
        (su.y, sv.y + sv.h)
    };
    if row_diff == 1 {
        if (sx - ex).abs() < 0.5 {
            return vec![(sx, sy), (ex, ey)];
        }
        let sign = if !reverse { -1.0 } else { 1.0 };
        let mid_y = (sy + ey) * 0.5 + if has_rev { sign * 7.0 } else { 0.0 };
        return vec![(sx, sy), (sx, mid_y), (ex, mid_y), (ex, ey)];
    }

    let (gx, stub) = if has_rev && reverse {
        let s = lanes[2];
        lanes[2] += 1;
        (-22.0 - s as f32 * 14.0, 24.0)
    } else {
        let s = lanes[1];
        lanes[1] += 1;
        (full_w + 22.0 + s as f32 * 14.0, 16.0)
    };
    let (y1, y2) = if down {
        (sy + stub, ey - stub)
    } else {
        (sy - stub, ey + stub)
    };
    vec![(sx, sy), (sx, y1), (gx, y1), (gx, y2), (ex, y2), (ex, ey)]
}

fn paint_edge(color: Hsla, edge: &RoutedEdge, origin: Point<gpui::Pixels>, window: &mut Window) {
    if edge.points.len() < 2 {
        return;
    }
    let to_pt = |(x, y): (f32, f32)| point(origin.x + px(x), origin.y + px(y));
    let mut shaft = edge.points.clone();
    let mut arrow = None;

    if edge.directed {
        let last = shaft.len() - 1;
        let ((x1, y1), (x2, y2)) = (shaft[last - 1], shaft[last]);
        let (dx, dy) = (x2 - x1, y2 - y1);
        let len = (dx * dx + dy * dy).sqrt();
        if len > 1.0 {
            let ((ux, uy), (nx, ny)) = ((dx / len, dy / len), (-dy / len, dx / len));
            let tip = (x2 - ux, y2 - uy);
            let base = (tip.0 - ux * ARROW_LEN, tip.1 - uy * ARROW_LEN);
            shaft[last] = base;
            arrow = Some([
                tip,
                (base.0 + nx * ARROW_HALF_W, base.1 + ny * ARROW_HALF_W),
                (base.0 - nx * ARROW_HALF_W, base.1 - ny * ARROW_HALF_W),
            ]);
        }
    }

    let mut path = if edge.directed {
        PathBuilder::stroke(px(2.0))
    } else {
        PathBuilder::stroke(px(1.75)).dash_array(&[px(6.0), px(4.0)])
    };
    path.move_to(to_pt(shaft[0]));
    for &p in &shaft[1..] {
        path.line_to(to_pt(p));
    }
    if let Ok(built) = path.build() {
        window.paint_path(built, color);
    }
    if let Some([tip, left, right]) = arrow {
        let mut tri = PathBuilder::fill();
        tri.move_to(to_pt(tip));
        tri.line_to(to_pt(left));
        tri.line_to(to_pt(right));
        tri.close();
        if let Ok(built) = tri.build() {
            window.paint_path(built, color);
        }
    }
}

fn member_relations<'a>(
    connections: &[Connection<'a>],
    requests_only: bool,
    agent: impl Fn(&str) -> &'a Chat,
) -> HashMap<&'a str, Vec<String>> {
    let mut lines: HashMap<_, Vec<_>> = HashMap::new();
    for c in connections {
        let (from, to) = if !c.directed {
            ("Peer", "Peer")
        } else if requests_only {
            ("Requested", "Asked by")
        } else {
            ("Created", "Created by")
        };
        lines
            .entry(c.source)
            .or_default()
            .push(format!("{from} {}", endpoint(c.target, agent(c.target))));
        lines
            .entry(c.target)
            .or_default()
            .push(format!("{to} {}", endpoint(c.source, agent(c.source))));
    }
    lines
}

impl Spark {
    pub(super) fn graph_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let d = self.graph_detail();
        let status = self.graph_status();
        let open_disabled = self.disconnected || !self.overview.summaries;
        let (requests_only, list_mode, choosing) = (
            self.graph.requests_only,
            self.graph.list,
            self.graph.choosing,
        );

        let mut due_counts: HashMap<&str, usize> = HashMap::new();
        for req in &d.requests {
            *due_counts.entry(req.assignee.as_str()).or_default() += 1;
        }
        let focus_label = d
            .focus
            .map(|id| description(id, self.agent(id), &self.projects))
            .unwrap_or_else(|| "Choose conversation".into());

        let header = self.graph_header(&d.members, !d.choices.is_empty(), &focus_label, status, cx);
        let mut body = v_flex().w_full().gap_3();

        if self.controls.open {
            body = body.child(self.graph_controls_panel(&d.members, cx));
        } else if choosing {
            body = body.child(self.render_graph_chooser(&d.choices, d.focus, cx));
        } else {
            if !list_mode && !d.members.is_empty() {
                let arrow_lbl = if requests_only {
                    "→ Requester to assignee"
                } else {
                    "→ Created"
                };
                body = body.child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .child(note(colors.accent, arrow_lbl))
                        .when(!requests_only, |row| {
                            row.child(note(colors.muted, "--- Peer"))
                        })
                        .child(note(colors.muted, "Click a conversation to open")),
                );
            }
            if requests_only
                && d.focus
                    .is_some_and(|f| !d.members.is_empty() && !d.members.contains(&f))
            {
                body = body.child(note(
                    colors.muted,
                    "Focused conversation has no open requests.",
                ));
            }

            if d.members.is_empty() {
                if status.is_none() {
                    let empty = if requests_only {
                        "No open requests in this group."
                    } else if d.choices.is_empty() {
                        "No conversations yet."
                    } else if d.focus.is_none() {
                        "This conversation is no longer available. Choose another conversation to inspect its group."
                    } else {
                        "No connected peers in this group yet."
                    };
                    body = body.child(
                        colors
                            .card()
                            .id("graph-empty")
                            .gap_2()
                            .child(note(colors.muted, empty))
                            .when(requests_only, |col| {
                                col.child(h_flex().child(self.show_all_btn(cx)))
                            }),
                    );
                } else if requests_only {
                    body = body.child(h_flex().child(self.show_all_btn(cx)));
                }
            } else if list_mode {
                body = body.child(self.render_graph_list(&d, &due_counts, open_disabled, cx));
            } else {
                let layout = compute_layout(&d.members, &d.connections);
                body = body.child(self.render_graph_diagram(
                    layout,
                    d.focus,
                    &due_counts,
                    open_disabled,
                    cx,
                ));
            }

            if !d.requests.is_empty() || (status.is_none() && !d.members.is_empty()) {
                body = body.child(self.render_graph_requests(
                    &d.requests,
                    status.is_some(),
                    open_disabled,
                    cx,
                ));
            }
            if !requests_only && !d.messages.is_empty() {
                body = body.child(self.render_graph_messages(&d.messages, open_disabled, cx));
            }
        }

        v_flex()
            .id("graph-panel")
            .bg(colors.workspace)
            .text_color(colors.fg)
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p_3()
            .gap_2p5()
            .child(header)
            .when_some(self.other_status(), |body, warning| {
                body.child(note(colors.warning, warning))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(body)
                    .overflow_y_scrollbar()
                    .id(if self.controls.confirming() {
                        "graph-interrupt-scroll"
                    } else if self.controls.open && self.controls.notice.is_some() {
                        "graph-results-scroll"
                    } else if self.controls.open {
                        "graph-controls-scroll"
                    } else if choosing {
                        "graph-chooser-scroll"
                    } else {
                        "graph-body-scroll"
                    }),
            )
            .into_any_element()
    }

    fn toggle_btn(
        &self,
        id: &'static str,
        label: &'static str,
        a11y: &'static str,
        active: bool,
        update: fn(&mut crate::graph::Graph),
        cx: &Context<Self>,
    ) -> Button {
        let btn = Button::new(id)
            .aria_selected(active)
            .xsmall()
            .max_w_full()
            .h_auto()
            .child(div().whitespace_normal().min_w_0().child(label))
            .accessibility_label(a11y);
        let btn = if active { btn.primary() } else { btn.ghost() };
        btn.on_click(cx.listener(move |v, _, w, cx| {
            v.picker_focus.focus(w, cx);
            v.controls.close();
            update(&mut v.graph);
            cx.notify();
        }))
    }

    fn show_all_btn(&self, cx: &Context<Self>) -> Button {
        self.toggle_btn(
            "graph-show-all",
            "Show full group",
            "Show full group",
            false,
            |g| g.requests_only = false,
            cx,
        )
    }

    fn graph_header(
        &self,
        members: &[&str],
        has_choices: bool,
        focus_label: &str,
        status: Option<&'static str>,

        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let (choosing, list_mode, req_only) = (
            self.graph.choosing,
            self.graph.list,
            self.graph.requests_only,
        );
        let controls_disabled =
            !self.controls.open && members.is_empty() && self.controls.results.is_empty();
        v_flex()
            .flex_shrink_0()
            .w_full()
            .gap_1p5()
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Agent graph"),
                            )
                            .when(!members.is_empty(), |row| {
                                row.child(note(
                                    colors.muted,
                                    plural(members.len(), "conversation", "conversations"),
                                ))
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("graph-refresh")
                                    .ghost()
                                    .xsmall()
                                    .label("Refresh")
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.picker_focus.focus(w, cx);
                                        v.refresh_graph(cx);
                                    })),
                            )
                            .child(
                                Button::new("graph-close")
                                    .ghost()
                                    .xsmall()
                                    .label("Close")
                                    .accessibility_label("Close agent graph")
                                    .on_click(cx.listener(|v, _, w, cx| v.close_graph(w, cx))),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("graph-focus-toggle")
                            .ghost()
                            .xsmall()
                            .max_w(px(260.))
                            .aria_expanded(choosing)
                            .accessibility_label(format!("Focus conversation: {focus_label}"))
                            .disabled(!has_choices)
                            .when(!has_choices, |b| b.text_color(colors.muted))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.picker_focus.focus(w, cx);
                                v.controls.close();
                                v.graph.choosing = !v.graph.choosing;
                                cx.notify();
                            }))
                            .child(div().min_w_0().truncate().child(format!(
                                "{} Focus: {focus_label}",
                                if choosing { "▾" } else { "▸" }
                            ))),
                    )
                    .child(self.toggle_btn(
                        "graph-mode-diagram",
                        "Graph",
                        "Show graph diagram",
                        !list_mode && !self.controls.open,
                        |g| g.list = false,
                        cx,
                    ))
                    .child(self.toggle_btn(
                        "graph-mode-list",
                        "List",
                        "Show conversation list",
                        list_mode && !self.controls.open,
                        |g| g.list = true,
                        cx,
                    ))
                    .child(self.toggle_btn(
                        "graph-requests-only",
                        if req_only {
                            "✓ Open requests only"
                        } else {
                            "Open requests only"
                        },
                        if req_only {
                            "Open requests only filter enabled"
                        } else {
                            "Filter to open requests only"
                        },
                        req_only,
                        |g| g.requests_only = !g.requests_only,
                        cx,
                    ))
                    .child(
                        Button::new("chat-controls")
                            .xsmall()
                            .label("Chat controls")
                            .aria_expanded(self.controls.open)
                            .when(self.controls.open, |b| b.primary())
                            .disabled(controls_disabled)
                            .when(controls_disabled, |b| b.text_color(colors.muted))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.picker_focus.focus(w, cx);
                                v.graph.choosing = false;
                                if v.controls.open {
                                    v.controls.close();
                                } else {
                                    v.controls.open = true;
                                    v.check_controls();
                                }
                                cx.notify();
                            })),
                    ),
            )
            .when_some(status, |col, msg| col.child(note(colors.warning, msg)))
            .into_any_element()
    }

    fn open_chat_btn(
        &self,
        btn_id: String,
        target_id: &str,
        label: String,
        a11y: String,
        disabled: bool,
        cx: &Context<Self>,
    ) -> Button {
        let (id, path) = (
            target_id.to_owned(),
            self.agent(target_id).project_path.clone(),
        );
        let disabled = disabled || self.agent(target_id).project_path.is_empty();
        Button::new(SharedString::from(btn_id))
            .ghost()
            .xsmall()
            .max_w_full()
            .h_auto()
            .child(div().whitespace_normal().min_w_0().child(label))
            .accessibility_label(a11y)
            .disabled(disabled)
            .when(disabled, |b| b.text_color(ui::colors(cx).muted))
            .on_click(cx.listener(move |v, _, w, cx| v.open_agent(id.clone(), path.clone(), w, cx)))
    }

    fn agent_row_body(
        &self,
        colors: &Colors,
        id: &str,
        is_focus: bool,
        relations: Option<String>,
        details: Option<(Option<(Hsla, String)>, String)>,
    ) -> gpui::Div {
        let chat = self.agent(id);
        let state = self.agent_state(id);
        let badge = if is_focus {
            format!("{state} · Focused")
        } else {
            state.to_owned()
        };
        let mut col = v_flex()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .whitespace_normal()
                            .child(chat_name(chat, id).to_owned()),
                    )
                    .child(note(state_color(colors, state), badge)),
            )
            .child(note(colors.muted, chat_meta(chat, id, &self.projects)))
            .when_some(relations, |c, rel| c.child(note(colors.accent, rel)));
        if let Some((summary, footer)) = details {
            col = col
                .when_some(summary, |c, (color, text)| c.child(note(color, text)))
                .when(!footer.is_empty(), |c| c.child(note(colors.muted, footer)));
        }
        col
    }

    fn render_graph_chooser(
        &self,
        choices: &[&str],
        focus: Option<&str>,

        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let mut col = v_flex()
            .gap_1p5()
            .child(section_heading("Focus conversation".into(), colors.muted));
        for &id in choices {
            let is_focus = focus == Some(id);
            let state = self.agent_state(id);
            let (chat_id, path) = (id.to_owned(), self.agent(id).project_path.clone());
            col = col.child(
                colors
                    .card_btn(format!("graph-choice:{id}"), is_focus)
                    .aria_selected(is_focus)
                    .p_2p5()
                    .accessibility_label(format!(
                        "Focus {} · {state}{}",
                        description(id, self.agent(id), &self.projects),
                        if is_focus { " (current)" } else { "" }
                    ))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.focus_agent(chat_id.clone(), path.clone(), w, cx);
                    }))
                    .child(self.agent_row_body(&colors, id, is_focus, None, None)),
            );
        }
        col.into_any_element()
    }

    fn render_graph_diagram(
        &self,
        layout: GraphLayout,
        focus: Option<&str>,
        due_counts: &HashMap<&str, usize>,
        open_disabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let (canvas_w, canvas_h, edges) = (layout.width, layout.height, layout.edges);
        let (directed, peer) = (colors.accent, colors.muted);
        let edge_layer = canvas(
            |_bounds, _window, _cx| (),
            move |bounds, (), window, _cx| {
                for edge in &edges {
                    paint_edge(
                        if edge.directed { directed } else { peer },
                        edge,
                        bounds.origin,
                        window,
                    );
                }
            },
        )
        .w(px(canvas_w))
        .h(px(canvas_h));

        let mut stage = div()
            .relative()
            .w(px(canvas_w))
            .h(px(canvas_h))
            .child(edge_layer);
        for node in &layout.nodes {
            let id = node.id.as_str();
            let chat = self.agent(id);
            let is_focus = focus == Some(id);
            let state = self.agent_state(id);
            let due = due_counts.get(id).copied().unwrap_or(0);
            let (summary, footer) = card_details(&colors, chat, due);
            let open_disabled = open_disabled || chat.project_path.is_empty();
            let (chat_id, path) = (node.id.clone(), chat.project_path.clone());
            let due_a11y = if due > 0 {
                format!(" · {} to handle", plural(due, "request", "requests"))
            } else {
                String::new()
            };

            let card = colors
                .card_btn(format!("graph-node:{id}"), is_focus)
                .w(px(node.w))
                .h(px(node.h))
                .p_2p5()
                .disabled(open_disabled)
                .when(open_disabled, |b| b.text_color(colors.muted))
                .accessibility_label(format!(
                    "Open {} · {state}{due_a11y}",
                    description(id, self.agent(id), &self.projects)
                ))
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.open_agent(chat_id.clone(), path.clone(), w, cx);
                }))
                .child(
                    v_flex()
                        .w_full()
                        .h_full()
                        .min_w_0()
                        .overflow_hidden()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .gap_1()
                                .child(line(state_color(&colors, state), state))
                                .when(is_focus, |r| {
                                    r.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(colors.accent)
                                            .child("Focused"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(chat_name(chat, id).to_owned()),
                        )
                        .child(line(colors.muted, chat_meta(chat, id, &self.projects)))
                        .when_some(summary, |col, (color, text)| col.child(line(color, text)))
                        .when(!footer.is_empty(), |col| {
                            col.child(line(colors.muted, footer))
                        }),
                );

            stage = stage.child(
                div()
                    .absolute()
                    .left(px(node.x))
                    .top(px(node.y))
                    .w(px(node.w))
                    .h(px(node.h))
                    .child(card),
            );
        }

        div()
            .w_full()
            .h(px(canvas_h.clamp(160.0, 340.0)))
            .rounded_xl()
            .bg(colors.workspace)
            .border_1()
            .border_color(colors.border)
            .child(stage)
            .overflow_scrollbar()
            .id("graph-diagram-scroll")
            .into_any_element()
    }

    fn render_graph_list(
        &self,
        d: &graph::Detail,
        due_counts: &HashMap<&str, usize>,
        open_disabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let mut col = v_flex().gap_2();
        let relations = member_relations(&d.connections, self.graph.requests_only, |id| {
            self.agent(id)
        });
        for &id in &d.members {
            let is_focus = d.focus == Some(id);
            let state = self.agent_state(id);
            let due = due_counts.get(id).copied().unwrap_or(0);
            let details = card_details(&colors, self.agent(id), due);
            let open_disabled = open_disabled || self.agent(id).project_path.is_empty();
            let rel = relations.get(id).map(|r| r.join(" · "));
            let (chat_id, path) = (id.to_owned(), self.agent(id).project_path.clone());
            col = col.child(
                colors
                    .card_btn(format!("graph-list:{id}"), is_focus)
                    .disabled(open_disabled)
                    .when(open_disabled, |b| b.text_color(colors.muted))
                    .accessibility_label(format!(
                        "Open {} · {state} · {due} requests to handle · {}",
                        description(id, self.agent(id), &self.projects),
                        rel.as_deref().unwrap_or("")
                    ))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.open_agent(chat_id.clone(), path.clone(), w, cx);
                    }))
                    .child(self.agent_row_body(&colors, id, is_focus, rel, Some(details))),
            );
        }
        col.into_any_element()
    }

    fn render_graph_requests(
        &self,
        requests: &[&Request],
        has_status: bool,
        open_disabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let color = if requests.is_empty() {
            colors.muted
        } else {
            colors.warning
        };
        let mut col = v_flex().gap_2().child(section_heading(
            format!("Open requests ({})", requests.len()),
            color,
        ));
        if requests.is_empty() {
            if !has_status {
                col = col.child(note(colors.muted, "No open requests in this group."));
            }
            return col.into_any_element();
        }
        for req in requests {
            let requester = endpoint(&req.requester, self.agent(&req.requester));
            let assignee = endpoint(&req.assignee, self.agent(&req.assignee));
            let ts = readable_utc(&req.updated_at);
            col = col.child(
                colors
                    .card()
                    .gap_1()
                    .id(SharedString::from(format!("graph-req:{}", req.id)))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .justify_between()
                            .gap_2()
                            .child(note(colors.accent, format!("{requester} → {assignee}")))
                            .when(!ts.is_empty(), |row| row.child(note(colors.muted, ts))),
                    )
                    .child(
                        div()
                            .text_sm()
                            .whitespace_normal()
                            .child(req.message.clone()),
                    )
                    .when_some(
                        req.update
                            .as_deref()
                            .map(str::trim)
                            .filter(|u| !u.is_empty()),
                        |c, update| c.child(note(colors.muted, format!("Update: {update}"))),
                    )
                    .child(h_flex().child(self.open_chat_btn(
                        format!("graph-req-open:{}", req.id),
                        &req.assignee,
                        format!("Open {assignee} →"),
                        format!(
                            "Open {} for request {} from {requester} · {} · {}",
                            description(&req.assignee, self.agent(&req.assignee), &self.projects),
                            req.id,
                            req.message,
                            req.update.as_deref().unwrap_or("")
                        ),
                        open_disabled,
                        cx,
                    ))),
            );
        }
        col.into_any_element()
    }

    fn render_graph_messages(
        &self,
        messages: &[&Message],
        open_disabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let mut col = v_flex().gap_2().child(section_heading(
            format!("Peer messages ({})", messages.len()),
            colors.muted,
        ));
        for (ix, msg) in messages.iter().enumerate() {
            let source = endpoint(&msg.source, self.agent(&msg.source));
            let target = endpoint(&msg.target, self.agent(&msg.target));
            let ts = readable_utc(&msg.last_at);
            let count = format!(
                "{} message{}",
                msg.count,
                if msg.count == 1 { "" } else { "s" }
            );
            let meta = if ts.is_empty() {
                count
            } else {
                format!("{count} · {ts}")
            };
            col = col.child(
                colors
                    .card()
                    .gap_1()
                    .id(SharedString::from(format!(
                        "graph-msg:{}:{}:{ix}",
                        msg.source, msg.target
                    )))
                    .p_2p5()
                    .child(
                        h_flex()
                            .flex_wrap()
                            .justify_between()
                            .gap_2()
                            .child(note(colors.accent, format!("{source} → {target}")))
                            .child(note(colors.muted, meta.clone())),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .child(self.open_chat_btn(
                                format!("graph-msg-src:{ix}"),
                                &msg.source,
                                format!("Open {source}"),
                                format!(
                                    "Open sender {} · {source} to {target} · {meta}",
                                    description(
                                        &msg.source,
                                        self.agent(&msg.source),
                                        &self.projects
                                    )
                                ),
                                open_disabled,
                                cx,
                            ))
                            .child(self.open_chat_btn(
                                format!("graph-msg-dst:{ix}"),
                                &msg.target,
                                format!("Open {target}"),
                                format!(
                                    "Open recipient {} · {source} to {target} · {meta}",
                                    description(
                                        &msg.target,
                                        self.agent(&msg.target),
                                        &self.projects
                                    )
                                ),
                                open_disabled,
                                cx,
                            )),
                    ),
            );
        }
        col.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn<'a>(source: &'a str, target: &'a str, directed: bool) -> Connection<'a> {
        Connection {
            source,
            target,
            directed,
        }
    }

    fn mk_chat(title: &str, handle: &str, path: &str) -> Chat {
        Chat {
            title: title.into(),
            handle: handle.into(),
            project_path: path.into(),
            ..Default::default()
        }
    }

    fn seg_hits_box(a: (f32, f32), b: (f32, f32), n: &NodeBox) -> bool {
        let (l, r, t, bt) = (n.x + 0.5, n.x + n.w - 0.5, n.y + 0.5, n.y + n.h - 0.5);
        if (a.0 - b.0).abs() < 0.5 {
            a.0 > l && a.0 < r && a.1.max(b.1) > t && a.1.min(b.1) < bt
        } else {
            (a.1 - b.1).abs() < 0.5 && a.1 > t && a.1 < bt && a.0.max(b.0) > l && a.0.min(b.0) < r
        }
    }

    fn assert_clean_layout(layout: &GraphLayout) {
        for (i, a) in layout.nodes.iter().enumerate() {
            for b in &layout.nodes[i + 1..] {
                assert!(
                    !(a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y)
                );
            }
        }
        for edge in &layout.edges {
            for &(x, y) in &edge.points {
                assert!(x >= 0.0 && x <= layout.width && y >= 0.0 && y <= layout.height);
            }
            for pair in edge.points.windows(2) {
                for node in &layout.nodes {
                    if node.id != edge.source && node.id != edge.target {
                        assert!(
                            !seg_hits_box(pair[0], pair[1], node),
                            "edge crossed {}",
                            node.id
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn layout_orders_creator_hierarchy_and_avoids_node_overlap() {
        let members = ["lead", "child-a", "child-b", "leaf"];
        let conns = [
            conn("lead", "child-a", true),
            conn("lead", "child-b", true),
            conn("child-a", "leaf", true),
            conn("lead", "leaf", false),
        ];
        let layout = compute_layout(&members, &conns);
        let by_id: HashMap<&str, &NodeBox> =
            layout.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        assert!(by_id["child-a"].y > by_id["lead"].y && by_id["child-b"].y > by_id["lead"].y);
        assert!(by_id["leaf"].y > by_id["child-a"].y);
        assert_clean_layout(&layout);
    }

    #[test]
    fn multiple_edges_into_same_node_use_distinct_non_crossing_ports() {
        let members = ["survey", "working", "plan", "child"];
        let conns = [
            conn("survey", "working", false),
            conn("working", "child", false),
            conn("plan", "child", true),
        ];
        let layout = compute_layout(&members, &conns);
        let peer_edge = layout
            .edges
            .iter()
            .find(|e| e.source == "working" && e.target == "child")
            .unwrap();
        let creator_edge = layout
            .edges
            .iter()
            .find(|e| e.source == "plan" && e.target == "child")
            .unwrap();
        let peer_end_x = peer_edge.points.last().unwrap().0;
        let creator_end_x = creator_edge.points.last().unwrap().0;
        assert!(
            creator_end_x - peer_end_x >= PORT_STEP - 1.0,
            "expected separated ports, got peer={peer_end_x} creator={creator_end_x}"
        );
        assert_clean_layout(&layout);
    }

    #[test]
    fn reciprocal_directed_edges_are_visibly_separated_and_opposite() {
        let conns = [
            conn("curator", "artist", true),
            conn("artist", "curator", true),
        ];
        let layout = compute_layout(&["curator", "artist"], &conns);
        let (fwd, rev) = (&layout.edges[0], &layout.edges[1]);
        assert!(fwd.directed && rev.directed);
        assert!((fwd.points[0].1 - rev.points[0].1).abs() >= PORT_STEP - 1.0);
        assert!(fwd.points.last().unwrap().0 > fwd.points[0].0);
        assert!(rev.points.last().unwrap().0 < rev.points[0].0);
        assert_clean_layout(&layout);
    }

    #[test]
    fn cycles_multi_layer_reciprocal_and_large_groups_are_deterministic() {
        let members = ["a", "b", "c", "d", "e", "f", "g"];
        let conns = [
            conn("a", "b", true),
            conn("b", "c", true),
            conn("c", "a", true),
            conn("a", "c", true),
            conn("a", "d", false),
            conn("a", "g", true),
        ];
        let first = compute_layout(&members, &conns);
        assert_eq!(first, compute_layout(&members, &conns));
        assert_eq!(first.nodes.len(), 7);
        assert_clean_layout(&first);
    }

    #[test]
    fn duplicate_titles_and_member_relations_disambiguate_same_named_chats() {
        let projects = vec![
            Project {
                project_path: "/tmp/atlas-east".into(),
                display_name: "Trail Atlas".into(),
                ..Default::default()
            },
            Project {
                project_path: "/tmp/atlas-west".into(),
                display_name: "Trail Atlas".into(),
                ..Default::default()
            },
        ];
        let chats = HashMap::from([
            (
                "c1".into(),
                mk_chat("Trail review", "quiet-pine", "/tmp/atlas-east"),
            ),
            (
                "c2".into(),
                mk_chat("Trail review", "bright-fern", "/tmp/atlas-west"),
            ),
            (
                "c3".into(),
                mk_chat("Unique chat", "harbor-lens", "/tmp/atlas-east"),
            ),
        ]);
        assert_eq!(endpoint("c1", &chats["c1"]), "@quiet-pine");
        assert_eq!(endpoint("c2", &chats["c2"]), "@bright-fern");
        assert_eq!(
            chat_full("c1", &chats, &projects),
            "Trail review · @quiet-pine · Trail Atlas (/tmp/atlas-east)"
        );
        let conns = [
            conn("c1", "c2", true),
            conn("c2", "c1", true),
            conn("c1", "c3", false),
        ];
        let lines = member_relations(&conns, true, |id| &chats[id]);
        assert_eq!(
            lines["c1"],
            [
                "Requested @bright-fern",
                "Asked by @bright-fern",
                "Peer @harbor-lens"
            ]
        );
    }
}
