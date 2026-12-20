//! Follow a hosted topic using the follower's outbound link only.
use super::*;
use crate::board::{board_key, remote_thread};
use serde_json::json;
use spark_storage::{conversation::NewInboxEvent, BoardBinding, ConversationRepository};
use spark_triggers::{serialize_trigger, state, TriggerDefinition, TriggerState};
use std::collections::BTreeMap;

/// One page per host, project and topic per tick, starting at the oldest
/// follower's cursor. Newer followers filter the same page independently.
pub struct BoardPoll {
    host: BoardBinding,
    topic: i64,
    after: i64,
    followers: Vec<(TriggerDefinition, TriggerState, String)>,
}

impl BoardPoll {
    pub fn pending(settings: &SparkSettings) -> WorkspaceResult<Vec<Self>> {
        let mut polls = BTreeMap::new();
        for (definition, state, handle) in
            TriggerRepositories::from_settings(settings).remote_board_follows()?
        {
            let host = state.board_binding.clone().unwrap();
            let topic = definition.source["topic_id"].as_i64().unwrap();
            let cursor = state.board_cursor.unwrap();
            let key = (board_key(&host.environment_id, &host.project_path), topic);
            let poll = polls.entry(key).or_insert_with(|| Self {
                host,
                topic,
                after: cursor,
                followers: Vec::new(),
            });
            poll.after = poll.after.min(cursor);
            poll.followers.push((definition, state, handle));
        }
        Ok(polls.into_values().collect())
    }

    pub fn fetch(&self, settings: &SparkSettings) -> WorkspaceResult<Value> {
        remote_thread(
            settings,
            &self.host,
            self.topic,
            100,
            None,
            Some(self.after),
        )
    }
}

fn event(request: &TriggerActivationRequest, batch_id: Option<String>) -> NewInboxEvent {
    let mut post = inbox::trigger_post(request);
    if let Some(message) = &request.action.message {
        post.payload["message"] = json!(message);
    }
    NewInboxEvent {
        id: batch_id
            .or(post.id)
            .expect("board deliveries have stable ids"),
        kind: post.kind,
        source: request.trigger_id.clone(),
        payload: post.payload,
    }
}

impl WorkspaceTriggerService {
    pub fn finish_board_poll(
        &self,
        poll: BoardPoll,
        page: WorkspaceResult<Value>,
    ) -> WorkspaceResult<Vec<TriggerActivationOutcome>> {
        let repos = TriggerRepositories::from_settings(&self.settings);
        let chats = ConversationRepository::new(self.store.clone());
        let mut outcomes = Vec::new();
        for (definition, expected, handle) in poll.followers {
            let project = &definition.project_path;
            let id = &definition.id;
            if repos.definitions(project)?.get(id)?.as_ref() != Some(&definition) {
                continue;
            }
            let states = repos.runtime_state(project)?;
            let mut payload = json!({"topic_id":poll.topic});
            let mut saved = None;
            let target = expected.conversation_id.as_deref().unwrap();
            let mut inserted = false;
            let result = (|| -> WorkspaceResult<()> {
                let page = page
                    .as_ref()
                    .map_err(|e| WorkspaceError::ServiceUnavailable(e.detail()))?;
                let cursor = expected.board_cursor.unwrap();
                let replies = page["replies"]
                    .as_array()
                    .ok_or_else(|| WorkspaceError::Validation("Missing board replies.".into()))?;
                let Some(end) = replies
                    .last()
                    .and_then(|r| r["id"].as_i64())
                    .filter(|end| *end > cursor)
                else {
                    return Ok(());
                };
                let me = format!("{handle}@{}", self.store.environment_id());
                let latest = replies
                    .iter()
                    .rev()
                    .find(|r| r["id"].as_i64().is_some_and(|id| id > cursor) && r["author"] != me);
                if let Some(reply) = latest {
                    payload["reply_id"] = reply["id"].clone();
                    payload["author"] = reply["author"].clone();
                }
                let request = TriggerActivationRequest {
                    trigger_id: id.clone(),
                    project_path: project.clone(),
                    trigger_name: definition.name.clone(),
                    source_type: definition.source_type.clone(),
                    action: expected.bind(definition.clone()).action,
                    source_payload: payload.clone(),
                    delivery_id: None,
                };
                // Inbox ids are scoped to the chat. Duplicate follows of one topic
                // share a wake even when they live in different trigger files.
                let key = board_key(&poll.host.environment_id, &poll.host.project_path);
                let delivery = format!("board_reply:{key}:{}:{end}", poll.topic);
                let mut committed = None;
                inserted = chats
                    .append_inbox_event_with(target, event(&request, Some(delivery)), |db| {
                        committed =
                            states.update_board_in(db, &definition, &expected, |state| {
                                state.board_cursor = Some(end);
                                state.last_error = None;
                                if latest.is_some() {
                                    state::record_success(
                                        state,
                                        spark_common::iso_now(),
                                        "Board replies delivered to conversation.",
                                    );
                                }
                            })?;
                        Ok(committed.is_some() && latest.is_some())
                    })?
                    .is_some();
                saved = committed;
                Ok(())
            })();
            if inserted {
                // The inbox is durable. A processing error cannot undo this delivery.
                inbox::process_conversation(&self.settings, &self.store, target)?;
            }
            let error = result.err().map(|e| e.detail());
            if saved.is_none() && error != expected.last_error {
                states.update_existing(id, |state| {
                    if *state == expected {
                        if let Some(reason) = &error {
                            state::record_failure(state, spark_common::iso_now(), reason);
                        } else {
                            state.last_error = None;
                        }
                        saved = Some(state.clone());
                    }
                })?;
            }
            if let Some(state) = saved {
                if payload["reply_id"].is_null() && state.last_error == expected.last_error {
                    continue;
                }
                outcomes.push(TriggerActivationOutcome {
                    trigger_id: id.clone(),
                    source_type: definition.source_type.clone(),
                    status: if error.is_some() { "failed" } else { "success" }.into(),
                    message: error.unwrap_or_else(|| "Board follow caught up.".into()),
                    source_payload: payload,
                    trigger: serialize_trigger(definition, state, None),
                });
            }
        }
        Ok(outcomes)
    }
}

// A join can commit between the local post and its notification.
impl WorkspaceTriggerActivationSink {
    pub(super) fn append_local_reply(
        &self,
        target: &str,
        request: &TriggerActivationRequest,
    ) -> WorkspaceResult<bool> {
        let repositories = TriggerRepositories::from_settings(&self.settings);
        let project = &request.project_path;
        let Some(definition) = repositories
            .definitions(project)?
            .get(&request.trigger_id)?
        else {
            return Ok(false);
        };
        let states = repositories.runtime_state(project)?;
        let expected = states.load(&definition.id)?;
        if definition.source_type != spark_triggers::SOURCE_BOARD_REPLY
            || expected.board_binding.is_some()
            || expected.bind(definition.clone()).action != request.action
            || definition.source["topic_id"] != request.source_payload["topic_id"]
        {
            return Ok(false);
        }
        let inserted = ConversationRepository::new(self.store.clone()).append_inbox_event_with(
            target,
            event(request, None),
            |db| {
                Ok(states
                    .update_board_in(db, &definition, &expected, |_| {})?
                    .is_some())
            },
        )?;
        Ok(inserted.is_some())
    }
}
