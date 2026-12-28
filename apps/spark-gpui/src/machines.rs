//! Saved links and permissions on this server. Neither list checks a peer.
use super::*;
use gpui::{AnyElement, Role};
use gpui_base::A11yDisabledExt as _;
use gpui_component::{h_flex, live_region::LiveRegion, v_flex};
use ui::{ACCENT, MUTED, WARNING, action, card, note};

struct Row {
    name: String,
    detail: String,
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
            Ok(Row { name, detail })
        })
        .collect()
}

fn grants(data: Value) -> Result<Vec<Row>> {
    #[derive(Deserialize)]
    struct Grant {
        token_id: String,
        label: String,
        created_at: String,
        // Only an explicit null means unrevoked. A missing field is a failed read.
        revoked_at: Value,
    }
    let tokens = Vec::<Grant>::deserialize(&data["tokens"])?;
    let mut ids = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for token in tokens {
        ensure!(!token.token_id.trim().is_empty() && ids.insert(token.token_id));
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
            detail: format!("Granted {}", triggers::utc(&token.created_at)?),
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
}

fn failure(error: anyhow::Error) -> &'static str {
    match api::http_error(&error).map(|e| e.status.as_u16()) {
        Some(401) => "Authentication required.",
        Some(403) => "Permission denied.",
        _ => "Could not load this list. Refresh to retry.",
    }
}

impl Listing {
    fn render(&self, title: &'static str, empty: &'static str) -> impl IntoElement {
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
                        .aria_label(format!(
                            "{title} · {} · {} · {}",
                            i + 1,
                            row.name,
                            row.detail
                        ))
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
        self.refresh_machines(w, cx);
    }

    fn refresh_machines(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.machines else {
            return;
        };
        self.picker_focus.focus(w, cx);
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
        panel.grants.read = Some(read(self.api.peer_tokens(), grants, |p| &mut p.grants));
        cx.notify();
    }

    pub(super) fn machines_panel(&self, cx: &Context<Self>) -> AnyElement {
        let panel = self.machines.as_ref().unwrap();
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
                false,
                cx.listener(|v, _, w, cx| v.refresh_machines(w, cx)),
            ))
            .child(action(
                "machines-close".into(),
                "Close",
                "Close machines",
                false,
                false,
                cx.listener(|v, _, w, cx| v.open_overview(w, cx)),
            ));
        let body = v_flex()
            .gap_3()
            .child(
                panel
                    .links
                    .render("Saved links from this machine", "No saved links."),
            )
            .child(panel.grants.render(
                "Permissions to access this machine",
                "No current permissions.",
            ));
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
                    .id("machines-scroll"),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_keep_separate_pairings_and_exclude_revoked_permissions() {
        let grant = |id: &str, label: &str| {
            json!({
                "token_id":id,"label":label,"created_at":"2026-01-31T09:05:12Z",
                "revoked_at":null,"environment_id":"one","is_current":false
            })
        };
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
        assert_eq!(rows[0].detail, "Granted 2026-01-31 09:05:12 UTC");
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
