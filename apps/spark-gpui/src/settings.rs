use super::*;
use gpui::{AnyElement, KeyBinding, Role};
use gpui_component::{h_flex, v_flex};
use spark_common::settings::Appearance;

gpui::actions!(spark, [OpenSettings]);

pub(super) fn bind_keys(cx: &mut App) {
    let shortcut = if cx.platform_info().is_mac() {
        "cmd-,"
    } else {
        "ctrl-,"
    };
    cx.bind_keys([KeyBinding::new(shortcut, OpenSettings, None)]);
}

impl Spark {
    pub(super) fn open_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.leave_overlays(cx);
        self.overlay = Some(Overlay::Settings);
        self.return_from_panel(w, cx);
    }

    // Model pickers and Machines can also be opened outside Settings.
    pub(super) fn enter_settings_panel(&mut self, cx: &mut Context<Self>) {
        let from_settings = self.overlay == Some(Overlay::Settings);
        self.leave_overlays(cx);
        if from_settings {
            self.overlay = Some(Overlay::Settings);
        }
    }

    pub(super) fn close_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.return_from_panel(w, cx);
    }

    pub(super) fn settings_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let section = |id: &'static str, title: String, description: &'static str| {
            colors.card().flex_shrink_0().child(
                v_flex()
                    .id(id)
                    .role(Role::Group)
                    .aria_label(format!("{title} · {description}"))
                    .tab_index(0)
                    .focus_visible(|s| s.border_color(colors.accent))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(ui::colored_note(colors.muted, description))
                    .map(ui::group),
            )
        };
        let models = section(
            "settings-models",
            "Models & accounts".into(),
            "Agent harnesses & sign-in for this workspace. The utility model names new chats.",
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("settings-harnesses")
                        .small()
                        .label("Models & accounts")
                        .on_click(cx.listener(|v, _, w, cx| v.open_harnesses(w, cx))),
                )
                .child(self.auth_button(cx)),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(self.model_button(PickerScope::Workspace, cx).max_w_full())
                .child(self.model_button(PickerScope::Utility, cx).max_w_full()),
        );

        let home = self.preference_home();
        let detached = self.api.remote.is_some() && home.is_none();
        let mut app = section(
            "settings-app",
            "This app".into(),
            if detached {
                "Return to the home workspace to change appearance, thinking and layout for this app."
            } else {
                "Appearance, thinking and layout apply only to this client."
            },
        );
        if !detached {
            let owner = home.as_ref().map_or(self, |h| h.read(cx));
            let disabled = !owner.can_save_preferences();
            let prefs = &owner.preferences;
            let mut row = h_flex()
                .flex_shrink_0()
                .flex_wrap()
                .gap_1p5()
                .child(ui::colored_heading("Appearance", colors.muted));
            for (label, choice) in [
                ("Light", Appearance::Light),
                ("Dark", Appearance::Dark),
                ("System", Appearance::System),
            ] {
                let selected = prefs.appearance() == &choice;
                let state = if selected { ", selected" } else { "" };
                row = row.child(
                    colors
                        .action_button(
                            format!("appearance-{label}"),
                            if selected {
                                format!("✓ {label}")
                            } else {
                                label.to_owned()
                            },
                            format!("Appearance, {label}{state}"),
                            selected,
                            disabled,
                            cx.listener(move |v, _, _, cx| {
                                v.edit_app_preferences(cx, |owner, cx| {
                                    owner.choose_appearance(choice.clone(), cx)
                                })
                            }),
                        )
                        .aria_selected(selected),
                );
            }
            let show = prefs.show;
            app = app.child(h_flex().child(colors.choice_button(
                "settings-thinking".into(),
                if show {
                    "✓ Show thinking"
                } else {
                    "Show thinking"
                },
                "Show thinking",
                show,
                disabled,
                cx.listener(move |v, _, _, cx| v.toggle_thinking(!show, cx)),
            )));
            let epoch = prefs.epoch;
            app = app.child(row.child(colors.workspace_button(
                "reset-layout".into(),
                "Reset layout",
                "Reset layout",
                disabled || prefs.ratio.is_none(),
                cx.listener(move |v, _, _, cx| {
                    v.edit_app_preferences(cx, |owner, cx| owner.save_layout(epoch, None, cx));
                    v.sidebar.collapsed = false;
                }),
            )));
            if home.is_some()
                && let Some(notice) = prefs.notice
            {
                app = app.child(ui::colored_note(colors.muted, notice));
            }
        }
        let server = section(
            "settings-server",
            format!("Server · {}", self.machine_name()),
            "Advanced · Server restart required for changes to runtime paths, host or port.",
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(self.server_button(server_settings::Section::Runtime, cx))
                .child(self.server_button(server_settings::Section::Connections, cx)),
        );
        let machines = section(
            "settings-machines",
            "Machines".into(),
            "Manage sharing, paired machines and desktop updates.",
        )
        .child(
            h_flex().child(
                colors
                    .panel_button("settings-open-machines", self.disconnected)
                    .small()
                    .label("Machines")
                    .on_click(cx.listener(|v, _, w, cx| v.open_machines(w, cx))),
            ),
        );
        v_flex()
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .items_center()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .max_w(px(760.))
                    .justify_between()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Settings"),
                    )
                    .child(
                        Button::new("settings-done")
                            .small()
                            .label("Done")
                            .on_click(cx.listener(|v, _, w, cx| v.close_settings(w, cx))),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(760.))
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .child(models)
                    .child(app)
                    .child(server)
                    .child(machines)
                    .overflow_y_scrollbar()
                    .id("settings-sections"),
            )
            .into_any_element()
    }
}
