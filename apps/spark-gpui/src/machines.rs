//! Saved links and permissions on this server. Neither list checks a peer.
use super::*;
use gpui::{AnyElement, Role};
use gpui_base::A11yDisabledExt as _;
use gpui_component::{h_flex, live_region::LiveRegion, v_flex};
use std::rc::Rc;
use ui::{ACCENT, MUTED, WARNING, action, card, note};

struct Row {
    name: String,
    detail: String,
    revoke_id: Option<String>,
}

// A peer can supply both labels and link IDs. Keep formatting that could break
// or reorder a row visible in the window and its accessible name.
fn visible(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '\u{61c}'
            | '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}' => out.extend(c.escape_unicode()),
            c if c.is_control() => out.extend(c.escape_unicode()),
            _ => out.push(c),
        }
    }
    out
}

fn links(data: Value) -> Result<Vec<Row>> {
    let (_, links) = board::parse_links(data)?;
    links
        .into_iter()
        .map(|link| {
            let name = visible(&link.label);
            let id = visible(&link.environment_id);
            let mut detail = format!("Added {}", triggers::utc(&link.created_at)?);
            if name != id {
                detail.push_str(&format!(" · {id}"));
            }
            Ok(Row {
                name,
                detail,
                revoke_id: None,
            })
        })
        .collect()
}

fn grants(data: Value) -> Result<Vec<Row>> {
    #[derive(Deserialize)]
    struct Grant {
        token_id: String,
        is_current: bool,
        label: String,
        created_at: String,
        // Only an explicit null means unrevoked. A missing field is a failed read.
        revoked_at: Value,
    }
    let mut tokens = Vec::<Grant>::deserialize(&data["tokens"])?;
    let mut ids = std::collections::HashSet::new();
    let mut rows = Vec::new();
    // Include revoked entries in the numbering so identical pairings keep
    // their numbers when one disappears. Break timestamp ties deterministically.
    tokens.sort_by(|a, b| (&a.created_at, &a.token_id).cmp(&(&b.created_at, &b.token_id)));
    for (i, token) in tokens.iter().enumerate() {
        let id = token.token_id.as_str();
        ensure!(
            !matches!(id.trim(), "" | "." | "..")
                && !id.contains(char::is_control)
                && ids.insert(id)
        );
        // Storage checks nullness, even if the revocation date is unreadable.
        if token.revoked_at.is_string() {
            continue;
        }
        ensure!(token.revoked_at.is_null());
        rows.push(Row {
            name: if token.label.trim().is_empty() {
                "Unnamed machine".into()
            } else {
                visible(&token.label)
            },
            detail: format!(
                "Permission {} · Granted {}{}",
                i + 1,
                triggers::utc(&token.created_at)?,
                if token.is_current {
                    " · Current connection"
                } else {
                    ""
                }
            ),
            revoke_id: (!token.is_current).then(|| token.token_id.clone()),
        });
    }
    Ok(rows)
}

#[derive(Default)]
struct Listing {
    read: Option<Task<()>>,
    result: Option<Result<Vec<Row>, &'static str>>,
}

#[derive(Default)]
pub(super) struct Machines {
    links: Listing,
    grants: Listing,
    review: Option<Rc<Review>>,
}

struct Review {
    id: String,
    description: String,
}

// Submitted changes belong to the window, even when Machines is closed.
pub(super) enum Revocation {
    Pending(String),
    Confirmed(String),
    Unconfirmed(String),
}

impl Review {
    fn outcome(&self, result: Result<Value>) -> Revocation {
        let target = &self.description;
        match result {
            Ok(data) if data["token_id"] == self.id && data["revoked"] == true => {
                Revocation::Confirmed(format!("Revoked one permission · {target}"))
            }
            Err(error)
                if api::http_error(&error)
                    .is_some_and(|e| matches!(e.status.as_u16(), 401 | 403 | 404 | 409)) =>
            {
                Revocation::Unconfirmed(format!("Server rejected revocation · {target}."))
            }
            _ => Revocation::Unconfirmed(format!(
                "Revocation unconfirmed · {target}. Check the updated list before trying again."
            )),
        }
    }
}

fn failure(error: anyhow::Error) -> &'static str {
    match api::http_error(&error).map(|e| e.status.as_u16()) {
        Some(401) => "Authentication required.",
        Some(403) => "Permission denied.",
        _ => "Could not load this list. Refresh to retry.",
    }
}

impl Listing {
    fn render(
        &self,
        title: &'static str,
        empty: &'static str,
        cx: &Context<Spark>,
    ) -> impl IntoElement {
        let (status, color) = match &self.result {
            Some(Ok(rows)) if self.read.is_some() => {
                (format!("{} last shown · refreshing…", rows.len()), MUTED)
            }
            None => ("Loading…".into(), MUTED),
            Some(Err(_)) if self.read.is_some() => ("Retrying…".into(), MUTED),
            Some(Ok(rows)) if rows.is_empty() => (empty.into(), MUTED),
            Some(Ok(rows)) => (rows.len().to_string(), ACCENT),
            Some(Err(message)) => (message.to_string(), WARNING),
        };
        let heading = format!("{title} · {status}");
        let mut list = card().id(title).child(
            LiveRegion::new("status", heading.clone())
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(color)),
        );
        if let Some(Ok(rows)) = &self.result
            && !rows.is_empty()
        {
            for (i, row) in rows.iter().enumerate() {
                list = list.child(
                    h_flex()
                        .id(i)
                        .role(Role::Group)
                        .aria_label(format!("{title} · {} · {}", row.name, row.detail))
                        .tab_index(0)
                        .border_1()
                        .border_color(gpui::transparent_black())
                        .focus_visible(|s| s.border_color(rgb(ACCENT)))
                        .rounded_md()
                        .p_1()
                        .flex_wrap()
                        .justify_between()
                        .gap_1()
                        .child(
                            div()
                                .min_w_0()
                                .max_w_full()
                                .text_sm()
                                .whitespace_normal()
                                .child(row.name.clone()),
                        )
                        .child(note(MUTED, row.detail.clone()))
                        .when_some(row.revoke_id.clone(), |r, id| {
                            r.child(action(
                                format!("review-revoke-{i}"),
                                "Revoke…",
                                format!("Review revocation for {} · {}", row.name, row.detail),
                                false,
                                self.read.is_some(),
                                cx.listener(move |v, _, w, cx| v.review_revocation(&id, w, cx)),
                            ))
                        })
                        .a11y_disabled(false),
                );
            }
        } else {
            list = list
                .role(Role::Group)
                .aria_label(heading)
                .tab_index(0)
                .focus_visible(|s| s.border_color(rgb(ACCENT)));
        }
        list.a11y_disabled(false)
    }
}

impl Spark {
    pub(super) fn open_machines(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.overview_visible() || self.disconnected {
            return;
        }
        self.leave_overlays(cx);
        self.machines = Some(Machines::default());
        self.picker_focus.focus(w, cx);
        self.refresh_machines(cx);
    }

    pub(super) fn back_from_machines(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self
            .machines
            .as_mut()
            .and_then(|p| p.review.take())
            .is_some()
        {
            self.picker_focus.focus(w, cx);
            cx.notify();
        } else {
            self.open_overview(w, cx);
        }
    }

    fn review_revocation(&mut self, id: &str, w: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.machines else {
            return;
        };
        if self.disconnected || panel.review.is_some() || panel.grants.read.is_some() {
            return;
        }
        let Some(Ok(rows)) = &panel.grants.result else {
            return;
        };
        let Some(row) = rows.iter().find(|r| r.revoke_id.as_deref() == Some(id)) else {
            return;
        };
        self.revocation = None;
        panel.review = Some(Rc::new(Review {
            id: id.to_owned(),
            description: format!("{} · {}", row.name, row.detail),
        }));
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    fn revoke_access(&mut self, review: &Rc<Review>, w: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.machines else {
            return;
        };
        if self.disconnected || !panel.review.as_ref().is_some_and(|r| Rc::ptr_eq(r, review)) {
            return;
        }
        let review = panel.review.take().unwrap();
        let request = self.api.revoke_peer_token(&review.id);
        panel.grants = Listing::default();
        self.revocation = Some(Revocation::Pending(format!(
            "Revoking access… · {}",
            review.description
        )));
        self.picker_focus.focus(w, cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = review.outcome(api::json(request).await);
            let _ = this.update(cx, |v, cx| {
                v.revocation = Some(outcome);
                v.refresh_machines(cx);
            });
        })
        .detach();
    }

    fn refresh_machines(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.machines else {
            return;
        };
        panel.review = None;
        // The panel owns both tasks. Refresh or navigation cancels obsolete reads.
        let read = |request,
                    parse: fn(Value) -> Result<Vec<Row>>,
                    select: fn(&mut Machines) -> &mut Listing| {
            cx.spawn(async move |this, cx| {
                let result = api::json(request).await.and_then(parse).map_err(failure);
                let _ = this.update(cx, |v, cx| {
                    if let Some(panel) = &mut v.machines {
                        let list = select(panel);
                        list.read = None;
                        list.result = Some(result);
                        cx.notify();
                    }
                });
            })
        };
        panel.links.read = Some(read(self.api.environment_links(), links, |p| &mut p.links));
        // No permission snapshot can straddle a submitted write, even on reopen.
        if !matches!(self.revocation, Some(Revocation::Pending(_))) {
            panel.grants.read = Some(read(self.api.peer_tokens(), grants, |p| &mut p.grants));
        }
        cx.notify();
    }

    pub(super) fn machines_panel(&self, cx: &Context<Self>) -> AnyElement {
        let panel = self.machines.as_ref().unwrap();
        let pending = matches!(self.revocation, Some(Revocation::Pending(_)));
        let header = h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Machines"),
            )
            .child(action(
                "machines-refresh".into(),
                "Refresh",
                "Refresh machines",
                false,
                pending,
                cx.listener(|v, _, w, cx| {
                    v.picker_focus.focus(w, cx);
                    v.refresh_machines(cx);
                }),
            ))
            .child(action(
                "machines-close".into(),
                "Close",
                "Close machines",
                false,
                false,
                cx.listener(|v, _, w, cx| v.open_overview(w, cx)),
            ));
        let body = if let Some(review) = panel.review.clone() {
            let question = format!("Revoke access for {}?", review.description);
            let controls = h_flex()
                .flex_wrap()
                .gap_2()
                .child(action(
                    "cancel-revoke".into(),
                    "Cancel",
                    "Cancel revocation",
                    false,
                    false,
                    cx.listener(|v, _, w, cx| v.back_from_machines(w, cx)),
                ))
                .child(action(
                    "confirm-revoke".into(),
                    "Revoke access",
                    format!("Revoke access for {}", review.description),
                    false,
                    false,
                    cx.listener(move |v, _, w, cx| v.revoke_access(&review, w, cx)),
                ));
            card()
                .gap_3()
                .child(LiveRegion::new("revoke-review", question).text_color(rgb(WARNING)))
                .child(LiveRegion::new("revoke-scope", "Only this permission will stop working. Other permissions and saved links stay in place.").text_sm())
                .child(controls)
        } else {
            v_flex()
                .gap_3()
                .when_some(self.revocation.as_ref(), |body, status| {
                    let (text, color) = match status {
                        Revocation::Pending(text) => (text, MUTED),
                        Revocation::Confirmed(text) => (text, ACCENT),
                        Revocation::Unconfirmed(text) => (text, WARNING),
                    };
                    body.child(
                        LiveRegion::new("revoke-status", text.clone())
                            .text_sm()
                            .text_color(rgb(color)),
                    )
                })
                .child(
                    panel
                        .links
                        .render("Saved links from this machine", "No saved links.", cx),
                )
                .when(!pending, |body| {
                    body.child(panel.grants.render(
                        "Permissions to access this machine",
                        "No current permissions.",
                        cx,
                    ))
                })
        };
        v_flex()
            .id("machines")
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .items_center()
            .gap_3()
            .p_4()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(760.))
                    .flex_shrink_0()
                    .gap_1()
                    .child(header)
                    .child(LiveRegion::new("machines-note", "Each pairing grants a separate permission. These local records don’t show reachability or active connections.").text_xs().text_color(rgb(MUTED))),
            )
            .child(
                div()
                    .w_full()
                    .max_w(px(760.))
                    .flex_1()
                    .min_h_0()
                    .child(body)
                    .overflow_y_scrollbar()
                    .id(if panel.review.is_some() { "revoke-scroll" } else { "machines-scroll" }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(id: &str, label: &str) -> Value {
        json!({
            "token_id":id,"label":label,"created_at":"2026-01-31T09:05:12Z",
            "revoked_at":null,"environment_id":"one","is_current":false
        })
    }

    #[test]
    fn grants_keep_separate_pairings_and_exclude_revoked_permissions() {
        let mut revoked = grant("old", "Old laptop");
        revoked["revoked_at"] = json!("date unknown");
        let rows = grants(
            json!({"tokens":[grant("a","North\nDesk"), revoked, grant("b","North\nDesk"), grant("c"," ")]}),
        )
        .unwrap();
        assert_eq!(
            rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            [r"North\u{a}Desk", r"North\u{a}Desk", "Unnamed machine"]
        );
        assert_eq!(
            rows[0].detail,
            "Permission 1 · Granted 2026-01-31 09:05:12 UTC"
        );
        assert_ne!(rows[0].detail, rows[1].detail);
        assert_eq!(rows[1].revoke_id.as_deref(), Some("b"));
        let mut first = grant("a", "North\nDesk");
        first["revoked_at"] = json!("2026-02-01T00:00:00Z");
        let refreshed = grants(json!({"tokens":[grant("b","North\nDesk"),first]})).unwrap();
        assert_eq!(refreshed[0].detail, rows[1].detail);
        assert!(grants(json!({"tokens":[revoked]})).unwrap().is_empty());
        assert!(grants(json!({"tokens":[grant("a","Desk"),grant("a","Desk")]})).is_err());
        let mut incomplete = grant("b", "Desk");
        incomplete.as_object_mut().unwrap().remove("revoked_at");
        assert!(grants(json!({"tokens":[incomplete]})).is_err());
        incomplete["revoked_at"] = json!(false);
        assert!(grants(json!({"tokens":[incomplete]})).is_err());
        assert!(grants(json!({})).is_err());
    }

    #[test]
    fn only_known_non_current_grants_are_actionable() {
        let mut current = grant("a", "Desk");
        current["is_current"] = json!(true);
        let rows = grants(json!({"tokens":[current]})).unwrap();
        assert!(rows[0].detail.contains("Current connection"));
        assert!(rows[0].revoke_id.is_none());
        current.as_object_mut().unwrap().remove("is_current");
        assert!(grants(json!({"tokens":[current]})).is_err());
        for id in [".", "..", "", "a\nb"] {
            assert!(grants(json!({"tokens":[grant(id,"Desk")]})).is_err());
        }
    }

    #[test]
    fn revocation_requires_a_positive_receipt_for_the_selected_grant() {
        let review = Review {
            id: "selected".into(),
            description: "Desk".into(),
        };
        let request = Api::offline()
            .revoke_peer_token(&review.id)
            .build()
            .unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.url().path(), "/environment/tokens/selected/revoke");
        assert!(matches!(
            review.outcome(Ok(json!({"token_id":"selected","revoked":true}))),
            Revocation::Confirmed(_)
        ));
        let http_error = |status| {
            Err(api::HttpError {
                status,
                detail: "selected".into(),
            }
            .into())
        };
        assert!(matches!(
            review.outcome(http_error(reqwest::StatusCode::FORBIDDEN)),
            Revocation::Unconfirmed(msg) if msg == "Server rejected revocation · Desk."
        ));
        for result in [
            Ok(json!({"token_id":"other","revoked":true})),
            Ok(json!({"token_id":"selected","revoked":false})),
            Ok(json!({"token_id":"selected"})),
            Err(anyhow::anyhow!("selected")),
            http_error(reqwest::StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            assert!(
                matches!(review.outcome(result), Revocation::Unconfirmed(msg)
                    if msg.starts_with("Revocation unconfirmed") && !msg.contains("selected"))
            );
        }
    }

    #[gpui::test]
    fn cancel_and_refresh_invalidate_confirmation(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                v.live = None;
                v.open_machines(w, cx);
                let panel = v.machines.as_mut().unwrap();
                let tokens = [grant("a", "Desk"), grant("b", "Desk")];
                panel.grants.result = Some(Ok(grants(json!({"tokens":tokens})).unwrap()));
                v.review_revocation("a", w, cx);
                assert!(v.machines.as_ref().unwrap().review.is_none());
                v.machines.as_mut().unwrap().grants.read = None;
                v.revocation = Some(Revocation::Confirmed("Desk".into()));
                v.review_revocation("a", w, cx);
                let cancelled = v.machines.as_ref().unwrap().review.clone().unwrap();
                v.back_from_machines(w, cx);
                assert!(v.revocation.is_none());
                v.review_revocation("b", w, cx);
                v.revoke_access(&cancelled, w, cx);
                assert!(v.revocation.is_none());
                let review = v.machines.as_ref().unwrap().review.clone().unwrap();
                v.refresh_machines(cx);
                v.revoke_access(&review, w, cx);
                assert!(v.revocation.is_none());
                v.revocation = Some(Revocation::Pending("Desk".into()));
                v.open_overview(w, cx);
                v.open_machines(w, cx);
                assert!(v.machines.as_ref().unwrap().grants.read.is_none());
                assert!(matches!(v.revocation, Some(Revocation::Pending(_))));
                v.revocation = Some(Revocation::Unconfirmed("Desk".into()));
                v.refresh_machines(cx);
                assert!(v.machines.as_ref().unwrap().grants.read.is_some());
            });
        });
    }

    #[test]
    fn saved_links_distinguish_matching_labels_without_showing_addresses() {
        let link = |id: &str, label: &str| {
            json!({"environment_id":id,"label":label,
            "origin":"https://example.test","cert_sha256":"fixture","created_at":"2026-01-31T09:05:12Z"})
        };
        let rows = links(json!({
            "environment_id":"here",
            "links":[link("east","Desk"),link("west\u{200e}","Desk"),link("north","")]
        }))
        .unwrap();
        assert_eq!(rows[0].name, "Desk");
        assert_eq!(rows[0].detail, "Added 2026-01-31 09:05:12 UTC · east");
        assert!(rows[1].detail.ends_with(r" · west\u{200e}"));
        assert_eq!(rows[2].name, "north");
        assert_eq!(rows[2].detail, "Added 2026-01-31 09:05:12 UTC");
        assert!(links(json!({"environment_id":"here"})).is_err());
    }

    #[gpui::test]
    fn overview_owns_only_requested_reads(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = true;
                v.open_machines(w, cx);
                assert!(v.machines.is_none());
                v.disconnected = false;
                v.open_machines(w, cx);
                assert_eq!(v.visible_panel(), Panel::Machines);
                let panel = v.machines.as_ref().unwrap();
                assert!(panel.links.read.is_some() && panel.grants.read.is_some());
                v.open_overview(w, cx);
                assert!(v.machines.is_none());
                assert_eq!(v.visible_panel(), Panel::Overview);
                v.open_machines(w, cx);
                v.connect(cx);
                v.live = None;
                assert!(v.machines.is_none());
            });
        });
    }
}
