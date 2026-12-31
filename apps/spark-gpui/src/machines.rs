//! Saved links and permissions on this server. Neither list checks a peer.
mod invite;
mod reader;
mod sharing;
mod update;
pub(crate) use reader::LinkedDrafts;
#[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
pub(crate) use update::Offer;

use super::*;
use board::Inspection;
use gpui::{AnyElement, Role};
use gpui_component::{h_flex, v_flex};
use std::rc::Rc;

#[derive(Clone)]
struct Row {
    name: String,
    badge: &'static str,
    detail: String,
    target: Option<Target>,
}

#[derive(Clone, PartialEq)]
enum Target {
    Link { server: String, link: board::Link },
    Grant(String),
}

fn formatting(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{61c}'
            | '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}')
}

// Keep formatting that could break or reorder a peer label visible
// in the window and its accessible name.
fn visible(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            c if formatting(c) => out.extend(c.escape_unicode()),
            _ => out.push(c),
        }
    }
    out
}

pub(super) fn link_name(label: &str) -> String {
    if label.trim().is_empty() {
        "Unnamed machine".into()
    } else {
        visible(label)
    }
}

#[derive(Clone)]
struct Snapshot {
    server: Option<String>,
    rows: Vec<Row>,
}

async fn same_server(api: &Api, server: &str) -> bool {
    api::json(api.environment_links().header("Cache-Control", "no-cache"))
        .await
        .and_then(link_snapshot)
        .is_ok_and(|s| s.server.as_deref() == Some(server))
}

fn links(data: Value) -> Result<Vec<Row>> {
    Ok(link_snapshot(data)?.rows)
}

fn link_snapshot(data: Value) -> Result<Snapshot> {
    // Board replaces blank labels with the ID. Keep the original for comparison.
    #[derive(Deserialize)]
    struct Links {
        environment_id: String,
        links: Vec<board::Link>,
    }
    let Links {
        environment_id: server,
        links,
    } = serde_json::from_value(data)?;
    // URL path segments can lose dot segments, tabs and newlines.
    let addressable = |id: &str| !matches!(id, "." | "..") && !id.contains(char::is_control);
    ensure!(!server.is_empty() && server.trim() == server && addressable(&server));
    let mut ids = std::collections::HashSet::new();
    let rows = links
        .into_iter()
        .map(|link| {
            let id = &link.environment_id;
            ensure!(
                !id.is_empty()
                    && id.trim() == id
                    && id != &server
                    && ids.insert(id.clone())
                    && !link.origin.trim().is_empty()
            );
            let name = link_name(&link.label);
            let mut detail = format!(
                "ID {} · Added {}",
                id.escape_default(),
                triggers::utc(&link.created_at)?
            );
            let target = if addressable(id) {
                Some(Target::Link {
                    server: server.clone(),
                    link,
                })
            } else {
                detail.push_str(" · Cannot remove this ID safely");
                None
            };
            Ok(Row {
                name,
                badge: "Saved",
                detail,
                target,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Snapshot {
        server: Some(server),
        rows,
    })
}

fn grants(data: Value) -> Result<Snapshot> {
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
            name: link_name(&token.label),
            badge: if token.is_current {
                "Current connection"
            } else {
                "Access granted"
            },
            detail: format!(
                "Permission {} · Granted {}",
                i + 1,
                triggers::utc(&token.created_at)?
            ),
            target: (!token.is_current).then(|| Target::Grant(token.token_id.clone())),
        });
    }
    Ok(Snapshot { server: None, rows })
}

#[derive(Default)]
struct Listing {
    read: Option<Task<()>>,
    result: Option<Result<Snapshot, &'static str>>,
}

#[derive(Default)]
pub(super) struct Switcher {
    pub(super) open: bool,
    links: Option<Snapshot>,
    local: Option<(String, String)>,
    read: Option<Task<()>>,
}

impl Spark {
    pub(super) fn refresh_switcher(&mut self, cx: &mut Context<Self>) {
        if self.api.remote.is_some() {
            return;
        }
        let api = self.api.clone();
        self.switcher.read = Some(cx.spawn(async move |this, cx| {
            let links = api::json(api.environment_links())
                .await
                .and_then(link_snapshot);
            let Ok(links) = links else {
                return;
            };
            let _ = this.update(cx, |v, cx| {
                v.switcher.set_links(links, &v.api, cx);
                cx.notify();
            });
        }));
    }
}

impl Switcher {
    pub(super) fn name(&self, id: &str) -> String {
        if let Some(snapshot) = &self.links {
            if let Some((local, name)) = &self.local
                && local == id
                && snapshot.server.as_deref() == Some(id)
            {
                return name.clone();
            }
            for row in &snapshot.rows {
                if let Some(Target::Link { link, .. }) = &row.target
                    && link.environment_id == id
                    && !link.label.trim().is_empty()
                {
                    return row.name.clone();
                }
            }
        }
        id.escape_default().to_string()
    }

    fn set_links(&mut self, links: Snapshot, api: &Api, cx: &Context<Spark>) {
        // A completed panel read also supersedes any pending Overview lookup.
        self.read = None;
        self.links = Some(links);
        let request = api.environment();
        self.read = Some(cx.spawn(async move |this, cx| {
            if let Ok(data) = api::json(request).await
                && let (Some(id), Some(name)) = (
                    data["environment_id"].as_str(),
                    data["display_name"].as_str(),
                )
            {
                let _ = this.update(cx, |v, cx| {
                    v.switcher.local = Some((id.into(), link_name(name)));
                    cx.notify();
                });
            }
        }));
    }
}

#[derive(Default)]
pub(super) struct Machines {
    links: Listing,
    grants: Listing,
    invite: Option<Entity<InputState>>,
    manual: Option<invite::Manual>,
    sharing: Option<sharing::Sharing>,
    review: Option<Rc<Review>>,
    projects: Option<Projects>,
    reader: Option<reader::Reader>,
    opening_peer: Option<Task<()>>,
}

struct Projects {
    target: Rc<Target>,
    inspection: Inspection,
    _read: Task<()>,
}

enum Review {
    Update(update::Offer),
    Remove(Removal),
    Connect(invite::Invite),
    Sharing { server: String, enable: bool },
}

struct Removal {
    target: Target,
    description: String,
}

// Submitted changes belong to the window, even when Machines is closed.
pub(super) enum Change {
    Pending(String),
    Confirmed(String),
    Unconfirmed(String),
}

impl Target {
    fn still_listed(&self, data: Result<Value>) -> bool {
        data.and_then(links)
            .is_ok_and(|rows| rows.iter().any(|r| r.target.as_ref() == Some(self)))
    }

    async fn verify(&self, api: &Api) -> Result<()> {
        let read = api.environment_links().header("Cache-Control", "no-cache");
        ensure!(
            self.still_listed(api::json(read).await),
            "Could not verify the saved link. Check the connection and the entry in Machines."
        );
        Ok(())
    }
}

impl Removal {
    async fn submit(&self, api: &Api) -> Change {
        let request = match &self.target {
            Target::Grant(id) => api.revoke_peer_token(id),
            Target::Link { link, .. } => {
                // ponytail: an identical replacement or a relink after this read
                // needs a server-side revision and conditional DELETE.
                if self.target.verify(api).await.is_err() {
                    return Change::Unconfirmed(format!(
                        "Nothing removed. Could not verify the same saved link · {}. Review the updated list.",
                        self.description
                    ));
                }
                api.remove_link(&link.environment_id)
            }
        };
        self.outcome(api::json(request).await)
    }

    fn outcome(&self, result: Result<Value>) -> Change {
        let target = &self.description;
        let (action, uncertain) = match (&self.target, &result) {
            (Target::Grant(id), Ok(data)) if data["token_id"] == *id && data["revoked"] == true => {
                return Change::Confirmed(format!("Revoked one permission · {target}"));
            }
            (Target::Link { link, .. }, Ok(data))
                if data["environment_id"] == link.environment_id && data["removed"] == true =>
            {
                return Change::Confirmed(format!("Removed saved link · {target}"));
            }
            (Target::Grant(_), _) => ("revocation", "Revocation unconfirmed"),
            (Target::Link { .. }, _) => ("removal", "Removal unconfirmed"),
        };
        if let Err(error) = result
            && api::http_error(&error)
                .is_some_and(|e| matches!(e.status.as_u16(), 401 | 403 | 404 | 409))
        {
            Change::Unconfirmed(format!("Server rejected {action} · {target}."))
        } else {
            Change::Unconfirmed(format!(
                "{uncertain} · {target}. Check the updated list before trying again."
            ))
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

impl Machines {
    fn listed(&self, target: &Target) -> Option<&Row> {
        let list = match target {
            Target::Link { .. } => &self.links,
            Target::Grant(_) => &self.grants,
        };
        if self.sharing.is_some()
            || self.reader.is_some()
            || self.review.is_some()
            || list.read.is_some()
        {
            return None;
        }
        let rows = &list.result.as_ref()?.as_ref().ok()?.rows;
        rows.iter().find(|row| row.target.as_ref() == Some(target))
    }
}

fn copy_button(label: &'static str, value: &str, cx: &App) -> AnyElement {
    let value = value.to_owned();
    ui::colors(cx).workspace_button(label.into(), label, label, false, move |_, _, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(value.clone()));
    })
}

fn machine_badge(text: gpui::SharedString, colors: &ui::Colors) -> impl IntoElement + use<> {
    div()
        .rounded_full()
        .bg(colors.selected)
        .text_color(colors.accent)
        .text_xs()
        .px_2()
        .py_0p5()
        .child(text)
}

impl Listing {
    fn server_lines(&self) -> Option<Vec<String>> {
        let snapshot = self.result.as_ref()?.as_ref().ok()?;
        let id = snapshot.server.as_ref()?.escape_default();
        let label = if self.read.is_some() {
            "Last shown ID"
        } else {
            "Environment ID"
        };
        let mut lines = vec![format!("{label} {id}")];
        if snapshot.rows.is_empty() {
            lines.push("On the other machine, open Machines → Network sharing to create an invite. You can also use a pairing code.".into());
        }
        Some(lines)
    }

    fn render(
        &self,
        title: &'static str,
        empty: &'static str,
        projects: Option<&Projects>,
        local: bool,
        cx: &Context<Spark>,
    ) -> impl IntoElement {
        let colors = ui::colors(cx);
        let (status, color) = match &self.result {
            Some(Ok(snapshot)) if self.read.is_some() => (
                format!("{} last shown · refreshing…", snapshot.rows.len()),
                colors.muted,
            ),
            None => ("Loading…".into(), colors.muted),
            Some(Err(_)) if self.read.is_some() => ("Retrying…".into(), colors.muted),
            Some(Ok(snapshot)) if snapshot.rows.is_empty() => (empty.into(), colors.muted),
            Some(Ok(snapshot)) => (snapshot.rows.len().to_string(), colors.accent),
            Some(Err(message)) => (message.to_string(), colors.warning),
        };
        let heading = format!("{title} · {status}");
        let mut list = colors.card().id(title).child(
            ui::status("status", heading.clone())
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color),
        );
        if let Some(Ok(Snapshot { rows, .. })) = &self.result
            && !rows.is_empty()
        {
            for (i, row) in rows.iter().enumerate() {
                let inspection = projects
                    .filter(|p| row.target.as_ref() == Some(&p.target))
                    .map_or(&Inspection::Closed, |p| &p.inspection);
                list = list.child(
                    h_flex()
                        .id(i)
                        .role(Role::Group)
                        .aria_label(format!("{title} · {} · {} · {}", row.name, row.badge, row.detail))
                        .tab_index(0)
                        .border_1()
                        .border_color(gpui::transparent_black())
                        .focus_visible(|s| s.border_color(colors.accent))
                        .rounded_md()
                        .p_1()
                        .flex_wrap()
                        .justify_between()
                        .gap_1()
                        .child(
                            v_flex().min_w_0().max_w_full().gap_1()
                                .child(h_flex().flex_wrap().gap_2()
                                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).whitespace_normal()
                                        .child(row.name.clone()))
                                    .child(machine_badge(row.badge.into(), &colors)))
                                .child(ui::colored_note(colors.muted, row.detail.clone())),
                        )
                        .when_some(row.target.clone(), |r, target| {
                            let r = r.when(matches!(target, Target::Link { .. }), |r| {
                                let destination = target.clone();
                                let r = r.when(local, |r| r.child(colors.workspace_button(
                                    format!("machine-switch-{i}"),
                                    "Open workspace",
                                    format!("Open workspace on {} · {}", row.name, row.detail),
                                    self.read.is_some(),
                                    cx.listener(move |v, _, w, cx| {
                                        v.switch_machine(&destination, w, cx)
                                    }),
                                )));
                                let r = r.when(local && matches!(&target, Target::Link { link, .. } if link.link_revision.as_deref().is_some_and(|s| !s.trim().is_empty())), |r| {
                                    let target = Rc::new(target.clone());
                                    r.child(colors.action_button(
                                        format!("machine-update-{i}"),
                                        "Check for updates",
                                        format!("Check for desktop updates on {} · {}", row.name, row.detail),
                                        false,
                                        self.read.is_some(),
                                        cx.listener(move |v, _, w, cx| v.check_desktop(update::Desktop::Paired(target.clone()), w, cx)),
                                    ))
                                });
                                let target = target.clone();
                                let label = inspection.label();
                                let close = inspection.expanded();
                                r.child(
                                    colors
                                        .action_button(
                                            format!("machine-projects-{i}"),
                                            label,
                                            format!("{label} on {} · {}", row.name, row.detail),
                                            false,
                                            self.read.is_some(),
                                            cx.listener(move |v, _, _, cx| {
                                                v.machine_projects(&target, close, cx)
                                            }),
                                        )
                                        .aria_expanded(close),
                                )
                            });
                            let (label, action_name) = match target {
                                Target::Grant(_) => ("Revoke…", "revocation"),
                                Target::Link { .. } => ("Remove…", "removal"),
                            };
                            r.child(colors.action_button(
                                format!("review-{action_name}-{i}"),
                                label,
                                format!("Review {action_name} for {} · {}", row.name, row.detail),
                                false,
                                self.read.is_some(),
                                cx.listener(move |v, _, w, cx| v.review_change(&target, w, cx)),
                            ))
                        })
                        .map(ui::group),
                );
                let (status, color) = match inspection {
                    Inspection::Closed => continue,
                    Inspection::Loading => ("Loading projects…".into(), colors.muted),
                    Inspection::Failed(error) => (error.clone(), colors.warning),
                    Inspection::Paths(paths) if paths.is_empty() => (
                        "No registered projects on this machine.".into(),
                        colors.muted,
                    ),
                    Inspection::Paths(paths) => (
                        format!("Registered projects · {}", paths.len()),
                        colors.accent,
                    ),
                };
                list = list.child(
                    ui::status("projects-status", status)
                        .text_sm()
                        .text_color(color),
                );
                if let Inspection::Paths(paths) = inspection {
                    for (index, path) in paths.iter().enumerate() {
                        list = list.child(
                            div()
                                .id(("machine-path", index))
                                .role(Role::Group)
                                .aria_label(path.clone())
                                .tab_index(0)
                                .border_1()
                                .border_color(gpui::transparent_black())
                                .focus_visible(|s| s.border_color(colors.accent))
                                .px_2()
                                .text_sm()
                                .whitespace_normal()
                                .child(path.clone())
                                .map(ui::group),
                        );
                    }
                }
            }
        } else {
            list = list
                .role(Role::Group)
                .aria_label(heading)
                .tab_index(0)
                .focus_visible(|s| s.border_color(colors.accent));
        }
        list.map(ui::group)
    }
}

impl Spark {
    pub(super) fn open_machines(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.disconnected
            || !(self.panel_is(Panel::Settings) || self.overview_visible() || self.chat_visible())
        {
            return;
        }
        self.enter_settings_panel(cx);
        self.machines = Some(Machines::default());
        self.picker_focus.focus(w, cx);
        self.refresh_machines(cx);
    }

    pub(super) fn back_from_machines(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(workspace) = self.mounted_workspace() {
            if w.has_active_dialog(cx) {
                return;
            }
            workspace.update(cx, |peer, cx| peer.suspend(cx));
        }
        if self
            .machines
            .as_mut()
            .is_some_and(|p| p.reader.take().is_some() || p.opening_peer.take().is_some())
        {
            self.picker_focus.focus(w, cx);
            self.refresh_machines(cx);
            self.resume_workspace(cx);
        } else if self
            .machines
            .as_mut()
            .and_then(|p| p.review.take())
            .is_some()
        {
            self.picker_focus.focus(w, cx);
            cx.notify();
        } else if self
            .machines
            .as_mut()
            .and_then(|p| p.sharing.take())
            .is_some()
        {
            self.picker_focus.focus(w, cx);
            self.refresh_machines(cx);
        } else {
            self.close_machines(w, cx);
        }
    }

    fn close_machines(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.machines = None;
        self.return_from_panel(w, cx);
    }

    fn machine_projects(&mut self, target: &Target, close: bool, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.machines else {
            return;
        };
        if self.disconnected || panel.listed(target).is_none() {
            return;
        }
        if close {
            if panel
                .projects
                .as_ref()
                .is_some_and(|p| *p.target == *target)
            {
                panel.projects = None;
                cx.notify();
            }
            return;
        }

        let api = self.api.clone();
        let target = Rc::new(target.clone());
        panel.projects = Some(Projects {
            target: target.clone(),
            inspection: Inspection::Loading,
            _read: cx.spawn(async move |this, cx| {
                let Target::Link { link, .. } = &*target else {
                    return;
                };
                let result = board::inspect_projects(&api, link, || target.verify(&api)).await;
                let _ = this.update(cx, |v, cx| {
                    // Even a new lookup of the same link owns a different request.
                    if let Some(p) = v
                        .machines
                        .as_mut()
                        .and_then(|panel| panel.projects.as_mut())
                        && Rc::ptr_eq(&p.target, &target)
                    {
                        p.inspection = match result {
                            Ok(paths) if paths.iter().any(|path| path.contains(formatting)) => {
                                Inspection::Failed("Invalid host project path.".into())
                            }
                            Ok(paths) => Inspection::Paths(paths),
                            Err(e) => Inspection::Failed(e.to_string()),
                        };
                        cx.notify();
                    }
                });
            }),
        });
        cx.notify();
    }

    fn review_change(&mut self, target: &Target, w: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.machines else {
            return;
        };
        let Some(row) = panel.listed(target).filter(|_| !self.disconnected) else {
            return;
        };
        let review = Review::Remove(Removal {
            target: target.clone(),
            description: format!("{} · {}", row.name, row.detail),
        });
        self.show_review(review, w, cx);
    }

    fn show_review(&mut self, review: Review, w: &mut Window, cx: &mut Context<Self>) {
        let panel = self.machines.as_mut().unwrap();
        panel.invite = None;
        panel.review = Some(Rc::new(review));
        panel.projects = None;
        self.machine_change = None;
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    fn confirm_change(&mut self, review: &Rc<Review>, w: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.machines else {
            return;
        };
        if self.disconnected
            || !panel.review.as_ref().is_some_and(|r| Rc::ptr_eq(r, review))
            || w.has_active_dialog(cx)
        {
            return;
        }
        let review = panel.review.take().unwrap();
        let api = self.api.clone();
        if let Some(page) = &mut panel.sharing {
            page.issued = None;
        } else {
            *panel = Machines {
                manual: panel.manual.take(),
                ..Machines::default()
            };
        }
        self.machine_change = Some(Change::Pending(match review.as_ref() {
            Review::Update(offer) => offer.pending(),
            Review::Sharing { enable, .. } => if *enable {
                "Starting sharing…"
            } else {
                "Stopping sharing…"
            }
            .into(),
            Review::Connect(invite) => format!("Connecting to {}…", invite.destination()),
            Review::Remove(removal) => {
                let pending = match removal.target {
                    Target::Grant(_) => "Revoking access…",
                    Target::Link { .. } => "Checking and removing saved link…",
                };
                format!("{pending} · {}", removal.description)
            }
        }));
        self.picker_focus.focus(w, cx);
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let outcome = match review.as_ref() {
                Review::Update(offer) => {
                    let outcome = offer.apply(&api, cx.background_executor()).await;
                    let _ = this.update_in(cx, |v, w, cx| v.finish_update(outcome, w, cx));
                    return;
                }
                Review::Remove(removal) => removal.submit(&api).await,
                Review::Connect(invite) => invite.submit(&api).await,
                Review::Sharing { server, enable } => sharing::change(&api, server, *enable).await,
            };
            let _ = this.update(cx, |v, cx| {
                if matches!(review.as_ref(), Review::Connect(_))
                    && matches!(outcome, Change::Confirmed(_))
                    && let Some(panel) = &mut v.machines
                {
                    panel.manual = None;
                }
                v.machine_change = Some(outcome);
                v.refresh_switcher(cx);
                v.refresh_machines(cx);
            });
        })
        .detach();
    }

    fn refresh_machines(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.machines else {
            return;
        };
        // No snapshot can straddle a submitted change, even on reopen.
        if matches!(self.machine_change, Some(Change::Pending(_))) {
            cx.notify();
            return;
        }
        panel.review = None;
        panel.invite = None;
        panel.projects = None;
        if let Some(sharing) = panel.sharing.as_mut() {
            sharing.refresh(&self.api, cx);
            return;
        }
        // The panel owns both tasks. Refresh or navigation cancels obsolete reads.
        let read = |request,
                    parse: fn(Value) -> Result<Snapshot>,
                    select: fn(&mut Machines) -> &mut Listing| {
            cx.spawn(async move |this, cx| {
                let result = api::json(request).await.and_then(parse).map_err(failure);
                let _ = this.update(cx, |v, cx| {
                    if let Some(panel) = &mut v.machines {
                        let list = select(panel);
                        list.read = None;
                        if v.api.remote.is_none()
                            && let Ok(snapshot) = &result
                            && snapshot.server.is_some()
                        {
                            v.switcher.set_links(snapshot.clone(), &v.api, cx);
                        }
                        list.result = Some(result);
                        cx.notify();
                    }
                });
            })
        };
        panel.links.read = Some(read(self.api.environment_links(), link_snapshot, |p| {
            &mut p.links
        }));
        panel.grants.read = Some(read(self.api.peer_tokens(), grants, |p| &mut p.grants));
        cx.notify();
    }

    pub(super) fn machines_panel(&mut self, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let invite = self.invite_form(w, cx);
        let local = self.api.remote.is_none();
        let colors = ui::colors(cx);
        let panel = self.machines.as_ref().unwrap();
        let pending = matches!(self.machine_change, Some(Change::Pending(_)));
        let note = if !local {
            "These links and permissions belong to the paired machine. The top bar shows links saved at home."
        } else if panel.sharing.is_some() {
            "Sharing lets other machines connect to this server on your network."
        } else {
            "Show projects asks one machine for its registered paths. Each pairing grants a separate permission."
        };
        let header = h_flex()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if !local {
                        format!("Machines · {}", self.machine_name())
                    } else if panel.sharing.is_some() {
                        "Network sharing".into()
                    } else {
                        "Machines".into()
                    }),
            )
            .when(panel.sharing.is_some() && panel.review.is_none(), |r| {
                r.child(colors.action_button(
                    "sharing-back".into(),
                    "Back",
                    "Back to machines",
                    false,
                    false,
                    cx.listener(|v, _, w, cx| v.back_from_machines(w, cx)),
                ))
            })
            .when_some(panel.invite_server(), |r, server| {
                r.child(copy_button("Copy ID", server, cx))
            })
            .when_some(panel.invite_server().filter(|_| local), |r, server| {
                let server = server.to_owned();
                r.child(colors.action_button(
                    "open-sharing".into(),
                    "Network sharing",
                    "Network sharing on this server",
                    false,
                    self.disconnected,
                    cx.listener(move |v, _, w, cx| v.open_sharing(&server, w, cx)),
                ))
            })
            .child(colors.action_button(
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
            .child(colors.action_button(
                "machines-close".into(),
                "Close",
                "Close machines",
                false,
                false,
                cx.listener(|v, _, w, cx| v.close_machines(w, cx)),
            ));
        let body = if let Some(review) = panel.review.clone() {
            let (verb, cancel, scope, question) = match review.as_ref() {
                Review::Update(offer) => offer.review(),
                Review::Sharing {
                    server,
                    enable: true,
                } => (
                    "Turn on sharing",
                    "Cancel sharing change",
                    "Paired machines have operator access. They can open projects, run tasks, manage chats and settings, and install signed updates and restart Spark on configured desktops. This saves the sharing setting.",
                    format!(
                        "Share this server (ID {}) on your network?",
                        server.escape_default()
                    ),
                ),
                Review::Sharing {
                    server,
                    enable: false,
                } => (
                    "Turn off sharing",
                    "Cancel sharing change",
                    "Network sharing connections will close. Saved permissions stay in place for the next time you turn sharing on.",
                    format!("Stop sharing this server (ID {})?", server.escape_default()),
                ),
                Review::Connect(invite) => (
                    "Connect",
                    "Cancel connection",
                    "This server will share its name and ID and gain access to projects and tasks on the other machine. Access is one-way. This replaces any saved link to that ID.",
                    format!(
                        "Connect this server (ID {}) to {}?",
                        invite.server.escape_default(),
                        invite.destination()
                    ),
                ),
                Review::Remove(removal) => {
                    let (verb, cancel, scope) = match removal.target {
                        Target::Grant(_) => (
                            "Revoke access",
                            "Cancel revocation",
                            "Only this permission will stop working. Other permissions and saved links stay in place.",
                        ),
                        Target::Link { .. } => (
                            "Remove saved link",
                            "Cancel removal",
                            "This server will forget the link. Work sent to that machine may pause. Permissions here and on the other machine stay in place.",
                        ),
                    };
                    (
                        verb,
                        cancel,
                        scope,
                        match &self.api.remote {
                            Some(peer) => format!(
                                "{verb} on {} for {}?",
                                peer.machine.escape_default(),
                                removal.description
                            ),
                            None => format!("{verb} for {}?", removal.description),
                        },
                    )
                }
            };
            let notes = match review.as_ref() {
                Review::Update(offer) => offer.notes.clone(),
                _ => None,
            };
            let controls = h_flex()
                .flex_wrap()
                .gap_2()
                .child(colors.action_button(
                    "cancel-change".into(),
                    "Cancel",
                    cancel,
                    false,
                    false,
                    cx.listener(|v, _, w, cx| v.back_from_machines(w, cx)),
                ))
                .child(colors.action_button(
                    "confirm-change".into(),
                    verb,
                    question.clone(),
                    false,
                    false,
                    cx.listener(move |v, _, w, cx| v.confirm_change(&review, w, cx)),
                ));
            colors
                .card()
                .gap_3()
                .child(ui::status("change-review", question).text_color(colors.warning))
                .when_some(notes, |card, notes| {
                    card.child(div().text_sm().child(gpui::text!(notes)))
                })
                .child(ui::status("change-scope", scope).text_sm())
                .child(controls)
        } else {
            v_flex()
                .gap_3()
                .when_some(self.machine_change.as_ref(), |body, status| {
                    let (text, color) = match status {
                        Change::Pending(text) => (text, colors.muted),
                        Change::Confirmed(text) => (text, colors.accent),
                        Change::Unconfirmed(text) => (text, colors.warning),
                    };
                    body.child(
                        ui::status("change-status", text.clone())
                            .text_sm()
                            .text_color(color),
                    )
                })
                .when(!pending, |body| {
                    if let Some(sharing) = &panel.sharing {
                        return body.child(sharing.render(cx));
                    }
                    #[cfg(all(not(target_family = "wasm"), feature = "desktop"))]
                    let body = body.when(
                        self.api.sharing.is_some() && desktop::supports_updates(),
                        |body| {
                            body.child(colors.action_button(
                                "local-update".into(),
                                format!(
                                    "Check this desktop for updates · {}",
                                    spark_http::SPARK_VERSION
                                ),
                                format!(
                                    "Check this desktop for updates · {}",
                                    spark_http::SPARK_VERSION
                                ),
                                false,
                                self.disconnected,
                                cx.listener(|v, _, w, cx| {
                                    v.check_desktop(update::Desktop::Here, w, cx)
                                }),
                            ))
                        },
                    );
                    body.when_some(panel.links.server_lines(), |body, mut lines| {
                        lines.insert(0, self.machine_name());
                        body.child(colors.section("This server", lines))
                    })
                    .children(invite)
                    .child(panel.links.render(
                        "Saved links from this server",
                        "No saved links.",
                        panel.projects.as_ref(),
                        local,
                        cx,
                    ))
                    .child(panel.grants.render(
                        "Permissions to access this server",
                        "No current permissions.",
                        None,
                        local,
                        cx,
                    ))
                })
        };
        v_flex()
            .id("machines")
            .bg(colors.workspace)
            .text_color(colors.fg)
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
                    .child(
                        ui::status("machines-note", note)
                            .text_xs()
                            .text_color(colors.muted),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .max_w(px(760.))
                    .flex_1()
                    .min_h_0()
                    .child(body)
                    .overflow_y_scrollbar()
                    .id(if panel.review.is_some() {
                        "change-scroll"
                    } else if panel.sharing.is_some() {
                        "sharing-scroll"
                    } else {
                        "machines-scroll"
                    }),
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
        .unwrap().rows;
        assert_eq!(
            rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            [r"North\u{a}Desk", r"North\u{a}Desk", "Unnamed machine"]
        );
        assert_eq!(
            rows[0].detail,
            "Permission 1 · Granted 2026-01-31 09:05:12 UTC"
        );
        assert_ne!(rows[0].detail, rows[1].detail);
        assert!(rows[1].target == Some(Target::Grant("b".into())));
        let mut first = grant("a", "North\nDesk");
        first["revoked_at"] = json!("2026-02-01T00:00:00Z");
        let refreshed = grants(json!({"tokens":[grant("b","North\nDesk"),first]}))
            .unwrap()
            .rows;
        assert_eq!(refreshed[0].detail, rows[1].detail);
        assert!(grants(json!({"tokens":[revoked]})).unwrap().rows.is_empty());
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
        let rows = grants(json!({"tokens":[current]})).unwrap().rows;
        assert_eq!(rows[0].badge, "Current connection");
        assert!(rows[0].target.is_none());
        current.as_object_mut().unwrap().remove("is_current");
        assert!(grants(json!({"tokens":[current]})).is_err());
        for id in [".", "..", "", "a\nb"] {
            assert!(grants(json!({"tokens":[grant(id,"Desk")]})).is_err());
        }
    }

    #[test]
    fn revocation_requires_a_positive_receipt_for_the_selected_grant() {
        let review = Removal {
            target: Target::Grant("selected".into()),
            description: "Desk".into(),
        };
        let request = Api::offline()
            .revoke_peer_token("selected")
            .build()
            .unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.url().path(), "/environment/tokens/selected/revoke");
        assert!(matches!(
            review.outcome(Ok(json!({"token_id":"selected","revoked":true}))),
            Change::Confirmed(_)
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
            Change::Unconfirmed(msg) if msg == "Server rejected revocation · Desk."
        ));
        for result in [
            Ok(json!({"token_id":"other","revoked":true})),
            Ok(json!({"token_id":"selected","revoked":false})),
            Ok(json!({"token_id":"selected"})),
            Err(anyhow::anyhow!("selected")),
            http_error(reqwest::StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            assert!(matches!(review.outcome(result), Change::Unconfirmed(msg)
                    if msg.starts_with("Revocation unconfirmed") && !msg.contains("selected")));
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
                v.review_change(&Target::Grant("a".into()), w, cx);
                assert!(v.machines.as_ref().unwrap().review.is_none());
                v.machines.as_mut().unwrap().grants.read = None;
                v.machine_change = Some(Change::Confirmed("Desk".into()));
                v.review_change(&Target::Grant("a".into()), w, cx);
                let cancelled = v.machines.as_ref().unwrap().review.clone().unwrap();
                v.back_from_machines(w, cx);
                assert!(v.machine_change.is_none());
                v.review_change(&Target::Grant("b".into()), w, cx);
                v.confirm_change(&cancelled, w, cx);
                assert!(v.machine_change.is_none());
                let review = v.machines.as_ref().unwrap().review.clone().unwrap();
                v.refresh_machines(cx);
                v.confirm_change(&review, w, cx);
                assert!(v.machine_change.is_none());
                let snapshot =
                    link_snapshot(json!({"environment_id":"here","links":[link("a","Desk")]}))
                        .unwrap();
                let target = snapshot.rows[0].target.clone().unwrap();
                let panel = v.machines.as_mut().unwrap();
                panel.links.result = Some(Ok(snapshot));
                v.review_change(&target, w, cx);
                assert!(v.machines.as_ref().unwrap().review.is_none());
                v.machines.as_mut().unwrap().links.read = None;
                v.review_change(&target, w, cx);
                let old = v.machines.as_ref().unwrap().review.clone().unwrap();
                v.back_from_machines(w, cx);
                v.review_change(&target, w, cx);
                v.confirm_change(&old, w, cx);
                assert!(v.machine_change.is_none());
                assert!(v.machines.as_ref().unwrap().review.is_some());

                v.machine_change = Some(Change::Pending("Desk".into()));
                v.open_overview(w, cx);
                v.open_machines(w, cx);
                assert!(v.machines.as_ref().unwrap().grants.read.is_none());
                assert!(v.machines.as_ref().unwrap().links.read.is_none());
                assert!(matches!(v.machine_change, Some(Change::Pending(_))));
                v.machine_change = Some(Change::Unconfirmed("Desk".into()));
                v.refresh_machines(cx);
                assert!(v.machines.as_ref().unwrap().grants.read.is_some());
                assert!(v.machines.as_ref().unwrap().links.read.is_some());
            });
        });
    }

    fn link(id: &str, label: &str) -> Value {
        json!({"environment_id":id,"label":label,
            "origin":"https://example.test","cert_sha256":"a".repeat(64),"created_at":"2026-01-31T09:05:12Z"})
    }

    #[test]
    fn removal_checks_the_whole_link_and_server_before_deleting_by_id() {
        let data = json!({"environment_id":"here","links":[link("east","Desk"),link("lab/a","")]});
        let review = Removal {
            target: links(data.clone()).unwrap().pop().unwrap().target.unwrap(),
            description: "Lab".into(),
        };
        assert!(review.target.still_listed(Ok(data.clone())));
        assert!(!review.target.still_listed(Err(anyhow::anyhow!("offline"))));
        for (path, value) in [
            ("/environment_id", json!("elsewhere")),
            ("/links/1/environment_id", json!("west")),
            ("/links/1/label", json!("lab/a")),
            ("/links/1/origin", json!("https://other.test")),
            ("/links/1/cert_sha256", json!("b".repeat(64))),
            ("/links/1/created_at", json!("2026-01-31T09:05:12.123Z")),
            ("/links/0", link("lab/a", "")),
            ("/links", json!([])),
        ] {
            let mut changed = data.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert!(!review.target.still_listed(Ok(changed)), "{path}");
        }
        for id in ["", "here", " a"] {
            assert!(links(json!({"environment_id":"here","links":[link(id,"Desk")]})).is_err());
        }
        let req = Api::offline().remove_link("lab/a").build().unwrap();
        assert_eq!(req.method(), reqwest::Method::DELETE);
        assert_eq!(req.url().path(), "/environments/links/lab%2Fa");
        assert!(matches!(
            review.outcome(Ok(json!({"environment_id":"lab/a","removed":true}))),
            Change::Confirmed(_)
        ));
        for result in [
            Ok(json!({"environment_id":"east","removed":true})),
            Ok(json!({"environment_id":"lab/a","removed":false})),
            Ok(json!({"environment_id":"lab/a"})),
            Err(anyhow::anyhow!("secret")),
        ] {
            assert!(matches!(review.outcome(result), Change::Unconfirmed(msg)
                if msg.starts_with("Removal unconfirmed") && !msg.contains("secret")));
        }
    }

    #[gpui::test]
    fn cancelling_the_reader_keeps_local_inputs_and_resumes_the_local_chat(
        cx: &mut gpui::TestAppContext,
    ) {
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
                    let saved = || {
                        link_snapshot(
                            json!({"environment_id":"here","links":[link("west","Desk")]}),
                        )
                        .unwrap()
                    };
                    let target = saved().rows[0].target.clone().unwrap();
                    // Return before the first summary must leave Machines available.
                    v.open_machines(w, cx);
                    let panel = v.machines.as_mut().unwrap();
                    panel.links.result = Some(Ok(saved()));
                    panel.links.read = None;
                    v.switch_machine(&target, w, cx);
                    assert!(v.machine_reader(cx).is_some());
                    v.back_from_machines(w, cx);
                    assert!(v.live.is_some() && v.summary_generation.is_none());
                    assert_eq!(v.visible_panel(), Panel::Machines);

                    v.chats.insert(
                        "a".into(),
                        Chat {
                            scope: "workspace".into(),
                            project_path: "/Atlas".into(),
                            handle: "hill".into(),
                            created_at: "today".into(),
                            metadata: ChatMetadata {
                                revision: 1,
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                    );
                    v.summary_generation = Some("local".into());
                    v.select("a".into(), w, cx);
                    v.summary_revision = 107;
                    let frame = json!({
                        "type": "conversation.window",
                        "resource": {"id": "a"},
                        "project_path": "/Atlas",
                        "payload": {
                            "generation": "local", "watermark": "87", "older_cursor": "more",
                            "rows": [
                                {"kind": "conversation", "id": "a", "conversation_id": "a",
                                 "revision": "87", "deleted": false,
                                 "payload": {"project_path": "/Atlas", "handle": "hill"}},
                                {"kind": "turn", "id": "t", "conversation_id": "a",
                                 "revision": "82", "position": "1", "deleted": false,
                                 "payload": {"id": "t", "role": "user", "content": "First note"}}
                            ]
                        }
                    });
                    v.receive(frame, w, cx).unwrap();
                    v.overview.summaries = true;
                    v.composer.update(cx, |s, cx| s.set_value("Unsent", w, cx));
                    v.open_instructions(w, cx);
                    let edit = v.instructions_editor().unwrap().1.input.clone();
                    edit.update(cx, |s, cx| s.set_value("Work in progress", w, cx));
                    v.open_overview(w, cx);
                    v.open_machines(w, cx);
                    v.machines.as_mut().unwrap().links.result = Some(Ok(saved()));
                    v.switch_machine(&target, w, cx);
                    assert!(v.machine_reader(cx).is_none());
                    let epoch = v.chat_epoch;
                    v.older = Some(Task::ready(()));
                    v.history.thinking.elapsed = Some(Duration::from_secs(7));
                    v.sync_progress(cx);
                    assert!(v.thinking_clock.is_some());
                    v.machines.as_mut().unwrap().links.read = None;
                    v.switch_machine(&target, w, cx);
                    assert!(
                        v.machine_reader(cx).is_some() && v.live.is_none() && !v.chat_visible()
                    );
                    v.back_from_machines(w, cx);
                    assert!(v.live.is_some() && v.machine_reader(cx).is_none());
                    assert!(v.history_syncing && v.awaiting_live_sync);
                    assert!(v.history.thinking.elapsed.is_none() && v.thinking_clock.is_none());
                    assert!(v.older.is_some());
                    assert_eq!(v.chat_epoch, epoch);
                    assert_eq!(v.summary_revision, 107);
                    assert_eq!(v.history.cursor_revision, Some(87));
                    assert_eq!(v.history.before.as_deref(), Some("more"));
                    assert_eq!(v.history.ordered_turns()[0]["content"], "First note");
                    let unchanged = json!({
                        "type": "conversation.changes", "resource": {"id": "a"},
                        "payload": {"generation": "local", "watermark": "107", "rows": []}
                    });
                    v.receive(unchanged, w, cx).unwrap();
                    assert!(v.history_ready());
                    assert_eq!(v.history.cursor_revision, Some(107));
                    // A later catch-up reset on this same chat must request a fresh window.
                    v.machines.as_mut().unwrap().links.read = None;
                    v.switch_machine(&target, w, cx);
                    v.back_from_machines(w, cx);
                    let reset = json!({
                        "type": "conversation.reset", "resource": {"id": "a"},
                        "payload": {"generation": "local", "reason": "catchup_limit"}
                    });
                    v.receive(reset, w, cx).unwrap();
                    assert!(v.live.is_some() && !v.history.loaded() && !v.disconnected);
                    // A history from another generation cannot back a fresh window.
                    v.history.generation = Some("old".into());
                    v.history.cursor_revision = Some(42);
                    v.machines.as_mut().unwrap().links.read = None;
                    v.switch_machine(&target, w, cx);
                    v.back_from_machines(w, cx);
                    assert!(!v.history.loaded() && !v.history_syncing);
                    v.live = None;
                    v.machines = None;
                    assert_eq!(v.summary_generation.as_deref(), Some("local"));
                    assert_eq!(v.active.as_deref(), Some("a"));
                    assert_eq!(v.composer.read(cx).value(), "Unsent");
                    assert_eq!(
                        v.drafts["a"]
                            .instructions
                            .as_ref()
                            .unwrap()
                            .input
                            .read(cx)
                            .value(),
                        "Work in progress"
                    );
                });
            })
            .unwrap();
    }

    #[gpui::test]
    fn project_lookups_belong_to_one_open_link(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                v.live = None;
                v.drafts.entry("draft".into()).or_default().text = "Unsent".into();
                let data =
                    json!({"environment_id":"here","links":[link("a","Desk"), link("b","Desk")]});
                let snapshot = link_snapshot(data).unwrap();
                let first = snapshot.rows[0].target.clone().unwrap();
                let second = snapshot.rows[1].target.clone().unwrap();
                v.open_machines(w, cx);
                let panel = v.machines.as_mut().unwrap();
                assert!(panel.projects.is_none());
                panel.links.result = Some(Ok(snapshot));
                v.machine_projects(&first, false, cx);
                assert!(v.machines.as_ref().unwrap().projects.is_none());
                v.machines.as_mut().unwrap().links.read = None;
                v.machine_projects(&first, false, cx);
                v.machine_projects(&second, false, cx);
                v.machine_projects(&first, true, cx);
                let lookup = v.machines.as_ref().unwrap().projects.as_ref().unwrap();
                assert!(
                    *lookup.target == second && matches!(lookup.inspection, Inspection::Loading)
                );
                v.machine_projects(&second, true, cx);
                assert!(v.machines.as_ref().unwrap().projects.is_none());
                v.machine_projects(&second, false, cx);
                v.review_change(&second, w, cx);
                v.machine_projects(&first, false, cx);
                assert!(v.machines.as_ref().unwrap().projects.is_none());
                v.back_from_machines(w, cx);
                v.machine_projects(&first, false, cx);
                v.refresh_machines(cx);
                assert!(v.machines.as_ref().unwrap().projects.is_none());
                assert!(v.machine_change.is_none());
                assert_eq!(v.drafts["draft"].text, "Unsent");
            });
        });
    }

    #[test]
    fn unaddressable_ids_only_disable_their_own_removal() {
        for id in [".", "..", "a\nb"] {
            let data = json!({"environment_id":"here","links":[link(id,"Desk"),link("ab","Desk")]});
            let rows = links(data.clone()).unwrap();
            assert!(rows[0].target.is_none());
            assert!(rows[0].detail.contains("Cannot remove"));
            let review = Removal {
                target: rows[1].target.clone().unwrap(),
                description: "Desk".into(),
            };
            assert!(review.target.still_listed(Ok(data)));
        }
    }

    #[test]
    fn server_id_tracks_the_last_valid_list_even_without_links() {
        let mut list = Listing::default();
        for peers in [vec![], vec![link("west", "Desk")]] {
            let data = json!({"environment_id":"here\u{202e}\\", "links":peers});
            list.result = Some(Ok(link_snapshot(data).unwrap()));
            let lines = list.server_lines().unwrap();
            assert_eq!(lines[0], r"Environment ID here\u{202e}\\");
            assert_eq!(
                lines.iter().any(|s| s.contains("pairing code")),
                peers.is_empty()
            );
            list.read = Some(Task::ready(()));
            assert_eq!(
                list.server_lines().unwrap()[0],
                r"Last shown ID here\u{202e}\\"
            );
            list.read = None;
        }
        for data in [
            json!({"environment_id":"..", "links":[]}),
            json!({"environment_id":"here", "links":[link("here","Desk")]}),
        ] {
            list.result = Some(link_snapshot(data).map_err(failure));
            assert!(list.server_lines().is_none());
        }
    }

    #[test]
    fn board_names_require_a_matching_local_or_saved_machine() {
        let mut switcher = Switcher {
            links: Some(
                link_snapshot(
                    json!({"environment_id":"here","links":[link("east","Desk"),link("north","")]}),
                )
                .unwrap(),
            ),
            local: Some(("here".into(), "Studio".into())),
            ..Default::default()
        };
        assert_eq!(switcher.name("here"), "Studio");
        assert_eq!(switcher.name("east"), "Desk");
        assert_eq!(switcher.name("north"), "north");
        assert_eq!(switcher.name("unknown"), "unknown");
        switcher.local = Some(("previous".into(), "Old name".into()));
        assert_eq!(switcher.name("previous"), "previous");
    }

    #[test]
    fn saved_links_distinguish_matching_labels_without_showing_addresses() {
        let rows = links(json!({
            "environment_id":"here",
            "links":[link("east","Desk"),link("east\u{200d}","Desk"),link("north","")]
        }))
        .unwrap();
        assert_eq!(rows[0].name, "Desk");
        assert_eq!(rows[0].badge, "Saved");
        assert_eq!(rows[0].detail, "ID east · Added 2026-01-31 09:05:12 UTC");
        assert!(rows[1].detail.starts_with(r"ID east\u{200d}"));
        assert_eq!(rows[2].name, "Unnamed machine");
        assert_eq!(rows[2].detail, "ID north · Added 2026-01-31 09:05:12 UTC");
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
