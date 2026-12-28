//! Local read receipts for the preview. Never send them to the owner API.
use super::{Api, Chat, Spark};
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
    #[serde(skip)]
    pub session_only: bool,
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
            self.reads.revisions.insert(id.clone(), chat.revision);
            self.reads.save(&self.api);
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
        let loaded = api.remote.is_none().then(|| load(api));
        self.session_only = !matches!(loaded, Some(Ok(_)));
        if let Some(Ok(Some(state))) = loaded
            && state.generation == generation
        {
            *self = state;
            return;
        }
        // Baseline the first full list, including an empty list. Subsequent new IDs start unread.
        self.generation = generation;
        self.revisions = chats
            .iter()
            .filter(|(_, c)| c.local())
            .map(|(id, c)| (id.clone(), c.revision))
            .collect();
        self.session_only = self.session_only || store(api, self).is_err();
    }

    fn save(&mut self, api: &Api) {
        if self.session_only {
            return;
        }
        // ponytail: merge earlier saves from other windows. Simultaneous writers can still race.
        match load(api) {
            Ok(Some(latest)) if latest.generation == self.generation => {
                for (id, revision) in latest.revisions {
                    let seen = self.revisions.entry(id).or_default();
                    *seen = (*seen).max(revision);
                }
                self.session_only = store(api, self).is_err();
            }
            _ => self.session_only = true,
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn load(api: &Api) -> Result<Option<ReadState>> {
    Ok(spark_storage::read_json_optional(
        api.home
            .as_ref()
            .context("No profile")?
            .join("gpui-read.json"),
    )?)
}

#[cfg(not(target_family = "wasm"))]
fn store(api: &Api, state: &ReadState) -> Result<()> {
    Ok(spark_storage::write_atomic(
        api.home
            .as_ref()
            .context("No profile")?
            .join("gpui-read.json"),
        serde_json::to_vec(state)?,
    )?)
}

#[cfg(target_family = "wasm")]
const KEY: &str = "spark.gpui.read.v1";

#[cfg(target_family = "wasm")]
fn storage() -> Result<web_sys::Storage> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .context("Local storage unavailable")
}

#[cfg(target_family = "wasm")]
fn load(_: &Api) -> Result<Option<ReadState>> {
    let raw = storage()?
        .get_item(KEY)
        .ok()
        .context("Could not load read state")?;
    Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
}

#[cfg(target_family = "wasm")]
fn store(_: &Api, state: &ReadState) -> Result<()> {
    storage()?
        .set_item(KEY, &serde_json::to_string(state)?)
        .ok()
        .context("Could not save read state")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;
    use serde_json::json;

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
                v.usage = Some(crate::usage::Usage::Status);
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
