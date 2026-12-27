//! Preview-only preferences. Both controls replace the same revisioned section.
use super::{Api, Spark, api, sidebar};
use gpui::{Context, Task};
use serde::Deserialize;
use serde_json::{Value, json};
use spark_common::settings::ClientPreferences;

#[cfg(not(target_family = "wasm"))]
fn identity(api: &Api) -> Option<String> {
    let file = api.home.as_ref()?.join("gpui-client-id");
    let id = spark_storage::settings::load_or_create_client_identity(&file).ok()?;
    Some(format!("gpui-desktop-{}", suffix(&id, "desktop-")?))
}

#[cfg(target_family = "wasm")]
fn identity(_: &Api) -> Option<String> {
    const KEY: &str = "spark.gpui.client_id";
    let storage = web_sys::window()?.local_storage().ok()??;
    if storage.get_item(KEY).ok()?.is_none() {
        let id = format!("gpui-browser-{}", uuid::Uuid::new_v4().simple());
        storage.set_item(KEY, &id).ok()?;
    }
    let id = storage.get_item(KEY).ok()??;
    suffix(&id, "gpui-browser-")?;
    Some(id)
}

fn suffix<'a>(id: &'a str, prefix: &str) -> Option<&'a str> {
    let tail = id.strip_prefix(prefix)?;
    (tail.len() == 32 && tail.bytes().all(|c| c.is_ascii_hexdigit())).then_some(tail)
}

#[derive(Deserialize, PartialEq)]
struct Preferences {
    revision: String,
    stored: ClientPreferences,
}

impl Preferences {
    fn read(data: Value, client: &str) -> Option<Self> {
        let p = &data["preferences"];
        let view: Self = serde_json::from_value(p.clone()).ok()?;
        // The API replaces the entire section. Reject incomplete or lossy snapshots.
        (p["scope"] == "client"
            && p["client_id"] == client
            && !view.revision.is_empty()
            && view.stored.validate().is_ok()
            && json!(view.stored) == p["stored"]
            && p["effective"]["show_thinking"] == view.stored.show_thinking.unwrap_or(true)
            && p["effective"].get("chat_project_order") == Some(&p["stored"]["chat_project_order"]))
        .then_some(view)
    }
}

#[derive(Default)]
pub(super) struct State {
    client: Option<String>,
    view: Option<Preferences>,
    reading: Option<Task<()>>,
    pub saving: bool,
    pub moved: Option<(gpui::FocusHandle, String)>,
    receipt: Option<Result<Preferences, &'static str>>,
    show: bool,
    pub keys: Vec<String>,
    pub epoch: u64,
    pub notice: Option<&'static str>,
}

impl State {
    pub fn busy(&self) -> bool {
        self.saving || self.reading.is_some()
    }

    pub fn new(api: &Api) -> Self {
        Self {
            client: identity(api),
            ..Default::default()
        }
    }
}

impl Spark {
    pub(super) fn can_reorder(&self) -> bool {
        self.can_create() && self.preferences.view.is_some() && !self.preferences.busy()
    }

    fn sync_thinking(&self, cx: &mut Context<Self>) {
        let prefs = &self.preferences;
        self.transcript.update(cx, |t, cx| {
            t.set_show_thinking(prefs.show, prefs.busy(), cx)
        });
    }

    pub(super) fn toggle_thinking(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.preferences.busy() || show == self.preferences.show || !self.chat_visible() {
            return;
        }
        if let Some(view) = &self.preferences.view {
            let mut desired = view.stored.clone();
            desired.show_thinking = Some(show);
            self.save_preferences(desired, cx);
        } else {
            // Without a trusted revision this is only a local display choice.
            self.preferences.show = show;
            self.sync_thinking(cx);
        }
    }

    pub(super) fn load_preferences(&mut self, cx: &mut Context<Self>) {
        self.preferences.epoch += 1;
        // The server also announces our own write. Always read back after PATCH.
        if self.preferences.saving {
            return;
        }
        let Some(client) = self.preferences.client.clone() else {
            self.preferences.notice =
                Some("No preview identity. Thinking changes last this session. Order unavailable.");
            self.sync_thinking(cx);
            return;
        };
        let request = self.api.settings(None).query(&[("client_id", &client)]);
        self.preferences.reading = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request)
                .await
                .ok()
                .and_then(|data| Preferences::read(data, &client));
            this.update(cx, |v, cx| {
                let prefs = &mut v.preferences;
                prefs.reading = None;
                let unchanged = prefs.view == result;
                prefs.view = result;
                prefs.notice = if let Some(view) = &prefs.view {
                    prefs.keys = view.stored.chat_project_order.clone().unwrap_or_default();
                    prefs.show = view.stored.show_thinking.unwrap_or(true);
                    match prefs.receipt.take() {
                        Some(Ok(saved)) if saved != *view => {
                            Some("Preferences changed again. Check current settings.")
                        }
                        Some(Err(message)) => Some(message),
                        // Other preview clients also broadcast settings changes.
                        // An unrelated reload must not erase a save warning.
                        None if unchanged => prefs.notice,
                        _ => None,
                    }
                } else if prefs.receipt.is_some() {
                    Some("Save unconfirmed. Thinking changes are local. Refresh Overview.")
                } else {
                    Some("Preferences unavailable. Thinking changes are local. Refresh Overview.")
                };
                v.sync_thinking(cx);
                cx.notify();
            })
            .ok();
        }));
        self.sync_thinking(cx);
    }

    pub(super) fn reorder_projects(
        &mut self,
        epoch: u64,
        from: usize,
        to: usize,
        focus: Option<gpui::FocusHandle>,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.preferences.epoch || !self.can_reorder() {
            return;
        }
        let ordered = sidebar::order_projects_with(&self.projects, &self.preferences.keys);
        let Some(keys) = sidebar::move_project(&ordered, from, to) else {
            return;
        };
        let Some(view) = &self.preferences.view else {
            return;
        };
        let mut desired = view.stored.clone();
        desired.chat_project_order = Some(keys);
        self.preferences.moved = focus.map(|f| (f, ordered[from].project_path.clone()));
        self.save_preferences(desired, cx);
    }

    fn save_preferences(&mut self, desired: ClientPreferences, cx: &mut Context<Self>) {
        let prefs = &mut self.preferences;
        let (Some(client), Some(view)) = (prefs.client.clone(), &prefs.view) else {
            return;
        };
        let moving = desired.chat_project_order != view.stored.chat_project_order;
        let revision = view.revision.clone();
        let api = self.api.clone();
        prefs.epoch += 1;
        let ordered_projects = moving.then(|| self.projects.clone());
        prefs.saving = true;
        prefs.notice = Some(if moving {
            "Saving project order…"
        } else {
            "Saving thinking preference…"
        });
        self.sync_thinking(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            // A refresh or chat switch can change the drag epoch after drop.
            // Only a change in the actual list invalidates a submitted move.
            let current = if let Some(expected) = ordered_projects {
                api.list_projects()
                    .await
                    .is_ok_and(|projects| projects == expected)
                    && this
                        .read_with(cx, |v, _| !v.disconnected && v.projects == expected)
                        .unwrap_or(false)
            } else {
                true
            };
            let receipt = if !current {
                Err("Order not saved. Check projects.")
            } else if identity(&api).as_ref() != Some(&client) {
                Err("Preview identity changed. Reopen Spark.")
            } else {
                let patch = json!({
                    "section": "client_preferences",
                    "expected_revision": revision,
                    "value": {"client_id": client, "preferences": desired}
                });
                api::json(api.patch_settings(patch))
                    .await
                    .ok()
                    .and_then(|data| Preferences::read(data, &client))
                    .filter(|saved| saved.revision != revision && saved.stored == desired)
                    .ok_or(if moving {
                        "Order not confirmed. Check the list."
                    } else {
                        "Thinking preference not confirmed. Check the toggle."
                    })
            };
            this.update(cx, |v, cx| {
                v.preferences.saving = false;
                if !current {
                    v.load_projects(cx);
                }
                v.preferences.receipt = Some(receipt);
                v.load_preferences(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_replacement_requires_a_complete_matching_snapshot() {
        let stored = ClientPreferences {
            editor_sidebar_width: Some(385),
            ..Default::default()
        };
        let mut data = json!({"preferences":{
            "scope":"client", "client_id":"gpui-example", "revision":"r1",
            "stored":stored, "effective":{"chat_project_order":null,"show_thinking":true}
        }});
        let read = |v: &Value| Preferences::read(v.clone(), "gpui-example");
        assert_eq!(read(&data).unwrap().stored, stored);
        assert!(Preferences::read(data.clone(), "other").is_none());
        for (field, bad) in [
            ("scope", json!("workspace")),
            ("revision", json!("")),
            (
                "effective",
                json!({"chat_project_order":["old"],"show_thinking":true}),
            ),
            (
                "effective",
                json!({"chat_project_order":null,"show_thinking":false}),
            ),
            ("stored", json!({"show_thinking":false})),
        ] {
            let mut invalid = data.clone();
            invalid["preferences"][field] = bad;
            assert!(read(&invalid).is_none());
        }
        let key = r#"["/Lake","timestamp"]"#;
        for field in ["stored", "effective"] {
            data["preferences"][field]["chat_project_order"] = json!([key]);
            data["preferences"][field]["show_thinking"] = json!(false);
        }
        let saved = read(&data).unwrap().stored;
        assert_eq!(saved.show_thinking, Some(false));
        assert_eq!(saved.chat_project_order.unwrap(), [key]);
        data["preferences"]["stored"]["future"] = json!(true);
        assert!(read(&data).is_none());
    }
}
