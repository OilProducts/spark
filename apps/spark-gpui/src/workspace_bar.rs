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

pub(super) fn height(w: &Window) -> gpui::Pixels {
    px(if w.viewport_size().width < px(600.) {
        80.
    } else {
        44.
    })
}

impl Spark {
    fn open_chats(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let chat = self.active.clone().or_else(|| self.first_chat_in(None));
        let reveal = self.chat_visible() || chat.is_none();
        if chat.is_none() {
            self.open_overview(w, cx);
        } else {
            self.leave_overlays(cx);
        }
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

    pub(super) fn workspace_bar(&self, w: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let narrow = narrow_window(w);
        let phone = w.viewport_size().width < px(600.);
        let c = ui::colors(cx);
        let problems = self.trigger_problem_count();
        let pending = self.inbox.active_items(&self.reads).count() + problems;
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
        let inbox = self.inbox.label(self.disconnected, pending);
        let button = |id: &'static str, selected| {
            Button::new(id)
                .debug_selector(move || id.into())
                .small()
                .ghost()
                .flex_shrink_0()
                .h(px(30.))
                .px(px(if narrow { 6. } else { 10. }))
                .selected(selected)
                .aria_selected(selected)
                .when(selected, |b| b.bg(c.selected).text_color(c.fg))
        };
        let dot = |color: Hsla| div().size(px(6.)).rounded_full().bg(color);
        let overview = button("overview", self.overview_visible())
            .label("Overview")
            .when(pending > 0, |b| {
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
            .when(problems > 0, |b| {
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
            .on_click(cx.listener(|v, _, w, cx| {
                if v.panel_is(Panel::Inbox) {
                    v.close_inbox(w, cx);
                } else {
                    v.open_inbox(w, cx);
                }
            }));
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

        let bar = h_flex()
            .id("workspace-bar")
            .when(self.inbox.open || self.usage.is_some(), |bar| {
                let open = self.foreground_panel();
                bar.on_click(cx.listener(move |v, _, w, cx| {
                    if v.foreground_panel() == open {
                        v.clear_popovers();
                        v.return_from_panel(w, cx);
                    }
                }))
            })
            .role(Role::Navigation)
            .aria_label("Workspace")
            .w_full()
            .h(height(w))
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
            });
        let left = h_flex()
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
            .children(self.machine_switcher(cx));
        let right = h_flex()
            .flex_1()
            .min_w_0()
            .justify_end()
            .child(self.usage_button(button("usage", self.usage.is_some()), narrow, cx))
            .child(inbox)
            .child(settings);
        let destinations = [overview, chats, board, triggers];
        if phone {
            bar.flex_col()
                .justify_center()
                .child(h_flex().w_full().child(left).child(right))
                .child(
                    h_flex()
                        // Remount the browser controls in reading order when the row moves.
                        .id("phone-destinations")
                        .w_full()
                        .justify_between()
                        .children(destinations),
                )
        } else {
            bar.child(left).children(destinations).child(right)
        }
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
            let link = serde_json::from_value(json!({
                "environment_id":"west","label":"Studio with a very long machine name",
                "origin":"https://example.test","created_at":"2026-01-31T09:05:12Z",
                "link_revision":"one"
            }))
            .unwrap();
            let api = Api::offline().workspace(&link, "db".into()).unwrap();
            let app = cx.new(|cx| Spark::new(api, w, cx));
            app.update(cx, |v, _| v.live = None);
            w.replace_root(cx, |w, cx| Root::new(app.clone(), w, cx));
            app
        });
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();
        click(cx, "board");
        app.update_in(cx, |v, w, cx| {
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
            let paths = json!({"runs_dir":null,"ui_dir":null,"project_roots":[]});
            v.apply_server_settings(
                Some(&json!({"runtime":{
                    "scope":"workspace","revision":"1","validation_errors":[],
                    "stored":paths,"effective":paths,"active_startup":paths,
                    "sources":{"ui_dir":"stored","project_roots":"stored"}
                }})),
                w,
                cx,
            );
            v.overlay = Some(Overlay::ServerSettings(server_settings::Section::Runtime));
            v.picker_focus.focus(w, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("tab tab"); // Done, then UI directory
        cx.simulate_input("/draft");
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        for label in [
            "Overview, ",
            "Chats, activity",
            "Inbox · 121",
            "Triggers, problems",
            "Settings · Unsaved",
        ] {
            assert!(tree.contains(label), "{label}");
        }
        let mut overlaps = Vec::new();
        for (width, height) in [(600., 44.), (390., 80.), (360., 80.)] {
            cx.simulate_resize(size(px(width), px(780.)));
            cx.run_until_parked();
            let mut controls = Vec::new();
            for id in [
                "toggle-sidebar",
                "machine-switcher",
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
                    !bounds.is_empty()
                        && bounds.left() >= px(0.)
                        && bounds.right() <= px(width)
                        && bounds.top() >= px(0.)
                        && bounds.bottom() <= px(height),
                    "{width}: {id} {bounds:?}"
                );
                for (other, rect) in &controls {
                    if bounds.intersects(rect) {
                        overlaps.push((width, *other, id));
                    }
                }
                controls.push((id, bounds));
            }
        }
        assert!(overlaps.is_empty(), "{overlaps:?}");
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();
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
            app.read_with(cx, |v, _| assert_eq!(v.foreground_panel(), panel));
            let tree: Value =
                serde_json::from_str(&cx.update(|w, _| w.debug_a11y_tree_json().unwrap())).unwrap();
            let labels = tree.to_string();
            assert_eq!(
                labels.contains("Add project"),
                !matches!(panel, Panel::Board | Panel::Triggers)
            );
            assert_eq!(
                labels.contains("Change board project"),
                panel == Panel::Board
            );
            assert_eq!(
                labels.contains("Refresh triggers"),
                panel == Panel::Triggers
            );
            assert!(
                !labels.contains("New trigger"),
                "linked workspaces are read-only"
            );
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
        app.update_in(cx, |v, _, cx| {
            v.preferences.ratio = Some(0.3125);
            cx.notify();
        });
        click(cx, "triggers");
        assert_eq!(width(cx), px(320.));
        click(cx, "chats");
        app.read_with(cx, |v, _| assert!(v.overview_visible()));
        assert_eq!(width(cx), px(320.));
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
