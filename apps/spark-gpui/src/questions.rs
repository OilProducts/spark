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

const MUTED: u32 = 0xa0a4b2;
const WARNING: u32 = 0xf5b96b;
const ERROR: u32 = 0xffab99;

#[derive(Default)]
pub(super) struct Questions {
    segment_id: Value,
    request: Value,
    fields: Vec<Entity<InputState>>,
    form_ready: bool,
    form_inputs: HashMap<String, Entity<InputState>>,
    form_values: Map<String, Value>,
    form_unset: HashSet<String>,
    form_error: Option<String>,
}

impl Draft {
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
        Some(["request-user-input", self.segment_id.as_str()?, "answer"])
    }

    pub fn is_pending(&self) -> bool {
        !self.request.is_null()
    }

    fn supported_form(&self) -> Option<&Value> {
        self.request["request_id"].as_str()?;
        let form = self.request.get("form").filter(|v| !v.is_null())?;
        if self.request["questions"]
            .as_array()
            .is_some_and(|qs| qs.iter().any(|q| q["is_secret"] == true))
        {
            return None;
        }
        check_schema(form.get("schema")?).ok()?;
        Some(form)
    }

    fn supported_legacy(&self) -> Option<&[Value]> {
        let questions = self.request["questions"].as_array()?;
        (self.request["form"].is_null()
            && self.request["request_id"].is_string()
            && !questions.is_empty()
            && questions.iter().all(|q| {
                q["is_secret"] != true
                    && q["question"].is_string()
                    && q["id"].is_string()
                    && matches!(
                        q["question_type"].as_str(),
                        Some("MULTIPLE_CHOICE" | "FREEFORM")
                    )
            }))
        .then_some(questions)
    }
}

#[derive(Clone)]
struct FormTarget {
    chat_id: String,
    segment_id: Value,
    request_id: String,
}

impl FormTarget {
    fn pending<'a>(&self, view: &'a Spark) -> Option<&'a Questions> {
        let (id, _) = view.selected()?;
        let pending = &view.drafts.get(id)?.questions;
        (id == self.chat_id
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
        if !self.history.loaded() {
            return None;
        }
        let chat_id = self.active.clone()?;
        let pending = &mut self.drafts.get_mut(&chat_id)?.questions;
        if !pending.is_pending() {
            return None;
        }
        if pending.form_ready || pending.supported_form().is_some() {
            return self.render_form_question(&chat_id, window, cx);
        }
        let mut panel = div()
            .id("questions")
            .flex_shrink_0()
            .mx_6()
            .mb_5()
            .p_4()
            .rounded_xl()
            .bg(rgb(0x26282f))
            .max_h(px(280.))
            .overflow_y_scroll();
        let Some(questions) = pending.supported_legacy() else {
            return Some(
                panel
                    .child("Open this request in the regular Spark client.")
                    .into_any_element(),
            );
        };
        let count = questions.len();
        pending.fields.resize_with(count, || {
            let field = cx.new(|cx| InputState::new(window, cx).placeholder("Your answer"));
            cx.subscribe(&field, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
            field
        });
        let questions = pending.supported_legacy()?;
        let mut answers = serde_json::Map::new();
        for (i, (q, field)) in questions.iter().zip(&pending.fields).enumerate() {
            let prompt = q["question"].as_str()?.to_owned();
            let text = field.read(cx).value();
            if !text.trim().is_empty() {
                answers.insert(q["id"].as_str()?.to_owned(), json!(text.trim()));
            }
            panel = panel.child(
                div()
                    .mb_2()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(prompt.clone()),
            );
            if let Some(options) = q["options"].as_array() {
                for (j, option) in options.iter().enumerate() {
                    let Some(label) = option["label"].as_str() else {
                        continue;
                    };
                    let answer = label.to_owned();
                    let input = field.clone();
                    let caption = match option["description"].as_str().filter(|s| !s.is_empty()) {
                        Some(detail) => format!("{label} — {detail}"),
                        None => label.to_owned(),
                    };
                    panel = panel.child(
                        Button::new(format!("answer-{i}-{j}"))
                            .small()
                            .mb_2()
                            .mr_2()
                            .label(caption)
                            .disabled(self.sending)
                            .when(text.as_ref() == label, |b| b.primary())
                            .on_click(cx.listener(move |_, _, window, cx| {
                                input.update(cx, |s, cx| s.set_value(answer.clone(), window, cx));
                                cx.notify();
                            })),
                    );
                }
            }
            if q["question_type"] == "FREEFORM" || q["allow_other"] == true {
                panel = panel.child(
                    div()
                        .mb_2()
                        .child(Input::new(field).aria_label(prompt).readonly(self.sending)),
                );
            }
        }
        let segment_id = pending.segment_id.clone();
        let request_id = pending.request["request_id"].as_str()?.to_owned();
        Some(
            panel
                .child(
                    Button::new("submit-answers")
                        .primary()
                        .small()
                        .label("Submit answers")
                        .disabled(self.sending || self.disconnected || answers.len() != count)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            let Some((id, chat)) = view.selected() else {
                                return;
                            };
                            let Some(pending) = view.drafts.get(id).map(|draft| &draft.questions)
                            else {
                                return;
                            };
                            if id != chat_id
                                || pending.segment_id != segment_id
                                || pending.request["request_id"] != request_id
                            {
                                return;
                            }
                            let Some(path) = pending.answer_path() else {
                                return;
                            };
                            let request = view.api.post(
                                id,
                                &path,
                                json!({"project_path":chat.project_path,"answers":answers}),
                            );
                            view.submit(request, window, cx, |_, _, _, _| Ok(()));
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_form_question(
        &mut self,
        chat_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending = &mut self.drafts.get_mut(chat_id)?.questions;
        let target = FormTarget {
            chat_id: chat_id.to_owned(),
            segment_id: pending.segment_id.clone(),
            request_id: pending.request["request_id"].as_str()?.to_owned(),
        };
        if !pending.form_ready {
            let schema = pending.request["form"]["schema"].clone();
            init_form_draft(pending, &schema, chat_id, window, cx);
        }
        let form = &pending.request["form"];
        let schema = &form["schema"];
        let disabled = self.sending;
        let actions_disabled = self.sending || self.disconnected;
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
                        .text_color(rgb(WARNING))
                        .child("Needs input"),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(format!("Asked by {asker}"))
                        .when(!display_req_id.is_empty(), |row| {
                            row.child(format!("· Request ID: {display_req_id}"))
                        }),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(message.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("Don't enter passwords, keys or other secrets."),
                ),
        );

        if let Some(props) = schema["properties"].as_object() {
            for (ix, (name, prop)) in props.iter().enumerate() {
                content = content.child(render_form_field(
                    ix,
                    name,
                    prop,
                    is_required(schema, name),
                    pending,
                    chat_id,
                    disabled,
                    cx,
                ));
            }
        }

        let cancel_target = target.clone();
        let decline_target = target.clone();
        let panel = v_flex()
            .flex_shrink_0()
            .mx_6()
            .mb_5()
            .p_4()
            .rounded_xl()
            .bg(rgb(0x26282f))
            .child(
                div()
                    .id("form-fields")
                    .max_h(px(292.))
                    .overflow_y_scroll()
                    .child(content),
            )
            .when_some(pending.form_error.clone(), |col, err| {
                col.child(div().text_sm().text_color(rgb(ERROR)).child(err))
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .pt_1()
                    .child(
                        Button::new("form-cancel")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .disabled(actions_disabled)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                submit_form_reply(
                                    view,
                                    &cancel_target,
                                    FormReply::Cancel,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("form-decline")
                            .small()
                            .label("Decline")
                            .disabled(actions_disabled)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                submit_form_reply(
                                    view,
                                    &decline_target,
                                    FormReply::Decline,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("form-submit")
                            .primary()
                            .small()
                            .label(if self.sending {
                                "Submitting…"
                            } else {
                                "Submit"
                            })
                            .disabled(actions_disabled)
                            .on_click(cx.listener(move |view, _, window, cx| {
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
                                        submit_form_reply(view, &target, reply, window, cx)
                                    }
                                    Err(err) => edit_form(
                                        view,
                                        &target.chat_id,
                                        |q| q.form_error = Some(err),
                                        cx,
                                    ),
                                }
                            })),
                    ),
            );

        Some(panel.into_any_element())
    }
}

fn edit_form(
    view: &mut Spark,
    chat_id: &str,
    edit: impl FnOnce(&mut Questions),
    cx: &mut Context<Spark>,
) {
    if let Some(draft) = view.drafts.get_mut(chat_id) {
        draft.questions.form_error = None;
        edit(&mut draft.questions);
    }
    cx.notify();
}

fn submit_form_reply(
    view: &mut Spark,
    target: &FormTarget,
    reply: FormReply,
    window: &mut Window,
    cx: &mut Context<Spark>,
) {
    let Some(pending) = target.pending(view) else {
        return;
    };
    let Some(path) = pending.answer_path() else {
        return;
    };
    let Some((id, chat)) = view.selected() else {
        return;
    };
    let request = view.api.post(
        id,
        &path,
        json!({"project_path": chat.project_path, "form": reply}),
    );
    if let Some(draft) = view.drafts.get_mut(&target.chat_id) {
        draft.questions.form_error = None;
    }
    view.submit(request, window, cx, |_, _, _, _| Ok(()));
}

fn init_form_draft(
    pending: &mut Questions,
    schema: &Value,
    chat_id: &str,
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
                let owner = chat_id.to_owned();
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

#[allow(clippy::too_many_arguments)]
fn render_form_field(
    ix: usize,
    name: &str,
    prop: &Value,
    required: bool,
    pending: &Questions,
    chat_id: &str,
    disabled: bool,
    cx: &Context<Spark>,
) -> AnyElement {
    let label = prop_label(name, prop);
    let mut header = h_flex().flex_wrap().items_center().gap_1p5().child(
        div()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .child(label.to_owned()),
    );
    if !required {
        header = header.child(div().text_xs().text_color(rgb(MUTED)).child("(optional)"));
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
            let (owner, key) = (chat_id.to_owned(), name.to_owned());
            let picked = if multiple {
                current
                    .and_then(Value::as_array)
                    .is_some_and(|list| list.contains(&val))
            } else {
                current == Some(&val)
            };
            row = row.child(
                Button::new(format!("form-choice-{ix}-{j}"))
                    .small()
                    .disabled(disabled)
                    .label(if picked {
                        format!("✓ {title}")
                    } else {
                        title.to_owned()
                    })
                    .when(picked, |b| b.primary())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        edit_form(
                            view,
                            &owner,
                            |q| {
                                if multiple {
                                    let list =
                                        q.form_values.entry(&key).or_insert_with(|| json!([]));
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
                    })),
            );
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
                row.child(div().text_xs().text_color(rgb(MUTED)).child(label))
            });
        }
        let (owner, key, input) = (chat_id.to_owned(), name.to_owned(), field.cloned());
        row = row.child(
            Button::new(format!("form-unset-{ix}"))
                .ghost()
                .small()
                .disabled(disabled)
                .label(if unset && multiple {
                    "Include empty list"
                } else if unset && field.is_some() {
                    "Include empty text"
                } else if unset {
                    "✓ Not set"
                } else {
                    "Leave unset"
                })
                .on_click(cx.listener(move |view, _, window, cx| {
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
                })),
        );
    }
    if field.is_none() || can_unset {
        block = block.child(row);
    }

    if let Some(desc) = non_empty_str(prop, "description") {
        block = block.child(
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .child(desc.to_owned()),
        );
    }
    for (_, title, desc) in choices {
        if let Some(desc) = desc {
            block = block.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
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

fn prop_choices(prop: &Value) -> Vec<(&str, &str, Option<&str>)> {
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
        target.id = "a".into();
        assert!(draft.sync_questions(&[&a, &b], Some(&target)));
        assert_eq!(draft.questions.answer_path().unwrap()[1], "first");
        assert!(draft.questions.form_values.is_empty());
        target.id = "b".into();
        assert!(draft.sync_questions(&[&a, &b], Some(&target)));
        assert_eq!(draft.questions.form_values["choice"], "Blue");

        let mut replacement = b.clone();
        replacement["id"] = json!("third");
        assert!(!draft.sync_questions(&[&a, &b, &replacement], Some(&target)));
        assert!(!draft.sync_questions(&[&a], Some(&target)));
        assert!(draft.sync_questions(&[&a, &replacement], Some(&target)));
        assert_eq!(draft.questions.answer_path().unwrap()[1], "third");
        assert!(draft.questions.form_values.is_empty());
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

    #[test]
    fn show_pending_only_and_never_guess_unsupported_forms_or_secret_replies() {
        let mut q = Questions::default();
        let mut segment = json!({"request_user_input":{"status":"pending","request_id":"id",
            "questions":[{"id":"notes","question":"Notes?","question_type":"FREEFORM"}]}});
        q.sync(&[&segment]);
        assert_eq!(q.supported_legacy().map(<[Value]>::len), Some(1));
        segment["request_user_input"]["questions"][0]["is_secret"] = json!(true);
        q.sync(&[&segment]);
        assert!(q.supported_legacy().is_none() && q.supported_form().is_none());
        segment["request_user_input"]["questions"][0]["is_secret"] = json!(false);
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
            assert!(q.supported_form().is_none());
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
        q.form_error = Some("Copies is required.".into());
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
        assert!(q.form_error.is_none());
        assert!(q.form_values.is_empty());
        assert_eq!(
            q.answer_path(),
            Some(["request-user-input", "seg-form-2", "answer"])
        );
    }
}
