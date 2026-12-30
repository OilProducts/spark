//! Merge older pages, committed changes and transient text from Spark's live API.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashMap, time::Duration};

#[derive(Deserialize)]
pub struct Batch {
    pub generation: String,
    #[serde(default)]
    pub watermark: String,
    pub rows: Vec<Row>,
    pub older_cursor: Option<String>,
}

#[derive(Deserialize)]
pub struct Row {
    pub id: String,
    pub conversation_id: String,
    pub kind: String,
    pub revision: String,
    position: Option<String>,
    collection: Option<String>,
    turn_id: Option<String>,
    pub deleted: bool,
    pub payload: Value,
}

impl Batch {
    // Scoped reads can also include pinned turns.
    pub fn conversation(self, id: &str) -> Option<Value> {
        let mut rows = self.rows.into_iter().filter(|r| r.kind == "conversation");
        let row = rows.next()?;
        (!row.deleted && row.id == id && row.conversation_id == id && rows.next().is_none())
            .then_some(row.payload)
    }
}

struct Entry {
    revision: u64,
    position: u64,
    payload: Value,
}

// An artifact ID is unique only within its collection and conversation.
#[derive(Default)]
pub(super) struct Workflows {
    by_kind: HashMap<&'static str, HashMap<String, Entry>>,
}

impl Workflows {
    pub(super) fn get(&self, kind: &str, id: &str, turn: &str) -> Option<&Value> {
        let payload = &self.by_kind.get(kind)?.get(id)?.payload;
        (payload["source_turn_id"] == turn).then_some(payload)
    }
}

struct Stream {
    sequence: u64,
    text: String,
}

#[derive(Default)]
pub struct Thinking {
    turn: String,
    sequence: u64,
    pub elapsed: Option<Duration>,
    pub tokens: Option<u64>,
}

#[derive(Default)]
pub struct History {
    // None follows the tail. The chat's cache lifetime also bounds its reading position.
    pub(super) scroll: Option<crate::transcript::ScrollPosition>,
    pub thinking: Thinking,
    pub generation: Option<String>,
    pub live_revision: u64,
    pub cursor_revision: Option<u64>,
    pub before: Option<String>,
    turns: HashMap<String, Entry>,
    segments: HashMap<String, Entry>,
    pub(super) workflows: Workflows,
    streams: HashMap<String, Stream>,
}

// ponytail: bounded LRU over visited chats (count + loaded row cap); no extra crates.
const MAX_CACHED_CHATS: usize = 12;
const MAX_CACHED_ROWS: usize = 4_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryIdentity {
    pub project_path: String,
    pub created_at: String,
    pub handle: String,
    pub generation: String,
}

#[derive(Default)]
pub struct HistoryCache {
    entries: Vec<(String, HistoryIdentity, History)>,
}

impl HistoryCache {
    pub fn put(&mut self, id: String, identity: HistoryIdentity, mut history: History) {
        history.clear_transient();
        self.remove(&id);
        let rows = history.row_count();
        if history.cursor_revision.is_none() || rows > MAX_CACHED_ROWS {
            return;
        }
        while self.entries.len() >= MAX_CACHED_CHATS
            || self.total_rows().saturating_add(rows) > MAX_CACHED_ROWS
        {
            if self.entries.is_empty() {
                return;
            }
            self.entries.remove(0);
        }
        self.entries.push((id, identity, history));
    }

    pub fn take(&mut self, id: &str, expected: &HistoryIdentity) -> Option<History> {
        let index = self.entries.iter().position(|(k, _, _)| k == id)?;
        let (_, identity, mut history) = self.entries.remove(index);
        if &identity != expected || history.cursor_revision.is_none() {
            return None;
        }
        history.clear_transient();
        Some(history)
    }

    pub fn remove(&mut self, id: &str) {
        self.entries.retain(|(k, _, _)| k != id);
    }

    pub fn retain_identities(&mut self, mut keep: impl FnMut(&str, &HistoryIdentity) -> bool) {
        self.entries.retain(|(id, identity, _)| keep(id, identity));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    fn total_rows(&self) -> usize {
        self.entries.iter().map(|(_, _, h)| h.row_count()).sum()
    }
}

fn text_slot(segment: &mut Value) -> &mut Value {
    if segment["kind"] == "tool_call" && segment["tool_call"].is_object() {
        &mut segment["tool_call"]["output"]
    } else {
        &mut segment["content"]
    }
}

impl History {
    pub fn loaded(&self) -> bool {
        self.generation.is_some()
    }

    pub fn clear_transient(&mut self) {
        self.thinking = Thinking::default();
        self.streams.clear();
    }

    pub fn row_count(&self) -> usize {
        self.turns.len()
            + self.segments.len()
            + self
                .workflows
                .by_kind
                .values()
                .map(HashMap::len)
                .sum::<usize>()
    }

    pub(super) fn tool_output_revision(&self, id: &str) -> Option<u64> {
        let entry = self.segments.get(id)?;
        let segment = &entry.payload;
        (segment["kind"] == "tool_call"
            && segment["tool_call"]["output_truncated"] == true
            && segment_settled(segment))
        .then_some(entry.revision)
    }

    pub fn has_file(&self, turn: &str, file: &crate::attachments::Attachment) -> bool {
        let Some(turn) = self.turns.get(turn).map(|entry| &entry.payload) else {
            return false;
        };
        turn["role"] == "user"
            && turn["attachments"].as_array().is_some_and(|files| {
                files.iter().any(|v| {
                    crate::attachments::Attachment::deserialize(v).is_ok_and(|f| &f == file)
                })
            })
    }

    pub fn merge(&mut self, id: &str, batch: Batch, page: bool) -> Result<()> {
        if let Some(generation) = &self.generation {
            ensure!(generation == &batch.generation, "Conversation was reset");
        } else {
            ensure!(
                page && batch
                    .rows
                    .iter()
                    .any(|r| r.kind == "conversation" && !r.deleted),
                "Conversation unavailable"
            );
        }
        for row in batch.rows {
            ensure!(row.conversation_id == id, "Unexpected conversation");
            let table = match row.kind.as_str() {
                "conversation" if row.deleted => anyhow::bail!("Conversation deleted"),
                "turn" => &mut self.turns,
                "segment" => &mut self.segments,
                "artifact" => {
                    let kind = match row.collection.as_deref() {
                        Some("flow_run_requests") => "flow_run_request",
                        Some("flow_launches") => "flow_launch",
                        Some("run_recoveries") => "run_recovery",
                        _ => continue,
                    };
                    self.workflows.by_kind.entry(kind).or_default()
                }
                _ => continue,
            };
            // An older page may arrive after a live update or tombstone.
            let revision = row.revision.parse()?;
            if table
                .get(&row.id)
                .is_some_and(|entry| entry.revision >= revision)
            {
                continue;
            }
            let mut payload = if row.deleted {
                Value::Null
            } else {
                row.payload
            };
            let mut position = 0;
            if row.kind == "artifact" {
                // Keep the revision even for missing or inconsistent details.
                if payload["id"] != row.id
                    || payload["conversation_id"] != id
                    || row
                        .turn_id
                        .as_deref()
                        .is_none_or(|t| payload["source_turn_id"] != t)
                {
                    payload = Value::Null;
                }
            } else if !row.deleted {
                ensure!(payload["id"] == row.id, "Unexpected transcript row");
                if row.kind == "turn" {
                    position = row.position.context("Missing turn position")?.parse()?;
                } else {
                    position = payload["order"].as_u64().context("Missing segment order")?;
                    ensure!(payload["turn_id"].is_string(), "Missing segment parent");
                }
            }
            if row.kind == "segment" {
                if segment_settled(&payload) {
                    self.streams.remove(&row.id);
                } else if let Some(stream) = self.streams.get(&row.id) {
                    *text_slot(&mut payload) = Value::String(stream.text.clone());
                }
            }
            table.insert(
                row.id,
                Entry {
                    revision,
                    position,
                    payload,
                },
            );
        }
        // A loaded history mounts the transcript, so publish the page only after validation.
        if page {
            self.generation = Some(batch.generation);
            self.before = batch.older_cursor;
        }
        if !self.thinking.turn.is_empty() && !self.current_turn(&self.thinking.turn) {
            self.thinking = Thinking::default();
        }
        Ok(())
    }

    fn current_turn(&self, id: &str) -> bool {
        self.latest_assistant().is_some_and(|t| {
            t["id"] == id && matches!(t["status"].as_str(), Some("pending" | "streaming"))
        })
    }

    pub fn report_thinking(&mut self, id: &str, event: &Value) {
        let (Some(turn), Some(sequence), Some(active)) = (
            event["turn_id"].as_str(),
            event["stream_sequence"].as_u64(),
            event["active"].as_bool(),
        ) else {
            return;
        };
        if event["conversation_id"] != id
            || !self.current_turn(turn)
            || sequence <= self.thinking.sequence
        {
            return;
        }
        // Keep the stop sequence so an older frame can't restart the timer.
        let progress = &mut self.thinking;
        progress.turn = turn.to_owned();
        progress.sequence = sequence;
        if active {
            progress.elapsed.get_or_insert_with(|| {
                Duration::from_millis(event["elapsed_ms"].as_u64().unwrap_or_default())
            });
            progress.tokens = event["estimated_tokens"].as_u64().or(progress.tokens);
        } else {
            progress.elapsed = None;
            progress.tokens = None;
        }
    }

    // Deltas can precede the first committed row. Never let a duplicate, gap or
    // late chunk overwrite a completed answer. A full segment_text heals gaps.
    // Return the changed row once it exists. Earlier frames stay in streams for merge.
    pub fn delta(&mut self, event: &Value) -> Option<&Value> {
        let id = event["segment_id"].as_str()?;
        let turn = event["turn_id"].as_str()?;
        let sequence = event["stream_sequence"].as_u64()?;
        let mut segment = self.segments.get_mut(id).map(|row| &mut row.payload);
        let previous = self.streams.get(id);
        if self
            .turns
            .get(turn)
            .is_some_and(|row| settled(&row.payload))
            || segment
                .as_ref()
                .is_some_and(|s| s["turn_id"] != turn || segment_settled(s))
            || previous.is_some_and(|s| sequence <= s.sequence)
        {
            return None;
        }
        let text = match event["delta_kind"].as_str() {
            Some("segment_text") => event["text"].as_str()?.to_owned(),
            Some("segment_delta")
                if previous.map(|s| s.sequence) == event["prev_stream_sequence"].as_u64() =>
            {
                let delta = event["delta"].as_str()?;
                let mut text = self.streams.remove(id).map(|s| s.text).unwrap_or_else(|| {
                    segment
                        .as_deref_mut()
                        .and_then(|s| text_slot(s).as_str())
                        .unwrap_or_default()
                        .to_owned()
                });
                text.push_str(delta);
                text
            }
            _ => return None,
        };
        let stream = self
            .streams
            .entry(id.to_owned())
            .insert_entry(Stream { sequence, text });
        let segment = segment?;
        *text_slot(segment) = Value::String(stream.get().text.clone());
        Some(segment)
    }

    // ponytail: sort the loaded pages on committed changes.
    pub fn ordered_turns(&self) -> Vec<&Value> {
        let mut turns: Vec<_> = self
            .turns
            .iter()
            .filter(|(_, r)| !r.payload.is_null())
            .collect();
        turns.sort_unstable_by_key(|(id, r)| (r.position, *id));
        turns.into_iter().map(|(_, r)| &r.payload).collect()
    }

    pub fn has_reply(&self) -> bool {
        self.turns
            .values()
            .any(|t| t.payload["role"] == "assistant" && t.payload["status"] == "complete")
    }

    pub fn latest_assistant(&self) -> Option<&Value> {
        self.turns
            .iter()
            .filter(|(_, r)| r.payload["role"] == "assistant")
            .max_by_key(|(id, r)| (r.position, *id))
            .map(|(_, r)| &r.payload)
    }

    pub fn ordered_segments(&self) -> Vec<&Value> {
        let mut segments: Vec<_> = self
            .segments
            .iter()
            .filter_map(|(id, r)| {
                let parent = self.turns.get(r.payload["turn_id"].as_str()?)?;
                (!parent.payload.is_null())
                    .then_some(((parent.position, r.position, id), &r.payload))
            })
            .collect();
        segments.sort_unstable_by_key(|(key, _)| *key);
        segments.into_iter().map(|(_, s)| s).collect()
    }

    pub fn ordered(&self) -> (Vec<&Value>, Vec<&Value>) {
        (self.ordered_turns(), self.ordered_segments())
    }
}

fn segment_settled(segment: &Value) -> bool {
    settled(segment) || !segment["completed_at"].is_null()
}

fn settled(payload: &Value) -> bool {
    payload.is_null() || matches!(payload["status"].as_str(), Some("complete" | "failed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn batch(rows: Value) -> Batch {
        serde_json::from_value(json!({"generation":"db", "rows": rows})).unwrap()
    }

    fn turn(id: &str, position: u64) -> Value {
        json!({"kind":"turn", "id":id, "position":position.to_string(), "revision":"9",
            "conversation_id":"chat", "deleted":false, "payload":{"id":id, "status":"streaming"}})
    }

    fn segment() -> Value {
        json!({"kind":"segment", "id":"s", "revision":"9", "conversation_id":"chat",
            "deleted":false, "payload":{"id":"s","turn_id":"t","order":1,"content":"First"}})
    }

    fn open() -> History {
        let mut history = History::default();
        history
            .merge(
                "chat",
                batch(json!([
                    {"kind":"conversation", "id":"chat","revision":"9","conversation_id":"chat",
                        "deleted":false, "payload":{}}, turn("t", 11)
                ])),
                true,
            )
            .unwrap();
        history
    }

    #[test]
    fn thinking_is_scoped_to_one_live_turn_and_survives_only_newer_reports() {
        let mut h = open();
        let mut assistant = turn("a", 12);
        assistant["payload"]["role"] = json!("assistant");
        h.merge("chat", batch(json!([assistant])), false).unwrap();
        let mut report = json!({"conversation_id":"chat","turn_id":"a","active":true,
            "stream_sequence":3,"elapsed_ms":61400});
        h.report_thinking("other", &report);
        assert!(h.thinking.elapsed.is_none());
        h.report_thinking("chat", &report);
        assert_eq!(h.thinking.tokens, None);
        report["elapsed_ms"] = Value::Null;
        report["estimated_tokens"] = json!(120);
        report["stream_sequence"] = json!(4);
        h.report_thinking("chat", &report);
        assert_eq!(h.thinking.elapsed, Some(Duration::from_millis(61400)));
        assert_eq!(h.thinking.tokens, Some(120));
        let mut stop =
            json!({"conversation_id":"chat","turn_id":"other","active":false,"stream_sequence":5});
        h.report_thinking("chat", &stop);
        assert!(h.thinking.elapsed.is_some());
        stop["turn_id"] = json!("a");
        h.report_thinking("chat", &stop);
        h.report_thinking("chat", &report);
        assert!(h.thinking.elapsed.is_none() && h.thinking.tokens.is_none());
        report["stream_sequence"] = json!(6);
        h.report_thinking("chat", &report);
        assert_eq!(h.thinking.elapsed, Some(Duration::ZERO));
        assistant["payload"]["status"] = json!("failed");
        assistant["revision"] = json!("10");
        h.merge("chat", batch(json!([assistant])), false).unwrap();
        h.report_thinking("chat", &report);
        assert!(h.thinking.elapsed.is_none());
    }

    #[test]
    fn latest_assistant_tracks_order_across_prepends_and_deletion() {
        let mut history = open();
        let mut recent = turn("recent", 8);
        recent["payload"]["role"] = json!("assistant");
        let mut older = turn("older", 3);
        older["payload"]["role"] = json!("assistant");
        older["payload"]["token_usage"] = json!({"context":{"window_tokens":8000}});
        history
            .merge("chat", batch(json!([recent])), false)
            .unwrap();
        history.merge("chat", batch(json!([older])), true).unwrap();
        assert_eq!(history.latest_assistant().unwrap()["id"], "recent");
        recent["revision"] = json!("10");
        recent["deleted"] = json!(true);
        history
            .merge("chat", batch(json!([recent])), false)
            .unwrap();
        assert_eq!(history.latest_assistant().unwrap()["id"], "older");
    }

    #[test]
    fn sent_file_actions_require_the_exact_live_user_turn() {
        let mut history = open();
        let mut row = turn("older", 1);
        let file = json!({"id":"a", "filename":"map", "size_bytes":3, "media_type":"text/plain"});
        row["payload"]["role"] = json!("user");
        row["payload"]["attachments"] = json!([file]);
        history.merge("chat", batch(json!([row])), true).unwrap();
        let mut file: crate::attachments::Attachment = serde_json::from_value(file).unwrap();
        assert!(history.has_file("older", &file));
        assert!(!history.has_file("t", &file));
        file.id = "b".into();
        assert!(!history.has_file("older", &file));
        file.id = "a".into();
        row["revision"] = json!("10");
        row["deleted"] = json!(true);
        history.merge("chat", batch(json!([row])), false).unwrap();
        assert!(!history.has_file("older", &file));
    }

    #[test]
    fn tied_positions_follow_page_order_by_id() {
        let mut history = open();
        let mut first = segment();
        first["id"] = json!("a");
        first["payload"]["id"] = json!("a");
        let rows = batch(json!([turn("b", 11), segment(), first]));
        history.merge("chat", rows, false).unwrap();
        let (turns, segments) = history.ordered();
        assert_eq!(turns[0]["id"], "b");
        assert_eq!(segments[0]["id"], "a");
    }

    #[test]
    fn older_page_does_not_revive_a_deleted_turn_or_replace_newer_rows() {
        let mut history = open();
        let deleted = json!({"kind":"turn","id":"old","conversation_id":"chat",
            "deleted":true,"revision":"10","payload":null});
        history
            .merge("chat", batch(json!([deleted])), false)
            .unwrap();
        let earlier = batch(json!([turn("old", 1), turn("earlier", 2), turn("t", 0)]));
        history.merge("chat", earlier, true).unwrap();
        let (turns, _) = history.ordered();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0]["id"], "earlier");
        assert_eq!(turns[1]["id"], "t");
        let mut reset = batch(json!([]));
        reset.generation = "different".into();
        assert!(history.merge("chat", reset, true).is_err());
    }

    #[test]
    fn text_before_row_gaps_replay_and_final_commit() {
        let mut history = open();
        let mut event = json!({"turn_id":"t", "segment_id":"s", "delta_kind":"segment_text",
            "stream_sequence":1, "text":"First part"});
        assert!(history.delta(&event).is_none());
        history
            .merge("chat", batch(json!([segment()])), false)
            .unwrap();
        assert_eq!(history.ordered().1[0]["content"], "First part");
        let chunk = json!({"turn_id":"t", "segment_id":"s", "delta_kind":"segment_delta",
            "stream_sequence":2, "prev_stream_sequence":1, "delta":" and second"});
        assert!(history.delta(&chunk).is_some());
        assert!(history.delta(&chunk).is_none());
        assert_eq!(history.ordered().1[0]["content"], "First part and second");
        let mut gap = chunk;
        gap["stream_sequence"] = json!(4);
        gap["prev_stream_sequence"] = json!(3);
        assert!(history.delta(&gap).is_none());
        event["stream_sequence"] = json!(5);
        event["text"] = json!("Replayed");
        assert!(history.delta(&event).is_some());
        assert_eq!(history.ordered().1[0]["content"], "Replayed");
        let mut done = segment();
        done["payload"]["status"] = json!("complete");
        done["payload"]["content"] = json!("Final");
        done["revision"] = json!("10");
        history.merge("chat", batch(json!([done])), false).unwrap();
        assert!(history.delta(&event).is_none());
        assert_eq!(history.ordered().1[0]["content"], "Final");
    }

    #[test]
    fn cache_bounds_evict_lru_enforces_identity_and_clears_transient_state() {
        let id_of = |handle: &str, generation: &str| HistoryIdentity {
            project_path: "/east".into(),
            created_at: "t0".into(),
            handle: handle.into(),
            generation: generation.into(),
        };

        // 1. Transient thinking + stream sequence clear on stash so replay is accepted.
        let mut h = open();
        h.cursor_revision = Some(9);
        let mut assistant = turn("a", 12);
        assistant["payload"]["role"] = json!("assistant");
        h.merge("chat", batch(json!([assistant, segment()])), false)
            .unwrap();
        h.report_thinking(
            "chat",
            &json!({"conversation_id":"chat","turn_id":"a","active":true,
                "stream_sequence":5,"elapsed_ms":12000}),
        );
        assert!(
            h.delta(&json!({"turn_id":"t","segment_id":"s",
            "delta_kind":"segment_text","stream_sequence":5,"text":"Streaming"}))
                .is_some()
        );
        let mut cache = HistoryCache::default();
        cache.put("chat".into(), id_of("bay", "db"), h);

        // Wrong identity evicts and rejects the entry.
        assert!(cache.take("chat", &id_of("other", "db")).is_none());
        assert_eq!(cache.len(), 0);

        let mut h2 = open();
        h2.cursor_revision = Some(9);
        h2.merge("chat", batch(json!([segment()])), false).unwrap();
        assert!(
            h2.delta(&json!({"turn_id":"t","segment_id":"s",
            "delta_kind":"segment_text","stream_sequence":5,"text":"Before"}))
                .is_some()
        );
        cache.put("chat".into(), id_of("bay", "db"), h2);
        let mut restored = cache.take("chat", &id_of("bay", "db")).unwrap();
        assert!(restored.thinking.elapsed.is_none());
        // Lower or equal stream_sequence segment_text replay is accepted after clear_transient.
        assert!(
            restored
                .delta(&json!({"turn_id":"t","segment_id":"s",
            "delta_kind":"segment_text","stream_sequence":2,"text":"Replayed"}))
                .is_some()
        );
        assert_eq!(restored.ordered().1[0]["content"], "Replayed");

        // 2. LRU eviction enforces MAX_CACHED_CHATS.
        for i in 0..(MAX_CACHED_CHATS + 3) {
            let mut item = open();
            item.cursor_revision = Some(i as u64);
            cache.put(format!("c{i}"), id_of("bay", "db"), item);
        }
        assert_eq!(cache.len(), MAX_CACHED_CHATS);
        assert!(cache.take("c0", &id_of("bay", "db")).is_none());
        assert!(cache.take("c2", &id_of("bay", "db")).is_none());
        assert!(cache.take("c3", &id_of("bay", "db")).is_some());

        // 3. Oversized chat is never retained.
        let mut huge = History {
            generation: Some("db".into()),
            cursor_revision: Some(1),
            ..Default::default()
        };
        for i in 0..=MAX_CACHED_ROWS {
            huge.turns.insert(
                format!("t{i}"),
                Entry {
                    revision: 1,
                    position: i as u64,
                    payload: json!({"id": format!("t{i}")}),
                },
            );
        }
        let before_len = cache.len();
        cache.put("huge".into(), id_of("bay", "db"), huge);
        assert_eq!(cache.len(), before_len);
        assert!(cache.take("huge", &id_of("bay", "db")).is_none());
    }
}
