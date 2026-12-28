//! Preview-only preferences. All controls replace the same revisioned section.
use super::{Api, Spark, api, sidebar};
use gpui::{App, Context, Task, WindowAppearance};
use gpui_component::{Theme, ThemeMode};
use serde::Deserialize;
use serde_json::{Value, json};
use spark_common::settings::{Appearance, ClientPreferences};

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
            && p["effective"]["appearance"]
                == json!(view.stored.appearance.clone().unwrap_or_default())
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
    // Keep the last confirmed display choices if a refresh invalidates the revision.
    appearance: Option<Appearance>,
    show: bool,
    pub keys: Vec<String>,
    pub epoch: u64,
    pub notice: Option<&'static str>,
}

impl State {
    pub fn appearance(&self) -> &Appearance {
        // The API reports System for null. Only an explicit System follows the OS.
        self.appearance.as_ref().unwrap_or(&Appearance::Dark)
    }

    pub fn busy(&self) -> bool {
        self.saving || self.reading.is_some()
    }

    pub fn new(api: &Api) -> Self {
        Self {
            client: api.remote.is_none().then(|| identity(api)).flatten(),
            // A paired view uses the unset default. Home waits for saved preferences.
            show: api.remote.is_some(),
            ..Default::default()
        }
    }

    pub fn sync_appearance(&self, system: WindowAppearance, cx: &mut App) {
        let mode = match self.appearance() {
            Appearance::Light => ThemeMode::Light,
            Appearance::Dark => ThemeMode::Dark,
            Appearance::System => system.into(),
        };
        if Theme::global(cx).mode != mode {
            Theme::change(mode, None, cx);
        }
    }
}

impl Spark {
    pub(super) fn can_choose_appearance(&self) -> bool {
        self.overview_visible()
            && !self.overview.choosing
            && !self.disconnected
            && self.preferences.view.is_some()
            && !self.preferences.busy()
    }

    pub(super) fn choose_appearance(&mut self, choice: Appearance, cx: &mut Context<Self>) {
        if self.can_choose_appearance()
            && let Some(view) = &self.preferences.view
            && view.stored.appearance.as_ref() != Some(&choice)
        {
            let mut desired = view.stored.clone();
            desired.appearance = Some(choice);
            self.save_preferences(desired, cx);
        }
    }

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
            self.preferences.notice = self.api.remote.is_none().then_some(
                "No preview identity. Thinking is local. Order and appearance unavailable.",
            );
            self.sync_thinking(cx);
            return;
        };
        let request = self.api.settings(None).query(&[("client_id", &client)]);
        self.preferences.reading = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request)
                .await
                .ok()
                .and_then(|data| Preferences::read(data, &client));
            this.update_in(cx, |v, window, cx| {
                let prefs = &mut v.preferences;
                prefs.reading = None;
                let unchanged = prefs.view == result;
                prefs.view = result;
                prefs.notice = if let Some(view) = &prefs.view {
                    prefs.keys = view.stored.chat_project_order.clone().unwrap_or_default();
                    prefs.appearance = view.stored.appearance.clone();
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
                prefs.sync_appearance(window.appearance(), cx);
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
        let appearance = desired.appearance != view.stored.appearance;
        let revision = view.revision.clone();
        let api = self.api.clone();
        prefs.epoch += 1;
        let ordered_projects = moving.then(|| self.projects.clone());
        prefs.saving = true;
        prefs.notice = Some(if moving {
            "Saving project order…"
        } else if appearance {
            "Saving appearance…"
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
                let result = api::json(api.patch_settings(patch)).await;
                let status = result
                    .as_ref()
                    .err()
                    .and_then(api::http_error)
                    .map(|e| e.status.as_u16());
                let message = match status {
                    Some(409) => "Preferences changed. Change not saved. Check current settings.",
                    Some(400 | 401 | 403 | 404 | 422) => {
                        "Preference change rejected. Check current settings."
                    }
                    _ if moving => "Order not confirmed. Check the list.",
                    _ if appearance => "Appearance not confirmed. Check Overview.",
                    _ => "Thinking preference not confirmed. Check the toggle.",
                };
                result
                    .ok()
                    .and_then(|data| Preferences::read(data, &client))
                    .filter(|saved| saved.revision != revision && saved.stored == desired)
                    .ok_or(message)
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

    #[gpui::test]
    fn only_explicit_system_tracks_window_changes(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            let mut prefs = State::default();
            for (choice, dark_on_light, dark_on_dark) in [
                (None, true, true),
                (Some(Appearance::System), false, true),
                (Some(Appearance::Light), false, false),
                (Some(Appearance::Dark), true, true),
            ] {
                prefs.appearance = choice;
                prefs.sync_appearance(WindowAppearance::Light, cx);
                assert_eq!(Theme::global(cx).is_dark(), dark_on_light);
                prefs.sync_appearance(WindowAppearance::VibrantDark, cx);
                assert_eq!(Theme::global(cx).is_dark(), dark_on_dark);
            }
        });
    }

    #[test]
    fn preference_replacement_requires_a_complete_matching_snapshot() {
        let stored = ClientPreferences {
            editor_sidebar_width: Some(385),
            ..Default::default()
        };
        let mut data = json!({"preferences":{
            "scope":"client", "client_id":"gpui-example", "revision":"r1",
            "stored":stored, "effective":{"appearance":"system","chat_project_order":null,"show_thinking":true}
        }});
        let read = |v: &Value| Preferences::read(v.clone(), "gpui-example");
        assert_eq!(read(&data).unwrap().stored, stored);
        assert!(Preferences::read(data.clone(), "other").is_none());
        for (field, bad) in [
            ("scope", json!("workspace")),
            ("revision", json!("")),
            (
                "effective",
                json!({"appearance":"system","chat_project_order":["old"],"show_thinking":true}),
            ),
            (
                "effective",
                json!({"appearance":"system","chat_project_order":null,"show_thinking":false}),
            ),
            (
                "effective",
                json!({"appearance":"dark","chat_project_order":null,"show_thinking":true}),
            ),
            (
                "effective",
                json!({"chat_project_order":null,"show_thinking":true}),
            ),
            ("stored", json!({"show_thinking":false})),
        ] {
            let mut invalid = data.clone();
            invalid["preferences"][field] = bad;
            assert!(read(&invalid).is_none());
        }
        for mode in [Appearance::Light, Appearance::Dark, Appearance::System] {
            data["preferences"]["stored"]["appearance"] = json!(mode);
            assert!(read(&data).is_none());
            data["preferences"]["effective"]["appearance"] = json!(mode);
            assert_eq!(read(&data).unwrap().stored.appearance, Some(mode));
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
