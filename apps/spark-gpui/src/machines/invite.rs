//! Review the invite locally. Only Connect sends it to the server.
use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

pub(super) struct Invite {
    pub server: String,
    id: String,
    name: String,
    pin: String,
    raw: String,
}

impl Invite {
    pub(super) fn parse(server: &str, raw: &str) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Data {
            v: u32,
            environment_id: String,
            display_name: String,
            cert_sha256: String,
            code: String,
            origins: Vec<String>,
        }
        let raw = raw.trim();
        if raw.len() > 4096 {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(raw.strip_prefix("spark-invite-v1:")?)
            .ok()?;
        let data: Data = serde_json::from_slice(&bytes).ok()?;
        let id = data.environment_id.trim();
        let pin = data.cert_sha256.trim();
        if data.v != 1
            || matches!(id, "" | "." | "..")
            || id.chars().any(formatting)
            || data.display_name.trim().is_empty()
            || data.code.trim().is_empty()
            || pin.len() != 64
            || !pin.bytes().all(|b| b.is_ascii_hexdigit())
            || !(1..=8).contains(&data.origins.len())
        {
            return None;
        }
        for origin in data.origins {
            let url = reqwest::Url::parse(origin.trim()).ok()?;
            if url.scheme() != "https"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.path() != "/"
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return None;
            }
        }
        Some(Self {
            server: server.into(),
            id: id.into(),
            name: visible(&data.display_name),
            pin: pin.to_ascii_lowercase(),
            raw: raw.into(),
        })
    }

    pub(super) fn matches(&self, id: &str, pin: &str) -> bool {
        self.id == id && self.pin == pin
    }

    pub fn destination(&self) -> String {
        format!("{} (ID {})", self.name, self.id.escape_default())
    }

    pub async fn submit(&self, api: &Api) -> Change {
        if !same_server(api, &self.server).await {
            return Change::Unconfirmed(
                "Invite not sent. Could not verify this server. Refresh and check its ID.".into(),
            );
        }
        self.outcome(api::json(api.connect_machine(&self.raw)).await)
    }

    fn outcome(&self, result: Result<Value>) -> Change {
        let status = match result {
            Ok(data) if data["environment_id"] == self.id && data["cert_sha256"] == self.pin => {
                return Change::Confirmed(format!("Connected to {}.", self.destination()));
            }
            Err(error) => api::http_error(&error).map(|e| e.status.as_u16()),
            _ => None,
        };
        // Pairing can succeed before the server saves the link or replies.
        let message = match status {
            Some(400 | 422) => {
                "Could not verify the invite or the other machine. Check its ID and make sure both machines run compatible Spark versions. Then request a fresh invite."
            }
            Some(401 | 403) => {
                "Connection rejected. Check permissions and request a fresh invite. Invites expire and work only once."
            }
            _ => {
                "Connection unconfirmed. Check that Spark is sharing on the same network. Check saved links here and permissions there before trying again."
            }
        };
        Change::Unconfirmed(message.into())
    }
}

impl Machines {
    pub(super) fn invite_server(&self) -> Option<&str> {
        if self.sharing.is_some()
            || self.review.is_some()
            || self.reader.is_some()
            || self.links.read.is_some()
        {
            return None;
        }
        self.links.result.as_ref()?.as_ref().ok()?.server.as_deref()
    }
}

impl Spark {
    pub(super) fn invite_form(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let panel = self.machines.as_mut()?;
        if self.disconnected {
            return None;
        }
        panel.invite_server()?;
        let field = panel
            .invite
            .get_or_insert_with(|| {
                let input = cx.new(|cx| {
                    InputState::new(w, cx)
                        .masked(true)
                        .placeholder("Paste a machine invite")
                });
                cx.subscribe_in(&input, w, |v, field, event, w, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        v.review_invite(field, w, cx);
                    }
                })
                .detach();
                input
            })
            .clone();
        let colors = ui::colors(cx);
        Some(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(
                    div()
                        .flex_grow_1()
                        .flex_basis(px(160.))
                        .min_w_0()
                        .child(Input::new(&field).aria_label("Machine invite")),
                )
                .child(colors.action_button(
                    "review-invite".into(),
                    "Review invite",
                    "Review machine invite",
                    false,
                    false,
                    cx.listener(move |v, _, w, cx| v.review_invite(&field, w, cx)),
                )),
        )
    }

    fn review_invite(
        &mut self,
        field: &Entity<InputState>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.machines.as_mut() else {
            return;
        };
        if self.disconnected
            || panel.invite.as_ref() != Some(field)
            || field.read(cx).is_composing()
            || w.has_active_dialog(cx)
        {
            return;
        }
        let Some(server) = panel.invite_server() else {
            return;
        };
        let error = match Invite::parse(server, &field.read(cx).value()) {
            Some(invite) if invite.id == server => {
                "This invite belongs to this server. Use one from another machine."
            }
            Some(invite) => return self.show_review(Review::Connect(invite), w, cx),
            None => "Invalid invite. Paste a complete invite from the other machine.",
        };
        panel.invite = None;
        self.machine_change = Some(Change::Unconfirmed(error.into()));
        self.picker_focus.focus(w, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(id: &str, origin: &str) -> String {
        let data = json!({
            "v":1, "environment_id":id, "display_name":"Desk\u{202e}West",
            "origins":[origin],"code":"secret", "cert_sha256":"A".repeat(64),
        });
        format!(
            "spark-invite-v1:{}",
            URL_SAFE_NO_PAD.encode(data.to_string())
        )
    }

    #[test]
    fn review_exposes_only_the_name_and_id_and_checks_the_pairing_receipt() {
        let raw = encoded("there", "https://private.test");
        let invite = Invite::parse("here", &format!(" {raw}\n")).unwrap();
        assert_eq!(invite.destination(), r"Desk\u{202e}West (ID there)");
        for bad in [
            "http://private.test",
            "https://name@private.test",
            "https://private.test/api",
        ] {
            assert!(Invite::parse("here", &encoded("there", bad)).is_none());
        }
        assert!(Invite::parse("here", "spark-invite-v1:!").is_none());
        assert!(Invite::parse("here", &encoded("..", "https://private.test")).is_none());
        let req = Api::offline().connect_machine(&invite.raw).build().unwrap();
        assert_eq!(req.method(), reqwest::Method::POST);
        assert_eq!(req.url().as_str(), "http://127.0.0.1:0/environments/links");
        assert_eq!(
            serde_json::from_slice::<Value>(req.body().unwrap().as_bytes().unwrap()).unwrap(),
            json!({"invite":raw})
        );
        let receipt = |id: &str, digest: &str| {
            Ok(json!({"environment_id":id,"cert_sha256":digest.repeat(64)}))
        };
        assert!(matches!(
            invite.outcome(receipt("there", "a")),
            Change::Confirmed(_)
        ));
        for result in [
            receipt("wrong", "a"),
            receipt("there", "b"),
            Err(api::HttpError {
                status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
                detail: "secret".into(),
            }
            .into()),
        ] {
            assert!(matches!(invite.outcome(result), Change::Unconfirmed(text)
                    if text.contains("unconfirmed") && !text.contains("secret")));
        }
    }

    #[gpui::test]
    fn invite_review_is_bound_to_the_field_and_current_server(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let mut view = None;
        let window = cx.add_window(|w, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            spark.update(cx, |v, _| v.live = None);
            view = Some(spark.clone());
            Root::new(spark, w, cx)
        });
        window
            .update(cx, |_, w, cx| {
                view.unwrap().update(cx, |v, cx| {
                    v.open_machines(w, cx);
                    assert!(v.invite_form(w, cx).is_none());
                    let data = json!({"environment_id":"here","links":[]});
                    let panel = v.machines.as_mut().unwrap();
                    panel.links.read = None;
                    panel.links.result = Some(Ok(link_snapshot(data).unwrap()));
                    let paste =
                        |v: &mut Spark, id: &str, w: &mut Window, cx: &mut Context<Spark>| {
                            let _ = v.invite_form(w, cx).unwrap();
                            let field = v.machines.as_ref().unwrap().invite.clone().unwrap();
                            let raw = encoded(id, "https://private.test");
                            field.update(cx, |f, cx| f.set_value(raw, w, cx));
                            v.review_invite(&field, w, cx);
                            field
                        };
                    paste(v, "here", w, cx);
                    assert!(v.machines.as_ref().unwrap().review.is_none());
                    let field = paste(v, "there", w, cx);
                    let panel = v.machines.as_ref().unwrap();
                    assert!(panel.invite.is_none());
                    let review = panel.review.clone().unwrap();
                    let Review::Connect(invite) = review.as_ref() else {
                        panic!()
                    };
                    assert_eq!(invite.server, "here");
                    assert_eq!(invite.id, "there");
                    v.back_from_machines(w, cx);
                    v.review_invite(&field, w, cx);
                    assert!(v.machines.as_ref().unwrap().review.is_none());
                    paste(v, "there", w, cx);
                    v.confirm_change(&review, w, cx);
                    assert!(v.machine_change.is_none());
                    let active = v.machines.as_ref().unwrap().review.clone().unwrap();
                    v.refresh_machines(cx);
                    v.confirm_change(&active, w, cx);
                    v.machines = None;
                    assert!(v.machine_change.is_none());
                });
            })
            .unwrap();
    }
}
