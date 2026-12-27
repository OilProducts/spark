//! One workspace ACP sign-in at a time. Navigation never sends a cancellation.
use super::*;
use harnesses::{Agents, Panel};

#[derive(Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Method {
    id: String,
    pub name: String,
    description: Option<String>,
    pub terminal: Option<Vec<String>>,
}

pub(super) fn methods(info: &Value) -> Option<Vec<Method>> {
    if info["status"] != "unavailable" || info["setup_status"] != "unauthenticated" {
        return None;
    }
    let Some(raw) = info.get("auth_methods") else {
        return Some(vec![]);
    };
    // A malformed terminal offer must never become an interactive method.
    let methods: Vec<Method> = serde_json::from_value(raw.clone()).ok()?;
    for (i, m) in methods.iter().enumerate() {
        if m.id.trim().is_empty()
            || m.id.contains(char::is_control)
            || m.name.trim().is_empty()
            || m.name.contains(char::is_control)
            || m.name.contains("://")
            || raw[i].get("terminal").is_some() != m.terminal.is_some()
            || methods[..i].iter().any(|a| a.id == m.id)
        {
            return None;
        }
    }
    Some(methods)
}

// The adapter flattens method assignments, registered argv and method args.
// Verify the boundary instead of guessing whether a word is an assignment.
fn shell_command(reg: &Value, words: &[String]) -> Option<String> {
    let program = reg["executable"].as_str()?;
    if program.trim().is_empty()
        || program.contains('=')
        || words
            .iter()
            .any(|w| !w.bytes().all(|b| matches!(b, b' '..=b'~')))
    {
        return None;
    }
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let start = words.iter().position(|w| w == program)?;
    let mut command = vec![];
    for pair in &words[..start] {
        let (key, value) = pair.split_once('=')?;
        if key.is_empty()
            || key.starts_with(|c: char| c.is_ascii_digit())
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return None;
        }
        command.push(format!("{key}={}", quote(value)));
    }
    let args = &words[start + 1..];
    if let Some(saved) = reg.get("args") {
        for (i, arg) in saved.as_array()?.iter().enumerate() {
            if args.get(i)? != arg.as_str()? {
                return None;
            }
        }
    }
    command.extend(words[start..].iter().map(|w| quote(w)));
    Some(command.join(" "))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Phase {
    Choose,
    Checking,
    Waiting,
    CancelSent,
    Cancelling,
    Finished,
}
use Phase::*;
#[derive(Clone, Copy)]
pub(super) enum Action {
    Back,
    Recheck,
    Start(usize),
    Reveal(usize),
    Copy(usize),
    Cancel,
}

pub(super) struct SignIn {
    pub epoch: u64,
    pub phase: Phase,
    pub id: String,
    pub name: String,
    pub methods: Vec<Method>,
    pub revealed: Option<usize>,
    pub notice: Option<&'static str>,
    revision: String,
    entry: Value,
    pub checked: bool,
    stale: bool,
    pub result: Option<&'static str>,
}

const CANCEL_SENT: &str =
    "The server received a request to cancel all pending sign-ins for this ID.";
const CHANGED: &str = "Could not verify the registration and method. Recheck before signing in.";
const UNKNOWN: &str =
    "Sign-in unconfirmed. The agent may still be signing in. Recheck before trying again.";

impl SignIn {
    pub fn command(&self, i: usize) -> Option<String> {
        if self.revealed != Some(i) {
            return None;
        }
        shell_command(
            &self.entry["registration"],
            self.methods.get(i)?.terminal.as_ref()?,
        )
    }

    pub fn matches(&self, agents: Option<&Agents>) -> bool {
        agents.is_some_and(|a| {
            a.revision == self.revision && a.acp_harnesses.get(&self.id) == Some(&self.entry)
        })
    }

    pub fn invalidate(&mut self) {
        self.stale = true;
        if self.phase == Choose {
            self.notice = None;
            self.finish(CHANGED);
        }
    }

    #[cfg(test)]
    pub fn is_stale(&self) -> bool {
        self.stale
    }

    pub fn check_catalog(&mut self, p: &Panel) {
        if matches!(self.phase, Choose | Checking)
            && !p
                .rows
                .iter()
                .any(|r| r.id == self.id && r.methods.as_ref() == Some(&self.methods))
        {
            self.invalidate();
        }
    }

    fn finish(&mut self, msg: &'static str) {
        self.epoch += 1;
        self.phase = Finished;
        self.result = Some(msg);
        self.revealed = None;
        self.methods.clear();
    }
}

impl Spark {
    pub(super) fn open_acp_sign_in(
        &mut self,
        epoch: u64,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saving = self.harness_saving();
        let Some(p) = self.harnesses.as_mut().filter(|p| {
            p.epoch == epoch
                && !p.loading()
                && !saving
                && p.review.is_none()
                && self.harness_editor.is_none()
                && self.acp_sign_in.is_none()
        }) else {
            return;
        };
        let Some(a) = &p.agents else { return };
        let Some(entry) = a.acp_harnesses.get(id) else {
            return;
        };
        let Some(row) = p
            .rows
            .iter()
            .find(|r| r.id == id && r.kind == harnesses::Kind::Registered)
        else {
            return;
        };
        let Some(methods) = &row.methods else { return };
        p.epoch += 1;
        p.login = true;
        self.acp_sign_in = Some(SignIn {
            epoch: p.epoch,
            phase: Choose,
            id: id.into(),
            name: row.name.clone(),
            methods: methods.clone(),
            revision: a.revision.clone(),
            entry: entry.clone(),
            checked: false,
            stale: false,
            notice: None,
            revealed: None,
            result: None,
        });
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn acp_action(
        &mut self,
        epoch: u64,
        action: Action,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self.harnesses.as_mut().filter(|p| p.login) else {
            return;
        };
        let Some(s) = self.acp_sign_in.as_mut().filter(|s| s.epoch == epoch) else {
            return;
        };
        let choose = s.phase == Choose;
        match action {
            Action::Back if s.revealed.take().is_some() => {
                s.notice = None;
                s.epoch += 1;
            }
            Action::Back | Action::Recheck => {
                p.login = false;
                p.epoch += 1;
                if choose || s.phase == Finished {
                    self.acp_sign_in = None;
                    if matches!(action, Action::Recheck) {
                        self.load_settings(cx);
                        self.load_harnesses(true, cx);
                    }
                }
            }
            Action::Reveal(i)
                if choose && s.methods.get(i).is_some_and(|m| m.terminal.is_some()) =>
            {
                s.epoch += 1;
                s.revealed = Some(i);
                s.notice = None;
            }
            Action::Copy(i) if choose => {
                if let Some(text) = s.command(i) {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    s.notice = Some("Copy requested. Review the pasted command before running it.");
                }
            }
            Action::Start(i) if choose && s.revealed.is_none() => {
                let Some(m) = s.methods.get(i).filter(|m| m.terminal.is_none()) else {
                    return;
                };
                let method = m.id.clone();
                s.epoch += 1;
                s.checked = false;
                s.phase = Checking;
                s.notice = None;
                s.revealed = None;
                self.start_acp_sign_in(method, cx);
            }
            Action::Cancel if s.phase == Waiting => {
                s.phase = Cancelling;
                s.epoch += 1;
                self.cancel_acp_sign_in(cx);
            }
            _ => return,
        }
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    fn start_acp_sign_in(&self, method: String, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let id = self.acp_sign_in.as_ref().unwrap().id.clone();
        cx.spawn(async move |this, cx| {
            // refresh=true returns the previous cache. Wait for harness.checked
            // before re-reading. Another client's project can also emit this event.
            let key = format!("acp:{id}");
            let refresh = api::json(api.models(None, true))
                .await
                .ok()
                .and_then(|m| methods(&m["providers"][&key]));
            let mut checked = false;
            if refresh.is_some() {
                for _ in 0..180 {
                    let Ok((done, stale)) = this.update(cx, |v, _| {
                        let s = v.acp_sign_in.as_ref().unwrap();
                        (s.checked, s.stale || v.disconnected)
                    }) else {
                        return;
                    };
                    if stale || done {
                        checked = done && !stale;
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                }
            }
            let mut fresh = None;
            let mut agents = None;
            if checked {
                fresh = api::json(api.models(None, false))
                    .await
                    .ok()
                    .and_then(|m| methods(&m["providers"][&key]));
                agents = Agents::read(&api).await;
            }
            let proceed = this.update(cx, |v, cx| {
                let s = v.acp_sign_in.as_mut().unwrap();
                let ok = !v.disconnected
                    && !s.stale
                    && s.matches(agents.as_ref())
                    && refresh.as_ref() == Some(&s.methods)
                    && fresh.as_ref() == Some(&s.methods);
                if ok {
                    s.phase = Waiting;
                    s.epoch += 1;
                } else {
                    s.finish(CHANGED);
                }
                v.load_models(false, cx);
                v.load_settings(cx);
                v.check_harnesses(false, cx);
                cx.notify();
                ok
            });
            if !matches!(proceed, Ok(true)) {
                return;
            }
            let response = api.acp_sign_in(&id, &method).await;
            let msg = match response {
                Ok(v) if v["setup_status"] == "ready" && v.get("error") == Some(&Value::Null) => {
                    "The agent reported ready. Check the latest status in Models & accounts."
                }
                Ok(v) if v["setup_status"] == "unauthenticated" => "The agent still needs sign-in.",
                Ok(v) if v["setup_status"] == "unreachable" => {
                    "The sign-in did not finish. Recheck the agent."
                }
                _ => UNKNOWN,
            };
            let _ = this.update(cx, |v, cx| {
                v.usage_changed(Some("antigravity"), cx);
                let s = v.acp_sign_in.as_mut().unwrap();
                let msg = if s.stale {
                    "Settings changed. Recheck the current registration."
                } else {
                    msg
                };
                if s.phase == Cancelling {
                    // Wait for DELETE too, so its reply cannot affect a later attempt.
                    s.result = Some(msg);
                } else {
                    s.finish(msg);
                }
                cx.notify();
            });
            // The POST does not update discovery. Invalidate other work areas
            // first, even if the user left the panel while signing in.
            let refreshed = api::json(api.models(None, true)).await.is_ok();
            let _ = this.update(cx, |v, cx| {
                v.load_settings(cx);
                v.check_harnesses(false, cx);
                v.load_models(!refreshed, cx);
            });
        })
        .detach();
    }

    fn cancel_acp_sign_in(&self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        cx.spawn(async move |this, cx| {
            let current = Agents::read(&api).await;
            let Ok(target) = this.update(cx, |v, _| {
                let s = v.acp_sign_in.as_ref()?;
                (s.result.is_none() && s.matches(current.as_ref()) && !s.stale)
                    .then(|| s.id.clone())
            }) else {
                return;
            };
            let (phase, msg) = if let Some(id) = target {
                match api::json(api.cancel_acp_sign_in(&id))
                    .await
                    .ok()
                    .and_then(|v| v["cancelled"].as_bool())
                {
                    Some(true) => (CancelSent, CANCEL_SENT),
                    Some(false) => (Waiting, "The server found no pending sign-in."),
                    None => (Waiting, "Cancellation unconfirmed."),
                }
            } else {
                (
                    Waiting,
                    "No cancellation sent. Check the registration and status.",
                )
            };
            let _ = this.update(cx, |v, cx| {
                let s = v.acp_sign_in.as_mut().unwrap();
                s.notice = Some(msg);
                if let Some(result) = s.result.take() {
                    s.finish(result);
                } else {
                    s.phase = phase;
                    s.epoch += 1;
                }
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
    fn terminal_words_match_program_and_keep_leading_assignments_separate() {
        let reg = json!({"executable":"/bin/trail map","args":["A=arg"], "env":{"HIDDEN":"never include"}});
        let command = |words: &[&str]| {
            shell_command(
                &reg,
                &words.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            command(&[
                "MODE=device",
                "REGION=us east's",
                "/bin/trail map",
                "A=arg",
                "$(echo)",
                "",
                "'"
            ])
            .as_deref(),
            Some(
                r#"MODE='device' REGION='us east'\''s' '/bin/trail map' 'A=arg' '$(echo)' '' ''\'''"#
            )
        );
        for invalid in [
            "9MODE=x",
            "-bad=x",
            "=x",
            "name;",
            "MODE=x\ny",
            "K=a\0",
            "A=\u{202e}",
        ] {
            assert!(command(&[invalid, "/bin/trail map", "A=arg"]).is_none());
        }
        assert!(command(&["/bin/trail map", "other"]).is_none());
        assert!(command(&["x=y"]).is_none());
        assert!(
            shell_command(
                &json!({"executable":"X=ambiguous"}),
                &["X=ambiguous".into()]
            )
            .is_none()
        );
    }

    #[test]
    fn offers_are_exact_unambiguous_and_only_for_signed_out_agents() {
        let offer = json!({"name":"Trail guide","id":"open/trail"});
        let terminal = json!({"name":"Trail guide","id":"local","terminal":["trail"]});
        let mut data = json!({"status":"unavailable","setup_status":"unauthenticated"});
        assert!(methods(&data).unwrap().is_empty());
        data["auth_methods"] = json!([offer, terminal]);
        let original = methods(&data).unwrap();
        assert!(original[0].terminal.is_none() && original[1].terminal.is_some());
        assert_eq!(original[0].id, "open/trail");
        data["auth_methods"][0]["terminal"] = json!(["trail"]);
        assert!(methods(&data).unwrap() != original);
        data["auth_methods"][0]["terminal"] = Value::Null;
        assert!(methods(&data).is_none());
        data["auth_methods"] = json!([offer, offer]);
        assert!(methods(&data).is_none());
        data["auth_methods"] = json!([offer]);
        data["setup_status"] = json!("ready");
        assert!(methods(&data).is_none());
    }
}
