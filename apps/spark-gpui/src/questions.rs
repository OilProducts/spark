//! Answer one pending request at a time. The live rows, including expiry after
//! an interruption, decide when a request is finished.
use super::*;
use gpui::AnyElement;

#[derive(Default)]
pub(super) struct Questions {
    segment_id: Value,
    request: Value,
    fields: Vec<Entity<InputState>>,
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
            self.fields.clear();
            self.segment_id = next["id"].clone();
            self.request = next["request_user_input"].clone();
        }
    }

    // Spark resolves an exact segment before matching non-unique provider IDs.
    fn answer_path(&self) -> Option<[&str; 3]> {
        Some(["request-user-input", self.segment_id.as_str()?, "answer"])
    }

    fn supported(&self) -> Option<&[Value]> {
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
        if pending.request.is_null() {
            return None;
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
        let Some(questions) = pending.supported() else {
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
        let questions = pending.supported()?;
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
        q.sync(&[&segment]);
        assert_eq!(q.fields, std::slice::from_ref(&field));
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
            segment["request_user_input"]["status"] = json!("pending");
            q.sync(&[&segment]);
            q.fields.push(field.clone());
        }
    }

    #[test]
    fn show_pending_only_and_never_guess_form_or_secret_replies() {
        let mut q = Questions::default();
        let mut segment = json!({"request_user_input":{"status":"pending","request_id":"id",
            "questions":[{"id":"notes","question":"Notes?","question_type":"FREEFORM"}]}});
        q.sync(&[&segment]);
        assert_eq!(q.supported().unwrap().len(), 1);
        segment["request_user_input"]["questions"][0]["is_secret"] = json!(true);
        q.sync(&[&segment]);
        assert!(q.supported().is_none());
        segment["request_user_input"]["questions"][0]["is_secret"] = json!(false);
        segment["request_user_input"]["form"] = json!({});
        q.sync(&[&segment]);
        assert!(q.supported().is_none());
        segment["request_user_input"]["status"] = json!("expired");
        q.sync(&[&segment]);
        assert!(q.request.is_null());
    }
}
