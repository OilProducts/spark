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
    fn parse(data: Value, server: &str, pin: &str) -> Result<Self> {
        let raw = data["invite"].as_str().unwrap_or_default();
        let expires = data["expires_at"].as_str().unwrap_or_default();
        let deadline = OffsetDateTime::parse(expires, &Rfc3339)?.unix_timestamp();
        ensure!(
            deadline > now()
                && data["environment_id"] == server
                && invite::Invite::parse(server, raw).is_some_and(|i| i.matches(server, pin))
        );
        Ok(Self {
            raw: raw.into(),
            expires: triggers::utc(expires)?,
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
    match api.set_sharing(enabled).await {
        Ok(data) if data["enabled"] == enabled && data["active"] == enabled => Change::Confirmed(
            if enabled {
                "Network sharing started."
            } else {
                "Network sharing stopped. Saved permissions are unchanged."
            }
            .into(),
        ),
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
                .child(LiveRegion::new("sharing-status", message))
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
        let summary = format!(
            "{} · ID {} · {state}",
            visible(&status.display_name),
            self.server.escape_default()
        );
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
        let warning =
            "Invite only trusted machines. They can open projects and run tasks on this server.";
        let mut card = card
            .child(LiveRegion::new("sharing-status", summary))
            .child(LiveRegion::new("sharing-access", warning).text_sm())
            .child(controls);
        if !status.active {
            return card.into_any_element();
        }
        let target = status.clone();
        card = card
            .child(Input::new(&self.label).aria_label("Invited machine’s name (optional)"))
            .child(h_flex().child(colors.action_button(
                "new-invite".into(),
                "Create invite",
                "Create invite",
                false,
                false,
                cx.listener(move |v, _, w, cx| v.issue_invite(&target, w, cx)),
            )));
        if let Some(issued) = &self.issued {
            let title = if issued.revealed.is_none() {
                "Show invite"
            } else {
                "Hide invite"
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
                "Single-use invite · Expires {}. Keep it private. Paste it into Machines on the other machine.",
                issued.expires
            );
            card = card
                .child(LiveRegion::new("invite-expiry", notice).text_sm())
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(button("copy-invite", "Copy invite", true))
                        .child(button("show-invite", title, false)),
                )
                .when_some(issued.revealed.as_ref(), |d, f| {
                    d.child(Input::new(f).readonly(true).aria_label("Private invite"))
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
        if self.disconnected || panel.invite_server() != Some(server) || w.has_active_dialog(cx) {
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
                v.issue_invite(&target, w, cx);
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

    fn issue_invite(&mut self, target: &Rc<Status>, w: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.current_sharing(target, w, cx) else {
            return;
        };
        if !target.active || page.label.read(cx).is_composing() {
            return;
        }
        let label = page.label.read(cx).value().trim().to_owned();
        let server = page.server.clone();
        let target = target.clone();
        page.issued = None;
        self.machine_change = Some(Change::Pending("Creating invite…".into()));
        self.picker_focus.focus(w, cx);
        cx.notify();
        let api = self.api.clone();
        cx.spawn(async move |this, cx| {
            let result = if same_server(&api, &server).await {
                api::json(api.create_invite(&label))
                    .await
                    .and_then(|v| Issued::parse(v, &server, &target.cert_sha256))
                    .map_err(|_| "Could not confirm a usable invite. Check sharing and the network address before trying again.")
            } else {
                Err("Invite request not sent. Return to Machines and check this server’s ID.")
            };
            let _ = this.update(cx, |v, cx| {
                let page = v.machines.as_mut().and_then(|p| p.sharing.as_mut())
                    .filter(|p| p.status.as_ref().is_some_and(|s| Rc::ptr_eq(s, &target)));
                v.machine_change = match (result, page) {
                    (Ok(mut invite), Some(page)) => {
                        let delay = Duration::from_secs((invite.deadline - now()).max(0) as u64);
                        invite.expiry = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(delay).await;
                            let _ = this.update(cx, |v, cx| v.expire_invite(cx));
                        }));
                        page.issued = Some(invite);
                        None
                    }
                    (Ok(_), None) => Some(Change::Confirmed(
                        "Invite created. Its private copy was discarded when you left sharing.".into(),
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
                "Invite expired. Create a new invite to connect a machine.".into(),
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
            self.machine_change = Some(Change::Confirmed(
                "Copy requested. If the clipboard is unavailable, choose Show invite.".into(),
            ));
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
            Issued::parse(receipt.clone(), "home", &pin).unwrap().raw,
            raw
        );
        assert!(Issued::parse(receipt.clone(), "home", &"b".repeat(64)).is_err());
        receipt["environment_id"] = json!("other");
        assert!(Issued::parse(receipt.clone(), "other", &pin).is_err());
        assert!(Issued::parse(receipt.clone(), "home", &pin).is_err());
        receipt["environment_id"] = json!("home");
        receipt["expires_at"] = json!("2020-01-01T12:00:00Z");
        assert!(Issued::parse(receipt, "home", &pin).is_err());
    }
}
