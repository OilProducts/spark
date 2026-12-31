//! Client preferences. All controls replace the same revisioned section.
use super::{Api, Spark, api, sidebar};
use gpui::{App, Context, Task, WindowAppearance};
use gpui_component::{Theme, ThemeMode};
use serde::Deserialize;
use serde_json::{Value, json};
use spark_common::settings::{Appearance, ClientPreferences};

#[cfg(not(target_family = "wasm"))]
fn identity(api: &Api) -> Option<String> {
    #[cfg(all(feature = "desktop", not(test)))]
    let config = dirs::config_dir();
    #[cfg(any(not(feature = "desktop"), test))]
    let config: Option<std::path::PathBuf> = None;
    desktop_identity(
        api.home.as_ref()?,
        config.as_deref(),
        cfg!(feature = "preview"),
    )
}

#[cfg(not(target_family = "wasm"))]
fn desktop_identity(
    home: &std::path::Path,
    config: Option<&std::path::Path>,
    preview: bool,
) -> Option<String> {
    use std::fs;
    let file = home.join("gpui-client-id");
    match file.symlink_metadata() {
        Ok(meta) if !meta.is_file() => return None,
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !preview
                && let Some(config) = config.filter(|dir| dir.is_absolute())
                && let dir = config.join("dev.spark.desktop")
                && dir.symlink_metadata().is_ok_and(|m| m.is_dir())
                && let legacy = dir.join("client-id")
                && legacy
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == 40)
                && let Ok(id) = fs::read_to_string(legacy)
                && suffix(&id, "desktop-").is_some()
            {
                // Older GPUI files already contain desktop-… but address gpui-desktop-….
                // Mark imports so both mappings survive a restart.
                spark_storage::write_atomic(&file, format!("imported-{id}")).ok()?;
            }
        }
        Err(_) => return None,
    }
    let id = spark_storage::settings::load_or_create_client_identity(&file).ok()?;
    if let Some(imported) = id.strip_prefix("imported-") {
        suffix(imported, "desktop-")?;
        return Some(imported.to_owned());
    }
    let desktop = id.strip_prefix("gpui-").unwrap_or(&id);
    Some(format!("gpui-desktop-{}", suffix(desktop, "desktop-")?))
}

#[cfg(any(test, target_family = "wasm"))]
fn browser_id(existing: Option<String>, legacy: Option<String>) -> Option<String> {
    let id = existing.unwrap_or_else(|| {
        legacy
            .filter(|s| suffix(s, "browser-").is_some())
            .unwrap_or_else(|| format!("gpui-browser-{}", uuid::Uuid::new_v4().simple()))
    });
    suffix(id.strip_prefix("gpui-").unwrap_or(&id), "browser-")?;
    Some(id)
}

#[cfg(target_family = "wasm")]
fn identity(_: &Api) -> Option<String> {
    const KEY: &str = "spark.gpui.client_id";
    let storage = web_sys::window()?.local_storage().ok()??;
    if storage.get_item(KEY).ok()?.is_none() {
        let id = browser_id(None, storage.get_item("spark.client_id").ok()?)?;
        storage.set_item(KEY, &id).ok()?;
    }
    browser_id(Some(storage.get_item(KEY).ok()??), None)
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
            && p["effective"]["home_sidebar_primary_split_ratio"]
                == p["stored"]["home_sidebar_primary_split_ratio"]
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
    pub ratio: Option<f64>,
    pub show: bool,
    pub keys: Vec<String>,
    pub epoch: u64,
    pub notice: Option<&'static str>,
}

impl State {
    pub fn appearance(&self) -> &Appearance {
        self.appearance.as_ref().unwrap_or(&Appearance::System)
    }

    pub fn busy(&self) -> bool {
        self.saving || self.reading.is_some()
    }

    pub fn new(api: &Api) -> Self {
        Self {
            client: api.remote.is_none().then(|| identity(api)).flatten(),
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
    pub(super) fn preference_home(&self) -> Option<gpui::Entity<Self>> {
        self.sidebar.home.as_ref()?.upgrade()
    }

    pub(super) fn edit_app_preferences(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        if !self.panel_is(super::Panel::Settings) {
            return;
        }
        if let Some(home) = self.preference_home() {
            home.update(cx, edit);
        } else if self.api.remote.is_none() {
            edit(self, cx);
        }
    }

    pub(super) fn choose_appearance(&mut self, choice: Appearance, cx: &mut Context<Self>) {
        if self.can_save_preferences()
            && let Some(view) = &self.preferences.view
            && view.stored.appearance.as_ref() != Some(&choice)
        {
            let mut desired = view.stored.clone();
            desired.appearance = Some(choice);
            self.save_preferences(desired, cx);
        }
    }

    pub(super) fn can_save_preferences(&self) -> bool {
        !self.disconnected && self.preferences.view.is_some() && !self.preferences.busy()
    }

    pub(super) fn save_layout(&mut self, epoch: u64, ratio: Option<f64>, cx: &mut Context<Self>) {
        if self.can_save_preferences()
            && ratio.is_none_or(|r| r > 0. && r < 1.)
            && self.preferences.epoch == epoch
            && let Some(view) = &self.preferences.view
            && view.stored.home_sidebar_primary_split_ratio != ratio
        {
            let mut desired = view.stored.clone();
            desired.home_sidebar_primary_split_ratio = ratio;
            if ratio.is_none() {
                self.sidebar.collapsed = false;
            }
            self.preferences.ratio = ratio;
            self.save_preferences(desired, cx);
        }
    }

    pub(super) fn can_reorder(&self) -> bool {
        self.can_create() && self.preferences.view.is_some() && !self.preferences.busy()
    }

    fn sync_thinking(&self, cx: &mut Context<Self>) {
        let show = self.preferences.show;
        let busy = self.preferences.busy();
        self.transcript
            .update(cx, |t, cx| t.set_show_thinking(show, busy, cx));
        // The initiating linked view may still be borrowed by its click handler.
        for peer in self.workspaces.values() {
            let peer = peer.clone();
            cx.defer(move |cx| peer.update(cx, |v, cx| v.apply_thinking(show, busy, cx)));
        }
    }

    fn apply_thinking(&mut self, show: bool, busy: bool, cx: &mut Context<Self>) {
        self.preferences.show = show;
        self.transcript
            .update(cx, |t, cx| t.set_show_thinking(show, busy, cx));
        cx.notify();
    }

    pub(super) fn toggle_thinking(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.chat_visible() {
            if let Some(home) = self.preference_home() {
                home.update(cx, |v, cx| v.set_thinking(show, cx));
            } else if self.api.remote.is_none() {
                self.set_thinking(show, cx);
            }
        } else {
            self.edit_app_preferences(cx, |v, cx| {
                if v.can_save_preferences() {
                    v.set_thinking(show, cx);
                }
            });
        }
    }

    fn set_thinking(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.preferences.busy() || show == self.preferences.show {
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
        if let Some(home) = self.preference_home() {
            let prefs = &home.read(cx).preferences;
            self.apply_thinking(prefs.show, prefs.busy(), cx);
            return;
        }
        self.preferences.epoch += 1;
        // The server also announces our own write. Always read back after PATCH.
        if self.preferences.saving {
            return;
        }
        let Some(client) = self.preferences.client.clone() else {
            self.preferences.notice = self.api.remote.is_none().then_some(
                "No client identity. Thinking is local. Order and appearance unavailable.",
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
                    prefs.ratio = view.stored.home_sidebar_primary_split_ratio;
                    prefs.show = view.stored.show_thinking.unwrap_or(true);
                    match prefs.receipt.take() {
                        Some(Ok(saved)) if saved != *view => {
                            Some("Preferences changed again. Check current settings.")
                        }
                        Some(Err(message)) => Some(message),
                        // Other clients also broadcast settings changes.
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
        let layout = desired.home_sidebar_primary_split_ratio
            != view.stored.home_sidebar_primary_split_ratio;
        let revision = view.revision.clone();
        let api = self.api.clone();
        prefs.epoch += 1;
        let ordered_projects = moving.then(|| self.projects.clone());
        prefs.saving = true;
        prefs.notice = Some(if moving {
            "Saving project order…"
        } else if layout {
            "Saving layout…"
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
                Err("Client identity changed. Reopen Spark.")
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
                    _ if layout => "Layout not confirmed. Check Settings.",
                    _ if appearance => "Appearance not confirmed. Check Settings.",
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

    #[test]
    fn desktop_upgrade_keeps_both_identity_mappings_and_ignores_bad_sources() {
        use std::fs;
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let config = home.join("dev.spark.desktop");
        fs::create_dir_all(&config).unwrap();
        let file = home.join("gpui-client-id");
        let source = config.join("client-id");
        let old = "desktop-abcdef0123456789abcdef0123456789";
        fs::write(&source, old).unwrap();
        let open = || desktop_identity(&home, Some(&home), false);
        let preview = home.join(".spark-preview");
        fs::create_dir(&preview).unwrap();
        let preview_id = desktop_identity(&preview, Some(&home), true).unwrap();
        assert!(preview_id.starts_with("gpui-desktop-"));
        assert_eq!(
            desktop_identity(&preview, Some(&home), true).unwrap(),
            preview_id
        );
        let fresh = desktop_identity(&home, None, false).unwrap();
        assert!(fresh.starts_with("gpui-desktop-"));
        assert_eq!(open().unwrap(), fresh);
        fs::remove_file(&file).unwrap();
        std::thread::scope(|scope| {
            let other = scope.spawn(open);
            assert_eq!(open().unwrap(), old);
            assert_eq!(other.join().unwrap().unwrap(), old);
        });
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            format!("imported-{old}")
        );
        assert_eq!(fs::read_to_string(&source).unwrap(), old);
        fs::write(&source, "desktop-../../bad").unwrap();
        assert_eq!(open().unwrap(), old);
        fs::remove_file(&file).unwrap();
        assert!(open().unwrap().starts_with("gpui-desktop-"));
        fs::write(&file, &fresh).unwrap();
        assert_eq!(open().unwrap(), fresh);
        fs::write(&file, "bad").unwrap();
        assert_eq!(open(), None);
        assert_eq!(fs::read_to_string(&file).unwrap(), "bad");
        #[cfg(unix)]
        {
            fs::remove_file(&file).unwrap();
            fs::remove_file(&source).unwrap();
            fs::write(home.join("other"), old).unwrap();
            std::os::unix::fs::symlink(home.join("other"), &source).unwrap();
            assert!(open().unwrap().starts_with("gpui-desktop-"));
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn browser_upgrade_prefers_existing_identity() {
        let old = Some("browser-abcdef0123456789abcdef0123456789".to_string());
        let fresh = browser_id(None, None);
        assert!(fresh.as_ref().unwrap().starts_with("gpui-browser-"));
        assert_eq!(browser_id(None, old.clone()), old);
        assert_eq!(browser_id(old.clone(), None), old);
        assert_eq!(browser_id(fresh.clone(), old.clone()), fresh);
        assert_eq!(browser_id(Some("broken".into()), old), None);
        for invalid in ["browser-xyz", "desktop-abcdef0123456789abcdef0123456789"] {
            assert!(
                browser_id(None, Some(invalid.into()))
                    .unwrap()
                    .starts_with("gpui-browser-")
            );
        }
    }

    #[gpui::test]
    fn missing_and_changed_client_identity(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        cx.update(gpui_component::init);
        let app = cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.load_preferences(cx);
                assert_eq!(
                    v.preferences.notice,
                    Some(
                        "No client identity. Thinking is local. Order and appearance unavailable."
                    )
                );
                v.preferences.client = Some("previous".into());
                v.preferences.view = Some(Preferences {
                    revision: "r1".into(),
                    stored: Default::default(),
                });
                v.save_layout(v.preferences.epoch, Some(0.3), cx);
            });
            app
        });
        cx.run_until_parked();
        app.read_with(cx, |v, _| {
            assert!(matches!(
                v.preferences.receipt,
                Some(Err("Client identity changed. Reopen Spark."))
            ))
        });
    }

    #[gpui::test]
    fn sidebar_drag_saves_the_pointer_fraction(cx: &mut gpui::TestAppContext) {
        use gpui::{MouseButton, point, px, size};
        cx.update(gpui_component::init);
        let (app, cx) = cx.add_window_view(|w, cx| {
            let mut v = Spark::new(Api::offline(), w, cx);
            v.live = None;
            v.preferences.client = Some("test".into());
            v.preferences.view = Some(Preferences {
                revision: "r1".into(),
                stored: Default::default(),
            });
            v
        });
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();
        let pos = |x| point(px(x), px(300.));
        cx.simulate_mouse_down(pos(262.), MouseButton::Left, Default::default());
        for x in [270., 300., 360.] {
            cx.simulate_mouse_move(pos(x), MouseButton::Left, Default::default());
            cx.run_until_parked();
        }
        app.read_with(cx, |v, cx| {
            assert_eq!(v.transcript.read(cx).sidebar_width, px(360.))
        });
        cx.simulate_mouse_up(pos(360.), MouseButton::Left, Default::default());
        app.read_with(cx, |v, _| {
            assert_eq!(v.preferences.ratio, Some(360. / 1280.))
        });
    }

    #[gpui::test]
    fn layout_and_reset_use_the_current_revision_once(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            for ratio in [Some(0.3), None] {
                let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
                app.update(cx, |v, cx| {
                    let old = if ratio.is_some() { None } else { Some(0.3) };
                    v.preferences.client = Some("test".into());
                    v.preferences.view = Some(Preferences {
                        revision: "r1".into(),
                        stored: ClientPreferences {
                            home_sidebar_primary_split_ratio: old,
                            ..Default::default()
                        },
                    });
                    v.preferences.ratio = old;
                    let epoch = v.preferences.epoch;
                    v.sidebar.collapsed = ratio.is_none();
                    v.save_layout(epoch, Some(1.), cx);
                    v.save_layout(epoch + 1, ratio, cx);
                    v.save_layout(epoch, old, cx);
                    assert!(!v.preferences.saving);
                    v.save_layout(epoch, ratio, cx);
                    v.save_layout(epoch + 1, old, cx);
                    assert!(v.preferences.saving);
                    assert_eq!(v.preferences.epoch, epoch + 1);
                    assert_eq!(v.preferences.ratio, ratio);
                    assert!(!v.sidebar.collapsed);
                });
            }
        });
    }

    #[gpui::test]
    fn linked_thinking_follows_home_on_open_and_updates(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        cx.update(gpui_component::init);
        for show in [false, true] {
            let (home, peer) = cx.add_empty_window().update(|w, cx| {
                let link = serde_json::from_value(json!({
                    "environment_id":"env-b", "label":"Studio", "origin":"https://example.test",
                    "created_at":"first", "link_revision":"one"
                }))
                .unwrap();
                let api = Api::offline();
                let linked = api.workspace(&link, "db".into()).unwrap();
                let home = cx.new(|cx| Spark::new(api, w, cx));
                let peer = cx.new(|cx| Spark::new(linked, w, cx));
                home.update(cx, |v, cx| {
                    v.preferences.show = show;
                    v.workspaces
                        .insert(peer.read(cx).api.remote.clone().unwrap(), peer.clone());
                });
                peer.update(cx, |v, cx| {
                    v.sidebar.home = Some(home.downgrade());
                    v.load_preferences(cx);
                    assert_eq!(v.preferences.show, show);
                    assert!(v.preferences.client.is_none());
                });
                (home, peer)
            });
            home.update(cx, |v, cx| v.set_thinking(!show, cx));
            peer.read_with(cx, |v, _| assert_eq!(v.preferences.show, !show));
        }
    }

    #[gpui::test]
    fn settings_thinking_requires_a_home_revision(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let link = serde_json::from_value(json!({
                "environment_id":"west", "label":"Studio", "origin":"https://example.test",
                "created_at":"first", "link_revision":"one"
            }))
            .unwrap();
            for api in [
                Api::offline(),
                Api::offline().workspace(&link, "db".into()).unwrap(),
            ] {
                let app = cx.new(|cx| Spark::new(api, w, cx));
                app.update(cx, |v, cx| {
                    v.open_settings(w, cx);
                    let show = !v.preferences.show;
                    v.toggle_thinking(show, cx);
                    assert_ne!(v.preferences.show, show);
                    v.preferences.client = Some("test".into());
                    v.preferences.view = Some(Preferences {
                        revision: "r1".into(),
                        stored: Default::default(),
                    });
                    v.toggle_thinking(show, cx);
                    assert_eq!(v.preferences.saving, v.api.remote.is_none());
                });
            }
        });
    }

    #[gpui::test]
    fn unset_and_system_track_window_changes(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            let mut prefs = State::default();
            for (choice, dark_on_light, dark_on_dark) in [
                (None, false, true),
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
