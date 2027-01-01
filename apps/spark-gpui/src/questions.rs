//! Answer one pending request at a time (legacy prompt questions and typed
//! ACP forms). Live rows — including expiry after an interruption — decide when
//! a request finishes, and backend `spark_common::forms` validation remains
//! authoritative.

use std::collections::{HashMap, HashSet};

use gpui::AnyElement;
use gpui_component::{h_flex, v_flex};
use serde_json::{Map, Number};
use spark_common::forms::{FormReply, check_reply, check_schema};

use super::*;

const MASK_NOTE: &str = "Masked on screen. The agent gets your answer. Spark can store it in plain text. Avoid passwords and keys.";

#[derive(PartialEq, Eq)]
enum Submission {
    Sending,
    Acknowledged,
}

#[derive(Default)]
pub(super) struct Questions {
    segment_id: Value,
    request: Value,
    fields: Vec<Entity<InputState>>,
    selected: HashMap<usize, usize>,
    submission: Option<Submission>,
    form_ready: bool,
    form_inputs: HashMap<String, Entity<InputState>>,
    form_values: Map<String, Value>,
    form_unset: HashSet<String>,
    error: Option<String>,
}

impl Draft {
    pub(super) fn answer_pending(&self) -> bool {
        // Acknowledged controls stay locked until the live row catches up,
        // but managing a background chat need not wait for it to be opened.
        std::iter::once(&self.questions)
            .chain(self.other_questions.values())
            .any(|q| q.submission == Some(Submission::Sending))
    }

    // The Inbox omits segment IDs. Resolve one exact pending match in this
    // conversation, then keep the actual segment ID for drafts and submission.
    pub(super) fn sync_questions(
        &mut self,
        segments: &[&Value],
        target: Option<&attention::AttentionItem>,
    ) -> bool {
        let pending = || {
            segments
                .iter()
                .copied()
                .filter(|s| s["request_user_input"]["status"] == "pending")
        };
        let requested = target.and_then(|item| {
            let mut matches = pending().filter(|s| {
                s["request_user_input"]["request_id"] == item.id
                    && s["updated_at"] == item.updated_at
                    && s["request_user_input"]["questions"][0]["question"].as_str()
                        == item.question.as_deref()
            });
            let first = matches.next()?;
            matches.next().is_none().then_some(first)
        });
        let current = pending().find(|s| s["id"] == self.questions.segment_id);
        self.other_questions
            .retain(|id, _| pending().any(|s| s["id"] == *id));
        if let Some(next) = requested.or(current).or_else(|| pending().next()) {
            if self.questions.segment_id != next["id"] {
                if let Some(id) = current.and_then(|s| s["id"].as_str()) {
                    self.other_questions
                        .insert(id.to_owned(), std::mem::take(&mut self.questions));
                }
                self.questions = self
                    .other_questions
                    .remove(next["id"].as_str().unwrap_or_default())
                    .unwrap_or_default();
            }
            self.questions.sync(&[next]);
        } else {
            self.questions.sync(&[]);
        }
        target.is_none() || requested.is_some()
    }
}

impl Questions {
    pub fn sync(&mut self, segments: &[&Value]) {
        let next = segments
            .iter()
            .copied()
            .find(|s| s["request_user_input"]["status"] == "pending")
            .unwrap_or(&Value::Null);
        // Providers can reuse a request ID, even within one conversation.
        if self.segment_id != next["id"] || self.request != next["request_user_input"] {
            *self = Self {
                segment_id: next["id"].clone(),
                request: next["request_user_input"].clone(),
                ..Default::default()
            };
        }
    }

    // Spark resolves an exact segment before matching non-unique provider IDs.
    fn answer_path(&self) -> Option<[&str; 3]> {
        let id = self.segment_id.as_str()?;
        (!matches!(id, "" | "." | "..") && id.trim() == id).then_some([
            "request-user-input",
            id,
            "answer",
        ])
    }

    pub fn is_pending(&self) -> bool {
        !self.request.is_null()
    }

    fn supported_form(&self) -> Option<&Value> {
        self.request["request_id"].as_str()?;
        let form = self.request.get("form").filter(|v| !v.is_null())?;
        if !self.request["questions"].as_array()?.is_empty() {
            return None;
        }
        check_schema(form.get("schema")?).ok()?;
        Some(form)
    }

    fn supported_legacy(&self) -> Option<&[Value]> {
        let questions = self.request["questions"].as_array()?;
        let mut ids = HashSet::new();
        (self.request.get("form").is_none()
            && !questions.is_empty()
            && questions.iter().all(|q| {
                secret_flag(q).is_some()
                    && non_empty_str(q, "question").is_some()
                    && non_empty_str(q, "id").is_some_and(|id| ids.insert(id))
                    && q.get("allow_other").is_none_or(Value::is_boolean)
                    && q.get("options").is_none_or(|v| {
                        v.as_array().is_some_and(|opts| {
                            opts.iter().all(|o| non_empty_str(o, "label").is_some())
                        })
                    })
                    && (q["question_type"] == "FREEFORM"
                        || (q["question_type"] == "MULTIPLE_CHOICE"
                            && q["options"].as_array().is_some_and(|opts| !opts.is_empty())))
            }))
        .then_some(questions)
    }

    // set_value also clears the input’s undo history. A lost receipt does
    // not mean the answer failed to reach the agent.
    fn clear_masked(&mut self, window: &mut Window, cx: &mut App) -> bool {
        let mut cleared = false;
        for (i, field) in self.fields.iter().enumerate() {
            if field.read(cx).presentation().is_masked() {
                field.update(cx, |s, cx| s.set_value("", window, cx));
                self.selected.remove(&i);
                cleared = true;
            }
        }
        cleared
    }

    fn answer(&self, i: usize, q: &Value, cx: &App) -> Option<String> {
        if let Some(&j) = self.selected.get(&i) {
            let label = non_empty_str(&q["options"][j], "label")?;
            return Some(spark_common::segments::normalize_assistant_text(label));
        }
        let text = self.fields.get(i)?.read(cx).value();
        (free_text(q) && !text.trim().is_empty()).then(|| text.trim().to_owned())
    }

    fn answers(&self, cx: &App) -> Option<Map<String, Value>> {
        self.supported_legacy()?
            .iter()
            .enumerate()
            .map(|(i, q)| {
                Some((
                    q["id"].as_str()?.to_owned(),
                    Value::String(self.answer(i, q, cx)?),
                ))
            })
            .collect()
    }
}

fn secret_flag(q: &Value) -> Option<bool> {
    let flag = q["is_secret"].as_bool()?;
    q.get("isSecret").is_none_or(|v| v == flag).then_some(flag)
}

pub(super) fn public_question(q: &Value) -> bool {
    secret_flag(q) == Some(false)
}

fn free_text(q: &Value) -> bool {
    q["question_type"] == "FREEFORM" || q["allow_other"] == true
}

#[derive(Clone)]
struct QuestionTarget {
    chat_id: String,
    segment_id: Value,
    request_id: String,
}

impl QuestionTarget {
    fn acknowledged(&self, ack: &Value) -> bool {
        ack["changes"]["rows"].as_array().is_some_and(|rows| {
            rows.iter().any(|r| {
                let q = &r["payload"]["request_user_input"];
                r["conversation_id"] == self.chat_id
                    && r["id"] == self.segment_id
                    && r["kind"] == "segment"
                    && r["deleted"] == false
                    && q["request_id"] == self.request_id
                    && q["status"] == "answered"
            })
        })
    }

    fn pending<'a>(&self, view: &'a Spark) -> Option<&'a Questions> {
        let (id, _) = view.selected()?;
        let pending = &view.drafts.get(id)?.questions;
        (view.history_ready()
            && !view.disconnected
            && view.chat_visible()
            && !view.deleting_chat(id)
            && pending.submission.is_none()
            && id == self.chat_id
            && pending.segment_id == self.segment_id
            && pending.request["request_id"] == self.request_id
            && pending.request["status"] == "pending")
            .then_some(pending)
    }
}

impl Spark {
    pub(super) fn question_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.history_ready() || self.disconnected {
            return None;
        }
        let chat_id = self.active.clone()?;
        if self.deleting_chat(&chat_id) {
            return None;
        }
        let pending = &mut self.drafts.get_mut(&chat_id)?.questions;
        if !pending.is_pending() {
            return None;
        }
        // Switching chats usually focuses the composer, which this panel replaces.
        use gpui::Focusable as _;
        if window.focused(cx).is_none() || self.composer.focus_handle(cx).is_focused(window) {
            self.picker_focus.focus(window, cx);
        }
        let Some(request_id) = non_empty_str(&pending.request, "request_id")
            .filter(|_| pending.answer_path().is_some())
        else {
            return Some(unsupported(&self.picker_focus));
        };
        let target = QuestionTarget {
            chat_id: chat_id.clone(),
            segment_id: pending.segment_id.clone(),
            request_id: request_id.to_owned(),
        };
        let panel = if pending.form_ready || pending.supported_form().is_some() {
            self.render_form_question(target, window, cx)?
        } else if let Some(qs) = pending.supported_legacy() {
            let c = ui::colors(cx);
            let count = qs.len();
            let masked = qs.iter().any(|q| !public_question(q));
            while pending.fields.len() < count {
                let i = pending.fields.len();
                let placeholder =
                    if pending.request["questions"][i]["question_type"] == "MULTIPLE_CHOICE" {
                        "Or enter another answer"
                    } else {
                        "Type your answer"
                    };
                let field = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .masked(!public_question(&pending.request["questions"][i]))
                });
                let owner = chat_id.clone();
                cx.subscribe(&field, move |v, field, event, cx| {
                    if matches!(event, InputEvent::Change)
                        && let Some(d) = v.drafts.get_mut(&owner)
                        && d.questions.fields.get(i) == Some(&field)
                    {
                        d.questions.selected.remove(&i);
                        cx.notify();
                    }
                })
                .detach();
                pending.fields.push(field);
            }
            let disabled = pending.submission.is_some();
            let mut answered = 0;
            let mut body = v_flex().min_w_0().gap_3().pr_2();
            for (i, q) in pending.supported_legacy()?.iter().enumerate() {
                answered += usize::from(pending.answer(i, q, cx).is_some());
                let header = non_empty_str(q, "header").unwrap_or("Question");
                let prompt = q["question"].as_str()?;
                let mut title = format!("{}. {header}", i + 1);
                if !public_question(q) {
                    title.push_str(" · Masked answer");
                }
                let mut block = v_flex()
                    .gap_1p5()
                    .flex_shrink_0()
                    .child(div().text_xs().text_color(c.warning).child(title.clone()))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(prompt.to_owned()),
                    );
                let mut options = h_flex().flex_wrap().gap_1p5();
                let mut details = Vec::new();
                for (j, opt) in q["options"].as_array().into_iter().flatten().enumerate() {
                    let Some(label) = non_empty_str(opt, "label") else {
                        continue;
                    };
                    let detail = non_empty_str(opt, "description").unwrap_or_default();
                    if !detail.is_empty() {
                        details.push(format!("{label} — {detail}"));
                    }
                    // Free-text prompts can carry option descriptions as hints.
                    if q["question_type"] != "MULTIPLE_CHOICE" {
                        continue;
                    }
                    let chosen = pending.selected.get(&i) == Some(&j);
                    let choice = target.clone();
                    let field = pending.fields[i].clone();
                    let state = if chosen { "selected" } else { "choose" };
                    options = options.child(c.choice_button(
                        format!("answer-{}-{i}-{j}", target.segment_id),
                        if chosen {
                            format!("✓ {label}")
                        } else {
                            label.to_owned()
                        },
                        format!("{title}. {prompt} · {state} {label}. {detail}"),
                        chosen,
                        disabled,
                        cx.listener(move |v, _, window, cx| {
                            if choice
                                .pending(v)
                                .is_some_and(|p| p.fields.get(i) == Some(&field))
                            {
                                let p = &mut v.drafts.get_mut(&choice.chat_id).unwrap().questions;
                                field.update(cx, |s, cx| s.set_value("", window, cx));
                                p.selected.insert(i, j);
                                cx.notify();
                            }
                        }),
                    ));
                }
                if q["question_type"] == "MULTIPLE_CHOICE" {
                    block = block.child(options);
                }
                if free_text(q) {
                    let label = if q["question_type"] == "MULTIPLE_CHOICE" {
                        format!("{title}. {prompt} · Other answer")
                    } else {
                        let mut label = format!("{title}. {prompt} · Answer");
                        for hint in &details {
                            label.push_str(". ");
                            label.push_str(hint);
                        }
                        label
                    };
                    block = block.child(
                        Input::new(&pending.fields[i])
                            .small()
                            .aria_label(label)
                            .readonly(disabled),
                    );
                }
                body = body.child(
                    block.children(
                        details
                            .into_iter()
                            .map(|hint| div().text_xs().text_color(c.muted).child(hint)),
                    ),
                );
            }
            let ready = answered == count;
            let status = pending.error.clone().unwrap_or_else(|| {
                if disabled {
                    "Waiting for chat update…".into()
                } else if ready {
                    "Ready to submit".into()
                } else if count == 1 {
                    "Answer required".into()
                } else {
                    format!("{answered} of {count} answered")
                }
            });
            let height = window.viewport_size().height;
            let mut max_body = (height * 0.43).min(px(380.));
            if masked {
                // Reserve room for the warning and a multi-line rejection at 650×420.
                max_body = max_body.min((height - px(300.)).max(px(80.)));
            }
            v_flex()
                .mx_4()
                .mb_3()
                .p_3()
                .gap_2()
                .rounded_xl()
                .bg(c.composer)
                .border_1()
                .border_color(c.border)
                .child(
                    div()
                        .min_h_0()
                        .max_h(max_body)
                        .overflow_y_scrollbar()
                        .id(format!("questions-{chat_id}-{}", target.segment_id))
                        .child(body),
                )
                .when(masked, |panel| {
                    panel.child(
                        ui::status("masked-answer-notice", MASK_NOTE)
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(c.warning),
                    )
                })
                .child(
                    h_flex()
                        .gap_2()
                        .flex_shrink_0()
                        .child(
                            ui::status("question-status", status)
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(if pending.error.is_some() {
                                    c.error
                                } else {
                                    c.muted
                                }),
                        )
                        .child(c.action_button(
                            "submit-answers".into(),
                            "Submit answers",
                            "Submit answers",
                            ready,
                            disabled || self.disconnected || !ready,
                            cx.listener(move |v, _, w, cx| {
                                if let Some(answers) = target.pending(v).and_then(|p| p.answers(cx))
                                {
                                    submit_reply(v, &target, json!({"answers":answers}), w, cx);
                                }
                            }),
                        )),
                )
                .into_any_element()
        } else {
            return Some(unsupported(&self.picker_focus));
        };
        Some(
            div()
                .flex_shrink_0()
                .key_context("QuestionPanel")
                .track_focus(&self.picker_focus)
                .on_key_down(|event, _, cx| {
                    if event.keystroke.key == "enter" {
                        cx.stop_propagation();
                    }
                })
                .child(panel)
                .into_any_element(),
        )
    }

    fn render_form_question(
        &mut self,
        target: QuestionTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let c = ui::colors(cx);
        let chat_id = target.chat_id.as_str();
        let pending = &mut self.drafts.get_mut(chat_id)?.questions;
        if !pending.form_ready {
            let schema = pending.request["form"]["schema"].clone();
            init_form_draft(pending, &schema, &target, window, cx);
        }
        let form = &pending.request["form"];
        let schema = &form["schema"];
        let disabled = pending.submission.is_some();
        let actions_disabled = disabled || self.disconnected;
        let asker = non_empty_str(form, "harness_label")
            .or_else(|| non_empty_str(form, "harness"))
            .unwrap_or("The agent");
        let display_req_id =
            non_empty_str(form, "request_id").unwrap_or(target.request_id.as_str());
        let message = non_empty_str(form, "message").unwrap_or("Fill in the form.");

        let mut content = v_flex().gap_3().child(
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.warning)
                        .child("Needs input"),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .text_xs()
                        .text_color(c.muted)
                        .child(format!("Asked by {asker}"))
                        .when(!display_req_id.is_empty(), |row| {
                            row.child(
                                div()
                                    .max_w_full()
                                    .child(format!("Request ID · {display_req_id}")),
                            )
                        }),
                )
                .child(
                    ui::status("form-prompt", message.to_owned())
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(
                    ui::status(
                        "form-warning",
                        "Don't enter passwords, keys or other secrets.",
                    )
                    .text_xs()
                    .text_color(c.muted),
                ),
        );

        for (ix, (name, label)) in form_fields(schema).into_iter().enumerate() {
            content = content.child(render_form_field(
                ix, name, label, pending, &target, disabled, cx,
            ));
        }

        let skip = |label: &'static str, reply: FormReply| {
            let target = target.clone();
            c.action_button(
                format!("form-{label}"),
                label,
                format!("{label} form"),
                false,
                actions_disabled,
                cx.listener(move |v, _, w, cx| {
                    submit_reply(v, &target, json!({"form":reply}), w, cx)
                }),
            )
        };
        let panel = v_flex()
            .flex_shrink_0()
            .mx_6()
            .mb_5()
            .p_4()
            .rounded_xl()
            .bg(c.composer)
            .border_1()
            .border_color(c.border)
            .child(
                div()
                    .max_h((window.viewport_size().height * 0.48).min(px(292.)))
                    .overflow_y_scrollbar()
                    .id(format!("form-fields-{chat_id}-{}", target.segment_id))
                    .child(content),
            )
            .when_some(pending.error.clone(), |col, err| {
                col.child(ui::status("form-error", err).text_sm().text_color(c.error))
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .pt_1()
                    .child(skip("Cancel", FormReply::Cancel))
                    .child(skip("Decline", FormReply::Decline))
                    .child(c.action_button(
                        "form-submit".into(),
                        if disabled { "Submitting…" } else { "Submit" },
                        "Submit form",
                        true,
                        actions_disabled,
                        cx.listener(move |view, _, window, cx| {
                            let Some(pending) = target.pending(view) else {
                                return;
                            };
                            let texts: HashMap<String, String> = pending
                                .form_inputs
                                .iter()
                                .map(|(k, e)| (k.clone(), e.read(cx).value().to_string()))
                                .collect();
                            match build_form_reply(
                                &pending.request["form"]["schema"],
                                &pending.form_values,
                                &texts,
                                &pending.form_unset,
                            ) {
                                Ok(reply) => {
                                    submit_reply(view, &target, json!({"form":reply}), window, cx)
                                }
                                Err(err) => edit_form(view, &target, |q| q.error = Some(err), cx),
                            }
                        }),
                    )),
            );

        Some(panel.into_any_element())
    }
}

fn edit_form(
    view: &mut Spark,
    target: &QuestionTarget,
    edit: impl FnOnce(&mut Questions),
    cx: &mut Context<Spark>,
) {
    if target.pending(view).is_some()
        && let Some(draft) = view.drafts.get_mut(&target.chat_id)
    {
        draft.questions.error = None;
        edit(&mut draft.questions);
    }
    cx.notify();
}

fn unsupported(focus: &gpui::FocusHandle) -> AnyElement {
    let msg = "Open this request in the regular Spark client.";
    div()
        .track_focus(focus)
        .p_4()
        .child(ui::status("unsupported-question", msg))
        .into_any_element()
}

fn submit_reply(
    view: &mut Spark,
    target: &QuestionTarget,
    mut body: Value,
    window: &mut Window,
    cx: &mut Context<Spark>,
) {
    let Some(pending) = target.pending(view) else {
        return;
    };
    let Some(path) = pending.answer_path() else {
        return;
    };
    if view.disconnected {
        return;
    }
    let Some((id, chat)) = view.selected() else {
        return;
    };
    body["project_path"] = json!(chat.project_path);
    let request = view.api.post(id, &path, body);
    let pending = &mut view.drafts.get_mut(&target.chat_id).unwrap().questions;
    pending.error = None;
    let cleared = pending.clear_masked(window, cx);
    pending.submission = Some(Submission::Sending);
    cx.notify();
    let target = target.clone();
    cx.spawn(async move |this, cx| {
        let result = api::json(request).await;
        let _ = this.update(cx, |view, cx| {
            let Some(draft) = view.drafts.get_mut(&target.chat_id) else {
                return;
            };
            draft.finish_answer(
                &target,
                cleared,
                result.is_ok_and(|ack| target.acknowledged(&ack)),
            );
            cx.notify();
        });
    })
    .detach();
}

impl Draft {
    fn finish_answer(&mut self, target: &QuestionTarget, cleared: bool, confirmed: bool) {
        // A live answer or expiry can win the race with the HTTP receipt.
        let pending = if self.questions.segment_id == target.segment_id {
            &mut self.questions
        } else if let Some(other) = target
            .segment_id
            .as_str()
            .and_then(|id| self.other_questions.get_mut(id))
        {
            other
        } else {
            return;
        };
        if pending.submission != Some(Submission::Sending)
            || pending.request["request_id"] != target.request_id
        {
            return;
        }
        if confirmed {
            pending.submission = Some(Submission::Acknowledged);
        } else {
            pending.submission = None;
            pending.error = Some(
                if cleared {
                    "Reply unconfirmed. Masked answers cleared. Check chat before retrying."
                } else {
                    "Reply unconfirmed. Check this chat before trying again."
                }
                .into(),
            );
        }
    }
}

fn init_form_draft(
    pending: &mut Questions,
    schema: &Value,
    target: &QuestionTarget,
    window: &mut Window,
    cx: &mut Context<Spark>,
) {
    pending.form_ready = true;
    let Some(props) = schema["properties"].as_object() else {
        return;
    };
    for (name, prop) in props {
        let required = is_required(schema, name);
        let default = prop.get("default").filter(|v| !v.is_null());
        match prop["type"].as_str().unwrap_or("string") {
            "boolean" => {
                if let Some(b) = default.and_then(Value::as_bool) {
                    pending.form_values.insert(name.clone(), Value::Bool(b));
                }
            }
            "array" => {
                let choices = prop_choices(prop);
                if let Some(arr) = default.and_then(Value::as_array) {
                    let initial: Vec<Value> = choices
                        .iter()
                        .filter(|(v, _, _)| arr.iter().any(|x| x.as_str() == Some(*v)))
                        .map(|(v, _, _)| Value::String((*v).to_string()))
                        .collect();
                    pending
                        .form_values
                        .insert(name.clone(), Value::Array(initial));
                } else if required {
                    pending
                        .form_values
                        .insert(name.clone(), Value::Array(Vec::new()));
                }
            }
            "string" if is_choice(prop) => {
                let choices = prop_choices(prop);
                if let Some(s) = default
                    .and_then(Value::as_str)
                    .filter(|s| choices.iter().any(|(v, _, _)| v == s))
                {
                    pending
                        .form_values
                        .insert(name.clone(), Value::String(s.to_string()));
                }
            }
            kind => {
                let is_text = kind == "string";
                let initial = default.and_then(|d| match kind {
                    "string" => d.as_str().map(str::to_string),
                    "integer" => d
                        .as_i64()
                        .map(|n| n.to_string())
                        .or_else(|| d.as_u64().map(|n| n.to_string())),
                    _ => d.as_number().map(ToString::to_string),
                });
                let unset = is_text && !required && initial.is_none();
                let placeholder = match prop["format"].as_str() {
                    Some("date-time") => "2026-01-31T09:00:00Z",
                    Some("date") => "2026-01-31",
                    _ => "Enter value",
                };
                let input = cx.new(|cx| {
                    let mut s = InputState::new(window, cx).placeholder(placeholder);
                    if let Some(val) = initial.filter(|v| !v.is_empty()) {
                        s.set_value(val, window, cx);
                    }
                    s
                });
                let field_name = name.clone();
                let owner = target.clone();
                cx.subscribe(&input, move |view, entity, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        let non_empty = !entity.read(cx).value().is_empty();
                        edit_form(
                            view,
                            &owner,
                            |q| {
                                if is_text && non_empty {
                                    q.form_unset.remove(&field_name);
                                }
                            },
                            cx,
                        );
                    }
                })
                .detach();
                if unset {
                    pending.form_unset.insert(name.clone());
                }
                pending.form_inputs.insert(name.clone(), input);
            }
        }
    }
}

fn render_form_field(
    ix: usize,
    name: &str,
    label: String,
    pending: &Questions,
    target: &QuestionTarget,
    disabled: bool,
    cx: &Context<Spark>,
) -> AnyElement {
    let schema = &pending.request["form"]["schema"];
    let c = ui::colors(cx);
    let prop = &schema["properties"][name];
    let required = is_required(schema, name);
    let mut header = h_flex().flex_wrap().items_center().gap_1p5().child(
        div()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .child(label.to_owned()),
    );
    if !required {
        header = header.child(div().text_xs().text_color(c.muted).child("(optional)"));
    }
    let mut block = v_flex().gap_1p5().child(header);
    let choices = prop_choices(prop);
    let field = pending.form_inputs.get(name);
    let multiple = prop["type"] == "array";
    let current = pending.form_values.get(name);
    let mut row = h_flex().flex_wrap().gap_1p5();
    if let Some(input) = field {
        block = block.child(
            Input::new(input)
                .aria_label(label.to_owned())
                .readonly(disabled),
        );
    } else {
        let options: Vec<_> = if prop["type"] == "boolean" {
            vec![(json!(true), "Yes"), (json!(false), "No")]
        } else {
            choices
                .iter()
                .map(|(v, title, _)| (json!(v), *title))
                .collect()
        };
        for (j, (val, title)) in options.into_iter().enumerate() {
            let (owner, key) = (target.clone(), name.to_owned());
            let picked = if multiple {
                current
                    .and_then(Value::as_array)
                    .is_some_and(|list| list.contains(&val))
            } else {
                current == Some(&val)
            };
            let state = if picked { "selected" } else { "choose" };
            row = row.child(c.choice_button(
                format!("form-choice-{ix}-{j}"),
                if picked {
                    format!("✓ {title}")
                } else {
                    title.to_owned()
                },
                format!("{label} · {state} {title}"),
                picked,
                disabled,
                cx.listener(move |view, _, _, cx| {
                    edit_form(
                        view,
                        &owner,
                        |q| {
                            if multiple {
                                let list = q.form_values.entry(&key).or_insert_with(|| json!([]));
                                if let Some(picks) = list.as_array_mut() {
                                    if picks.contains(&val) {
                                        picks.retain(|item| item != &val);
                                    } else {
                                        picks.push(val.clone());
                                    }
                                }
                            } else {
                                q.form_values.insert(key.clone(), val.clone());
                            }
                        },
                        cx,
                    );
                }),
            ));
        }
    }
    // An optional empty string or empty list differs from an omitted field.
    let can_unset = !required
        && (field.is_none() || !matches!(prop["type"].as_str(), Some("integer" | "number")));
    if can_unset {
        let unset = if field.is_some() {
            pending.form_unset.contains(name)
        } else {
            current.is_none()
        };
        if multiple || field.is_some() {
            let status = if unset {
                Some("Omitted")
            } else if field.is_some_and(|e| e.read(cx).value().is_empty()) {
                Some("Empty text")
            } else if current.and_then(Value::as_array).is_some_and(Vec::is_empty) {
                Some("Empty list")
            } else {
                None
            };
            row = row.when_some(status, |row, label| {
                row.child(div().text_xs().text_color(c.muted).child(label))
            });
        }
        let (owner, key, input) = (target.clone(), name.to_owned(), field.cloned());
        let caption = if unset && multiple {
            "Include empty list"
        } else if unset && field.is_some() {
            "Include empty text"
        } else if unset {
            "✓ Not set"
        } else {
            "Leave unset"
        };
        row = row.child(c.action_button(
            format!("form-unset-{ix}"),
            caption,
            format!("{label} · {caption}"),
            false,
            disabled,
            cx.listener(move |view, _, window, cx| {
                edit_form(
                    view,
                    &owner,
                    |q| {
                        if input.is_some() {
                            if !q.form_unset.remove(&key) {
                                q.form_unset.insert(key.clone());
                            }
                        } else if q.form_values.remove(&key).is_none() && multiple {
                            q.form_values.insert(key.clone(), json!([]));
                        }
                    },
                    cx,
                );
                if !unset && let Some(input) = &input {
                    input.update(cx, |s, cx| s.set_value("", window, cx));
                }
            }),
        ));
    }
    if field.is_none() || can_unset {
        block = block.child(row);
    }

    if let Some(desc) = non_empty_str(prop, "description") {
        block = block.child(div().text_xs().text_color(c.muted).child(desc.to_owned()));
    }
    for (_, title, desc) in choices {
        if let Some(desc) = desc {
            block = block.child(
                div()
                    .text_xs()
                    .text_color(c.muted)
                    .child(format!("{title}: {desc}")),
            );
        }
    }
    block.into_any_element()
}

fn non_empty_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

// Keep a choice and its optional Other text together in both the form and history.
pub(super) fn form_fields(schema: &Value) -> Vec<(&str, String)> {
    let Some(props) = schema["properties"].as_object() else {
        return vec![];
    };
    let companion = |base: &str, name: &str| {
        let Some(prop) = props.get(base) else {
            return false;
        };
        let other = &props[name];
        (prop["type"] == "array" || !prop_choices(prop).is_empty())
            && other["type"] == "string"
            && !is_choice(other)
            && !is_required(schema, name)
            && prop_label(name, other).eq_ignore_ascii_case("other")
    };
    let mut fields = Vec::new();
    let mut others = HashMap::new();
    for name in props.keys() {
        if let Some(base) = name.strip_suffix("_other")
            && companion(base, name)
        {
            others.insert(base, name.as_str());
        } else {
            fields.push(name);
        }
    }
    // Compare numeric suffixes without a machine integer size limit.
    if fields.iter().all(|k| {
        k.strip_prefix('q')
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
    }) {
        fields.sort_by_key(|k| {
            let d = k[1..].trim_start_matches('0');
            (d.len(), d)
        });
    }
    let mut ordered = Vec::new();
    for name in fields {
        let label = prop_label(name, &props[name]);
        ordered.push((name.as_str(), label.to_owned()));
        if let Some(&other) = others.get(name.as_str()) {
            ordered.push((other, format!("{label} (Other)")));
        }
    }
    ordered
}

fn prop_label<'a>(name: &'a str, prop: &'a Value) -> &'a str {
    non_empty_str(prop, "title").unwrap_or(name)
}

fn is_required(schema: &Value, name: &str) -> bool {
    schema["required"]
        .as_array()
        .is_some_and(|req| req.iter().any(|v| v.as_str() == Some(name)))
}

fn is_choice(prop: &Value) -> bool {
    !prop["enum"].is_null() || !prop["oneOf"].is_null()
}

pub(super) fn prop_choices(prop: &Value) -> Vec<(&str, &str, Option<&str>)> {
    let list = if prop["type"] == "array" {
        prop["items"]
            .get("anyOf")
            .filter(|v| !v.is_null())
            .unwrap_or(&prop["items"]["enum"])
    } else {
        prop.get("oneOf")
            .filter(|v| !v.is_null())
            .unwrap_or(&prop["enum"])
    };
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|opt| {
            if let Some(v) = opt.as_str() {
                return Some((v, if v.is_empty() { "(empty)" } else { v }, None));
            }
            let v = opt["const"].as_str()?;
            let title = non_empty_str(opt, "title").unwrap_or(v);
            Some((
                v,
                if title.is_empty() { "(empty)" } else { title },
                non_empty_str(opt, "description"),
            ))
        })
        .collect()
}

fn parse_number(label: &str, integer: bool, raw: &str) -> Result<Option<Value>, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = text.parse::<i64>() {
            return Ok(Some(Value::Number(Number::from(n))));
        }
        if !text.starts_with('-')
            && let Ok(n) = digits.parse::<u64>()
        {
            return Ok(Some(Value::Number(Number::from(n))));
        }
        return Err(format!(
            "{label} is too large to send as an exact whole number."
        ));
    }
    if integer {
        return Err(format!("{label} must be a whole number."));
    }
    let parsed = text
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .and_then(Number::from_f64)
        .ok_or_else(|| format!("{label} must be a number."))?;
    Ok(Some(Value::Number(parsed)))
}

fn build_form_reply(
    schema: &Value,
    values: &Map<String, Value>,
    texts: &HashMap<String, String>,
    unset: &HashSet<String>,
) -> Result<FormReply, String> {
    let mut content = values.clone();
    for (name, raw) in texts {
        let prop = &schema["properties"][name];
        if matches!(prop["type"].as_str(), Some("number" | "integer")) {
            if let Some(num) = parse_number(prop_label(name, prop), prop["type"] == "integer", raw)?
            {
                content.insert(name.clone(), num);
            }
        } else if !unset.contains(name) {
            content.insert(name.clone(), json!(raw));
        }
    }
    // Keep multi-select answers in the order offered, independent of click order.
    for (name, value) in &mut content {
        if let Some(picks) = value.as_array_mut() {
            let choices = prop_choices(&schema["properties"][name]);
            picks.sort_by_key(|v| choices.iter().position(|(key, _, _)| v == key));
        }
    }
    let reply = FormReply::Accept { content };
    check_reply(schema, &reply)?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_form_segment() -> Value {
        json!({
            "id": "seg-form-1",
            "request_user_input": {
                "request_id": "acp-form-1",
                "status": "pending",
                "questions": [],
                "form": {
                    "request_id": "acp-form-1",
                    "harness": "acp:scripted",
                    "harness_label": "Scripted Agent",
                    "message": "Configure the trail report.",
                    "schema": {
                        "type": "object",
                        "properties": {
                            "env": {
                                "type": "string",
                                "title": "Environment",
                                "oneOf": [
                                    { "const": "staging", "title": "Staging", "description": "Preview" },
                                    { "const": "prod", "title": "Production" }
                                ]
                            },
                            "copies": { "type": "integer", "title": "Copies", "minimum": 1, "maximum": 5, "default": 2 },
                            "ratio": { "type": "number", "title": "Canary ratio", "minimum": 0, "maximum": 1 },
                            "include_map": { "type": "boolean", "title": "Include map", "default": true },
                            "checks": {
                                "type": "array",
                                "title": "Checks",
                                "items": {
                                    "type": "string",
                                    "anyOf": [
                                        { "const": "links", "title": "Check links" },
                                        { "const": "grades", "title": "Verify grades" }
                                    ]
                                },
                                "minItems": 1
                            },
                            "notes": { "type": "string", "title": "Notes" }
                        },
                        "required": ["env", "copies", "checks"]
                    }
                }
            }
        })
    }

    #[test]
    fn inbox_switches_between_live_questions_without_reusing_answers() {
        let a = json!({"id":"first","updated_at":"t","request_user_input":{
            "request_id":"a","status":"pending"}});
        let b = json!({"id":"second","updated_at":"t","request_user_input":{
            "request_id":"b","status":"pending"}});
        let mut target: attention::AttentionItem = serde_json::from_value(json!({
            "kind":"chat_question","conversation_id":"chat","project_path":"/trail",
            "id":"b","updated_at":"t"
        }))
        .unwrap();
        let mut draft = Draft::default();
        assert!(draft.sync_questions(&[&a, &b], Some(&target)));
        assert_eq!(draft.questions.answer_path().unwrap()[1], "second");
        draft
            .questions
            .form_values
            .insert("choice".into(), json!("Blue"));
        let sent = QuestionTarget {
            chat_id: "chat".into(),
            segment_id: json!("second"),
            request_id: "b".into(),
        };
        draft.questions.submission = Some(Submission::Sending);
        target.id = "a".into();
        assert!(draft.sync_questions(&[&a, &b], Some(&target)));
        assert!(draft.answer_pending());
        draft.finish_answer(&sent, false, false);
        assert!(!draft.answer_pending());
        assert!(draft.questions.error.is_none());
        assert_eq!(draft.questions.answer_path().unwrap()[1], "first");
        assert!(draft.questions.form_values.is_empty());
        target.id = "b".into();
        assert!(draft.sync_questions(&[&a, &b], Some(&target)));
        assert_eq!(draft.questions.form_values["choice"], "Blue");
        assert!(draft.questions.error.is_some() && draft.questions.submission.is_none());

        draft.questions.error = None;
        draft.questions.submission = Some(Submission::Sending);
        draft.finish_answer(&sent, false, true);
        assert!(!draft.answer_pending());
        assert!(draft.questions.submission == Some(Submission::Acknowledged));

        let mut replacement = b.clone();
        replacement["id"] = json!("third");
        assert!(!draft.sync_questions(&[&a, &b, &replacement], Some(&target)));
        assert!(!draft.sync_questions(&[&a], Some(&target)));
        assert!(draft.sync_questions(&[&a, &replacement], Some(&target)));
        draft.questions.submission = Some(Submission::Sending);
        draft.finish_answer(&sent, true, false);
        assert!(draft.questions.error.is_none() && draft.answer_pending());
        assert_eq!(draft.questions.answer_path().unwrap()[1], "third");
        assert!(draft.questions.form_values.is_empty());
    }

    #[test]
    fn a_receipt_must_confirm_the_same_answered_request() {
        let target = QuestionTarget {
            chat_id: "here".into(),
            segment_id: json!("two"),
            request_id: "choice".into(),
        };
        let row = json!({"conversation_id":"here","kind":"segment","id":"two","deleted":false,
            "payload":{"request_user_input":{"request_id":"choice","status":"answered"}}});
        let confirmed = |r: Value| target.acknowledged(&json!({"changes":{"rows":[r]}}));
        assert!(confirmed(row.clone()));
        for (key, value) in [
            ("conversation_id", json!("elsewhere")),
            ("id", json!("one")),
            ("deleted", json!(true)),
            ("payload", json!(null)),
        ] {
            let mut wrong = row.clone();
            wrong[key] = value;
            assert!(!confirmed(wrong));
        }
        for (key, value) in [("request_id", "other"), ("status", "expired")] {
            let mut wrong = row.clone();
            wrong["payload"]["request_user_input"][key] = json!(value);
            assert!(!confirmed(wrong));
        }
    }

    #[test]
    fn answer_the_pending_segment_when_a_provider_reuses_a_request_id() {
        let mut q = Questions::default();
        let old =
            json!({"id":"first","request_user_input":{"request_id":"input","status":"answered"}});
        let new =
            json!({"id":"second","request_user_input":{"request_id":"input","status":"pending"}});
        q.sync(&[&old, &new]);
        assert_eq!(
            q.answer_path(),
            Some(["request-user-input", "second", "answer"])
        );
        q.sync(&[&old]);
        assert_eq!(q.answer_path(), None);
    }

    #[gpui::test]
    fn retain_only_the_same_pending_request(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let field = cx
            .add_empty_window()
            .update(|window, cx| cx.new(|cx| InputState::new(window, cx)));
        let mut draft = Draft::default();
        let mut segment = json!({"id":"s1","request_user_input":{
            "status":"pending","request_id":"reused","questions":[{"id":"choice"}]}});
        let q = &mut draft.questions;
        q.sync(&[&segment]);
        q.fields.push(field.clone());
        q.form_values.insert("agree".into(), json!(true));
        q.sync(&[&segment]);
        assert_eq!(q.fields, std::slice::from_ref(&field));
        assert_eq!(q.form_values.get("agree"), Some(&json!(true)));
        for (key, next) in [
            ("id", "s2"),
            ("question", "changed"),
            ("status", "answered"),
            ("status", "expired"),
        ] {
            if key == "id" {
                segment[key] = json!(next);
            } else {
                segment["request_user_input"][key] = json!(next);
            }
            q.sync(&[&segment]);
            assert!(q.fields.is_empty());
            assert!(q.form_values.is_empty());
            segment["request_user_input"]["status"] = json!("pending");
            q.sync(&[&segment]);
            q.fields.push(field.clone());
            q.form_values.insert("agree".into(), json!(true));
        }
    }

    #[gpui::test]
    fn only_complete_answers_to_the_current_prompts_can_be_sent(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let mut pending = Questions::default();
        let mut seg = json!({"id":"segment","request_user_input":{"status":"pending","request_id":"request",
            "questions":[{"id":"path","question":"Which?","is_secret":false,"question_type":"MULTIPLE_CHOICE",
                "options":[{"label":"Lake   trail"}]},
                {"id":"notes","question":"What else?","is_secret":false,"question_type":"FREEFORM"}]}});
        pending.sync(&[&seg]);
        cx.add_empty_window().update(|w, cx| {
            for text in ["Other", "  Water  "] {
                let field = cx.new(|cx| InputState::new(w, cx));
                field.update(cx, |s, cx| s.set_value(text, w, cx));
                pending.fields.push(field);
            }
            assert_eq!(pending.answers(cx), None);
            pending.selected.insert(0, 2);
            assert_eq!(pending.answers(cx), None);
            pending.selected.insert(0, 0);
            assert_eq!(
                json!(pending.answers(cx)),
                json!({"path":"Lake trail","notes":"Water"})
            );
            pending.selected.clear();
            pending.request["questions"][0]["allow_other"] = json!(true);
            assert_eq!(
                json!(pending.answers(cx)),
                json!({"path":"Other","notes":"Water"})
            );
            // The Claude adapter includes option descriptions alongside the
            // comma-separated answer requested in a multi-select prompt.
            pending.request["questions"][1]["options"] = json!([{"label":"Blue"},{"label":"Gold"}]);
            pending.fields[1].update(cx, |s, cx| s.set_value("Blue, Gold", w, cx));
            assert_eq!(json!(pending.answers(cx))["notes"], "Blue, Gold");
            pending.fields[1].update(cx, |s, cx| s.set_value("   ", w, cx));
            assert_eq!(pending.answers(cx), None);
        });
        let qs = &mut seg["request_user_input"]["questions"];
        qs[1]["id"] = json!("path");
        pending.sync(&[&seg]);
        assert!(pending.supported_legacy().is_none());
        assert!(pending.fields.is_empty());
    }

    #[gpui::test]
    fn losing_a_question_keeps_tab_in_the_chat_without_typing_into_the_draft(
        cx: &mut gpui::TestAppContext,
    ) {
        check_question_navigation(cx, "request");
    }

    #[gpui::test]
    fn unsupported_question_keeps_tab_in_the_chat(cx: &mut gpui::TestAppContext) {
        check_question_navigation(cx, "");
    }

    fn question_window(
        cx: &mut gpui::TestAppContext,
        request_id: &str,
    ) -> (Entity<Spark>, gpui::VisualTestContext) {
        cx.update(gpui_component::init);
        let mut slot = None;
        let window = cx.add_window(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.page = BasePage::Chat;
                v.active = Some("a".into());
                v.chats.entry("a".into()).or_default();
                v.history.generation = Some("db".into());
                v.drafts.entry("a".into()).or_default().questions.sync(&[&json!({
                    "id":"one","request_user_input":{"status":"pending","request_id":request_id,
                    "questions":[{"id":"q","question":"Where?","is_secret":true,"question_type":"FREEFORM"}]}
                })]);
                v.composer.update(cx, |s, cx| s.set_value("draft", w, cx));
                v.return_from_panel(w, cx);
            });
            slot = Some(app.clone());
            Root::new(app, w, cx)
        });
        (
            slot.unwrap(),
            gpui::VisualTestContext::from_window(window.into(), cx),
        )
    }

    #[gpui::test]
    fn model_shortcut_preserves_pending_question_focus(cx: &mut gpui::TestAppContext) {
        use gpui::Focusable as _;
        let (app, mut cx) = question_window(cx, "request");
        cx.run_until_parked();
        let field = cx.update(|w, cx| {
            app.update(cx, |v, cx| {
                v.chat_model = Some(
                    serde_json::from_value(json!({"revision":"1","source":"conversation"}))
                        .unwrap(),
                );
                let field = v.drafts["a"].questions.fields[0].focus_handle(cx);
                field.focus(w, cx);
                field
            })
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-/");
        cx.run_until_parked();
        cx.update(|w, cx| {
            assert!(app.read(cx).picker.is_none());
            assert!(field.is_focused(w));
        });
    }

    fn check_question_navigation(cx: &mut gpui::TestAppContext, request_id: &str) {
        use gpui::Focusable as _;
        let (app, mut cx) = question_window(cx, request_id);
        cx.run_until_parked();
        cx.update(|w, cx| {
            let focus = &app.read(cx).picker_focus;
            assert!(focus.is_focused(w) && focus.is_rendered(w));
        });
        if !request_id.is_empty() {
            cx.update(|w, cx| {
                app.read(cx).drafts["a"].questions.fields[0]
                    .focus_handle(cx)
                    .focus(w, cx);
            });
            cx.run_until_parked();
            cx.update(|w, cx| {
                use gpui::EntityInputHandler as _;
                let field = app.read(cx).drafts["a"].questions.fields[0].clone();
                field.update(cx, |s, cx| {
                    s.replace_and_mark_text_in_range(None, "山", None, w, cx)
                });
                assert!(keys::composing(w, cx));
                field.update(cx, |s, cx| s.unmark_text(w, cx));
                assert!(!keys::composing(w, cx));
            });
            app.update(&mut cx, |v, cx| {
                v.disconnected = true;
                v.error = Some("Live connection closed".into());
                cx.notify();
            });
            cx.run_until_parked();
        }
        cx.simulate_keystrokes("x");
        for key in ["tab", "shift-tab"] {
            cx.update(|w, cx| {
                assert_eq!(app.read(cx).composer.read(cx).value(), "draft");
                assert!(w.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx));
                assert!(w.focused(cx).unwrap().is_rendered(w));
            });
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn mixed_request_masks_only_flagged_fields_and_clears_them_on_dispatch(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.disconnected = false;
                v.active = Some("a".into());
                v.history.generation = Some("db".into());
                let segment = json!({"id":"one","request_user_input":{
                    "status":"pending","request_id":"request","questions":[
                        {"id":"path","is_secret":false,"question":"Where?","question_type":"FREEFORM"},
                        {"id":"group","is_secret":true,"question":"Group?","question_type":"FREEFORM"},
                        {"id":"day","is_secret":true,"question":"When?","question_type":"MULTIPLE_CHOICE",
                         "options":[{"label":"Friday"}]}]}});
                let draft = v.drafts.entry("a".into()).or_default();
                draft.questions.sync(&[&segment]);
                assert!(v.question_panel(w, cx).is_some());
                let p = &mut v.drafts.get_mut("a").unwrap().questions;
                assert!(!p.fields[0].read(cx).presentation().is_masked());
                assert!(p.fields[1].read(cx).presentation().is_masked());
                p.fields[0].update(cx, |s, cx| s.set_value("Lake", w, cx));
                p.selected.insert(2, 0);
                p.fields[1].update(cx, |s, cx| s.set_value("   ", w, cx));
                assert_eq!(p.answers(cx), None);
                p.fields[1].update(cx, |s, cx| s.set_value("  Blue  Team  ", w, cx));
                let expected = json!({"path":"Lake","group":"Blue  Team","day":"Friday"});
                assert_eq!(json!(p.answers(cx)), expected);
                assert!(p.clear_masked(w, cx));
                assert!(p.selected.is_empty() && p.fields[1].read(cx).value().is_empty());
                assert_eq!(p.fields[0].read(cx).value().as_ref(), "Lake");
                assert_eq!(p.answers(cx), None);
            });
        });
    }

    #[test]
    fn show_pending_only_with_unambiguous_flags_and_supported_shapes() {
        let mut q = Questions::default();
        let mut segment = json!({"request_user_input":{"status":"pending","request_id":"id",
            "questions":[{"id":"notes","question":"Notes?","question_type":"FREEFORM","is_secret":false}]}});
        q.sync(&[&segment]);
        assert_eq!(q.supported_legacy().map(<[Value]>::len), Some(1));
        let question = &mut segment["request_user_input"]["questions"][0];
        question.as_object_mut().unwrap().remove("is_secret");
        q.sync(&[&segment]);
        assert!(q.supported_legacy().is_none());
        segment["request_user_input"]["questions"][0]["is_secret"] = json!(true);
        for invalid in [
            json!({"is_secret":null}),
            json!({"is_secret":"true"}),
            json!({"isSecret":false}),
            json!({"is_secret":false,"isSecret":true}),
            json!({"isSecret":"true"}),
            json!({"allow_other":1}),
            json!({"question_type":"FREEFORM","options":[{"label":""}]}),
            json!({"question_type":"MULTIPLE_CHOICE","options":[]}),
        ] {
            let mut bad = segment.clone();
            bad["request_user_input"]["questions"][0]
                .as_object_mut()
                .unwrap()
                .extend(invalid.as_object().unwrap().clone());
            q.sync(&[&bad]);
            assert!(q.supported_legacy().is_none() && q.supported_form().is_none());
        }
        for bad_form in [
            json!({}),
            json!({
                "harness_label": "Agent",
                "message": "Enter token",
                "schema": { "type": "object", "properties": { "tok": { "type": "string", "format": "password" } } }
            }),
            json!({
                "harness_label": "Agent",
                "message": "Nested",
                "schema": { "type": "object", "properties": { "obj": { "type": "object" } } }
            }),
        ] {
            segment["request_user_input"]["form"] = bad_form;
            q.sync(&[&segment]);
            assert!(q.supported_legacy().is_none() && q.supported_form().is_none());
        }
        segment["request_user_input"]["status"] = json!("expired");
        q.sync(&[&segment]);
        assert!(q.request.is_null());
    }

    #[test]
    fn builds_typed_accept_reply_omits_unset_optional_and_rejects_invalid_values() {
        let seg = sample_form_segment();
        let mut q = Questions::default();
        q.sync(&[&seg]);
        let schema = &q.supported_form().expect("supported form")["schema"];

        let mut values = Map::new();
        let mut texts = HashMap::new();
        let mut unset = HashSet::from(["notes".to_string()]);
        assert!(build_form_reply(schema, &values, &texts, &unset).is_err());

        values.insert("env".into(), json!("staging"));
        values.insert("checks".into(), json!(["links"]));
        texts.insert("copies".into(), "2.5".into());
        assert!(
            build_form_reply(schema, &values, &texts, &unset)
                .unwrap_err()
                .contains("whole number")
        );

        texts.insert("copies".into(), "99".into());
        assert!(
            build_form_reply(schema, &values, &texts, &unset)
                .unwrap_err()
                .contains("maximum")
        );

        texts.insert("copies".into(), "3".into());
        values.insert("include_map".into(), json!(false));
        let reply = build_form_reply(schema, &values, &texts, &unset).expect("valid reply");
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            json!({
                "action": "accept",
                "content": { "env": "staging", "copies": 3, "include_map": false, "checks": ["links"] }
            })
        );

        // Explicit empty string on optional text is sent when not marked unset.
        unset.remove("notes");
        texts.insert("notes".into(), String::new());
        assert_eq!(
            serde_json::to_value(build_form_reply(schema, &values, &texts, &unset).unwrap())
                .unwrap()["content"]["notes"],
            json!("")
        );

        // Explicit decline, cancel, empty-object form, oversized int, and format checks.
        assert!(check_reply(schema, &FormReply::Decline).is_ok());
        assert!(check_reply(schema, &FormReply::Cancel).is_ok());
        assert_eq!(
            build_form_reply(
                &json!({"type": "object", "properties": {}}),
                &Map::new(),
                &HashMap::new(),
                &HashSet::new()
            )
            .unwrap(),
            FormReply::Accept {
                content: Map::new()
            }
        );
        assert!(
            parse_number("Copies", true, "99999999999999999999999999")
                .unwrap_err()
                .contains("too large")
        );
        let email_schema = json!({
            "type": "object",
            "properties": { "contact": { "type": "string", "title": "Contact", "format": "email" } },
            "required": ["contact"]
        });
        assert!(
            build_form_reply(
                &email_schema,
                &Map::new(),
                &HashMap::from([("contact".into(), "bad".into())]),
                &HashSet::new()
            )
            .unwrap_err()
            .contains("email")
        );
    }

    #[test]
    fn form_sync_preserves_same_pending_draft_and_resets_when_segment_changes() {
        let seg = sample_form_segment();
        let mut q = Questions::default();
        q.sync(&[&seg]);
        q.form_ready = true;
        q.error = Some("Copies is required.".into());
        q.form_values.insert("env".into(), json!("prod"));

        // Same pending segment preserves draft across live updates.
        q.sync(&[&seg]);
        assert!(q.form_ready);
        assert_eq!(q.form_values.get("env"), Some(&json!("prod")));

        // New segment with reused request_id clears stale draft and targets new segment.
        let mut reused = seg.clone();
        reused["id"] = json!("seg-form-2");
        q.sync(&[&reused]);
        assert!(!q.form_ready);
        assert!(q.error.is_none());
        assert!(q.form_values.is_empty());
        assert_eq!(
            q.answer_path(),
            Some(["request-user-input", "seg-form-2", "answer"])
        );
    }
}
