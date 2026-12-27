//! Only the sidebar uses this preview client's project order.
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
            && p["effective"].get("chat_project_order") == Some(&p["stored"]["chat_project_order"]))
        .then_some(view)
    }
}

#[derive(Default)]
pub(super) struct Order {
    client: Option<String>,
    view: Option<Preferences>,
    reading: Option<Task<()>>,
    saving: bool,
    pub moved: Option<(gpui::FocusHandle, String)>,
    receipt: Option<Result<Preferences, &'static str>>,
    pub keys: Vec<String>,
    pub epoch: u64,
    pub notice: Option<&'static str>,
}

const UNCONFIRMED: &str = "Order not confirmed. Check the list.";

impl Order {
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
        self.can_create() && self.order.view.is_some() && !self.order.busy()
    }

    pub(super) fn load_order(&mut self, cx: &mut Context<Self>) {
        self.order.epoch += 1;
        // The server also announces our own write. Always read back after PATCH.
        if self.order.saving {
            return;
        }
        let Some(client) = self.order.client.clone() else {
            self.order.notice = Some("No preview identity. Project order unavailable.");
            return;
        };
        let request = self.api.settings(None).query(&[("client_id", &client)]);
        self.order.reading = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request)
                .await
                .ok()
                .and_then(|data| Preferences::read(data, &client));
            this.update(cx, |v, cx| {
                let order = &mut v.order;
                order.reading = None;
                order.view = result;
                if let Some(view) = &mut order.view {
                    order.notice = match order.receipt.take() {
                        Some(Ok(saved)) if saved != *view => {
                            Some("Order changed again. Check the list.")
                        }
                        Some(Err(message)) => Some(message),
                        _ => None,
                    };
                    order.keys = view.stored.chat_project_order.take().unwrap_or_default();
                } else {
                    order.notice = Some("Order unavailable. Refresh Overview.");
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(super) fn reorder_projects(
        &mut self,
        epoch: u64,
        from: usize,
        to: usize,
        focus: Option<gpui::FocusHandle>,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.order.epoch || !self.can_reorder() {
            return;
        }
        let ordered = sidebar::order_projects_with(&self.projects, &self.order.keys);
        let Some(keys) = sidebar::move_project(&ordered, from, to) else {
            return;
        };
        let (Some(client), Some(view)) = (self.order.client.clone(), &self.order.view) else {
            return;
        };
        let mut desired = view.stored.clone();
        desired.chat_project_order = Some(keys);
        let revision = view.revision.clone();
        let api = self.api.clone();
        self.order.epoch += 1;
        let epoch = self.order.epoch;
        self.order.moved = focus.map(|f| (f, ordered[from].project_path.clone()));
        self.order.saving = true;
        self.order.notice = Some("Saving project order…");
        cx.notify();
        cx.spawn(async move |this, cx| {
            let projects = api.list_projects().await;
            let current = this
                .update(cx, |v, _| {
                    v.order.epoch == epoch
                        && v.can_create()
                        && projects.is_ok_and(|p| p == v.projects)
                        && identity(&v.api).as_ref() == Some(&client)
                })
                .unwrap_or(false);
            let receipt = if current {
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
                    .ok_or(UNCONFIRMED)
            } else {
                Err("Order not saved. Check projects.")
            };
            this.update(cx, |v, cx| {
                v.order.saving = false;
                if !current {
                    v.load_projects(cx);
                }
                v.order.receipt = Some(receipt);
                v.load_order(cx);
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
            show_thinking: Some(false),
            editor_sidebar_width: Some(385),
            ..Default::default()
        };
        let mut data = json!({"preferences":{
            "scope":"client", "client_id":"gpui-example", "revision":"r1",
            "stored":stored, "effective":{"chat_project_order":null}
        }});
        let read = |v: &Value| Preferences::read(v.clone(), "gpui-example");
        assert_eq!(read(&data).unwrap().stored, stored);
        assert!(Preferences::read(data.clone(), "other").is_none());
        for (field, bad) in [
            ("scope", json!("workspace")),
            ("revision", json!("")),
            ("effective", json!({"chat_project_order":["old"]})),
            ("stored", json!({"show_thinking":false})),
        ] {
            let mut invalid = data.clone();
            invalid["preferences"][field] = bad;
            assert!(read(&invalid).is_none());
        }
        data["preferences"]["stored"]["future"] = json!(true);
        assert!(read(&data).is_none());
    }
}
