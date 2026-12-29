//! First sign-in panel for installed Codex and Claude Code providers.
//! Keeps sign-in state and masked code entry separate from the composer,
//! never echoes login URLs, and never triggers login when viewing status.

use crate::auth::{Action, Provider, valid_code};
use gpui::{AnyElement, ClipboardItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};

use super::*;

impl Spark {
    pub(super) fn connect_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = ui::colors(cx);
        let auth = self.auth.as_mut().unwrap();
        let provider = auth.provider;
        let busy = auth.busy;
        let disabled = busy || self.disconnected;
        let status = auth.connection.as_ref().map(|c| c.status.as_str());
        let pending = status == Some("pending");
        let connected = status == Some("connected");
        let has_login_url = auth.pending().is_some_and(|c| c.login_url.is_some());
        if provider == Provider::Claude && has_login_url && auth.code.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Paste sign-in code")
                    .masked(true)
            });
            cx.subscribe(&input, |view, _, event, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => submit_claude_code(view, cx),
                _ => {}
            })
            .detach();
            auth.code = Some(input);
        }

        let mut body = v_flex()
            .gap_2p5()
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .mr_1()
                                    .child("Sign in"),
                            )
                            .children([Provider::Codex, Provider::Claude].into_iter().map(|tab| {
                                let id = match tab {
                                    Provider::Codex => "auth-tab-codex",
                                    Provider::Claude => "auth-tab-claude",
                                };
                                Button::new(id)
                                    .small()
                                    .label(tab.label())
                                    .aria_selected(tab == provider)
                                    .when(tab == provider, |b| b.primary())
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.open_auth(tab, window, cx);
                                    }))
                            })),
                    )
                    .child(
                        Button::new("auth-close")
                            .ghost()
                            .xsmall()
                            .label("Close")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_auth(window, cx);
                            })),
                    ),
            )
            .child(
                ui::status(
                    "auth-status",
                    status_text(provider, status, has_login_url, auth.error.is_some()),
                )
                .text_sm()
                .whitespace_normal(),
            );

        if let Some(code) = auth.pending().and_then(|c| c.user_code.clone()) {
            body = body.child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::status("auth-device-code", format!("Device code: {code}"))
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        c.panel_button("auth-copy-code", false)
                            .small()
                            .label("Copy code")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                            }),
                    ),
            );
        }

        if has_login_url {
            body = body.child(
                h_flex().child(
                    c.panel_button("auth-open-url", disabled)
                        .primary()
                        .small()
                        .label("Open sign-in page")
                        .on_click(cx.listener(|view, _, _, cx| view.open_login_url(cx))),
                ),
            );
        }

        if let Some(input) = &auth.code {
            body = body.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div().flex_grow_1().flex_basis(px(160.)).min_w_0().child(
                            Input::new(input)
                                .aria_label("Claude sign-in code")
                                .readonly(disabled),
                        ),
                    )
                    .child(
                        c.panel_button(
                            "auth-submit-code",
                            disabled || !valid_code(&input.read(cx).value()),
                        )
                        .primary()
                        .small()
                        .label("Submit code")
                        .on_click(cx.listener(|view, _, _, cx| submit_claude_code(view, cx))),
                    ),
            );
        }

        let mut actions = h_flex().flex_wrap().gap_2();
        if pending {
            actions = actions.child(
                c.panel_button("auth-cancel", disabled)
                    .small()
                    .label("Cancel sign-in")
                    .on_click(cx.listener(|view, _, _, cx| view.auth_action(Action::Cancel, cx))),
            );
        } else {
            let start_label = match (provider, connected) {
                (Provider::Codex, true) => "Reconnect Codex",
                (Provider::Codex, false) => "Connect Codex",
                (Provider::Claude, true) => "Sign in again",
                (Provider::Claude, false) => "Sign in to Claude",
            };
            actions = actions.child(
                c.panel_button("auth-browser", disabled)
                    .small()
                    .when(!connected, |b| b.primary())
                    .label(start_label)
                    .on_click(cx.listener(|view, _, _, cx| view.auth_action(Action::Browser, cx))),
            );
            if provider == Provider::Codex {
                actions = actions.child(
                    c.panel_button("auth-device", disabled)
                        .small()
                        .label("Use a device code")
                        .on_click(
                            cx.listener(|view, _, _, cx| view.auth_action(Action::Device, cx)),
                        ),
                );
            }
        }
        actions = actions.child(
            c.panel_button("auth-check", disabled)
                .ghost()
                .small()
                .label(if auth.error.is_some() {
                    "Check again"
                } else {
                    "Check connection"
                })
                .on_click(cx.listener(|view, _, _, cx| view.auth_action(Action::Status, cx))),
        );
        body = body.child(actions);

        if !pending {
            body = body.child(
                div()
                    .text_xs()
                    .whitespace_normal()
                    .text_color(c.muted)
                    .child(match provider {
                        Provider::Codex => {
                            "For Spark running in Docker or on another computer, use a device code."
                        }
                        Provider::Claude => "Starting sign-in may open your browser automatically.",
                    }),
            );
        }

        if let Some(error) = auth.error {
            body = body.child(
                ui::status("auth-error", error)
                    .text_xs()
                    .whitespace_normal()
                    .text_color(c.error),
            );
        }

        v_flex()
            .id("connect-panel")
            .track_focus(&self.picker_focus)
            .min_h_0()
            .mt_4()
            .mx_4()
            .mb_3()
            .rounded_xl()
            .bg(c.composer)
            .border_1()
            .border_color(c.border)
            .child(body.h_auto().p_4().overflow_y_scrollbar())
            .into_any_element()
    }
}

fn submit_claude_code(view: &mut Spark, cx: &mut Context<Spark>) {
    let Some(code) = view
        .auth
        .as_ref()
        .and_then(|a| a.code.as_ref())
        .map(|input| input.read(cx).value().to_string())
    else {
        return;
    };
    view.auth_action(Action::Code(code), cx);
}

fn status_text(
    provider: Provider,
    status: Option<&str>,
    has_login_url: bool,
    has_error: bool,
) -> &'static str {
    match (provider, status) {
        (_, None) if has_error => "Connection status unavailable.",
        (_, None) => "Checking connection…",
        (Provider::Codex, Some("connected")) => "Codex is connected.",
        (Provider::Claude, Some("connected")) => "Claude Code is signed in.",
        (_, Some("pending")) if !has_login_url => {
            "Sign-in is pending. Cancel sign-in or check again."
        }
        (Provider::Codex, Some("pending")) => "Waiting for Codex sign-in…",
        (Provider::Claude, Some("pending")) => {
            "Waiting for Claude sign-in… Open the sign-in page, then paste the returned code."
        }
        (Provider::Codex, _) => "Codex needs sign-in.",
        (Provider::Claude, _) => "Claude Code needs sign-in.",
    }
}
