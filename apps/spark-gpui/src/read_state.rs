//! Local read receipts and Inbox snoozes. Never send them to the owner API.
use super::{Api, Chat, Spark, attention::AttentionItem};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    NeedsYou,
    Working,
    Unread,
    Read,
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct ReadState {
    generation: String,
    revisions: HashMap<String, u64>,
    #[serde(default)]
    snoozed: Vec<Snooze>,
    // 0.2.10 only had kind:id and a timestamp. Bind these to full prompt identities
    // once the first Inbox snapshot is available, even across an interrupted upgrade.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pending_snoozes: HashMap<String, String>,
    #[serde(skip)]
    pub session_only: bool,
}

// Provider request IDs can repeat across chats and even across prompts within a second.
// Never persist question text, answers or drafts.
#[derive(Deserialize, Serialize)]
struct Snooze {
    kind: String,
    conversation_id: Option<String>,
    id: String,
    updated_at: String,
    prompt_sha256: Option<String>,
}

impl From<&AttentionItem> for Snooze {
    fn from(item: &AttentionItem) -> Self {
        Self {
            kind: item.kind.clone(),
            conversation_id: item.conversation_id.clone(),
            id: item.id.clone(),
            updated_at: item.updated_at.clone(),
            prompt_sha256: item.prompt_stamp(),
        }
    }
}

fn timestamp(raw: &str) -> Option<i128> {
    time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|t| t.unix_timestamp_nanos())
}

impl Snooze {
    fn matches(&self, item: &AttentionItem) -> bool {
        self.kind == item.kind
            && self.conversation_id == item.conversation_id
            && self.id == item.id
            && self.updated_at == item.updated_at
            && self.prompt_sha256 == item.prompt_stamp()
    }
}

impl AttentionItem {
    fn prompt_stamp(&self) -> Option<String> {
        // User requests are immutable. Only provider prompts need disambiguation.
        self.question
            .as_ref()
            .filter(|_| self.kind == "chat_question")
            .map(|q| spark_common::project::sha256_hex(q.as_bytes()))
    }
}

impl Spark {
    pub(super) fn chat_status(&self, id: &str, chat: &Chat) -> Status {
        let request = self.inbox.items.iter().flatten().any(|item| {
            item.kind == "user_request"
                && item.conversation_id.as_deref() == Some(id)
                && item.project_path == chat.project_path
                && item
                    .conversation_handle
                    .as_ref()
                    .is_none_or(|h| h == &chat.handle)
        });
        if chat.needs_attention || request {
            Status::NeedsYou
        } else if chat.running {
            Status::Working
        } else if chat.local() && self.reads.unread(id, chat.revision) {
            Status::Unread
        } else {
            Status::Read
        }
    }

    pub(super) fn mark_visible(&mut self) {
        if self.overview_visible() && !self.overview.choosing {
            self.overview.mark_seen(&self.inbox);
        }
        if self.chat_visible()
            && self.overview.summaries
            && !self.disconnected
            && !self.history_syncing
            && !self.awaiting_live_sync
            && self.error.is_none()
            && let Some(id) = &self.active
            && let Some(chat) = self.chats.get(id)
            && chat.local()
            && self.history.generation.as_ref() == Some(&self.reads.generation)
            && self.history.live_revision == chat.revision
            && self.reads.unread(id, chat.revision)
        {
            self.reads.edit(&self.api, |state| {
                let seen = state.revisions.entry(id.clone()).or_default();
                *seen = (*seen).max(chat.revision);
            });
        }
    }
}

impl ReadState {
    fn unread(&self, id: &str, revision: u64) -> bool {
        revision > self.revisions.get(id).copied().unwrap_or_default()
    }

    pub fn start(&mut self, generation: String, chats: &HashMap<String, Chat>, api: &Api) {
        if self.generation == generation {
            return;
        }
        let loaded = load(api);
        #[cfg(target_family = "wasm")]
        let upgrade = matches!(loaded, Ok(None));
        self.session_only = loaded.is_err();
        if let Ok(Some(state)) = loaded
            && state.generation == generation
        {
            *self = state;
            return;
        }
        // Baseline the first full list, including an empty list. Subsequent new IDs start unread.
        self.generation = generation;
        self.snoozed.clear();
        self.pending_snoozes.clear();
        self.revisions = chats
            .iter()
            .filter(|(_, c)| c.local())
            .map(|(id, c)| (id.clone(), c.revision))
            .collect();
        #[cfg(target_family = "wasm")]
        if upgrade && let Ok(storage) = storage() {
            let env = api.remote.as_ref().map_or("local", |r| r.machine.as_str());
            self.import_browser(env, chats, |key| storage.get_item(key).ok().flatten());
        }
        self.session_only = self.session_only || store(api, self).is_err();
    }

    #[cfg(any(test, target_family = "wasm"))]
    fn import_browser(
        &mut self,
        env: &str,
        chats: &HashMap<String, Chat>,
        get: impl Fn(&str) -> Option<String>,
    ) {
        use serde_json::Value;
        let read =
            |name: &str| serde_json::from_str::<Value>(&get(&format!("spark.{name}:{env}"))?).ok();
        if let Some(data) = read("chat_read_revisions")
            && let Some(since) = data["since"].as_u64()
            && let Some(seen) = data["revisions"].as_object()
        {
            for (id, revision) in &mut self.revisions {
                if let Some(raw) = seen.get(id) {
                    if let Some(n) = raw.as_str().and_then(|s| s.parse::<u64>().ok()) {
                        *revision = n.min(*revision);
                    }
                } else if timestamp(&chats[id].updated_at)
                    .is_some_and(|t| t / 1_000_000 > i128::from(since))
                {
                    *revision = 0;
                }
            }
        }
        if let Some(Value::Object(map)) = read("attention_snoozed") {
            for (key, value) in map {
                if let Some(("user_request" | "chat_question", id)) = key.split_once(':')
                    && !id.is_empty()
                    && let Some(at) = value.as_str().filter(|s| timestamp(s).is_some())
                {
                    self.pending_snoozes.insert(key, at.to_owned());
                }
            }
        }
    }

    pub fn bind_snoozes(&mut self, api: &Api, items: &[AttentionItem]) {
        if self.pending_snoozes.is_empty() {
            return;
        }
        self.edit(api, |state| {
            for item in items {
                let key = format!("{}:{}", item.kind, item.id);
                if let Some(at) = state.pending_snoozes.get(&key)
                    && let Some(updated) = timestamp(&item.updated_at)
                    && timestamp(at).is_some_and(|t| updated <= t)
                {
                    state.snoozed.push(Snooze::from(item));
                }
            }
            state.pending_snoozes.clear();
        });
    }

    pub fn is_snoozed(&self, item: &AttentionItem) -> bool {
        self.snoozed.iter().any(|s| s.matches(item))
    }

    pub fn snooze(&mut self, api: &Api, item: &AttentionItem, hide: bool) {
        self.edit(api, |state| {
            state.snoozed.retain(|s| !s.matches(item));
            if hide {
                state.snoozed.push(Snooze::from(item));
            }
        });
    }

    pub fn clear_question(&mut self, api: &Api, chat: &str, id: Option<&str>) {
        let closed = |s: &Snooze| {
            s.kind == "chat_question"
                && s.conversation_id.as_deref() == Some(chat)
                && id.is_none_or(|id| s.id == id)
        };
        if self.snoozed.iter().any(closed) {
            self.edit(api, |state| state.snoozed.retain(|s| !closed(s)));
        }
    }

    fn edit(&mut self, api: &Api, change: impl FnOnce(&mut Self)) {
        // ponytail: apply just this edit to the latest markers. Simultaneous writers can still race.
        if !self.session_only {
            match load(api) {
                Ok(Some(latest)) if latest.generation == self.generation => {
                    self.snoozed = latest.snoozed;
                    self.pending_snoozes = latest.pending_snoozes;
                    for (id, revision) in latest.revisions {
                        let seen = self.revisions.entry(id).or_default();
                        *seen = (*seen).max(revision);
                    }
                }
                _ => self.session_only = true,
            }
        }
        change(self);
        self.session_only = self.session_only || store(api, self).is_err();
    }
}

#[cfg(not(target_family = "wasm"))]
fn load(api: &Api) -> Result<Option<ReadState>> {
    Ok(spark_storage::read_json_optional(
        api.read_file.as_ref().context("No read file")?,
    )?)
}

#[cfg(not(target_family = "wasm"))]
fn store(api: &Api, state: &ReadState) -> Result<()> {
    Ok(spark_storage::write_atomic(
        api.read_file.as_ref().context("No read file")?,
        serde_json::to_vec(state)?,
    )?)
}

#[cfg(target_family = "wasm")]
fn key(api: &Api) -> String {
    const KEY: &str = "spark.gpui.read.v1";
    match &api.remote {
        Some(peer) => format!("{KEY}:{}", peer.machine),
        None => KEY.into(),
    }
}

#[cfg(target_family = "wasm")]
fn storage() -> Result<web_sys::Storage> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .context("Local storage unavailable")
}

#[cfg(target_family = "wasm")]
fn load(api: &Api) -> Result<Option<ReadState>> {
    let raw = storage()?
        .get_item(&key(api))
        .ok()
        .context("Could not load read state")?;
    Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
}

#[cfg(target_family = "wasm")]
fn store(api: &Api, state: &ReadState) -> Result<()> {
    storage()?
        .set_item(&key(api), &serde_json::to_string(state)?)
        .ok()
        .context("Could not save read state")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;
    use serde_json::json;

    #[test]
    fn browser_receipts_and_snoozes_use_the_exact_environment_and_prompt() {
        let chats: HashMap<_, _> = ["seen", "old", "new", "bad"]
            .map(|id| {
                (
                    id.to_owned(),
                    Chat {
                        updated_at: if id == "old" {
                            "1970-01-01T00:00:01Z"
                        } else {
                            "1970-01-01T00:00:02Z"
                        }
                        .into(),
                        ..Default::default()
                    },
                )
            })
            .into();
        for (env, n) in [("local", 1), ("studio", 2), ("other", 3)] {
            let mut reads = ReadState {
                revisions: chats.keys().cloned().map(|k| (k, 3)).collect(),
                session_only: true,
                ..Default::default()
            };
            reads.import_browser(env, &chats, |key| {
                let raw = match key {
                    "spark.chat_read_revisions:local" => {
                        r#"{"since":1000,"revisions":{"seen":"1","bad":"x"}}"#
                    }
                    "spark.chat_read_revisions:studio" => {
                        r#"{"since":1000,"revisions":{"seen":"2","bad":0}}"#
                    }
                    "spark.attention_snoozed:studio" => {
                        r#"{"chat_question:q:1":"2026-05-20T10:00:00Z","user_request:r":"broken"}"#
                    }
                    _ => "bad",
                };
                Some(raw.into())
            });
            assert_eq!(reads.revisions["seen"], n);
            assert_eq!(reads.unread("new", 3), env != "other");
            assert!(!reads.unread("old", 3) && !reads.unread("bad", 3));
            let mut item: AttentionItem = serde_json::from_value(json!({
                "kind":"chat_question","id":"q:1","conversation_id":"c",
                "project_path":"/Atlas","question":"Print?","updated_at":"2026-05-20T10:00:00Z"
            }))
            .unwrap();
            reads.bind_snoozes(&Api::offline(), std::slice::from_ref(&item));
            assert_eq!(reads.is_snoozed(&item), env == "studio");
            item.question = Some("New question".into());
            assert!(!reads.is_snoozed(&item));
            assert!(reads.pending_snoozes.is_empty());
        }
    }

    #[test]
    fn snooze_tracks_the_item_and_only_question_closures_clear_questions() {
        let api = Api::offline();
        let mut reads = ReadState::default();
        let mut item: AttentionItem = serde_json::from_value(json!({
            "kind":"user_request", "id":"same", "conversation_id":"a", "question":"Choose a print?",
            "updated_at":"2026-05-20T10:00:00Z", "project_path":"/atlas"
        }))
        .unwrap();
        let request = item.clone();
        reads.snooze(&api, &request, true);
        assert!(reads.session_only && reads.is_snoozed(&request));
        item.kind = "chat_question".into();
        assert!(!reads.is_snoozed(&item));
        reads.snooze(&api, &item, true);
        let question = item.clone();
        item.updated_at = "2026-05-20T10:00:01Z".into();
        assert!(!reads.is_snoozed(&item));
        item.updated_at = question.updated_at.clone();
        item.question = Some("Choose a frame?".into());
        assert!(!reads.is_snoozed(&item));
        reads.clear_question(&api, "a", Some("other"));
        assert!(reads.is_snoozed(&question));
        reads.clear_question(&api, "a", None);
        assert!(!reads.is_snoozed(&question));
        assert!(reads.is_snoozed(&request));
    }

    #[test]
    fn linked_receipts_survive_reopening_without_crossing_machines_or_databases() {
        use std::fs;
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let mut home = Api::offline();
        home.home = Some(dir.clone());
        home.read_file = Some(dir.join("gpui-read.json"));
        let peer = |name: &str, pairing: &str| {
            let link = serde_json::from_value(json!({
                "environment_id":name,"label":"Studio","origin":"https://example.test",
                "created_at":"today","link_revision":pairing
            }))
            .unwrap();
            home.workspace(&link, "db".into()).unwrap()
        };
        let west = peer("west/lab", "first");
        assert_eq!(
            west.read_file.as_ref().unwrap().parent(),
            Some(dir.as_path())
        );
        assert!(west.home.is_none());
        let open = |api: &Api, generation: &str| {
            let mut reads = ReadState::default();
            reads.start(generation.into(), &HashMap::new(), api);
            reads
        };
        let item = serde_json::from_value(json!({"kind":"user_request","id":"r",
            "project_path":"/atlas","updated_at":"today","question":"Save the print?"}))
        .unwrap();
        let mut a = open(&west, "db");
        let mut b = open(&west, "db");
        a.snooze(&west, &item, true);
        b.edit(&west, |s| {
            s.revisions.insert("chat".into(), 2);
        });
        let reopened = open(&peer("west/lab", "replaced"), "db");
        assert!(reopened.is_snoozed(&item));
        assert!(!reopened.unread("chat", 2) && reopened.unread("chat", 3));
        assert!(!open(&home, "db").is_snoozed(&item));
        assert!(open(&peer("east", "first"), "db").unread("chat", 2));
        a.snooze(&west, &item, false);
        b.edit(&west, |s| {
            s.revisions.insert("other".into(), 3);
        });
        assert!(!open(&west, "db").is_snoozed(&item));
        assert!(!open(&west, "db").unread("chat", 2));
        a.snooze(&west, &item, true);
        let path = west.read_file.as_ref().unwrap();
        assert!(!fs::read_to_string(path).unwrap().contains("Save the print"));
        let fresh = open(&west, "replacement");
        assert!(!fresh.is_snoozed(&item) && fresh.unread("chat", 2));
        fs::write(path, b"broken").unwrap();
        assert!(open(&west, "db").session_only);
        assert_eq!(fs::read(path).unwrap(), b"broken");
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn only_matching_visible_history_advances_the_summary_revision(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                let frame = |kind: &str, rev: u64| {
                    json!({
                        "type":kind,"resource":{"id":"a"},"project_path":"/east",
                        "payload":{"generation":"db","watermark":"300","rows":[{
                            "kind":"conversation","id":"a","conversation_id":"a",
                            "revision":rev.to_string(),"deleted":false,"payload":{
                                "title":"Lake","scope":"workspace","project_path":"/east",
                                "created_at":"now","updated_at":"now","handle":"blue-sky",
                                "preview":"","running":false,"needs_attention":false,
                                "metadata":{"revision":1,"settings_revision":2}
                            }
                        }]}
                    })
                };
                let status = |v: &Spark| v.chat_status("a", &v.chats["a"]);
                v.receive(frame("conversations.snapshot", 9), w, cx)
                    .unwrap();
                assert_eq!(status(v), Status::Read);
                v.select("a".into(), w, cx);
                v.live = None;
                v.receive(frame("conversations.snapshot", 10), w, cx)
                    .unwrap();
                v.mark_visible();
                assert_eq!(status(v), Status::Unread);
                v.receive(frame("conversation.window", 9), w, cx).unwrap();
                v.mark_visible();
                assert_eq!(status(v), Status::Unread);
                v.usage = Some(v.chat_status_panel("a", "/east", cx));
                v.receive(frame("conversation.changes", 10), w, cx).unwrap();
                v.mark_visible();
                assert_eq!(status(v), Status::Unread);
                let mut elsewhere = frame("conversation.changes", 11);
                elsewhere["payload"]["rows"] = json!([]);
                v.receive(elsewhere, w, cx).unwrap();
                v.usage = None;
                v.disconnected = true;
                v.mark_visible();
                assert_eq!(status(v), Status::Unread);
                v.disconnected = false;
                v.mark_visible();
                assert_eq!(v.reads.revisions["a"], 10);
                assert_eq!(status(v), Status::Read);
                v.receive(frame("conversations.changes", 11), w, cx)
                    .unwrap();
                v.receive(frame("conversations.changes", 8), w, cx).unwrap();
                assert_eq!(status(v), Status::Unread);
                v.chats.get_mut("a").unwrap().running = true;
                let request = |id: &str| {
                    serde_json::from_value(json!({
                        "kind":"user_request","id":"req","conversation_id":id,
                        "project_path":"/east","updated_at":"now"
                    }))
                    .unwrap()
                };
                v.inbox.items = Some(vec![request("b")]);
                assert_eq!(status(v), Status::Working);
                v.inbox.items = Some(vec![request("a")]);
                assert_eq!(status(v), Status::NeedsYou);
            });
        });
    }
}
