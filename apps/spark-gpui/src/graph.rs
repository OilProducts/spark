//! Join linked snapshots to the active workspace's live conversations.
mod linked;
use super::*;
use sidebar::local_creator_id;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
pub(super) struct Message {
    pub source: String,
    pub target: String,
    pub count: u64,
    pub last_at: String,
    source_environment_id: Option<String>,
    source_environment_label: Option<String>,
    source_handle: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Request {
    pub id: String,
    pub requester: String,
    pub assignee: String,
    pub message: String,
    pub update: Option<String>,
    pub updated_at: String,
    version: u64,
    status: String,
}

fn messages(data: Value) -> Result<Vec<Message>> {
    read_messages(data, None)
}

fn read_messages(data: Value, remote: Option<(&str, &str)>) -> Result<Vec<Message>> {
    #[derive(Deserialize)]
    struct Response {
        links: Vec<Message>,
        #[serde(default)]
        remote_links: Vec<Message>,
    }
    let Response {
        mut links,
        remote_links,
    } = serde_json::from_value(data)?;
    links.retain(|m| m.source_environment_id.is_none());
    links.extend(
        remote_links
            .into_iter()
            .filter(|m| m.source_environment_id.is_some()),
    );
    for m in &mut links {
        ensure!(
            api::valid_segment(&m.source)
                && api::valid_segment(&m.target)
                && m.source_environment_id
                    .as_deref()
                    .is_none_or(api::valid_segment)
                && m.count > 0
                && !m.last_at.is_empty(),
            "Invalid peer message"
        );
        if let Some((env, active)) = remote {
            let source = m.source_environment_id.as_deref().unwrap_or(env);
            if source != active {
                m.source = linked::key(source, &m.source);
            }
            m.target = linked::key(env, &m.target);
        } else if let Some(env) = &m.source_environment_id {
            m.source = linked::key(env, &m.source);
        }
    }
    Ok(links)
}

fn requests(mut data: Value) -> Result<Vec<Request>> {
    let mut rows = Vec::new();
    for value in data
        .get_mut("requests")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow::anyhow!("Missing requests"))?
    {
        // An actual local chat ID can be "user". Only a null assignee denotes the owner.
        if value.get("assignee") == Some(&Value::Null) && value["assignee_handle"] == "user" {
            continue;
        }
        let r: Request = serde_json::from_value(value.take())?;
        ensure!(
            matches!(
                r.status.as_str(),
                "open" | "requested" | "accepted" | "progress" | "question" | "answer"
            ) && r.version > 0
                && !r.id.is_empty()
                && api::valid_segment(&r.requester)
                && api::valid_segment(&r.assignee),
            "Invalid open request"
        );
        time::OffsetDateTime::parse(
            &r.updated_at,
            &time::format_description::well_known::Rfc3339,
        )?;
        rows.push(r);
    }
    Ok(rows)
}

#[derive(Default)]
pub(super) struct Graph {
    pub(super) home: Option<Api>,
    poll: Option<Task<()>>,
    other: BTreeMap<String, Result<linked::Snapshot, String>>,
    senders: HashMap<String, Chat>,
    link_error: bool,
    linked_ready: bool,
    pub choosing: bool,
    pub requests_only: bool,
    pub list: bool,
    pub all_groups: bool,
    pub expanded: Option<String>,
    focus: Option<(String, String)>,
    messages: Option<Vec<Message>>,
    requests: Option<Vec<Request>>,
    links_task: Option<Task<()>>,
    requests_task: Option<Task<()>>,
}

pub(super) struct Connection<'a> {
    pub source: &'a str,
    pub target: &'a str,
    pub directed: bool,
}

#[derive(Default)]
pub(super) struct Detail<'a> {
    pub choices: Vec<&'a str>,
    pub focus: Option<&'a str>,
    pub members: Vec<&'a str>,
    pub hidden: Vec<&'a str>,
    pub connections: Vec<Connection<'a>>,
    pub messages: Vec<&'a Message>,
    pub requests: Vec<&'a Request>,
}

pub(super) struct Group<'a> {
    pub lead: &'a str,
    pub working: usize,
    pub attention: usize,
    pub detail: Detail<'a>,
    pub(super) updated: &'a str,
}

pub(super) struct Network<'a> {
    pub groups: Vec<Group<'a>>,
    choices: Vec<&'a str>,
}

fn network<'a>(
    local: &'a HashMap<String, Chat>,
    inbox: &'a attention::Inbox,
    graph: &'a Graph,
) -> Network<'a> {
    let chats: HashMap<&str, &Chat> = local
        .iter()
        .filter(|(id, _)| api::valid_segment(id))
        .chain(graph.senders.iter())
        .chain(
            graph
                .snapshots()
                .flat_map(|s| s.agents.iter().map(|(id, a)| (id, &a.chat))),
        )
        .map(|(id, c)| (id.as_str(), c))
        .collect();
    let links = || {
        graph
            .messages
            .iter()
            .flatten()
            .chain(graph.snapshots().flat_map(|s| &s.messages))
    };
    let requests = || {
        graph
            .requests
            .iter()
            .flatten()
            .chain(graph.snapshots().flat_map(|s| &s.requests))
    };
    let mut choices: Vec<_> = chats.keys().copied().collect();
    choices.sort_unstable();
    let mut neighbors: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut pairs = BTreeMap::new();
    let mut connect = |source: &'a str, target: &'a str, directed| {
        if source == target || !chats.contains_key(source) || !chats.contains_key(target) {
            return;
        }
        pairs
            .entry((source.min(target), source.max(target)))
            .or_insert_with(|| {
                neighbors.entry(source).or_default().push(target);
                neighbors.entry(target).or_default().push(source);
                Connection {
                    source,
                    target,
                    directed,
                }
            });
    };
    // Creator arrows take precedence over traffic in either direction.
    let parent = |chat: &'a Chat| {
        let meta = &chat.metadata;
        if let (Some(env), Some(id)) = (
            &meta.created_by_environment_id,
            &meta.created_by_conversation_id,
        ) && !env.is_empty()
        {
            return chats
                .get_key_value(linked::key(env, id).as_str())
                .map(|(&key, _)| key);
        }
        local_creator_id(chat)
    };
    for &id in &choices {
        if let Some(p) = parent(chats[id]) {
            connect(p, id, true);
        }
    }
    for m in links() {
        connect(&m.source, &m.target, false);
    }
    for r in requests() {
        connect(&r.requester, &r.assignee, false);
    }
    // Only components reachable from an active conversation belong here.
    let mut visible = HashSet::new();
    let mut pending: Vec<_> = local.keys().map(String::as_str).collect();
    while let Some(id) = pending.pop() {
        if visible.insert(id)
            && let Some(edges) = neighbors.get(id)
        {
            pending.extend(edges);
        }
    }
    choices.retain(|id| visible.contains(id));
    let mut waiting = HashMap::new();
    for i in inbox
        .items
        .iter()
        .flatten()
        .filter(|i| i.kind == "user_request")
    {
        if let Some(id) = i.conversation_id.as_deref()
            && chats
                .get(id)
                .is_some_and(|c| c.project_path == i.project_path)
        {
            waiting.entry(id).or_insert(i.updated_at.as_str());
        }
    }
    let priority = |id: &str| {
        let c = &chats[id];
        (
            neighbors.contains_key(id),
            c.needs_attention || waiting.contains_key(id),
            c.running && !c.needs_attention,
        )
    };
    choices.sort_by_key(|&id| Reverse((priority(id), chats[id].updated_at.trim_end_matches('Z'))));

    let mut groups: Vec<Group> = Vec::new();
    let mut index = HashMap::new();
    let parents: HashSet<_> = chats.values().copied().filter_map(parent).collect();
    let lead_key = |id: &'a str| {
        (
            !parents.contains(id) || parent(chats[id]).is_some_and(|p| chats.contains_key(p)),
            id,
        )
    };
    // Traverse each component once. Append its members in picker order.
    for &id in &choices {
        if !neighbors.contains_key(id) {
            continue;
        }
        if !index.contains_key(id) {
            let mut pending = vec![id];
            while let Some(next) = pending.pop() {
                if index.insert(next, groups.len()).is_none() {
                    pending.extend(&neighbors[next]);
                }
            }
            groups.push(Group {
                lead: id,
                working: 0,
                attention: 0,
                updated: "",
                detail: Detail::default(),
            });
        }
        let g = &mut groups[index[id]];
        if lead_key(id) < lead_key(g.lead) {
            g.lead = id;
        }
        g.detail.members.push(id);
        let (_, attention, working) = priority(id);
        g.attention += usize::from(attention);
        g.working += usize::from(working);
        g.updated = g
            .updated
            .max(chats[id].updated_at.trim_end_matches('Z'))
            .max(waiting.get(id).copied().unwrap_or("").trim_end_matches('Z'));
    }
    for edge in pairs.into_values() {
        if let Some(&i) = index.get(edge.source) {
            groups[i].detail.connections.push(edge);
        }
    }
    for m in links() {
        if let Some(&i) = index.get(m.source.as_str())
            && m.source != m.target
            && index.get(m.target.as_str()) == Some(&i)
        {
            groups[i].updated = groups[i].updated.max(m.last_at.trim_end_matches('Z'));
            groups[i].detail.messages.push(m);
        }
    }
    for r in requests() {
        if let Some(&i) = index.get(r.requester.as_str())
            && r.requester != r.assignee
            && index.get(r.assignee.as_str()) == Some(&i)
        {
            groups[i].updated = groups[i].updated.max(r.updated_at.trim_end_matches('Z'));
            groups[i].detail.requests.push(r);
        }
    }
    for g in &mut groups {
        g.detail
            .messages
            .sort_by_key(|m| Reverse(m.last_at.trim_end_matches('Z')));
        g.detail
            .requests
            .sort_by_key(|r| Reverse(r.updated_at.trim_end_matches('Z')));
    }
    groups.sort_by_key(|g| {
        Reverse((
            if g.attention > 0 {
                2
            } else {
                u8::from(g.working > 0 || !g.detail.requests.is_empty())
            },
            g.updated,
        ))
    });
    Network { groups, choices }
}

impl<'a> Network<'a> {
    fn detail(self, focus: Option<&'a str>, requests_only: bool) -> Detail<'a> {
        let mut detail = match focus {
            Some(id) => self
                .groups
                .into_iter()
                .find(|g| g.detail.members.contains(&id))
                .map(|g| g.detail)
                .unwrap_or_else(|| Detail {
                    members: vec![id],
                    ..Default::default()
                }),
            None => Detail::default(),
        };
        detail.choices = self.choices;
        detail.focus = focus;
        if requests_only {
            // Filter after grouping: the focused agent may not be a participant.
            let mut directions = HashSet::new();
            let mut participants = HashSet::new();
            detail.connections.clear();
            detail.messages.clear();
            for r in &detail.requests {
                let (source, target) = (r.requester.as_str(), r.assignee.as_str());
                if directions.insert((source, target)) {
                    participants.extend([source, target]);
                    detail.connections.push(Connection {
                        source,
                        target,
                        directed: true,
                    });
                }
            }
            (detail.members, detail.hidden) = detail
                .members
                .into_iter()
                .partition(|id| participants.contains(id));
        }
        detail
    }
}

impl Graph {
    pub(super) fn reset_feeds(&mut self) {
        self.poll = None;
        self.other.clear();
        self.linked_ready = false;
        self.senders.clear();
        self.links_task = None;
        self.requests_task = None;
        self.messages = None;
        self.requests = None;
    }
}

impl Spark {
    pub(super) fn load_peers(&mut self, cx: &mut Context<Self>) {
        self.peers_dirty = false;
        // Refresh independently. Replacing a task cancels even a delayed old response.
        let links = self.api.peer_links();
        self.graph.links_task = Some(cx.spawn(async move |this, cx| {
            let result = api::json(links).await.and_then(messages);
            let _ = this.update(cx, |v, cx| {
                v.graph.messages = result.ok();
                v.graph.links_task = None;
                v.graph_changed(cx);
            });
        }));
        let open = self.api.peer_requests();
        self.graph.requests_task = Some(cx.spawn(async move |this, cx| {
            let result = api::json(open).await.and_then(requests);
            let _ = this.update(cx, |v, cx| {
                // Never keep assigning work from a failed request feed.
                v.graph.requests = result.ok();
                v.graph.requests_task = None;
                v.check_controls();
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn refresh_graph(&mut self, cx: &mut Context<Self>) {
        if self.disconnected || !self.overview.summaries {
            self.connect(cx);
        } else {
            self.graph.poll = None;
            self.load_peers(cx);
            self.refresh_inbox(cx);
            self.load_projects(cx);
        }
    }

    pub(super) fn peer_status(&self) -> Option<&'static str> {
        let g = &self.graph;
        match (
            g.messages.is_none() && g.links_task.is_none(),
            g.requests.is_none() && g.requests_task.is_none(),
        ) {
            (true, true) => Some("Peer messages and open requests unavailable. Refresh to retry."),
            (true, false) => Some("Peer messages unavailable. Some connections may be missing."),
            (false, true) => Some("Open requests unavailable. Some connections may be missing."),
            _ if g.requests_task.is_some() || g.links_task.is_some() => {
                Some("Refreshing connections…")
            }
            _ => None,
        }
    }

    pub(super) fn graph_status(&self) -> Option<&'static str> {
        if self.disconnected {
            return Some("Disconnected. Refresh to reconnect.");
        }
        if !self.overview.summaries {
            return Some("Loading chats…");
        }
        if self
            .graph
            .focus
            .as_ref()
            .is_some_and(|(id, path)| !self.graph_target(id, path))
        {
            return Some("Focused chat unavailable. Choose another conversation.");
        }
        self.peer_status().or_else(|| {
            if self.inbox.failure.is_some() {
                Some("Inbox unavailable. Attention may be out of date.")
            } else if self.project_error.is_some() {
                Some("Could not refresh projects.")
            } else if self.inbox.read.is_some() || self.inbox.items.is_none() {
                Some("Checking attention…")
            } else {
                None
            }
        })
    }

    pub(super) fn network(&self) -> Network<'_> {
        network(&self.chats, &self.inbox, &self.graph)
    }

    fn find_agent(&self, id: &str) -> Option<&Chat> {
        self.chats
            .get(id)
            .or_else(|| self.graph.linked_agent(id).map(|a| &a.chat))
            .or_else(|| self.graph.senders.get(id))
    }

    pub(super) fn agent(&self, id: &str) -> &Chat {
        self.find_agent(id).expect("member of this graph")
    }

    pub(super) fn graph_detail(&self) -> Detail<'_> {
        let network = self.network();
        let focus = match &self.graph.focus {
            Some((id, path)) => Some(id.as_str())
                .filter(|id| self.graph_target(id, path) && network.choices.contains(id)),
            None => network.choices.first().copied(),
        };
        let mut detail = network.detail(focus, self.graph.requests_only);
        if self.controls.open {
            detail
                .members
                .retain(|id| api::valid_segment(id) && self.chats.contains_key(*id));
            detail
                .hidden
                .retain(|id| api::valid_segment(id) && self.chats.contains_key(*id));
        }
        detail
    }

    pub(super) fn agent_state(&self, id: &str) -> &'static str {
        if self.graph.senders.contains_key(id) {
            return "Unavailable";
        }
        let chat = self.agent(id);
        if chat.needs_attention {
            "Needs you"
        } else if chat.running {
            "Working"
        } else if self.inbox.items.iter().flatten().any(|i| {
            i.kind == "user_request"
                && i.conversation_id.as_deref() == Some(id)
                && i.project_path == chat.project_path
        }) {
            "Waiting for reply"
        } else {
            "Idle"
        }
    }

    pub(super) fn graph_button(&self, chat: bool, cx: &Context<Self>) -> Button {
        let focus = if chat {
            self.selected()
                .map(|(id, c)| (id.to_owned(), c.project_path.clone()))
        } else {
            None
        };
        Button::new("agent-graph")
            .ghost()
            .xsmall()
            .label("Agent graph")
            .on_click(cx.listener(move |v, _, w, cx| v.open_graph(focus.clone(), w, cx)))
    }

    pub(super) fn open_graph(
        &mut self,
        focus: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if focus
            .as_ref()
            .is_some_and(|(id, p)| !self.graph_target(id, p))
        {
            return;
        }
        self.leave_overlays(cx);
        self.overlay = Some(Overlay::Graph);
        self.graph.choosing = false;
        self.graph.requests_only = false;
        self.graph.focus = focus;
        self.sync_visible_feeds(cx);
        self.picker_focus.focus(window, cx);
        cx.notify();
    }

    // Pick once after the first reads settle. Live updates must not steal focus.
    pub(super) fn initial_focus(&mut self) {
        if self.graph.focus.is_none()
            && self.overview.summaries
            && self.graph.linked_ready
            && self.graph.links_task.is_none()
            && self.graph.requests_task.is_none()
            && self.inbox.read.is_none()
            && let Some(&id) = self.network().choices.first()
        {
            self.graph.focus = Some((id.to_owned(), self.agent(id).project_path.clone()));
        }
    }

    pub(super) fn close_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.controls.close();
        if self.overlay == Some(Overlay::Graph) {
            self.overlay = None;
        }
        self.return_from_panel(window, cx);
    }

    fn graph_target(&self, id: &str, path: &str) -> bool {
        self.find_agent(id).is_some_and(|c| c.project_path == path)
    }

    pub(super) fn focus_agent(
        &mut self,
        id: String,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel_is(Panel::Graph) && self.graph_target(&id, &path) {
            self.graph.focus = Some((id, path));
            self.graph.choosing = false;
            self.picker_focus.focus(window, cx);
            cx.notify();
        }
    }

    pub(super) fn open_linked_agent(
        &mut self,
        id: &str,
        path: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.disconnected
            && self.overview.summaries
            && let Some(agent) = self.graph.linked_agent(id)
            && agent.target.path == path
            && self.network().choices.contains(&id)
        {
            let peer = agent.target.clone();
            self.leave_overlays(cx);
            self.jump_to_peer(&peer, w, cx);
        }
    }

    pub(super) fn open_agent(
        &mut self,
        id: String,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel_is(Panel::Graph)
            && !self.disconnected
            && self.overview.summaries
            && self.graph_target(&id, &path)
        {
            if api::valid_segment(&id) && self.chats.contains_key(&id) {
                self.sidebar.reveal(&path);
                self.select(id, window, cx);
            } else {
                self.open_linked_agent(&id, &path, window, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chats(ids: &[&str]) -> HashMap<String, Chat> {
        ids.iter()
            .map(|&id| {
                (
                    id.to_owned(),
                    Chat {
                        title: "Trail signs".into(),
                        project_path: format!("/{id}"),
                        ..Default::default()
                    },
                )
            })
            .collect()
    }

    fn request(id: &str, from: &str, to: &str) -> Value {
        json!({
            "id":id, "requester":from, "assignee":to, "status":"open",
            "message":"Review", "version":1, "updated_at":"2026-12-26T08:00:01Z"
        })
    }

    #[test]
    fn reciprocal_requests_keep_the_focused_creators_group_and_each_ask() {
        let mut chats = chats(&["lead", "east", "west", "other", "user"]);
        chats
            .get_mut("east")
            .unwrap()
            .metadata
            .created_by_conversation_id = Some("lead".into());
        let inbox = attention::Inbox::default();
        let rows = requests(json!({"requests":[
            request("1", "east", "west"),
            request("2", "west", "east"),
            request("3", "east", "west"),
            request("4", "other", "user"),
            {"assignee":null,"assignee_handle":"user","requester":"east"}
        ]}))
        .unwrap();
        let graph = Graph {
            requests: Some(rows),
            ..Default::default()
        };
        let net = network(&chats, &inbox, &graph);
        assert_eq!(net.groups.len(), 2);
        let lead = net.groups.iter().find(|g| g.lead == "lead").unwrap();
        assert_eq!(lead.detail.members.len(), 3);
        assert_eq!(lead.detail.connections.len(), 2);
        let d = net.detail(Some("lead"), true);
        assert_eq!(d.focus, Some("lead"));
        assert_eq!(d.members, ["east", "west"]);
        assert_eq!(d.requests.len(), 3);
        assert_eq!(
            d.connections
                .iter()
                .map(|c| (c.source, c.target, c.directed))
                .collect::<Vec<_>>(),
            [("east", "west", true), ("west", "east", true)]
        );
        chats.remove("west");
        let d = network(&chats, &inbox, &graph).detail(Some("lead"), true);
        assert!(d.members.is_empty() && d.connections.is_empty() && d.requests.is_empty());
    }

    #[test]
    fn local_links_keep_creator_direction_message_totals_and_owner_attention() {
        let mut chats = chats(&["parent", "child", "remote", "worker"]);
        let child = chats.get_mut("child").unwrap();
        child.metadata.created_by_conversation_id = Some("parent".into());
        child.running = true;
        child.needs_attention = true;
        let remote = &mut chats.get_mut("remote").unwrap().metadata;
        remote.created_by_conversation_id = Some("parent".into());
        remote.created_by_environment_id = Some("elsewhere".into());
        chats.get_mut("worker").unwrap().running = true;
        let links = messages(json!({"links":[
            {"source":"child","target":"parent","count":3,"last_at":"2026-12-26T08:00:02Z"},
            {"source":"child","target":"worker","count":1,"last_at":"2026-12-26T08:00:01Z"},
            {"source":"remote","target":"worker","count":4,"last_at":"x","source_environment_id":"away"}
        ],"remote_links":[{"source":"remote","target":"child","count":5,"last_at":"x"}]})).unwrap();
        let mut inbox = attention::Inbox::default();
        let ask = json!({
            "kind":"user_request", "id":"one", "conversation_id":"parent",
            "project_path":"/parent", "updated_at":"2026-12-26T08:00:01Z"
        });
        inbox.items = Some(serde_json::from_value(json!([ask, ask])).unwrap());
        let graph = Graph {
            messages: Some(links),
            ..Default::default()
        };
        let net = network(&chats, &inbox, &graph);
        assert_eq!(net.groups.len(), 1);
        let g = &net.groups[0];
        assert_eq!((g.lead, g.working, g.attention), ("parent", 1, 2));
        assert_eq!(g.detail.members.len(), 3);
        assert_eq!(g.detail.messages.iter().map(|m| m.count).sum::<u64>(), 4);
        assert!(
            g.detail
                .connections
                .iter()
                .any(|e| e.directed && e.source == "parent" && e.target == "child")
        );
        assert_eq!(net.detail(Some("remote"), false).members, ["remote"]);
    }

    #[test]
    fn one_way_messages_show_an_unavailable_sender_until_its_machine_answers() {
        let local = chats(&["same"]);
        let mut graph = Graph {
            messages: Some(
                messages(json!({"links":[],"remote_links":[{
                    "source":"same","source_environment_id":"west","source_handle":"studio",
                    "target":"same","count":2,"last_at":"2026-12-26T08:00:01Z"
                }]}))
                .unwrap(),
            ),
            ..Default::default()
        };
        let inbox = attention::Inbox::default();
        graph.update_senders();
        assert_eq!(
            network(&local, &inbox, &graph).groups[0]
                .detail
                .members
                .len(),
            2
        );
        assert!(graph.linked_agent(&linked::key("west", "same")).is_none());
        graph
            .other
            .insert("west".into(), Ok(linked::Snapshot::default()));
        graph.update_senders();
        assert!(network(&local, &inbox, &graph).groups.is_empty());
    }

    #[test]
    fn broken_feeds_do_not_look_empty() {
        assert!(messages(json!({"remote_links":[]})).is_err());
        assert!(
            messages(json!({"links":[{"source":"a","target":"b","count":0,"last_at":"x"}]}))
                .is_err()
        );
        assert!(requests(json!({"requests":[{"assignee":null}]})).is_err());
        let mut r = request("old", "a", "b");
        r["updated_at"] = "unknown".into();
        assert!(requests(json!({"requests":[r]})).is_err());
        let mut r = request("old", "a", "b");
        r["status"] = "resolved".into();
        assert!(requests(json!({"requests":[r]})).is_err());
    }

    #[gpui::test]
    fn controls_reject_hidden_chats_and_old_callbacks_after_group_changes(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|window, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), window, cx));
            spark.update(cx, |v, cx| {
                v.live = None;
                v.overview.summaries = true;
                v.inbox.items = Some(Vec::new());
                v.chats = chats(&["east", "west", "lead", "other"]);
                v.chats
                    .get_mut("east")
                    .unwrap()
                    .metadata
                    .created_by_conversation_id = Some("lead".into());
                v.graph.messages = Some(Vec::new());
                v.graph.requests =
                    Some(requests(json!({"requests":[request("1","east","west")]})).unwrap());
                v.open_graph(Some(("east".into(), "/east".into())), window, cx);
                v.graph.requests_only = true;
                v.controls.open = true;
                v.check_controls();
                for id in ["other", "lead", "east"] {
                    v.toggle_control(v.controls.epoch, id, cx);
                }
                assert_eq!(v.controls.selected, HashSet::from(["east".into()]));
                let epoch = v.controls.epoch;
                v.chats.remove("lead");
                v.control_action(epoch, controls::Action::Resume, window, cx);
                assert!(!v.controls.busy && v.controls.selected.is_empty());
                v.toggle_control(epoch, "east", cx);
                assert!(v.controls.selected.is_empty());
                v.toggle_control(v.controls.epoch, "west", cx);
                assert!(v.controls.selected.contains("west"));
                v.graph.requests = Some(Vec::new());
                v.control_action(v.controls.epoch, controls::Action::Pause, window, cx);
                assert!(!v.controls.busy && v.controls.selected.is_empty());
            });
        });
    }

    #[gpui::test]
    fn live_peer_activity_resync_and_deleted_focus(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|window, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), window, cx));
            spark.update(cx, |v, cx| {
                v.live = None;
                v.overview.summaries = true;
                v.chats = chats(&["east", "west"]);
                v.open_graph(Some(("east".into(), "/east".into())), window, cx);
                v.receive(
                    json!({"type":"peers.changed","payload":{"attention_changed":false}}),
                    window,
                    cx,
                )
                .unwrap();
                assert!(v.graph.links_task.is_some() && v.graph.requests_task.is_some());
                assert!(v.inbox.read.is_none());
                v.graph.reset_feeds();
                v.receive(
                    json!({"type":"resync_required","resource":{"kind":"peers"},"payload":{}}),
                    window,
                    cx,
                )
                .unwrap();
                assert!(
                    v.graph.links_task.is_some()
                        && v.graph.requests_task.is_some()
                        && v.inbox.read.is_some()
                );
                v.chats.remove("east");
                v.initial_focus();
                let d = v.graph_detail();
                assert_eq!(d.choices, ["west"]);
                assert!(d.focus.is_none() && d.members.is_empty());
                assert!(v.graph_status().unwrap().contains("unavailable"));
                v.open_agent("east".into(), "/east".into(), window, cx);
                assert!(v.active.is_none() && v.panel_is(Panel::Graph));
            });
        });
    }
}
