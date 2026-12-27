//! Local graph controls. The live summaries own delivery and running state.
use super::*;
use futures_util::future::join_all;
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Action {
    Pause,
    Resume,
    Interrupt,
    Confirm,
    Cancel,
}

#[derive(Default)]
pub(super) struct Controls {
    pub open: bool,
    pub epoch: u64,
    pub selected: HashSet<String>,
    pub busy: bool,
    pub notice: Option<String>,
    pub results: Vec<String>,
    members: HashSet<String>,
    hidden: HashSet<String>,
    turns: HashMap<String, String>,
    // Once confirmed, the second check follows the turns across navigation.
    confirmed: HashMap<String, String>,
}

impl Controls {
    fn clear(&mut self) {
        self.epoch += 1;
        self.selected.clear();
        self.turns.clear();
    }

    pub fn confirming(&self) -> bool {
        !self.turns.is_empty()
    }

    pub fn close(&mut self) {
        self.results.clear();
        self.notice = None;
        self.clear();
        self.open = false;
        self.members.clear();
        self.hidden.clear();
    }

    pub fn invalidate(&mut self) {
        if !self.selected.is_empty() {
            self.notice = Some("Chats changed. Review the list and select again.".into());
        }
        self.clear();
    }

    // Inspect each event, even when several arrive before the next render.
    pub fn observe(&mut self, id: &str, old: Option<&Chat>, new: &Chat) {
        if (self.selected.contains(id) || self.confirmed.contains_key(id))
            && old.is_none_or(|c| {
                c.project_path != new.project_path
                    || c.created_at != new.created_at
                    || c.handle != new.handle
                    || c.title != new.title
                    || c.running != new.running
                    || c.needs_attention != new.needs_attention
                    || c.metadata.last_user_activity_at != new.metadata.last_user_activity_at
                    || c.metadata.inbox_paused != new.metadata.inbox_paused
            })
        {
            self.confirmed.remove(id);
            self.invalidate();
        }
    }
}

fn current_turn(data: Value, id: &str, project: &str) -> Result<String> {
    let page: Batch = serde_json::from_value(data)?;
    let current = page.rows.iter().any(|r| {
        r.id == id
            && !r.deleted
            && r.kind == "conversation"
            && r.payload["project_path"] == project
            && r.payload["running"] == true
            && r.payload["needs_attention"] == false
    });
    let mut turns = page.rows.iter().filter(|r| {
        r.kind == "turn"
            && !r.deleted
            && r.conversation_id == id
            && r.payload["role"] == "assistant"
            && matches!(r.payload["status"].as_str(), Some("streaming" | "pending"))
    });
    if current
        && let Some(turn) = turns.next()
        && !turn.id.is_empty()
        && turns.next().is_none()
    {
        return Ok(turn.id.clone());
    }
    anyhow::bail!("Could not verify the working turn")
}

fn outcome(action: Action, ack: Result<Value>) -> Result<&'static str> {
    let value = ack?;
    match action {
        Action::Pause if value["paused"] == true => Ok("Inbox paused"),
        Action::Resume if value["paused"] == false => Ok("Inbox resumed"),
        Action::Confirm if value["interrupted"] == true => Ok("Stop requested"),
        Action::Confirm if value["interrupted"] == false => anyhow::bail!("No turn interrupted"),
        _ => anyhow::bail!("Unexpected acknowledgement"),
    }
}

impl Spark {
    pub(super) fn check_controls(&mut self) {
        if !self.controls.open {
            return;
        }
        if !self.panel_is(Panel::Graph) {
            self.controls.close();
            return;
        }
        let d = self.graph_detail();
        let changed = |ids: &[&str], known: &HashSet<String>| {
            ids.len() != known.len() || ids.iter().any(|id| !known.contains(*id))
        };
        if changed(&d.members, &self.controls.members) || changed(&d.hidden, &self.controls.hidden)
        {
            let members = d.members.into_iter().map(str::to_owned).collect();
            let hidden = d.hidden.into_iter().map(str::to_owned).collect();
            self.controls.invalidate();
            self.controls.members = members;
            self.controls.hidden = hidden;
        }
    }

    pub(super) fn controls_ready(&self) -> bool {
        self.panel_is(Panel::Graph)
            && self.controls.open
            && !self.controls.busy
            && !self.graph.choosing
            && self.graph_status().is_none()
            && !self.projects_busy()
    }

    pub(super) fn toggle_control(&mut self, epoch: u64, id: &str, cx: &mut Context<Self>) {
        self.check_controls();
        if !self.controls_ready()
            || self.controls.epoch != epoch
            || self.controls.confirming()
            || !self.controls.members.contains(id)
        {
            return;
        }
        let c = &mut self.controls;
        c.epoch += 1;
        c.notice = None;
        c.results.clear();
        if !c.selected.remove(id) {
            c.selected.insert(id.to_owned());
        }
        cx.notify();
    }

    pub(super) fn control_action(
        &mut self,
        epoch: u64,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.check_controls();
        if self.controls.epoch != epoch || self.controls.selected.is_empty() {
            return;
        }
        self.picker_focus.focus(window, cx);
        if action == Action::Cancel && self.controls.confirming() {
            self.controls.turns.clear();
            self.controls.epoch += 1;
            cx.notify();
            return;
        }
        if !self.controls_ready()
            || action == Action::Cancel
            || self.controls.confirming() != (action == Action::Confirm)
        {
            return;
        }
        let interrupt = matches!(action, Action::Interrupt | Action::Confirm);
        let targets: Vec<_> = self
            .graph_detail()
            .members
            .into_iter()
            .filter(|id| {
                self.controls.selected.contains(*id)
                    && (!interrupt || self.agent_state(id) == "Working")
            })
            .map(|id| {
                (
                    id.to_owned(),
                    self.chats[id].project_path.clone(),
                    graph_view::chat_full(id, &self.chats, &self.projects),
                )
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        self.controls.busy = true;
        self.controls.notice = None;
        cx.notify();
        if !interrupt {
            self.dispatch_controls(action, targets, cx);
            return;
        }

        // Capture the actual turn at review, then verify it on confirmation.
        // The server only accepts a chat and project, so this cannot be atomic.
        if action == Action::Confirm {
            self.controls.confirmed = std::mem::take(&mut self.controls.turns);
            self.controls.clear();
        }
        let generation = self.summary_generation.clone();
        let api = self.api.clone();
        cx.spawn(async move |this, cx| {
            let reads = targets.iter().map(|(id, path, label)| {
                let read = api.latest(id, path);
                async move {
                    let turn = api::json(read)
                        .await
                        .and_then(|data| current_turn(data, id, path));
                    (id.clone(), label.clone(), turn)
                }
            });
            let checked = join_all(reads).await;
            let _ = this.update(cx, |v, cx| {
                v.controls.busy = false;
                cx.notify();
                v.check_controls();
                if action == Action::Interrupt && v.controls.epoch != epoch {
                    return;
                }
                let confirmed = std::mem::take(&mut v.controls.confirmed);
                let mut turns = HashMap::new();
                for (id, label, turn) in checked {
                    match turn {
                        Ok(turn)
                            if action == Action::Interrupt
                                || confirmed.get(&id) == Some(&turn) =>
                        {
                            turns.insert(id, turn);
                        }
                        Ok(_) => v.controls.results.push(format!("Turn changed · {label}")),
                        Err(e) => v.controls.results.push(format!("{label} · {e}")),
                    }
                }
                let ready = if action == Action::Confirm {
                    !v.disconnected && generation.is_some() && v.summary_generation == generation
                        && turns == confirmed && targets.iter().all(|(id, path, _)| {
                            !v.deleting_chat(id) && v.chats.get(id).is_some_and(|c| c.running && !c.needs_attention && &c.project_path == path)
                        })
                } else {
                    v.controls_ready()
                };
                if !ready || !v.controls.results.is_empty() {
                    v.controls.clear();
                    v.controls.notice = Some(
                        "Nothing interrupted. Could not verify the same working turns. Review and select again.".into(),
                    );
                } else if action == Action::Interrupt {
                    v.controls.turns = turns;
                    v.controls.epoch += 1;
                } else {
                    v.dispatch_controls(action, targets, cx);
                }
            });
        })
        .detach();
    }

    fn dispatch_controls(
        &mut self,
        action: Action,
        targets: Vec<(String, String, String)>,
        cx: &mut Context<Self>,
    ) {
        self.controls.clear();
        self.controls.busy = true;
        let writes = targets.into_iter().map(|(id, path, label)| {
            let request = if action == Action::Confirm {
                self.api.interrupt(&id, &path)
            } else {
                self.api.pause_inbox(&id, action == Action::Pause)
            };
            async move { (label, outcome(action, api::json(request).await)) }
        });
        let batch = join_all(writes);
        cx.spawn(async move |this, cx| {
            let replies = batch.await;
            let _ = this.update(cx, |v, cx| {
                let c = &mut v.controls;
                c.busy = false;
                let ok = replies.iter().filter(|(_, r)| r.is_ok()).count();
                let verb = match action {
                    Action::Pause => "Pause",
                    Action::Resume => "Resume",
                    _ => "Interrupt",
                };
                let total = replies.len();
                let noun = if total == 1 { "chat" } else { "chats" };
                c.notice = Some(format!("{verb} confirmed for {ok} of {total} {noun}."));
                c.results = replies
                    .into_iter()
                    .map(|(label, r)| match r {
                        Ok(status) => format!("{status} · {label}"),
                        Err(error) => format!("Unconfirmed · {label} · {error}"),
                    })
                    .collect();
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_action_requires_its_own_boolean_acknowledgement() {
        for (action, key, expected) in [
            (Action::Pause, "paused", true),
            (Action::Resume, "paused", false),
            (Action::Confirm, "interrupted", true),
        ] {
            assert!(outcome(action, Ok(json!({(key):expected}))).is_ok());
            for bad in [
                json!({}),
                json!({(key):!expected}),
                json!({(key):expected.to_string()}),
            ] {
                assert!(outcome(action, Ok(bad)).is_err());
            }
        }
    }

    #[test]
    fn interrupt_requires_one_working_assistant_in_the_intended_chat() {
        let mut page = json!({"generation":"1","rows":[
            {"kind":"conversation","id":"west","conversation_id":"west","revision":"4","deleted":false,
                "payload":{"project_path":"/west","running":true,"needs_attention":false}},
            {"kind":"turn","id":"turn-a","conversation_id":"west","revision":"4","deleted":false,
                "payload":{"role":"assistant","status":"streaming"}}
        ]});
        let check = |data| current_turn(data, "west", "/west");
        assert_eq!(check(page.clone()).unwrap(), "turn-a");
        assert!(current_turn(page.clone(), "west", "/east").is_err());
        for (pointer, bad) in [
            ("/rows/0/payload/needs_attention", json!(true)),
            ("/rows/0/payload/running", json!(false)),
            ("/rows/1/conversation_id", json!("east")),
            ("/rows/1/payload/status", json!("queued")),
            ("/rows/1/deleted", json!(true)),
        ] {
            let mut changed = page.clone();
            *changed.pointer_mut(pointer).unwrap() = bad;
            assert!(check(changed).is_err());
        }
        let mut other = page["rows"][1].clone();
        other["id"] = json!("turn-b");
        page["rows"].as_array_mut().unwrap().push(other);
        assert!(check(page).is_err());
    }

    #[test]
    fn intervening_work_invalidates_review_even_if_the_state_changes_back() {
        let mut controls = Controls::default();
        controls.selected.extend(["east".into(), "west".into()]);
        controls.turns.insert("west".into(), "first".into());
        let idle = Chat::default();
        let running = Chat {
            running: true,
            ..Default::default()
        };
        controls.observe("other", Some(&idle), &running);
        assert!(controls.confirming());
        controls.observe("east", Some(&idle), &running);
        controls.observe("east", Some(&running), &idle);
        assert!(!controls.confirming());
        assert!(controls.selected.is_empty() && controls.notice.is_some());
        controls.confirmed.insert("west".into(), "first".into());
        controls.close();
        assert!(controls.confirmed.contains_key("west"));
        controls.observe("west", Some(&running), &idle);
        assert!(controls.confirmed.is_empty());
    }
}
