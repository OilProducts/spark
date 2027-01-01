//! Read the other machines from home's saved links. The mounted workspace
//! already has live summaries and never supplies a second hop.
use super::*;
use futures_util::{StreamExt, stream::FuturesUnordered};
use transcript::PeerChat;

// Neither component of an address can contain a control character. These
// keys stay inside the graph. Never put a peer into Spark's active chats.
pub(super) fn key(machine: &str, id: &str) -> String {
    format!("{machine}\x1f{id}")
}

pub(super) struct Agent {
    pub chat: Chat,
    pub target: PeerChat,
}

#[derive(Default)]
pub(super) struct Snapshot {
    pub agents: HashMap<String, Agent>,
    pub messages: Vec<Message>,
    pub requests: Vec<Request>,
}

fn snapshot(mut data: Value, machine: &str, active: &str, label: &str) -> Result<Snapshot> {
    ensure!(data["environment_id"] == machine && api::compatible(&data));
    ensure!(api::valid_segment(machine) && api::valid_segment(active));
    let rows: Vec<history::Row> = serde_json::from_value(data["rows"].take())?;
    let mut agents = HashMap::new();
    for row in rows
        .into_iter()
        .filter(|r| !r.deleted && r.kind == "conversation")
    {
        ensure!(row.id == row.conversation_id && api::valid_segment(&row.id));
        let mut chat: Chat = serde_json::from_value(row.payload)?;
        ensure!(!chat.project_path.is_empty() && !chat.handle.is_empty());
        let meta = &mut chat.metadata;
        if let Some(parent) = &mut meta.created_by_conversation_id {
            let env = meta.created_by_environment_id.take();
            let env = env.as_deref().filter(|e| !e.is_empty()).unwrap_or(machine);
            ensure!(api::valid_segment(env) && api::valid_segment(parent));
            if env != active {
                *parent = key(env, parent);
            }
        }
        let target = PeerChat {
            machine: Some(machine.into()),
            path: chat.project_path.clone(),
            handle: Some(chat.handle.clone()),
            id: row.id.clone(),
        };
        chat.handle = format!("{}@{label}", chat.handle);
        agents.insert(key(machine, &row.id), Agent { chat, target });
    }
    let mut requests = requests(serde_json::json!({"requests":data["requests"].take()}))?;
    let messages = read_messages(data, Some((machine, active)))?;
    for r in &mut requests {
        r.id = key(machine, &r.id);
        r.requester = key(machine, &r.requester);
        r.assignee = key(machine, &r.assignee);
    }
    Ok(Snapshot {
        agents,
        messages,
        requests,
    })
}

impl Graph {
    // Use only existing reads. Opening the switcher shouldn't contact every peer.
    pub(crate) fn link_status(&self, machine: &str) -> &'static str {
        match self.other.get(machine) {
            Some(Ok(_)) => "Reachable",
            Some(Err(_)) => "Check failed",
            None => "Linked",
        }
    }

    pub(super) fn snapshots(&self) -> impl Iterator<Item = &Snapshot> {
        self.other.values().filter_map(|s| s.as_ref().ok())
    }

    pub(super) fn linked_agent(&self, id: &str) -> Option<&Agent> {
        self.other
            .get(id.split_once('\x1f')?.0)?
            .as_ref()
            .ok()?
            .agents
            .get(id)
    }

    // A one-way message names its sender even if we have no link back.
    // A successful snapshot is authoritative, including for deleted chats.
    pub(super) fn update_senders(&mut self) {
        let mut senders = HashMap::<String, Chat>::new();
        for m in self
            .messages
            .iter()
            .flatten()
            .chain(self.snapshots().flat_map(|s| &s.messages))
        {
            if let (Some(env), Some(handle)) = (&m.source_environment_id, &m.source_handle)
                && m.source.contains('\x1f')
                && !self.other.get(env).is_some_and(Result::is_ok)
                && senders
                    .get(&m.source)
                    .is_none_or(|c| c.updated_at < m.last_at)
            {
                let label = m.source_environment_label.as_ref().unwrap_or(env);
                senders.insert(
                    m.source.clone(),
                    Chat {
                        title: "Unavailable".into(),
                        handle: format!("{handle}@{label}"),
                        updated_at: m.last_at.clone(),
                        preview: "Link this machine to open the sender’s chat.".into(),
                        ..Chat::default()
                    },
                );
            }
        }
        self.senders = senders;
    }
}

impl Spark {
    pub(crate) fn watch_graph(&mut self, cx: &mut Context<Self>) {
        if self.disconnected
            || self.suspended
            || self.chats.is_empty()
            || !matches!(self.visible_panel(), Panel::Overview | Panel::Graph)
        {
            self.graph.poll = None;
            if !self.graph.other.is_empty() {
                self.graph.other.clear();
                self.graph.update_senders();
            }
            self.graph.link_error = false;
            self.graph.linked_ready = false;
            return;
        }
        if self.graph.poll.is_some() {
            return;
        }
        let home = self.graph.home.as_ref().unwrap_or(&self.api).clone();
        let remote = self.api.remote.clone();
        self.graph.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let links = api::json_with_timeout(home.environment_links(), 10)
                    .await
                    .and_then(board::parse_links);
                let mut reads = FuturesUnordered::new();
                let mut targets = HashSet::new();
                if let Ok((id, links)) = &links {
                    let active = remote.as_ref().map_or(id, |r| &r.machine);
                    let mut add =
                        |machine: String,
                         label: String,
                         request: Result<reqwest::RequestBuilder>| {
                            targets.insert(machine.clone());
                            reads.push(async move {
                                let read = async {
                                    let data = api::json_with_timeout(
                                        request?.query(&[("include_chats", true)]),
                                        10,
                                    )
                                    .await?;
                                    snapshot(data, &machine, active, &label)
                                }
                                .await;
                                (machine, read.map_err(|_: anyhow::Error| label))
                            });
                        };
                    if remote.is_some() {
                        add(id.clone(), "Home".into(), Ok(home.peer_links()));
                    }
                    for link in links.iter().filter(|l| &l.environment_id != active) {
                        add(
                            link.environment_id.clone(),
                            link.label.clone(),
                            home.linked_read(link, api::LinkedRead::Graph),
                        );
                    }
                }
                if this
                    .update(cx, |v, cx| {
                        v.graph.link_error = links.is_err();
                        v.graph.linked_ready |= reads.is_empty();
                        v.graph.other.retain(|id, _| targets.contains(id));
                        v.graph_changed(cx);
                    })
                    .is_err()
                {
                    break;
                }
                while let Some((id, result)) = reads.next().await {
                    if this
                        .update(cx, |v, cx| {
                            v.graph.other.insert(id, result);
                            v.graph.linked_ready |= reads.is_empty();
                            v.graph_changed(cx);
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(15))
                    .await;
            }
        }));
    }

    pub(super) fn graph_changed(&mut self, cx: &mut Context<Self>) {
        self.graph.update_senders();
        self.check_controls();
        cx.notify();
    }

    pub(crate) fn other_status(&self) -> Option<String> {
        if self.graph.link_error {
            return Some("Could not load saved links.".into());
        }
        let missing: Vec<_> = self
            .graph
            .other
            .values()
            .filter_map(|s| s.as_ref().err().map(String::as_str))
            .collect();
        (!missing.is_empty())
            .then(|| format!("Could not load agent graph from {}.", missing.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[gpui::test]
    fn linked_snapshot_keeps_the_workspace_boundary_even_with_identical_ids(
        cx: &mut gpui::TestAppContext,
    ) {
        let row = |id| {
            json!({"id":id,"conversation_id":id,"kind":"conversation","revision":"1","deleted":false,"payload":{
                "scope":"workspace","project_path":"/Atlas","handle":id,"title":"Studio","created_at":"today","updated_at":"today",
                "running":false,"needs_attention":false,"preview":"","metadata":{}
            }})
        };
        let mut child = row("child");
        child["payload"]["metadata"] = json!({"created_by_conversation_id":"a"});
        let mut data = json!({"environment_id":"west","protocol_version":3,"ui_api_version":5,
            "rows":[row("a"),child,row("unrelated")],"links":[],"requests":[],
            "remote_links":[{"source":"a","source_environment_id":"home","target":"a","count":1,"last_at":"today"}]
        });
        let read = |v| snapshot(v, "west", "home", "Art studio");
        let other = read(data.clone()).unwrap();
        data["environment_id"] = json!("east");
        assert!(read(data).is_err());
        cx.update(gpui_component::init);
        let app = cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.overview.summaries = true;
                v.chats = HashMap::from([(
                    "a".into(),
                    serde_json::from_value(row("a")["payload"].take()).unwrap(),
                )]);
                let mut newer: Chat =
                    serde_json::from_value(row("memo")["payload"].take()).unwrap();
                newer.updated_at = "tomorrow".into();
                v.chats.insert("memo".into(), newer);
                v.open_graph(None, w, cx);
                v.graph.reset_feeds();
                v.inbox.read = None;
                v.initial_focus();
                assert_eq!(v.graph_detail().focus, Some("memo"));
                assert!(v.graph.focus.is_none());

                v.graph.other.insert("west".into(), Ok(other));
                v.graph.linked_ready = true;
                v.initial_focus();
                let d = v.graph_detail();
                assert!(v.graph.focus.is_some());
                assert_eq!(d.focus, Some("a"));
                assert_eq!(d.choices.len(), 4);
                assert_eq!(d.members.len(), 3);
                assert_eq!(d.messages[0].source, "a");
                assert_eq!(d.messages[0].target, key("west", "a"));
                let target = &v.graph.linked_agent(&d.messages[0].target).unwrap().target;
                assert_eq!(target.handle.as_deref(), Some("a"));
                assert_eq!(target.machine.as_deref(), Some("west"));
                v.controls.open = true;
                assert_eq!(v.graph_detail().members, ["a"]);
            });
            app
        });
        app.read_with(cx, |v, _| assert!(v.graph.poll.is_some()));
        app.update(cx, Spark::suspend);
        app.read_with(cx, |v, _| {
            assert!(v.graph.poll.is_none());
            assert!(v.graph.other.is_empty());
            assert!(!v.graph.linked_ready);
        });
    }
}
