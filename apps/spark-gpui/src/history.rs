//! Merge older pages, committed changes and transient text from Spark's live API.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashMap, time::Duration};

#[derive(Deserialize)]
pub struct Batch {
    pub generation: String,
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
    pub thinking: Thinking,
    pub generation: Option<String>,
    pub live_revision: u64,
    pub before: Option<String>,
    turns: HashMap<String, Entry>,
    segments: HashMap<String, Entry>,
    streams: HashMap<String, Stream>,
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
            self.generation = Some(batch.generation);
        }
        if page {
            self.before = batch.older_cursor;
        }
        for row in batch.rows {
            ensure!(row.conversation_id == id, "Unexpected conversation");
            let table = match row.kind.as_str() {
                "conversation" if row.deleted => anyhow::bail!("Conversation deleted"),
                "turn" => &mut self.turns,
                "segment" => &mut self.segments,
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
            if !row.deleted {
                ensure!(payload["id"] == row.id, "Unexpected transcript row");
                if row.kind == "turn" {
                    position = row.position.context("Missing turn position")?.parse()?;
                } else {
                    position = payload["order"].as_u64().context("Missing segment order")?;
                    ensure!(payload["turn_id"].is_string(), "Missing segment parent");
                }
            }
            if row.kind == "segment" {
                if row.deleted || !payload["completed_at"].is_null() || settled(&payload) {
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
    pub fn delta(&mut self, event: &Value) -> bool {
        let (Some(id), Some(turn), Some(sequence)) = (
            event["segment_id"].as_str(),
            event["turn_id"].as_str(),
            event["stream_sequence"].as_u64(),
        ) else {
            return false;
        };
        let mut segment = self.segments.get_mut(id).map(|row| &mut row.payload);
        let previous = self.streams.get(id);
        if self
            .turns
            .get(turn)
            .is_some_and(|row| settled(&row.payload))
            || segment
                .as_ref()
                .is_some_and(|s| s["turn_id"] != turn || !s["completed_at"].is_null() || settled(s))
            || previous.is_some_and(|s| sequence <= s.sequence)
        {
            return false;
        }
        let text = match event["delta_kind"].as_str() {
            Some("segment_text") => {
                let Some(text) = event["text"].as_str() else {
                    return false;
                };
                text.to_owned()
            }
            Some("segment_delta")
                if previous.map(|s| s.sequence) == event["prev_stream_sequence"].as_u64() =>
            {
                let Some(delta) = event["delta"].as_str() else {
                    return false;
                };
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
            _ => return false,
        };
        if let Some(segment) = segment {
            *text_slot(segment) = Value::String(text.clone());
        }
        self.streams
            .insert(id.to_owned(), Stream { sequence, text });
        true
    }

    // ponytail: sort the loaded pages. Cache order if large windows make token updates slow.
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

    pub fn ordered(&self) -> (Vec<&Value>, Vec<&Value>) {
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
        (
            self.ordered_turns(),
            segments.into_iter().map(|(_, s)| s).collect(),
        )
    }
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
        assert!(history.delta(&event));
        history
            .merge("chat", batch(json!([segment()])), false)
            .unwrap();
        assert_eq!(history.ordered().1[0]["content"], "First part");
        let chunk = json!({"turn_id":"t", "segment_id":"s", "delta_kind":"segment_delta",
            "stream_sequence":2, "prev_stream_sequence":1, "delta":" and second"});
        assert!(history.delta(&chunk));
        assert!(!history.delta(&chunk));
        assert_eq!(history.ordered().1[0]["content"], "First part and second");
        let mut gap = chunk;
        gap["stream_sequence"] = json!(4);
        gap["prev_stream_sequence"] = json!(3);
        assert!(!history.delta(&gap));
        event["stream_sequence"] = json!(5);
        event["text"] = json!("Replayed");
        assert!(history.delta(&event));
        assert_eq!(history.ordered().1[0]["content"], "Replayed");
        let mut done = segment();
        done["payload"]["status"] = json!("complete");
        done["payload"]["content"] = json!("Final");
        done["revision"] = json!("10");
        history.merge("chat", batch(json!([done])), false).unwrap();
        assert!(!history.delta(&event));
        assert_eq!(history.ordered().1[0]["content"], "Final");
    }
}
