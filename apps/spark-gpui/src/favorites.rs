//! Only listed model identities belong in preview storage, never settings or search text.
use super::{Api, Context, Spark};
use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use spark_common::agent_settings::{HarnessIdentity, is_acp_harness_default_model};

const LIMIT: usize = 5;
type Choice = (String, String);

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Favorites {
    pub pinned: Vec<Choice>,
    pub recent: Vec<Choice>,
    #[serde(skip)]
    pub session_only: bool,
}

pub(super) fn valid(provider: &str, id: &str) -> bool {
    let acp = HarnessIdentity::is_acp(provider);
    (matches!(provider, "codex" | "claude-code")
        || (acp && provider.starts_with("acp:") && provider.trim() == provider))
        && ((id.is_empty() && acp)
            || (!id.trim().is_empty()
                && !id.contains(char::is_control)
                && !is_acp_harness_default_model(id)))
}

impl Spark {
    fn apply_favorite(&mut self, item: Choice, pin: Option<bool>, locked: bool) {
        if let Some(picker) = &self.picker {
            picker.reveal.set(Some(item.clone()));
        }
        self.favorites.session_only |= !locked;
        self.favorites.change(&self.api, item, pin);
    }
}

#[cfg(any(test, target_family = "wasm"))]
fn legacy_models(raw: &str) -> Vec<Choice> {
    let mut choices = Vec::new();
    if let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(raw) {
        for item in items {
            if let (Some(provider), Some(model)) =
                (item["provider"].as_str(), item["model"].as_str())
                && valid(provider, model)
            {
                let choice = (provider.to_owned(), model.to_owned());
                if !choices.contains(&choice) {
                    choices.push(choice);
                }
            }
        }
    }
    choices
}

impl Favorites {
    pub fn reload(&mut self, api: &Api) {
        if self.session_only {
            return;
        }
        match load(api) {
            Ok(None) => *self = Self::default(),
            Ok(Some(data))
                if data.recent.len() <= LIMIT
                    && [&data.pinned, &data.recent].iter().all(|list| {
                        let mut seen = std::collections::HashSet::new();
                        list.iter()
                            .all(|item| valid(&item.0, &item.1) && seen.insert(item))
                    }) =>
            {
                *self = data
            }
            // Keep malformed or newer storage intact, including on later edits.
            _ => self.session_only = true,
        }
    }

    fn change(&mut self, api: &Api, item: Choice, pin: Option<bool>) {
        // Apply the explicit Pin or Unpin action to the latest list under the lock.
        self.reload(api);
        if let Some(pin) = pin {
            if self.pinned.contains(&item) == pin {
                return;
            }
            if pin {
                self.pinned.insert(0, item);
            } else {
                self.pinned.retain(|v| v != &item);
            }
        } else {
            self.recent.retain(|v| v != &item);
            self.recent.insert(0, item);
            self.recent.truncate(LIMIT);
        }
        if !self.session_only && save(api, self).is_err() {
            self.session_only = true;
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn load(api: &Api) -> Result<Option<Favorites>> {
    Ok(spark_storage::read_json_optional(
        api.client_file("models").context("No models file")?,
    )?)
}

#[cfg(not(target_family = "wasm"))]
fn save(api: &Api, data: &Favorites) -> Result<()> {
    spark_storage::write_atomic(
        api.client_file("models").context("No models file")?,
        serde_json::to_vec(data)?,
    )?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
impl Spark {
    pub(super) fn remember_model(
        &mut self,
        item: Choice,
        pin: Option<bool>,
        _: &mut Context<Self>,
    ) {
        // Lock a stable file, since write_atomic replaces the data file.
        let guard = self.api.client_file("models").and_then(|path| {
            let file = std::fs::File::options()
                .create(true)
                .append(true)
                .open(path.with_extension("lock"))
                .ok()?;
            file.try_lock().ok()?;
            Some(file)
        });
        self.apply_favorite(item, pin, guard.is_some());
    }
}

#[cfg(target_family = "wasm")]
use web::{load, save};

#[cfg(target_family = "wasm")]
pub(super) use web::watch;

#[cfg(target_family = "wasm")]
mod web {
    use super::*;
    use wasm_bindgen::prelude::*;

    const KEY: &str = "spark.gpui.models.v1";

    fn key(api: &Api) -> String {
        match &api.remote {
            Some(peer) => format!("{KEY}:{}", peer.machine),
            None => KEY.into(),
        }
    }

    fn storage() -> Result<web_sys::Storage> {
        web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .context("No storage")
    }

    pub(super) fn load(api: &Api) -> Result<Option<Favorites>> {
        let storage = storage()?;
        let get = |key: &str| storage.get_item(key).ok().context("Cannot read models");
        if let Some(raw) = get(&key(api))? {
            return Ok(Some(serde_json::from_str(&raw)?));
        }
        if api.remote.is_some() {
            return Ok(None);
        }
        let pinned = get("spark.model_chooser.pinned")?;
        let recent = get("spark.model_chooser.recents")?;
        if pinned.is_none() && recent.is_none() {
            return Ok(None);
        }
        let mut data = Favorites {
            pinned: legacy_models(&pinned.unwrap_or_default()),
            recent: legacy_models(&recent.unwrap_or_default()),
            session_only: false,
        };
        data.recent.truncate(LIMIT);
        data.session_only = save(api, &data).is_err();
        Ok(Some(data))
    }

    pub(super) fn save(api: &Api, data: &Favorites) -> Result<()> {
        storage()?
            .set_item(&key(api), &serde_json::to_string(data)?)
            .ok()
            .context("Cannot save models")
    }

    #[wasm_bindgen(inline_js = "
        export function watchModels(key, reload) {
            window.addEventListener('storage', e => {
                if (e.key === null || e.key === key || e.key.startsWith(key + ':')) reload(e.key)
            })
        }
        export function editModels(key, apply) {
            Promise.resolve().then(() => {
                return navigator.locks.request(key, () => apply(true))
            }).catch(() => apply(false))
        }
    ")]
    extern "C" {
        fn watchModels(key: &str, reload: JsValue);
        fn editModels(key: &str, apply: JsValue);
    }

    pub(crate) fn watch(cx: &Context<Spark>) {
        let view = cx.weak_entity();
        let mut app = cx.to_async();
        let cb = Closure::new(move |changed: Option<String>| {
            let _ = view.update(&mut app, |v, cx| {
                let refresh = |v: &mut Spark, cx: &mut Context<Spark>| {
                    if v.picker.is_some() && changed.as_ref().is_none_or(|k| *k == key(&v.api)) {
                        v.favorites.reload(&v.api);
                        cx.notify();
                    }
                };
                refresh(v, cx);
                for peer in v.workspaces.values() {
                    peer.update(cx, refresh);
                }
            });
        });
        watchModels(KEY, cb.into_js_value());
    }

    impl Spark {
        pub(crate) fn remember_model(
            &mut self,
            item: Choice,
            pin: Option<bool>,
            cx: &mut Context<Self>,
        ) {
            let view = cx.weak_entity();
            let mut app = cx.to_async();
            editModels(
                &key(&self.api),
                Closure::once_into_js(move |locked: bool| {
                    let _ = view.update(&mut app, |v, cx| {
                        v.apply_favorite(item, pin, locked);
                        cx.notify();
                    });
                }),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn browser_models_keep_valid_unique_choices_in_order() {
        let refs = legacy_models(
            r#"[null,{"provider":"codex","model":"a"},{"provider":"codex","model":"a"},{"provider":"unknown","model":"x"},{"provider":"acp:agent","model":""}]"#,
        );
        assert_eq!(
            refs,
            [
                ("codex".into(), "a".into()),
                ("acp:agent".into(), String::new())
            ]
        );
        assert!(legacy_models("broken").is_empty());
    }

    #[test]
    fn linked_models_survive_reopening_and_stay_separate() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let mut home = Api::offline();
        home.home = Some(dir.clone());
        let open = |id: &str| {
            let link = serde_json::from_value(serde_json::json!({
                "environment_id":id, "label":"Studio", "origin":"https://example.test",
                "created_at":"first", "link_revision":"one"
            }))
            .unwrap();
            home.workspace(&link, "db".into()).unwrap()
        };
        let model = |id: &str| ("codex".to_string(), id.to_string());
        for (id, api) in [
            ("home", home.clone()),
            ("b", open("env-b")),
            ("c", open("env-c")),
        ] {
            let mut data = Favorites::default();
            data.change(&api, model(id), Some(true));
            data.change(&api, model(id), None);
            assert!(!data.session_only);
        }
        Favorites::default().change(&open("env-b"), model("b"), Some(false));
        for (id, api) in [
            ("home", home.clone()),
            ("b", open("env-b")),
            ("c", open("env-c")),
        ] {
            let mut data = Favorites::default();
            data.reload(&api);
            assert_eq!(data.recent, [model(id)]);
            if id == "b" {
                assert!(data.pinned.is_empty());
            } else {
                assert_eq!(data.pinned, [model(id)]);
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_windows_preserve_other_choices_and_refuse_lossy_writes() {
        let mut api = Api::offline();
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let file = dir.join("gpui-models.json");
        api.home = Some(dir.clone());
        let mut a = Favorites::default();
        let mut b = Favorites::default();
        let default = ("acp:codex".into(), String::new());
        let model = |id: &str| ("codex".to_string(), id.to_string());

        b.reload(&api);
        a.change(&api, default.clone(), Some(true));
        b.change(&api, model("A"), Some(true));
        assert!(b.recent.is_empty());
        a.change(&api, default.clone(), Some(true));
        assert_eq!(a.pinned, [model("A"), default.clone()]);
        for id in ["Z", "a", "A", "B", "C", "A", "D"] {
            a.change(&api, model(id), None);
        }
        b.change(&api, model("A"), Some(false));
        let data = load(&api).unwrap().unwrap();
        assert_eq!(data.pinned, [default]);
        assert_eq!(data.recent, ["D", "A", "C", "B", "a"].map(model));

        for raw in [
            r#"{"pinned":[],"recent":[],"new":true}"#,
            r#"{"pinned":[["codex",""]],"recent":[]}"#,
            r#"{"recent":[]}"#,
            "bad",
        ] {
            fs::write(&file, raw).unwrap();
            let mut window = Favorites::default();
            window.change(&api, model("A"), Some(true));
            assert!(window.session_only);
            window.change(&api, model("B"), None);
            assert_eq!(window.pinned, [model("A")]);
            assert_eq!(window.recent, [model("B")]);
            assert_eq!(fs::read_to_string(&file).unwrap(), raw);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
