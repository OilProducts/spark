use super::*;
use gpui::{Hsla, Role};
use gpui_component::h_flex;

pub(super) fn icon(path: &str) -> impl IntoElement + use<> {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="{path}" stroke="black" fill="none" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round"/></svg>"#
    );
    gpui_component::Icon::default()
        .data(svg.as_bytes())
        .with_size(px(17.))
        .flex_shrink_0()
}

pub(super) fn teal(cx: &App) -> Hsla {
    if Theme::global(cx).is_dark() {
        rgb(0x76dacb).into()
    } else {
        gpui_component::teal_800()
    }
}

impl Spark {
    fn open_chats(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let chat = self.active.clone().or_else(|| self.first_chat_in(None));
        let reveal = self.chat_visible() || chat.is_none();
        self.leave_overlays(cx);
        if reveal && !narrow_window(w) {
            self.sidebar.collapsed = false;
        }
        if let Some(id) = chat {
            self.select(id, w, cx);
            self.return_from_panel(w, cx);
        } else if narrow_window(w) {
            self.toggle_sidebar(w, cx);
        } else {
            self.return_from_panel(w, cx);
        }
    }

    pub(super) fn workspace_bar(
        &self,
        narrow: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = ui::colors(cx);
        let problems = !self.triggers.invalid.is_empty()
            || self.triggers.items.iter().any(|t| t.problem.is_some());
        let pending = self.inbox.active_items(&self.reads).count();
        let activity = self
            .chats
            .iter()
            .any(|(id, chat)| self.chat_status(id, chat) != read_state::Status::Read);
        let unsaved = self
            .overview
            .server_editors
            .values()
            .any(|editor| editor.dirty(cx));
        let settings = if unsaved {
            "Settings · Unsaved"
        } else {
            "Settings"
        };
        let inbox = self.inbox.label(self.disconnected, &self.reads);
        let button = |id: &'static str, selected| {
            Button::new(id)
                .debug_selector(move || id.into())
                .small()
                .ghost()
                .flex_shrink_0()
                .h(px(30.))
                .px(px(if narrow { 6. } else { 10. }))
                .aria_selected(selected)
                .when(selected, |b| b.bg(c.selected).text_color(c.fg))
        };
        let dot = |color: Hsla| div().size(px(6.)).rounded_full().bg(color);
        let overview = button("overview", self.overview_visible())
            .label("Overview")
            .when(pending > 0 || problems, |b| {
                b.child(dot(c.warning)).accessibility_label(
                    if self.overview.unread(&self.inbox, &self.reads) {
                        "Overview, new attention"
                    } else {
                        "Overview, needs you"
                    },
                )
            })
            .on_click(cx.listener(|v, _, w, cx| v.open_overview(w, cx)));
        let chats = button("chats", self.chat_visible())
            .label("Chats")
            .when(activity, |b| {
                b.child(dot(c.accent))
                    .accessibility_label("Chats, activity")
            })
            .on_click(cx.listener(|v, _, w, cx| v.open_chats(w, cx)));
        let board = button(
            "board",
            self.panel_is(Panel::Board) && !self.projects.is_empty(),
        )
        .label("Board")
        .accessibility_label("Project Board")
        .disabled(self.projects.is_empty())
        .on_click(cx.listener(|v, _, w, cx| v.open_board(w, cx)));
        let triggers = button("triggers", self.panel_is(Panel::Triggers))
            .label("Triggers")
            .when(problems, |b| {
                b.child(dot(c.error))
                    .accessibility_label("Triggers, problems")
            })
            .on_click(cx.listener(|v, _, w, cx| v.open_triggers(None, w, cx)));
        let inbox = button("inbox", self.panel_is(Panel::Inbox))
            .tooltip(inbox.clone())
            .accessibility_label(inbox)
            .child(icon("M3 15l4-10h10l4 10v5H3z M3 14h6l1 2h4l1-2h6"))
            .when(pending > 0, |b| {
                b.child(
                    div()
                        .rounded_full()
                        .px_1()
                        .text_xs()
                        .bg(c.warning)
                        .text_color(c.on_accent)
                        .child(if pending > 99 {
                            "99+".into()
                        } else {
                            pending.to_string()
                        }),
                )
            })
            .on_click(cx.listener(|v, _, w, cx| v.open_inbox(w, cx)));
        let settings_active = matches!(
            self.overlay,
            Some(Overlay::Settings | Overlay::ServerSettings(_))
        );
        let settings = button("settings", settings_active)
            .tooltip(settings)
            .accessibility_label(settings)
            .child(icon("M9 5l1-3h4l1 3 2 1 3-.5 2 3.5-2 2v2l2 2-2 3.5-3-.5-2 1-1 3h-4l-1-3-2-1-3 .5L2 15l2-2v-2L2 9l2-3.5 3 .5z M15 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0"))
            .when(unsaved, |b| b.child(dot(c.warning)))
            .on_click(cx.listener(|v, _, w, cx| v.open_settings(w, cx)));

        h_flex()
            .id("workspace-bar")
            .role(Role::Navigation)
            .aria_label("Workspace")
            .w_full()
            .h(px(44.))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .bg(if Theme::global(cx).is_dark() {
                rgb(0x111217).into()
            } else {
                Theme::global(cx).sidebar
            })
            .border_b_1()
            .border_color(c.divider)
            .when(self.api.remote.is_some(), |bar| {
                bar.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h(px(2.))
                        .bg(teal(cx)),
                )
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .map(|row| {
                        if narrow || self.sidebar.collapsed {
                            row.child(self.sidebar_toggle(narrow, cx))
                        } else {
                            row.child(gpui::img(self.icon.clone()).size_6())
                        }
                    })
                    .children(self.machine_switcher(cx)),
            )
            .child(overview)
            .child(chats)
            .child(board)
            .child(triggers)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .child(self.usage_button(button("usage", self.showing_limits()), narrow, cx))
                    .child(inbox)
                    .child(settings),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::VisualTestContext;

    fn click(cx: &mut VisualTestContext, id: &'static str) {
        let pos = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("{id}"))
            .center();
        cx.simulate_click(pos, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn workspace_bar_navigates_and_tracks_attention(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let cx = cx.add_empty_window();
        let app = cx.update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, _| v.live = None);
            w.replace_root(cx, |w, cx| Root::new(app.clone(), w, cx));
            app
        });
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();
        click(cx, "board");
        app.update(cx, |v, cx| {
            assert!(v.overview_visible());
            v.projects.push(Project {
                project_path: "/Atlas".into(),
                is_default: true,
                folder_exists: true,
                ..Default::default()
            });
            v.chats.insert(
                "a".into(),
                Chat {
                    project_path: "/Atlas".into(),
                    running: true,
                    ..Default::default()
                },
            );
            v.active = Some("a".into());
            let item = serde_json::from_value(json!({
                "kind":"user_request", "id":"q", "question":"Ready?",
                "project_path":"/Atlas", "updated_at":"now"
            }))
            .unwrap();
            v.inbox.items = Some(vec![item; 120]);
            v.triggers
                .invalid
                .push(serde_json::from_value(json!({"project_path":"/Atlas"})).unwrap());
            cx.notify();
        });
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        for label in [
            "Overview, ",
            "Chats, activity",
            "Inbox · 120",
            "Triggers, problems",
        ] {
            assert!(tree.contains(label), "{label}");
        }
        for (id, panel) in [
            ("triggers", Panel::Triggers),
            ("board", Panel::Board),
            ("settings", Panel::Settings),
            ("chats", Panel::Chat),
            ("inbox", Panel::Inbox),
            ("usage", Panel::Usage),
            ("usage", Panel::Chat),
            ("overview", Panel::Overview),
        ] {
            click(cx, id);
            app.read_with(cx, |v, _| assert_eq!(v.visible_panel(), panel));
            let tree: Value =
                serde_json::from_str(&cx.update(|w, _| w.debug_a11y_tree_json().unwrap())).unwrap();
            let selected: Vec<_> = tree["nodes"]
                .as_object()
                .unwrap()
                .values()
                .map(|n| &n["aria"])
                .filter(|a| a["selected"] == true)
                .filter_map(|a| a["label"].as_str())
                .collect();
            let expected = match panel {
                Panel::Chat => "Chats",
                Panel::Board => "Project Board",
                _ => &format!("{panel:?}"),
            };
            assert!(
                selected.iter().any(|label| label.starts_with(expected)),
                "{expected}: {selected:?}"
            );
        }
    }

    #[gpui::test]
    fn sidebar_moves_between_bar_and_drawer(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (app, cx) = cx.add_window_view(|w, cx| {
            let mut v = Spark::new(Api::offline(), w, cx);
            v.live = None;
            v.picker_focus.focus(w, cx);
            v
        });
        cx.simulate_resize(size(px(1024.), px(700.)));
        cx.run_until_parked();
        let width =
            |cx: &VisualTestContext| app.read_with(cx, |v, cx| v.transcript.read(cx).sidebar_width);
        assert_eq!(width(cx), px(264.));
        cx.simulate_keystrokes("ctrl-alt-b");
        assert_eq!(width(cx), px(0.));
        assert!(cx.debug_bounds("toggle-sidebar").unwrap().bottom() <= px(44.));
        click(cx, "toggle-sidebar");
        assert_eq!(width(cx), px(264.));
        for (w, h) in [(720., 700.), (650., 420.)] {
            cx.simulate_resize(size(px(w), px(h)));
            cx.run_until_parked();
            assert_eq!(width(cx), px(0.));
            let mut right = px(0.);
            for id in [
                "toggle-sidebar",
                "overview",
                "chats",
                "board",
                "triggers",
                "usage",
                "inbox",
                "settings",
            ] {
                let bounds = cx.debug_bounds(id).unwrap();
                assert!(
                    bounds.left() >= right && bounds.bottom() <= px(44.) && bounds.right() <= px(w),
                    "{id}: {bounds:?}"
                );
                right = bounds.right();
            }
            click(cx, "toggle-sidebar");
            app.read_with(cx, |v, _| assert!(v.sidebar.open));
            cx.simulate_keystrokes("escape");
            app.read_with(cx, |v, _| assert!(!v.sidebar.open));
        }
    }
}
