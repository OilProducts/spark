//! Sharing belongs to the local server. Keep a created invite only on this page.
use super::*;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Deserialize)]
struct Status {
    enabled: bool,
    active: bool,
    port: Option<u16>,
    display_name: String,
    cert_sha256: String,
}

pub(super) struct Sharing {
    server: String,
    label: Entity<InputState>,
    read: Option<Task<()>>,
    status: Option<Rc<Status>>,
    pub(super) issued: Option<Issued>,
}

pub(super) struct Issued {
    raw: String,
    code: bool,
    copied: bool,
    expires: String,
    deadline: i64,
    revealed: Option<Entity<InputState>>,
    expiry: Option<Task<()>>,
}

fn now() -> i64 {
    #[cfg(target_family = "wasm")]
    {
        (js_sys::Date::now() / 1000.) as i64
    }
    #[cfg(not(target_family = "wasm"))]
    {
        OffsetDateTime::now_utc().unix_timestamp()
    }
}

impl Issued {
    fn parse(data: Value, server: &str, pin: Option<&str>) -> Result<Self> {
        let raw = data[if pin.is_some() { "invite" } else { "code" }]
            .as_str()
            .unwrap_or_default();
        let expires = data["expires_at"].as_str().unwrap_or_default();
        let deadline = OffsetDateTime::parse(expires, &Rfc3339)?.unix_timestamp();
        ensure!(
            deadline > now()
                && data["environment_id"] == server
                && !raw.trim().is_empty()
                && pin.is_none_or(|pin| invite::Invite::parse(server, raw)
                    .is_some_and(|i| i.matches(server, pin)))
        );
        Ok(Self {
            raw: raw.into(),
            code: pin.is_none(),
            copied: false,
            expires: expires.into(),
            deadline,
            revealed: None,
            expiry: None,
        })
    }
}

pub(super) async fn change(api: &Api, server: &str, enabled: bool) -> Change {
    if !same_server(api, server).await {
        return Change::Unconfirmed(
            "Sharing request not sent. Return to Machines and check this server’s ID.".into(),
        );
    }
    outcome(enabled, api.set_sharing(enabled).await)
}

fn outcome(enabled: bool, result: Result<Value>) -> Change {
    match result {
        Ok(data) if data["enabled"] == enabled && data["active"] == enabled => Change::Confirmed(
            if enabled {
                "Network sharing started."
            } else {
                "Network sharing stopped. Saved permissions are unchanged."
            }
            .into(),
        ),
        Err(e) if enabled && api::http_error(&e).is_some_and(|e| e.status.as_u16() == 409) => {
            Change::Unconfirmed(
                "The sharing port is in use. Check for another copy of Spark before trying again."
                    .into(),
            )
        }
        Err(e) if api::http_error(&e).is_some_and(|e| e.status.as_u16() == 403) => {
            Change::Unconfirmed(
                "Permission denied. Change sharing from the app hosting this server.".into(),
            )
        }
        _ => Change::Unconfirmed(
            "Sharing change unconfirmed. Check the current status before trying again.".into(),
        ),
    }
}

impl Sharing {
    pub(super) fn refresh(&mut self, api: &Api, cx: &mut Context<Spark>) {
        self.issued = None;
        self.status = None;
        let api = api.clone();
        let server = self.server.clone();
        self.read = Some(cx.spawn(async move |this, cx| {
            let status = if same_server(&api, &server).await {
                api::json(api.sharing_status())
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v).ok())
            } else {
                None
            };
            let _ = this.update(cx, |v, cx| {
                if let Some(page) = v.machines.as_mut().and_then(|m| m.sharing.as_mut()) {
                    page.read = None;
                    page.status = status.map(Rc::new);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn render(&self, cx: &Context<Spark>) -> AnyElement {
        let colors = ui::colors(cx);
        let card = colors.card().gap_2();
        let Some(status) = &self.status else {
            let message = if self.read.is_some() {
                "Checking network sharing…"
            } else {
                "Could not check sharing. Return to Machines to verify this server, or refresh to retry."
            };
            return card
                .child(ui::status("sharing-status", message))
                .into_any_element();
        };
        let state = if status.active {
            status.port.map_or_else(
                || "Sharing on".into(),
                |port| format!("Sharing on · Port {port}"),
            )
        } else if status.enabled {
            "Sharing saved but inactive".into()
        } else {
            "Sharing off".into()
        };
        let name = link_name(&status.display_name);
        let id = format!("ID {}", self.server.escape_default());
        let toggle = |enable, label: &'static str| {
            let target = status.clone();
            colors.action_button(
                format!("sharing-{enable}"),
                label,
                label,
                false,
                false,
                cx.listener(move |v, _, w, cx| {
                    let Some(page) = v.current_sharing(&target, w, cx) else {
                        return;
                    };
                    let server = page.server.clone();
                    v.show_review(Review::Sharing { server, enable }, w, cx);
                }),
            )
        };
        let controls = h_flex()
            .gap_2()
            .flex_wrap()
            .when(!status.active, |row| {
                row.child(toggle(
                    true,
                    if status.enabled {
                        "Start sharing…"
                    } else {
                        "Turn on sharing…"
                    },
                ))
            })
            .when(status.enabled || status.active, |row| {
                row.child(toggle(false, "Turn off sharing…"))
            });
        let warning = "Invite only trusted machines. Paired machines have operator access. They can open projects, run tasks, manage chats and settings, and install signed updates and restart Spark on configured desktops.";
        let mut card = card
            .child(
                v_flex()
                    .id("sharing-status")
                    .gap_1()
                    .role(Role::Group)
                    .aria_label(format!("{name} · {state} · {id}"))
                    .tab_index(0)
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus_visible(|s| s.border_color(colors.accent))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                            .child(machine_badge(state.into(), &colors)),
                    )
                    .child(ui::colored_note(colors.muted, id))
                    .map(ui::group),
            )
            .child(ui::status("sharing-access", warning).text_sm())
            .child(controls);
        let issue = |code, id: &str, label: &'static str| {
            let target = status.clone();
            colors.action_button(
                id.into(),
                label,
                label,
                false,
                false,
                cx.listener(move |v, _, w, cx| v.issue_invite(&target, code, w, cx)),
            )
        };
        card = card
            .child(Input::new(&self.label).aria_label("Invited machine’s name (optional)"))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .when(status.active, |r| {
                        r.child(issue(false, "new-invite", "Create invite"))
                    })
                    .child(issue(true, "new-code", "Create pairing code")),
            );
        if let Some(issued) = &self.issued {
            let noun = if issued.code {
                "pairing code"
            } else {
                "invite"
            };
            let title = match (issued.code, issued.revealed.is_none()) {
                (false, true) => "Show invite",
                (false, false) => "Hide invite",
                (true, true) => "Show code",
                (true, false) => "Hide code",
            };
            let button = |id: &str, label: &'static str, copy| {
                let target = status.clone();
                colors.action_button(
                    id.to_owned(),
                    label,
                    label,
                    false,
                    false,
                    cx.listener(move |v, _, w, cx| v.use_invite(&target, copy, w, cx)),
                )
            };
            let notice = format!(
                "Single-use {noun} · Expires {}. Keep it private. Paste it into Machines on the other machine.",
                ui::relative_time(&issued.expires)
            );
            let show_pin = issued.code && status.active && !status.cert_sha256.is_empty();
            if show_pin {
                card = card.child(ui::colored_note(
                    colors.muted,
                    format!("HTTPS certificate SHA-256 · {}", status.cert_sha256),
                ));
            }
            card = card
                .child(ui::status("invite-expiry", notice).text_sm().text_color(colors.muted))
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(button("copy-invite", if issued.code { "Copy code" } else { "Copy invite" }, true))
                        .child(button("show-invite", title, false))
                        .when(issued.code, |r| r.child(copy_button("Copy ID", &self.server, cx)))
                        .when(show_pin, |r| r.child(copy_button("Copy fingerprint", &status.cert_sha256, cx))),
                )
                .when(issued.copied, |d| {
                    let message = if issued.revealed.is_some() {
                        "Copy requested."
                    } else {
                        "Copy requested. If the clipboard is unavailable, show the value and copy it manually."
                    };
                    d.child(
                        ui::status("invite-copy", message)
                            .text_sm()
                            .text_color(colors.accent),
                    )
                })
                .when_some(issued.revealed.as_ref(), |d, f| {
                    d.child(Input::new(f).readonly(true).aria_label(format!("Private {noun}")))
                });
        }
        card.into_any_element()
    }
}

impl Spark {
    pub(super) fn open_sharing(&mut self, server: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.machines.as_mut() else {
            return;
        };
        if self.api.remote.is_some()
            || self.disconnected
            || panel.invite_server() != Some(server)
            || w.has_active_dialog(cx)
        {
            return;
        }
        *panel = Machines::default();
        let label =
            cx.new(|cx| InputState::new(w, cx).placeholder("Invited machine’s name (optional)"));
        cx.subscribe_in(&label, w, |v, field, event, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. })
                && let Some(page) = v.machines.as_ref().and_then(|p| p.sharing.as_ref())
                && field == &page.label
                && let Some(target) = page.status.clone()
            {
                v.issue_invite(&target, !target.active, w, cx);
            }
        })
        .detach();
        let mut page = Sharing {
            server: server.to_owned(),
            label,
            read: None,
            status: None,
            issued: None,
        };
        page.refresh(&self.api, cx);
        panel.sharing = Some(page);
        self.machine_change = None;
        self.picker_focus.focus(w, cx);
    }

    fn current_sharing(
        &mut self,
        target: &Rc<Status>,
        w: &mut Window,
        cx: &mut App,
    ) -> Option<&mut Sharing> {
        let panel = self.machines.as_mut()?;
        if self.disconnected
            || panel.review.is_some()
            || w.has_active_dialog(cx)
            || matches!(self.machine_change, Some(Change::Pending(_)))
        {
            return None;
        }
        let page = panel.sharing.as_mut()?;
        Rc::ptr_eq(page.status.as_ref()?, target).then_some(page)
    }

    fn issue_invite(
        &mut self,
        target: &Rc<Status>,
        code: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.current_sharing(target, w, cx) else {
            return;
        };
        if (!code && !target.active) || page.label.read(cx).is_composing() {
            return;
        }
        let label = page.label.read(cx).value().trim().to_owned();
        let server = page.server.clone();
        let target = target.clone();
        page.issued = None;
        self.machine_change = Some(Change::Pending(
            if code {
                "Creating pairing code…"
            } else {
                "Creating invite…"
            }
            .into(),
        ));
        self.picker_focus.focus(w, cx);
        cx.notify();
        let api = self.api.clone();
        cx.spawn_in(w, async move |this, cx| {
            let result = if same_server(&api, &server).await {
                api::json(if code {api.pairing_code(&label)}else{api.create_invite(&label)})
                    .await
                    .and_then(|v| Issued::parse(v, &server, (!code).then_some(target.cert_sha256.as_str())))
                    .map_err(|_| "Could not confirm a usable invite or code. Check sharing and the network address before trying again.")
            } else {
                Err("Request not sent. Return to Machines and check this server’s ID.")
            };
            let _ = this.update_in(cx, |v, w, cx| {
                let page = v.machines.as_mut().and_then(|p| p.sharing.as_mut())
                    .filter(|p| p.status.as_ref().is_some_and(|s| Rc::ptr_eq(s, &target)));
                v.machine_change = match (result, page) {
                    (Ok(mut invite), Some(page)) => {
                        page.label.update(cx, |field, cx| field.set_value("", w, cx));
                        // ponytail: timers may run late after suspend. Copy, Show and redemption check expiry.
                        let delay = Duration::from_secs((invite.deadline - now()).max(0) as u64);
                        invite.expiry = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(delay).await;
                            let _ = this.update(cx, |v, cx| v.expire_invite(cx));
                        }));
                        page.issued = Some(invite);
                        None
                    }
                    (Ok(_), None) => Some(Change::Confirmed(
                        "The private invite or code was discarded when you left sharing.".into(),
                    )),
                    (Err(message), _) => Some(Change::Unconfirmed(message.into())),
                };
                if v.machines.as_ref().is_some_and(|p| p.sharing.is_none()) {
                    v.refresh_machines(cx);
                }
                cx.notify();
            });
        }).detach();
    }

    fn expire_invite(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = self.machines.as_mut().and_then(|p| p.sharing.as_mut()) {
            page.issued = None;
            self.machine_change = Some(Change::Unconfirmed(
                "Expired. Create a new invite or code to connect a machine.".into(),
            ));
            cx.notify();
        }
    }

    fn use_invite(
        &mut self,
        target: &Rc<Status>,
        copy: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(invite) = self
            .current_sharing(target, w, cx)
            .and_then(|p| p.issued.as_mut())
        else {
            return;
        };
        if now() >= invite.deadline {
            self.expire_invite(cx);
            return;
        }
        if copy {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(invite.raw.clone()));
            invite.copied = true;
        } else if invite.revealed.take().is_none() {
            invite.revealed =
                Some(cx.new(|cx| InputState::new(w, cx).default_value(invite.raw.clone())));
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    #[test]
    fn only_an_unexpired_invite_for_this_server_and_certificate_is_available() {
        let pin = "a".repeat(64);
        let data = json!({
            "v": 1, "environment_id": "home", "display_name": "Studio",
            "code": "private", "origins": ["https://local.test"], "cert_sha256": pin
        });
        let raw = format!(
            "spark-invite-v1:{}",
            URL_SAFE_NO_PAD.encode(data.to_string())
        );
        let mut receipt = json!({
            "environment_id": "home", "invite": raw, "expires_at": "2099-01-01T12:00:00Z"
        });
        assert_eq!(
            Issued::parse(receipt.clone(), "home", Some(&pin))
                .unwrap()
                .raw,
            raw
        );
        assert!(Issued::parse(receipt.clone(), "home", Some(&"b".repeat(64))).is_err());
        receipt["environment_id"] = json!("other");
        assert!(Issued::parse(receipt.clone(), "other", Some(&pin)).is_err());
        assert!(Issued::parse(receipt.clone(), "home", Some(&pin)).is_err());
        receipt["environment_id"] = json!("home");
        receipt["expires_at"] = json!("2020-01-01T12:00:00Z");
        assert!(Issued::parse(receipt, "home", Some(&pin)).is_err());
    }

    #[test]
    fn only_a_matching_sharing_state_confirms_the_change() {
        let inactive = json!({"enabled":true, "active":false});
        for enabled in [false, true] {
            assert!(matches!(
                outcome(enabled, Ok(inactive.clone())),
                Change::Unconfirmed(_)
            ));
            let matching = json!({"enabled":enabled, "active":enabled});
            assert!(matches!(
                outcome(enabled, Ok(matching)),
                Change::Confirmed(_)
            ));
        }
        for (status, hint) in [
            (403, "Permission denied"),
            (409, "port is in use"),
            (503, "unconfirmed"),
        ] {
            let error = api::HttpError {
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                detail: "private".into(),
            };
            assert!(matches!(outcome(true, Err(error.into())),
                Change::Unconfirmed(msg) if msg.contains(hint) && !msg.contains("private")));
        }
    }

    #[gpui::test]
    fn only_a_current_unexpired_invite_can_be_copied(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            let _root = cx.new(|cx| Root::new(view.clone(), w, cx));
            view.update(cx, |v, cx| {
                v.live = None;
                v.open_machines(w, cx);
                let panel = v.machines.as_mut().unwrap();
                panel.links.read = None;
                let data = json!({"environment_id":"here","links":[]});
                panel.links.result = Some(Ok(link_snapshot(data).unwrap()));
                v.open_sharing("here", w, cx);
                let install = |v: &mut Spark, deadline| {
                    let page = v.machines.as_mut().unwrap().sharing.as_mut().unwrap();
                    let status = Rc::new(Status {
                        enabled: true,
                        active: true,
                        port: None,
                        display_name: "Here".into(),
                        cert_sha256: "a".repeat(64),
                    });
                    page.read = None;
                    page.status = Some(status.clone());
                    page.issued = Some(Issued {
                        code: false,
                        raw: "invite".into(),
                        copied: false,
                        expires: String::new(),
                        deadline,
                        revealed: None,
                        expiry: None,
                    });
                    status
                };
                let old = install(v, i64::MAX);
                v.use_invite(&old, true, w, cx);
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().as_deref(),
                    Some("invite")
                );
                cx.write_to_clipboard(gpui::ClipboardItem::new_string("untouched".into()));
                v.refresh_machines(cx);
                let page = v.machines.as_ref().unwrap().sharing.as_ref().unwrap();
                assert!(page.issued.is_none());
                install(v, i64::MAX);
                v.use_invite(&old, true, w, cx);
                let expired = install(v, 0);
                v.use_invite(&expired, true, w, cx);
                assert!(matches!(v.machine_change, Some(Change::Unconfirmed(_))));
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().as_deref(),
                    Some("untouched")
                );
            });
        });
    }
}
