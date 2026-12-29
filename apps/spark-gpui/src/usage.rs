//! Provider limits are on demand. Chat usage comes only from the active live history.
use super::*;

const PROVIDERS: [(&str, &str); 3] = [
    ("codex", "Codex"),
    ("claude", "Claude Code"),
    ("antigravity", "Antigravity"),
];

fn provider_index(key: &str) -> Option<usize> {
    PROVIDERS.iter().position(|(k, _)| *k == key)
}

#[derive(Default)]
pub(super) struct Cache {
    providers: Vec<Provider>,
    epochs: [u64; 3],
}

pub(super) enum Usage {
    Limits {
        providers: Vec<Provider>,
        _reads: Vec<Task<()>>,
    },
    Status {
        chat: String,
        project: String,
        generation: Option<String>,
        git: Option<String>,
        _read: Task<()>,
    },
    Skills,
}

#[derive(Clone)]
pub(super) struct Provider {
    pub key: &'static str,
    pub name: String,
    pub plan: Plan,
    pub refreshing: bool,
}

#[derive(Clone)]
pub(super) enum Plan {
    Checking,
    Unavailable,
    Failed,
    Reported(Vec<Limit>),
}

#[derive(Clone, Deserialize)]
pub(super) struct Limit {
    pub label: String,
    pub used_percent: f64,
    #[serde(rename = "resets_at")]
    pub reset: Option<String>,
}

fn git_line(data: Value, project: &str) -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct Metadata {
        directory: String,
        branch: Option<String>,
        commit: Option<String>,
    }
    let metadata: Metadata = serde_json::from_value(data)?;
    ensure!(metadata.directory == project);
    let mut fields = vec!["Git"];
    if let Some(branch) = metadata.branch.as_deref().filter(|s| !s.is_empty()) {
        ensure!(label(branch));
        fields.push(branch);
    }
    if let Some(commit) = metadata.commit.as_deref().filter(|s| !s.is_empty()) {
        ensure!(commit.bytes().all(|b| b.is_ascii_hexdigit()));
        fields.push(&commit[..commit.len().min(7)]);
    }
    Ok((fields.len() > 1).then(|| fields.join(" · ")))
}

fn label(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 256 && !text.contains(char::is_control)
}

fn reported(
    data: Value,
    key: &'static str,
    name: &str,
    optional: bool,
) -> Result<Option<Provider>> {
    if optional {
        match data["registered"].as_bool() {
            Some(false) => return Ok(None),
            Some(true) => (),
            None => anyhow::bail!("Unknown registration"),
        }
    }
    let mut limits = Vec::<Limit>::deserialize(&data["windows"])?;
    for limit in &mut limits {
        ensure!(
            label(&limit.label) && (0.0..=100.0).contains(&limit.used_percent),
            "Invalid window"
        );
        limit.reset = limit.reset.as_deref().map(triggers::utc).transpose()?;
    }
    let mut name = name.to_owned();
    if optional && let Some(custom) = data["name"].as_str().filter(|s| label(s) && *s != name) {
        name.push_str(&format!(" · {custom}"));
    }
    Ok(Some(Provider {
        key,
        name,
        plan: Plan::Reported(limits),
        refreshing: false,
    }))
}

async fn read(
    request: reqwest::RequestBuilder,
    key: &'static str,
    name: &str,
    optional: bool,
) -> Result<Option<Provider>> {
    let response = request
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?;
    // Neither show nor log the error body. It can contain raw CLI output.
    if matches!(response.status().as_u16(), 404 | 501 | 503) {
        return Ok(Some(Provider {
            key,
            name: name.to_owned(),
            plan: Plan::Unavailable,
            refreshing: false,
        }));
    }
    ensure!(response.status().is_success(), "Usage check failed");
    reported(response.json().await?, key, name, optional)
}

fn compact(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{}M", (n as f64 / 100_000.).round() / 10.)
    } else if n >= 1000 {
        format!("{}k", (n as f64 / 1000.).round())
    } else {
        n.to_string()
    }
}

fn context(turn: &Value, short: bool) -> Option<String> {
    if turn["checkpoint"] == true {
        return (!short).then(|| "Checkpoint · Fresh context on the next turn.".into());
    }
    let c = &turn["token_usage"]["context"];
    let window = c["window_tokens"].as_u64().filter(|n| *n > 0)?;
    let count = |n: u64| if short { compact(n) } else { n.to_string() };
    Some(match c["used_tokens"].as_u64() {
        None => format!("Context window {}", count(window)),
        Some(used) => format!(
            "Context {} / {} · {}%",
            count(used),
            count(window),
            (used as f64 * 100. / window as f64).round()
        ),
    })
}

struct Counts {
    total: u64,
    input: Option<u64>,
    output: Option<u64>,
    cached: Option<u64>,
}

impl Counts {
    fn parse(data: &Value, nested: bool) -> Option<Self> {
        let field = |snake: &str, camel: &str| data[if nested { camel } else { snake }].as_u64();
        let input = field("input_tokens", "inputTokens");
        let output = field("output_tokens", "outputTokens");
        // Cached input is already included in input.
        let total = field("total_tokens", "totalTokens").or_else(|| match (input, output) {
            (None, None) => None,
            (i, o) => i.unwrap_or(0).checked_add(o.unwrap_or(0)),
        })?;
        Some(Self {
            total,
            input,
            output,
            cached: field("cached_input_tokens", "cachedInputTokens"),
        })
    }

    fn line(&self, title: &str) -> String {
        let mut line = format!("{title} · {} tokens", self.total);
        for (value, unit) in [
            (self.input, "in"),
            (self.output, "out"),
            (self.cached, "cached"),
        ] {
            if let Some(n) = value {
                line.push_str(&format!(" · {n} {unit}"));
            }
        }
        line
    }
}

fn token_lines(turns: &[&Value]) -> Vec<String> {
    let mut lines = vec![];
    let mut sum = 0u128;
    let mut reports = 0;
    for turn in turns.iter().rev().filter(|t| t["role"] == "assistant") {
        let usage = &turn["token_usage"];
        let last = Counts::parse(&usage["last"], true);
        let total = Counts::parse(&usage["total"], true);
        if last.is_some() || total.is_some() {
            if lines.is_empty() {
                if let Some(last) = last {
                    lines.push(last.line("Latest reported request"));
                }
                if let Some(total) = total {
                    lines.push(total.line("Reported thread total"));
                }
            }
            // Never sum cumulative reports or guess a boundary in mixed histories.
            return lines;
        }
        if let Some(flat) = Counts::parse(usage, false) {
            if lines.is_empty() {
                lines.push(flat.line("Latest reported turn"));
            }
            reports += 1;
            sum += u128::from(flat.total);
        }
    }
    if reports > 1 {
        lines.push(format!(
            "Across {reports} loaded turns with reports · {sum} tokens"
        ));
    } else if reports == 0 {
        lines.push("Token counts not reported.".into());
    }
    lines
}

impl Spark {
    pub(super) fn usage_lines(&self) -> Vec<(&'static str, Vec<String>)> {
        let Some((id, selected)) = self.selected() else {
            return vec![("Selected chat", vec!["No chat selected.".into()])];
        };
        if selected.registration.is_some() {
            return vec![(
                "Unsaved draft",
                vec![
                    format!("{} · {}", selected.title, selected.project_path),
                    "No chat history yet.".into(),
                ],
            )];
        }
        let mut chat = vec![graph_view::chat_full(id, &self.chats, &self.projects)];
        if self.disconnected || !self.history_ready() {
            chat.push(
                if self.disconnected {
                    "Chat usage unavailable while disconnected."
                } else {
                    "Loading chat history…"
                }
                .into(),
            );
            return vec![("Selected chat", chat)];
        }
        let turns = self.history.ordered_turns();
        let scope = if self.history.before.is_some() {
            "Partial history"
        } else {
            "Full history"
        };
        chat.push(match turns.len() {
            0 => "No messages yet.".into(),
            1 => format!("{scope} · 1 message loaded"),
            n => format!("{scope} · {n} messages loaded"),
        });
        let mut metrics = token_lines(&turns);
        metrics.insert(
            0,
            self.history
                .latest_assistant()
                .and_then(|t| context(t, false))
                .unwrap_or_else(|| "Context not reported.".into()),
        );
        vec![("Selected chat", chat), ("Context and tokens", metrics)]
    }

    pub(super) fn showing_limits(&self) -> bool {
        matches!(self.usage, Some(Usage::Limits { .. }))
    }

    pub(super) fn chat_status_panel(
        &self,
        id: &str,
        project: &str,
        cx: &mut Context<Self>,
    ) -> Usage {
        let project = project.to_owned();
        let request = self.api.project_metadata(&project);
        // The workspace entity owns this panel. Closing or replacing it cancels
        // its read. Also check the chat identity on display after live resets.
        Usage::Status {
            chat: id.to_owned(),
            project: project.clone(),
            generation: self.summary_generation.clone(),
            git: Some("Checking Git…".into()),
            _read: cx.spawn(async move |this, cx| {
                let line = api::json(request)
                    .await
                    .and_then(|data| git_line(data, &project));
                let _ = this.update(cx, |view, cx| {
                    if let Some(Usage::Status { git, .. }) = &mut view.usage {
                        *git = line.unwrap_or_else(|_| Some("Git unavailable.".into()));
                        cx.notify();
                    }
                });
            }),
        }
    }

    pub(super) fn status_lines(&self, cx: &App) -> Vec<(&'static str, Vec<String>)> {
        let mut rows = self.usage_lines();
        let Some((id, chat)) = self.selected() else {
            return rows;
        };
        if self.disconnected || !self.history_ready() || !self.overview.summaries {
            return vec![("Selected chat", vec!["Chat status unavailable.".into()])];
        }
        if chat.registration.is_some() {
            return rows;
        }
        let (pinned, dirty) = self.instructions_state(id, chat, cx);
        let mut details = vec![
            format!(
                "{} · {} · {}",
                self.api.linked_label.as_ref().map_or_else(
                    || "This machine".into(),
                    |label| format!("{label} (linked)")
                ),
                if chat.running { "Running turn" } else { "Idle" },
                if chat.metadata.inbox_paused {
                    "Inbox paused"
                } else {
                    "Inbox active"
                }
            ),
            chat.metadata.chat_mode.map_or_else(
                || "Mode unavailable".into(),
                |m| format!("{} mode", m.label()),
            ),
            format!(
                "Instructions · {}{}",
                if pinned { "Pinned" } else { "None" },
                if dirty { " (unsaved edits)" } else { "" }
            ),
        ];
        if let Ok(t) = triggers::utc(&chat.updated_at) {
            details.push(format!("Updated {t}"));
        }
        let model = match &self.chat_model {
            _ if self.settings_busy() => "Checking settings…".into(),
            None => "Settings unavailable.".into(),
            Some(m)
                if m.stored.is_none()
                    && m.effective.is_none()
                    && m.validation_errors.is_empty() =>
            {
                "No model selected.".into()
            }
            Some(_) => self.model_label(PickerScope::Chat),
        };
        details.push(model);
        if let Some(Usage::Status {
            chat: owner,
            project,
            generation,
            git: Some(line),
            ..
        }) = &self.usage
            && owner == id
            && project == &chat.project_path
            && generation == &self.summary_generation
            && generation == &self.history.generation
        {
            details.push(line.clone());
        }
        rows.insert(1, ("Activity and model", details));
        rows
    }

    pub(super) fn usage_button(&self, cx: &Context<Self>) -> Button {
        let mut title = String::from("Usage");
        if self.chat_visible()
            && !self.disconnected
            && let Some(detail) = self
                .history
                .latest_assistant()
                .and_then(|t| context(t, true))
        {
            title.push_str(&format!(" · {detail}"));
        }
        Button::new("usage")
            .w_full()
            .xsmall()
            .label(title.clone())
            .accessibility_label(title)
            .aria_selected(self.showing_limits())
            .on_click(cx.listener(|v, e: &gpui::ClickEvent, w, cx| {
                if e.click_count() != 1 {
                    return;
                }
                v.sidebar.open = false;
                if v.showing_limits() {
                    v.close_usage(w, cx);
                    return;
                }
                if v.usage.is_none() && !v.chat_visible() && !v.overview_visible() {
                    v.open_overview(w, cx);
                }
                v.peer_on_resume = None;
                v.overview.choosing = false;
                v.picker_focus.focus(w, cx);
                v.refresh_usage(cx);
            }))
    }

    pub(super) fn close_usage(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.usage = None;
        self.return_from_panel(w, cx);
    }

    /// Clear retained reports and supersede in-flight reads when account
    /// identity, auth, harness settings, or connectivity may have changed.
    pub(super) fn usage_changed(&mut self, provider: Option<&str>, cx: &mut Context<Self>) {
        self.invalidate_usage(provider);
        if self.showing_limits() {
            self.refresh_usage(cx);
        }
    }

    pub(super) fn invalidate_usage(&mut self, provider: Option<&str>) {
        match provider {
            None => {
                for epoch in &mut self.usage_cache.epochs {
                    *epoch = epoch.wrapping_add(1);
                }
                self.usage_cache.providers.clear();
                if let Some(Usage::Limits { providers, _reads }) = self.usage.as_mut() {
                    _reads.clear();
                    for p in providers.iter_mut() {
                        p.plan = Plan::Checking;
                        p.refreshing = false;
                    }
                }
            }
            Some(key) => {
                if let Some(ix) = provider_index(key) {
                    self.usage_cache.epochs[ix] = self.usage_cache.epochs[ix].wrapping_add(1);
                }
                self.usage_cache.providers.retain(|p| p.key != key);
                if let Some(Usage::Limits { providers, .. }) = self.usage.as_mut() {
                    for p in providers.iter_mut().filter(|p| p.key == key) {
                        p.plan = Plan::Checking;
                        p.refreshing = false;
                    }
                }
            }
        }
    }

    fn apply_usage_result(
        &mut self,
        ix: usize,
        key: &'static str,
        epoch: u64,
        result: Result<Option<Provider>>,
    ) {
        if self.usage_cache.epochs[ix] != epoch {
            return;
        }
        self.usage_cache.providers.retain(|p| p.key != key);
        if let Ok(Some(provider)) = &result
            && matches!(provider.plan, Plan::Reported(_))
        {
            self.usage_cache.providers.push(provider.clone());
        }
        let Some(Usage::Limits { providers, .. }) = self.usage.as_mut() else {
            return;
        };
        match result {
            Ok(Some(provider)) => {
                if let Some(slot) = providers.iter_mut().find(|p| p.key == key) {
                    *slot = provider;
                } else {
                    providers.push(provider);
                }
            }
            Ok(None) => providers.retain(|p| p.key != key),
            Err(_) => {
                if let Some(slot) = providers.iter_mut().find(|p| p.key == key) {
                    slot.plan = Plan::Failed;
                    slot.refreshing = false;
                }
            }
        }
    }

    pub(super) fn refresh_usage(&mut self, cx: &mut Context<Self>) {
        // Replacing or closing the panel drops all three independent reads.
        let mut providers = Vec::new();
        let mut reads = Vec::new();
        for (ix, &(key, name)) in PROVIDERS.iter().enumerate() {
            self.usage_cache.epochs[ix] = self.usage_cache.epochs[ix].wrapping_add(1);
            let epoch = self.usage_cache.epochs[ix];
            let initial = if !self.disconnected
                && let Some(cached) = self
                    .usage_cache
                    .providers
                    .iter()
                    .find(|p| p.key == key && matches!(p.plan, Plan::Reported(_)))
            {
                Provider {
                    refreshing: true,
                    ..cached.clone()
                }
            } else {
                Provider {
                    key,
                    name: name.into(),
                    plan: Plan::Checking,
                    refreshing: false,
                }
            };
            providers.push(initial);
            let request = self.api.usage(key);
            reads.push(cx.spawn(async move |this, cx| {
                let result = read(request, key, name, key == "antigravity").await;
                let _ = this.update(cx, |v, cx| {
                    v.apply_usage_result(ix, key, epoch, result);
                    cx.notify();
                });
            }));
        }
        self.usage = Some(Usage::Limits {
            providers,
            _reads: reads,
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_window_bounds_and_reported_utc_reset() {
        let data = json!({"registered":true,"name":"Trail","windows":[
            {"label":"5-hour","used_percent":72.6,"resets_at":"2046-01-02T04:15:00+07:00"},
            {"label":"Weekly","used_percent":0,"resets_at":null}]});
        let provider = reported(data.clone(), "antigravity", "Antigravity", true)
            .unwrap()
            .unwrap();
        assert_eq!(provider.name, "Antigravity · Trail");
        let Plan::Reported(windows) = provider.plan else {
            panic!()
        };
        assert_eq!(windows[0].reset.as_deref(), Some("2046-01-01 21:15:00 UTC"));
        assert!(windows[1].reset.is_none());
        assert!(
            reported(
                json!({"registered":false}),
                "antigravity",
                "Antigravity",
                true
            )
            .unwrap()
            .is_none()
        );
        for (key, value) in [
            ("used_percent", json!(-1)),
            ("used_percent", json!(101)),
            ("label", json!("\n")),
            ("resets_at", json!("invalid")),
        ] {
            let mut invalid = data.clone();
            invalid["windows"][0][key] = value;
            assert!(reported(invalid, "codex", "Codex", false).is_err());
        }
    }

    #[test]
    fn project_metadata_is_optional_and_must_match_the_request() {
        let path = "/map & lake";
        let request = Api::offline().project_metadata(path).build().unwrap();
        assert_eq!(request.url().query(), Some("directory=%2Fmap+%26+lake"));
        let mut data = json!({"directory":path, "branch":"trails", "commit":"123abcd987"});
        assert_eq!(
            git_line(data.clone(), path).unwrap().as_deref(),
            Some("Git · trails · 123abcd")
        );
        assert!(git_line(data.clone(), "/other").is_err());
        data["branch"] = Value::Null;
        assert_eq!(
            git_line(data.clone(), path).unwrap().as_deref(),
            Some("Git · 123abcd")
        );
        data["commit"] = Value::Null;
        assert!(git_line(data.clone(), path).unwrap().is_none());
        data["branch"] = json!("main\nwrong");
        assert!(git_line(data, path).is_err());
    }

    #[test]
    fn window_only_zero_usage_and_checkpoint_are_distinct() {
        let mut turn = json!({"token_usage":{"context":{"window_tokens":1000000}}});
        assert_eq!(context(&turn, true).unwrap(), "Context window 1M");
        turn["token_usage"]["context"]["used_tokens"] = json!(0);
        assert_eq!(context(&turn, false).unwrap(), "Context 0 / 1000000 · 0%");
        turn["token_usage"]["context"]["used_tokens"] = json!(24000);
        assert_eq!(context(&turn, true).unwrap(), "Context 24k / 1M · 2%");
        turn["checkpoint"] = json!(true);
        assert!(context(&turn, true).is_none());
        assert!(context(&turn, false).unwrap().contains("Checkpoint"));
    }

    #[test]
    fn only_add_per_turn_reports_and_never_add_cached_input_twice() {
        let a = json!({"role":"assistant","token_usage":{"total_tokens":46}});
        let b = json!({"role":"assistant","token_usage":{"input_tokens":101,"cached_input_tokens":100,"output_tokens":10}});
        let user = json!({"role":"user","token_usage":{"total_tokens":333}});
        let missing = json!({"role":"assistant"});
        let flat = token_lines(&[&a, &user, &b, &missing]);
        assert_eq!(
            flat,
            [
                "Latest reported turn · 111 tokens · 101 in · 10 out · 100 cached",
                "Across 2 loaded turns with reports · 157 tokens"
            ]
        );
        let thread = json!({"role":"assistant","token_usage":{"total":{"totalTokens":97}}});
        let both = json!({"role":"assistant","token_usage":{"last":{"inputTokens":10,"cachedInputTokens":4,"outputTokens":1},"total":{"totalTokens":108},"total_tokens":555}});
        assert_eq!(
            token_lines(&[&a, &thread]),
            ["Reported thread total · 97 tokens"]
        );
        assert_eq!(
            token_lines(&[&thread, &both, &missing]),
            [
                "Latest reported request · 11 tokens · 10 in · 1 out · 4 cached",
                "Reported thread total · 108 tokens"
            ]
        );
        assert_eq!(token_lines(&[&thread, &a, &b]), flat[..1]);
    }

    #[gpui::test]
    fn usage_retains_reports_across_reopen_and_clears_on_invalidation_or_failure(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                v.refresh_usage(cx);
                let codex_epoch = v.usage_cache.epochs[0];
                let claude_epoch = v.usage_cache.epochs[1];
                let agy_epoch = v.usage_cache.epochs[2];
                let sample = |key, name| Provider {
                    key,
                    name: String::from(name),
                    plan: Plan::Reported(vec![Limit {
                        label: "5-hour".into(),
                        used_percent: 42.0,
                        reset: None,
                    }]),
                    refreshing: false,
                };
                v.apply_usage_result(0, "codex", codex_epoch, Ok(Some(sample("codex", "Codex"))));
                v.apply_usage_result(
                    1,
                    "claude",
                    claude_epoch,
                    Ok(Some(sample("claude", "Claude Code"))),
                );
                v.apply_usage_result(2, "antigravity", agy_epoch, Ok(None));

                // Close and reopen retains last reported limits marked refreshing.
                v.close_usage(w, cx);
                v.refresh_usage(cx);
                let stale_codex_epoch = v.usage_cache.epochs[0];
                let live_claude_epoch = v.usage_cache.epochs[1];
                let Some(Usage::Limits { providers, .. }) = &v.usage else {
                    panic!()
                };
                assert!(matches!(providers[0].plan, Plan::Reported(_)) && providers[0].refreshing);
                assert!(matches!(providers[1].plan, Plan::Reported(_)) && providers[1].refreshing);
                assert!(matches!(providers[2].plan, Plan::Checking) && !providers[2].refreshing);

                // Scoped invalidation clears Codex and discards its stale in-flight read,
                // while leaving Claude Code's in-flight read intact.
                v.invalidate_usage(Some("codex"));
                v.apply_usage_result(
                    0,
                    "codex",
                    stale_codex_epoch,
                    Ok(Some(sample("codex", "Codex"))),
                );
                v.apply_usage_result(
                    1,
                    "claude",
                    live_claude_epoch,
                    Ok(Some(sample("claude", "Claude Code"))),
                );
                let Some(Usage::Limits { providers, .. }) = &v.usage else {
                    panic!()
                };
                assert!(matches!(providers[0].plan, Plan::Checking) && !providers[0].refreshing);
                assert!(matches!(providers[1].plan, Plan::Reported(_)) && !providers[1].refreshing);

                // Failure clears cached limits immediately so reopen does not resurrect them.
                v.refresh_usage(cx);
                let fail_claude_epoch = v.usage_cache.epochs[1];
                v.apply_usage_result(1, "claude", fail_claude_epoch, Err(anyhow::anyhow!("boom")));
                v.close_usage(w, cx);
                v.refresh_usage(cx);
                let Some(Usage::Limits { providers, .. }) = &v.usage else {
                    panic!()
                };
                assert!(matches!(providers[1].plan, Plan::Checking));

                // Global invalidation clears all retained reports and supersedes reads.
                let epoch = v.usage_cache.epochs[0];
                v.apply_usage_result(0, "codex", epoch, Ok(Some(sample("codex", "Codex"))));
                v.invalidate_usage(None);
                v.apply_usage_result(0, "codex", epoch, Ok(Some(sample("codex", "Codex"))));
                let Some(Usage::Limits { providers, .. }) = &v.usage else {
                    panic!()
                };
                assert!(providers.iter().all(|p| matches!(p.plan, Plan::Checking)));
            });
        });
    }
}
